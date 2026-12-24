use crate::{Screenshot, fit_screenshot};
use std::borrow::Cow;

/// Pixel rectangle measured from the top-left corner of a frame.
#[derive(Clone, Copy)]
pub struct Rect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Horizontal extent in pixels.
    pub width: u32,
    /// Vertical extent in pixels.
    pub height: u32,
}

/// The caller's masking decision for a captured frame.
pub struct Regions(Option<(Vec<Rect>, (u32, u32))>);
impl Regions {
    /// Black out these rectangles on a frame of the given (width, height).
    /// An empty list or invalid rectangle prevents capture when masking is enabled.
    pub fn mask(rects: impl Into<Vec<Rect>>, computed_for: (u32, u32)) -> Self {
        Self(Some((rects.into(), computed_for)))
    }
    /// Explicitly declare that nothing on screen needs hiding.
    pub fn none_needed() -> Self {
        Self(None)
    }
}

/// Mask and encode a tightly packed RGBA frame, dropping invalid or oversized images.
#[doc(hidden)]
pub fn encode_screenshot(
    rgba: &[u8],
    width: u32,
    height: u32,
    regions: &Regions,
    mask: bool,
) -> Option<Screenshot> {
    let len = width.checked_mul(height)?.checked_mul(4)?;
    if len == 0 || width.max(height) > 16384 || rgba.len() != len as usize {
        return None;
    }
    let pixels = if mask {
        masked(rgba, width, height, regions)?
    } else {
        Cow::Borrowed(rgba)
    };
    let (rgb, w, h) = scale(&pixels, width, height)?;
    let bytes = fit_screenshot(|step| encode_jpeg(&rgb, w, h, if step == 0 { 80 } else { 50 }))?;
    Some(Screenshot {
        bytes,
        content_type: "image/jpeg",
    })
}

