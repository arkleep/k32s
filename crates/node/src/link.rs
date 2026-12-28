use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use proto::{mdns, Desired, NodeStatus};

use crate::http::request;

const LONGEST_ANSWER: usize = 64 * 1024;

pub struct Link {
    server: String,
}

impl Link {
    pub fn new(server: &str) -> Self {
        Link { server: server.into() }
    }

    pub fn poll(&self, status: &NodeStatus) -> Result<Desired, String> {
        let body = serde_json::to_vec(status).map_err(|e| e.to_string())?;
        let answer = request(&self.server, "POST", "/v1/poll", &body)?.read_all(LONGEST_ANSWER)?;
        serde_json::from_slice(&answer).map_err(|e| e.to_string())
    }

    pub fn download(&self, image: &str, mut sink: impl FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
        let mut body = request(&self.server, "GET", &format!("/v1/images/{image}"), &[])?;
        let mut buffer = vec![0; 4096];
        loop {
            match body.read(&mut buffer)? {
                0 => return Ok(()),
                len => sink(&buffer[..len])?,
            }
        }
    }
}

pub fn discover(wait: Duration) -> Option<String> {
    let started = Instant::now();
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    let mut buffer = [0; 512];
    let mut id = 1;
    while started.elapsed() < wait {
        socket.send_to(&mdns::query(id), SocketAddrV4::new(mdns::GROUP.into(), mdns::PORT)).ok()?;
        while let Ok((len, from)) = socket.recv_from(&mut buffer) {
            if let Some(port) = mdns::port(&buffer[..len], id) {
                return Some(format!("{}:{port}", from.ip()));
            }
        }
        id += 1;
    }
    None
}
