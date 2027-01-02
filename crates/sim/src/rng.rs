//! Randomness that is the same everywhere: splitmix64 for hashes of a place, PCG32 for a
//! stream of rolls, and a [`Salt`] for rolls nobody watching can work out ahead.
//! Integer-only; deterministic on every target by construction.

/// splitmix64 finalizer — the spatial hash primitive of record.
#[inline]
pub fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Hash of `(seed, cell_x, cell_z, channel)`, for drawing a world from a seed. Channels keep independent noise fields independent.
#[inline]
pub fn cell_hash(seed: u64, x: i32, z: i32, channel: u32) -> u64 {
    let mut h = seed ^ 0x517C_C1B7_2722_0A95;
    h = splitmix64(h ^ (x as u32 as u64));
    h = splitmix64(h ^ (z as u32 as u64));
    splitmix64(h ^ (channel as u64))
}

/// SipHash-2-4 of the two words `(m0, m1)` under the key `(k0, k1)`: the
/// keyed draw for a roll a client can watch and time.
///
/// splitmix64 is a bijection, so a secret xored into its input comes back
/// out of enough observed outputs (a gun's cone reads ~20 bits a shot at a
/// tick the shooter picks). A PRF's key does not: what one output shows
/// says nothing about the key or about any other input. Pure u64 wrapping
/// ops, so deterministic on every target, and no allocation.
#[inline]
pub fn sip24(k0: u64, k1: u64, m0: u64, m1: u64) -> u64 {
    let mut v = [
        k0 ^ 0x736F_6D65_7073_6575,
        k1 ^ 0x646F_7261_6E64_6F6D,
        k0 ^ 0x6C79_6765_6E65_7261,
        k1 ^ 0x7465_6462_7974_6573,
    ];
    #[inline]
    fn round(v: &mut [u64; 4]) {
        v[0] = v[0].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(13) ^ v[0];
        v[0] = v[0].rotate_left(32);
        v[2] = v[2].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(16) ^ v[2];
        v[0] = v[0].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(21) ^ v[0];
        v[2] = v[2].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(17) ^ v[2];
        v[2] = v[2].rotate_left(32);
    }
    // Two message words, then the length block (16 bytes, no tail).
    for m in [m0, m1, 16u64 << 56] {
        v[3] ^= m;
        round(&mut v);
        round(&mut v);
        v[0] ^= m;
    }
    v[2] ^= 0xFF;
    round(&mut v);
    round(&mut v);
    round(&mut v);
    round(&mut v);
    v[0] ^ v[1] ^ v[2] ^ v[3]
}

/// A room's secret, for the rolls that must stay hidden until they show: where the next coin
/// appears, what a chest holds.
///
/// A [`Pcg32`] is a stream: whoever has watched enough of its rolls (where coins have appeared)
/// can work its state out and knows every roll to come. A draw here is keyed instead
/// ([`sip24`]): what one shows says nothing of the salt, nor of any other draw. A server draws a
/// salt for each room from the operating system, hands it to the game ([`Game::salted`]) and
/// to nobody else while the match is played; it says a commitment to it when the room opens
/// and the salt itself once it has closed, so that the draws can be checked afterwards.
///
/// [`Game::salted`]: crate::Game::salted
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Salt(u64, u64);

impl Salt {
    pub const fn new(bytes: [u8; 16]) -> Self {
        let [a, b, c, d, e, f, g, h, rest @ ..] = bytes;
        Self(u64::from_le_bytes([a, b, c, d, e, f, g, h]), u64::from_le_bytes(rest))
    }

    /// The bytes it was made of: for a match's record and for the server that reveals it, and
    /// for nothing a player is sent.
    pub fn bytes(&self) -> [u8; 16] {
        let mut b = [0; 16];
        b[..8].copy_from_slice(&self.0.to_le_bytes());
        b[8..].copy_from_slice(&self.1.to_le_bytes());
        b
    }

    /// The roll for `what` (a number of the game's own for each kind of roll) and `who` (which
    /// coin, which seat) at `tick`: the same whenever it is asked, so ask once for each thing
    /// rolled, and never with numbers a player picks freely (they would be trying rolls).
    #[inline]
    pub fn draw(&self, tick: u32, what: u32, who: u32) -> u64 {
        sip24(self.0, self.1, u64::from(tick) << 32 | u64::from(what), u64::from(who))
    }

    /// The same roll as dice of its own, for a thing that takes several: `between`, `unit`.
    /// They are a [`Pcg32`], so a few of their rolls shown give the rest of them away: roll
    /// from one only what shows together (a place's x and y), and what stays hidden after
    /// (what the chest there holds) by a `what` of its own.
    #[inline]
    pub fn dice(&self, tick: u32, what: u32, who: u32) -> Pcg32 {
        Pcg32::new(self.draw(tick, what, who), 0)
    }
}

/// (Never what it is: a game's state printed in a log would say it.)
impl core::fmt::Debug for Salt {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Salt(..)")
    }
}

/// PCG32 (XSH-RR): the per-system runtime stream. World seed -> stream id
/// -> an independent, reproducible sequence.
#[derive(Clone, Copy, Debug)]
pub struct Pcg32 {
    state: u64,
    inc: u64,
}

