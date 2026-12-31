//! Ordinary memory for mpv to draw into before one sequential copy to the GPU.

#![deny(unsafe_code)]

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct CacheLine([u8; 64]);

/// Aligned ordinary memory mpv can read, write and blend in without touching
/// the GPU staging buffer's write-combined memory.
#[derive(Default)]
pub(crate) struct Canvas {
    lines: Vec<CacheLine>,
    len: usize,
}

impl Canvas {
    pub(crate) fn memory(&mut self, len: usize) -> *mut u8 {
        if self.len != len {
            let count = len.max(1).div_ceil(64);
            // Zeroed, since mpv leaves each row's padding alone and all of it
            // is copied to the GPU.
            self.lines = vec![CacheLine([0; 64]); count];
            self.len = len;
        }
        self.lines.as_mut_ptr().cast()
    }
}

#[cfg(test)]
mod tests {
    use super::Canvas;

    #[test]
    fn memory_starts_zeroed_at_every_size() {
        let mut canvas = Canvas::default();
        for len in [4096, 256, 8192] {
            let ptr = canvas.memory(len);
            assert_eq!(ptr as usize % 64, 0, "64-byte alignment for {len}");
            assert!(
                canvas.lines.iter().flat_map(|l| l.0).all(|b| b == 0),
                "{len}"
            );
            for line in &mut canvas.lines {
                line.0.fill(0xff);
            }
        }
    }
}
