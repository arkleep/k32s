use std::sync::atomic::{AtomicU16, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use esp_idf_svc::eventloop::{EspSubscription, EspSystemEventLoop, System};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::wifi::{AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi, WifiEvent};
use proto::NodeConfig;

const SEARCH: Duration = Duration::from_secs(4);
const CONNECT: Duration = Duration::from_secs(15);

pub struct Network {
    wifi: BlockingWifi<EspWifi<'static>>,
    ssid: String,
    refused: Arc<AtomicU16>,
    _events: EspSubscription<'static, System>,
}

impl Network {
    pub fn new(config: &NodeConfig, nvs: EspDefaultNvsPartition) -> Self {
        let modem = Peripherals::take().expect("peripherals").modem;
        let events = EspSystemEventLoop::take().expect("event loop");
        let refused: Arc<AtomicU16> = Arc::default();
        let reason = refused.clone();
        let subscription = events.subscribe::<WifiEvent, _>(move |event| {
            if let WifiEvent::StaDisconnected(event) = event {
                reason.store(event.reason(), Relaxed);
            }
        });
        let wifi = EspWifi::new(modem, events.clone(), Some(nvs)).expect("wifi");
        let mut wifi = BlockingWifi::wrap(wifi, events).expect("wifi");
        let client = ClientConfiguration {
            ssid: config.ssid.as_str().try_into().unwrap_or_default(),
            password: config.password.as_str().try_into().unwrap_or_default(),
            auth_method: if config.password.is_empty() { AuthMethod::None } else { AuthMethod::WPA2Personal },
            ..Default::default()
        };
        wifi.set_configuration(&Configuration::Client(client)).expect("wifi config");
        Network { wifi, ssid: config.ssid.clone(), refused, _events: subscription.expect("wifi events") }
    }

    pub fn ensure_up(&mut self) -> Result<(), String> {
        if self.wifi.is_up().unwrap_or(false) {
            return Ok(());
        }
        let ssid = self.ssid.clone();
        if !self.wifi.is_started().unwrap_or(false) {
            self.wifi.start().map_err(|e| format!("Wi-Fi doesn't start: {e}"))?;
        }
        if !self.wifi.is_connected().unwrap_or(false) {
            self.join().map_err(|reason| format!("can't join Wi-Fi {ssid:?}: {reason}"))?;
        }
        self.wifi.wait_netif_up().map_err(|e| format!("no IP address on Wi-Fi {ssid:?}: {e}"))?;
        let address = self.wifi.wifi().sta_netif().get_ip_info().map(|i| i.ip.to_string()).unwrap_or_default();
        log::info!("joined Wi-Fi {ssid:?} as {address}");
        Ok(())
    }

    fn join(&mut self) -> Result<(), String> {
        self.refused.store(0, Relaxed);
        self.wifi.wifi_mut().connect().map_err(|e| e.to_string())?;
        let waiting = || Ok(!self.wifi.is_connected()? && self.refused.load(Relaxed) == 0);
        let waited = self.wifi.wifi_wait_while(waiting, Some(CONNECT));
        match self.refused.load(Relaxed) {
            0 if waited.is_ok() => Ok(()),
            0 => {
                let _ = self.wifi.disconnect();
                Err("no answer from the router".into())
            }
            15 | 202 | 204 => Err("the password is probably wrong".into()),
            201 | 210..=212 => Err("not found, so check its name, range, and that it is 2.4 GHz".into()),
            reason => Err(format!("refused by the router, reason {reason}")),
        }
    }

    pub fn find_server(&self, config: &NodeConfig) -> Option<String> {
        if let Some(address) = node::discover(SEARCH) {
            log::info!("found k32s via mDNS at {address}");
            return Some(address);
        }
        if let Some(address) = &config.server {
            log::warn!("mDNS timed out, using configured server {address}");
        }
        config.server.clone()
    }
}
