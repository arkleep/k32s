mod context;
mod mmu;

extern crate alloc;
use alloc::{boxed::Box, vec};

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use loader::{Kind, Layout, Plan, FLASH_PAGE};

use crate::{Args, Error, Exit, Fault, Sandbox};
use context::*;
use mmu::*;

const RAM: u32 = loader::ESP32.data.start;

const VECTOR_PAGE: usize = 0x4009_E000;
const IRAM_PAGE: usize = 8192;
const CORE1_ROM_DATA: [usize; 2] = [0x3FFE_4350, 0x3FFE_5230];
const CORE1_ROM_STACK: [usize; 2] = [0x3FFE_7A30, 0x3FFE_7E30];

#[used]
#[link_section = ".reserved_memory_address"]
static KEEP_OUT_OF_THE_HEAP: [[usize; 2]; 3] = [[VECTOR_PAGE, VECTOR_PAGE + IRAM_PAGE], CORE1_ROM_DATA, CORE1_ROM_STACK];

const FIRST_PID: u32 = 2;
const SLOTS: usize = 6;

const PS_WOE: u32 = 1 << 18;
const PS_UM: u32 = 1 << 5;
const PS_EXCM: u32 = 1 << 4;
const PS_INTLEVEL: u32 = 15;

const APPCPU_BOOT_ADDR: u32 = 0x3FF0_0038;
const APP_CACHE_CTRL1: u32 = 0x3FF0_005C;
const CACHE_MASK_IRAM1: u32 = 1 << 1;
const CACHE_ALARMS: u32 = 0x3FF0_05A0;
const ALARM_APP_DRAM1: u32 = 1 << 4;
const PID_GATE1: u32 = 0x3FF1_F004;
const PID_GATE2: u32 = 0x3FF1_F008;
const RESET_VECTOR: u32 = 0x4000_0400;
const PID_GATES_ENABLED: u32 = 0x3FF1_F000;
const RTC_OPTIONS0: u32 = 0x3FF4_8000;
const RESET_APPCPU: u32 = 1 << 4;
const STALL_APPCPU: u32 = 2;
const RTC_CPU_STALL: u32 = 0x3FF4_80AC;
const STALL_APPCPU_HIGH: u32 = 0x21 << 20;

static mut CONTEXTS: [Context; SLOTS] = [Context::EMPTY; SLOTS];
static USED: AtomicU32 = AtomicU32::new(0);
static mut SPARE_FLASH: u32 = 0;

extern "C" {
    fn esp_mmu_vaddr_to_paddr(vaddr: *const u8, out: *mut u32, target: *mut u32) -> i32;
    fn esp_cpu_configure_region_protection();
}

#[inline(always)]
fn core_id() -> u32 {
    let id: u32;
    unsafe { core::arch::asm!("rsr.prid {0}", "extui {0}, {0}, 13, 1", out(reg) id) };
    id
}

pub fn init() -> Result<(), Error> {
    assert_eq!(core_id(), 1);
    mmu::init()?;
    unsafe {
        let (mut phys, mut target) = (0, 0);
        assert_eq!(esp_mmu_vaddr_to_paddr(init as *const () as *const u8, &mut phys, &mut target), 0);
        SPARE_FLASH = phys / FLASH_PAGE;
        k32s_page = VECTOR_PAGE as *mut u32;
        for pid in FIRST_PID..FIRST_PID + SLOTS as u32 {
            unmap(pid);
        }
        map([Entries::same(128, 64, SPARE_FLASH)]);
        write_volatile(reg(CACHE_ALARMS), dport_read(CACHE_ALARMS) & !ALARM_APP_DRAM1);
        let ctrl = dport_read(APP_CACHE_CTRL1);
        k32s_window = [ctrl & !CACHE_MASK_IRAM1, ctrl | CACHE_MASK_IRAM1];
        set_gates();
    }
    Ok(())
}

unsafe fn set_gates() {
    write_volatile(reg(PID_GATE1), k32s_gate as *const () as u32);
    write_volatile(reg(PID_GATE2), RESET_VECTOR);
    write_volatile(reg(PID_GATES_ENABLED), 1 << 1 | 1 << 2);
}

