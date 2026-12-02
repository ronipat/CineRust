#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use cinerust::player::{PlayerCommand, PlayerHandle};
use cinerust::probe::{compute_payload_ratio, probe_media_file};
use cinerust::sample_gen::ensure_default_samples;
use cinerust::storage::{
    compute_waveform_envelope, export_m3u8_playlist, import_m3u8_playlist, PersistedAppConfig,
};
use cinerust::subtitles::SubtitleTrack;
use cinerust::transcoder::{
    export_audio_to_wav, export_storyboard_contact_sheet, transcode_clip_to_mp4,
};
use cinerust::ui::CineRustApp;
use cinerust::ui_theme::CineRustAssets;
use cinerust::video_fx::{VideoFilterMode, VideoFxConfig};
use gpui::{
    px, size, App, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*,
};
use std::path::PathBuf;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--self-test") {
        if let Err(err) = run_self_test() {
            eprintln!("SELF_TEST_FAILED: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let initial_file = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .filter(|p| p.exists());

    let (screenshots_dir, config_dir) = resolve_app_dirs();
    let initial_title = PersistedAppConfig::load_or_default(&config_dir)
        .language
        .window_title()
        .to_string();

    Application::new()
        .with_assets(CineRustAssets)
        .run(move |cx: &mut App| {
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1240.0), px(760.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(640.0), px(400.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some(initial_title.clone().into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                focus: true,
                show: true,
                ..Default::default()
            };

            let shots = screenshots_dir.clone();
            let cfg_dir = config_dir.clone();
            let init_file = initial_file.clone();
            if let Err(err) = cx.open_window(options, move |window, cx| {
                cx.new(|cx| CineRustApp::new(window, cx, shots, cfg_dir, init_file))
            }) {
                eprintln!("Failed to open CineRust GPUI window: {err:?}");
                cx.quit();
            }
            cx.activate(true);
        });

    Ok(())
}

fn resolve_app_dirs() -> (PathBuf, PathBuf) {
    if let Some(proj) = directories::ProjectDirs::from("io", "CineRust", "CineRust") {
        (
            proj.data_local_dir().join("screenshots"),
            proj.config_dir().to_path_buf(),
        )
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        (base.join("screenshots"), base.join("config"))
    }
}

fn run_self_test() -> Result<(), String> {
    let dir = std::env::temp_dir().join("cinerust_cli_self_test_v3");
    let _ = std::fs::remove_dir_all(&dir);
    let samples = ensure_default_samples(&dir)?;

    let mp4_probe = probe_media_file(&samples.test_mp4_path)?;
    let avi_probe = probe_media_file(&samples.test_avi_path)?;
    let wav_probe = probe_media_file(&samples.test_wav_path)?;
    let srt_track = SubtitleTrack::load_file(&samples.test_srt_path)?;

    if !mp4_probe.container_format.contains("ISO-BMFF") {
        return Err(format!("Unexpected MP4 container: {}", mp4_probe.container_format));
    }
    if mp4_probe.resolution != Some((480, 270)) {
        return Err(format!("Unexpected MP4 resolution: {:?}", mp4_probe.resolution));
    }
    if avi_probe.resolution != Some((480, 270)) {
        return Err(format!("Unexpected AVI resolution: {:?}", avi_probe.resolution));
    }
    if srt_track.cues.len() < 5 {
        return Err("Expected at least 5 SRT subtitle cues".to_string());
    }

    let (mp4_payload, mp4_overhead) = compute_payload_ratio(&mp4_probe);
    if mp4_payload == 0 {
        return Err("Expected non-zero MP4 mdat media payload".to_string());
    }

    let player = PlayerHandle::spawn();
    player.send(PlayerCommand::Load {
        path: samples.test_mp4_path.clone(),
        auto_play: true,
    });
    std::thread::sleep(Duration::from_millis(1100));

    let running_state = player.snapshot_state();
    if let Some(ref err) = running_state.error_message {
        return Err(format!("Playback worker error: {err}"));
    }
    if running_state.telemetry.frames_decoded < 10 {
        return Err(format!(
            "Too few H.264 frames decoded during playback: {}",
            running_state.telemetry.frames_decoded
        ));
    }

    player.send(PlayerCommand::Pause);
    player.send(PlayerCommand::StepForward);
    player.send(PlayerCommand::StepBackward);
    player.send(PlayerCommand::Seek(2.25));
    player.send(PlayerCommand::SetVideoFx(VideoFxConfig {
        filter_mode: VideoFilterMode::LumaOnlyY,
        ..Default::default()
    }));
    std::thread::sleep(Duration::from_millis(200));

    let snap_path = dir.join("self_test_snap.png");
    player.export_current_frame_png(&snap_path)?;
    let snap_bytes = std::fs::metadata(&snap_path).map_err(|e| e.to_string())?.len();

    let final_state = player.snapshot_state();
    drop(player);

    let clip_mp4 = dir.join("clip_export.mp4");
    let clip_fx = VideoFxConfig {
        filter_mode: VideoFilterMode::Sepia,
        ..Default::default()
    };
    let clip_sum = transcode_clip_to_mp4(
        &samples.test_mp4_path,
        &clip_mp4,
        0.5,
        2.0,
        &clip_fx,
        [4.0, 1.0, 0.0, 2.0, 1.0],
        true,
    )?;

    let out_wav = dir.join("audio_export.wav");
    let wav_sum = export_audio_to_wav(&samples.test_mp4_path, &out_wav, 0.0, 1.5, [0.0; 5], false)?;

    let board_png = dir.join("storyboard_4x3.png");
    export_storyboard_contact_sheet(
        &samples.test_mp4_path,
        &board_png,
        4,
        3,
        &VideoFxConfig::default(),
    )?;
    let board_bytes = std::fs::metadata(&board_png).map_err(|e| e.to_string())?.len();

    let waveform = compute_waveform_envelope(&samples.test_mp4_path, 160);
    if !waveform.iter().any(|&v| v > 0.1) {
        return Err("Waveform envelope scan returned all zeros".to_string());
    }

    let m3u_path = dir.join("queue.m3u8");
    export_m3u8_playlist(
        &m3u_path,
        &[
            samples.test_mp4_path.clone(),
            samples.test_avi_path.clone(),
            samples.test_wav_path.clone(),
        ],
    )?;
    let imported = import_m3u8_playlist(&m3u_path)?;
    if imported.len() != 3 {
        return Err(format!("Expected 3 M3U8 entries, got {}", imported.len()));
    }

    println!("SELF_TEST_PASSED");
    println!(
        "  MP4 Probe    : {} | {:?} | V={:?} | A={:?} | payload={}B / hdr={}B",
        mp4_probe.container_format,
        mp4_probe.resolution,
        mp4_probe.detected_video_codec,
        mp4_probe.detected_audio_codec,
        mp4_payload,
        mp4_overhead
    );
    println!(
        "  AVI / WAV    : {} ({:.1} fps) | {} ({:.2}s)",
        avi_probe.container_format,
        avi_probe.frame_rate.unwrap_or(0.0),
        wav_probe.container_format,
        wav_probe.duration_secs.unwrap_or(0.0)
    );
    println!(
        "  Playback A/V : decoded_frames={}, master_clock={:.3}s, current_pts={:.3}s, drift={:+.2}ms",
        final_state.telemetry.frames_decoded,
        final_state.telemetry.master_clock,
        final_state.telemetry.current_pts,
        final_state.telemetry.av_drift_ms
    );
    println!(
        "  Transcode    : clip_frames={}, clip_bytes={}, wav_samples={}, storyboard_bytes={}, snap_bytes={}",
        clip_sum.video_frames_written,
        clip_sum.output_bytes,
        wav_sum.audio_samples_written,
        board_bytes,
        snap_bytes
    );

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
