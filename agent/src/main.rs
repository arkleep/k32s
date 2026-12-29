#![cfg_attr(not(feature = "selftest"), feature(asm_experimental_arch))]

#[cfg(not(feature = "selftest"))]
mod agent;
mod flash;
#[cfg(not(any(feature = "selftest", feature = "usblink")))]
#[path = "wifi.rs"]
mod network;
#[cfg(all(feature = "usblink", not(feature = "selftest")))]
#[path = "usblink.rs"]
mod network;
#[cfg(not(feature = "selftest"))]
mod queue;
#[cfg(not(feature = "selftest"))]
mod runtime;
#[cfg(feature = "selftest")]
mod selftest;
#[cfg(not(feature = "selftest"))]
mod trusted;
mod workload;

fn main() {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    #[cfg(feature = "selftest")]
    {
        selftest::scan_wifi();
        selftest::run();
    }
    #[cfg(not(feature = "selftest"))]
    agent::run();
}