fn unmap(pid: u32) {
    let flash = unsafe { SPARE_FLASH };
    map([
        Entries::same(code_entry(pid), 128, flash),
        Entries::same(rodata_entry(pid), 16, flash),
        Entries::same(ram_entry(pid), 128, spare_page()),
    ]);
}

pub struct Esp32 {
    slot: usize,
    _pages: Pages,
    // Kernel-owned, word-aligned backing for Context::code.
    _code: Option<Box<[u32]>>,
}

fn load_data(elf: &[u8], plan: &Plan, start: u32, ram: u32) -> Result<Pages, Error> {
    let pages = Pages::alloc(ram / RAM_PAGE)?;
    pages.init(|index, page| {
        let page_start = start + index * RAM_PAGE;
        for s in plan.segments().iter().filter(|s| s.kind == Kind::Data) {
            let from = s.vaddr.max(page_start);
            let to = (s.vaddr + s.file_len).min(page_start + RAM_PAGE);
            if from < to {
                let file = (s.offset + (from - s.vaddr)) as usize;
                let len = (to - from) as usize;
                page[(from - page_start) as usize..][..len].copy_from_slice(&elf[file..file + len]);
            }
        }
    });
    Ok(pages)
}

fn map_flash(plan: &Plan, layout: &Layout, own: u32, code: u32, rodata: u32) {
    for s in plan.segments().iter().filter(|s| s.kind != Kind::Data) {
        let (window, entry) = match s.kind {
            Kind::Code => (layout.code.start, code),
            _ => (layout.rodata.start, rodata),
        };
        let first = (s.vaddr - window) / FLASH_PAGE;
        let count = (s.vaddr - window + s.mem_len - 1) / FLASH_PAGE - first + 1;
        map([Entries { first: entry + first, count, value: own + s.offset / FLASH_PAGE, step: 1 }]);
    }
}

pub fn load_trusted(elf: &[u8], flash_offset: u32, plan: &Plan, ram: u32) -> Result<(), Error> {
    const LAYOUT: Layout = loader::ESP32_TRUSTED;
    const FLASH_MAPPED: i32 = 0;
    if flash_offset % FLASH_PAGE != 0 {
        return Err(Error::BadImage(loader::Error::Misaligned));
    }
    if ram % RAM_PAGE != 0 || ram > LAYOUT.data.len {
        return Err(Error::NoMemory);
    }
    for s in plan.segments().iter().filter(|s| s.kind != Kind::Data) {
        for page in (s.vaddr / FLASH_PAGE..=(s.vaddr + s.mem_len - 1) / FLASH_PAGE).map(|p| p * FLASH_PAGE) {
            let (mut phys, mut target) = (0, 0);
            if unsafe { esp_mmu_vaddr_to_paddr(page as *const u8, &mut phys, &mut target) } == FLASH_MAPPED {
                return Err(Error::NoSlot);
            }
        }
    }
    let pages = load_data(elf, plan, LAYOUT.data.start, ram)?;
    let (code, rodata) = ((LAYOUT.code.start - 0x4000_0000) / FLASH_PAGE + 64, (LAYOUT.rodata.start - 0x3F40_0000) / FLASH_PAGE);
    map_flash(plan, &LAYOUT, flash_offset / FLASH_PAGE, code, rodata);
    let first = KERNEL_RAM_ENTRY + (LAYOUT.data.start - 0x3F80_0000) / RAM_PAGE;
    for (i, page) in pages.iter().enumerate() {
        map([Entries::same(first + i as u32, 1, page)]);
    }
    core::mem::forget(pages);
    Ok(())
}

struct Slot(usize);
impl Slot {
    fn take() -> Result<Slot, Error> {
        let slot = (0..SLOTS).find(|s| USED.fetch_or(1 << s, Ordering::AcqRel) & (1 << s) == 0);
        slot.map(Slot).ok_or(Error::NoSlot)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        USED.fetch_and(!(1 << self.0), Ordering::AcqRel);
    }
}

impl Esp32 {
    fn context(&self) -> *mut Context {
        unsafe { addr_of_mut!(CONTEXTS[self.slot]) }
    }

    pub fn exits(&self) -> u32 {
        unsafe { (*self.context()).exits }
    }
}

impl Sandbox for Esp32 {
    const LAYOUT: Layout = loader::ESP32;
    const RAM_STEP: u32 = RAM_PAGE;

