use proto::{Mode, NodeStatus, Phase, Restart};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Service,
    Job,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workload {
    pub name: String,
    pub kind: Kind,
    pub image: String,
    pub size: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub packed: bool,
    pub mode: Mode,
    pub replicas: u32,
    pub restart: Restart,
    pub cpu_request: u32,
    pub cpu_limit: u32,
    pub memory: u32,
    #[serde(default)]
    pub sram: u32,
    pub gpio: Vec<u8>,
    pub arg: u32,
    #[serde(default)]
    pub agent: Option<proto::AgentId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Instance {
    pub uid: u64,
    pub workload: String,
    pub index: u32,
    pub node: Option<String>,
    pub phase: Phase,
    pub reason: String,
    pub restarts: u32,
    pub cpu: u32,
}
impl Instance {
    pub fn name(&self) -> String {
        format!("{}-{}", self.workload, self.index)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkloadView {
    pub workload: Workload,
    pub instances: Vec<Instance>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum NodeState {
    Unknown,
    Ready,
    Problem,
    Lost,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeView {
    pub status: NodeStatus,
    pub state: NodeState,
    pub silent_ms: Option<u64>,
    pub used: Used,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Used {
    pub cpu: u32,
    pub memory: u32,
    pub flash: u32,
    pub incoming: u32,
    pub slots: u32,
    pub trusted: u32,
    pub gpio: Vec<u8>,
    pub images: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Applied {
    Created,
    Scaled,
    Replaced,
    Unchanged,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Logs {
    pub next: i64,
    pub text: String,
}
