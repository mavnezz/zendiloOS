//! What the decoders' property tests feed them: random bytes and valid
//! input mutated (bits flipped, bytes changed, cut, inserted, repeated),
//! from a fixed seed, so every run tries the same cases and a failure can
//! be found again.

/// How many inputs each property test tries.
pub(crate) const ROUNDS: usize = 20_000;

/// splitmix64: small, fast and good enough to spread inputs.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number below `n` (`n` > 0).
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub(crate) fn byte(&mut self) -> u8 {
        self.next() as u8
    }

    /// Up to `max` random bytes.
    pub(crate) fn bytes(&mut self, max: usize) -> Vec<u8> {
        let length = self.below(max + 1);
        (0..length).map(|_| self.byte()).collect()
    }

    /// `input` changed in one to four places.
    pub(crate) fn mutate(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = input.to_vec();
        for _ in 0..=self.below(4) {
            let at = if out.is_empty() { 0 } else { self.below(out.len()) };
            match self.below(6) {
                0 if !out.is_empty() => out[at] ^= 1 << self.below(8),
                1 if !out.is_empty() => out[at] = self.byte(),
                2 => out.truncate(at),
                3 => {
                    let byte = self.byte();
                    out.insert(at, byte);
                }
                4 if !out.is_empty() => {
                    let end = (at + 1 + self.below(16)).min(out.len());
                    let repeated = out[at..end].to_vec();
                    out.splice(at..at, repeated);
                }
                // Lengths and counts are where decoders go wrong: set a
                // byte to an extreme.
                _ if !out.is_empty() => out[at] = [0, 1, 0x7f, 0x80, 0xff][self.below(5)],
                _ => out.push(self.byte()),
            }
        }
        out
    }

    /// Either random bytes or one of `valid` mutated.
    pub(crate) fn input(&mut self, valid: &[Vec<u8>], max: usize) -> Vec<u8> {
        if valid.is_empty() || self.below(4) == 0 {
            self.bytes(max)
        } else {
            let base = &valid[self.below(valid.len())];
            self.mutate(base)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_seed_gives_the_same_inputs() {
        let (mut a, mut b) = (Rng::new(7), Rng::new(7));
        let valid = vec![b"hello".to_vec()];
        for _ in 0..100 {
            assert_eq!(a.input(&valid, 32), b.input(&valid, 32));
        }
        assert_ne!(Rng::new(1).next(), Rng::new(2).next());
    }

    #[test]
    fn mutations_change_and_stay_bounded() {
        let mut rng = Rng::new(3);
        let base = vec![1u8; 32];
        let mut changed = 0;
        for _ in 0..1000 {
            let out = rng.mutate(&base);
            assert!(out.len() <= base.len() + 4 * 17);
            changed += usize::from(out != base);
        }
        assert!(changed > 900, "{changed}");
        // Empty input grows or stays empty, without a panic.
        for _ in 0..100 {
            assert!(rng.mutate(&[]).len() <= 4 * 17);
        }
    }
}
