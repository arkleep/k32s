use std::thread;
use std::time::Duration;

use esp_idf_svc::sys;
use sandbox::{Args, Error, Exit, Fault, Native, Sandbox};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    Exited(u32),
    Fault(Fault),
    Stuck,
}

pub trait Host {
    fn log(&mut self, text: &[u8]);
    fn arg(&self) -> u32;
}

pub fn load(elf: &[u8], flash_offset: u32, ram: u32) -> Result<Native, Error> {
    let plan = loader::plan(elf, &Native::LAYOUT).map_err(Error::BadImage)?;
    Native::new(elf, flash_offset, &plan, ram)
}

pub fn run(workload: &mut Native, host: &mut impl Host) -> End {
    loop {
        if let Some(end) = step(workload, host) {
            return end;
        }
    }
}

pub fn step(workload: &mut Native, host: &mut impl Host) -> Option<End> {
    match workload.enter() {
        Exit::Interrupt => {}
        Exit::Syscall => {
            let args = workload.args();
            if args[0] == 0 {
                return Some(End::Exited(args[1]));
            }
            let result = syscall(&args, host);
            workload.set_result(result);
        }
        Exit::Fault(fault) => return Some(End::Fault(fault)),
        Exit::Stuck => return Some(End::Stuck),
    }
    None
}

fn syscall(args: &Args, host: &mut impl Host) -> u32 {
    match args[0] {
        1 => {
            let bytes: Vec<u8> = args[2..].iter().flat_map(|w| w.to_le_bytes()).collect();
            host.log(&bytes[..(args[1] as usize).min(bytes.len())]);
            0
        }
        2 => {
            thread::sleep(Duration::from_millis(args[1] as u64));
            0
        }
        3 => (unsafe { sys::esp_timer_get_time() } / 1000) as u32,
        4 => host.arg(),
        _ => u32::MAX,
    }
}

pub fn spawn<T: Send + 'static>(name: &'static core::ffi::CStr, f: impl FnOnce() -> T + Send + 'static) -> thread::JoinHandle<T> {
    use esp_idf_svc::hal::{cpu::Core, task::thread::ThreadSpawnConfiguration};
    let config = ThreadSpawnConfiguration { name: Some(name), pin_to_core: Some(Core::Core1), ..Default::default() };
    config.set().expect("thread config");
    let thread = thread::Builder::new().stack_size(6144).spawn(f).expect("no memory for a thread");
    ThreadSpawnConfiguration::default().set().expect("thread config");
    thread
}

pub fn init() {
    spawn(c"sandbox-init", || sandbox::esp32::init().expect("sandbox init")).join().unwrap();
    sys::esp!(unsafe { sys::esp_register_freertos_tick_hook_for_cpu(Some(WATCHDOG), 0) }).expect("tick hook");
}
const WATCHDOG: unsafe extern "C" fn() = sandbox::esp32::watchdog;
