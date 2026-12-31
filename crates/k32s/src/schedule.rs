use proto::{round_up, Mode, FLASH_STEP};

use crate::api::{NodeState, NodeView, Workload};

fn flash(w: &Workload) -> u32 {
    round_up(w.size.max(1), if w.packed { blobstore::SECTOR } else { FLASH_STEP })
}

pub fn reserve(node: &mut NodeView, w: &Workload) {
    let used = &mut node.used;
    used.cpu += w.cpu_request;
    used.memory += w.memory;
    match w.mode {
        Mode::Trusted => used.trusted += 1,
        Mode::Untrusted => used.slots += 1,
    }
    used.gpio.extend(&w.gpio);
    if !used.images.contains(&w.image) {
        used.images.push(w.image.clone());
        used.flash += flash(w);
        if node.status.stored.as_ref().is_some_and(|s| !s.images.contains(&w.image)) {
            used.incoming += flash(w);
        }
    }
}

pub fn never_fits(w: &Workload, node: &NodeView) -> bool {
    node.status.stored.as_ref().is_some_and(|s| !s.images.contains(&w.image) && flash(w) > s.largest_gap)
}

pub fn incompatible(w: &Workload, status: &proto::NodeStatus) -> Option<String> {
    if status.chip != "esp32" {
        return Some(format!("wrong chip ({})", status.chip));
    }
    if w.packed && !status.capacity.packed {
        return Some("needs an agent that supports packed images".into());
    }
    if w.mode == Mode::Trusted && !status.allow_trusted {
        return Some("doesn't allow trusted workloads".into());
    }
    if w.agent.is_some() && w.agent != status.agent {
        return Some("runs another version of the agent than the image was built for".into());
    }
    None
}

pub fn short_sram(w: &Workload, status: &proto::NodeStatus) -> bool {
    w.mode == Mode::Trusted && status.capacity.sram.is_some_and(|free| free < w.sram)
}

fn obstacle(w: &Workload, node: &NodeView) -> Option<String> {
    let (cap, used) = (&node.status.capacity, &node.used);
    let short = |what: &str, need: u32, cap: u32, used: u32, unit: &str| {
        let free = cap.saturating_sub(used);
        (need > free).then(|| format!("needs {need}{unit} {what}, {free}{unit} free"))
    };
    match node.state {
        NodeState::Lost => return Some("not responding".into()),
        NodeState::Problem => return node.status.problem.clone(),
        NodeState::Unknown => return Some("silent since the server started".into()),
        NodeState::Ready => {}
    }
    if let Some(reason) = incompatible(w, &node.status) {
        return Some(reason);
    }
    if w.mode == Mode::Trusted && used.trusted > 0 {
        return Some("already runs a trusted workload".into());
    }
    if short_sram(w, &node.status) {
        return Some(format!("needs {}Ki contiguous sram, {}Ki free", w.sram / 1024, cap.sram.unwrap_or_default() / 1024));
    }
    if let Some(pin) = w.gpio.iter().find(|p| used.gpio.contains(p)) {
        return Some(format!("GPIO {pin} is taken"));
    }
    let new_flash = if used.images.contains(&w.image) { 0 } else { flash(w) / 1024 };
    let gap = node.status.stored.as_ref().map_or(cap.flash, |s| s.largest_gap) / 1024;
    short("CPU", w.cpu_request, cap.cpu, used.cpu, "m")
        .or_else(|| short("memory", w.memory / 1024, cap.memory / 1024, used.memory / 1024, "Ki"))
        .or_else(|| short("flash", new_flash, cap.flash / 1024, used.flash / 1024, "Ki"))
        .or_else(|| short("flash in one piece", new_flash, gap, used.incoming / 1024, "Ki"))
        .or_else(|| (w.mode == Mode::Untrusted && used.slots >= cap.slots).then(|| format!("already runs {} workloads", used.slots)))
}

fn free(node: &NodeView) -> f64 {
    let share = |cap: u32, used: u32| cap.saturating_sub(used) as f64 / cap.max(1) as f64;
    let (cap, used) = (&node.status.capacity, &node.used);
    share(cap.cpu, used.cpu) + share(cap.memory, used.memory) + share(cap.slots, used.slots)
}

