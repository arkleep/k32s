use core::ffi::{c_char, c_void};
use core::ptr::null_mut;
use std::sync::Mutex;

use esp_idf_svc::sys;

use super::{as_agent, owned, set_owned, ACTIVE};
use core::sync::atomic::AtomicU32;
use core::sync::atomic::Ordering::Relaxed;
use node::trusted::{priority, rank, GATE};

const MAX: usize = 32;
static HANDLES: [AtomicU32; MAX] = [const { AtomicU32::new(0) }; MAX];

pub fn contains(task: sys::TaskHandle_t) -> bool {
    !task.is_null() && HANDLES.iter().any(|entry| entry.load(Relaxed) == task as u32)
}

extern "C" {
    pub fn __real_xTaskCreatePinnedToCore(
        code: sys::TaskFunction_t,
        name: *const c_char,
        stack: u32,
        arg: *mut c_void,
        priority: u32,
        out: *mut sys::TaskHandle_t,
        core: i32,
    ) -> i32;
    pub fn __real_xTaskCreateStaticPinnedToCore(
        code: sys::TaskFunction_t,
        name: *const c_char,
        stack: u32,
        arg: *mut c_void,
        priority: u32,
        buffer: *mut u8,
        tcb: *mut sys::StaticTask_t,
        core: i32,
    ) -> sys::TaskHandle_t;
    pub fn __real_prvTaskCreateDynamicPinnedToCoreWithCaps(
        code: sys::TaskFunction_t,
        name: *const c_char,
        stack: u32,
        arg: *mut c_void,
        priority: u32,
        core: i32,
        caps: u32,
        out: *mut sys::TaskHandle_t,
    ) -> i32;
    pub fn __real_vTaskDelete(task: sys::TaskHandle_t);
}

struct Task {
    handle: sys::TaskHandle_t,
    wanted: u32,
    given: u32,
    seen_us: u64,
    slot: usize,
}

struct Tasks {
    list: Vec<Task>,
    unread_us: u64,
    within: bool,
    paused: bool,
}
unsafe impl Send for Tasks {}

static TASKS: Mutex<Tasks> = Mutex::new(Tasks { list: Vec::new(), unread_us: 0, within: true, paused: false });

struct Start {
    code: sys::TaskFunction_t,
    arg: *mut c_void,
}

fn with<T>(f: impl FnOnce(&mut Tasks) -> T) -> T {
    as_agent(|| f(&mut TASKS.lock().unwrap()))
}

fn info(task: sys::TaskHandle_t) -> sys::TaskStatus_t {
    let mut info = Default::default();
    unsafe { sys::vTaskGetInfo(task, &mut info, 0, sys::eTaskState_eReady) };
    info
}

fn holds_mutex(task: sys::TaskHandle_t) -> bool {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*task.cast::<sys::StaticTask_t>()).uxDummy12[1])) != 0 }
}

fn or_current(task: sys::TaskHandle_t) -> sys::TaskHandle_t {
    if task.is_null() {
        unsafe { sys::xTaskGetCurrentTaskHandle() }
    } else {
        task
    }
}

impl Tasks {
    fn level(&self, wanted: u32, mutex: bool) -> Option<u32> {
        let rank = rank(self.list.iter().map(|t| t.wanted), wanted)?;
        Some(priority(rank, self.within, self.paused, mutex))
    }

    fn balance(&mut self) {
        for i in 0..self.list.len() {
            let task = &self.list[i];
            let level = self.level(task.wanted, self.paused && holds_mutex(task.handle)).unwrap();
            let task = &mut self.list[i];
            if task.given != level {
                task.given = level;
                unsafe { sys::vTaskPrioritySet(task.handle, level) };
            }
        }
    }

    fn charge(&mut self, i: usize) {
        let now = info(self.list[i].handle).ulRunTimeCounter;
        self.unread_us += now - self.list[i].seen_us;
        self.list[i].seen_us = now;
    }
}

