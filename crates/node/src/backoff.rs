const FIRST_MS: u64 = 1000;
const LONGEST_MS: u64 = 5 * 60 * 1000;
pub const STABLE_MS: u64 = 10 * 60 * 1000;

pub fn delay_ms(failures: u32) -> u64 {
    (FIRST_MS << failures.min(20)).min(LONGEST_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_up_to_five_minutes() {
        let delays: Vec<u64> = (0..11).map(|n| delay_ms(n) / 1000).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
        assert_eq!(delay_ms(u32::MAX), LONGEST_MS);
    }
}