    fn new(elf: &[u8], flash_offset: u32, plan: &Plan, ram: u32) -> Result<Self, Error> {
        let bad = Error::BadImage;
        if !plan.packed() && flash_offset % FLASH_PAGE != 0 {
            return Err(bad(loader::Error::Misaligned));
        }
        let ram = ram.checked_next_multiple_of(RAM_PAGE).ok_or(Error::NoMemory)?;
        let stack = plan.stack_top(&Self::LAYOUT, ram, loader::ESP32_MIN_STACK).map_err(bad)?;
        let slot = Slot::take()?;
        let pages = load_data(elf, plan, RAM, ram)?;

        let pid = FIRST_PID + slot.0 as u32;
        let code = if plan.packed() {
            let mut words = vec![0u32; loader::IRAM_CODE.len as usize / 4].into_boxed_slice();
            for s in plan.segments().iter().filter(|s| s.kind == Kind::Code) {
                let first = ((s.vaddr - loader::IRAM_CODE.start) / 4) as usize;
                let data = &elf[s.offset as usize..][..s.file_len as usize];
                for (word, bytes) in words[first..].iter_mut().zip(data.chunks_exact(4)) {
                    *word = u32::from_le_bytes(bytes.try_into().unwrap());
                }
            }
            Some(words)
        } else {
            None
        };
        // Never install a shared physical page in a workload's MMU table.
        const INVALID: u32 = 1 << 8;
        let own = if code.is_some() { INVALID } else { flash_offset / FLASH_PAGE };
        map([
            Entries::same(code_entry(pid), 128, own),
            Entries::same(rodata_entry(pid), 16, own),
            Entries::same(ram_entry(pid), 128, pages.first()),
        ]);
        if code.is_none() {
            map_flash(plan, &Self::LAYOUT, own, code_entry(pid), rodata_entry(pid));
        }
        for (i, page) in pages.iter().enumerate() {
            map([Entries::same(ram_entry(pid) + 64 + i as u32, 1, page)]);
        }

        let slot_index = slot.0;
        core::mem::forget(slot);
        let sandbox = Esp32 { slot: slot_index, _pages: pages, _code: code };
        unsafe {
            let ctx = &mut *sandbox.context();
            *ctx = Context::EMPTY;
            ctx.code = sandbox._code.as_ref().map_or(core::ptr::null(), |c| c.as_ptr());
            ctx.ar[1] = stack;
            ctx.windowstart = 1;
            ctx.pc = plan.entry;
            ctx.ps = PS_WOE | PS_UM;
            ctx.pid = pid;
            ctx.vectors = k32s_page as u32;
            k32s_page_owner = core::ptr::null_mut();
        }
        Ok(sandbox)
    }

    fn enter(&mut self) -> Exit {
        assert_eq!(core_id(), 1);
        let ctx = self.context();
        unsafe {
            k32s_enter(ctx);
            let ctx = &mut *ctx;
            if ctx.vector == VECTOR_STUCK {
                esp_cpu_configure_region_protection();
                set_gates();
                k32s_page_owner = core::ptr::null_mut();
            }
            leave(ctx)
        }
    }

    fn cycles(&self) -> u32 {
        let ctx = unsafe { &*self.context() };
        ctx.left.wrapping_sub(ctx.entered)
    }

    fn args(&self) -> Args {
        let ar = unsafe { &(*self.context()).ar };
        core::array::from_fn(|i| ar[2 + i])
    }

    fn set_result(&mut self, value: u32) {
        unsafe { (*self.context()).ar[2] = value };
    }
}

impl Drop for Esp32 {
    fn drop(&mut self) {
        unmap(FIRST_PID + self.slot as u32);
        drop(Slot(self.slot));
    }
}

