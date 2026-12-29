//! Page aligned buffers, required by unbuffered disk access.
//!
//! They are used again. Asking the system for a MiB at every request, and giving it back, costs
//! much more than filling it: pages are mapped, zeroed and unmapped on every processor.

use std::{
    alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout},
    collections::BTreeMap,
    ops::{Deref, DerefMut},
    ptr::NonNull,
    sync::Mutex,
};

pub const PAGE: usize = 4096;
/// Larger buffers have sizes multiple of this: few different ones are easier to find again.
const STEP: usize = 64 << 10;
/// Most memory kept aside, and the largest buffer worth keeping.
const KEPT: usize = 16 << 20;
const LARGEST: usize = 4 << 20;

pub struct Buf {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the buffer is uniquely owned plain memory.
unsafe impl Send for Buf {}
unsafe impl Sync for Buf {}

/// Initialised memory nobody uses, by its size.
#[derive(Default)]
struct Spare {
    free: BTreeMap<usize, Vec<Buf>>,
    bytes: usize,
}

static SPARE: Mutex<Spare> = Mutex::new(Spare { free: BTreeMap::new(), bytes: 0 });

impl Buf {
    fn layout(len: usize) -> Layout {
        let size = len.max(1).next_multiple_of(if len < STEP { PAGE } else { STEP });
        Layout::from_size_align(size, PAGE).expect("buffer too large")
    }

    /// A zeroed buffer. The allocation is rounded up.
    pub fn new(len: usize) -> Self {
        let layout = Self::layout(len);
        // SAFETY: the layout is never empty.
        let ptr = NonNull::new(unsafe { alloc_zeroed(layout) }).unwrap_or_else(|| handle_alloc_error(layout));
        Self { ptr, len }
    }

    /// A buffer to be filled: until then it has anything in it, such as data of before.
    pub fn any(len: usize) -> Self {
        let size = Self::layout(len).size();
        let found = {
            let mut spare = SPARE.lock().unwrap();
            let found = spare.free.get_mut(&size).and_then(Vec::pop);
            spare.bytes -= found.as_ref().map_or(0, |_| size);
            found
        };
        let mut b = found.unwrap_or_else(|| Self::new(len));
        b.len = len;
        if cfg!(debug_assertions) {
            b.fill(0xa5); // who takes it for zeros is found out by the tests
        }
        b
    }
}

impl Drop for Buf {
    fn drop(&mut self) {
        let layout = Self::layout(self.len);
        let size = layout.size();
        if size <= LARGEST {
            let mut spare = SPARE.lock().unwrap();
            if spare.bytes + size <= KEPT {
                spare.bytes += size;
                spare.free.entry(size).or_default().push(Self { ptr: self.ptr, len: size });
                return;
            }
        }
        // SAFETY: allocated in `new` with the same layout, and nobody else has it.
        unsafe { dealloc(self.ptr.as_ptr(), layout) }
    }
}

impl Deref for Buf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` is valid for `len` initialised bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for Buf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and `self` is borrowed mutably.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_are_used_again_and_never_shared() {
        let sizes = [1, PAGE, PAGE + 1, STEP - 1, STEP, STEP + 1, 1 << 20, LARGEST, LARGEST + 1];
        for round in 0..3u8 {
            let mut all: Vec<Buf> = sizes.iter().flat_map(|n| [Buf::any(*n), Buf::any(*n)]).collect();
            for (i, b) in all.iter_mut().enumerate() {
                assert_eq!((b.len(), b.as_ptr() as usize % PAGE), (sizes[i / 2], 0));
                b.fill(i as u8 ^ round);
            }
            assert!(all.iter().enumerate().all(|(i, b)| b.iter().all(|x| *x == i as u8 ^ round)));
        }
        assert!(Buf::new(1 << 20).iter().all(|x| *x == 0), "a new one is always zeroed");
        assert!(SPARE.lock().unwrap().bytes <= KEPT);
    }
}
