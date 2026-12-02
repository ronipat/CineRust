use anyhow::Result;
use gpui::{
    div, hsla, point, prelude::*, px, rgb, rgba, svg, AnyView, App, AssetSource, BoxShadow,
    Context, Div, FontWeight, Hsla, Render, RenderImage, Rgba, SharedString, Svg, Window,
};
use image::{Frame, ImageBuffer, Rgba as ImageRgba};
use smallvec::smallvec;
use std::borrow::Cow;
use std::sync::Arc;

pub const APP_ICON_PNG_BYTES: &[u8] = include_bytes!("../assets/app_icon.png");
pub const APP_ICON_ICO_BYTES: &[u8] = include_bytes!("../assets/app_icon.ico");

pub const FONT_UI: &str = "Segoe UI";
pub const FONT_MONO: &str = "Consolas";

// ---------------------------------------------------------------------------
// 9Router Refined Design System Tokens (GPUI DirectX 11)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct RouterTheme {
    pub dark_mode: bool,
    pub bg: Rgba,
    pub bg_alt: Rgba,
    pub surface: Rgba,
    pub card: Rgba,
    pub surface_2: Rgba,
    pub surface_hover: Rgba,
    pub border: Rgba,
    pub border_subtle: Rgba,
    pub specular: Rgba,
    pub text_main: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub brand: Rgba,
    pub brand_hover: Rgba,
    pub brand_soft: Rgba,
    pub brand_tint: Rgba,
    pub brand_glow: Rgba,
    pub success: Rgba,
    pub info: Rgba,
    pub warning: Rgba,
    pub danger: Rgba,
    pub stage_bg: Rgba,
    pub backdrop: Rgba,
}

impl RouterTheme {
    pub fn from_mode(dark_mode: bool) -> Self {
        if dark_mode {
            Self {
                dark_mode: true,
                bg: rgb(0x151517),
                bg_alt: rgb(0x1B1B1E),
                surface: rgb(0x1E1E22),
                card: rgb(0x232328),
                surface_2: rgb(0x2A2A30),
                surface_hover: rgb(0x34343C),
                border: rgb(0x32323A),
                border_subtle: rgb(0x26262C),
                specular: rgba(0xFFFFFF12),
                text_main: rgb(0xF3F4F6),
                text_secondary: rgb(0xC5C8D0),
                text_muted: rgb(0x8E93A0),
                brand: rgb(0xE56A4A),
                brand_hover: rgb(0xD05536),
                brand_soft: rgb(0xEE8D6A),
                brand_tint: rgba(0xE56A4A24),
                brand_glow: rgba(0xE56A4A56),
                success: rgb(0x22C55E),
                info: rgb(0x3B82F6),
                warning: rgb(0xF59E0B),
                danger: rgb(0xEF4444),
                stage_bg: rgb(0x0A0A0C),
                backdrop: rgba(0x00000088),
            }
        } else {
            Self {
                dark_mode: false,
                bg: rgb(0xFAF8F5),
                bg_alt: rgb(0xF4F1EC),
                surface: rgb(0xFFFFFF),
                card: rgb(0xFFFFFF),
                surface_2: rgb(0xF2EFEA),
                surface_hover: rgb(0xE9E5DF),
                border: rgb(0xE5E2DC),
                border_subtle: rgb(0xEEEBE6),
                specular: rgba(0xFFFFFFD2),
                text_main: rgb(0x111113),
                text_secondary: rgb(0x3F3F46),
                text_muted: rgb(0x71717A),
                brand: rgb(0xE56A4A),
                brand_hover: rgb(0xD05536),
                brand_soft: rgb(0xEE8D6A),
                brand_tint: rgba(0xE56A4A1C),
                brand_glow: rgba(0xE56A4A48),
                success: rgb(0x16A34A),
                info: rgb(0x2563EB),
                warning: rgb(0xD97706),
                danger: rgb(0xDC2626),
                stage_bg: rgb(0x0B0B0D),
                backdrop: rgba(0x11111358),
            }
        }
    }

