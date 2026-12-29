use core::ffi::c_void;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::Error;

pub const RAM_PAGE: u32 = 0x8000;
const FIRST_PAGE: u32 = 128;
const PAGES: u32 = 128;
const SPIRAM: u32 = 1 << 10;

extern "C" {
    fn spi_flash_disable_interrupts_caches_and_other_cpu();
    fn spi_flash_enable_interrupts_caches_and_other_cpu();
    fn esp_psram_extram_writeback_cache();
    fn esp_psram_get_size() -> usize;
    fn heap_caps_aligned_alloc(align: usize, size: usize, caps: u32) -> *mut c_void;
    fn vTaskDelay(ticks: u32);
    fn esp_dport_access_reg_read(addr: u32) -> u32;
}

pub unsafe fn reg(addr: u32) -> *mut u32 {
    addr as *mut u32
}
pub unsafe fn dport_read(addr: u32) -> u32 {
    esp_dport_access_reg_read(addr)
}

#[derive(Clone, Copy)]
pub struct Entries {
    pub first: u32,
    pub count: u32,
    pub value: u32,
    pub step: u32,
}
impl Entries {
    pub const fn same(first: u32, count: u32, value: u32) -> Self {
        Entries { first, count, value, step: 0 }
    }
}
pub const fn code_entry(pid: u32) -> u32 {
    pid * 128
}
pub const fn rodata_entry(pid: u32) -> u32 {
    1024 + pid * 16
}
pub const fn ram_entry(pid: u32) -> u32 {
    1024 + pid * 128
}
pub const KERNEL_RAM_ENTRY: u32 = 1152;

#[link_section = ".iram1.k32s_mmu"]
#[inline(never)]
unsafe fn write_tables(list: *const Entries, len: usize) {
    spi_flash_disable_interrupts_caches_and_other_cpu();
    let mut i = 0;
    while i < len {
        let e = read_volatile(list.add(i));
        let mut n = 0;
        while n < e.count {
            let value = e.value.wrapping_add(n.wrapping_mul(e.step));
            write_volatile((0x3FF1_0000 + (e.first + n) * 4) as *mut u32, value);
            write_volatile((0x3FF1_2000 + (e.first + n) * 4) as *mut u32, value);
            n += 1;
        }
        i += 1;
    }
    spi_flash_enable_interrupts_caches_and_other_cpu();
}

pub fn map<const N: usize>(list: [Entries; N]) {
    unsafe {
        esp_psram_extram_writeback_cache();
        write_tables(list.as_ptr(), N);
        esp_psram_extram_writeback_cache();
    }
}

struct Pool {
    used: u128,
    window: *mut u8,
}
static mut POOL: Pool = Pool { used: 0, window: core::ptr::null_mut() };
static LOCKED: AtomicBool = AtomicBool::new(false);

fn with_pool<T>(f: impl FnOnce(&mut Pool) -> T) -> T {
    while LOCKED.swap(true, Ordering::Acquire) {
        unsafe { vTaskDelay(1) };
    }
    let result = f(unsafe { &mut *core::ptr::addr_of_mut!(POOL) });
    LOCKED.store(false, Ordering::Release);
    result
}

pub fn init() -> Result<(), Error> {
    with_pool(|pool| unsafe {
        if esp_psram_get_size() < ((FIRST_PAGE + PAGES) * RAM_PAGE) as usize {
            return Err(Error::NoMemory);
        }
        pool.window = heap_caps_aligned_alloc(RAM_PAGE as usize, RAM_PAGE as usize, SPIRAM).cast();
        if pool.window.is_null() { Err(Error::NoMemory) } else { Ok(()) }
    })
}

pub fn spare_page() -> u32 {
    with_pool(|pool| (pool.window as u32 - 0x3F80_0000) / RAM_PAGE)
}

pub struct Pages(u128);

impl Pages {
    pub fn alloc(count: u32) -> Result<Pages, Error> {
        with_pool(|pool| {
            let mut mine = 0u128;
            for page in (0..PAGES).filter(|p| pool.used & (1 << p) == 0).take(count as usize) {
                mine |= 1 << page;
            }
            if count == 0 || mine.count_ones() != count {
                return Err(Error::NoMemory);
            }
            pool.used |= mine;
            Ok(Pages(mine))
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        (0..PAGES).filter(|p| self.0 & (1 << p) != 0).map(|p| FIRST_PAGE + p)
    }
    pub fn first(&self) -> u32 {
        FIRST_PAGE + self.0.trailing_zeros()
    }

    pub fn init(&self, mut fill: impl FnMut(u32, &mut [u8])) {
        with_pool(|pool| {
            let entry = KERNEL_RAM_ENTRY + (pool.window as u32 - 0x3F80_0000) / RAM_PAGE;
            for (i, page) in self.iter().enumerate() {
                map([Entries::same(entry, 1, page)]);
                let bytes = unsafe { core::slice::from_raw_parts_mut(pool.window, RAM_PAGE as usize) };
                bytes.fill(0);
                fill(i as u32, bytes);
            }
            map([Entries::same(entry, 1, (pool.window as u32 - 0x3F80_0000) / RAM_PAGE)]);
        })
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        with_pool(|pool| pool.used &= !self.0);
    }
}
