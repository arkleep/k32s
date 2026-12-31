pub mod mdns;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AgentId(pub [u8; 8]);

impl From<AgentId> for String {
    fn from(id: AgentId) -> Self {
        format!("{:016x}", u64::from_be_bytes(id.0))
    }
}

impl TryFrom<String> for AgentId {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        let error = "expected a 16-digit hexadecimal agent ID";
        if value.len() != 16 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(error);
        }
        u64::from_str_radix(&value, 16).map(|id| Self(id.to_be_bytes())).map_err(|_| error)
    }
}

fn reported_agent<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<AgentId>, D::Error> {
    Option::<String>::deserialize(d)?.filter(|s| !s.is_empty()).map(AgentId::try_from).transpose().map_err(serde::de::Error::custom)
}

pub const PORT: u16 = 6532;
pub const POLL_MS: u32 = 5000;
pub const FOLLOW_POLL_MS: u32 = 1000;
pub const RAM_STEP: u32 = 32 * 1024;
pub const SRAM_STEP: u32 = 8 * 1024;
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub packed: bool,
    pub mode: Mode,
    pub restart: Restart,
    pub cpu_request: u32,
    pub cpu_limit: u32,
    pub memory: u32,
    #[serde(default)]
    pub sram: u32,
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
    #[serde(default)]
    pub sram: Option<u32>,
    pub cpu: u32,
    pub memory: u32,
    pub flash: u32,
    #[serde(default)]
    pub packed: bool,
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
    #[serde(default, deserialize_with = "reported_agent", skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentId>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_nodes_have_no_agent_id() {
        let old = r#"{"node":"a","chip":"esp32","boot":1,"uptime_ms":10,"capacity":{"cpu":1000,"memory":100,"flash":100,"slots":6},"allow_trusted":false,"workloads":[]}"#;
        let mut status: NodeStatus = serde_json::from_str(old).unwrap();
        assert_eq!(status.agent, None);
        assert!(!status.capacity.packed);
        status.agent = Some(AgentId([0xab; 8]));
        let json = serde_json::to_string(&status).unwrap();
        assert!(json.contains("abababababababab"));
        assert_eq!(serde_json::from_str::<NodeStatus>(&json).unwrap(), status);
        assert!(serde_json::from_str::<NodeStatus>(&json.replace("abababababababab", "abcd")).is_err());
    }
}
