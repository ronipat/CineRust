use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoFilterMode {
    Normal,
    Grayscale,
    Sepia,
    Invert,
    LumaOnlyY,
    ChromaOnlyCbCr,
    Sharpen,
}

impl VideoFilterMode {
    pub const ALL: [VideoFilterMode; 7] = [
        Self::Normal,
        Self::Grayscale,
        Self::Sepia,
        Self::Invert,
        Self::LumaOnlyY,
        Self::ChromaOnlyCbCr,
        Self::Sharpen,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Grayscale => "Grayscale",
            Self::Sepia => "Sepia Tone",
            Self::Invert => "Invert Negative",
            Self::LumaOnlyY => "Luma Plane (Y)",
            Self::ChromaOnlyCbCr => "Chroma Plane (CbCr)",
            Self::Sharpen => "Sharpen (3x3)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AspectRatioMode {
    AutoFit,
    Force16x9,
    Force4x3,
    Force21x9,
    Stretch,
}

impl AspectRatioMode {
    pub const ALL: [AspectRatioMode; 5] = [
        Self::AutoFit,
        Self::Force16x9,
        Self::Force4x3,
        Self::Force21x9,
        Self::Stretch,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AutoFit => "Auto (Native)",
            Self::Force16x9 => "16:9",
            Self::Force4x3 => "4:3",
            Self::Force21x9 => "21:9 Cinema",
            Self::Stretch => "Stretch Fill",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoFxConfig {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub gamma: f32,
    pub filter_mode: VideoFilterMode,
    pub mirror_horizontal: bool,
    pub flip_vertical: bool,
    pub aspect_mode: AspectRatioMode,
    pub zoom: f32,
}

impl Default for VideoFxConfig {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            filter_mode: VideoFilterMode::Normal,
            mirror_horizontal: false,
            flip_vertical: false,
            aspect_mode: AspectRatioMode::AutoFit,
            zoom: 1.0,
        }
    }
}

impl VideoFxConfig {
    pub fn is_identity_pixels(&self) -> bool {
        self.filter_mode == VideoFilterMode::Normal
            && self.brightness.abs() < 0.005
            && (self.contrast - 1.0).abs() < 0.005
            && (self.saturation - 1.0).abs() < 0.005
            && (self.gamma - 1.0).abs() < 0.005
            && !self.mirror_horizontal
            && !self.flip_vertical
    }
}

/// 64-bin normalized RGB + BT.709 Luminance (Y) histogram for Video Scopes.
#[derive(Debug, Clone)]
pub struct VideoHistogram {
    pub r_bins: [f32; 64],
    pub g_bins: [f32; 64],
    pub b_bins: [f32; 64],
    pub y_bins: [f32; 64],
}

impl Default for VideoHistogram {
    fn default() -> Self {
        Self {
            r_bins: [0.0; 64],
            g_bins: [0.0; 64],
            b_bins: [0.0; 64],
            y_bins: [0.0; 64],
        }
    }
}

/// Applies real-time Video FX to an RGBA buffer and computes its 64-bin RGB/Luma histogram.
pub fn process_frame_rgba(
    src_rgba: &[u8],
    width: u32,
    height: u32,
    cfg: &VideoFxConfig,
) -> (Vec<u8>, VideoHistogram) {
    let w = width as usize;
    let h = height as usize;
    let expected = w * h * 4;
    if src_rgba.len() < expected || w == 0 || h == 0 {
        return (src_rgba.to_vec(), VideoHistogram::default());
    }

    let mut out = if cfg.is_identity_pixels() {
        src_rgba[..expected].to_vec()
    } else {
        apply_pixel_fx(src_rgba, w, h, cfg)
    };

    if cfg.filter_mode == VideoFilterMode::Sharpen {
        out = apply_sharpen_3x3(&out, w, h);
    }

    let hist = compute_histogram(&out, w, h);
    (out, hist)
}

fn apply_pixel_fx(src: &[u8], w: usize, h: usize, cfg: &VideoFxConfig) -> Vec<u8> {
    let mut out = vec![255u8; w * h * 4];
    let inv_gamma = 1.0 / cfg.gamma.clamp(0.4, 2.5);
    let need_gamma = (inv_gamma - 1.0).abs() > 0.01;
    let need_sat = (cfg.saturation - 1.0).abs() > 0.01;
    let need_bc = cfg.brightness.abs() > 0.005 || (cfg.contrast - 1.0).abs() > 0.005;

    for y in 0..h {
        let sy = if cfg.flip_vertical { h - 1 - y } else { y };
        for x in 0..w {
            let sx = if cfg.mirror_horizontal { w - 1 - x } else { x };
            let si = (sy * w + sx) * 4;
            let di = (y * w + x) * 4;

            let mut r = src[si] as f32 / 255.0;
            let mut g = src[si + 1] as f32 / 255.0;
            let mut b = src[si + 2] as f32 / 255.0;

            if need_bc {
                r = (r - 0.5) * cfg.contrast + 0.5 + cfg.brightness;
                g = (g - 0.5) * cfg.contrast + 0.5 + cfg.brightness;
                b = (b - 0.5) * cfg.contrast + 0.5 + cfg.brightness;
            }
            r = r.clamp(0.0, 1.0);
            g = g.clamp(0.0, 1.0);
            b = b.clamp(0.0, 1.0);

            if need_gamma {
                r = r.powf(inv_gamma);
                g = g.powf(inv_gamma);
                b = b.powf(inv_gamma);
            }

            if need_sat {
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r = (luma + (r - luma) * cfg.saturation).clamp(0.0, 1.0);
                g = (luma + (g - luma) * cfg.saturation).clamp(0.0, 1.0);
                b = (luma + (b - luma) * cfg.saturation).clamp(0.0, 1.0);
            }

            match cfg.filter_mode {
                VideoFilterMode::Normal | VideoFilterMode::Sharpen => {}
                VideoFilterMode::Grayscale | VideoFilterMode::LumaOnlyY => {
                    let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);
                    r = luma;
                    g = luma;
                    b = luma;
                }
                VideoFilterMode::ChromaOnlyCbCr => {
                    // Display BT.709 Cb & Cr chroma components around 0.5 neutral reference
                    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    let cb = (b - luma) / 1.8556; // [-0.5..0.5]
                    let cr = (r - luma) / 1.5748; // [-0.5..0.5]
                    r = (0.5 + cr * 1.4).clamp(0.0, 1.0);
                    g = (0.5 - 0.344 * cb - 0.714 * cr).clamp(0.0, 1.0);
                    b = (0.5 + cb * 1.4).clamp(0.0, 1.0);
                }
                VideoFilterMode::Sepia => {
                    let sr = (0.393 * r + 0.769 * g + 0.189 * b).clamp(0.0, 1.0);
                    let sg = (0.349 * r + 0.686 * g + 0.168 * b).clamp(0.0, 1.0);
                    let sb = (0.272 * r + 0.534 * g + 0.131 * b).clamp(0.0, 1.0);
                    r = sr;
                    g = sg;
                    b = sb;
                }
                VideoFilterMode::Invert => {
                    r = 1.0 - r;
                    g = 1.0 - g;
                    b = 1.0 - b;
                }
            }

            out[di] = (r * 255.0).round() as u8;
            out[di + 1] = (g * 255.0).round() as u8;
            out[di + 2] = (b * 255.0).round() as u8;
            out[di + 3] = 255;
        }
    }

