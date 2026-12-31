use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use node::{Image, Link, LogBuffer, Node, Outcome, Runtime, Tries};
use proto::{NodeStatus, Phase, Restart, WorkloadSpec};

use crate::api::{Instance, Workload};
use crate::client::Client;
use crate::cluster::Cluster;
use crate::{manifest, schedule, server};

struct Simulated {
    link: Link,
    store: HashMap<String, Vec<u8>>,
}
impl Runtime for Simulated {
    type Run = u32;
    fn keep(&mut self, images: Vec<String>, deploying: bool) {
        if deploying {
            self.store.retain(|image, _| images.contains(image));
        }
    }
    fn image(&mut self, spec: &WorkloadSpec) -> Image {
        if !self.store.contains_key(&spec.image) {
            let mut data = Vec::new();
            let got = self.link.download(&spec.image, |part| {
                data.extend(part);
                Ok(())
            });
            if let Err(e) = got {
                return Image::Failed(e);
            }
            assert_eq!(blobstore::to_hex(&blobstore::digest(&data)), spec.image);
            self.store.insert(spec.image.clone(), data);
        }
        Image::Ready
    }
    fn start(&mut self, spec: &WorkloadSpec, log: Arc<Mutex<LogBuffer>>, _: Tries) -> Result<u32, String> {
        log.lock().unwrap().push(format!("{} got {}\n", spec.name, spec.arg).as_bytes());
        Ok(spec.arg)
    }
    fn outcome(&mut self, run: &mut u32) -> Option<Outcome> {
        (*run != 0).then(|| Outcome::Exited(*run - 1))
    }
    fn stop(&mut self, run: &mut u32) {
        *run = 1;
    }
    fn cpu_us(&self, _: &u32) -> u64 {
        0
    }
}

struct Board {
    name: &'static str,
    link: Link,
    node: Node<Simulated>,
    now: u64,
}
impl Board {
    fn new(name: &'static str, address: &str) -> Self {
        let runtime = Simulated { link: Link::new(address), store: HashMap::new() };
        Board { name, link: Link::new(address), node: Node::new(runtime, None), now: 0 }
    }
    fn poll(&mut self) {
        self.now += 5000;
        self.node.tick(self.now);
        let workloads = self.node.status(self.now);
        let desired = self.link.poll(&NodeStatus { workloads: workloads.clone(), ..schedule::tests::status(self.name) }).unwrap();
        self.node.delivered(&workloads);
        self.node.apply(desired.workloads);
        self.node.tick(self.now);
    }
}

fn start_server() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let cluster = Arc::new(Mutex::new(Cluster::open(Path::new(":memory:")).unwrap()));
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, server::router(cluster)).await.unwrap();
        })
    });
    address
}

fn deploy(client: &Client, name: &str, change: impl FnOnce(&mut Workload)) {
    let elf = manifest::tests::elf(name.len() as u8);
    let mut w = schedule::tests::workload(name);
    w.image = blobstore::to_hex(&blobstore::digest(&elf));
    w.size = elf.len() as u32;
    change(&mut w);
    client.apply(&w, elf).unwrap();
}
fn instances(client: &Client, name: &str) -> Vec<Instance> {
    client.workloads().unwrap().into_iter().find(|w| w.workload.name == name).unwrap().instances
}

#[test]
fn a_cluster_of_two_simulated_boards() {
    let address = start_server();
    let client = Client::new(&address);
    let (mut a, mut b) = (Board::new("a", &address), Board::new("b", &address));
    a.poll();
    b.poll();
    deploy(&client, "web", |w| w.replicas = 2);
    deploy(&client, "done", |w| (w.arg, w.restart) = (1, Restart::OnFailure));
    deploy(&client, "crash", |w| w.arg = 4);
    for _ in 0..8 {
        a.poll();
        b.poll();
    }
    let web = instances(&client, "web");
    let mut on: Vec<&str> = web.iter().map(|i| i.node.as_deref().unwrap()).collect();
    on.sort();
    assert_eq!(on, ["a", "b"]);
    assert!(web.iter().all(|i| i.phase == Phase::Running));
    assert_eq!(instances(&client, "done")[0].phase, Phase::Succeeded);
    let crash = &instances(&client, "crash")[0];
    assert!(crash.restarts >= 2);
    assert_eq!(crash.reason, "exited with code 3");
    assert_eq!(client.logs("done", 0, 0, false).unwrap().text, "done-0 got 1\n");
    client.delete("web").unwrap();
    a.poll();
    a.poll();
    assert!(client.delete("web").unwrap_err().to_string().contains("not found"));
    let error = client.apply(&Workload { gpio: vec![6], ..schedule::tests::workload("bad") }, vec![1; 9]).unwrap_err();
    assert!(error.to_string().contains("upload the image first"), "{error}");
}