fn masked<'a>(rgba: &'a [u8], width: u32, height: u32, regions: &Regions) -> Option<Cow<'a, [u8]>> {
    let Some((rects, size)) = &regions.0 else {
        return Some(Cow::Borrowed(rgba));
    };
    if *size != (width, height) || rects.is_empty() {
        return None;
    }
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(rgba.len()).ok()?;
    pixels.extend_from_slice(rgba);
    for r in rects {
        let right = r.x.checked_add(r.width)?;
        let bottom = r.y.checked_add(r.height)?;
        if r.width == 0 || r.height == 0 || right > width || bottom > height {
            return None;
        }
        for y in r.y..bottom {
            let start = ((y * width + r.x) * 4) as usize;
            let end = ((y * width + right) * 4) as usize;
            for pixel in pixels.get_mut(start..end)?.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    Some(Cow::Owned(pixels))
}

fn scale(rgba: &[u8], width: u32, height: u32) -> Option<(Vec<u8>, u32, u32)> {
    let longest = width.max(height);
    if longest <= 1280 {
        let rgb = rgba
            .chunks_exact(4)
            .flat_map(|p| p.iter().take(3).copied())
            .collect();
        return Some((rgb, width, height));
    }
    let side = |n: u32| ((n * 1280 + longest / 2) / longest).max(1);
    let (w, h) = (side(width), side(height));
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    // Partition the source into integer boxes so every pixel contributes once.
    for y in 0..h {
        let rows = y * height / h..(y + 1) * height / h;
        for x in 0..w {
            let left = x * width / w;
            let right = (x + 1) * width / w;
            let count = (right - left) * (rows.end - rows.start);
            let mut sums = [0u32; 3];
            for row in rows.clone() {
                let start = ((row * width + left) * 4) as usize;
                let end = ((row * width + right) * 4) as usize;
                for pixel in rgba.get(start..end)?.chunks_exact(4) {
                    for (sum, &channel) in sums.iter_mut().zip(pixel) {
                        *sum += u32::from(channel)
                    }
                }
            }
            rgb.extend(sums.map(|sum| (sum / count) as u8));
        }
    }
    Some((rgb, w, h))
}

fn encode_jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Option<Vec<u8>> {
    use jpeg_encoder::{ColorType, Encoder};
    let mut bytes = Vec::new();
    Encoder::new(&mut bytes, quality)
        .encode(
            rgb,
            width.try_into().ok()?,
            height.try_into().ok()?,
            ColorType::Rgb,
        )
        .ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    const BLOCK: Rect = Rect {
        x: 1,
        y: 1,
        width: 2,
        height: 2,
    };

    #[test]
    fn hides_text_field_and_image_only() {
        let mut frame = vec![255; 200 * 100 * 4];
        let mut expected = frame.clone();
        let mut rects = vec![];
        for (i, color) in [[255, 0, 0], [0, 0, 255], [0, 255, 0], [255, 255, 0]]
            .iter()
            .enumerate()
        {
            let x = 10 + i * 45;
            if i < 3 {
                rects.push(Rect {
                    x: x as u32,
                    y: 20,
                    width: 30,
                    height: 40,
                });
            }
            for y in 20..60 {
                for col in x..x + 30 {
                    let start = (y * 200 + col) * 4;
                    frame[start..start + 3].copy_from_slice(color);
                    if i < 3 {
                        expected[start..start + 3].fill(0)
                    } else {
                        expected[start..start + 3].copy_from_slice(color)
                    }
                }
            }
        }
        let regions = Regions::mask(rects, (200, 100));
        assert_eq!(
            masked(&frame, 200, 100, &regions).unwrap().as_ref(),
            expected
        );
    }
    #[test]
    fn bounded_jpeg() {
        let shot =
            encode_screenshot(&[255; 64], 4, 4, &Regions::mask([BLOCK], (4, 4)), true).unwrap();
        assert_eq!(shot.content_type, "image/jpeg");
        assert!(shot.bytes.starts_with(&[255, 216]) && shot.bytes.ends_with(&[255, 217]));
        assert!(shot.bytes.len() <= 307200);
    }
    fn capture(regions: Regions) -> Option<Screenshot> {
        encode_screenshot(&[255; 64], 4, 4, &regions, true)
    }
    #[test]
    fn stale_size() {
        assert!(capture(Regions::mask([BLOCK], (4, 5))).is_none());
    }
    #[test]
    fn outside() {
        assert!(capture(Regions::mask([Rect { x: 3, ..BLOCK }], (4, 4))).is_none());
    }
    #[test]
    fn empty_rect() {
        assert!(capture(Regions::mask([Rect { height: 0, ..BLOCK }], (4, 4))).is_none());
    }
    #[test]
    fn overflow() {
        assert!(
            capture(Regions::mask(
                [Rect {
                    y: u32::MAX,
                    ..BLOCK
                }],
                (4, 4)
            ))
            .is_none()
        );
    }
    #[test]
    fn missing_rects() {
        assert!(capture(Regions::mask([], (4, 4))).is_none());
    }
    #[test]
    fn explicit_safe() {
        assert!(capture(Regions::none_needed()).is_some());
    }
    #[test]
    fn disabled_ignores_regions() {
        let shot =
            encode_screenshot(&[255; 64], 4, 4, &Regions::mask([BLOCK], (1, 1)), false).unwrap();
        assert_eq!(shot.bytes, capture(Regions::none_needed()).unwrap().bytes);
    }
    #[test]
    fn wrong_length() {
        assert!(encode_screenshot(&[0; 3], 1, 1, &Regions::none_needed(), false).is_none());
    }
    #[test]
    fn zero_side() {
        assert!(encode_screenshot(&[], 0, 1, &Regions::none_needed(), false).is_none());
    }
    #[test]
    fn oversized() {
        assert!(
            encode_screenshot(
                &vec![0; 16385 * 4],
                16385,
                1,
                &Regions::none_needed(),
                false
            )
            .is_none()
        );
    }
    #[test]
    fn scales_after_blackout() {
        let regions = Regions::mask(
            [Rect {
                x: 0,
                y: 0,
                width: 1500,
                height: 1000,
            }],
            (3000, 1000),
        );
        let frame = vec![255; 3000 * 1000 * 4];
        let pixels = masked(&frame, 3000, 1000, &regions).unwrap();
        let (rgb, w, h) = scale(&pixels, 3000, 1000).unwrap();
        assert_eq!((w, h), (1280, 427));
        assert_eq!(rgb.len(), 1280 * 427 * 3);
        for row in rgb.chunks_exact(1280 * 3) {
            assert!(row[..640 * 3].iter().all(|&b| b == 0));
            assert!(row[640 * 3..].iter().all(|&b| b == 255));
        }
    }
    #[test]
    fn noisy_frame_retries_once() {
        let mut seed = 42u32;
        let rgb: Vec<_> = (0..800 * 800 * 3)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect();
        let mut sizes = vec![];
        let result = fit_screenshot(|step| {
            let bytes = encode_jpeg(&rgb, 800, 800, if step == 0 { 80 } else { 50 })?;
            sizes.push(bytes.len());
            Some(bytes)
        });
        assert_eq!(sizes.len(), 2);
        assert!(sizes[0] > 307200);
        assert_eq!(
            result.map(|b| b.len()),
            (sizes[1] <= 307200).then_some(sizes[1])
        );
    }
}
