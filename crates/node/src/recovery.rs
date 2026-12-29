use crate::{Outcome, Past};
use blobstore::{digest, Digest};
use proto::{Mode, Restart, WorkloadSpec};

pub type Saved = (Digest, Past);

pub fn fingerprint(spec: &WorkloadSpec) -> Digest {
    digest(&serde_json::to_vec(spec).expect("workload spec"))
}

pub fn recall(spec: &WorkloadSpec, last: &mut Option<Saved>) -> Option<Past> {
    if spec.mode != Mode::Trusted {
        return None;
    }
    last.take_if(|(key, _)| *key == fingerprint(spec)).map(|(_, past)| past)
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct State(pub u32);

pub const RUNNING: State = State(1);
pub const RESTARTED: State = State(2);
pub const STOPPING: State = State(3);
pub const START_FAILED: State = State(4);
pub const APP_FAULT: State = State(5);

pub fn completion(restart: Restart, returned: bool, tasks: usize) -> Option<State> {
    (restart != Restart::Always && returned && tasks == 0).then_some(RESTARTED)
}

impl State {
    pub fn outcome(self, software_reset: bool, crash: bool, reason: &str) -> Option<Outcome> {
        match self {
            RESTARTED if software_reset => Some(Outcome::Exited(0)),
            START_FAILED if software_reset => {
                Some(Outcome::Crashed("could not start trusted tasks, check internal memory and limits.sram".into()))
            }
            APP_FAULT if crash => Some(Outcome::Crashed(if reason.is_empty() { "trusted app fault" } else { reason }.into())),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reset {
    Normal,
    Immediate,
}

pub fn shutdown(armed: bool, handlers: impl FnOnce()) -> Reset {
    if !armed {
        return Reset::Immediate;
    }
    handlers();
    Reset::Normal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_confirmed_app_fault_is_exempt_from_safe_mode() {
        assert_eq!(RUNNING.outcome(false, true, "network"), None);
        assert_eq!(APP_FAULT.outcome(false, true, "panic"), Some(Outcome::Crashed("panic".into())));
        assert_eq!(STOPPING.outcome(false, true, ""), None);
    }

    #[test]
    fn startup_failure_is_never_a_successful_job() {
        assert!(matches!(START_FAILED.outcome(true, false, ""), Some(Outcome::Crashed(_))));
        assert_eq!(RESTARTED.outcome(true, false, ""), Some(Outcome::Exited(0)));
        assert_eq!(RUNNING.outcome(true, false, ""), None);
    }

    #[test]
    fn skips_shutdown_handlers_without_a_deadline() {
        let mut calls = 0;
        for armed in [false, true] {
            let reset = shutdown(armed, || calls += 1);
            assert_eq!(reset, if armed { Reset::Normal } else { Reset::Immediate });
            assert_eq!(calls, usize::from(armed));
        }
    }
}
