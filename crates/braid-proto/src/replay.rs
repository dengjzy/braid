//! Per-session replay protection and deduplication across links.

pub const WINDOW_BITS: usize = 2048;
const WORD_BITS: usize = u64::BITS as usize;

/// Bit zero tracks the highest sequence number, with older numbers at higher bits.
#[derive(Debug, Clone, Default)]
pub struct ReplayWindow {
    highest: u64,
    seen: [u64; WINDOW_BITS / WORD_BITS],
}

impl ReplayWindow {
    pub const fn new() -> Self {
        Self {
            highest: 0,
            seen: [0; WINDOW_BITS / WORD_BITS],
        }
    }

    /// Accept a fresh, authenticated sequence number and record it in the window.
    pub fn check_and_accept(&mut self, seq: u64) -> bool {
        if seq > self.highest {
            self.advance(seq - self.highest);
            self.highest = seq;
        }

        let age = self.highest - seq;
        if age >= WINDOW_BITS as u64 {
            return false;
        }
        let age = age as usize;
        let word = &mut self.seen[age / WORD_BITS];
        let mask = 1 << (age % WORD_BITS);
        if *word & mask != 0 {
            return false;
        }
        *word |= mask;
        true
    }

    fn advance(&mut self, distance: u64) {
        if distance >= WINDOW_BITS as u64 {
            self.seen.fill(0);
            return;
        }

        let distance = distance as usize;
        let word_shift = distance / WORD_BITS;
        let bit_shift = distance % WORD_BITS;
        // Walk backward so each source word still holds its original bits.
        for dest in (word_shift..self.seen.len()).rev() {
            let src = dest - word_shift;
            let mut word = self.seen[src] << bit_shift;
            if bit_shift != 0 && src != 0 {
                word |= self.seen[src - 1] >> (WORD_BITS - bit_shift);
            }
            self.seen[dest] = word;
        }
        self.seen[..word_shift].fill(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_is_a_valid_first_sequence() {
        let mut window = ReplayWindow::new();
        assert!(window.check_and_accept(0));
        assert!(!window.check_and_accept(0));
        assert!(window.check_and_accept(1));
        assert!(!window.check_and_accept(0));
    }

    #[test]
    fn first_sequence_at_an_arbitrary_offset_and_window_boundary() {
        let mut window = ReplayWindow::default();
        assert!(window.check_and_accept(10_000));
        assert!(!window.check_and_accept(10_000));
        assert!(window.check_and_accept(9_998));
        assert!(window.check_and_accept(9_999));
        assert!(!window.check_and_accept(9_998));
        assert!(window.check_and_accept(10_000 - 2047));
        assert!(!window.check_and_accept(10_000 - 2047));
        assert!(!window.check_and_accept(10_000 - 2048));
    }

    #[test]
    fn shifting_preserves_bits_across_word_boundaries() {
        for distance in [1, 63, 64, 65, 127, 128, 2047] {
            let mut window = ReplayWindow::new();
            let start = 4_096;
            assert!(window.check_and_accept(start));
            assert!(window.check_and_accept(start - 1));
            assert!(window.check_and_accept(start - 63));
            assert!(window.check_and_accept(start - 64));

            let highest = start + distance;
            assert!(window.check_and_accept(highest));
            for duplicate in [start, start - 1, start - 63, start - 64] {
                assert!(!window.check_and_accept(duplicate));
            }
            assert!(window.check_and_accept(highest - 2047 + 1));
            assert!(!window.check_and_accept(highest - 2048));
        }
    }

    #[test]
    fn large_jumps_clear_stale_bits_without_sequence_overflow() {
        let mut window = ReplayWindow::new();
        assert!(window.check_and_accept(17));
        assert!(window.check_and_accept(16));
        assert!(window.check_and_accept(17 + WINDOW_BITS as u64));
        assert!(window.check_and_accept(18));
        assert!(window.check_and_accept(17 + WINDOW_BITS as u64 - 1));
        assert!(!window.check_and_accept(17));

        assert!(window.check_and_accept(u64::MAX));
        assert!(window.check_and_accept(u64::MAX - 2047));
        assert!(!window.check_and_accept(u64::MAX - 2048));
        assert!(!window.check_and_accept(u64::MAX));
    }
}