    /// Frosted floating transport capsule palette matching the active theme in fullscreen.
    pub fn fullscreen_glass(dark_mode: bool) -> Self {
        let mut t = Self::from_mode(dark_mode);
        if dark_mode {
            t.surface = rgba(0x16161AE8);
            t.card = rgba(0x1E1E24F4);
            t.surface_2 = rgba(0xFFFFFF16);
            t.surface_hover = rgba(0xFFFFFF24);
            t.border = rgba(0xFFFFFF24);
            t.border_subtle = rgba(0xFFFFFF16);
            t.specular = rgba(0xFFFFFF26);
        } else {
            t.surface = rgba(0xFCFAF7EE);
            t.card = rgba(0xFFFFFFF8);
            t.surface_2 = rgba(0xEEEBE6E2);
            t.surface_hover = rgba(0xE4E0D9F0);
            t.border = rgba(0xD8D4CCEB);
            t.border_subtle = rgba(0xE5E2DCDC);
            t.specular = rgba(0xFFFFFFEB);
        }
        t
    }

    /// Win32 COLORREF (0x00BBGGRR) matching top chrome surface seamlessly.
    pub fn dwm_caption_colorref(&self) -> u32 {
        to_colorref(self.surface)
    }

    pub fn dwm_text_colorref(&self) -> u32 {
        to_colorref(self.text_main)
    }

    pub fn dwm_border_colorref(&self) -> u32 {
        to_colorref(self.border)
    }

    pub fn elevated_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if self.dark_mode { 0.45 } else { 0.12 }),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(24.0),
            spread_radius: px(0.0),
        }]
    }

    pub fn menu_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if self.dark_mode { 0.50 } else { 0.14 }),
            offset: point(px(0.0), px(10.0)),
            blur_radius: px(26.0),
            spread_radius: px(0.0),
        }]
    }

    pub fn coral_glow_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: Hsla::from(self.brand_glow),
            offset: point(px(0.0), px(4.0)),
            blur_radius: px(14.0),
            spread_radius: px(0.0),
        }]
    }
}

pub fn with_alpha(c: Rgba, alpha: f32) -> Rgba {
    Rgba {
        r: c.r,
        g: c.g,
        b: c.b,
        a: alpha.clamp(0.0, 1.0),
    }
}

fn to_colorref(c: Rgba) -> u32 {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    r | (g << 8) | (b << 16)
}

// ---------------------------------------------------------------------------
// Embedded Vector SVG Icon AssetSource (GPU-Rasterized Monochrome Masks)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VectorIcon {
    Play,
    Pause,
    Stop,
    SkipBack,
    SkipForward,
    PrevTrack,
    NextTrack,
    VolumeHigh,
    VolumeLow,
    VolumeMute,
    Camera,
    Subtitles,
    Playlist,
    FullscreenEnter,
    FullscreenExit,
    Sun,
    Moon,
    Info,
    Keyboard,
    FolderOpen,
    Sparkles,
    Close,
    Cast,
    ChevronRight,
    ChevronDown,
    Check,
}

impl VectorIcon {
    pub fn asset_path(self) -> &'static str {
        match self {
            Self::Play => "icons/play.svg",
            Self::Pause => "icons/pause.svg",
            Self::Stop => "icons/stop.svg",
            Self::SkipBack => "icons/skip_back.svg",
            Self::SkipForward => "icons/skip_forward.svg",
            Self::PrevTrack => "icons/prev_track.svg",
            Self::NextTrack => "icons/next_track.svg",
            Self::VolumeHigh => "icons/volume_high.svg",
            Self::VolumeLow => "icons/volume_low.svg",
            Self::VolumeMute => "icons/volume_mute.svg",
            Self::Camera => "icons/camera.svg",
            Self::Subtitles => "icons/subtitles.svg",
            Self::Playlist => "icons/playlist.svg",
            Self::FullscreenEnter => "icons/fullscreen_enter.svg",
            Self::FullscreenExit => "icons/fullscreen_exit.svg",
            Self::Sun => "icons/sun.svg",
            Self::Moon => "icons/moon.svg",
            Self::Info => "icons/info.svg",
            Self::Keyboard => "icons/keyboard.svg",
            Self::FolderOpen => "icons/folder_open.svg",
            Self::Sparkles => "icons/sparkles.svg",
            Self::Close => "icons/close.svg",
            Self::Cast => "icons/cast.svg",
            Self::ChevronRight => "icons/chevron_right.svg",
            Self::ChevronDown => "icons/chevron_down.svg",
            Self::Check => "icons/check.svg",
        }
    }

    pub const ALL: &'static [Self] = &[
        Self::Play,
        Self::Pause,
        Self::Stop,
        Self::SkipBack,
        Self::SkipForward,
        Self::PrevTrack,
        Self::NextTrack,
        Self::VolumeHigh,
        Self::VolumeLow,
        Self::VolumeMute,
        Self::Camera,
        Self::Subtitles,
        Self::Playlist,
        Self::FullscreenEnter,
        Self::FullscreenExit,
        Self::Sun,
        Self::Moon,
        Self::Info,
        Self::Keyboard,
        Self::FolderOpen,
        Self::Sparkles,
        Self::Close,
        Self::Cast,
        Self::ChevronRight,
        Self::ChevronDown,
        Self::Check,
    ];
}

