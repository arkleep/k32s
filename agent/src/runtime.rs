use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::Duration;

use blobstore::{Blob, Digest, Store};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys;
use node::trusted::ISOLATED_BURST as BURST_PRIORITY;
use node::{Band, Image, Link, LogBuffer, Outcome, Past, Runtime, Throttle, Tries};
use proto::{Mode, WorkloadSpec};
use sandbox::{Fault, Sandbox};

use crate::flash::Partition;
use crate::queue::Queue;
use crate::trusted::{self, App};
use crate::workload::{self, now_us, End, Host, Step, AGENT_PRIORITY, GUARANTEED_PRIORITY, REFUSED};

pub const SLOTS: usize = 6;
const LONGEST_OVERHEAD_US: u64 = 100;

pub type Address = Arc<Mutex<Option<String>>>;
type SharedStore = Arc<Mutex<Store<Partition>>>;

struct Job {
    spec: WorkloadSpec,
    blob: Blob,
    log: Arc<Mutex<LogBuffer>>,
    shared: Arc<Shared>,
    started: Queue<Result<(), String>>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    cpu_us: Arc<AtomicU32>,
    outcome: Mutex<Option<Outcome>>,
}

enum Execution {
    Isolated(usize),
    Trusted(App),
}

pub struct Run {
    execution: Execution,
    shared: Arc<Shared>,
    blob: Blob,
    cpu: Cell<(u32, u64)>,
}

struct Worker {
    jobs: Queue<Job>,
    thread: Thread,
    busy: bool,
}

#[derive(Default)]
struct Pulls {
    pending: Option<Vec<Digest>>,
    busy: bool,
    failed: HashMap<Digest, String>,
}

pub struct Board {
    partition: Partition,
    allow_trusted: bool,
    last: Option<node::recovery::Saved>,
    store: SharedStore,
    workers: Vec<Worker>,
    pulls: Arc<Mutex<Pulls>>,
    puller: Queue<(Digest, u32, bool)>,
}

impl Board {
    pub fn new(partition: Partition, server: Address, allow_trusted: bool, last: Option<node::recovery::Saved>) -> Self {
        let store = Arc::new(Mutex::new(Store::open(partition).expect("read the blob store")));
        let workers = (0..SLOTS).map(|_| {
            let jobs = Queue::default();
            let inbox = jobs.clone();
            let handle = workload::spawn(c"workload", move || work(partition, inbox));
            Worker { jobs, thread: handle.thread().clone(), busy: false }
        });
        let workers = workers.collect();
        let pulls: Arc<Mutex<Pulls>> = Arc::default();
        let puller = Queue::default();
        let inbox = puller.clone();
        let (their_store, their_pulls) = (store.clone(), pulls.clone());
        workload::spawn_on(Core::Core0, AGENT_PRIORITY, c"pull", 10240, move || pull_all(their_store, their_pulls, server, inbox));
        Board { partition, allow_trusted, last, store, workers, pulls, puller }
    }

    fn isolate(&mut self, blob: Blob, spec: &WorkloadSpec, log: Arc<Mutex<LogBuffer>>, shared: Arc<Shared>) -> Result<Execution, String> {
        let index = self.workers.iter().position(|w| !w.busy).ok_or("all workload slots are in use")?;
        let answer = Queue::default();
        let started = answer.clone();
        let job = Job { spec: spec.clone(), blob, log, shared, started };
        self.workers[index].jobs.send(job);
        answer.recv()?;
        self.workers[index].busy = true;
        Ok(Execution::Isolated(index))
    }

    pub fn flash_capacity(&self) -> u32 {
        self.store.lock().unwrap().capacity()
    }
}

impl Runtime for Board {
    type Run = Run;

    fn keep(&mut self, images: Vec<String>, deploying: bool) {
        let mut pulls = self.pulls.lock().unwrap();
        if deploying || pulls.pending.is_some() {
            pulls.pending = Some(images.iter().filter_map(|i| blobstore::from_hex(i)).collect());
        }
    }

    fn image(&mut self, spec: &WorkloadSpec) -> Image {
        let Some(digest) = blobstore::from_hex(&spec.image) else { return Image::Failed("bad image name".into()) };
        let mut pulls = self.pulls.lock().unwrap();
        if let Some(reason) = pulls.failed.remove(&digest) {
            return Image::Failed(reason);
        }
        if pulls.pending.is_none() && self.store.lock().unwrap().find(&digest).is_some() {
            return Image::Ready;
        }
        if !pulls.busy {
            pulls.busy = true;
            self.puller.send((digest, spec.size, spec.packed));
        }
        Image::Pulling
    }

    fn recall(&mut self, spec: &WorkloadSpec) -> Option<Past> {
        node::recovery::recall(spec, &mut self.last)
    }

