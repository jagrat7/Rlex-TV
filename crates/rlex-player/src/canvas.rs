//! Ordinary memory for mpv to draw into before one sequential copy to the GPU.

/// Aligned ordinary memory mpv can read, write and blend in without touching
/// the GPU staging buffer's write-combined memory.
pub(crate) struct Canvas {
    ptr: *mut u8,
    len: usize,
}

impl Canvas {
    pub(crate) fn memory(&mut self, len: usize) -> *mut u8 {
        if self.len != len {
            let layout = std::alloc::Layout::from_size_align(len.max(1), 64)
                .expect("frame sizes are nonzero and small");
            if !self.ptr.is_null() {
                let old = std::alloc::Layout::from_size_align(self.len.max(1), 64)
                    .expect("the old frame used the same layout rules");
                // SAFETY: `ptr` was allocated with `old` by this struct, and
                // it is deallocated only here.
                unsafe { std::alloc::dealloc(self.ptr, old) };
                self.ptr = std::ptr::null_mut();
                self.len = 0;
            }
            // SAFETY: `layout` is valid. Allocation failure aborts through
            // `handle_alloc_error`; otherwise the memory is uninitialized and
            // owned by this struct.
            self.ptr = unsafe { std::alloc::alloc(layout) };
            if self.ptr.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            self.len = len;
        }
        self.ptr
    }
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            len: 0,
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            let layout = std::alloc::Layout::from_size_align(self.len.max(1), 64)
                .expect("the frame used the same layout rules");
            // SAFETY: `ptr` was allocated with `layout` by this struct.
            unsafe { std::alloc::dealloc(self.ptr, layout) };
        }
    }
}