impl Pcg32 {
    pub fn new(seed: u64, stream: u64) -> Self {
        let mut r = Self { state: 0, inc: (stream << 1) | 1 };
        r.next_u32();
        r.state = r.state.wrapping_add(seed);
        r.next_u32();
        r
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        let old = self.state;
        self.state = old.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(self.inc);
        let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
        let rot = (old >> 59) as u32;
        xorshifted.rotate_right(rot)
    }

    /// Uniform in `[0, bound)` (Lemire's multiply; the bias is under `bound` in 2³²).
    #[inline]
    pub fn next_bounded(&mut self, bound: u32) -> u32 {
        (((self.next_u32() as u64) * (bound as u64)) >> 32) as u32
    }

    /// Uniform in `[0, 1)`.
    #[inline]
    pub fn unit(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / (1u32 << 24) as f32
    }

    /// Uniform in `[lo, hi)`.
    #[inline]
    pub fn between(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference: std's `SipHasher` is SipHash-2-4, and a `u64` written
    /// to it as its 8 little-endian bytes makes 16 bytes our two words.
    #[allow(deprecated)]
    fn reference(k0: u64, k1: u64, m0: u64, m1: u64) -> u64 {
        use std::hash::Hasher;
        let mut h = std::hash::SipHasher::new_with_keys(k0, k1);
        h.write(&m0.to_le_bytes());
        h.write(&m1.to_le_bytes());
        h.finish()
    }

    #[test]
    fn sip24_is_siphash_2_4() {
        // The paper's key and message (bytes 0..16), then a spread.
        let k0 = u64::from_le_bytes([0, 1, 2, 3, 4, 5, 6, 7]);
        let k1 = u64::from_le_bytes([8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(sip24(k0, k1, k0, k1), reference(k0, k1, k0, k1));
        let mut x = 1u64;
        for _ in 0..64 {
            let (a, b, c, d) = (x, splitmix64(x), splitmix64(x ^ 1), splitmix64(x ^ 2));
            assert_eq!(sip24(a, b, c, d), reference(a, b, c, d));
            x = splitmix64(x);
        }
    }

    #[test]
    fn a_salts_draw_is_siphash_of_what_was_asked_under_its_bytes() {
        let bytes: [u8; 16] = std::array::from_fn(|k| k as u8 * 13 + 3);
        let salt = Salt::new(bytes);
        assert_eq!(salt.bytes(), bytes);
        let (k0, k1) = (
            u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            u64::from_le_bytes(bytes[8..].try_into().unwrap()),
        );
        assert_eq!(salt.draw(9, 2, 5), reference(k0, k1, 9 << 32 | 2, 5));
        // Asked again it is the same, and anything else asked is another roll.
        let all = [salt.draw(9, 2, 5), salt.draw(10, 2, 5), salt.draw(9, 3, 5), salt.draw(9, 2, 6)];
        assert_eq!(all[0], salt.draw(9, 2, 5));
        assert!((0..4).all(|a| (0..a).all(|b| all[a] != all[b])), "{all:x?}");
        assert_eq!(salt.dice(9, 2, 5).next_u32(), salt.dice(9, 2, 5).next_u32());
        assert_ne!(salt.dice(9, 2, 5).next_u32(), Salt::default().dice(9, 2, 5).next_u32());
    }

    /// What one roll shows of the salt, or of the next roll: each bit of a draw turns over for
    /// about half of the salt's single bits, and for about half of the ticks that follow.
    #[test]
    fn a_draw_is_no_nearer_for_a_salt_one_bit_apart_or_for_the_tick_before() {
        let bytes: [u8; 16] = std::array::from_fn(|k| k as u8 * 13 + 3);
        let at = Salt::new(bytes).draw(1_000, 1, 0);
        let (mut by_salt, mut by_tick) = ([0u32; 64], [0u32; 64]);
        for n in 0..128 {
            let mut other = bytes;
            other[n / 8] ^= 1 << (n % 8);
            let (a, b) =
                (Salt::new(other).draw(1_000, 1, 0) ^ at, Salt::new(bytes).draw(1_001 + n as u32, 1, 0) ^ at);
            (0..64).for_each(|k| by_salt[k] += (a >> k & 1) as u32);
            (0..64).for_each(|k| by_tick[k] += (b >> k & 1) as u32);
        }
        let ends = |n: &[u32; 64]| (*n.iter().min().unwrap(), *n.iter().max().unwrap());
        println!(
            "of 128, a bit of a draw turned over {:?} times by the salt, {:?} by the tick",
            ends(&by_salt),
            ends(&by_tick)
        );
        for n in by_salt.iter().chain(&by_tick) {
            assert!((36..=92).contains(n), "{n} of 128");
        }
    }

    #[test]
    fn a_salt_printed_says_nothing_of_itself() {
        assert_eq!(format!("{:?}", Salt::new([0xAB; 16])), "Salt(..)");
        assert_eq!(format!("{:?}", Salt::default()), "Salt(..)");
    }
}
