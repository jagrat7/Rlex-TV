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
            // Zeroed, since mpv leaves each row's padding alone and all of it
            // is copied to the GPU.
            // SAFETY: `layout` has a size above zero. Failure aborts through
            // `handle_alloc_error`; otherwise this struct owns the memory.
            self.ptr = unsafe { std::alloc::alloc_zeroed(layout) };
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

#[cfg(test)]
mod tests {
    use super::Canvas;

    #[test]
    fn memory_starts_zeroed_at_every_size() {
        let mut canvas = Canvas::default();
        for len in [4096, 256, 8192] {
            let memory = canvas.memory(len);
            // SAFETY: the canvas holds `len` bytes until it's next resized.
            let bytes = unsafe { std::slice::from_raw_parts_mut(memory, len) };
            assert!(bytes.iter().all(|b| *b == 0), "{len}");
            bytes.fill(0xff);
        }
    }
}
