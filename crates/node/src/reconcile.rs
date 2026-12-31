use std::sync::{Arc, Mutex};

use proto::{Phase, Restart, WorkloadSpec, WorkloadStatus};

use crate::{delay_ms, LogBuffer, STABLE_MS};

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Exited(u32),
    Crashed(String),
}

pub enum Image {
    Ready,
    Pulling,
    Failed(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tries {
    pub restarts: u32,
    pub failures: u32,
}

pub struct Past {
    pub tries: Tries,
    pub ran_ms: u64,
    pub outcome: Outcome,
    pub log: String,
}

pub trait Runtime {
    type Run;
    fn keep(&mut self, images: Vec<String>, deploying: bool);
    fn image(&mut self, spec: &WorkloadSpec) -> Image;
    fn recall(&mut self, _spec: &WorkloadSpec) -> Option<Past> {
        None
    }
    fn start(&mut self, spec: &WorkloadSpec, log: Arc<Mutex<LogBuffer>>, tries: Tries) -> Result<Self::Run, String>;
    fn outcome(&mut self, run: &mut Self::Run) -> Option<Outcome>;
    fn stop(&mut self, run: &mut Self::Run);
    fn cpu_us(&self, run: &Self::Run) -> u64;
}

enum State<Run> {
    Waiting { until: u64, phase: Phase },
    Running { run: Run, since: u64, sampled: (u64, u64) },
    Done(Phase),
}

struct Item<Run> {
    spec: WorkloadSpec,
    state: State<Run>,
    reason: String,
    tries: Tries,
    fresh: bool,
    untold: bool,
    leaving: bool,
    log: Arc<Mutex<LogBuffer>>,
}

pub struct Node<R: Runtime> {
    pub runtime: R,
    paused: Option<String>,
    items: Vec<Item<R::Run>>,
}

impl<R: Runtime> Node<R> {
    pub fn new(runtime: R, paused: Option<String>) -> Self {
        Node { runtime, paused, items: Vec::new() }
    }

    pub fn problem(&self) -> Option<String> {
        self.paused.clone()
    }

    pub fn resume(&mut self) {
        if self.paused.take().is_some() {
            self.items.iter_mut().for_each(|i| i.reason.clear());
        }
    }

    pub fn apply(&mut self, desired: Vec<WorkloadSpec>) {
        for item in &mut self.items {
            if !item.leaving && !desired.contains(&item.spec) {
                item.leaving = true;
                if let State::Running { run, .. } = &mut item.state {
                    self.runtime.stop(run);
                }
            }
        }
        for spec in desired {
            if self.items.iter().all(|i| i.leaving || i.spec != spec) {
                self.items.push(Item {
                    spec,
                    state: State::Waiting { until: 0, phase: Phase::Pending },
                    reason: String::new(),
                    tries: Tries::default(),
                    fresh: true,
                    untold: false,
                    leaving: false,
                    log: Arc::default(),
                });
            }
        }
    }

    pub fn tick(&mut self, now: u64) {
        for item in &mut self.items {
            if let State::Running { run, since, .. } = &mut item.state {
                if let Some(outcome) = self.runtime.outcome(run) {
                    let ran = now - *since;
                    item.ended(outcome, ran, now);
                }
            }
        }
        let before = self.items.len();
        self.items.retain(|i| !i.leaving || matches!(i.state, State::Running { .. }));
        if self.items.iter().any(|i| i.leaving) {
            return;
        }
        let deploying = self.items.iter().any(|i| i.fresh);
        if deploying || self.items.len() != before {
            self.runtime.keep(self.items.iter().map(|i| i.spec.image.clone()).collect(), deploying);
        }
        for item in &mut self.items {
            if core::mem::take(&mut item.fresh) {
                if let Some(past) = self.runtime.recall(&item.spec) {
                    item.tries = past.tries;
                    item.log.lock().unwrap().push(past.log.as_bytes());
                    item.ended(past.outcome, past.ran_ms, now);
                    item.untold = true;
                }
            }
            let State::Waiting { until, phase } = &mut item.state else { continue };
            if let Some(paused) = &self.paused {
                item.reason = paused.clone();
                continue;
            }
            if now < *until || item.untold {
                continue;
            }
            let failed = match self.runtime.image(&item.spec) {
                Image::Pulling => {
                    *phase = Phase::Pulling;
                    continue;
                }
                Image::Failed(reason) => reason,
                Image::Ready => match self.runtime.start(&item.spec, item.log.clone(), item.tries) {
                    Ok(run) => {
                        item.state = State::Running { run, since: now, sampled: (now, 0) };
                        continue;
                    }
                    Err(reason) => reason,
                },
            };
            item.reason = failed;
            item.wait(now);
        }
    }

    pub fn status(&mut self, now: u64) -> Vec<WorkloadStatus> {
        let mut out = Vec::new();
        for item in self.items.iter_mut().filter(|i| !i.leaving) {
            let mut cpu = 0;
            let phase = match &mut item.state {
                State::Waiting { phase, .. } => *phase,
                State::Done(phase) => *phase,
                State::Running { run, sampled, .. } => {
                    let used = self.runtime.cpu_us(run);
                    if now > sampled.0 {
                        cpu = ((used - sampled.1) / (now - sampled.0)) as u32;
                        *sampled = (now, used);
                    }
                    Phase::Running
                }
            };
            out.push(WorkloadStatus {
                uid: item.spec.uid,
                phase,
                reason: item.reason.clone(),
                restarts: item.tries.restarts,
                cpu,
                log: item.log.lock().unwrap().chunk(),
            });
        }
        out
    }

    pub fn has_news(&self) -> bool {
        self.items.iter().any(|i| i.untold)
    }

    pub fn delivered(&mut self, statuses: &[WorkloadStatus]) {
        for item in &mut self.items {
            item.untold &= !statuses.iter().any(|s| s.uid == item.spec.uid && s.reason == item.reason);
        }
        for (status, log) in statuses.iter().filter_map(|s| Some((s, s.log.as_ref()?))) {
            if let Some(item) = self.items.iter().find(|i| !i.leaving && i.spec.uid == status.uid) {
                item.log.lock().unwrap().acknowledge(log);
            }
        }
    }
}

impl<Run> Item<Run> {
    fn ended(&mut self, outcome: Outcome, ran: u64, now: u64) {
        let ok = outcome == Outcome::Exited(0);
        self.reason = match outcome {
            Outcome::Exited(code) => format!("exited with code {code}"),
            Outcome::Crashed(why) => why,
        };
        let again = match self.spec.restart {
            Restart::Always => true,
            Restart::OnFailure => !ok,
            Restart::Never => false,
        };
        if !again {
            self.state = State::Done(if ok { Phase::Succeeded } else { Phase::Failed });
            return;
        }
        if ran >= STABLE_MS {
            self.tries.failures = 0;
        }
        self.tries.restarts += 1;
        self.wait(now);
    }

    fn wait(&mut self, now: u64) {
        self.state = State::Waiting { until: now + delay_ms(self.tries.failures), phase: Phase::Backoff };
        self.tries.failures += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::Mode;

    #[derive(Default)]
    struct Fake {
        ready: bool,
        starts: u32,
        next: Option<Outcome>,
        past: Option<Past>,
        stopping: bool,
        slow_stop: bool,
        full: bool,
        deployments: Vec<Vec<String>>,
    }
    impl Runtime for Fake {
        type Run = ();
        fn keep(&mut self, images: Vec<String>, deploying: bool) {
            if deploying {
                self.deployments.push(images);
            }
        }
        fn image(&mut self, _: &WorkloadSpec) -> Image {
            if self.ready {
                Image::Ready
            } else {
                Image::Pulling
            }
        }
        fn recall(&mut self, _: &WorkloadSpec) -> Option<Past> {
            self.past.take()
        }
        fn start(&mut self, _: &WorkloadSpec, log: Arc<Mutex<LogBuffer>>, _: Tries) -> Result<(), String> {
            if self.full {
                return Err("no memory".into());
            }
            self.starts += 1;
            log.lock().unwrap().push(b"hi\n");
            Ok(())
        }
        fn outcome(&mut self, _: &mut ()) -> Option<Outcome> {
            if self.stopping && !self.slow_stop {
                self.stopping = false;
                return Some(Outcome::Crashed("stopped".into()));
            }
            self.next.take()
        }
        fn stop(&mut self, _: &mut ()) {
            self.stopping = true;
        }
        fn cpu_us(&self, _: &()) -> u64 {
            250_000
        }
    }
    fn spec(uid: u64, restart: Restart) -> WorkloadSpec {
        WorkloadSpec {
            uid,
            name: format!("w{uid}"),
            image: "00".into(),
            size: 1,
            packed: false,
            mode: Mode::Untrusted,
            restart,
            cpu_request: 0,
            cpu_limit: 1000,
            memory: 32768,
            sram: 0,
            gpio: vec![],
            arg: 0,
        }
    }
    fn node(restart: Restart) -> Node<Fake> {
        let mut node = Node::new(Fake { ready: true, ..Default::default() }, None);
        node.apply(vec![spec(1, restart)]);
        node.tick(0);
        node
    }
    fn phase(node: &mut Node<Fake>) -> Phase {
        node.status(0)[0].phase
    }

    #[test]
    fn prepares_once_per_deployment_even_for_cached_images() {
        let mut node = node(Restart::Always);
        let first = spec(1, Restart::Always);
        let second = spec(2, Restart::Always);
        node.apply(vec![first.clone()]);
        node.tick(1);
        node.runtime.next = Some(Outcome::Exited(1));
        node.tick(2);
        node.tick(1002);
        assert_eq!(node.runtime.deployments.len(), 1);
        node.apply(vec![first.clone(), second]);
        node.tick(1003);
        assert_eq!(node.runtime.deployments[1], ["00", "00"]);
        node.apply(vec![first]);
        node.tick(1004);
        assert_eq!(node.runtime.deployments.len(), 2);
    }

    #[test]
    fn waits_for_the_image() {
        let mut node = Node::new(Fake::default(), None);
        node.apply(vec![spec(1, Restart::Always)]);
        assert_eq!(phase(&mut node), Phase::Pending);
        node.tick(0);
        assert_eq!(phase(&mut node), Phase::Pulling);
        node.runtime.ready = true;
        node.tick(1);
        assert_eq!(node.status(1001)[0].cpu, 250);
        assert_eq!(phase(&mut node), Phase::Running);
    }

    #[test]
    fn restarts_follow_the_policy() {
        let crash = Outcome::Crashed("null pointer".into());
        for (restart, outcome, expect) in [
            (Restart::Always, Outcome::Exited(0), Phase::Backoff),
            (Restart::Always, crash.clone(), Phase::Backoff),
            (Restart::OnFailure, Outcome::Exited(0), Phase::Succeeded),
            (Restart::OnFailure, Outcome::Exited(3), Phase::Backoff),
            (Restart::Never, Outcome::Exited(0), Phase::Succeeded),
            (Restart::Never, crash, Phase::Failed),
        ] {
            let mut node = node(restart);
            node.runtime.next = Some(outcome);
            node.tick(10);
            assert_eq!(phase(&mut node), expect);
        }
    }

    #[test]
    fn waits_longer_after_each_crash() {
        let mut node = node(Restart::Always);
        let mut now = 0;
        for delay in [1000, 2000, 4000] {
            node.runtime.next = Some(Outcome::Exited(1));
            node.tick(now);
            let starts = node.runtime.starts;
            node.tick(now + delay - 1);
            assert_eq!(node.runtime.starts, starts);
            now += delay;
            node.tick(now);
            assert_eq!(node.runtime.starts, starts + 1);
        }
        node.runtime.next = Some(Outcome::Exited(1));
        now += STABLE_MS;
        node.tick(now);
        node.tick(now + 1000);
        assert_eq!(node.runtime.starts, 5);
        assert_eq!(node.status(0)[0].restarts, 4);
    }

    #[test]
    fn starts_a_replacement_only_after_the_old_one_stopped() {
        let mut node = node(Restart::Always);
        node.runtime.slow_stop = true;
        node.apply(vec![spec(2, Restart::Always)]);
        node.tick(1);
        assert_eq!(node.runtime.starts, 1);
        assert_eq!(node.runtime.deployments.len(), 1);
        assert_eq!(node.status(1).len(), 1);
        node.runtime.slow_stop = false;
        node.tick(2);
        assert_eq!((node.runtime.starts, node.items.len()), (2, 1));
        assert_eq!(node.runtime.deployments.len(), 2);
    }

    #[test]
    fn reports_and_retries_a_failed_start() {
        let mut node = Node::new(Fake { ready: true, full: true, ..Default::default() }, None);
        node.apply(vec![spec(1, Restart::Never)]);
        node.tick(0);
        let status = node.status(0).remove(0);
        assert_eq!((status.phase, status.reason.as_str(), status.restarts), (Phase::Backoff, "no memory", 0));
        node.runtime.full = false;
        node.tick(1000);
        assert_eq!(phase(&mut node), Phase::Running);
    }

    #[test]
    fn a_paused_node_starts_nothing() {
        let mut node = Node::new(Fake { ready: true, ..Default::default() }, Some("safe mode".into()));
        node.apply(vec![spec(1, Restart::Always)]);
        node.tick(0);
        assert_eq!((node.runtime.starts, node.status(0)[0].reason.as_str()), (0, "safe mode"));
        assert_eq!(node.problem().as_deref(), Some("safe mode"));
        node.resume();
        node.tick(1);
        let status = node.status(1).remove(0);
        assert_eq!((status.phase, status.reason.as_str(), node.problem()), (Phase::Running, "", None));
    }

    #[test]
    fn replaces_a_workload_that_reuses_a_uid() {
        let mut node = node(Restart::Always);
        let new = WorkloadSpec { arg: 7, ..spec(1, Restart::Always) };
        node.runtime.slow_stop = true;
        node.apply(vec![new.clone()]);
        node.tick(1);
        assert_eq!((node.runtime.starts, phase(&mut node)), (1, Phase::Pending));
        node.runtime.slow_stop = false;
        node.apply(vec![new.clone()]);
        node.tick(2);
        assert_eq!((node.runtime.starts, node.items.len()), (2, 1));
        assert_eq!(node.runtime.deployments.len(), 2);
        assert_eq!(node.items[0].spec, new);
    }

    #[test]
    fn continues_after_a_crash_that_rebooted_the_node() {
        let past = |outcome| Some(Past { tries: Tries { restarts: 3, failures: 2 }, ran_ms: 5000, outcome, log: "bye\n".into() });
        let start = |restart, outcome| {
            let mut node = Node::new(Fake { ready: true, past: past(outcome), ..Default::default() }, None);
            node.apply(vec![spec(1, restart)]);
            node.tick(0);
            node
        };
        let mut node = start(Restart::Always, Outcome::Crashed("null pointer".into()));
        let status = node.status(0).remove(0);
        assert_eq!((status.phase, status.reason.as_str(), status.restarts), (Phase::Backoff, "null pointer", 4));
        assert_eq!(status.log.unwrap().text, "bye\n");
        node.tick(4000);
        assert_eq!((node.runtime.starts, node.has_news()), (0, true));
        let sent = node.status(4000);
        node.delivered(&sent);
        assert!(!node.has_news());
        node.tick(3999);
        assert_eq!(node.runtime.starts, 0);
        node.tick(4000);
        assert_eq!((node.runtime.starts, phase(&mut node)), (1, Phase::Running));
        assert_eq!(phase(&mut start(Restart::OnFailure, Outcome::Exited(0))), Phase::Succeeded);
    }

    #[test]
    fn trusted_jobs_finish_only_after_the_teardown_reboot() {
        use crate::recovery::{completion, START_FAILED};
        let restart = Restart::Never;
        assert!(completion(restart, false, 0).is_none());
        assert!(completion(restart, true, 1).is_none());
        assert!(completion(Restart::Always, true, 0).is_none());
        let completed = completion(restart, true, 0).unwrap();
        assert_eq!(completed.outcome(false, false, ""), None);
        for (result, expected) in [(completed, Phase::Succeeded), (START_FAILED, Phase::Failed)] {
            let past = Past { tries: Tries::default(), ran_ms: 10, outcome: result.outcome(true, false, "").unwrap(), log: String::new() };
            let mut board = Node::new(Fake { ready: true, past: Some(past), ..Default::default() }, None);
            board.apply(vec![WorkloadSpec { mode: Mode::Trusted, ..spec(1, restart) }]);
            board.tick(0);
            assert_eq!(phase(&mut board), expected);
            assert_eq!(board.runtime.starts, 0);
        }
    }

    #[test]
    fn restores_only_the_same_trusted_description() {
        use crate::recovery::{fingerprint, recall};
        let original = WorkloadSpec { mode: Mode::Trusted, ..spec(7, Restart::Never) };
        let past = Past { tries: Tries::default(), ran_ms: 10, outcome: Outcome::Exited(0), log: "private".into() };
        let mut last = Some((fingerprint(&original), past));
        for other in [
            spec(7, Restart::Never),
            WorkloadSpec { memory: 65536, ..original.clone() },
            WorkloadSpec { image: "new".into(), ..original.clone() },
        ] {
            assert!(recall(&other, &mut last).is_none());
        }
        assert_eq!(recall(&original, &mut last).unwrap().log, "private");
        assert!(recall(&original, &mut last).is_none());
    }

    #[test]
    fn sends_each_log_line_once() {
        let mut node = node(Restart::Always);
        let sent = node.status(0);
        assert_eq!(sent[0].log.as_ref().unwrap().text, "hi\n");
        assert_eq!(node.status(0), sent);
        node.delivered(&sent);
        assert_eq!(node.status(0)[0].log, None);
    }
}
