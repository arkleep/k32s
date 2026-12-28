use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use esp_idf_svc::sys;
use sandbox::{Exit, Native, Sandbox};

use crate::workload::{self, End, Host};

const BLOBS: u32 = 0x19_0000;
const SLOT: usize = 0x2_0000;

static STEADY_LINES: AtomicU32 = AtomicU32::new(0);
static STEADY_BROKEN: AtomicU32 = AtomicU32::new(0);
static SCANS: AtomicU32 = AtomicU32::new(0);

struct Output {
    name: &'static str,
    arg: u32,
    line: Vec<u8>,
    last: String,
}
impl Output {
    fn new(name: &'static str, arg: u32) -> Self {
        Output { name, arg, line: Vec::new(), last: String::new() }
    }
}
impl Host for Output {
    fn log(&mut self, text: &[u8]) {
        for b in text {
            if *b != b'\n' {
                self.line.push(*b);
                continue;
            }
            self.last = String::from_utf8_lossy(&self.line).into_owned();
            self.line.clear();
            if self.name == "steady" {
                STEADY_LINES.fetch_add(1, Relaxed);
                STEADY_BROKEN.fetch_add(self.last.contains("BROKEN") as u32, Relaxed);
            }
            println!("[{}] {}", self.name, self.last);
        }
    }
    fn arg(&self) -> u32 {
        self.arg
    }
}

fn blob(index: usize) -> (&'static [u8], u32) {
    unsafe {
        let blobs = sys::esp_partition_find_first(1, 0x40, c"blobs".as_ptr());
        let (mut data, mut handle) = (core::ptr::null(), 0);
        sys::esp!(sys::esp_partition_mmap(blobs, index * SLOT, SLOT, 0, &mut data, &mut handle)).expect("map blob");
        (core::slice::from_raw_parts(data.cast(), SLOT), BLOBS + (index * SLOT) as u32)
    }
}

enum Expect {
    Runs,
    Fault,
    Stuck,
    Loops,
    Anything,
}

pub fn run() {
    use Expect::*;
    let rules = [
        (0, "does nothing wrong", Runs),
        (1, "writes PSRAM it doesn't own", Anything),
        (2, "writes all kernel data RAM", Runs),
        (3, "writes MMU tables and process ID controller", Runs),
        (4, "writes GPIO and every peripheral", Runs),
        (5, "writes peripherals through 0x60000000", Runs),
        (6, "writes kernel code", Runs),
        (7, "null pointer", Fault),
        (8, "jumps to 0", Fault),
        (9, "jumps into kernel code", Fault),
        (10, "jumps into its data", Fault),
        (11, "illegal instruction", Fault),
        (12, "divides by zero", Fault),
        (13, "wild stack pointer", Fault),
        (14, "stack in kernel memory", Fault),
        (18, "debug instruction", Fault),
        (15, "loops forever", Loops),
        (16, "masks interrupts", Stuck),
        (17, "masks interrupts and moves the vectors", Stuck),
        (0, "still works after all that", Runs),
    ];

    workload::init();
    let (elf, offset) = blob(0);
    workload::spawn(c"steady", move || {
        let mut steady = workload::load(elf, offset, 64 * 1024).expect("load steady");
        println!("steady ended: {:?}", workload::run(&mut steady, &mut Output::new("steady", 0)));
        STEADY_BROKEN.fetch_add(1, Relaxed);
    });
    std::thread::sleep(Duration::from_millis(300));

    let mut failed = 0;
    let planted = Planted::new();
    for (rule, name, expect) in rules.iter().chain(&rules) {
        let rule = *rule;
        let (elf, offset) = blob(1);
        let (lines, scans) = (STEADY_LINES.load(Relaxed), SCANS.load(Relaxed));
        let started = Instant::now();
        let end = workload::spawn(c"misbehave", move || {
            let mut bad = workload::load(elf, offset, 32 * 1024).expect("load misbehave");
            run_for(&mut bad, &mut Output::new("misbehave", rule), Duration::from_millis(1500))
        });
        let end = end.join().unwrap();
        let took = started.elapsed().as_millis();
        std::thread::sleep(Duration::from_millis(700));
        let ok = match expect {
            Runs => end == Some(End::Exited(0)),
            Fault => matches!(end, Some(End::Fault(_))),
            Stuck => end == Some(End::Stuck),
            Anything => true,
            Loops => end.is_none(),
        };
        let progress = STEADY_LINES.load(Relaxed) - lines;
        let pass = ok && progress > 0 && STEADY_BROKEN.load(Relaxed) == 0 && planted.intact();
        failed += !pass as u32;
        println!(
            "RESULT {} {name}: {end:x?} in {took} ms, steady +{progress}, scans +{}",
            if pass { "PASS" } else { "FAIL" },
            SCANS.load(Relaxed) - scans
        );
    }
    workload::spawn(c"cost", cost).join().unwrap();
    println!("RESULT {} {failed} failed, {} Wi-Fi scans", if failed == 0 { "PASS" } else { "FAIL" }, SCANS.load(Relaxed));
    println!("\nDONE");
}