    out
}

fn apply_sharpen_3x3(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = src.to_vec();
    if w < 3 || h < 3 {
        return out;
    }
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let idx = (y * w + x) * 4;
            let top = ((y - 1) * w + x) * 4;
            let bot = ((y + 1) * w + x) * 4;
            let left = idx - 4;
            let right = idx + 4;
            for c in 0..3 {
                let center = src[idx + c] as i32 * 5;
                let neighbors =
                    src[top + c] as i32 + src[bot + c] as i32 + src[left + c] as i32 + src[right + c] as i32;
                out[idx + c] = (center - neighbors).clamp(0, 255) as u8;
            }
        }
    }
    out
}

pub fn compute_histogram(rgba: &[u8], w: usize, h: usize) -> VideoHistogram {
    let mut hist = VideoHistogram::default();
    let total_px = w * h;
    if total_px == 0 {
        return hist;
    }
    // Subsample large frames to ~16,000 pixels for instant scope updates
    let stride = (total_px / 16_000).max(1);
    let mut r_cnt = [0u32; 64];
    let mut g_cnt = [0u32; 64];
    let mut b_cnt = [0u32; 64];
    let mut y_cnt = [0u32; 64];

    let mut i = 0usize;
    while i < total_px {
        let p = i * 4;
        if p + 3 >= rgba.len() {
            break;
        }
        let r = rgba[p];
        let g = rgba[p + 1];
        let b = rgba[p + 2];
        let y = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32)
            .round()
            .clamp(0.0, 255.0) as u8;

        r_cnt[(r >> 2) as usize] += 1;
        g_cnt[(g >> 2) as usize] += 1;
        b_cnt[(b >> 2) as usize] += 1;
        y_cnt[(y >> 2) as usize] += 1;
        i += stride;
    }

    let max_val = r_cnt
        .iter()
        .chain(g_cnt.iter())
        .chain(b_cnt.iter())
        .chain(y_cnt.iter())
        .copied()
        .max()
        .unwrap_or(1)
        .max(1) as f32;

    for bin in 0..64 {
        hist.r_bins[bin] = r_cnt[bin] as f32 / max_val;
        hist.g_bins[bin] = g_cnt[bin] as f32 / max_val;
        hist.b_bins[bin] = b_cnt[bin] as f32 / max_val;
        hist.y_bins[bin] = y_cnt[bin] as f32 / max_val;
    }

    hist
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_video_fx_modes_and_histogram() {
        let src = vec![
            200, 40, 20, 255, // red-ish
            20, 220, 40, 255, // green-ish
            20, 40, 230, 255, // blue-ish
            250, 250, 250, 255, // white
        ];

        let cfg_luma = VideoFxConfig {
            filter_mode: VideoFilterMode::LumaOnlyY,
            ..Default::default()
        };
        let (out_luma, hist) = process_frame_rgba(&src, 2, 2, &cfg_luma);
        // Luma-only pixels must have R == G == B
        for px in out_luma.chunks_exact(4) {
            assert_eq!(px[0], px[1]);
            assert_eq!(px[1], px[2]);
            assert_eq!(px[3], 255);
        }
        assert!(hist.y_bins.iter().any(|&v| v > 0.0));

        let cfg_inv = VideoFxConfig {
            filter_mode: VideoFilterMode::Invert,
            ..Default::default()
        };
        let (out_inv, _) = process_frame_rgba(&src, 2, 2, &cfg_inv);
        assert_eq!(out_inv[0], 55);
        assert_eq!(out_inv[1], 215);
        assert_eq!(out_inv[2], 235);
    }
}
