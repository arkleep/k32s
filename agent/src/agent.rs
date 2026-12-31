use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::nvs::{EspDefaultNvs, EspDefaultNvsPartition, EspNvs};
use esp_idf_svc::sys;
use node::{Link, Node};
use proto::{Capacity, NodeConfig, NodeStatus};

use crate::flash::Partition;
use crate::network::Network;
use crate::runtime::{Address, Board, SLOTS};
use crate::trusted;
use crate::workload::{self, now_us};

const TICK: Duration = Duration::from_millis(50);
const HEALTHY_US: u64 = 60_000_000;
const QUICK_REBOOTS: u8 = 3;
const RETRY: Duration = Duration::from_secs(2);
const MISSED_POLLS: u32 = 3;
const WORKLOAD_RAM: u32 = 4 * 1024 * 1024;

fn node_id() -> String {
    let mut mac = [0; 6];
    unsafe { sys::esp_efuse_mac_get_default(mac.as_mut_ptr()) };
    format!("esp32-{:02x}{:02x}{:02x}", mac[3], mac[4], mac[5])
}

struct Reboots(EspDefaultNvs);
impl Reboots {
    const KEY: &'static str = "reboots";

    fn count(&self, crashed: bool) -> u8 {
        let before = self.0.get_u8(Self::KEY).ok().flatten().unwrap_or(0);
        let count = if crashed { before.saturating_add(1) } else { 0 };
        self.save(before, count);
        count
    }
    fn save(&self, before: u8, count: u8) {
        if before != count {
            if let Err(e) = self.0.set_u8(Self::KEY, count) {
                log::warn!("can't save the reboot count: {e}");
            }
        }
    }
}

pub fn run() {
    let nvs = EspDefaultNvsPartition::take().expect("nvs");
    let reboots = Reboots(EspNvs::new(nvs.clone(), "k32s", true).expect("nvs"));
    let last = trusted::last_run();
    let mut count = reboots.count(trusted::crashed() && last.is_none());
    let problem = (count >= QUICK_REBOOTS).then(|| format!("safe mode: crashed {count} times in a row, so no workloads run"));
    if let Some(problem) = &problem {
        log::error!("{problem}");
    }
    workload::init();

    let server = Address::default();
    let config = read_config();
    let allow_trusted = config.as_ref().is_some_and(|c| c.allow_trusted);
    let blobs = Partition::find(c"blobs").expect("blobs partition");
    let board = Board::new(blobs, server.clone(), allow_trusted, last);
    let capacity = Capacity { sram: None, cpu: 1000, memory: WORKLOAD_RAM, flash: board.flash_capacity(), slots: SLOTS as u32 };
    let status = NodeStatus {
        node: node_id(),
        chip: "esp32".into(),
        boot: unsafe { sys::esp_random() },
        uptime_ms: 0,
        capacity,
        allow_trusted,
        agent: Some(trusted::agent_id()),
        problem: None,
        // Compaction makes total assigned flash the only placement limit.
        // Only older agents need the server to check a physical gap.
        stored: None,
        workloads: vec![],
    };
    log::info!("k32s agent ready, node {}", status.node);
    let node = Arc::new(Mutex::new(Node::new(board, problem)));
    let theirs = node.clone();
    workload::spawn_on(Core::Core0, workload::AGENT_PRIORITY, c"network", 16384, move || talk(theirs, status, config, server, nvs));

    let mut stable_since = 0;
    loop {
        node.lock().unwrap().tick(now_us() / 1000);
        if count > 0 && now_us() - stable_since > HEALTHY_US {
            let safe = count >= QUICK_REBOOTS;
            let next = if safe { QUICK_REBOOTS - 1 } else { 0 };
            reboots.save(count, next);
            (count, stable_since) = (next, now_us());
            if safe {
                log::info!("leaving safe mode after a stable minute");
                node.lock().unwrap().resume();
            }
        }
        thread::sleep(TICK);
    }
}

fn talk(node: Arc<Mutex<Node<Board>>>, mut status: NodeStatus, config: Option<NodeConfig>, server: Address, nvs: EspDefaultNvsPartition) {
    let Some(config) = config else {
        loop {
            log::error!("this node has no Wi-Fi settings: run `k32s node flash`");
            thread::sleep(Duration::from_secs(30));
        }
    };
    let mut network = Network::new(&config, nvs);
    let (mut connected, mut missed) = (false, 0);
    loop {
        if let Err(e) = network.ensure_up() {
            log::warn!("{e}");
            thread::sleep(RETRY);
            continue;
        }
        let known = server.lock().unwrap().clone();
        let Some(address) = known.or_else(|| network.find_server(&config)) else {
            log::warn!("no k32s server found on this network");
            thread::sleep(RETRY);
            continue;
        };
        *server.lock().unwrap() = Some(address.clone());

        let now = now_us() / 1000;
        status.uptime_ms = now;
        {
            let mut node = node.lock().unwrap();
            status.workloads = node.status(now);
            status.problem = node.problem();
            status.capacity.sram = Some(trusted::available_sram());
        }
        match Link::new(&address).poll(&status) {
            Ok(desired) => {
                {
                    let mut node = node.lock().unwrap();
                    node.delivered(&status.workloads);
                    node.apply(desired.workloads);
                }
                if !connected {
                    log::info!("connected to {address}");
                }
                (connected, missed) = (true, 0);
                sleep_until_news(&node, now + desired.poll_ms as u64);
            }
            Err(e) => {
                log::warn!("no answer from {address}: {e}");
                connected = false;
                missed += 1;
                if missed == MISSED_POLLS {
                    *server.lock().unwrap() = None;
                    missed = 0;
                }
                thread::sleep(RETRY);
            }
        }
    }
}

fn sleep_until_news(node: &Mutex<Node<Board>>, until_ms: u64) {
    const STEP: Duration = Duration::from_millis(100);
    while now_us() / 1000 < until_ms && !node.lock().unwrap().has_news() {
        thread::sleep(STEP);
    }
}

#[cfg(feature = "usblink")]
fn read_config() -> Option<NodeConfig> {
    Some(NodeConfig::default())
}

#[cfg(not(feature = "usblink"))]
fn read_config() -> Option<NodeConfig> {
    use blobstore::Flash;
    let mut partition = Partition::find(c"config")?;
    let mut data = vec![0; NodeConfig::FLASH_LEN];
    partition.read(0, &mut data).ok()?;
    let len = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
    serde_json::from_slice(data.get(4..4usize.checked_add(len)?)?).ok()
}
