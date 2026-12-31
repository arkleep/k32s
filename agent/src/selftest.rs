use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use esp_idf_svc::sys;
use sandbox::{Exit, Native, Sandbox};

use crate::flash::Partition;
use crate::workload::{self, End, Host};

const SLOT: u32 = loader::FLASH_PAGE / 2;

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

fn fixtures() -> (crate::flash::Mapped, u32) {
    use blobstore::Flash;
    let app = Partition::agent();
    let offset = app.size() - 2 * SLOT;
    (app.map(offset, 2 * SLOT).expect("map self-test images"), app.address() + offset)
}

enum Expect {
    Runs,
    Fault,
    Stuck,
    Loops,
    Anything,
}

#[cfg(feature = "channel-stress")]
#[allow(clippy::disallowed_methods)]
#[inline(never)]
fn hammer(core: u32) {
    let start = Instant::now();
    let mut n = 0u32;
    let mut wrong = 0u32;
    while start.elapsed() < Duration::from_secs(20) {
        for _ in 0..1000 {
            n += 1;
            let (a, b) = std::sync::mpsc::channel::<u32>();
            a.send(n).unwrap();
            let got = b.recv().unwrap();
            wrong += (std::hint::black_box(got) != n) as u32;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    println!("INFO hammer channel core {core}: {n} rounds, {wrong} wrong");
    assert_eq!(wrong, 0);
}

#[cfg(feature = "channel-stress")]
fn stress() {
    println!("INFO hammer channel starts");
    let other = workload::spawn(c"hammer", || hammer(1));
    hammer(0);
    other.join().unwrap();
}

pub fn run() {
    use Expect::*;
    #[cfg(feature = "channel-stress")]
    stress();
    let rules = [
        (0, "does nothing wrong", Runs),
        (1, "writes PSRAM it doesn't own", Anything),
        (2, "writes all kernel data RAM", Fault),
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
    let (images, offset) = fixtures();
    let images = Box::leak(Box::new(images));
    let (elf, bad_elf) = images.split_at(SLOT as usize);
    workload::spawn(c"steady", move || {
        let mut steady = workload::load(elf, offset, 64 * 1024, true).expect("load steady");
        println!("steady ended: {:?}", workload::run(&mut steady, &mut Output::new("steady", 0)));
        STEADY_BROKEN.fetch_add(1, Relaxed);
    });
    std::thread::sleep(Duration::from_millis(300));

    let mut failed = 0;
    let planted = Planted::new();
    for (rule, name, expect) in rules.iter().chain(&rules) {
        let rule = *rule;
        let (elf, offset) = (bad_elf, offset + SLOT);
        let (lines, scans) = (STEADY_LINES.load(Relaxed), SCANS.load(Relaxed));
        let started = Instant::now();
        let end = workload::spawn(c"misbehave", move || {
            let mut bad = workload::load(elf, offset, 32 * 1024, true).expect("load misbehave");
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
    workload::spawn(c"cost", move || cost(bad_elf, offset + SLOT)).join().unwrap();
    let scans = SCANS.load(Relaxed);
    println!("RESULT {} {failed} failed, {scans} Wi-Fi scans", if failed == 0 && scans > 0 { "PASS" } else { "FAIL" });
    println!("\nDONE");
}

struct Planted {
    psram: &'static mut [u32],
    internal: &'static mut [u32],
    near_rom_data: Vec<&'static mut [u32]>,
    gpio: [u32; 2],
}
fn gpio() -> [u32; 2] {
    [0x3FF4_4004, 0x3FF4_4020].map(|reg: usize| unsafe { (reg as *const u32).read_volatile() })
}
impl Planted {
    const VALUE: u32 = 0x600D_600D;
    fn new() -> Self {
        let take = |size: usize, caps| unsafe {
            let at = sys::heap_caps_malloc(size, caps) as *mut u32;
            (!at.is_null()).then(|| core::slice::from_raw_parts_mut(at, size / 4))
        };
        let fill = |caps| {
            let words = take(16384, caps).expect("memory to plant");
            words.fill(Self::VALUE);
            words
        };
        let internal = fill(sys::MALLOC_CAP_INTERNAL);
        let mut blocks: Vec<&'static mut [u32]> = Vec::with_capacity(1024);
        while let Some(block) = take(512, sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT) {
            blocks.push(block);
        }
        let mut near_rom_data = Vec::new();
        for block in blocks {
            if (0x3FFE_0000..0x3FFE_C000).contains(&(block.as_ptr() as u32)) {
                block.fill(Self::VALUE);
                near_rom_data.push(block);
            } else {
                unsafe { sys::heap_caps_free(block.as_mut_ptr().cast()) };
            }
        }
        println!("INFO planted {} KB around the ROM's data", near_rom_data.len() / 2);
        unsafe {
            (0x3FF4_4008 as *mut u32).write_volatile(1 << 25);
            (0x3FF4_4024 as *mut u32).write_volatile(1 << 25);
        }
        let gpio = gpio();
        println!("INFO planted GPIO outputs {gpio:x?}");
        assert!(gpio.iter().all(|reg| reg & 1 << 25 != 0));
        Planted { psram: fill(sys::MALLOC_CAP_SPIRAM), internal, near_rom_data, gpio }
    }
    fn intact(&self) -> bool {
        unsafe { esp_psram_extram_writeback_cache() };
        let read = |w: &u32| unsafe { core::ptr::read_volatile(w) };
        let words = self.psram.iter().chain(self.internal.iter()).chain(self.near_rom_data.iter().flat_map(|b| b.iter()));
        let changed: Vec<(*const u32, u32)> = words.map(|w| (w as *const u32, read(w))).filter(|(_, v)| *v != Self::VALUE).collect();
        let gpio = gpio() == self.gpio;
        if !gpio {
            println!("planted GPIO outputs changed");
        }
        if !changed.is_empty() {
            println!("{} planted words changed, such as {:x?}", changed.len(), &changed[..changed.len().min(8)]);
        }
        changed.is_empty() && gpio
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

fn cost(elf: &[u8], offset: u32) {
    let mut busy = workload::load(elf, offset, 32 * 1024, true).expect("load misbehave");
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
