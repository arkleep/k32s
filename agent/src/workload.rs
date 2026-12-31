use std::ffi::CStr;
use std::thread::{self, JoinHandle};

use esp_idf_svc::hal::{cpu::Core, task::thread::ThreadSpawnConfiguration};
use esp_idf_svc::sys;
use sandbox::{Args, Error, Exit, Fault, Native, Sandbox};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    Exited(u32),
    Fault(Fault),
    Stuck,
}

pub enum Step {
    Continue,
    Sleep(u32),
    End(End),
}

pub const REFUSED: u32 = u32::MAX;

pub trait Host {
    fn log(&mut self, text: &[u8]);
    fn arg(&self) -> u32;
    fn pin_mode(&mut self, _pin: u32, _output: bool) -> u32 {
        REFUSED
    }
    fn pin_set(&mut self, _pin: u32, _high: bool) -> u32 {
        REFUSED
    }
    fn pin_get(&mut self, _pin: u32) -> u32 {
        REFUSED
    }
}

pub fn load(elf: &[u8], flash_offset: u32, ram: u32, packed: bool) -> Result<Native, Error> {
    let plan = loader::plan(elf, &Native::LAYOUT).map_err(Error::BadImage)?;
    if plan.packed() != packed {
        return Err(Error::BadImage(loader::Error::Misaligned));
    }
    Native::new(elf, flash_offset, &plan, ram)
}

pub fn now_us() -> u64 {
    unsafe { sys::esp_timer_get_time() as u64 }
}

pub fn step(workload: &mut Native, host: &mut impl Host) -> Step {
    match workload.enter() {
        Exit::Interrupt => Step::Continue,
        Exit::Syscall => syscall(workload, host),
        Exit::Fault(fault) => Step::End(End::Fault(fault)),
        Exit::Stuck => Step::End(End::Stuck),
    }
}

fn syscall(workload: &mut Native, host: &mut impl Host) -> Step {
    let args = workload.args();
    let result = match args[0] {
        0 => return Step::End(End::Exited(args[1])),
        1 => {
            let (bytes, len) = log_text(&args);
            host.log(&bytes[..len]);
            0
        }
        2 => {
            workload.set_result(0);
            return Step::Sleep(args[1]);
        }
        3 => (now_us() / 1000) as u32,
        4 => host.arg(),
        5 => host.pin_mode(args[1], args[2] != 0),
        6 => host.pin_set(args[1], args[2] != 0),
        7 => host.pin_get(args[1]),
        _ => REFUSED,
    };
    workload.set_result(result);
    Step::Continue
}

fn log_text(args: &Args) -> ([u8; 32], usize) {
    let mut bytes = [0; 32];
    for (to, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&args[2..]) {
        to.copy_from_slice(&word.to_le_bytes());
    }
    (bytes, (args[1] as usize).min(32))
}

#[cfg(feature = "selftest")]
impl Step {
    pub fn end(self) -> Option<End> {
        match self {
            Step::Continue => None,
            Step::Sleep(ms) => {
                thread::sleep(std::time::Duration::from_millis(ms as u64));
                None
            }
            Step::End(end) => Some(end),
        }
    }
}

#[cfg(feature = "selftest")]
pub fn run(workload: &mut Native, host: &mut impl Host) -> End {
    loop {
        if let Some(end) = step(workload, host).end() {
            return end;
        }
    }
}

pub const GUARANTEED_PRIORITY: u32 = 12;
#[cfg(not(feature = "selftest"))]
pub const AGENT_PRIORITY: u32 = 5;

pub fn spawn<T: Send + 'static>(name: &'static CStr, f: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    spawn_on(Core::Core1, GUARANTEED_PRIORITY, name, 6144, f)
}

pub fn spawn_on<T: Send + 'static>(
    core: Core,
    priority: u32,
    name: &'static CStr,
    stack: usize,
    f: impl FnOnce() -> T + Send + 'static,
) -> JoinHandle<T> {
    try_spawn_on(core, priority, name, stack, f).expect("no memory for a thread")
}

pub fn try_spawn_on<T: Send + 'static>(
    core: Core,
    priority: u32,
    name: &'static CStr,
    stack: usize,
    f: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<JoinHandle<T>> {
    let config = ThreadSpawnConfiguration { name: Some(name), pin_to_core: Some(core), priority: priority as _, ..Default::default() };
    config.set().expect("thread config");
    let thread = thread::Builder::new().stack_size(stack).spawn(f);
    ThreadSpawnConfiguration::default().set().expect("thread config");
    thread
}

pub fn init() {
    spawn(c"sandbox-init", || sandbox::esp32::init().expect("sandbox init")).join().unwrap();
    sys::esp!(unsafe { sys::esp_register_freertos_tick_hook_for_cpu(Some(WATCHDOG), 0) }).expect("tick hook");
}
const WATCHDOG: unsafe extern "C" fn() = sandbox::esp32::watchdog;
