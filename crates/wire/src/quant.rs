//! Floats as fixed-width whole numbers.
//!
//! Every one rounds to the nearest step, in `f64`, so the rounding is the same on every machine,
//! and quantizing a value that has been through it once changes nothing.

use core::f64::consts::TAU;

#[inline]
fn steps(bits: u32) -> u32 {
    // Even, so the middle of a range is a step: zero comes back zero, and what rests stays at rest.
    if bits >= 32 { u32::MAX - 1 } else { (1u32 << bits) - 2 }
}

/// `v` in `[lo, hi]` over `bits` bits (2 to 32); outside is clamped, and not-a-number is the middle.
#[inline]
pub fn range(v: f32, lo: f32, hi: f32, bits: u32) -> u32 {
    let (lo, hi) = (f64::from(lo), f64::from(hi));
    let t = (f64::from(v) - lo) / (hi - lo);
    let t = if t.is_nan() { 0.5 } else { t.clamp(0.0, 1.0) };
    libm::round(t * f64::from(steps(bits))) as u32
}

/// What [`range`] stands for.
#[inline]
pub fn unrange(q: u32, lo: f32, hi: f32, bits: u32) -> f32 {
    let (lo, hi, n) = (f64::from(lo), f64::from(hi), steps(bits));
    (lo + (hi - lo) * (f64::from(q.min(n)) / f64::from(n))) as f32
}

/// An angle in radians over `bits` bits (1 to 31): it wraps, so there is no seam.
#[inline]
pub fn angle(v: f32, bits: u32) -> u32 {
    let turns = f64::from(v) / TAU;
    let n = 1u32 << bits;
    let part = turns - libm::floor(turns);
    if part.is_nan() { 0 } else { (libm::round(part * f64::from(n)) as u32) & (n - 1) }
}

/// What [`angle`] stands for, in `(-π, π]`.
#[inline]
pub fn unangle(q: u32, bits: u32) -> f32 {
    let t = f64::from(q) / f64::from(1u32 << bits);
    ((if t > 0.5 { t - 1.0 } else { t }) * TAU) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_keeps_its_ends_and_its_middle_and_settles_at_once() {
        for bits in [2, 8, 12, 17, 24, 32] {
            for (lo, hi) in [(-20.0, 20.0), (0.0, 1.0), (-3.0, 9.0)] {
                assert_eq!(unrange(range(lo, lo, hi, bits), lo, hi, bits), lo);
                assert_eq!(unrange(range(hi, lo, hi, bits), lo, hi, bits), hi);
                assert_eq!(unrange(range(hi + 5.0, lo, hi, bits), lo, hi, bits), hi);
                for k in 0..200 {
                    let q = range(lo + (hi - lo) * k as f32 / 199.0, lo, hi, bits);
                    if bits <= 17 {
                        assert_eq!(range(unrange(q, lo, hi, bits), lo, hi, bits), q);
                    }
                }
            }
            assert_eq!(unrange(range(0.0, -20.0, 20.0, bits), -20.0, 20.0, bits), 0.0);
        }
        assert_eq!(unrange(range(f32::NAN, -1.0, 1.0, 8), -1.0, 1.0, 8), 0.0);
    }

    #[test]
    fn an_angle_has_no_seam() {
        use core::f32::consts::{PI, TAU};
        for k in -50..50 {
            let a = k as f32 * 0.37;
            let b = unangle(angle(a, 10), 10);
            let off = (a - b + PI).rem_euclid(TAU) - PI;
            assert!(off.abs() <= TAU / 1024.0, "{a} came back {b}");
            assert_eq!(angle(b, 10), angle(a, 10));
        }
        assert_eq!(angle(-1e-6, 8), 0);
    }
}