    fn start(&mut self, spec: &WorkloadSpec, log: Arc<Mutex<LogBuffer>>, tries: Tries) -> Result<Run, String> {
        let digest = blobstore::from_hex(&spec.image).ok_or("bad image name")?;
        if spec.mode == Mode::Trusted && !self.allow_trusted {
            return Err("this node doesn't allow trusted workloads".into());
        }
        let blob = self.store.lock().unwrap().hold(&digest).ok_or("the image is gone")?;
        if blob.packed != spec.packed || (blob.packed && spec.mode == Mode::Trusted) {
            self.store.lock().unwrap().release(&blob);
            return Err("invalid image storage layout".into());
        }
        let shared = Arc::new(Shared::default());
        let started = match spec.mode {
            Mode::Trusted => trusted::start(self.partition, &blob, spec, log, tries, shared.cpu_us.clone()).map(Execution::Trusted),
            Mode::Untrusted => self.isolate(blob, spec, log, shared.clone()),
        };
        if started.is_err() {
            self.store.lock().unwrap().release(&blob);
        }
        started.map(|execution| Run { execution, shared, blob, cpu: Cell::default() })
    }

    fn outcome(&mut self, run: &mut Run) -> Option<Outcome> {
        match &mut run.execution {
            Execution::Trusted(app) => {
                app.tick(run.shared.stop.load(Relaxed));
                None
            }
            Execution::Isolated(worker) => {
                let outcome = run.shared.outcome.lock().unwrap().take()?;
                self.workers[*worker].busy = false;
                self.store.lock().unwrap().release(&run.blob);
                Some(outcome)
            }
        }
    }

    fn stop(&mut self, run: &mut Run) {
        run.shared.stop.store(true, Relaxed);
        if let Execution::Isolated(worker) = run.execution {
            self.workers[worker].thread.unpark();
        }
    }

    fn cpu_us(&self, run: &Run) -> u64 {
        let (last, total) = run.cpu.get();
        let now = run.shared.cpu_us.load(Relaxed);
        let total = total + now.wrapping_sub(last) as u64;
        run.cpu.set((now, total));
        total
    }
}

fn work(partition: Partition, inbox: Queue<Job>) {
    loop {
        let job = inbox.recv();
        let shared = job.shared.clone();
        let outcome = execute(partition, job);
        set_priority(GUARANTEED_PRIORITY);
        if let Some(outcome) = outcome {
            *shared.outcome.lock().unwrap() = Some(outcome);
        }
    }
}

fn set_priority(priority: u32) {
    unsafe { sys::vTaskPrioritySet(core::ptr::null_mut(), priority) };
}

fn execute(partition: Partition, job: Job) -> Option<Outcome> {
    let Job { spec, blob, log, shared, started } = job;
    let loaded = partition
        .map(blob.offset, blob.size)
        .map_err(|e| e.to_string())
        .and_then(|elf| workload::load(&elf, partition.address() + blob.offset, spec.memory, blob.packed).map_err(|e| format!("can't start: {e:?}")));
    let mut native = match loaded {
        Ok(native) => native,
        Err(reason) => {
            started.send(Err(reason));
            return None;
        }
    };
    started.send(Ok(()));
    let mut host = Granted { log, arg: spec.arg, granted: &spec.gpio, output: 0 };
    let mut throttle = Throttle::new(spec.cpu_request, spec.cpu_limit, now_us());
    let mut current = GUARANTEED_PRIORITY;
    let mut paused_until = 0;
    let ticks_per_us = unsafe { sys::esp_rom_get_cpu_ticks_per_us() };
    let mut charged_to = now_us();
    loop {
        while !shared.stop.load(Relaxed) && now_us() < paused_until {
            thread::park_timeout(Duration::from_micros(paused_until.saturating_sub(now_us()).max(1000)));
            charged_to = now_us();
        }
        if shared.stop.load(Relaxed) {
            return Some(Outcome::Crashed("stopped".into()));
        }
        let step = workload::step(&mut native, &mut host);
        let left = now_us();
        let ran = (native.cycles() / ticks_per_us) as u64;
        let spent = ran + (left - charged_to).saturating_sub(ran).min(LONGEST_OVERHEAD_US);
        charged_to = left;
        shared.cpu_us.fetch_add(spent as u32, Relaxed);
        match step {
            Step::Continue => {}
            Step::Sleep(ms) => paused_until = left + ms as u64 * 1000,
            Step::End(end) => return Some(describe(end)),
        }
        let priority = match throttle.charge(left, spent) {
            Band::Guaranteed => GUARANTEED_PRIORITY,
            Band::Burst => BURST_PRIORITY,
            Band::Paused { until_us } => {
                paused_until = paused_until.max(until_us);
                current
            }
        };
        if priority != current {
            set_priority(priority);
            current = priority;
        }
    }
}

