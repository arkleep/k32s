#![no_std]
#![cfg_attr(all(target_arch = "xtensa", feature = "esp32"), feature(asm_experimental_arch))]

use loader::{Layout, Plan};

#[cfg(any(test, feature = "esp32s3"))]
pub mod esp32s3;

#[cfg(all(feature = "esp32", target_arch = "xtensa"))]
pub mod esp32;
#[cfg(all(feature = "esp32", target_arch = "xtensa"))]
pub type Native = esp32::Esp32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Interrupt,
    Syscall,
    Fault(Fault),
    Stuck,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub cause: u32,
    pub pc: u32,
    pub addr: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NoSlot,
    NoMemory,
    BadImage(loader::Error),
}

pub type Args = [u32; 10];

pub trait Sandbox: Sized {
    const LAYOUT: Layout;
    const RAM_STEP: u32;

    fn new(elf: &[u8], flash_offset: u32, plan: &Plan, ram: u32) -> Result<Self, Error>;
    fn enter(&mut self) -> Exit;
    fn cycles(&self) -> u32;
    fn args(&self) -> Args;
    fn set_result(&mut self, value: u32);
}

#[cfg(any(test, all(feature = "esp32", target_arch = "xtensa")))]
#[inline(always)]
fn park_confirmed(attempts: u32, mut in_kernel: impl FnMut() -> bool) -> bool {
    for _ in 0..attempts {
        if in_kernel() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_requires_confirmation_that_user_execution_stopped() {
        let mut checks = 0;
        assert!(park_confirmed(3, || {
            checks += 1;
            checks == 3
        }));
        assert!(!park_confirmed(3, || false));
    }
}
