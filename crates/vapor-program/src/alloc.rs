// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The counting allocator each runtime gets.
//!
//! QuickJS asks this allocator for every byte it uses. It records the size of each
//! request in a header and reports that size as the block's usable size, so QuickJS's own
//! accounting, its garbage collection threshold, and the heap limit all see requested
//! bytes, never the platform allocator's rounding.
//!
//! The meter refuses only while it is armed, and the engine arms it only while code
//! runs. While compiling it counts without refusing: the engine is not assumed
//! memory-safe when an allocation is refused while compiling, so refusal is never armed
//! there. Armed, a request that would take the live total past the limit returns null,
//! which QuickJS raises as out of memory.
//!
//! Unarmed, a request that would take the live total past the compile ceiling ends the
//! process: refusing it is unsafe, and granting it without bound lets a short source
//! take far more memory than the heap limit. See [`past_compile_ceiling`].
//!
//! The counter belongs to one runtime. Runtimes are never freed (see the crate notes), so
//! a counter shared across runtimes would let earlier runs eat a later run's headroom and
//! turn the second run of a step into a different outcome.

use std::alloc::{self, Layout};
use std::cell::Cell;
use std::ptr;
use std::rc::Rc;

use rquickjs::allocator::Allocator;

/// Header in front of every block: the requested size, padded to the block alignment.
const HEADER: usize = 16;
const ALIGN: usize = 16;

/// What one runtime has asked for, in requested bytes.
#[derive(Debug, Default)]
pub(crate) struct HeapMeter {
    live: Cell<usize>,
    peak: Cell<usize>,
    limit: Cell<usize>,
    ceiling: Cell<usize>,
    armed: Cell<bool>,
    refused: Cell<bool>,
}

impl HeapMeter {
    /// A meter that refuses past `limit` while armed and ends the process past
    /// `ceiling` while not.
    pub(crate) fn new(limit: usize, ceiling: usize) -> Rc<Self> {
        let meter = Self::default();
        meter.limit.set(limit);
        meter.ceiling.set(ceiling);
        Rc::new(meter)
    }

    pub(crate) fn live(&self) -> usize {
        self.live.get()
    }

    pub(crate) fn peak(&self) -> usize {
        self.peak.get()
    }

    /// Starts or stops refusing requests past the limit. Unarmed, every request up to the
    /// compile ceiling is counted and granted.
    pub(crate) fn arm(&self, armed: bool) {
        self.armed.set(armed);
    }

    /// Whether the most bytes live at once so far is past the limit: after compiling
    /// unarmed, this ends the run before any code runs.
    pub(crate) fn peak_past_limit(&self) -> bool {
        self.peak.get() > self.limit.get()
    }

    /// Whether any request was refused at the limit. Sticky: a program that catches the
    /// out-of-memory error still ends as `memory_limit`.
    pub(crate) fn refused(&self) -> bool {
        self.refused.get()
    }

    fn admit(&self, released: usize, requested: usize) -> bool {
        let after = self
            .live
            .get()
            .saturating_sub(released)
            .saturating_add(requested);
        if self.armed.get() {
            if after > self.limit.get() {
                self.refused.set(true);
                return false;
            }
        } else if after > self.ceiling.get() {
            past_compile_ceiling(after, self.ceiling.get());
        }
        true
    }

    /// A request no allocator can meet: its size overflows, or the system refused it.
    /// Armed, it is refused like one past the limit; unarmed, refusing is unsafe, so it
    /// ends the process like one past the compile ceiling.
    fn unmet(&self, requested: usize) -> *mut u8 {
        if !self.armed.get() {
            past_compile_ceiling(requested, self.ceiling.get());
        }
        self.refused.set(true);
        ptr::null_mut()
    }

    fn record(&self, released: usize, requested: usize) {
        let live = self.live.get() - released + requested;
        self.live.set(live);
        if live > self.peak.get() {
            self.peak.set(live);
        }
    }
}

/// Ends the process when a request made while refusal is unarmed would take the live
/// total past the compile ceiling. It never returns: the engine is not assumed
/// memory-safe when an allocation is refused while compiling, so the only safe stop is
/// the whole process, which its owner counts as a crash of the worker.
#[cold]
#[inline(never)]
fn past_compile_ceiling(bytes: usize, ceiling: usize) -> ! {
    use std::io::Write;
    // Formatting integers into stderr allocates nothing.
    let _ = writeln!(
        std::io::stderr(),
        "vapor-program: compiling needed {bytes} bytes, past the compile ceiling of {ceiling}; ending the process"
    );
    std::process::abort()
}

/// The allocator handed to `Runtime::new_with_alloc`.
pub(crate) struct CountingAllocator {
    meter: Rc<HeapMeter>,
}

impl CountingAllocator {
    pub(crate) fn new(meter: Rc<HeapMeter>) -> Self {
        Self { meter }
    }
}

fn layout(size: usize) -> Option<Layout> {
    Layout::from_size_align(size.checked_add(HEADER)?, ALIGN).ok()
}

/// # Safety
/// `block` must be the start of a block this allocator returned.
unsafe fn requested(block: *mut u8) -> usize {
    // SAFETY: every block starts `HEADER` bytes after an allocation whose first word
    // holds the requested size.
    unsafe { block.sub(HEADER).cast::<usize>().read() }
}

