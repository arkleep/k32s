#![no_std]
#![feature(asm_experimental_arch)]

use core::arch::global_asm;
use core::fmt;

global_asm!(
    r#"
    .section .start, "ax"
    .align  4
    .global _start
_start:
    movi    a0, 0
    call4   k32s_main
    movi    a2, 0
    movi    a3, 0
    syscall

    .text
    .align  4
    .global k32s_syscall
k32s_syscall:
    entry   a1, 32
    syscall
    retw

    .align  4
    .global k32s_syscall_log
k32s_syscall_log:
    entry   a1, 32
    l32i    a4, a2, 0
    l32i    a5, a2, 4
    l32i    a6, a2, 8
    l32i    a7, a2, 12
    l32i    a8, a2, 16
    l32i    a9, a2, 20
    l32i    a10, a2, 24
    l32i    a11, a2, 28
    movi    a2, 1
    syscall
    retw
    "#
);

extern "C" {
    fn k32s_syscall(number: u32, first: u32, second: u32) -> u32;
    fn k32s_syscall_log(words: *const u32, len: u32) -> u32;
}

#[macro_export]
macro_rules! main {
    ($main:path) => {
        #[no_mangle]
        extern "C" fn k32s_main() {
            let main: fn() = $main;
            main()
        }
    };
}

pub fn exit(code: u32) -> ! {
    loop {
        unsafe { k32s_syscall(0, code, 0) };
    }
}
pub fn sleep_ms(ms: u32) {
    unsafe { k32s_syscall(2, ms, 0) };
}
pub fn uptime_ms() -> u32 {
    unsafe { k32s_syscall(3, 0, 0) }
}
pub fn arg() -> u32 {
    unsafe { k32s_syscall(4, 0, 0) }
}

pub struct Pin(u32);

impl Pin {
    pub fn output(number: u32) -> Option<Pin> {
        (unsafe { k32s_syscall(5, number, 1) } == 0).then_some(Pin(number))
    }
    pub fn input(number: u32) -> Option<Pin> {
        (unsafe { k32s_syscall(5, number, 0) } == 0).then_some(Pin(number))
    }
    pub fn set(&mut self, high: bool) {
        unsafe { k32s_syscall(6, self.0, high as u32) };
    }
    pub fn is_high(&self) -> bool {
        unsafe { k32s_syscall(7, self.0, 0) == 1 }
    }
}

pub struct Log;

impl fmt::Write for Log {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for chunk in s.as_bytes().chunks(32) {
            let mut words = [0u32; 8];
            for (i, b) in chunk.iter().enumerate() {
                words[i / 4] |= (*b as u32) << (i % 4 * 8);
            }
            unsafe { k32s_syscall_log(words.as_ptr(), chunk.len() as u32) };
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! println {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::Log, $($arg)*);
    }};
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("{info}");
    exit(101)
}
