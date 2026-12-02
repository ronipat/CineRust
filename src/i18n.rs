use crate::video_fx::{AspectRatioMode, VideoFilterMode};
use serde::{Deserialize, Serialize};

/// Supported UI languages for CineRust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AppLanguage {
    #[default]
    English,
    Indonesian,
}

impl AppLanguage {
    pub const ALL: [AppLanguage; 2] = [Self::English, Self::Indonesian];

    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "EN",
            Self::Indonesian => "ID",
        }
    }

    pub const fn native_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Indonesian => "Bahasa Indonesia",
        }
    }

    pub const fn window_title(self) -> &'static str {
        match self {
            Self::English => "CineRust — Video Player",
            Self::Indonesian => "CineRust — Pemutar Video",
        }
    }

    /// Zero-allocation bilingual string selector.
    #[inline]
    pub const fn t(self, en: &'static str, id: &'static str) -> &'static str {
        match self {
            Self::English => en,
            Self::Indonesian => id,
        }
    }

    pub const fn aspect_label(self, mode: AspectRatioMode) -> &'static str {
        match (self, mode) {
            (Self::English, AspectRatioMode::AutoFit) => "Auto (Native)",
            (Self::Indonesian, AspectRatioMode::AutoFit) => "Otomatis (Asli)",
            (_, AspectRatioMode::Force16x9) => "16:9",
            (_, AspectRatioMode::Force4x3) => "4:3",
            (Self::English, AspectRatioMode::Force21x9) => "21:9 Cinema",
            (Self::Indonesian, AspectRatioMode::Force21x9) => "21:9 Sinema",
            (Self::English, AspectRatioMode::Stretch) => "Stretch Fill",
            (Self::Indonesian, AspectRatioMode::Stretch) => "Penuhi Layar",
        }
    }

    pub const fn aspect_short(self, mode: AspectRatioMode) -> &'static str {
        match (self, mode) {
            (Self::English, AspectRatioMode::AutoFit) => "Auto",
            (Self::Indonesian, AspectRatioMode::AutoFit) => "Otomatis",
            (_, AspectRatioMode::Force16x9) => "16:9",
            (_, AspectRatioMode::Force4x3) => "4:3",
            (_, AspectRatioMode::Force21x9) => "21:9",
            (Self::English, AspectRatioMode::Stretch) => "Fill",
            (Self::Indonesian, AspectRatioMode::Stretch) => "Penuh",
        }
    }

    pub const fn filter_label(self, mode: VideoFilterMode) -> &'static str {
        match (self, mode) {
            (_, VideoFilterMode::Normal) => "Normal",
            (Self::English, VideoFilterMode::Grayscale) => "Grayscale",
            (Self::Indonesian, VideoFilterMode::Grayscale) => "Hitam Putih",
            (Self::English, VideoFilterMode::Sepia) => "Sepia Tone",
            (Self::Indonesian, VideoFilterMode::Sepia) => "Nuansa Sepia",
            (Self::English, VideoFilterMode::Invert) => "Invert Negative",
            (Self::Indonesian, VideoFilterMode::Invert) => "Balik Warna",
            (Self::English, VideoFilterMode::LumaOnlyY) => "Luma Plane (Y)",
            (Self::Indonesian, VideoFilterMode::LumaOnlyY) => "Bidang Luma (Y)",
            (Self::English, VideoFilterMode::ChromaOnlyCbCr) => "Chroma Plane (CbCr)",
            (Self::Indonesian, VideoFilterMode::ChromaOnlyCbCr) => "Bidang Kroma (CbCr)",
            (Self::English, VideoFilterMode::Sharpen) => "Sharpen (3x3)",
            (Self::Indonesian, VideoFilterMode::Sharpen) => "Pertajam (3x3)",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_language_serde_and_translations() {
        assert_eq!(AppLanguage::default(), AppLanguage::English);
        assert_eq!(AppLanguage::English.code(), "EN");
        assert_eq!(AppLanguage::Indonesian.code(), "ID");
        assert_eq!(AppLanguage::Indonesian.native_name(), "Bahasa Indonesia");
        assert_eq!(
            AppLanguage::Indonesian.t("Open File...", "Buka File..."),
            "Buka File..."
        );
        assert_eq!(
            AppLanguage::English.t("Open File...", "Buka File..."),
            "Open File..."
        );

        let serialized = serde_json::to_string(&AppLanguage::Indonesian).unwrap();
        let parsed: AppLanguage = serde_json::from_str(&serialized).unwrap();
        assert_eq!(parsed, AppLanguage::Indonesian);
    }
}