fn leave(ctx: &mut Context) -> Exit {
    const SYSCALL: u32 = 1;
    const LEVEL1_INTERRUPT: u32 = 4;
    let fault = |ctx: &Context, cause, pc| Exit::Fault(Fault { cause, pc, addr: ctx.excvaddr });

    let (exit, pc, ps) = match ctx.vector {
        1 => {
            let pc = ctx.epc[0];
            match ctx.exccause {
                SYSCALL => {
                    let mut next = pc + 3;
                    if next == ctx.lend && ctx.lcount != 0 {
                        ctx.lcount -= 1;
                        next = ctx.lbeg;
                    }
                    (Exit::Syscall, next, ctx.ps & !PS_EXCM)
                }
                LEVEL1_INTERRUPT => (Exit::Interrupt, pc, ctx.ps & !PS_EXCM),
                cause => return fault(ctx, cause, pc),
            }
        }
        n @ (2..=5 | 7) => {
            let (mut pc, mut ps) = (ctx.epc[n as usize - 1], ctx.eps[n as usize - 2]);
            while (ctx.vectors + LEVEL2..ctx.vectors + LEVEL6).contains(&pc) {
                let lower = 2 + (pc - ctx.vectors - LEVEL2) / 0x40;
                if lower >= n {
                    return fault(ctx, u32::MAX, pc);
                }
                pc = ctx.epc[lower as usize - 1];
                ps = ctx.eps[lower as usize - 2];
            }
            (Exit::Interrupt, pc, ps)
        }
        VECTOR_STUCK => return Exit::Stuck,
        VECTOR_DOUBLE => return fault(ctx, ctx.exccause, ctx.depc),
        n => return fault(ctx, u32::MAX, ctx.epc[if n == 6 { 5 } else { 0 }]),
    };
    ctx.pc = pc;
    ctx.ps = ps & !PS_INTLEVEL | PS_WOE | PS_UM;
    ctx.windowstart |= 1 << (ctx.windowbase & 15);
    exit
}

#[inline(always)]
unsafe fn restart_core1(ctx: *mut Context, at: u32) {
    const STALLED_HIGH: u32 = 0x3F << 20;
    write_volatile(APPCPU_BOOT_ADDR as *mut u32, at);
    let options = RTC_OPTIONS0 as *mut u32;
    let stall = RTC_CPU_STALL as *mut u32;
    let options_was = read_volatile(options) & !(STALL_APPCPU | STALL_APPCPU >> 1);
    let stall_was = read_volatile(stall) & !STALLED_HIGH;
    write_volatile(stall, stall_was | STALL_APPCPU_HIGH);
    write_volatile(options, options_was | STALL_APPCPU);
    core::arch::asm!("memw", "nop", "nop", "nop", "nop", "nop", "nop", "nop", "nop");
    if read_volatile(addr_of!((*ctx).in_user)) != 0 {
        write_volatile(options, options_was | STALL_APPCPU | RESET_APPCPU);
    }
    write_volatile(options, options_was);
    write_volatile(stall, stall_was);
}

#[link_section = ".iram1.k32s_park"]
#[inline(never)]
pub extern "C" fn park() -> bool {
    const LONGEST_WAIT: u32 = 100_000;
    const LONGEST_ENTRY: u32 = 2000;
    unsafe {
        if core_id() != 0 {
            return true;
        }
        write_volatile(addr_of_mut!(k32s_closed), 1);
        for _ in 0..LONGEST_ENTRY {
            core::arch::asm!("memw");
        }
        let ctx = read_volatile(addr_of!(k32s_current));
        if ctx.is_null() || read_volatile(addr_of!((*ctx).in_user)) == 0 {
            return true;
        }
        restart_core1(ctx, k32s_parked as *const () as u32);
        crate::park_confirmed(LONGEST_WAIT, || read_volatile(addr_of!((*ctx).in_user)) == 0)
    }
}

#[link_section = ".iram1.k32s_watchdog"]
#[inline(never)]
pub extern "C" fn watchdog() {
    const LIMIT: u32 = 8;
    static mut LAST: u32 = 0;
    static mut COUNT: u32 = 0;
    unsafe {
        let ctx = read_volatile(addr_of!(k32s_current));
        if ctx.is_null() || read_volatile(addr_of!((*ctx).in_user)) == 0 {
            write_volatile(addr_of_mut!(COUNT), 0);
            return;
        }
        let run = (ctx as u32).wrapping_add(read_volatile(addr_of!((*ctx).exits)));
        if run != read_volatile(addr_of!(LAST)) {
            write_volatile(addr_of_mut!(LAST), run);
            write_volatile(addr_of_mut!(COUNT), 0);
            return;
        }
        let count = read_volatile(addr_of!(COUNT)) + 1;
        write_volatile(addr_of_mut!(COUNT), count);
        if count == LIMIT {
            restart_core1(ctx, k32s_reborn as *const () as u32);
        }
    }
}
