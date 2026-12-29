const LEVELS: usize = 9;
pub const GATE: u32 = 10;
pub const ISOLATED_BURST: u32 = 11;

pub fn rank(existing: impl IntoIterator<Item = u32>, wanted: u32) -> Option<u32> {
    let mut distinct = [0; LEVELS];
    distinct[0] = wanted;
    let mut used = 1;
    for value in existing {
        if !distinct[..used].contains(&value) {
            *distinct.get_mut(used)? = value;
            used += 1;
        }
    }
    Some(distinct[..used].iter().filter(|v| **v < wanted).count() as u32)
}

pub fn priority(rank: u32, within: bool, paused: bool, holds_mutex: bool) -> u32 {
    let boosted = if paused { holds_mutex } else { within };
    rank + if boosted { 13 } else { 1 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Memory {
    Slow = 0,
    Fast = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Allocation {
    Agent,
    Reject,
    App(Memory),
}

#[inline(always)]
pub fn allocation(owned: bool, unsupported: bool, internal: bool) -> Allocation {
    if !owned {
        Allocation::Agent
    } else if unsupported {
        Allocation::Reject
    } else if internal {
        Allocation::App(Memory::Fast)
    } else {
        Allocation::App(Memory::Slow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Band, Throttle};

    #[test]
    fn sleeping_between_supervisor_ticks_cannot_escape_the_quota() {
        let mut throttle = Throttle::new(0, 50, 0);
        let mut ran = 0;
        let mut spent = 0;
        for tick in 0..20 {
            let paused = matches!(throttle.charge(tick * 5000, spent), Band::Paused { .. });
            spent = if !paused || priority(0, false, paused, false) > GATE { 1000 } else { 0 };
            ran += spent;
        }
        assert_eq!(ran, 5000);
        assert!(priority(0, false, true, true) > GATE);
        assert!(priority(8, true, true, false) < GATE);
        assert!(priority(8, false, false, false) < ISOLATED_BURST);
    }

    #[test]
    fn a_tenth_distinct_priority_is_refused_even_when_inserted_first() {
        assert_eq!(rank(1..10, 0), None);
        assert_eq!(rank(1..10, 10), None);
        assert_eq!(rank(1..10, 9), Some(8));
        assert_eq!(rank([5, 2, 2, 1], 4), Some(2));
    }

    #[test]
    fn special_capabilities_never_fall_back_to_the_agent_for_an_app() {
        assert_eq!(allocation(true, true, true), Allocation::Reject);
        assert_eq!(allocation(true, true, false), Allocation::Reject);
        assert_eq!(allocation(false, true, true), Allocation::Agent);
        assert_eq!(allocation(true, false, true), Allocation::App(Memory::Fast));
        assert_eq!(allocation(true, false, false), Allocation::App(Memory::Slow));
    }
}
