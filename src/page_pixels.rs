//! Keep straight RGBA until the display consumes it. The worker shares its
//! outgoing bytes with the PNG encoder. The reader receives pages and
//! thumbnails directly into aligned storage for egui.
use std::io::{self, Read};
use std::sync::Arc;

use egui::Color32;

#[derive(Debug, Clone)]
pub struct PagePixels(Storage);

#[derive(Debug, Clone)]
enum Storage {
    Bytes(Arc<Vec<u8>>),
    Aligned(Arc<Vec<Color32>>),
}

impl Default for PagePixels {
    fn default() -> Self {
        Self::from(Vec::new())
    }
}

impl From<Vec<u8>> for PagePixels {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Storage::Bytes(Arc::new(bytes)))
    }
}

impl PartialEq for PagePixels {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PagePixels {
    /// Called only after checking the frame length against the bounded dimensions.
    pub(crate) fn read_display(input: &mut impl Read, count: usize) -> io::Result<Self> {
        let mut pixels = bytemuck::allocation::try_zeroed_vec::<Color32>(count)
            .map_err(|_| io::Error::other("Could not allocate PDF display pixels"))?;
        input.read_exact(bytemuck::cast_slice_mut(&mut pixels))?;
        Ok(Self(Storage::Aligned(Arc::new(pixels))))
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        match &self.0 {
            Storage::Bytes(bytes) => bytes,
            Storage::Aligned(pixels) => bytemuck::cast_slice(pixels),
        }
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        match self.0 {
            Storage::Bytes(bytes) => Arc::unwrap_or_clone(bytes),
            Storage::Aligned(pixels) => bytemuck::cast_slice(&pixels).to_vec(),
        }
    }

    /// The caller checks the raster dimensions and exact byte count first.
    pub(crate) fn into_display(self) -> Vec<Color32> {
        let mut pixels = match self.0 {
            Storage::Aligned(pixels) => Arc::unwrap_or_clone(pixels),
            // In-process renders have a Vec<u8> allocation. Its alignment
            // cannot be changed by simply casting the owning vector.
            Storage::Bytes(bytes) => bytemuck::allocation::pod_collect_to_vec(&bytes[..]),
        };
        for block in pixels.chunks_mut(256) {
            premultiply(block);
        }
        pixels
    }
}

fn premultiply(pixels: &mut [Color32]) {
    // All alpha bytes must be 255 for the AND to be 255. Checking a block of
    // words lets LLVM vectorize the common opaque case on both desktop CPUs.
    let mask = bytemuck::cast_slice::<_, u32>(pixels)
        .iter()
        .fold(u32::MAX, |mask, word| mask & word);
    if mask.to_ne_bytes()[3] != 255 {
        for pixel in pixels {
            let [r, g, b, a] = pixel.to_array();
            if a != 255 {
                *pixel = Color32::from_rgba_unmultiplied(r, g, b, a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_storage_paths_match_egui_at_alpha_and_block_boundaries() {
        for n in [1, 15, 16, 255, 256, 257, 513, 1025] {
            let mut bytes = vec![255; 4 * n];
            for (i, p) in bytes.chunks_exact_mut(4).enumerate() {
                p[..3].copy_from_slice(&[i as u8, (3 * i) as u8, (11 * i) as u8]);
            }
            for mixed in [false, true] {
                if mixed {
                    for (i, p) in bytes.chunks_exact_mut(4).enumerate() {
                        if (255..511).contains(&i) || i == 0 || i == n - 1 {
                            p[3] = (i + 1) as u8;
                        }
                    }
                }
                let expected = egui::ColorImage::from_rgba_unmultiplied([n, 1], &bytes);
                let raw = PagePixels::from(bytes.clone());
                let aligned = PagePixels::read_display(&mut bytes.as_slice(), n).unwrap();
                assert_eq!(aligned, raw);
                assert_eq!(raw.into_display(), expected.pixels);
                let ptr = aligned.as_slice().as_ptr();
                let colors = aligned.into_display();
                assert_eq!(ptr, colors.as_ptr().cast::<u8>());
                assert_eq!(colors, expected.pixels);
            }
        }
    }

    #[test]
    fn cache_shares_the_raster_and_keeps_straight_alpha() {
        let bytes = vec![92, 18, 30, 128, 100, 170, 54, 0];
        let ptr = bytes.as_ptr();
        let pixels = PagePixels::from(bytes);
        let cached = pixels.clone();
        assert_eq!(cached.as_slice().as_ptr(), ptr);
        let prepared = pixels.into_display();
        assert_eq!(prepared[1], Color32::TRANSPARENT);
        assert_eq!(cached.as_slice(), [92, 18, 30, 128, 100, 170, 54, 0]);
        let exported = cached.into_bytes();
        assert_eq!(exported.as_ptr(), ptr);

        let aligned = PagePixels::read_display(&mut exported.as_slice(), 2).unwrap();
        let shared = aligned.clone();
        assert_eq!(aligned.into_display(), prepared);
        assert_eq!(shared.as_slice(), exported);
    }
}
