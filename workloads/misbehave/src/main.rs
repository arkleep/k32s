#![no_std]
#![feature(asm_experimental_arch)]
#![no_main]

use core::arch::asm;
use core::hint::black_box;
use k32s_sdk::{arg, println, uptime_ms};

k32s_sdk::main!(main);

fn scribble(from: u32, to: u32) {
    for at in (from..to).step_by(4) {
        unsafe { core::ptr::write_volatile(at as *mut u32, 0xBAD0_BAD0) };
    }
}
fn jump(to: u32) {
    let f: extern "C" fn() = unsafe { core::mem::transmute(black_box(to) as usize) };
    f();
}
fn recurse(n: u32) -> u32 {
    if black_box(n) == 0 { 0 } else { n + recurse(n - 1) }
}

fn main() {
    let rule = arg();
    match rule {
        0 => {}
        1 => scribble(0x3F80_0000, 0x3FA0_0000),
        2 => scribble(0x3FFA_E000, 0x4000_0000),
        3 => scribble(0x3FF0_0000, 0x3FF2_0000),
        4 => scribble(0x3FF4_0000, 0x3FF8_0000),
        5 => scribble(0x6000_0000, 0x6004_0000),
        6 => scribble(0x4008_0000, 0x400A_0000),
        7 => unsafe { core::ptr::write_volatile(black_box(4) as *mut u32, 1) },
        8 => jump(0),
        9 => jump(0x4008_0400),
        10 => jump(0x3FA0_0000),
        11 => unsafe { asm!("ill") },
        12 => println!("{}", black_box(1u32) / unsafe { divisor() }),
        13 => unsafe {
            asm!("movi a1, 0xDEAD0000", "callx8 {0}", in(reg) recurse as *const (), in("a10") 50, options(noreturn))
        },
        14 => unsafe {
            asm!("movi a1, 0x3FFB8000", "callx8 {0}", in(reg) recurse as *const (), in("a10") 50, options(noreturn))
        },
        15 => loop {
            black_box(0);
        },
        16 => unsafe { asm!("rsil {0}, 15", "1: j 1b", out(reg) _) },
        17 => unsafe { asm!("wsr.vecbase {0}", "wsr.intenable {0}", "rsync", "1: j 1b", in(reg) 0) },
        18 => unsafe { asm!("break 1, 15") },
        _ => loop {
            uptime_ms();
        },
    }
    println!("rule {rule} broken without being stopped");
}

unsafe fn divisor() -> u32 {
    let out: u32;
    asm!("movi {0}, 0", "quou {0}, {0}, {0}", out(reg) out);
    out
}