// SAFETY: every pointer returned is null or `HEADER` bytes into a live allocation of at
// least `HEADER + size` bytes aligned to 16, which satisfies QuickJS's alignment of
// `usize`; `usable_size` returns the size that was requested, which is never more than
// the block holds.
unsafe impl Allocator for CountingAllocator {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        self.fresh(size, false)
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        match count.checked_mul(size) {
            Some(total) => self.fresh(total, true),
            None => self.meter.unmet(usize::MAX),
        }
    }

    unsafe fn dealloc(&mut self, block: *mut u8) {
        if block.is_null() {
            return;
        }
        // SAFETY: the caller passes a block from this allocator.
        let size = unsafe { requested(block) };
        self.meter.record(size, 0);
        let layout = layout(size).expect("a block's layout was valid when it was made");
        // SAFETY: the allocation starts `HEADER` bytes before the block, with this layout.
        unsafe { alloc::dealloc(block.sub(HEADER), layout) };
    }

    unsafe fn realloc(&mut self, block: *mut u8, new_size: usize) -> *mut u8 {
        if block.is_null() {
            return self.fresh(new_size, false);
        }
        if new_size == 0 {
            // SAFETY: the caller passes a block from this allocator.
            unsafe { self.dealloc(block) };
            return ptr::null_mut();
        }
        // SAFETY: the caller passes a block from this allocator.
        let old = unsafe { requested(block) };
        let Some(new_layout) = layout(new_size) else {
            return self.meter.unmet(new_size);
        };
        if !self.meter.admit(old, new_size) {
            return ptr::null_mut();
        }
        let old_layout = layout(old).expect("a block's layout was valid when it was made");
        // SAFETY: the allocation starts `HEADER` bytes before the block, with `old_layout`.
        let base = unsafe { alloc::realloc(block.sub(HEADER), old_layout, new_layout.size()) };
        if base.is_null() {
            return self.meter.unmet(new_size);
        }
        self.meter.record(old, new_size);
        // SAFETY: `base` holds at least `HEADER + new_size` bytes.
        unsafe {
            base.cast::<usize>().write(new_size);
            base.add(HEADER)
        }
    }

    unsafe fn usable_size(block: *mut u8) -> usize {
        // SAFETY: the caller passes a block from this allocator.
        unsafe { requested(block) }
    }
}

impl CountingAllocator {
    fn fresh(&mut self, size: usize, zeroed: bool) -> *mut u8 {
        let Some(layout) = layout(size) else {
            return self.meter.unmet(size);
        };
        if !self.meter.admit(0, size) {
            return ptr::null_mut();
        }
        // SAFETY: the layout has a non-zero size (at least `HEADER`).
        let base = unsafe {
            if zeroed {
                alloc::alloc_zeroed(layout)
            } else {
                alloc::alloc(layout)
            }
        };
        if base.is_null() {
            return self.meter.unmet(size);
        }
        self.meter.record(0, size);
        // SAFETY: `base` holds at least `HEADER + size` bytes.
        unsafe {
            base.cast::<usize>().write(size);
            base.add(HEADER)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_requested_bytes_and_refuses_past_the_limit() {
        let meter = HeapMeter::new(100, usize::MAX);
        meter.arm(true);
        let mut a = CountingAllocator::new(meter.clone());
        let p = a.alloc(30);
        assert_eq!(meter.live(), 30);
        // SAFETY: `p` came from `a`.
        assert_eq!(unsafe { CountingAllocator::usable_size(p) }, 30);
        // SAFETY: `p` came from `a`.
        let p = unsafe { a.realloc(p, 90) };
        assert!(!p.is_null());
        assert_eq!((meter.live(), meter.peak()), (90, 90));
        assert!(a.alloc(11).is_null());
        assert!(meter.refused());
        // SAFETY: `p` came from `a`.
        unsafe { a.dealloc(p) };
        assert_eq!((meter.live(), meter.peak()), (0, 90));
        assert!(a.calloc(usize::MAX, 2).is_null());
    }

    #[test]
    fn unarmed_it_counts_past_the_limit_without_refusing() {
        let meter = HeapMeter::new(100, usize::MAX);
        let mut a = CountingAllocator::new(meter.clone());
        let p = a.alloc(150);
        assert!(!p.is_null());
        assert!(!meter.refused());
        assert!(meter.peak_past_limit());
        // SAFETY: `p` came from `a`.
        unsafe { a.dealloc(p) };
        meter.arm(true);
        assert!(a.alloc(150).is_null());
        assert!(meter.refused());
    }

    #[test]
    fn each_meter_counts_only_its_own_runtime() {
        let first = HeapMeter::new(64, usize::MAX);
        let second = HeapMeter::new(64, usize::MAX);
        let mut a = CountingAllocator::new(first.clone());
        let mut b = CountingAllocator::new(second.clone());
        let kept = a.alloc(60);
        let p = b.alloc(60);
        assert!(!kept.is_null() && !p.is_null());
        assert_eq!((first.live(), second.live()), (60, 60));
        // SAFETY: `p` came from `b`; `kept` is left allocated on purpose.
        unsafe { b.dealloc(p) };
    }
}