pub struct CineRustAssets;

impl CineRustAssets {
    fn svg_source(path: &str) -> Option<&'static [u8]> {
        let s: &'static str = match path {
            "icons/play.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="#000"><path d="M6.5 4.8c0-.9.98-1.45 1.75-.98l11.2 6.8c.74.45.74 1.52 0 1.97l-11.2 6.8c-.77.47-1.75-.08-1.75-.98V4.8z"/></svg>"##,
            "icons/pause.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="#000"><rect x="5.5" y="4.5" width="4.6" height="15" rx="1.4"/><rect x="13.9" y="4.5" width="4.6" height="15" rx="1.4"/></svg>"##,
            "icons/stop.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="#000"><rect x="5.5" y="5.5" width="13" height="13" rx="2.2"/></svg>"##,
            "icons/skip_back.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="11 17 6 12 11 7"/><polyline points="18 17 13 12 18 7"/></svg>"##,
            "icons/skip_forward.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="13 17 18 12 13 7"/><polyline points="6 17 11 12 6 7"/></svg>"##,
            "icons/prev_track.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="#000"><rect x="4.5" y="5" width="2.8" height="14" rx="1"/><path d="M19 5.8v12.4c0 .8-.88 1.28-1.56.85L9.2 12.85c-.62-.4-.62-1.3 0-1.7l8.24-6.2c.68-.43 1.56.05 1.56.85z"/></svg>"##,
            "icons/next_track.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="#000"><rect x="16.7" y="5" width="2.8" height="14" rx="1"/><path d="M5 5.8v12.4c0 .8.88 1.28 1.56.85l8.24-6.2c.62-.4.62-1.3 0-1.7L6.56 4.95C5.88 4.52 5 5 5 5.8z"/></svg>"##,
            "icons/volume_high.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" fill="#000"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>"##,
            "icons/volume_low.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" fill="#000"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/></svg>"##,
            "icons/volume_mute.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" fill="#000"/><line x1="22" y1="9" x2="16" y2="15"/><line x1="16" y1="9" x2="22" y2="15"/></svg>"##,
            "icons/camera.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z"/><circle cx="12" cy="13" r="4"/></svg>"##,
            "icons/subtitles.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="4" width="20" height="16" rx="2.5"/><line x1="6" y1="13" x2="13" y2="13"/><line x1="16" y1="13" x2="18" y2="13"/><line x1="6" y1="16.5" x2="10" y2="16.5"/><line x1="13" y1="16.5" x2="18" y2="16.5"/></svg>"##,
            "icons/playlist.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><line x1="3" y1="6" x2="21" y2="6"/><line x1="3" y1="12" x2="17" y2="12"/><line x1="3" y1="18" x2="12" y2="18"/><polygon points="16 14.5 21.5 17.8 16 21" fill="#000" stroke="none"/></svg>"##,
            "icons/fullscreen_enter.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 9 4 4 9 4"/><polyline points="15 4 20 4 20 9"/><polyline points="20 15 20 20 15 20"/><polyline points="9 20 4 20 4 15"/></svg>"##,
            "icons/fullscreen_exit.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><polyline points="9 4 9 9 4 9"/><polyline points="20 9 15 9 15 4"/><polyline points="15 20 15 15 20 15"/><polyline points="4 15 9 15 9 20"/></svg>"##,
            "icons/sun.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4.5"/><line x1="12" y1="2" x2="12" y2="4.5"/><line x1="12" y1="19.5" x2="12" y2="22"/><line x1="4.93" y1="4.93" x2="6.7" y2="6.7"/><line x1="17.3" y1="17.3" x2="19.07" y2="19.07"/><line x1="2" y1="12" x2="4.5" y2="12"/><line x1="19.5" y1="12" x2="22" y2="12"/><line x1="4.93" y1="19.07" x2="6.7" y2="17.3"/><line x1="17.3" y1="6.7" x2="19.07" y2="4.93"/></svg>"##,
            "icons/moon.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>"##,
            "icons/info.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9.5"/><line x1="12" y1="16" x2="12" y2="11.5"/><circle cx="12" cy="8" r="1.1" fill="#000" stroke="none"/></svg>"##,
            "icons/keyboard.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="5" width="20" height="14" rx="2.5"/><line x1="6" y1="9.5" x2="6.01" y2="9.5"/><line x1="10" y1="9.5" x2="10.01" y2="9.5"/><line x1="14" y1="9.5" x2="14.01" y2="9.5"/><line x1="18" y1="9.5" x2="18.01" y2="9.5"/><line x1="7" y1="15" x2="17" y2="15"/></svg>"##,
            "icons/folder_open.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>"##,
            "icons/sparkles.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l2.4 6.6L21 12l-6.6 2.4L12 21l-2.4-6.6L3 12l6.6-2.4L12 3z"/></svg>"##,
            "icons/close.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>"##,
            "icons/cast.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M2 8V6a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-6"/><path d="M2 12a9 9 0 0 1 8 8"/><path d="M2 16a5 5 0 0 1 4 4"/><circle cx="2.5" cy="19.5" r="1.2" fill="#000" stroke="none"/></svg>"##,
            "icons/chevron_right.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="9 18 15 12 9 6"/></svg>"##,
            "icons/chevron_down.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="6 9 12 15 18 9"/></svg>"##,
            "icons/check.svg" => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>"##,
            _ => return None,
        };
        Some(s.as_bytes())
    }
}

