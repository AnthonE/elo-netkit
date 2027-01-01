//! [`record!`](crate::record): a struct declared once, and from that how it is packed, what changed
//! in it, how it is drawn between two ticks, and what the page sees it as.

use core::fmt::Debug;

use crate::fields;
use crate::{BitReader, BitWriter, DecodeError};

/// The most fields a record has.
pub const MAX_FIELDS: usize = 32;

/// A record as whole numbers, one a field; those past its length are zero.
pub type Words = [u32; MAX_FIELDS];

/// How a field is drawn between two ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    /// It has one value and then the other.
    Step,
    /// Along the line between them.
    Line,
    /// An angle: the short way round.
    Turn,
}

/// What [`record!`](crate::record) writes for a struct. `()` is a record of nothing.
pub trait Record: Copy + Default + PartialEq + Debug + Send + 'static {
    /// Each field's name, bits, and how it is drawn between two ticks.
    const NAMES: &'static [&'static str];
    const WIDTHS: &'static [u8];
    const BLENDS: &'static [Blend];
    const LEN: usize = Self::NAMES.len();
    /// Its first `float` field, if it has one, as the sentence that refuses it where a player
    /// sends the record ([`InputPacket::BOUNDED`](crate::input::InputPacket::BOUNDED)).
    const FLOAT: Option<&'static str>;

    /// The fields as whole numbers, into the first [`LEN`](Self::LEN) of `out`.
    fn words(&self, out: &mut [u32]);
    fn from_words(words: &[u32]) -> Self;
    /// The fields as the page has them.
    fn floats(&self, out: &mut [f32]);
    fn from_floats(floats: &[f32]) -> Self;

    /// As it is after crossing the network.
    fn crossed(&self) -> Self {
        Self::from_words(&pack(self))
    }

    /// Between this and `to`, `t` of the way (0 to 1).
    fn between(&self, to: &Self, t: f32) -> Self {
        let (mut a, mut b) = ([0.0; MAX_FIELDS], [0.0; MAX_FIELDS]);
        self.floats(&mut a);
        to.floats(&mut b);
        for (k, blend) in Self::BLENDS.iter().enumerate() {
            a[k] = match blend {
                Blend::Step => a[k],
                Blend::Line => a[k] + (b[k] - a[k]) * t,
                Blend::Turn => a[k] + short_way(a[k], b[k]) * t,
            };
        }
        Self::from_floats(&a)
    }
}

/// From angle `a` to angle `b`, the short way round.
pub fn short_way(a: f32, b: f32) -> f32 {
    use core::f32::consts::{PI, TAU};
    let turns = (b - a + PI) / TAU;
    (turns - libm::floorf(turns)) * TAU - PI
}

/// A record's words.
#[inline]
pub fn pack<R: Record>(r: &R) -> Words {
    const { assert!(R::LEN <= MAX_FIELDS, "a record has at most 32 fields") };
    let mut w = [0; MAX_FIELDS];
    r.words(&mut w);
    w
}

/// Writes `cur` against `base`, both a `R`'s words.
#[inline]
pub fn write<R: Record>(w: &mut BitWriter<'_>, cur: &[u32], base: &[u32]) {
    fields::write(w, &cur[..R::LEN], &base[..R::LEN], R::WIDTHS);
}

/// Bits [`write`] takes.
#[inline]
pub fn bits<R: Record>(cur: &[u32], base: &[u32]) -> usize {
    fields::bits(&cur[..R::LEN], &base[..R::LEN], R::WIDTHS)
}

/// Reads what [`write`] wrote against the same `base`.
#[inline]
pub fn read<R: Record>(r: &mut BitReader<'_>, base: &[u32]) -> Result<Words, DecodeError> {
    let mut out = [0; MAX_FIELDS];
    fields::read(r, &base[..R::LEN], R::WIDTHS, &mut out[..R::LEN])?;
    Ok(out)
}

