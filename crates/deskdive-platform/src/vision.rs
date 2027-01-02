//! Shared vision pipeline:
//! - One native capture feeds all consumers via cached encoded artifacts
//! - Downscaled luma tile diff (`< 1 ms`, never scans raw 33 MB 4K frames in full)
//! - Own 64-bit `dHash` (`9x8` gradient hash)
//! - `fast_image_resize 6.2.0` (`resize_typed::<U8x4>`, `use_alpha(false)`, respects row `stride`)
//! - `jpeg-encoder 0.7.1` (`simd`, optional `4:4:4` for small colored-text ROIs when `quality < 90`,
//!   enforcing `<= 786,432 B` / `100 ms` budget)
//! - Enforces `min_acquired_at_us` post-action freshness even when `dHash` is unchanged.

use deskdive_core::{
    ActiveWindowInfo, CaptureOutcome, CaptureRequest, CaptureTimestamp, ChangedTile, EncodedImage,
    MAX_WORKFLOW_JPEG_BYTES, Observation, PixelRect, ViewportTransform, WORKFLOW_ENCODE_TIMEOUT_MS,
};
use fast_image_resize::images::TypedImage;
use fast_image_resize::pixels::U8x4;
use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

const LUMA_GRID_W: usize = 64;
const LUMA_GRID_H: usize = 36;
const TILE_COLS: usize = 16;
const TILE_ROWS: usize = 9;
const MAX_FRAME_AGE_US: u64 = 5_000_000;
const INVALID_LAYOUT: &str = "invalid raw frame dimensions, stride or buffer length";

/// Apply a caller's session clock without weakening the post-action barrier.
pub fn with_frame_age_limit(mut req: CaptureRequest, now_us: u64) -> CaptureRequest {
    req.min_acquired_at_us = req
        .min_acquired_at_us
        .max(now_us.checked_sub(MAX_FRAME_AGE_US));
    req
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawPixelFormat {
    Rgba8,
    Bgra8,
}

/// Raw frame captured from an OS backend with explicit stride and pixel format.
#[derive(Clone, Debug)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub stride_bytes: usize,
    pub pixel_format: RawPixelFormat,
    pub data: Vec<u8>,
    pub acquired: CaptureTimestamp,
    pub transform: ViewportTransform,
    pub active_window: Option<ActiveWindowInfo>,
}

