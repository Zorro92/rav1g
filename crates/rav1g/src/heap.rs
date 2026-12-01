// SPDX-License-Identifier: BSD-2-Clause
//
// This source code is subject to the terms of the BSD 2 Clause License and the Alliance for Open Media
// Patent License 1.0. If the BSD 2 Clause License was not distributed with this source code in the LICENSE
// file, you can obtain it at www.aomedia.org/license/software. If the Alliance for Open Media Patent
// License 1.0 was not distributed with this source code in the PATENTS file, you can obtain it at
// www.aomedia.org/license/patent.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

// Its own cache line: every allocation of every thread updates it, and nothing else should share the
// line (a neighbouring static written by another thread would bounce with it).
#[repr(align(64))]
struct CountingAllocator(AtomicU64);

// One allocator per linked Rust image. In rav1g.dll this covers the library and its Rust dependencies.
// Only with the C interface (`capi`: rav1g.dll, rav1g.lib, rav1g-dec): a Rust program that uses the crate
// as a library keeps its own allocator (two global allocators do not link), and the count is then 0.
#[cfg_attr(feature = "capi", global_allocator)]
static HEAP: CountingAllocator = CountingAllocator(AtomicU64::new(0));

// SAFETY: System handles every allocation operation with its original arguments. The counter only
// records changes in requested size and does not affect the returned pointers or allocation failures.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplies a valid, nonzero layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            self.0.fetch_add(layout.size() as u64, Relaxed);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplies a valid, nonzero layout.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            self.0.fetch_add(layout.size() as u64, Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.0.fetch_sub(layout.size() as u64, Relaxed);
        // SAFETY: the caller supplies a live allocation from this allocator and its layout.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller supplies a live allocation and its layout, and a valid, nonzero new size.
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            // Wrapping addition applies a shrink or a growth with one atomic update.
            self.0.fetch_add((new_size as u64).wrapping_sub(layout.size() as u64), Relaxed);
        }
        new_ptr
    }
}

/// Current live Rust heap bytes requested through the allocator, excluding GPU objects and allocator
/// overhead. Safe to read while decoding. Statically linked Rust programs share this allocator.
#[unsafe(no_mangle)]
pub extern "C" fn av1_heap_bytes() -> u64 {
    HEAP.0.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn counts_allocations_and_resizes() {
        // Use a separate instance so allocations by the test harness cannot change the count.
        let heap = CountingAllocator(AtomicU64::new(0));
        let small = Layout::from_size_align(128, 64).unwrap();
        let large = Layout::from_size_align(512, 64).unwrap();

        // SAFETY: both layouts are valid and nonzero. A successful reallocation replaces the previous
        // allocation, and each free uses the layout of its live allocation.
        unsafe {
            let ptr = heap.alloc(small);
            assert!(!ptr.is_null());
            assert_eq!(heap.0.load(Relaxed), 128);

            let zeroed = heap.alloc_zeroed(small);
            assert!(!zeroed.is_null());
            assert_eq!(*zeroed, 0);
            assert_eq!(heap.0.load(Relaxed), 256);

            let ptr = heap.realloc(ptr, small, large.size());
            assert!(!ptr.is_null());
            assert_eq!(heap.0.load(Relaxed), 640);

            let ptr = heap.realloc(ptr, large, small.size());
            assert!(!ptr.is_null());
            assert_eq!(heap.0.load(Relaxed), 256);

            heap.dealloc(ptr, small);
            assert_eq!(heap.0.load(Relaxed), 128);
            heap.dealloc(zeroed, small);
            assert_eq!(heap.0.load(Relaxed), 0);
        }
    }

    #[test]
    fn counts_concurrent_allocations_and_frees() {
        const THREADS: usize = 4;
        const BLOCKS: usize = 64;
        let heap = CountingAllocator(AtomicU64::new(0));
        let layout = Layout::from_size_align(128, 8).unwrap();
        let barrier = Barrier::new(THREADS + 1);

        let live_bytes = thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    barrier.wait();
                    // SAFETY: layout is valid and nonzero.
                    let blocks = [(); BLOCKS].map(|()| unsafe { heap.alloc(layout) });
                    barrier.wait();
                    barrier.wait();
                    for ptr in blocks {
                        if !ptr.is_null() {
                            // SAFETY: this worker owns the live block it allocated with layout.
                            unsafe { heap.dealloc(ptr, layout) };
                        }
                    }
                });
            }
            barrier.wait();
            barrier.wait();
            let live_bytes = heap.0.load(Relaxed);
            barrier.wait();
            live_bytes
        });

        assert_eq!(live_bytes, (THREADS * BLOCKS * layout.size()) as u64);
        assert_eq!(heap.0.load(Relaxed), 0);
    }
}