impl AssetSource for CineRustAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "images/app_icon.png" {
            return Ok(Some(Cow::Borrowed(APP_ICON_PNG_BYTES)));
        }
        Ok(Self::svg_source(path).map(Cow::Borrowed))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> = VectorIcon::ALL
            .iter()
            .map(|i| SharedString::from(i.asset_path()))
            .collect();
        out.push(SharedString::from("images/app_icon.png"));
        Ok(out)
    }
}

pub fn icon_svg(icon: VectorIcon, size_px: f32, color: Rgba) -> Svg {
    svg()
        .path(icon.asset_path())
        .size(px(size_px))
        .flex_none()
        .text_color(color)
}

// ---------------------------------------------------------------------------
// Fast RGBA -> BGRA RenderImage Builders (DirectX 11 B8G8R8A8_UNORM)
// ---------------------------------------------------------------------------

/// Converts an opaque RGBA8 video frame buffer into a GPUI BGRA8 `RenderImage`.
pub fn rgba_frame_to_render_image(width: u32, height: u32, rgba_src: &[u8]) -> Option<Arc<RenderImage>> {
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if rgba_src.len() < expected || width == 0 || height == 0 {
        return None;
    }
    let mut bgra = vec![0u8; expected];
    for (src, dst) in rgba_src[..expected]
        .chunks_exact(4)
        .zip(bgra.chunks_exact_mut(4))
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    let buf: ImageBuffer<ImageRgba<u8>, Vec<u8>> = ImageBuffer::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(buf)])))
}

/// Decodes the embedded PNG app icon into a BGRA8 `RenderImage` for the welcome emblem.
pub fn make_app_icon_render_image() -> Option<Arc<RenderImage>> {
    let decoded = image::load_from_memory(APP_ICON_PNG_BYTES).ok()?;
    let resized = decoded
        .resize_exact(128, 128, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (w, h) = resized.dimensions();
    let mut raw = resized.into_raw();
    for px_bytes in raw.chunks_exact_mut(4) {
        px_bytes.swap(0, 2);
    }
    let buf: ImageBuffer<ImageRgba<u8>, Vec<u8>> = ImageBuffer::from_raw(w, h, raw)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(buf)])))
}

// ---------------------------------------------------------------------------
// Reusable 9Router GPUI Components
// ---------------------------------------------------------------------------

pub struct RouterTooltip {
    text: SharedString,
    theme: RouterTheme,
}

impl Render for RouterTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        div()
            .px(px(9.0))
            .py(px(5.0))
            .rounded(px(7.0))
            .bg(t.card)
            .border_1()
            .border_color(t.border)
            .shadow(t.menu_shadow())
            .font_family(FONT_UI)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_main)
            .max_w(px(340.0))
            .child(self.text.clone())
    }
}

