const PERIOD_US: u64 = 100_000;
const FULL_CORE: u32 = 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Band {
    Guaranteed,
    Burst,
    Paused { until_us: u64 },
}

pub struct Throttle {
    request_us: u64,
    limit_us: u64,
    period_start: u64,
    used_us: u64,
}

impl Throttle {
    pub fn new(request: u32, limit: u32, now_us: u64) -> Self {
        let budget = |millicores: u32| millicores.min(FULL_CORE) as u64 * PERIOD_US / FULL_CORE as u64;
        Throttle { request_us: budget(request), limit_us: budget(limit), period_start: now_us, used_us: 0 }
    }

    pub fn charge(&mut self, now_us: u64, spent_us: u64) -> Band {
        self.used_us += spent_us;
        let periods = now_us.saturating_sub(self.period_start) / PERIOD_US;
        self.period_start += periods * PERIOD_US;
        self.used_us = self.used_us.saturating_sub(self.limit_us.saturating_mul(periods));
        if self.used_us >= self.limit_us && self.limit_us < PERIOD_US {
            Band::Paused { until_us: self.period_start + PERIOD_US }
        } else if self.used_us < self.request_us {
            Band::Guaranteed
        } else {
            Band::Burst
        }
    }
}

pub struct Share {
    request: u32,
    credit_us: i64,
    at_us: u64,
}

impl Share {
    const LIMIT_US: i64 = 5000;

    pub fn new(request: u32, now_us: u64) -> Self {
        Share { request, credit_us: Self::LIMIT_US, at_us: now_us }
    }

    pub fn owed(&mut self, now_us: u64, spent_us: u64) -> bool {
        let earned = (now_us - self.at_us) * self.request as u64 / 1000;
        self.at_us = now_us;
        self.credit_us = (self.credit_us + earned as i64 - spent_us as i64).clamp(-Self::LIMIT_US, Self::LIMIT_US);
        self.credit_us > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(request: u32, limit: u32, slice_us: u64) -> f64 {
        let mut throttle = Throttle::new(request, limit, 0);
        let (mut now, mut ran) = (0, 0);
        while now < 10_000_000 {
            now += slice_us;
            ran += slice_us;
            let mut band = throttle.charge(now, slice_us);
            while let Band::Paused { until_us } = band {
                assert!(until_us > now);
                now = until_us;
                band = throttle.charge(now, 0);
            }
        }
        ran as f64 / now as f64
    }

    #[test]
    fn a_busy_workload_gets_its_limit() {
        for (limit, slice) in [(250, 1000), (100, 1000), (5, 1000), (333, 700), (900, 1000)] {
            let share = share(0, limit, slice);
            assert!((share - limit as f64 / 1000.0).abs() < 0.012, "{limit}m got {share}");
        }
        assert_eq!(share(0, 1000, 1000), 1.0);
    }

    #[test]
    fn changes_band_as_it_spends() {
        let mut t = Throttle::new(100, 300, 0);
        assert_eq!(t.charge(5_000, 5_000), Band::Guaranteed);
        assert_eq!(t.charge(10_000, 5_000), Band::Burst);
        assert_eq!(t.charge(30_000, 20_000), Band::Paused { until_us: 100_000 });
        assert_eq!(t.charge(100_000, 0), Band::Guaranteed);
    }

    #[test]
    fn idle_time_is_not_saved_up() {
        let mut t = Throttle::new(0, 100, 0);
        assert_eq!(t.charge(5_000_000, 0), Band::Burst);
        assert_eq!(t.charge(5_010_000, 10_000), Band::Paused { until_us: 5_100_000 });
    }

    #[test]
    fn spreads_the_requested_share_over_time() {
        for (request, busy_when_not_owed) in [(500, false), (200, false), (500, true)] {
            let mut share = Share::new(request, 0);
            let (mut owed, mut total, mut longest, mut run) = (true, 0, 0, 0);
            for tick in 1..=2000u64 {
                let spent = if owed || busy_when_not_owed { 5000 } else { 0 };
                run = if owed { run + 1 } else { 0 };
                longest = longest.max(run);
                total += if owed { 5000 } else { 0 };
                owed = share.owed(tick * 5000, spent);
            }
            assert!(longest <= 3, "{request}: {longest} ticks in a row");
            if !busy_when_not_owed {
                let got = total / 10_000;
                assert!((request as u64..request as u64 + 20).contains(&got), "{request}: got {got}");
            }
        }
    }
}
