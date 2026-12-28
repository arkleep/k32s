use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;

use crate::api::{Applied, Logs, NodeView, Workload, WorkloadView};

pub struct Client {
    base: String,
}

impl Client {
    pub fn new(server: &str) -> Self {
        Client { base: format!("http://{server}/v1") }
    }

    fn send(&self, request: minreq::Request) -> Result<minreq::Response> {
        let response = request.with_timeout(30).send().with_context(|| format!("no answer from the server at {}", self.base))?;
        if response.status_code != 200 {
            bail!("{}", response.as_str().unwrap_or("the server failed"));
        }
        Ok(response)
    }
    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(serde_json::from_slice(self.send(minreq::get(format!("{}{path}", self.base)))?.as_bytes())?)
    }

    pub fn apply(&self, workload: &Workload, elf: Vec<u8>) -> Result<Applied> {
        self.send(minreq::post(format!("{}/images", self.base)).with_body(elf))?;
        let request = minreq::post(format!("{}/workloads", self.base)).with_header("Content-Type", "application/json");
        Ok(serde_json::from_slice(self.send(request.with_body(serde_json::to_vec(workload)?))?.as_bytes())?)
    }
    pub fn workloads(&self) -> Result<Vec<WorkloadView>> {
        self.get("/workloads")
    }
    pub fn nodes(&self) -> Result<Vec<NodeView>> {
        self.get("/nodes")
    }
    pub fn delete(&self, name: &str) -> Result<()> {
        self.send(minreq::delete(format!("{}/workloads/{name}", self.base))).map(drop)
    }
    pub fn forget(&self, node: &str) -> Result<()> {
        self.send(minreq::delete(format!("{}/nodes/{node}", self.base))).map(drop)
    }
    pub fn logs(&self, workload: &str, index: u32, after: i64, follow: bool) -> Result<Logs> {
        self.get(&format!("/logs/{workload}/{index}?after={after}&follow={follow}"))
    }
}
