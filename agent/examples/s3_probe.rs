use std::ptr;
use std::thread;

use esp_idf_svc::hal::cpu::{core, Core};
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_svc::sys;
use loader::FLASH_PAGE as PAGE;
use sandbox::esp32s3::{regions, Access};

extern "C" {
    fn esp_mmu_vaddr_to_paddr(addr: *const u8, physical: *mut u32, target: *mut u32) -> i32;
}

fn physical(addr: *const u8, expected: u32) -> u32 {
    let (mut offset, mut target) = (0, 0);
    sys::esp!(unsafe { esp_mmu_vaddr_to_paddr(addr, &mut offset, &mut target) }).expect("translate mapping");
    assert_eq!(target, expected, "wrong MMU target");
    offset
}

fn show_regions(label: &str, capacity: u32, offset: u32, access: Access) {
    for r in regions(capacity, offset, PAGE, access).expect("invalid physical page") {
        println!("PLAN {label} {:#010x} {} pages World1 {:?}", r.start, r.pages, r.world1);
    }
}

fn report_permissions() {
    let read = |reg: u32| unsafe { ptr::read_volatile(reg as *const u32) };
    let lock = read(sys::DR_REG_SENSITIVE_BASE + 0xc0) & 1;
    println!("INFO internal split lock {lock}");
    for (device, offset) in [("flash", 0x28), ("PSRAM", 0x58)] {
        for i in 0..4 {
            let at = sys::DR_REG_SYSCON_BASE + offset + i * 4;
            println!(
                "INFO {device} ACE{i} addr={:#x} size={:#x} attr={:#x}",
                read(at + 16),
                read(at + 32),
                read(at)
            );
        }
    }
}

const WORDS: usize = PAGE as usize / 4;

fn check(words: &[u32], seed: u32) {
    for (i, word) in words.iter().enumerate() {
        assert_eq!(unsafe { ptr::read_volatile(word) }, seed ^ i as u32, "wrong word {i}");
    }
}

fn fill(words: &mut [u32], seed: u32) {
    for (i, word) in words.iter_mut().enumerate() {
        unsafe { ptr::write_volatile(word, seed ^ i as u32) };
    }
}

fn main() {
    sys::link_patches();
    const _: () = assert!(sys::CONFIG_IDF_TARGET_ESP32S3 == 1);
    assert_eq!(core(), Core::Core0);
    report_permissions();

    let mut flash = 0;
    sys::esp!(unsafe { sys::esp_flash_get_physical_size(ptr::null_mut(), &mut flash) }).expect("flash size");
    let psram = unsafe { sys::esp_psram_get_size() } as u32;
    println!("INFO flash {flash} bytes, PSRAM {psram} bytes");
    let code = physical(main as *const () as *const u8, 1);
    show_regions("sample flash", flash, code & !(PAGE - 1), Access::ReadExecute);

    let caps = sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT;
    let base = unsafe { sys::heap_caps_aligned_alloc(PAGE as usize, 2 * PAGE as usize, caps) }.cast::<u32>();
    assert!(!base.is_null(), "need two aligned PSRAM pages");
    let first = physical(base.cast(), 2);
    let second = physical(unsafe { base.add(WORDS) }.cast(), 2);
    assert_eq!(first.checked_add(PAGE), Some(second), "PSRAM pages are not contiguous");
    for page in [first, second] {
        show_regions("sample PSRAM", psram, page, Access::ReadWrite);
    }

    const A: u32 = 0xa53c_f00d;
    const B: u32 = 0x5ac3_0123;
    {
        unsafe { ptr::write_bytes(base, 0, 2 * WORDS) };
        let pages = unsafe { std::slice::from_raw_parts_mut(base, 2 * WORDS) };
        let (a, b) = pages.split_at_mut(WORDS);
        fill(a, A);
        fill(b, B);
        ThreadSpawnConfiguration {
            pin_to_core: Some(Core::Core1),
            ..Default::default()
        }
        .set()
        .unwrap();
        thread::scope(|scope| {
            let other = thread::Builder::new()
                .stack_size(6144)
                .spawn_scoped(scope, move || {
                    assert_eq!(core(), Core::Core1);
                    check(b, B);
                    fill(b, !B);
                })
                .unwrap();
            ThreadSpawnConfiguration::default().set().unwrap();
            check(a, A);
            other.join().unwrap();
        });
        check(a, A);
        check(&pages[WORDS..], !B);
    }
    unsafe { sys::heap_caps_free(base.cast()) };
    println!("RESULT PASS dual-core PSRAM and physical layout only");
    println!("DONE");
}
