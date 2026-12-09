//! The runtime's memory limit (`tools.codemode.memory_max`), held by the
//! allocator and not by `QuickJS`'s own limit, so the sandbox learns that
//! the limit was hit: an exception the script catches, or `null` when
//! `QuickJS` could not even make the error, says nothing reliable.

use std::cell::Cell;
use std::rc::Rc;

use rquickjs::allocator::{Allocator, RustAllocator};

/// [`RustAllocator`] that refuses any allocation past `limit` bytes in use,
/// and sets `hit` when it does.
pub(super) struct Limited {
    limit: usize,
    used: usize,
    hit: Rc<Cell<bool>>,
}

impl Limited {
    pub(super) fn new(limit: u64, hit: Rc<Cell<bool>>) -> Self {
        Self { limit: usize::try_from(limit).unwrap_or(usize::MAX), used: 0, hit }
    }

    /// Whether `more` bytes fit; sets `hit` when they do not.
    fn fits(&self, more: usize) -> bool {
        let fits = self.used.checked_add(more).is_some_and(|n| n <= self.limit);
        if !fits {
            self.hit.set(true);
        }
        fits
    }
}

#[expect(unsafe_code, reason = "rquickjs's Allocator is an unsafe trait")]
// SAFETY: every pointer comes from and goes back to `RustAllocator`
// unchanged; this type only counts the bytes and refuses (null) past the
// limit, which QuickJS handles as out of memory.
unsafe impl Allocator for Limited {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.fits(size) {
            return std::ptr::null_mut();
        }
        let ptr = RustAllocator.alloc(size);
        if !ptr.is_null() {
            // SAFETY: `ptr` is a live allocation of `RustAllocator`.
            self.used += unsafe { RustAllocator::usable_size(ptr) };
        }
        ptr
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        if !count.checked_mul(size).is_some_and(|total| self.fits(total)) {
            return std::ptr::null_mut();
        }
        let ptr = RustAllocator.calloc(count, size);
        if !ptr.is_null() {
            // SAFETY: `ptr` is a live allocation of `RustAllocator`.
            self.used += unsafe { RustAllocator::usable_size(ptr) };
        }
        ptr
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        // SAFETY: the caller gives a live allocation of this allocator,
        // that is of `RustAllocator`.
        unsafe {
            self.used -= RustAllocator::usable_size(ptr);
            RustAllocator.dealloc(ptr);
        }
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        // SAFETY: as `dealloc`.
        let old = unsafe { RustAllocator::usable_size(ptr) };
        if new_size > old && !self.fits(new_size - old) {
            return std::ptr::null_mut();
        }
        // SAFETY: as `dealloc`; on null the old allocation stays.
        let new = unsafe { RustAllocator.realloc(ptr, new_size) };
        if !new.is_null() {
            // SAFETY: `new` is a live allocation of `RustAllocator`.
            self.used = self.used - old + unsafe { RustAllocator::usable_size(new) };
        }
        new
    }

    unsafe fn usable_size(ptr: *mut u8) -> usize {
        // SAFETY: as `dealloc`.
        unsafe { RustAllocator::usable_size(ptr) }
    }
}