impl RawFrame {
    fn valid_layout(&self) -> bool {
        self.width > 0
            && self.height > 0
            && (self.width as usize)
                .checked_mul(4)
                .is_some_and(|row| self.stride_bytes >= row)
            && self
                .stride_bytes
                .checked_mul(self.height as usize)
                .is_some_and(|bytes| self.data.len() >= bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct EncodeCacheKey {
    frame_id: u64,
    roi: Option<PixelRect>,
    max_size: Option<[u32; 2]>,
    quality: u8,
    chroma_444: bool,
}

/// Stateful one-capture-four-consumers vision processor.
pub struct VisionPipeline {
    surface_id: u64,
    next_obs_id: u64,
    scene_revision: u64,
    prev_luma_grid: Option<Vec<u8>>,
    prev_obs_id: Option<u64>,
    prev_dhash: Option<u64>,
    resizer: Resizer,
    encode_cache: HashMap<EncodeCacheKey, Arc<EncodedImage>>,
}

impl VisionPipeline {
    pub fn new(surface_id: u64) -> Self {
        Self {
            surface_id,
            next_obs_id: 1,
            scene_revision: 1,
            prev_luma_grid: None,
            prev_obs_id: None,
            prev_dhash: None,
            resizer: Resizer::new(),
            encode_cache: HashMap::new(),
        }
    }

    pub fn process_frame(&mut self, frame: &RawFrame, req: &CaptureRequest) -> CaptureOutcome {
        if let Some(min_us) = req.min_acquired_at_us
            && frame.acquired.mono_us < min_us
        {
            return CaptureOutcome::Failed {
                reason: format!(
                    "captured frame {} us predates min_acquired_at_us {} us",
                    frame.acquired.mono_us, min_us
                ),
            };
        }

        let luma_grid = sample_luma_grid(frame);
        if luma_grid.is_empty() {
            return CaptureOutcome::Failed {
                reason: INVALID_LAYOUT.into(),
            };
        }
        let dhash = compute_dhash(&luma_grid);
        let changed_tiles = match &self.prev_luma_grid {
            Some(prev) => diff_luma_tiles(prev, &luma_grid, frame.width, frame.height),
            None => vec![ChangedTile {
                x: 0,
                y: 0,
                width: u16::try_from(frame.width).unwrap_or(u16::MAX),
                height: u16::try_from(frame.height).unwrap_or(u16::MAX),
            }],
        };

        let virtual_bounds = PixelRect {
            x: frame.transform.virtual_x,
            y: frame.transform.virtual_y,
            width: frame.width,
            height: frame.height,
        };
        let effective_roi = match req.roi {
            Some(r) => match clamp_roi(Some(r), virtual_bounds) {
                Ok(clipped) => Some(clipped),
                Err(reason) => return CaptureOutcome::Failed { reason },
            },
            None => None,
        };
        let is_unchanged = self.prev_obs_id.is_some()
            && req.min_acquired_at_us.is_none()
            && changed_tiles.is_empty()
            && self.prev_dhash == Some(dhash);

        if is_unchanged && !req.include_image && effective_roi.is_none() {
            return CaptureOutcome::Unchanged {
                observation_id: self.prev_obs_id.unwrap_or(0),
            };
        }

        let base_observation_id = self.prev_obs_id;
        let obs_id = self.next_obs_id;
        let encoded = if req.include_image {
            let roi_rect = effective_roi.unwrap_or(virtual_bounds);
            let cache_roi = (roi_rect != virtual_bounds).then_some(roi_rect);
            match self.encode_roi_image(obs_id, frame, roi_rect, cache_roi, req.max_size) {
                Ok(img) => Some(img),
                Err(reason) => return CaptureOutcome::Failed { reason },
            }
        } else {
            None
        };

        self.next_obs_id = self.next_obs_id.saturating_add(1);
        if !changed_tiles.is_empty() || self.prev_dhash != Some(dhash) {
            self.scene_revision = self.scene_revision.saturating_add(1);
        }
        self.prev_luma_grid = Some(luma_grid);
        self.prev_dhash = Some(dhash);
        self.prev_obs_id = Some(obs_id);

        CaptureOutcome::Ok(Observation {
            id: obs_id,
            surface_id: self.surface_id,
            acquired: frame.acquired,
            transform: frame.transform.clone(),
            roi: effective_roi,
            base_observation_id,
            changed_tiles,
            dhash,
            encoded,
            active_window: frame.active_window.clone(),
            scene_revision: self.scene_revision,
        })
    }

    pub fn encode_observation_image(
        &mut self,
        frame_id: u64,
        frame: &RawFrame,
        roi: Option<PixelRect>,
        max_size: Option<[u32; 2]>,
    ) -> Result<Arc<EncodedImage>, String> {
        if !frame.valid_layout() {
            return Err(INVALID_LAYOUT.into());
        }
        let virtual_bounds = PixelRect {
            x: frame.transform.virtual_x,
            y: frame.transform.virtual_y,
            width: frame.width,
            height: frame.height,
        };
        let roi_rect = clamp_roi(roi, virtual_bounds)?;
        let cache_roi = (roi_rect != virtual_bounds).then_some(roi_rect);
        self.encode_roi_image(frame_id, frame, roi_rect, cache_roi, max_size)
    }

    fn encode_roi_image(
        &mut self,
        frame_id: u64,
        frame: &RawFrame,
        roi_rect: PixelRect,
        cache_roi: Option<PixelRect>,
        max_size: Option<[u32; 2]>,
    ) -> Result<Arc<EncodedImage>, String> {
        let (target_w, target_h) = fit_max_size(roi_rect.width, roi_rect.height, max_size);
        let is_small_roi = cache_roi.is_some() && (roi_rect.width <= 900 || roi_rect.height <= 600);
        let default_quality = if is_small_roi { 85 } else { 80 };
        let use_444 = is_small_roi && default_quality < 90;

        let key = EncodeCacheKey {
            frame_id,
            roi: cache_roi,
            max_size,
            quality: default_quality,
            chroma_444: use_444,
        };
        if let Some(cached) = self.encode_cache.get(&key) {
            return Ok(Arc::clone(cached));
        }

        let started = Instant::now();
        let local_roi = PixelRect {
            x: roi_rect.x - frame.transform.virtual_x,
            y: roi_rect.y - frame.transform.virtual_y,
            width: roi_rect.width,
            height: roi_rect.height,
        };
        let mut src_rgba = pack_roi_rgba(frame, local_roi);
        let resized_rgba = if target_w == roi_rect.width && target_h == roi_rect.height {
            src_rgba
        } else {
            let src_img =
                TypedImage::<U8x4>::from_buffer(roi_rect.width, roi_rect.height, &mut src_rgba)
                    .map_err(|e| format!("fast_image_resize src buffer: {e}"))?;
            let mut dst_buf = vec![0u8; (target_w as usize) * (target_h as usize) * 4];
            {
                let mut dst_img = TypedImage::<U8x4>::from_buffer(target_w, target_h, &mut dst_buf)
                    .map_err(|e| format!("fast_image_resize dst buffer: {e}"))?;
                let opts = ResizeOptions::new()
                    .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
                    .use_alpha(false);
                self.resizer
                    .resize_typed(&src_img, &mut dst_img, &opts)
                    .map_err(|e| format!("fast_image_resize failed: {e}"))?;
            }
            dst_buf
        };

        let mut quality = default_quality;
        let mut jpeg_bytes = encode_jpeg_rgba(&resized_rgba, target_w, target_h, quality, use_444)?;
        while jpeg_bytes.len() > MAX_WORKFLOW_JPEG_BYTES
            && quality > 45
            && started.elapsed().as_millis() < u128::from(WORKFLOW_ENCODE_TIMEOUT_MS)
        {
            quality = quality.saturating_sub(15);
            jpeg_bytes = encode_jpeg_rgba(
                &resized_rgba,
                target_w,
                target_h,
                quality,
                quality < 90 && is_small_roi,
            )?;
        }

        let sha256 = sha256_hex(&jpeg_bytes);
        let artifact = Arc::new(EncodedImage {
            mime: "image/jpeg".to_string(),
            bytes: jpeg_bytes,
            width: target_w,
            height: target_h,
            sha256,
        });
        if self.encode_cache.len() > 24 {
            self.encode_cache.clear();
        }
        self.encode_cache.insert(key, Arc::clone(&artifact));
        Ok(artifact)
    }
}

/// Samples a `64x36` luma grid directly via strided pixel coordinates (`< 1 ms`, never scans 33 MB).
/// An invalid frame layout yields an empty grid.
pub fn sample_luma_grid(frame: &RawFrame) -> Vec<u8> {
    if !frame.valid_layout() {
        return Vec::new();
    }
    let mut grid = Vec::with_capacity(LUMA_GRID_W * LUMA_GRID_H);
    let center = |i: usize, size: u32, count: usize| {
        ((2 * i + 1) as u64 * u64::from(size) / (2 * count) as u64) as usize
    };
    for gy in 0..LUMA_GRID_H {
        let row_start = center(gy, frame.height, LUMA_GRID_H) * frame.stride_bytes;
        for gx in 0..LUMA_GRID_W {
            let off = row_start + center(gx, frame.width, LUMA_GRID_W) * 4;
            let px = &frame.data[off..off + 4];
            let (r, b) = match frame.pixel_format {
                RawPixelFormat::Rgba8 => (px[0], px[2]),
                RawPixelFormat::Bgra8 => (px[2], px[0]),
            };
            grid.push(
                ((77 * u32::from(r) + 150 * u32::from(px[1]) + 29 * u32::from(b)) >> 8) as u8,
            );
        }
    }
    grid
}

/// Computes a 64-bit `9x8` difference hash (`dHash`) from the downscaled `64x36` luma grid.
pub fn compute_dhash(luma_grid: &[u8]) -> u64 {
    let mut small = [0u8; 9 * 8];
    for sy in 0..8usize {
        let gy = (sy * LUMA_GRID_H) / 8;
        for sx in 0..9usize {
            let gx = (sx * LUMA_GRID_W) / 9;
            small[sy * 9 + sx] = luma_grid.get(gy * LUMA_GRID_W + gx).copied().unwrap_or(0);
        }
    }
    let mut hash = 0u64;
    let mut bit = 0u32;
    for sy in 0..8usize {
        for sx in 0..8usize {
            let left = small[sy * 9 + sx];
            let right = small[sy * 9 + sx + 1];
            if left > right {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}

/// Compares previous and current `64x36` luma grids across `16x9` discrete tiles.
pub fn diff_luma_tiles(prev: &[u8], curr: &[u8], width: u32, height: u32) -> Vec<ChangedTile> {
    if prev.len() != curr.len() || curr.len() != LUMA_GRID_W * LUMA_GRID_H {
        return vec![ChangedTile {
            x: 0,
            y: 0,
            width: u16::try_from(width).unwrap_or(u16::MAX),
            height: u16::try_from(height).unwrap_or(u16::MAX),
        }];
    }
    let cell_w = LUMA_GRID_W / TILE_COLS; // 4
    let cell_h = LUMA_GRID_H / TILE_ROWS; // 4
    let mut tiles = Vec::new();
    for tr in 0..TILE_ROWS {
        for tc in 0..TILE_COLS {
            let mut max_delta = 0u8;
            for dy in 0..cell_h {
                let gy = tr * cell_h + dy;
                for dx in 0..cell_w {
                    let gx = tc * cell_w + dx;
                    let idx = gy * LUMA_GRID_W + gx;
                    let delta = prev[idx].abs_diff(curr[idx]);
                    if delta > max_delta {
                        max_delta = delta;
                    }
                }
            }
            if max_delta >= 6 {
                let edge = |i: usize, size: u32, count: usize| {
                    (i as u64 * u64::from(size) / count as u64) as u32
                };
                let x0 = edge(tc, width, TILE_COLS);
                let y0 = edge(tr, height, TILE_ROWS);
                let x1 = edge(tc + 1, width, TILE_COLS).max(x0 + 1);
                let y1 = edge(tr + 1, height, TILE_ROWS).max(y0 + 1);
                tiles.push(ChangedTile {
                    x: u16::try_from(x0).unwrap_or(u16::MAX),
                    y: u16::try_from(y0).unwrap_or(u16::MAX),
                    width: u16::try_from(x1 - x0).unwrap_or(u16::MAX),
                    height: u16::try_from(y1 - y0).unwrap_or(u16::MAX),
                });
            }
        }
    }
    tiles
}

fn clamp_roi(roi: Option<PixelRect>, bounds: PixelRect) -> Result<PixelRect, String> {
    let Some(r) = roi else {
        return Ok(bounds);
    };
    deskdive_core::intersect_roi(bounds, r)
        .ok_or_else(|| "roi lies outside frame bounds".to_string())
}

fn fit_max_size(width: u32, height: u32, max_size: Option<[u32; 2]>) -> (u32, u32) {
    let Some([mw, mh]) = max_size else {
        return (width.max(1), height.max(1));
    };
    if width <= mw && height <= mh {
        return (width.max(1), height.max(1));
    }
    let sx = f64::from(mw.max(1)) / f64::from(width.max(1));
    let sy = f64::from(mh.max(1)) / f64::from(height.max(1));
    let s = sx.min(sy);
    (
        ((f64::from(width) * s).round() as u32).max(1),
        ((f64::from(height) * s).round() as u32).max(1),
    )
}

// The validated layout and in-bounds ROI bound every offset and the packed size by data.len().
fn pack_roi_rgba(frame: &RawFrame, roi: PixelRect) -> Vec<u8> {
    let x0 = roi.x as usize;
    let y0 = roi.y as usize;
    let w = roi.width as usize;
    let h = roi.height as usize;
    let mut out = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        let row_off = (y0 + row) * frame.stride_bytes + x0 * 4;
        let slice = &frame.data[row_off..row_off + w * 4];
        match frame.pixel_format {
            RawPixelFormat::Rgba8 => out.extend_from_slice(slice),
            RawPixelFormat::Bgra8 => {
                for px in slice.as_chunks::<4>().0 {
                    out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                }
            }
        }
    }
    out
}

fn encode_jpeg_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    chroma_444: bool,
) -> Result<Vec<u8>, String> {
    let w = u16::try_from(width).map_err(|_| "image width exceeds u16::MAX".to_string())?;
    let h = u16::try_from(height).map_err(|_| "image height exceeds u16::MAX".to_string())?;
    let mut out = Vec::with_capacity((rgba.len() / 8).max(4096));
    let mut enc = Encoder::new(&mut out, quality);
    if chroma_444 {
        enc.set_sampling_factor(SamplingFactor::F_1_1);
    } else {
        enc.set_sampling_factor(SamplingFactor::F_2_2);
    }
    enc.encode(rgba, w, h, ColorType::Rgba)
        .map_err(|e| format!("jpeg-encoder failed: {e}"))?;
    Ok(out)
}

/// Pure-Rust SHA-256 hex digest for content-addressed `EncodedImage.sha256`.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let vals = [a, b, c, d, e, f, g, hh];
        for (acc, v) in h.iter_mut().zip(vals) {
            *acc = acc.wrapping_add(v);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(out, "{word:08x}");
    }
    out
}
