use core::ffi::{c_char, c_void};
use core::ptr::null_mut;
use std::sync::Mutex;

use esp_idf_svc::sys;

use super::{as_agent, as_app, owned};

type Base = sys::esp_event_base_t;
type Handler = unsafe extern "C" fn(*mut c_void, Base, i32, *mut c_void);
type Instance = sys::esp_event_handler_instance_t;

extern "C" {
    fn __real_esp_event_handler_register(base: Base, id: i32, code: Option<Handler>, arg: *mut c_void) -> sys::esp_err_t;
    fn __real_esp_event_handler_unregister(base: Base, id: i32, code: Option<Handler>) -> sys::esp_err_t;
    fn __real_esp_event_handler_instance_register(
        base: Base, id: i32, code: Option<Handler>, arg: *mut c_void, out: *mut Instance,
    ) -> sys::esp_err_t;
    fn __real_esp_event_handler_instance_unregister(base: Base, id: i32, instance: Instance) -> sys::esp_err_t;
    fn __real_esp_timer_create(args: *const sys::esp_timer_create_args_t, out: *mut sys::esp_timer_handle_t) -> sys::esp_err_t;
    fn __real_esp_timer_delete(timer: sys::esp_timer_handle_t) -> sys::esp_err_t;
    fn __real_xTimerCreate(
        name: *const c_char, period: u32, reload: i32, id: *mut c_void, code: sys::TimerCallbackFunction_t,
    ) -> sys::TimerHandle_t;
    fn __real_xTimerCreateStatic(
        name: *const c_char, period: u32, reload: i32, id: *mut c_void, code: sys::TimerCallbackFunction_t, buffer: *mut sys::StaticTimer_t,
    ) -> sys::TimerHandle_t;
}

#[derive(Clone, Copy)]
struct Call<Code> {
    code: Code,
    arg: *mut c_void,
}

struct Listener {
    base: Base,
    id: i32,
    call: *mut Call<Handler>,
    instance: Instance,
    named: bool,
}

type TimerCode = unsafe extern "C" fn(*mut c_void);
type SoftTimerCode = unsafe extern "C" fn(sys::TimerHandle_t);

struct Callbacks {
    listeners: Vec<Listener>,
    timers: Vec<(sys::esp_timer_handle_t, *mut Call<TimerCode>)>,
    soft_timers: Vec<(sys::TimerHandle_t, SoftTimerCode)>,
}
unsafe impl Send for Callbacks {}

static CALLBACKS: Mutex<Callbacks> = Mutex::new(Callbacks { listeners: Vec::new(), timers: Vec::new(), soft_timers: Vec::new() });

fn with<T>(f: impl FnOnce(&mut Callbacks) -> T) -> T {
    as_agent(|| f(&mut CALLBACKS.lock().unwrap()))
}

unsafe extern "C" fn on_event(call: *mut c_void, base: Base, id: i32, data: *mut c_void) {
    let Call { code, arg } = *call.cast::<Call<Handler>>();
    as_app(|| code(arg, base, id, data));
}

pub unsafe fn deliver(base: Base, id: i32, data: *mut c_void) {
    let wanted = |l: &&Listener| l.base == base && (l.id == id || l.id == sys::ESP_EVENT_ANY_ID);
    let calls: Vec<Call<Handler>> = with(|c| c.listeners.iter().filter(wanted).map(|l| *l.call).collect());
    for Call { code, arg } in calls {
        as_app(|| code(arg, base, id, data));
    }
}

unsafe fn listen(base: Base, id: i32, code: Handler, arg: *mut c_void, out: *mut Instance) -> sys::esp_err_t {
    let known = |l: &&Listener| l.named && l.base == base && l.id == id && (*l.call).code as usize == code as usize;
    if out.is_null() && with(|c| c.listeners.iter().find(known).map(|l| (*l.call).arg = arg).is_some()) {
        return sys::ESP_OK;
    }
    let call = as_agent(|| Box::into_raw(Box::new(Call { code, arg })));
    let mut instance = null_mut();
    let result = as_agent(|| __real_esp_event_handler_instance_register(base, id, Some(on_event), call.cast(), &mut instance));
    if result != sys::ESP_OK {
        as_agent(|| drop(Box::from_raw(call)));
        return result;
    }
    with(|c| c.listeners.push(Listener { base, id, call, instance, named: out.is_null() }));
    if !out.is_null() {
        *out = instance;
    }
    result
}

