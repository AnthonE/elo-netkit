//! Counting global allocator.
//!
//! Tests install [`CountingAlloc`] as the `#[global_allocator]` and wrap the code under test in
//! [`count`] to prove that a region performs zero heap operations. This works in release builds too,
//! unlike debug-only guards.
//!
//! Only tests install it: the server runs on the system's allocator, and counts nothing.
//!
//! Tracking is per thread. A const-initialised thread-local `Cell` never allocates, so checking the
//! flag is free when tracking is off.

// GlobalAlloc is an unsafe trait; this is the only crate in the workspace that needs `unsafe`.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// Wraps the system allocator and counts allocations, reallocations and frees made while the
/// current thread is inside a hot region ([`count`]).
pub struct CountingAlloc;

/// Heap operations, each kind apart: a block handed on to another thread to free is one made
/// here and none freed here, which a sum would not tell from two made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ops {
    pub allocs: u64,
    pub reallocs: u64,
    pub frees: u64,
}

impl Ops {
    pub fn total(self) -> u64 {
        self.allocs + self.reallocs + self.frees
    }

    /// What was done since `earlier`.
    pub fn since(self, earlier: Ops) -> Ops {
        Ops {
            allocs: self.allocs - earlier.allocs,
            reallocs: self.reallocs - earlier.reallocs,
            frees: self.frees - earlier.frees,
        }
    }
}

thread_local! {
    static HOT: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
    static REALLOCS: Cell<u64> = const { Cell::new(0) };
    static FREES: Cell<u64> = const { Cell::new(0) };
}

#[inline]
fn note(which: &'static std::thread::LocalKey<Cell<u64>>) {
    // `try_with`: the allocator may run while thread-locals are being torn down.
    if HOT.try_with(Cell::get).unwrap_or(false) {
        let _ = which.try_with(|c| c.set(c.get() + 1));
    }
}

// SAFETY: every method forwards to `System` with the caller's arguments unchanged; the only extra
// work is bumping a thread-local counter, which never allocates.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(&ALLOCS);
        // SAFETY: forwarded verbatim; the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(&ALLOCS);
        // SAFETY: forwarded verbatim.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(&REALLOCS);
        // SAFETY: forwarded verbatim; `ptr`/`layout` came from this allocator (i.e. from `System`).
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note(&FREES);
        // SAFETY: forwarded verbatim; `ptr`/`layout` came from this allocator (i.e. from `System`).
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// This thread's heap operations in hot regions so far.
pub fn so_far() -> Ops {
    Ops { allocs: ALLOCS.with(Cell::get), reallocs: REALLOCS.with(Cell::get), frees: FREES.with(Cell::get) }
}

/// Makes this thread hot from here on, for a thread a test did not start and can only reach from
/// inside (a server's, through the game it steps): [`so_far`], read there, is what it has done.
pub fn watch() {
    HOT.with(|h| h.set(true));
}

/// Runs `f` as a hot region on this thread and returns its result plus what it did on the heap.
/// It nests correctly inside an outer hot region.
pub fn ops<R>(f: impl FnOnce() -> R) -> (R, Ops) {
    let was_hot = HOT.with(|h| h.replace(true));
    let before = so_far();
    let out = f();
    let after = so_far();
    HOT.with(|h| h.set(was_hot));
    (out, after.since(before))
}

/// [`ops`], as one number: every heap operation `f` performed.
pub fn count<R>(f: impl FnOnce() -> R) -> (R, u64) {
    let (out, ops) = ops(f);
    (out, ops.total())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[global_allocator]
    static A: CountingAlloc = CountingAlloc;

    #[test]
    fn counts_allocations_only_inside_region() {
        let v: Vec<u32> = Vec::with_capacity(4); // outside: not counted
        let ((), n) = count(|| {
            let mut x = 0u64;
            for i in 0..1000u64 {
                x = x.wrapping_add(i);
            }
            std::hint::black_box(x);
        });
        assert_eq!(n, 0);
        let (b, n) = count(|| Box::new(7u64));
        assert_eq!(*b, 7);
        assert_eq!(n, 1);
        drop(v);
    }

    #[test]
    fn each_kind_is_counted_apart_and_only_on_its_own_thread() {
        let (v, made) = ops(|| {
            let mut v = Vec::<u64>::with_capacity(1);
            v.extend(0..1_000); // grows: a realloc at least
            std::thread::spawn(|| drop(std::hint::black_box(Box::new(1u8)))).join().unwrap(); // another thread's
            drop(std::hint::black_box(Box::new(2u8)));
            v
        });
        // (Starting a thread allocates here too: its own are not among them.)
        assert!(made.allocs >= 2 && made.reallocs >= 1 && made.frees >= 1, "{made:?}");
        let ((), freed) = ops(|| drop(v));
        assert_eq!(freed, Ops { allocs: 0, reallocs: 0, frees: 1 });
        // A thread made hot from inside says what it did itself, and nothing of this one's.
        let there = std::thread::spawn(|| {
            watch();
            drop(std::hint::black_box(Box::new(3u8)));
            so_far()
        });
        assert_eq!(there.join().unwrap(), Ops { allocs: 1, reallocs: 0, frees: 1 });
    }
}