/// Declares a struct that can cross the network.
///
/// | a field written | is | crosses as |
/// |---|---|---|
/// | `x: range(-50.0, 50.0, 14)` | `f32` | 14 bits between the two |
/// | `facing: angle(8)` | `f32`, radians | 8 bits, wrapping |
/// | `speed: float` | `f32` | itself, exactly (never in what a player sends) |
/// | `hue: bits(5)` | `u32` | 5 bits; more is clamped |
/// | `score: int(12)` | `i32` | 12 bits with a sign; more is clamped |
/// | `alive: flag` | `bool` | 1 bit |
///
/// ```
/// netkit_wire::record! {
///     /// A ball, as everyone sees it.
///     pub struct Ball {
///         x: range(-50.0, 50.0, 14),
///         y: range(-50.0, 50.0, 14),
///         hue: bits(5),
///         hot: flag,
///     }
/// }
/// use netkit_wire::Record;
/// let b = Ball { x: 1.0, hue: 3, ..Ball::default() };
/// assert_eq!(b.crossed().hue, 3);
/// ```
///
/// A width that the kind can't cross in does not compile, and the error names the field: a
/// `range` takes 2 to 32 bits (one bit has no step between its ends) and its ends go up and are
/// both finite, an `angle` 1 to 31, `bits` and `int` 1 to 32.
///
/// ```compile_fail
/// netkit_wire::record! { struct Bad { x: range(-1.0, 1.0, 1) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { x: range(-1.0, 1.0, 33) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { x: range(1.0, 1.0, 8) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { x: range(0.0, f32::INFINITY, 32) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { x: range(f32::NEG_INFINITY, 0.0, 32) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { x: range(0.0, f32::NAN, 32) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { turn: angle(0) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { turn: angle(32) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { hue: bits(0) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { hue: bits(33) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { score: int(0) } }
/// ```
/// ```compile_fail
/// netkit_wire::record! { struct Bad { score: int(33) } }
/// ```
///
/// The narrowest and the widest of each do, each of them one of the lines above with only its
/// numbers changed (so those fail for their numbers, not for how they are written):
///
/// ```
/// netkit_wire::record! { struct Good { x: range(-1.0, 1.0, 2) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { x: range(-1.0, 1.0, 32) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { x: range(0.0, f32::MAX, 32) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { x: range(f32::MIN, 0.0, 32) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { turn: angle(1) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { turn: angle(31) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { hue: bits(1) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { hue: bits(32) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { score: int(1) } }
/// ```
/// ```
/// netkit_wire::record! { struct Good { score: int(32) } }
/// ```
/// ```
/// netkit_wire::record! {
///     struct Ends {
///         a: range(-1.0, 1.0, 2), b: range(0.0, 1.0, 32), c: angle(1), d: angle(31),
///         e: bits(1), f: bits(32), g: int(1), h: int(32), i: range(f32::MIN, f32::MAX, 32),
///     }
/// }
/// use netkit_wire::Record;
/// let e = Ends { a: 1.0, b: 1.0, c: 3.0, d: 3.0, e: 1, f: u32::MAX, g: -1, h: i32::MIN, i: f32::MAX };
/// let e = e.crossed();
/// assert_eq!((e.a, e.b, e.e, e.f, e.g, e.h, e.i), (1.0, 1.0, 1, u32::MAX, -1, i32::MIN, f32::MAX));
/// assert!(e.c.is_finite() && (e.d - 3.0).abs() < 1e-6);
/// ```
#[macro_export]
macro_rules! record {
    ($(#[$m:meta])* $v:vis struct $name:ident {
        $($(#[$fm:meta])* $f:ident : $k:ident $(($($a:expr),+ $(,)?))?),* $(,)?
    }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, Default, PartialEq)]
        $v struct $name {
            $($(#[$fm])* pub $f: $crate::__field!(ty $k)),*
        }

        #[allow(unused_variables, unused_mut, unused_assignments)]
        impl $crate::Record for $name {
            const FLOAT: Option<&'static str> =
                $crate::record::first(&[$($crate::__field!(exact $name $f $k)),*]);
            const NAMES: &'static [&'static str] = &[$(stringify!($f)),*];
            const WIDTHS: &'static [u8] = &[$($crate::__field!(width $k $($($a),+)?)),*];
            const BLENDS: &'static [$crate::Blend] = &[$($crate::__field!(blend $k)),*];

            fn words(&self, out: &mut [u32]) {
                let mut k = 0;
                $(out[k] = $crate::__field!(pack $k self.$f, $($($a),+)?); k += 1;)*
            }

            fn from_words(words: &[u32]) -> Self {
                let mut k = 0;
                let mut out = Self::default();
                $(out.$f = $crate::__field!(unpack $k words[k], $($($a),+)?); k += 1;)*
                out
            }

            fn floats(&self, out: &mut [f32]) {
                let mut k = 0;
                $(out[k] = $crate::__field!(float $k self.$f); k += 1;)*
            }

            fn from_floats(floats: &[f32]) -> Self {
                let mut k = 0;
                let mut out = Self::default();
                $(out.$f = $crate::__field!(unfloat $k floats[k]); k += 1;)*
                out
            }
        }

        // A width its kind can't cross in stops the build here, by the field's name: in a release
        // build the shifts it would reach wrap without a word, and a one-bit range divides 0 by 0.
        const _: () = {
            $($crate::__field!(check $name $f $k $($($a),+)?);)*
        };
    };
}

/// The kinds of field [`record!`](crate::record) knows.
#[doc(hidden)]
#[macro_export]
macro_rules! __field {
    (ty range) => {
        f32
    };
    (ty angle) => {
        f32
    };
    (ty float) => {
        f32
    };
    (ty bits) => {
        u32
    };
    (ty int) => {
        i32
    };
    (ty flag) => {
        bool
    };
    (ty $other:ident) => {
        compile_error!("a field is range(lo, hi, bits), angle(bits), float, bits(n), int(n) or flag")
    };

    (check $r:ident $f:ident range $lo:expr, $hi:expr, $n:expr) => {
        assert!(
            $crate::record::within($n, 2, 32),
            concat!("`", stringify!($r), ".", stringify!($f), "`: a range crosses in 2 to 32 bits")
        );
        assert!(
            $lo < $hi,
            concat!(
                "`",
                stringify!($r),
                ".",
                stringify!($f),
                "`: a range goes from its low end up to its high"
            )
        );
        assert!(
            $crate::record::finite($lo) && $crate::record::finite($hi),
            concat!(
                "`",
                stringify!($r),
                ".",
                stringify!($f),
                "`: a range's ends are numbers, not infinity: between those it decodes to \
                 infinity or not-a-number"
            )
        );
    };
    (check $r:ident $f:ident angle $n:expr) => {
        assert!(
            $crate::record::within($n, 1, 31),
            concat!("`", stringify!($r), ".", stringify!($f), "`: an angle crosses in 1 to 31 bits")
        );
    };
    (check $r:ident $f:ident bits $n:expr) => {
        assert!(
            $crate::record::within($n, 1, 32),
            concat!("`", stringify!($r), ".", stringify!($f), "`: bits(n) is 1 to 32 bits")
        );
    };
    (check $r:ident $f:ident int $n:expr) => {
        assert!(
            $crate::record::within($n, 1, 32),
            concat!("`", stringify!($r), ".", stringify!($f), "`: int(n) is 1 to 32 bits")
        );
    };
    // (A float and a flag have no width to get wrong; anything else is refused elsewhere.)
    (check $($rest:tt)*) => {};

    (exact $r:ident $f:ident float) => {
        Some(concat!(
            "`",
            stringify!($r),
            ".",
            stringify!($f),
            "` is a float, and this record is one a player sends: a float would reach the game as \
             whatever bits their page put there (not-a-number, infinity, 1e38). In an Input or an \
             Act write range(lo, hi, bits): it has up to 32 bits, and arrives between its ends"
        ))
    };
    (exact $r:ident $f:ident $other:ident) => {
        None
    };

    (width range $lo:expr, $hi:expr, $n:expr) => {
        $n
    };
    (width angle $n:expr) => {
        $n
    };
    (width float) => {
        32
    };
    (width bits $n:expr) => {
        $n
    };
    (width int $n:expr) => {
        $n
    };
    (width flag) => {
        1
    };

    (blend range) => {
        $crate::Blend::Line
    };
    (blend float) => {
        $crate::Blend::Line
    };
    (blend angle) => {
        $crate::Blend::Turn
    };
    (blend $other:ident) => {
        $crate::Blend::Step
    };

    (pack range $v:expr, $lo:expr, $hi:expr, $n:expr) => {
        $crate::quant::range($v, $lo, $hi, $n)
    };
    (pack angle $v:expr, $n:expr) => {
        $crate::quant::angle($v, $n)
    };
    (pack float $v:expr,) => {
        $v.to_bits()
    };
    (pack bits $v:expr, $n:expr) => {
        $crate::record::fit($v, $n)
    };
    (pack int $v:expr, $n:expr) => {
        $crate::record::fit_int($v, $n)
    };
    (pack flag $v:expr,) => {
        u32::from($v)
    };

    (unpack range $w:expr, $lo:expr, $hi:expr, $n:expr) => {
        $crate::quant::unrange($w, $lo, $hi, $n)
    };
    (unpack angle $w:expr, $n:expr) => {
        $crate::quant::unangle($w, $n)
    };
    (unpack float $w:expr,) => {
        f32::from_bits($w)
    };
    (unpack bits $w:expr, $n:expr) => {
        $w
    };
    (unpack int $w:expr, $n:expr) => {
        $crate::record::unfit_int($w, $n)
    };
    (unpack flag $w:expr,) => {
        $w != 0
    };

    (float bits $v:expr) => {
        $v as f32
    };
    (float int $v:expr) => {
        $v as f32
    };
    (float flag $v:expr) => {
        f32::from(u8::from($v))
    };
    (float $other:ident $v:expr) => {
        $v
    };

    (unfloat bits $v:expr) => {
        $v as u32
    };
    (unfloat int $v:expr) => {
        $v as i32
    };
    (unfloat flag $v:expr) => {
        $v != 0.0
    };
    (unfloat $other:ident $v:expr) => {
        $v
    };
}

/// Whether a field's width is one its kind has.
#[doc(hidden)]
pub const fn within(bits: u32, least: u32, most: u32) -> bool {
    least <= bits && bits <= most
}

/// Whether a range's end is a number it can stop at.
#[doc(hidden)]
pub const fn finite(end: f32) -> bool {
    f32::NEG_INFINITY < end && end < f32::INFINITY
}

/// The first of `said` that says something.
#[doc(hidden)]
pub const fn first(said: &[Option<&'static str>]) -> Option<&'static str> {
    let mut k = 0;
    while k < said.len() {
        if said[k].is_some() {
            return said[k];
        }
        k += 1;
    }
    None
}

/// `v`, or the most `bits` bits hold.
#[doc(hidden)]
#[inline]
pub fn fit(v: u32, bits: u32) -> u32 {
    v.min(u32::MAX >> (32 - bits))
}

/// `v` in two's complement over `bits` bits, or the nearest they hold.
#[doc(hidden)]
#[inline]
pub fn fit_int(v: i32, bits: u32) -> u32 {
    let most = i32::MAX >> (32 - bits);
    v.clamp(-most - 1, most) as u32 & (u32::MAX >> (32 - bits))
}

#[doc(hidden)]
#[inline]
pub fn unfit_int(w: u32, bits: u32) -> i32 {
    ((w << (32 - bits)) as i32) >> (32 - bits)
}

impl Record for () {
    const NAMES: &'static [&'static str] = &[];
    const WIDTHS: &'static [u8] = &[];
    const BLENDS: &'static [Blend] = &[];
    const FLOAT: Option<&'static str> = None;
    fn words(&self, _: &mut [u32]) {}
    fn from_words(_: &[u32]) -> Self {}
    fn floats(&self, _: &mut [f32]) {}
    fn from_floats(_: &[f32]) -> Self {}
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::record! {
        /// One of every kind.
        struct All {
            x: range(-50.0, 50.0, 14),
            turn: angle(8),
            exact: float,
            hue: bits(5),
            score: int(6),
            on: flag,
            whole: bits(32),
        }
    }

    fn one() -> All {
        All { x: 12.5, turn: 1.0, exact: 0.1, hue: 31, score: -32, on: true, whole: u32::MAX }
    }

    #[test]
    fn a_record_crosses_and_settles() {
        assert_eq!(All::NAMES, ["x", "turn", "exact", "hue", "score", "on", "whole"]);
        assert_eq!(All::WIDTHS, [14, 8, 32, 5, 6, 1, 32]);
        let a = one().crossed();
        assert!((a.x - 12.5).abs() < 0.01 && (a.turn - 1.0).abs() < 0.02);
        assert_eq!((a.exact, a.hue, a.score, a.on, a.whole), (0.1, 31, -32, true, u32::MAX));
        assert_eq!(a.crossed(), a, "once through is enough");
        let over = All { hue: 900, score: 900, ..All::default() }.crossed();
        assert_eq!((over.hue, over.score), (31, 31));
        assert_eq!(All { score: -900, ..All::default() }.crossed().score, -32);
    }

    #[test]
    fn a_record_knows_its_first_float_by_name() {
        crate::record! { struct Plain { x: range(-1.0, 1.0, 8), n: bits(32), on: flag } }
        assert_eq!((Plain::FLOAT, <() as Record>::FLOAT), (None, None));
        assert!(All::FLOAT.unwrap().starts_with("`All.exact` is a float"), "{:?}", All::FLOAT);
    }

    #[test]
    fn every_legal_width_keeps_its_ends_whatever_bits_arrive() {
        crate::record! { struct Wide { a: range(-3.0, 9.0, 32), b: angle(31), c: int(32), d: bits(32) } }
        crate::record! { struct Far { a: range(f32::MIN, f32::MAX, 32), b: range(f32::MIN, f32::MAX, 2) } }
        crate::record! { struct Thin { a: range(-3.0, 9.0, 2), b: angle(1), c: int(1), d: bits(1) } }
        for w in [0, 1, 2, 3, 0x7FFF_FFFF, 0x8000_0000, u32::MAX - 1, u32::MAX] {
            let far = Far::from_words(&[w, w & 3]);
            assert!(far.a.is_finite() && far.b.is_finite(), "{w:#x}: {far:?}");
            // (As they come off the wire: no more bits than the field has.)
            let wide = Wide::from_words(&[w, w >> 1, w, w]);
            let thin = Thin::from_words(&[w & 3, w & 1, w & 1, w & 1]);
            for (a, b) in [(wide.a, wide.b), (thin.a, thin.b)] {
                assert!((-3.0..=9.0).contains(&a), "{w:#x}: {a}");
                assert!(b.is_finite() && b.abs() <= core::f32::consts::PI, "{w:#x}: {b}");
            }
            assert_eq!((wide.c, wide.d), (w as i32, w));
            assert_eq!((thin.c, thin.d), (-((w & 1) as i32), w & 1));
        }
    }

    #[test]
    fn a_ranges_end_is_finite() {
        assert!(finite(f32::MIN) && finite(f32::MAX) && finite(0.0) && finite(-0.0));
        assert!(!finite(f32::INFINITY) && !finite(f32::NEG_INFINITY) && !finite(f32::NAN));
    }

    #[test]
    fn a_change_is_smaller_than_the_whole_and_rebuilds_it() {
        let (a, b) = (pack(&one()), pack(&All { x: 12.6, ..one() }));
        let mut buf = [0u8; 64];
        let mut w = BitWriter::new(&mut buf);
        write::<All>(&mut w, &b, &a);
        assert_eq!(w.bits_written(), bits::<All>(&b, &a));
        assert!(w.bits_written() < bits::<All>(&b, &[0; MAX_FIELDS]) / 3);
        assert_eq!(read::<All>(&mut BitReader::new(&buf), &a).unwrap(), b);
    }

    #[test]
    fn between_two_ticks_angles_go_the_short_way_and_flags_wait() {
        let a = All { x: 0.0, turn: 3.0, hue: 1, ..All::default() };
        let b = All { x: 10.0, turn: -3.0, hue: 9, on: true, ..All::default() };
        let m = a.between(&b, 0.5);
        assert_eq!((m.x, m.hue, m.on), (5.0, 1, false));
        assert!(m.turn.abs() > 3.0, "over the back, not through zero: {}", m.turn);
    }
}
