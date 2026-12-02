use crate::i18n::AppLanguage;
use crate::mf_decoder::{DecodedPacket, MfMediaDecoder};
use crate::video_fx::VideoFxConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// A user-pinned or default chapter/bookmark timestamp on a media file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaBookmark {
    pub time_secs: f64,
    pub label: String,
}

/// Persistent user configuration, recent media history, and bookmarks saved as JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedAppConfig {
    pub volume: f32,
    pub muted: bool,
    pub eq_enabled: bool,
    pub eq_gains_db: [f32; 5],
    pub video_fx: VideoFxConfig,
    pub recent_files: Vec<String>,
    pub bookmarks_by_file: BTreeMap<String, Vec<MediaBookmark>>,
    pub resume_positions_secs: BTreeMap<String, f64>,
    pub last_played_file: Option<String>,
    pub show_stats_hud: bool,
    pub show_inspector: bool,
    pub always_on_top: bool,
    pub dark_mode: bool,
    pub language: AppLanguage,
}

impl Default for PersistedAppConfig {
    fn default() -> Self {
        Self {
            volume: 0.85,
            muted: false,
            eq_enabled: true,
            eq_gains_db: [0.0; 5],
            video_fx: VideoFxConfig::default(),
            recent_files: Vec::new(),
            bookmarks_by_file: BTreeMap::new(),
            resume_positions_secs: BTreeMap::new(),
            last_played_file: None,
            show_stats_hud: true,
            show_inspector: true,
            always_on_top: false,
            dark_mode: true,
            language: AppLanguage::English,
        }
    }
}

impl PersistedAppConfig {
    fn config_path(dir: &Path) -> PathBuf {
        dir.join("cinerust_config.json")
    }

    pub fn load_or_default(dir: &Path) -> Self {
        let p = Self::config_path(dir);
        let Ok(raw) = fs::read_to_string(&p) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        fs::create_dir_all(dir).map_err(|e| format!("Failed to create config dir: {e}"))?;
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize config: {e}"))?;
        fs::write(Self::config_path(dir), json)
            .map_err(|e| format!("Failed to write config: {e}"))
    }

    pub fn push_recent(&mut self, path: &Path) {
        let s = path.to_string_lossy().into_owned();
        self.last_played_file = Some(s.clone());
        self.recent_files.retain(|x| x != &s);
        self.recent_files.insert(0, s);
        self.recent_files.truncate(15);
    }

    /// Saves the last playback timestamp for `path`.
    /// Omits/clears positions `< 5s` (barely started) or within the last `10s` of a finished video.
    pub fn record_resume_position(&mut self, path: &Path, pos_secs: f64, duration_secs: f64) {
        let key = path.to_string_lossy().into_owned();
        self.last_played_file = Some(key.clone());
        if !pos_secs.is_finite() || pos_secs < 5.0 {
            self.resume_positions_secs.remove(&key);
            return;
        }
        if duration_secs.is_finite() && duration_secs > 30.0 && pos_secs >= duration_secs - 10.0 {
            self.resume_positions_secs.remove(&key);
            return;
        }
        self.resume_positions_secs.insert(key, pos_secs);
        // Keep history tidy if user opens hundreds of unique files over time
        while self.resume_positions_secs.len() > 100 {
            if let Some(oldest_key) = self.resume_positions_secs.keys().next().cloned() {
                self.resume_positions_secs.remove(&oldest_key);
            } else {
                break;
            }
        }
    }

    pub fn resume_position_for(&self, path: &Path) -> Option<f64> {
        let key = path.to_string_lossy().into_owned();
        self.resume_positions_secs
            .get(&key)
            .copied()
            .filter(|&p| p.is_finite() && p >= 5.0)
    }

    pub fn clear_resume_position(&mut self, path: &Path) {
        let key = path.to_string_lossy().into_owned();
        self.resume_positions_secs.remove(&key);
    }

    pub fn bookmarks_for(&self, path: &Path) -> Vec<MediaBookmark> {
        let key = path.to_string_lossy().into_owned();
        self.bookmarks_by_file.get(&key).cloned().unwrap_or_default()
    }