unsafe extern "C" fn enter(start: *mut c_void) {
    let Start { code, arg } = *Box::from_raw(start.cast::<Start>());
    set_owned();
    code.unwrap()(arg);
}

pub unsafe fn create(
    code: sys::TaskFunction_t,
    arg: *mut c_void,
    priority: u32,
    real: impl FnOnce(sys::TaskFunction_t, *mut c_void, u32) -> sys::TaskHandle_t,
) -> sys::TaskHandle_t {
    let start = as_agent(|| Box::into_raw(Box::new(Start { code, arg })));
    let mut tasks = as_agent(|| TASKS.lock().unwrap());
    let mut handle = null_mut();
    if let Some(level) = tasks.level(priority, false).filter(|_| tasks.list.len() < MAX) {
        as_agent(|| tasks.list.reserve(1));
        sys::vTaskSuspendAll();
        handle = real(Some(enter), start.cast(), level);
        if !handle.is_null() {
            let slot = HANDLES.iter().position(|entry| entry.load(Relaxed) == 0).unwrap();
            HANDLES[slot].store(handle as u32, Relaxed);
            tasks.list.push(Task { handle, wanted: priority, given: level, seen_us: 0, slot });
        }
        sys::xTaskResumeAll();
    }
    as_agent(|| {
        if handle.is_null() {
            drop(Box::from_raw(start));
        } else {
            tasks.balance();
        }
        drop(tasks);
    });
    handle
}

pub fn remove(task: sys::TaskHandle_t) {
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let task = or_current(task);
    with(|t| {
        if let Some(i) = t.list.iter().position(|t| t.handle == task) {
            t.charge(i);
            let removed = t.list.remove(i);
            HANDLES[removed.slot].store(0, Relaxed);
            t.balance();
        }
    })
}

pub fn set_wanted(task: sys::TaskHandle_t, priority: u32) -> bool {
    if !ACTIVE.load(Relaxed) {
        return false;
    }
    let task = or_current(task);
    with(|t| {
        let Some(index) = t.list.iter().position(|t| t.handle == task) else { return false };
        let others = t.list.iter().filter(|t| t.handle != task).map(|t| t.wanted);
        if rank(others, priority).is_some() {
            t.list[index].wanted = priority;
            t.balance();
        } else {
            super::say(b"k32s: at most nine distinct task priorities, priority unchanged\n");
        }
        true
    })
}

pub fn wanted(task: sys::TaskHandle_t) -> Option<u32> {
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    let task = or_current(task);
    with(|t| t.list.iter().find(|t| t.handle == task).map(|t| t.wanted))
}

pub fn count() -> usize {
    with(|t| t.list.len())
}

pub fn spent_us() -> u64 {
    with(|t| {
        (0..t.list.len()).for_each(|i| t.charge(i));
        core::mem::take(&mut t.unread_us)
    })
}

unsafe extern "C" fn wait_for_interrupt(_: *mut c_void) {
    loop {
        core::arch::asm!("waiti 0");
    }
}

pub const GATE_STACK: u32 = 2048;

pub struct Gate(sys::TaskHandle_t);

impl Gate {
    pub fn new() -> Option<Self> {
        let mut handle = null_mut();
        unsafe {
            if __real_xTaskCreatePinnedToCore(Some(wait_for_interrupt), c"quota".as_ptr(), GATE_STACK, null_mut(), GATE, &mut handle, 1)
                != 1
            {
                return None;
            }
            sys::vTaskSuspend(handle);
        }
        Some(Self(handle))
    }

    pub fn apply(&self, within: bool, paused: bool) {
        with(|t| {
            let changed = paused != t.paused;
            if changed || paused || t.within != within {
                t.paused = paused;
                t.within = within;
                t.balance();
            }
            if changed {
                unsafe {
                    if paused {
                        sys::vTaskResume(self.0)
                    } else {
                        sys::vTaskSuspend(self.0)
                    }
                }
            }
        });
    }
}

