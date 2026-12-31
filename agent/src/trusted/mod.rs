mod callbacks;
mod heap;
mod hooks;
mod network;
mod record;
mod shutdown;
mod tasks;

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use blobstore::Blob;
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;
use loader::{Trusted, ESP32_TRUSTED, TRUSTED_TLS};
use node::{Band, LogBuffer, Share, Throttle, Tries};
use proto::{Restart, WorkloadSpec};
use sandbox::Error;

use crate::flash::Partition;
use crate::workload::{self, now_us};

pub use record::{crashed, take as last_run};
pub use shutdown::reboot;

const TICK: Duration = Duration::from_millis(5);
const SUPERVISOR_PRIORITY: u32 = 22;
const STOP_US: u64 = 10_000_000;
const MAIN_PRIORITY: u32 = 1;

const OWNED: u32 = 1;
const LENT: u32 = 2;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static RETURNED: AtomicBool = AtomicBool::new(false);
static TLS_START: AtomicU32 = AtomicU32::new(0);
static TLS_LEN: AtomicU32 = AtomicU32::new(0);
static LOG: Mutex<Option<Arc<Mutex<LogBuffer>>>> = Mutex::new(None);

core::arch::global_asm!(
    ".section .tbss.k32s_app_tls,\"awT\",@nobits",
    ".global k32s_app_tls",
    ".align 4",
    "k32s_app_tls:",
    ".space {size}",
    ".section .dram1.k32s_app_tls_at,\"aw\",@progbits",
    ".global k32s_app_tls_at",
    ".align 4",
    "k32s_app_tls_at:",
    ".word k32s_app_tls@TPOFF",
    ".text",
    size = const TRUSTED_TLS,
);
extern "C" {
    static k32s_app_tls_at: u32;
}

#[inline(always)]
fn tls() -> *mut u32 {
    let base: u32;
    unsafe {
        core::arch::asm!("rur.threadptr {0}", out(reg) base);
        (base + k32s_app_tls_at) as *mut u32
    }
}

#[inline(always)]
fn owned() -> bool {
    ACTIVE.load(Relaxed) && unsafe { sys::xPortInIsrContext() == 0 && *tls() == OWNED }
}

fn as_agent<T>(f: impl FnOnce() -> T) -> T {
    let was = unsafe { *tls() };
    if was == OWNED {
        unsafe { *tls() = LENT };
    }
    let result = f();
    unsafe { *tls() = was };
    result
}

fn as_app<T>(f: impl FnOnce() -> T) -> T {
    let was = unsafe { *tls() };
    set_owned();
    let result = f();
    unsafe { *tls() = if was == OWNED { OWNED } else { LENT } };
    result
}

fn set_owned() {
    unsafe {
        if *tls() == 0 {
            let (start, len) = (TLS_START.load(Relaxed) as *const u8, TLS_LEN.load(Relaxed) as usize);
            if len != 0 {
                core::ptr::copy_nonoverlapping(start, tls().cast::<u8>().add(4), len);
            }
        }
        *tls() = OWNED;
    }
}

fn say(text: &[u8]) {
    let log = LOG.lock().unwrap().clone();
    if let Some(log) = log {
        log.lock().unwrap().push(text);
    }
}

pub struct App {
    started_us: u64,
    restart: Restart,
    stop: u32,
    deadline: Option<u64>,
}

const FAST_CAPS: u32 = sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_DMA | sys::MALLOC_CAP_8BIT;
const SUPERVISOR_STACK: usize = 6144;

pub fn available_sram() -> u32 {
    let largest = unsafe { sys::heap_caps_get_largest_free_block(FAST_CAPS) };
    largest.saturating_sub(SUPERVISOR_STACK + tasks::GATE_STACK as usize + 2048) as u32
}

pub fn agent_id() -> proto::AgentId {
    let sha = unsafe { (*sys::esp_app_get_description()).app_elf_sha256 };
    proto::AgentId(sha[..8].try_into().unwrap())
}

unsafe extern "C" fn app_main(entry: *mut c_void) {
    let entry: extern "C" fn() = core::mem::transmute(entry);
    entry();
    RETURNED.store(true, Relaxed);
    sys::vTaskDelete(core::ptr::null_mut());
}

fn spawn_app(name: &core::ffi::CStr, stack: u32, entry: u32, code: sys::TaskFunction_t) -> bool {
    let create = || unsafe {
        sys::xTaskCreatePinnedToCore(code, name.as_ptr(), stack, entry as *mut c_void, MAIN_PRIORITY, core::ptr::null_mut(), 1)
    };
    as_app(create) == 1
}