pub fn place(w: &Workload, nodes: &[NodeView]) -> Result<usize, String> {
    let mut reasons = Vec::new();
    let mut best: Option<usize> = None;
    for (i, node) in nodes.iter().enumerate() {
        match obstacle(w, node) {
            Some(why) => reasons.push(format!("{}: {why}", node.status.node)),
            None if best.is_none_or(|b| free(node) > free(&nodes[b])) => best = Some(i),
            None => {}
        }
    }
    best.ok_or_else(|| if reasons.is_empty() { "no nodes have joined".into() } else { reasons.join("; ") })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::api::{Kind, Used};
    use proto::{Capacity, NodeStatus, Restart, Stored};

    pub fn status(node: &str) -> NodeStatus {
        NodeStatus {
            node: node.into(),
            chip: "esp32".into(),
            boot: 1,
            uptime_ms: 0,
            capacity: Capacity { sram: None, cpu: 1000, memory: 4096 * 1024, flash: 2432 * 1024, packed: false, slots: 6 },
            allow_trusted: false,
            agent: Some(proto::AgentId([1; 8])),
            problem: None,
            stored: None,
            workloads: vec![],
        }
    }
    fn node(name: &str) -> NodeView {
        NodeView { status: status(name), state: NodeState::Ready, silent_ms: Some(0), used: Used::default() }
    }
    pub fn workload(name: &str) -> Workload {
        Workload {
            name: name.into(),
            kind: Kind::Service,
            image: name.into(),
            size: 10_000,
            packed: false,
            mode: Mode::Untrusted,
            replicas: 1,
            restart: Restart::Always,
            cpu_request: 100,
            cpu_limit: 1000,
            memory: 65536,
            sram: 0,
            gpio: vec![],
            arg: 0,
            agent: None,
        }
    }

    #[test]
    fn picks_the_emptiest_node() {
        let mut nodes = [node("a"), node("b"), node("c")];
        let w = workload("w");
        for expect in [0, 1, 2, 0] {
            let i = place(&w, &nodes).unwrap();
            assert_eq!(i, expect);
            reserve(&mut nodes[i], &w);
        }
    }

    #[test]
    fn explains_why_nothing_fits() {
        assert_eq!(place(&workload("w"), &[]), Err("no nodes have joined".into()));
        type Change = fn(&mut Workload, &mut NodeView);
        let cases: [(&str, Change); 12] = [
            ("needs 100m CPU, 50m free", |_, n| n.used.cpu = 950),
            ("needs 64Ki memory, 32Ki free", |_, n| n.used.memory = 4064 * 1024),
            ("needs 64Ki flash, 0Ki free", |_, n| n.used.flash = 2432 * 1024),
            ("already runs 6 workloads", |_, n| n.used.slots = 6),
            ("GPIO 25 is taken", |w, n| (w.gpio, n.used.gpio) = (vec![25], vec![4, 25])),
            ("doesn't allow trusted workloads", |w, _| w.mode = Mode::Trusted),
            ("already runs a trusted workload", |w, n| (w.mode, n.status.allow_trusted, n.used.trusted) = (Mode::Trusted, true, 1)),
            ("runs another version of the agent than the image was built for", |w, _| w.agent = Some(proto::AgentId([2; 8]))),
            ("silent since the server started", |_, n| n.state = NodeState::Unknown),
            ("not responding", |_, n| n.state = NodeState::Lost),
            ("safe mode", |_, n| (n.state, n.status.problem) = (NodeState::Problem, Some("safe mode".into()))),
            ("wrong chip (esp32s3)", |_, n| n.status.chip = "esp32s3".into()),
        ];
        for (reason, change) in cases {
            let (mut w, mut n) = (workload("w"), node("a"));
            change(&mut w, &mut n);
            assert_eq!(place(&w, &[n]), Err(format!("a: {reason}")));
        }
    }

    #[test]
    fn packed_images_need_capable_nodes_and_share_only_storage() {
        let mut n = node("a");
        let w = Workload { packed: true, ..workload("small") };
        assert!(place(&w, &[n.clone()]).unwrap_err().contains("packed images"));
        n.status.capacity.packed = true;
        n.status.capacity.flash = FLASH_STEP + 3 * blobstore::SECTOR;
        reserve(&mut n, &w);
        reserve(&mut n, &w);
        assert_eq!((n.used.flash, n.used.memory), (12 * 1024, 128 * 1024));
        let xip = workload("large");
        assert_eq!(place(&xip, &[n.clone()]), Ok(0));
        reserve(&mut n, &xip);
        assert_eq!(n.used.flash, n.status.capacity.flash);
    }

    #[test]
    fn shares_flash_between_copies_of_an_image() {
        let mut n = node("a");
        reserve(&mut n, &workload("w"));
        reserve(&mut n, &workload("w"));
        assert_eq!((n.used.flash, n.used.slots), (65536, 2));
    }

    #[test]
    fn compacting_nodes_only_need_total_space_for_distinct_images() {
        let mut n = node("a");
        n.status.capacity.flash = 5 * FLASH_STEP;
        let first = Workload { size: FLASH_STEP + 1, ..workload("first") };
        let next = Workload { size: 3 * FLASH_STEP, ..workload("next") };
        reserve(&mut n, &first);
        reserve(&mut n, &first);
        assert_eq!(place(&next, &[n.clone()]), Ok(0));
        reserve(&mut n, &next);
        assert_eq!(n.used.flash, n.status.capacity.flash);
        assert_eq!(place(&workload("extra"), &[n]), Err("a: needs 64Ki flash, 0Ki free".into()));
    }

    #[test]
    fn needs_flash_in_one_piece() {
        let large = Workload { size: 768 * 1024, ..workload("large") };
        let mut n = node("a");
        n.status.stored = Some(Stored { images: vec!["w".into()], largest_gap: 512 * 1024 });
        assert_eq!(place(&large, &[n.clone()]), Err("a: needs 768Ki flash in one piece, 512Ki free".into()));
        assert!(never_fits(&large, &n) && !never_fits(&workload("w"), &n));
        n.status.stored.as_mut().unwrap().largest_gap = 832 * 1024;
        reserve(&mut n, &workload("w"));
        assert_eq!((place(&large, &[n.clone()]), n.used.incoming), (Ok(0), 0));
        reserve(&mut n, &Workload { size: 100 * 1024, ..workload("new") });
        assert_eq!(place(&large, &[n]), Err("a: needs 768Ki flash in one piece, 704Ki free".into()));
    }
}