fn describe(end: End) -> Outcome {
    let Fault { cause, pc, addr } = match end {
        End::Exited(code) => return Outcome::Exited(code),
        End::Stuck => return Outcome::Crashed("blocked core 1 with interrupts off".into()),
        End::Fault(fault) => fault,
    };
    let what = match cause {
        0 => "illegal instruction".into(),
        2 | 20 => format!("jumped to {addr:#x}, which it can't run"),
        6 => "divided by zero".into(),
        9 => format!("unaligned access to {addr:#x}"),
        28 => format!("read from {addr:#x}, which it can't access"),
        29 => format!("wrote to {addr:#x}, which it can't access"),
        u32::MAX => "debug instruction or bad jump".into(),
        _ => format!("CPU exception {cause}, address {addr:#x}"),
    };
    Outcome::Crashed(format!("crashed at {pc:#x}: {what}"))
}

struct Granted<'a> {
    log: Arc<Mutex<LogBuffer>>,
    arg: u32,
    granted: &'a [u8],
    output: u64,
}
impl Granted<'_> {
    fn allowed(&self, pin: u32) -> bool {
        self.granted.iter().any(|g| *g as u32 == pin)
    }
}
impl Host for Granted<'_> {
    fn log(&mut self, text: &[u8]) {
        self.log.lock().unwrap().push(text);
    }
    fn arg(&self) -> u32 {
        self.arg
    }
    fn pin_mode(&mut self, pin: u32, output: bool) -> u32 {
        if !self.allowed(pin) || output && proto::esp32_pin_input_only(pin as u8) {
            return REFUSED;
        }
        let mode = if output { sys::gpio_mode_t_GPIO_MODE_INPUT_OUTPUT } else { sys::gpio_mode_t_GPIO_MODE_INPUT };
        let failed = unsafe { sys::gpio_reset_pin(pin as i32) != 0 || sys::gpio_set_direction(pin as i32, mode) != 0 };
        self.output = self.output & !(1 << pin) | (output as u64) << pin;
        if failed {
            REFUSED
        } else {
            0
        }
    }
    fn pin_set(&mut self, pin: u32, high: bool) -> u32 {
        if !self.allowed(pin) || self.output & 1 << pin == 0 {
            return REFUSED;
        }
        unsafe { sys::gpio_set_level(pin as i32, high as u32) as u32 }
    }
    fn pin_get(&mut self, pin: u32) -> u32 {
        if !self.allowed(pin) {
            return REFUSED;
        }
        unsafe { sys::gpio_get_level(pin as i32) as u32 }
    }
}
impl Drop for Granted<'_> {
    fn drop(&mut self) {
        for pin in self.granted {
            unsafe { sys::gpio_reset_pin(*pin as i32) };
        }
    }
}

fn pull_all(store: SharedStore, pulls: Arc<Mutex<Pulls>>, server: Address, inbox: Queue<(Digest, u32, bool)>) {
    loop {
        let (digest, size, packed) = inbox.recv();
        let pending = pulls.lock().unwrap().pending.clone();
        if let Some(keep) = pending {
            let result = store.lock().unwrap().compact(&keep);
            let mut pulls = pulls.lock().unwrap();
            pulls.busy = false;
            if pulls.pending.as_ref() != Some(&keep) {
                continue;
            }
            match result {
                Ok(()) => pulls.pending = None,
                Err(blobstore::Error::InUse) => {
                    drop(pulls);
                    log::info!("rebooting to compact mapped workloads before deployment");
                    trusted::reboot();
                }
                Err(e) => {
                    pulls.failed.insert(digest, format!("can't compact flash: {e:?}"));
                }
            }
            continue;
        }
        let started = now_us();
        let result = pull(&store, &server, digest, size, packed);
        let mut pulls = pulls.lock().unwrap();
        pulls.busy = false;
        match result {
            Ok(()) => log::info!("pulled {} KB in {} ms", size.div_ceil(1024), (now_us() - started) / 1000),
            Err(reason) => drop(pulls.failed.insert(digest, format!("can't download the image: {reason}"))),
        }
    }
}

fn pull(store: &SharedStore, server: &Address, digest: Digest, size: u32, packed: bool) -> Result<(), String> {
    let address = server.lock().unwrap().clone().ok_or("no server")?;
    let mut upload = store.lock().unwrap().begin(digest, size, packed).map_err(|e| match e {
        blobstore::Error::NoSpace => format!("not enough flash for {} KB", size.div_ceil(1024)),
        e => format!("{e:?}"),
    })?;
    Link::new(&address)
        .download(&blobstore::to_hex(&digest), |part| store.lock().unwrap().write(&mut upload, part).map_err(|e| format!("{e:?}")))?;
    store.lock().unwrap().commit(upload).map(drop).map_err(|e| format!("{e:?}"))
}