pub fn start(
    partition: Partition,
    blob: &Blob,
    spec: &WorkloadSpec,
    log: Arc<Mutex<LogBuffer>>,
    tries: Tries,
    cpu: Arc<AtomicU32>,
) -> Result<App, String> {
    if ACTIVE.load(Relaxed) {
        log::info!("rebooting to start {} on a clean board", spec.name);
        reboot();
    }
    let elf = partition.map(blob.offset, blob.size).map_err(|e| e.to_string())?;
    let bad = |e: loader::Error| format!("can't start: {e:?}");
    let plan = loader::plan(&elf, &ESP32_TRUSTED).map_err(bad)?;
    let header = Trusted::read(&elf, &plan).map_err(bad)?;
    if proto::AgentId(header.agent) != agent_id() {
        return Err("built for another version of the agent, so run `k32s build` again".into());
    }
    header.check_limits(spec.memory, spec.sram)?;
    let end = ESP32_TRUSTED.data.start + spec.memory;
    let available = available_sram();
    if spec.sram > available {
        return Err(format!("needs {}Ki of internal memory in one piece, {}Ki available", spec.sram / 1024, available / 1024));
    }
    let caps = FAST_CAPS;
    let fast = unsafe { sys::heap_caps_malloc(spec.sram as usize, caps) } as u32;
    if fast == 0 {
        let free = unsafe { sys::heap_caps_get_largest_free_block(caps) } / 1024;
        return Err(format!("needs {}Ki of internal memory in one piece, {free}Ki free", spec.sram / 1024));
    }
    unsafe { sys::esp_log_level_set(c"mmap".as_ptr(), sys::esp_log_level_t_ESP_LOG_NONE) };
    let loaded = sandbox::esp32::load_trusted(&elf, partition.address() + blob.offset, &plan, spec.memory);
    unsafe { sys::esp_log_level_set(c"mmap".as_ptr(), sys::esp_log_level_t_ESP_LOG_INFO) };
    if let Err(e) = loaded {
        unsafe { sys::heap_caps_free(fast as *mut c_void) };
        return Err(match e {
            Error::NoMemory => "no free memory".into(),
            e => format!("can't start: {e:?}"),
        });
    }
    drop(elf);
    record::begin(spec, tries);
    log.lock().unwrap().mirror(record::log);
    *LOG.lock().unwrap() = Some(log);
    TLS_START.store(header.tls, Relaxed);
    TLS_LEN.store(header.tls_len, Relaxed);
    let heaps = unsafe { heap::add(heap::Kind::Slow, header.heap, end) && heap::add(heap::Kind::Fast, fast, fast + spec.sram) };
    if !heaps {
        shutdown::finish(node::recovery::START_FAILED);
    }
    network::init();
    ACTIVE.store(true, Relaxed);
    let throttle = Throttle::new(spec.cpu_request, spec.cpu_limit, now_us());
    let share = Share::new(spec.cpu_request, now_us());
    let ready = crate::queue::Queue::default();
    let started = ready.clone();
    let supervisor = workload::try_spawn_on(Core::Core1, SUPERVISOR_PRIORITY, c"supervisor", SUPERVISOR_STACK, move || {
        let Some(gate) = tasks::Gate::new() else {
            started.send(false);
            return;
        };
        if !spawn_app(c"main", header.stack, plan.entry, Some(app_main)) {
            say(b"k32s: failed to create main task, check limits.sram\n");
            started.send(false);
            return;
        }
        started.send(true);
        drop(started);
        supervise(throttle, share, cpu, gate)
    });
    if supervisor.is_err() || !ready.recv() {
        shutdown::finish(node::recovery::START_FAILED);
    }
    Ok(App { started_us: now_us(), restart: spec.restart, stop: header.stop, deadline: None })
}

impl App {
    pub fn tick(&mut self, stopping: bool) {
        record::progress((now_us() - self.started_us) / 1000);

        if stopping {
            if self.deadline.is_none() {
                record::stopping();
                let asked = self.stop != 0 && spawn_app(c"stop", 4096, self.stop, Some(ask));
                self.deadline = Some(now_us() + if asked { STOP_US } else { 0 });
            }
            if (RETURNED.load(Relaxed) && tasks::count() == 0) || self.deadline.is_some_and(|deadline| now_us() >= deadline) {
                reboot();
            }
        } else if let Some(result) = node::recovery::completion(self.restart, RETURNED.load(Relaxed), tasks::count()) {
            shutdown::finish(result);
        }
    }
}

unsafe extern "C" fn ask(stop: *mut c_void) {
    let stop: extern "C" fn() = core::mem::transmute(stop);
    stop();
    sys::vTaskDelete(core::ptr::null_mut());
}

fn supervise(mut throttle: Throttle, mut share: Share, cpu: Arc<AtomicU32>, gate: tasks::Gate) {
    let mut warned = 0;
    loop {
        thread::sleep(TICK);
        let spent = tasks::spent_us();
        cpu.fetch_add(spent as u32, Relaxed);
        let time = now_us();
        let now = share.owed(time, spent);
        gate.apply(now, matches!(throttle.charge(time, spent), Band::Paused { .. }));
        let new = heap::EXHAUSTED.load(Relaxed) & !warned;
        warned |= new;
        if new & 1 != 0 {
            say(b"k32s: out of memory, so an allocation failed. Raise limits.memory\n");
        }
        if new & 2 != 0 {
            say(b"k32s: out of internal memory, so an allocation failed. Raise limits.sram\n");
        }
    }
}