unsafe fn forget(base: Base, id: i32, found: impl FnMut(&Listener) -> bool) -> Option<sys::esp_err_t> {
    let listener = with(|c| c.listeners.iter().position(found).map(|i| c.listeners.remove(i)))?;
    let result = __real_esp_event_handler_instance_unregister(base, id, listener.instance);
    as_agent(|| drop(Box::from_raw(listener.call)));
    Some(result)
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_event_handler_register(base: Base, id: i32, code: Option<Handler>, arg: *mut c_void) -> sys::esp_err_t {
    match code {
        Some(code) if owned() => listen(base, id, code, arg, null_mut()),
        _ => __real_esp_event_handler_register(base, id, code, arg),
    }
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_event_handler_instance_register(
    base: Base, id: i32, code: Option<Handler>, arg: *mut c_void, out: *mut Instance,
) -> sys::esp_err_t {
    match code {
        Some(code) if owned() => {
            let mut unused = null_mut();
            listen(base, id, code, arg, if out.is_null() { &mut unused } else { out })
        }
        _ => __real_esp_event_handler_instance_register(base, id, code, arg, out),
    }
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_event_handler_unregister(base: Base, id: i32, code: Option<Handler>) -> sys::esp_err_t {
    let same = |l: &Listener| l.named && l.base == base && l.id == id && Some((*l.call).code as usize) == code.map(|c| c as usize);
    let known = if owned() { forget(base, id, same) } else { None };
    known.unwrap_or_else(|| __real_esp_event_handler_unregister(base, id, code))
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_event_handler_instance_unregister(base: Base, id: i32, instance: Instance) -> sys::esp_err_t {
    let known = if owned() { forget(base, id, |l| l.instance == instance) } else { None };
    known.unwrap_or_else(|| __real_esp_event_handler_instance_unregister(base, id, instance))
}

unsafe extern "C" fn on_timer(call: *mut c_void) {
    let Call { code, arg } = *call.cast::<Call<TimerCode>>();
    as_app(|| code(arg));
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_timer_create(args: *const sys::esp_timer_create_args_t, out: *mut sys::esp_timer_handle_t) -> sys::esp_err_t {
    let code = if !args.is_null() && !out.is_null() && owned() { (*args).callback } else { None };
    let Some(code) = code.filter(|_| (*args).dispatch_method == sys::esp_timer_dispatch_t_ESP_TIMER_TASK) else {
        return __real_esp_timer_create(args, out);
    };
    let call = as_agent(|| Box::into_raw(Box::new(Call { code, arg: (*args).arg })));
    let mine = sys::esp_timer_create_args_t { callback: Some(on_timer), arg: call.cast(), ..*args };
    let result = __real_esp_timer_create(&mine, out);
    if result == sys::ESP_OK {
        with(|c| c.timers.push((*out, call)));
    } else {
        as_agent(|| drop(Box::from_raw(call)));
    }
    result
}
#[no_mangle]
unsafe extern "C" fn __wrap_esp_timer_delete(timer: sys::esp_timer_handle_t) -> sys::esp_err_t {
    let result = __real_esp_timer_delete(timer);
    if result == sys::ESP_OK && owned() {
        with(|c| {
            if let Some(i) = c.timers.iter().position(|(t, _)| *t == timer) {
                drop(Box::from_raw(c.timers.remove(i).1));
            }
        });
    }
    result
}

unsafe extern "C" fn on_soft_timer(timer: sys::TimerHandle_t) {
    if let Some(code) = with(|c| c.soft_timers.iter().find(|(t, _)| *t == timer).map(|(_, code)| *code)) {
        as_app(|| code(timer));
    }
}
unsafe fn soft_timer(code: sys::TimerCallbackFunction_t, make: impl FnOnce(sys::TimerCallbackFunction_t) -> sys::TimerHandle_t) -> sys::TimerHandle_t {
    let Some(code) = code.filter(|_| owned()) else { return make(code) };
    let timer = make(Some(on_soft_timer));
    if !timer.is_null() {
        with(|c| {
            c.soft_timers.retain(|(t, _)| *t != timer);
            c.soft_timers.push((timer, code));
        });
    }
    timer
}
#[no_mangle]
unsafe extern "C" fn __wrap_xTimerCreate(
    name: *const c_char, period: u32, reload: i32, id: *mut c_void, code: sys::TimerCallbackFunction_t,
) -> sys::TimerHandle_t {
    soft_timer(code, |code| __real_xTimerCreate(name, period, reload, id, code))
}
#[no_mangle]
unsafe extern "C" fn __wrap_xTimerCreateStatic(
    name: *const c_char, period: u32, reload: i32, id: *mut c_void, code: sys::TimerCallbackFunction_t, buffer: *mut sys::StaticTimer_t,
) -> sys::TimerHandle_t {
    soft_timer(code, |code| __real_xTimerCreateStatic(name, period, reload, id, code, buffer))
}