    pub fn add_bookmark(&mut self, path: &Path, time_secs: f64, label: String) {
        let key = path.to_string_lossy().into_owned();
        let entry = self.bookmarks_by_file.entry(key).or_default();
        entry.push(MediaBookmark { time_secs, label });
        entry.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
    }

    pub fn remove_bookmark(&mut self, path: &Path, idx: usize) {
        let key = path.to_string_lossy().into_owned();
        if let Some(list) = self.bookmarks_by_file.get_mut(&key) {
            if idx < list.len() {
                list.remove(idx);
            }
        }
    }

    /// Seeds default chapter markers on first load of the built-in SMPTE demo files.
    pub fn ensure_default_demo_bookmarks(&mut self, path: &Path) {
        let key = path.to_string_lossy().into_owned();
        if self.bookmarks_by_file.contains_key(&key) {
            return;
        }
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if fname == "smpte_h264_aac_test.mp4" || fname == "smpte_hd_test_av.avi" {
            self.bookmarks_by_file.insert(
                key,
                vec![
                    MediaBookmark {
                        time_secs: 0.0,
                        label: "SMPTE Intro".to_string(),
                    },
                    MediaBookmark {
                        time_secs: 1.0,
                        label: "Sync Pip 1.0s".to_string(),
                    },
                    MediaBookmark {
                        time_secs: 2.0,
                        label: "A-Minor Chord".to_string(),
                    },
                    MediaBookmark {
                        time_secs: 3.0,
                        label: "Sync Pip 3.0s".to_string(),
                    },
                    MediaBookmark {
                        time_secs: 4.0,
                        label: "Final Second".to_string(),
                    },
                ],
            );
        }
    }
}

/// Exports the current media queue as a UTF-8 `.m3u8` playlist file.
pub fn export_m3u8_playlist(path: &Path, items: &[PathBuf]) -> Result<(), String> {
    let mut lines = vec!["#EXTM3U".to_string()];
    for item in items {
        let title = item
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Media".to_string());
        lines.push(format!("#EXTINF:-1,{title}"));
        lines.push(item.to_string_lossy().into_owned());
    }
    fs::write(path, lines.join("\n") + "\n")
        .map_err(|e| format!("Failed to export playlist: {e}"))
}

/// Imports media file paths from a `.m3u` or `.m3u8` playlist.
pub fn import_m3u8_playlist(path: &Path) -> Result<Vec<PathBuf>, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read playlist '{}': {e}", path.display()))?;
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim().trim_start_matches('\u{FEFF}');
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let candidate = PathBuf::from(trimmed);
        let resolved = if candidate.is_absolute() {
            candidate
        } else {
            base_dir.join(candidate)
        };
        if resolved.exists() {
            out.push(resolved);
        }
    }
    Ok(out)
}

