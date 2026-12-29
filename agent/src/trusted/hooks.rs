use core::ffi::{c_int, c_void};
use core::ptr::addr_of_mut;

use esp_idf_svc::sys;

use super::owned;

type Handler = sys::intr_handler_t;
type Handle = *mut sys::intr_handle_t;

extern "C" {
    fn __real_write(fd: c_int, data: *const c_void, len: usize) -> isize;
    fn __real_esp_event_loop_create_default() -> sys::esp_err_t;
    fn __real_esp_intr_alloc(source: c_int, flags: c_int, handler: Handler, arg: *mut c_void, out: Handle) -> sys::esp_err_t;
    fn __real_esp_intr_alloc_bind(
        source: c_int,
        flags: c_int,
        handler: Handler,
        arg: *mut c_void,
        shared: sys::intr_handle_t,
        out: Handle,
    ) -> sys::esp_err_t;
    fn __real_esp_intr_alloc_intrstatus(
        source: c_int,
        flags: c_int,
        reg: u32,
        mask: u32,
        handler: Handler,
        arg: *mut c_void,
        out: Handle,
    ) -> sys::esp_err_t;
    fn __real_esp_intr_alloc_intrstatus_bind(
        source: c_int,
        flags: c_int,
        reg: u32,
        mask: u32,
        handler: Handler,
        arg: *mut c_void,
        shared: sys::intr_handle_t,
        out: Handle,
    ) -> sys::esp_err_t;
    fn __real_gpio_install_isr_service(flags: c_int) -> sys::esp_err_t;
}

#[no_mangle]
unsafe extern "C" fn __wrap_write(fd: c_int, data: *const c_void, len: usize) -> isize {
    if !matches!(fd, 1 | 2) || !owned() {
        return __real_write(fd, data, len);
    }
    let text = core::slice::from_raw_parts(data.cast::<u8>(), len);
    super::as_agent(|| super::say(text));
    len as isize
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_event_loop_create_default() -> sys::esp_err_t {
    match __real_esp_event_loop_create_default() {
        sys::ESP_ERR_INVALID_STATE if owned() => sys::ESP_OK,
        result => result,
    }
}

fn without_iram(flags: c_int) -> c_int {
    if owned() {
        flags & !(sys::ESP_INTR_FLAG_IRAM as c_int)
    } else {
        flags
    }
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_intr_alloc(source: c_int, flags: c_int, handler: Handler, arg: *mut c_void, out: Handle) -> sys::esp_err_t {
    __real_esp_intr_alloc(source, without_iram(flags), handler, arg, out)
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_intr_alloc_bind(
    source: c_int,
    flags: c_int,
    handler: Handler,
    arg: *mut c_void,
    shared: sys::intr_handle_t,
    out: Handle,
) -> sys::esp_err_t {
    __real_esp_intr_alloc_bind(source, without_iram(flags), handler, arg, shared, out)
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_intr_alloc_intrstatus(
    source: c_int,
    flags: c_int,
    reg: u32,
    mask: u32,
    handler: Handler,
    arg: *mut c_void,
    out: Handle,
) -> sys::esp_err_t {
    __real_esp_intr_alloc_intrstatus(source, without_iram(flags), reg, mask, handler, arg, out)
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_intr_alloc_intrstatus_bind(
    source: c_int,
    flags: c_int,
    reg: u32,
    mask: u32,
    handler: Handler,
    arg: *mut c_void,
    shared: sys::intr_handle_t,
    out: Handle,
) -> sys::esp_err_t {
    __real_esp_intr_alloc_intrstatus_bind(source, without_iram(flags), reg, mask, handler, arg, shared, out)
}
#[no_mangle]
unsafe extern "C" fn __wrap_gpio_install_isr_service(flags: c_int) -> sys::esp_err_t {
    __real_gpio_install_isr_service(without_iram(flags))
}

#[no_mangle]
unsafe extern "C" fn __wrap_pthread_once(once: *mut sys::pthread_once_t, init: Option<unsafe extern "C" fn()>) -> c_int {
    const RUNNING: u32 = 1;
    const DONE: u32 = 2;
    let Some(init) = init.filter(|_| !once.is_null() && (*once).is_initialized != 0) else { return sys::EINVAL as c_int };
    let state = addr_of_mut!((*once).init_executed).cast::<u32>();
    if sys::esp_cpu_compare_and_set(state, 0, RUNNING) {
        init();
        state.write_volatile(DONE);
    }
    while state.read_volatile() == RUNNING {
        sys::vTaskDelay(1);
    }
    0
}
