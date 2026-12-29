use core::ffi::{c_char, c_int, c_void, CStr};
use core::ptr::{addr_of_mut, null_mut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use esp_idf_svc::sys;
use node::recovery::{self, Saved, State, APP_FAULT, RUNNING, STOPPING};
use node::{Past, Tries, CRASH_TAIL};
use proto::WorkloadSpec;

use super::{tasks, ACTIVE};

const MAGIC: u32 = 0x4B33_3255;
const REASON: usize = 160;

#[repr(C)]
struct Record {
    magic: u32,
    key: blobstore::Digest,
    tries: [u32; 2],
    state: AtomicU32,
    ran_ms: u32,
    reason_len: u32,
    reason: [u8; REASON],
    len: u32,
    tail: [u8; CRASH_TAIL],
}

static STOPPED: AtomicBool = AtomicBool::new(false);

#[link_section = ".rtc_noinit"]
static mut RECORD: core::mem::MaybeUninit<Record> = core::mem::MaybeUninit::uninit();

fn record() -> *mut Record {
    addr_of_mut!(RECORD).cast()
}

pub fn crashed() -> bool {
    let crashes = [
        sys::esp_reset_reason_t_ESP_RST_PANIC,
        sys::esp_reset_reason_t_ESP_RST_INT_WDT,
        sys::esp_reset_reason_t_ESP_RST_TASK_WDT,
        sys::esp_reset_reason_t_ESP_RST_WDT,
    ];
    !STOPPED.load(Relaxed) && crashes.contains(&unsafe { sys::esp_reset_reason() })
}

pub fn take() -> Option<Saved> {
    let r = unsafe { &mut *record() };
    if core::mem::take(&mut r.magic) != MAGIC {
        return None;
    }
    let state = State(r.state.load(Relaxed));
    STOPPED.store(state == STOPPING, Relaxed);
    let restarted = unsafe { sys::esp_reset_reason() } == sys::esp_reset_reason_t_ESP_RST_SW;
    let reason = String::from_utf8_lossy(&r.reason[..(r.reason_len as usize).min(REASON)]);
    let outcome = state.outcome(restarted, crashed(), &reason)?;
    let past = Past {
        tries: Tries { restarts: r.tries[0], failures: r.tries[1] },
        ran_ms: r.ran_ms as u64,
        outcome,
        log: String::from_utf8_lossy(&r.tail[..(r.len as usize).min(CRASH_TAIL)]).into_owned(),
    };
    Some((r.key, past))
}

pub fn begin(spec: &WorkloadSpec, tries: Tries) {
    let r = unsafe { &mut *record() };
    r.key = recovery::fingerprint(spec);
    r.tries = [tries.restarts, tries.failures];
    r.state.store(RUNNING.0, Relaxed);
    (r.ran_ms, r.reason_len, r.len) = (0, 0, 0);
    r.magic = MAGIC;
}

pub fn finish(state: State) {
    unsafe { (*record()).state.store(state.0, Relaxed) };
}

pub fn stopping() {
    finish(STOPPING);
    unsafe { (*record()).magic = MAGIC };
}

pub fn progress(ran_ms: u64) {
    unsafe { (*record()).ran_ms = ran_ms as u32 };
}

pub fn log(text: &[u8]) {
    unsafe {
        let r = record();
        (&mut (*r).tail)[..text.len()].copy_from_slice(text);
        (*r).len = text.len() as u32;
    }
}

pub fn explain(parts: &[&[u8]]) {
    unsafe {
        let r = record();
        if (*r).state.load(Relaxed) == STOPPING.0 {
            return;
        }
        finish(APP_FAULT);
        for byte in parts.iter().flat_map(|p| p.iter()) {
            if ((*r).reason_len as usize) < REASON {
                (*r).reason[(*r).reason_len as usize] = *byte;
                (*r).reason_len += 1;
            }
        }
    }
}

extern "C" {
    fn __real_esp_panic_handler(info: *mut Panic);
    static g_panic_abort: bool;
    static g_panic_abort_details: *const c_char;
}

#[repr(C)]
struct Panic {
    core: c_int,
    exception: c_int,
    reason: *const c_char,
    description: *const c_char,
    details: *const c_void,
    state: *const c_void,
    addr: *const c_void,
}

const DEBUG_EXCEPTION: c_int = 0;
const DATA_WATCHPOINT: u32 = 1 << 2;

fn debug_cause() -> u32 {
    let cause: u32;
    unsafe { core::arch::asm!("rsr.debugcause {0}", out(reg) cause) };
    cause
}

#[no_mangle]
unsafe extern "C" fn __wrap_esp_panic_handler(info: *mut Panic) {
    let core = (*info).core;
    let task = if (0..=1).contains(&core) { sys::xTaskGetCurrentTaskHandleForCore(core) } else { null_mut() };
    let code = loader::ESP32_TRUSTED.code;
    let app_pc = ((*info).addr as u32).wrapping_sub(code.start) < code.len;
    if ACTIVE.load(Relaxed) && (tasks::contains(task) || app_pc) {
        let text = |p: *const c_char| if p.is_null() { &b""[..] } else { CStr::from_ptr(p).to_bytes() };
        let mut hex = *b" at 0x00000000";
        let addr = (*info).addr as u32;
        for i in 0..8 {
            hex[6 + i] = b"0123456789abcdef"[(addr >> (28 - i * 4) & 15) as usize];
        }
        if g_panic_abort {
            explain(&[text(g_panic_abort_details)]);
        } else if (*info).exception == DEBUG_EXCEPTION && debug_cause() & DATA_WATCHPOINT != 0 {
            explain(&[b"stack overflow"]);
        } else {
            explain(&[b"crashed: ", text((*info).reason), if addr == 0 { b"" } else { &hex }]);
        }
        let name = if task.is_null() { b"" } else { text(sys::pcTaskGetName(task)) };
        if !name.is_empty() {
            explain(&[b", in task ", name]);
        }
    }
    __real_esp_panic_handler(info)
}