pub fn make_tooltip(
    text: impl Into<SharedString>,
    theme: RouterTheme,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| {
        let text = text.clone();
        cx.new(|_| RouterTooltip { text, theme }).into()
    }
}

pub fn status_pill(text: impl Into<SharedString>, accent: Rgba) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .bg(with_alpha(accent, 0.14))
        .border_1()
        .border_color(with_alpha(accent, 0.45))
        .font_family(FONT_UI)
        .text_size(px(9.5))
        .font_weight(FontWeight::BOLD)
        .text_color(accent)
        .child(text.into())
}

pub fn kbd_badge(text: impl Into<SharedString>, width_px: f32, t: &RouterTheme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(width_px))
        .h(px(21.0))
        .px(px(6.0))
        .rounded(px(5.0))
        .bg(t.surface_2)
        .border_1()
        .border_color(t.border)
        .font_family(FONT_MONO)
        .text_size(px(10.0))
        .font_weight(FontWeight::BOLD)
        .text_color(t.text_main)
        .child(text.into())
}

pub fn hairline_v(height_px: f32, color: Rgba) -> Div {
    div()
        .flex_none()
        .w(px(1.0))
        .h(px(height_px))
        .mx(px(3.0))
        .bg(color)
}

pub fn hairline_h(color: Rgba) -> Div {
    div().w_full().h(px(1.0)).bg(color)
}

pub fn router_card(t: &RouterTheme) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .p(px(10.0))
        .rounded(px(8.0))
        .bg(t.bg_alt)
        .border_1()
        .border_color(t.border_subtle)
}

pub fn metric_summary_card(
    label: &str,
    value: &str,
    sub: &str,
    accent: Rgba,
    t: &RouterTheme,
) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(8.0))
        .rounded(px(8.0))
        .bg(t.bg_alt)
        .border_1()
        .border_color(t.border_subtle)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(div().size(px(5.5)).rounded_full().bg(accent))
                .child(
                    div()
                        .font_family(FONT_UI)
                        .text_size(px(9.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(t.text_muted)
                        .truncate()
                        .child(label.to_string()),
                ),
        )
        .child(
            div()
                .font_family(FONT_UI)
                .text_size(px(12.5))
                .font_weight(FontWeight::BOLD)
                .text_color(t.text_main)
                .truncate()
                .child(value.to_string()),
        )
        .child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(9.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_muted)
                .truncate()
                .child(sub.to_string()),
        )
}

pub fn section_heading(title: &str, count: usize, accent: Rgba, t: &RouterTheme) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(6.0))
        .mb(px(4.0))
        .child(div().size(px(6.0)).rounded_full().bg(accent))
        .child(
            div()
                .font_family(FONT_UI)
                .text_size(px(11.5))
                .font_weight(FontWeight::BOLD)
                .text_color(t.text_main)
                .child(title.to_string()),
        )
        .child(status_pill(count.to_string(), accent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn router_theme_tokens_consistent_in_light_and_dark_modes() {
        let light = RouterTheme::from_mode(false);
        let dark = RouterTheme::from_mode(true);

        assert!(!light.dark_mode);
        assert!(dark.dark_mode);
        assert_eq!(light.dwm_caption_colorref(), 0x00FF_FFFF);
        assert_eq!(dark.dwm_caption_colorref(), 0x0022_1E1E);
        assert_ne!(light.surface, dark.surface);
        assert_ne!(light.text_main, dark.text_main);
    }

    #[test]
    fn embedded_svg_and_png_assets_resolve() {
        let assets = CineRustAssets;
        assert!(assets.load("images/app_icon.png").unwrap().is_some());
        for icon in VectorIcon::ALL {
            let bytes = assets
                .load(icon.asset_path())
                .unwrap()
                .expect("every VectorIcon SVG should load");
            assert!(bytes.starts_with(b"<svg"));
        }
    }

    #[test]
    fn rgba_to_bgra_render_image_swaps_red_and_blue() {
        let rgba_px = [10u8, 20, 30, 255, 200, 100, 50, 128];
        let img = rgba_frame_to_render_image(2, 1, &rgba_px).expect("valid frame");
        let bytes = img.as_bytes(0).expect("frame 0 bytes");
        assert_eq!(&bytes[0..4], &[30, 20, 10, 255]);
        assert_eq!(&bytes[4..8], &[50, 100, 200, 255]);
    }
}
