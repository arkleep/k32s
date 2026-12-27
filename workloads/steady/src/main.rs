#![no_std]
#![feature(asm_experimental_arch)]
#![no_main]

use core::hint::black_box;
use k32s_sdk::{exit, println, sleep_ms, uptime_ms};

k32s_sdk::main!(main);

static PRIMES: [u32; 8] = [2, 3, 5, 7, 11, 13, 17, 19];
static mut MARKS: [u32; 4096] = [0; 4096];
static mut STARTED: u32 = 0x1234_5678;

fn sum_to(n: u32) -> u32 {
    if black_box(n) == 0 { 0 } else { n + sum_to(n - 1) }
}

fn syscalls_in_loop() -> u32 {
    let count: u32;
    unsafe {
        core::arch::asm!(
            "movi a8, 5", "movi {0}, 0",
            "loop a8, 1f", "addi {0}, {0}, 1", "movi a2, 3", "syscall", "1:",
            out(reg) count, out("a2") _, out("a8") _
        )
    };
    count
}

fn main() {
    let marks = unsafe { &mut *core::ptr::addr_of_mut!(MARKS) };
    let started = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(STARTED)) };
    if started != 0x1234_5678 || marks.iter().any(|m| black_box(*m) != 0) {
        println!("BROKEN initial memory");
        exit(1);
    }
    for round in 0u32.. {
        for (i, m) in marks.iter_mut().enumerate() {
            *m = round ^ (i as u32 * 7919);
        }
        for _ in 0..20 {
            let deep = sum_to(100);
            let primes: u32 = PRIMES.iter().map(|p| black_box(*p)).sum();
            if deep != 5050 || primes != 77 {
                println!("BROKEN registers: {deep} {primes}");
                exit(2);
            }
        }
        if let Some(i) = marks.iter().enumerate().position(|(i, m)| black_box(*m) != round ^ (i as u32 * 7919)) {
            println!("BROKEN memory at {i}");
            exit(3);
        }
        let looped = syscalls_in_loop();
        if looped != 5 {
            println!("BROKEN loop: {looped} of 5 rounds");
            exit(4);
        }
        if round % 50 == 0 {
            println!("round {round} at {} ms", uptime_ms());
        }
        sleep_ms(10);
    }
}
