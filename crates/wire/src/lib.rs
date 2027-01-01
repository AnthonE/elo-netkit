//! What crosses the network: records packed to the bit, the packets that carry them, and which of
//! them arrived.
//!
//! `no_std` and no `alloc`: nothing here can allocate. Encoders write into a buffer they are
//! handed, decoders read a borrowed slice, and neither panics on hostile bytes.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

pub mod ack;
pub mod bits;
pub mod fields;
pub mod input;
pub mod quant;
pub mod record;
pub mod snapshot;

pub use bits::{BitReader, BitWriter};
pub use record::{Blend, MAX_FIELDS, Record, Words, pack};

/// Raised with any change to the packets. Part of what a page and a server compare when they meet.
pub const WIRE_VERSION: u32 = 4;

/// The most bytes in a datagram. QUIC guarantees 1200, less its own headers.
pub const MAX_DATAGRAM: usize = 1100;

/// Why a packet was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// It ran past the end of its bytes.
    Truncated,
    /// Another kind of packet.
    WrongKind,
    /// A value nothing here writes.
    Invalid,
    /// A change against something the reader no longer has.
    NoBaseline,
}

/// First bits of every datagram.
pub(crate) const KIND_BITS: u32 = 2;
pub(crate) const KIND_INPUT: u32 = 1;
pub(crate) const KIND_SNAPSHOT: u32 = 2;