/// Scans audio peak amplitude across `path` (video decoding skipped) into `num_bins` normalized `[0..1]` bars.
pub fn compute_waveform_envelope(path: &Path, num_bins: usize) -> Vec<f32> {
    let num_bins = num_bins.max(16);
    let mut bins = vec![0.0f32; num_bins];

    let Ok(mut decoder) = MfMediaDecoder::open_audio_only(path) else {
        return bins;
    };
    let info = decoder.info().clone();
    if !info.has_audio {
        return bins;
    }
    let dur = info.duration_secs.max(0.1);

    if dur > 25.0 {
        let sample_points = num_bins.min(80);
        for i in 0..sample_points {
            let t = ((i as f64 + 0.5) / sample_points as f64) * dur;
            if decoder.seek_seconds(t).is_err() {
                continue;
            }
            for _ in 0..8 {
                match decoder.read_next_packet() {
                    Ok(DecodedPacket::Audio(ac)) => {
                        let mut peak = 0.0f32;
                        for &s in &ac.samples {
                            peak = peak.max(s.abs());
                        }
                        let start_bin = (i * num_bins) / sample_points;
                        let end_bin = (((i + 1) * num_bins) / sample_points).max(start_bin + 1);
                        for b in start_bin..end_bin.min(num_bins) {
                            bins[b] = bins[b].max(peak);
                        }
                        break;
                    }
                    Ok(DecodedPacket::Video(_)) => {}
                    Ok(DecodedPacket::EndOfStream) | Err(_) => break,
                }
            }
        }
    } else {
        let mut packet_count = 0usize;
        while packet_count < 4000 {
            packet_count += 1;
            match decoder.read_next_packet() {
                Ok(DecodedPacket::Audio(ac)) => {
                    let mut peak = 0.0f32;
                    for &s in &ac.samples {
                        peak = peak.max(s.abs());
                    }
                    let bin = (((ac.pts_secs / dur) * num_bins as f64).floor() as usize)
                        .min(num_bins - 1);
                    bins[bin] = bins[bin].max(peak);
                }
                Ok(DecodedPacket::Video(_)) => {}
                Ok(DecodedPacket::EndOfStream) | Err(_) => break,
            }
        }
    }

    let max_peak = bins.iter().copied().fold(0.0f32, f32::max);
    if max_peak > 0.02 {
        for b in &mut bins {
            *b = (*b / max_peak).clamp(0.0, 1.0);
        }
    }
    bins
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample_gen::ensure_default_samples;

    #[test]
    fn test_config_m3u8_and_waveform_envelope() {
        let dir = std::env::temp_dir().join("cinerust_storage_test");
        let _ = fs::remove_dir_all(&dir);
        let samples = ensure_default_samples(&dir).expect("create samples");

        let mut cfg = PersistedAppConfig::default();
        cfg.volume = 0.65;
        cfg.always_on_top = true;
        cfg.push_recent(&samples.test_mp4_path);
        cfg.add_bookmark(&samples.test_mp4_path, 1.5, "Mid Clip".to_string());
        cfg.save(&dir).expect("save config");

        let loaded = PersistedAppConfig::load_or_default(&dir);
        assert!((loaded.volume - 0.65).abs() < 0.001);
        assert!(loaded.always_on_top);
        assert_eq!(loaded.recent_files.len(), 1);
        assert_eq!(loaded.bookmarks_for(&samples.test_mp4_path).len(), 1);

        let m3u = dir.join("playlist.m3u8");
        export_m3u8_playlist(&m3u, &[samples.test_mp4_path.clone(), samples.test_wav_path.clone()])
            .expect("export m3u8");
        let imported = import_m3u8_playlist(&m3u).expect("import m3u8");
        assert_eq!(imported.len(), 2);

        let wave = compute_waveform_envelope(&samples.test_mp4_path, 80);
        assert_eq!(wave.len(), 80);
        assert!(wave.iter().any(|&v| v > 0.2), "expected non-zero waveform peaks");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_resume_positions_persistence_and_thresholds() {
        let dir = std::env::temp_dir().join("cinerust_resume_storage_test");
        let _ = fs::remove_dir_all(&dir);
        let movie = Path::new(r"C:\Videos\sample_movie.mkv");

        let mut cfg = PersistedAppConfig::default();
        // < 5s should NOT propose resume
        cfg.record_resume_position(movie, 2.5, 6000.0);
        assert_eq!(cfg.resume_position_for(movie), None);

        // Mid-video timestamp should persist cleanly across save/load
        cfg.record_resume_position(movie, 171.4, 6000.0);
        assert!((cfg.resume_position_for(movie).unwrap() - 171.4).abs() < 0.01);
        cfg.save(&dir).expect("save resume config");

        let mut loaded = PersistedAppConfig::load_or_default(&dir);
        assert!((loaded.resume_position_for(movie).unwrap() - 171.4).abs() < 0.01);
        assert_eq!(
            loaded.last_played_file.as_deref(),
            Some(r"C:\Videos\sample_movie.mkv")
        );

        // Near end of video (within last 10s) should clear saved resume timestamp
        loaded.record_resume_position(movie, 5995.0, 6000.0);
        assert_eq!(loaded.resume_position_for(movie), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
