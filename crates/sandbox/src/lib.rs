#![no_std]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

use loader::{Layout, Plan};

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