const INTERNAL_RAM: core::ops::Range<u32> = 0x3FFA_E000..0x4000_0000;

unsafe fn dynamic(
    code: sys::TaskFunction_t,
    arg: *mut c_void,
    priority: u32,
    out: *mut sys::TaskHandle_t,
    make: impl FnOnce(sys::TaskFunction_t, *mut c_void, u32, *mut sys::TaskHandle_t) -> i32,
) -> i32 {
    let mut local = null_mut();
    let out = if out.is_null() { &mut local } else { out };
    let made = create(code, arg, priority, |entry, param, level| if make(entry, param, level, out) == 1 { *out } else { null_mut() });
    if made.is_null() {
        sys::errCOULD_NOT_ALLOCATE_REQUIRED_MEMORY
    } else {
        1
    }
}

#[no_mangle]
unsafe extern "C" fn __wrap_xTaskCreatePinnedToCore(
    code: sys::TaskFunction_t,
    name: *const c_char,
    stack: u32,
    arg: *mut c_void,
    priority: u32,
    out: *mut sys::TaskHandle_t,
    core: i32,
) -> i32 {
    if !owned() {
        return __real_xTaskCreatePinnedToCore(code, name, stack, arg, priority, out, core);
    }
    dynamic(code, arg, priority, out, |code, arg, priority, out| __real_xTaskCreatePinnedToCore(code, name, stack, arg, priority, out, 1))
}

#[no_mangle]
unsafe extern "C" fn __wrap_prvTaskCreateDynamicPinnedToCoreWithCaps(
    code: sys::TaskFunction_t,
    name: *const c_char,
    stack: u32,
    arg: *mut c_void,
    priority: u32,
    core: i32,
    caps: u32,
    out: *mut sys::TaskHandle_t,
) -> i32 {
    if !owned() {
        return __real_prvTaskCreateDynamicPinnedToCoreWithCaps(code, name, stack, arg, priority, core, caps, out);
    }
    dynamic(code, arg, priority, out, |code, arg, priority, out| {
        __real_prvTaskCreateDynamicPinnedToCoreWithCaps(code, name, stack, arg, priority, 1, caps, out)
    })
}

#[no_mangle]
unsafe extern "C" fn __wrap_xTaskCreateStaticPinnedToCore(
    code: sys::TaskFunction_t,
    name: *const c_char,
    stack: u32,
    arg: *mut c_void,
    priority: u32,
    buffer: *mut u8,
    tcb: *mut sys::StaticTask_t,
    core: i32,
) -> sys::TaskHandle_t {
    if !owned() {
        return __real_xTaskCreateStaticPinnedToCore(code, name, stack, arg, priority, buffer, tcb, core);
    }
    let internal = INTERNAL_RAM.contains(&(tcb as u32));
    let size = core::mem::size_of::<sys::StaticTask_t>();
    let tcb = if internal { tcb } else { sys::heap_caps_malloc(size, sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT).cast() };
    if tcb.is_null() {
        return null_mut();
    }
    let made = create(code, arg, priority, |code, arg, priority| {
        __real_xTaskCreateStaticPinnedToCore(code, name, stack, arg, priority, buffer, tcb, 1)
    });
    if made.is_null() && !internal {
        sys::heap_caps_free(tcb.cast());
    }
    made
}

#[no_mangle]
unsafe extern "C" fn __wrap_vTaskDelete(task: sys::TaskHandle_t) {
    remove(task);
    __real_vTaskDelete(task)
}

#[no_mangle]
unsafe extern "C" fn __wrap_vTaskPrioritySet(task: sys::TaskHandle_t, priority: u32) {
    if !set_wanted(task, priority) {
        sys::vTaskPrioritySet(task, priority)
    }
}

#[no_mangle]
unsafe extern "C" fn __wrap_uxTaskPriorityGet(task: sys::TaskHandle_t) -> u32 {
    wanted(task).unwrap_or_else(|| sys::uxTaskPriorityGet(task))
}
