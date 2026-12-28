pub mod mdns;

use serde::{Deserialize, Serialize};

pub const PORT: u16 = 6532;
pub const POLL_MS: u32 = 5000;
pub const FOLLOW_POLL_MS: u32 = 1000;
pub const RAM_STEP: u32 = 32 * 1024;
pub const FLASH_STEP: u32 = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Restart {
    #[default]
    Always,
    OnFailure,
    Never,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Untrusted,
    Trusted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Pending,
    Pulling,
    Running,
    Backoff,
    Succeeded,
    Failed,
}
impl Phase {
    pub fn finished(self) -> bool {
        matches!(self, Phase::Succeeded | Phase::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkloadSpec {
    pub uid: u64,
    pub name: String,
    pub image: String,
    pub size: u32,
    pub mode: Mode,
    pub restart: Restart,
    pub cpu_request: u32,
    pub cpu_limit: u32,
    pub memory: u32,
    pub gpio: Vec<u8>,
    pub arg: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogChunk {
    pub from: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkloadStatus {
    pub uid: u64,
    pub phase: Phase,
    pub reason: String,
    pub restarts: u32,
    pub cpu: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<LogChunk>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Capacity {
    pub cpu: u32,
    pub memory: u32,
    pub flash: u32,
    pub slots: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stored {
    pub images: Vec<String>,
    pub largest_gap: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeStatus {
    pub node: String,
    pub chip: String,
    pub boot: u32,
    pub uptime_ms: u64,
    pub capacity: Capacity,
    pub allow_trusted: bool,
    pub problem: Option<String>,
    #[serde(default)]
    pub stored: Option<Stored>,
    pub workloads: Vec<WorkloadStatus>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Desired {
    pub poll_ms: u32,
    pub workloads: Vec<WorkloadSpec>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeConfig {
    pub ssid: String,
    pub password: String,
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub allow_trusted: bool,
}
impl NodeConfig {
    pub const FLASH_OFFSET: u32 = 0xE000;
    pub const FLASH_LEN: usize = 0x1000;
}

pub fn esp32_pin_usable(pin: u8) -> bool {
    matches!(pin, 0 | 2 | 4 | 5 | 12..=15 | 18 | 19 | 21..=23 | 25..=27 | 32..=39)
}
pub fn esp32_pin_input_only(pin: u8) -> bool {
    pin >= 34
}

pub fn round_up(value: u32, step: u32) -> u32 {
    value.div_ceil(step) * step
}
