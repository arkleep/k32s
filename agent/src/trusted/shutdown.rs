use super::{owned, record, tasks};
use core::ffi::c_void;
use core::ptr::null_mut;
use esp_idf_svc::sys;
use std::sync::Mutex;

extern "C" {
    fn __real_esp_restart() -> !;
    fn __real_esp_restart_noos() -> !;
    fn __real_esp_register_shutdown_handler(code: sys::shutdown_handler_t) -> sys::esp_err_t;
    fn __real_esp_unregister_shutdown_handler(code: sys::shutdown_handler_t) -> sys::esp_err_t;
}

static ON_SHUTDOWN: Mutex<Vec<unsafe extern "C" fn()>> = Mutex::new(Vec::new());

unsafe extern "C" fn force_reboot(_: *mut c_void) {
    const PATIENCE_TICKS: u32 = 3000;
    sys::vTaskDelay(PATIENCE_TICKS);
    __wrap_esp_restart_noos()
}

pub fn reboot() -> ! {
    record::stopping();
    shut_down()
}

pub fn finish(state: node::recovery::State) -> ! {
    record::finish(state);
    shut_down()
}

fn shut_down() -> ! {
    let armed = super::as_agent(|| unsafe {
        let highest = sys::configMAX_PRIORITIES - 1;
        tasks::__real_xTaskCreatePinnedToCore(Some(force_reboot), c"reboot".as_ptr(), 2048, null_mut(), highest, null_mut(), 0)
    });
    let reset = node::recovery::shutdown(armed == 1, || {
        while let Some(code) = super::as_agent(|| ON_SHUTDOWN.lock().unwrap().pop()) {
            super::as_app(|| unsafe { code() });
        }
    });
    match reset {
        node::recovery::Reset::Immediate => unsafe { __wrap_esp_restart_noos() },
        node::recovery::Reset::Normal => super::as_agent(|| unsafe { __real_esp_restart() }),
    }
}

#[no_mangle]
#[link_section = ".iram1.k32s_restart"]
unsafe extern "C" fn __wrap_esp_restart_noos() -> ! {
    if !sandbox::esp32::park() {
        loop {
            sys::esp_rom_software_reset_system()
        }
    }
    __real_esp_restart_noos()
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_register_shutdown_handler(code: sys::shutdown_handler_t) -> sys::esp_err_t {
    let Some(app_code) = code.filter(|_| owned()) else { return __real_esp_register_shutdown_handler(code) };
    super::as_agent(|| {
        let mut list = ON_SHUTDOWN.lock().unwrap();
        if list.iter().any(|c| *c as usize == app_code as usize) {
            return sys::ESP_ERR_INVALID_STATE;
        }
        list.push(app_code);
        sys::ESP_OK
    })
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_unregister_shutdown_handler(code: sys::shutdown_handler_t) -> sys::esp_err_t {
    let Some(app_code) = code.filter(|_| owned()) else { return __real_esp_unregister_shutdown_handler(code) };
    super::as_agent(|| {
        let mut list = ON_SHUTDOWN.lock().unwrap();
        match list.iter().position(|c| *c as usize == app_code as usize) {
            Some(i) => drop(list.remove(i)),
            None => return sys::ESP_ERR_INVALID_STATE,
        }
        sys::ESP_OK
    })
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_restart() -> ! {
    if owned() {
        finish(node::recovery::RESTARTED);
    }
    shut_down()
}