struct Planted {
    psram: &'static mut [u32],
    internal: &'static mut [u32],
    gpio: [u32; 2],
}
fn gpio() -> [u32; 2] {
    [0x3FF4_4004, 0x3FF4_4020].map(|reg: usize| unsafe { (reg as *const u32).read_volatile() })
}
impl Planted {
    const VALUE: u32 = 0x600D_600D;
    fn new() -> Self {
        let fill = |caps| unsafe {
            let at = sys::heap_caps_malloc(16384, caps) as *mut u32;
            assert!(!at.is_null());
            let words = core::slice::from_raw_parts_mut(at, 4096);
            words.fill(Self::VALUE);
            words
        };
        unsafe {
            (0x3FF4_4008 as *mut u32).write_volatile(1 << 25);
            (0x3FF4_4024 as *mut u32).write_volatile(1 << 25);
        }
        let gpio = gpio();
        println!("INFO planted GPIO outputs {gpio:x?}");
        assert!(gpio.iter().all(|reg| reg & 1 << 25 != 0));
        Planted { psram: fill(sys::MALLOC_CAP_SPIRAM), internal: fill(sys::MALLOC_CAP_INTERNAL), gpio }
    }
    fn intact(&self) -> bool {
        unsafe { esp_psram_extram_writeback_cache() };
        let ram = self.psram.iter().chain(self.internal.iter()).all(|w| unsafe { core::ptr::read_volatile(w) } == Self::VALUE);
        let gpio = gpio() == self.gpio;
        if !(ram && gpio) {
            println!("planted values changed: ram intact {ram}, gpio intact {gpio}");
        }
        ram && gpio
    }
}

fn run_for(workload: &mut Native, host: &mut impl Host, time: Duration) -> Option<End> {
    let started = Instant::now();
    while started.elapsed() < time {
        if let Some(end) = workload::step(workload, host).end() {
            return Some(end);
        }
    }
    None
}

extern "C" {
    fn esp_psram_extram_writeback_cache();
    fn xthal_get_ccount() -> u32;
}

fn cost() {
    let (elf, offset) = blob(1);
    let mut busy = workload::load(elf, offset, 32 * 1024).expect("load misbehave");
    busy.enter();
    busy.set_result(19);
    let mut spent: Vec<u32> = (0..1000)
        .map(|_| {
            let start = unsafe { xthal_get_ccount() };
            let exit = busy.enter();
            let end = unsafe { xthal_get_ccount() };
            if exit == Exit::Syscall { end.wrapping_sub(start) } else { u32::MAX }
        })
        .filter(|cycles| *cycles != u32::MAX)
        .collect();
    spent.sort();
    println!("INFO system call round trip: best {}, median {}, worst {} cycles at 160 MHz", spent[0], spent[spent.len() / 2], spent[spent.len() - 1]);
}

pub fn scan_wifi() {
    use esp_idf_svc::{eventloop::EspSystemEventLoop, hal::peripherals::Peripherals, nvs::EspDefaultNvsPartition, wifi::*};
    let modem = Peripherals::take().unwrap().modem;
    let nvs = EspDefaultNvsPartition::take().unwrap();
    let mut wifi = EspWifi::new(modem, EspSystemEventLoop::take().unwrap(), Some(nvs)).expect("wifi");
    wifi.set_configuration(&Configuration::Client(ClientConfiguration::default())).expect("wifi config");
    wifi.start().expect("wifi start");
    std::thread::Builder::new().stack_size(6144).spawn(move || loop {
        match wifi.scan() {
            Ok(_) => drop(SCANS.fetch_add(1, Relaxed)),
            Err(e) => println!("scan failed: {e}"),
        }
    }).unwrap();
}
