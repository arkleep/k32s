use core::ffi::{c_char, c_void, CStr};
use core::ptr::{addr_of_mut, null, null_mut};
use core::sync::atomic::{AtomicPtr, Ordering::Relaxed};

use esp_idf_svc::sys;

use super::{as_agent, callbacks, owned, say};

const EVENTS: &CStr = c"K32S";
const STARTED: i32 = 1;
const CONNECTED: i32 = 2;

static DESCRIPTION: AtomicPtr<c_char> = AtomicPtr::new(null_mut());

extern "C" {
    fn __real_esp_netif_create_default_wifi_sta() -> *mut sys::esp_netif_t;
    fn __real_esp_netif_create_wifi(kind: sys::wifi_interface_t, config: *const sys::esp_netif_inherent_config_t) -> *mut sys::esp_netif_t;
    fn __real_esp_netif_get_desc(netif: *mut sys::esp_netif_t) -> *const c_char;
    fn __real_esp_wifi_start() -> sys::esp_err_t;
    fn __real_esp_wifi_connect() -> sys::esp_err_t;
    fn __real_esp_wifi_set_mode(mode: sys::wifi_mode_t) -> sys::esp_err_t;
}

macro_rules! leave_to_the_agent {
    ($($wrap:ident $real:ident)*) => {
        extern "C" { $(fn $real(a: u32, b: u32, c: u32, d: u32) -> sys::esp_err_t;)* }
        $(#[no_mangle]
        unsafe extern "C" fn $wrap(a: u32, b: u32, c: u32, d: u32) -> sys::esp_err_t {
            if owned() { sys::ESP_OK } else { $real(a, b, c, d) }
        })*
    };
}
leave_to_the_agent! {
    __wrap_esp_wifi_init __real_esp_wifi_init
    __wrap_esp_wifi_deinit __real_esp_wifi_deinit
    __wrap_esp_wifi_stop __real_esp_wifi_stop
    __wrap_esp_wifi_restore __real_esp_wifi_restore
    __wrap_esp_wifi_disconnect __real_esp_wifi_disconnect
    __wrap_esp_wifi_set_config __real_esp_wifi_set_config
    __wrap_esp_wifi_set_storage __real_esp_wifi_set_storage
    __wrap_esp_wifi_set_ps __real_esp_wifi_set_ps
    __wrap_esp_wifi_set_default_wifi_sta_handlers __real_esp_wifi_set_default_wifi_sta_handlers
    __wrap_esp_wifi_clear_default_wifi_driver_and_handlers __real_esp_wifi_clear_default_wifi_driver_and_handlers
    __wrap_esp_event_loop_delete_default __real_esp_event_loop_delete_default
    __wrap_esp_netif_destroy __real_esp_netif_destroy
    __wrap_esp_netif_destroy_default_wifi __real_esp_netif_destroy_default_wifi
    __wrap_esp_netif_dhcpc_start __real_esp_netif_dhcpc_start
    __wrap_esp_netif_dhcpc_stop __real_esp_netif_dhcpc_stop
    __wrap_esp_netif_set_ip_info __real_esp_netif_set_ip_info
    __wrap_esp_netif_set_dns_info __real_esp_netif_set_dns_info
}

fn station() -> *mut sys::esp_netif_t {
    unsafe { sys::esp_netif_get_handle_from_ifkey(c"WIFI_STA_DEF".as_ptr()) }
}

pub fn init() {
    unsafe {
        as_agent(|| {
            sys::esp_event_loop_create_default();
            sys::esp_event_handler_register(EVENTS.as_ptr(), sys::ESP_EVENT_ANY_ID, Some(tell), null_mut());
        })
    }
}

fn post(event: i32) -> sys::esp_err_t {
    unsafe { sys::esp_event_post(EVENTS.as_ptr(), event, null(), 0, u32::MAX) }
}

unsafe extern "C" fn tell(_: *mut c_void, _: sys::esp_event_base_t, event: i32, _: *mut c_void) {
    if event == STARTED {
        return callbacks::deliver(sys::WIFI_EVENT, sys::wifi_event_t_WIFI_EVENT_STA_START as i32, null_mut());
    }
    let netif = station();
    let mut ap = sys::wifi_ap_record_t::default();
    let mut ip = sys::ip_event_got_ip_t { esp_netif: netif, ip_changed: true, ..Default::default() };
    if netif.is_null() || sys::esp_wifi_sta_get_ap_info(&mut ap) != sys::ESP_OK {
        return;
    }
    let mut connected = sys::wifi_event_sta_connected_t { bssid: ap.bssid, channel: ap.primary, authmode: ap.authmode, ..Default::default() };
    connected.ssid.copy_from_slice(&ap.ssid[..32]);
    connected.ssid_len = ap.ssid.iter().position(|b| *b == 0).unwrap_or(32) as u8;
    callbacks::deliver(sys::WIFI_EVENT, sys::wifi_event_t_WIFI_EVENT_STA_CONNECTED as i32, addr_of_mut!(connected).cast());
    if sys::esp_netif_get_ip_info(netif, &mut ip.ip_info) == sys::ESP_OK && ip.ip_info.ip.addr != 0 {
        callbacks::deliver(sys::IP_EVENT, sys::ip_event_t_IP_EVENT_STA_GOT_IP as i32, addr_of_mut!(ip).cast());
    }
    let mut ip6 = sys::ip_event_got_ip6_t { esp_netif: netif, ..Default::default() };
    if sys::esp_netif_get_ip6_linklocal(netif, &mut ip6.ip6_info.ip) == sys::ESP_OK {
        callbacks::deliver(sys::IP_EVENT, sys::ip_event_t_IP_EVENT_GOT_IP6 as i32, addr_of_mut!(ip6).cast());
    }
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_wifi_start() -> sys::esp_err_t {
    if owned() { post(STARTED) } else { __real_esp_wifi_start() }
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_wifi_connect() -> sys::esp_err_t {
    if owned() { post(CONNECTED) } else { __real_esp_wifi_connect() }
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_wifi_set_mode(mode: sys::wifi_mode_t) -> sys::esp_err_t {
    if !owned() {
        return __real_esp_wifi_set_mode(mode);
    }
    if mode == sys::wifi_mode_t_WIFI_MODE_STA || mode == sys::wifi_mode_t_WIFI_MODE_NULL {
        return sys::ESP_OK;
    }
    as_agent(|| say(b"k32s: the agent uses Wi-Fi as a station, so an app can't open an access point\n"));
    sys::ESP_ERR_NOT_SUPPORTED
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_netif_create_default_wifi_sta() -> *mut sys::esp_netif_t {
    if owned() { station() } else { __real_esp_netif_create_default_wifi_sta() }
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_netif_create_wifi(
    kind: sys::wifi_interface_t, config: *const sys::esp_netif_inherent_config_t,
) -> *mut sys::esp_netif_t {
    if !owned() || kind != sys::wifi_interface_t_WIFI_IF_STA || config.is_null() {
        return __real_esp_netif_create_wifi(kind, config);
    }
    if !(*config).if_desc.is_null() {
        let copy = as_agent(|| CStr::from_ptr((*config).if_desc).to_owned().into_raw());
        let old = DESCRIPTION.swap(copy, Relaxed);
        if !old.is_null() {
            as_agent(|| drop(std::ffi::CString::from_raw(old)));
        }
    }
    station()
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_netif_get_desc(netif: *mut sys::esp_netif_t) -> *const c_char {
    let given = DESCRIPTION.load(Relaxed);
    if given.is_null() || netif != station() { __real_esp_netif_get_desc(netif) } else { given }
}
