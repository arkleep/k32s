#[cfg(feature = "selftest")]
mod selftest;
#[cfg_attr(not(feature = "selftest"), allow(dead_code))]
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
    {
        workload::init();
        log::info!("k32s agent ready");
    }
}
