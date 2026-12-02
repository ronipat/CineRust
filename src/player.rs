use crate::audio_out::{AudioAnalyzer, AudioMeterState, GraphicEq5, WaveOutSink};
use crate::mf_decoder::{DecodedPacket, DecodedVideoFrame, MediaStreamInfo, MfMediaDecoder};
use crate::video_fx::{process_frame_rgba, VideoFxConfig, VideoHistogram};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ProcessedFrame {
    pub width: u32,
    pub height: u32,
    pub pts_secs: f64,
    pub rgba: Vec<u8>,
    pub seq_id: u64,
}

#[derive(Debug, Clone, Default)]
pub struct TelemetrySnapshot {
    pub current_pts: f64,
    pub master_clock: f64,
    pub duration_secs: f64,
    pub av_drift_ms: f64,
    pub decoded_fps: f64,
    pub dropped_frames: u64,
    pub frames_decoded: u64,
    pub video_queue_len: usize,
    pub audio_queued_ms: f64,
    pub audio_virtual_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct PlayerSharedState {
    pub is_playing: bool,
    pub has_media: bool,
    pub ended: bool,
    pub current_path: Option<PathBuf>,
    pub file_name: String,
    pub error_message: Option<String>,
    pub stream_info: Option<MediaStreamInfo>,
    pub telemetry: TelemetrySnapshot,
    pub audio_meters: AudioMeterState,
    pub video_hist: VideoHistogram,
    pub latest_frame: Option<Arc<ProcessedFrame>>,
    pub loop_a_secs: Option<f64>,
    pub loop_b_secs: Option<f64>,
    pub volume: f32,
    pub muted: bool,
    pub speed: f64,
}

impl Default for PlayerSharedState {
    fn default() -> Self {
        Self {
            is_playing: false,
            has_media: false,
            ended: false,
            current_path: None,
            file_name: "No Media Loaded".to_string(),
            error_message: None,
            stream_info: None,
            telemetry: TelemetrySnapshot::default(),
            audio_meters: AudioMeterState::default(),
            video_hist: VideoHistogram::default(),
            latest_frame: None,
            loop_a_secs: None,
            loop_b_secs: None,
            volume: 0.85,
            muted: false,
            speed: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PlayerCommand {
    Load { path: PathBuf, auto_play: bool },
    Play,
    Pause,
    TogglePlayPause,
    Stop,
    Seek(f64),
    StepForward,
    StepBackward,
    SetVolume(f32),
    SetMuted(bool),
    SetSpeed(f64),
    SetEq { enabled: bool, gains_db: [f32; 5] },
    SetLoopAB(Option<f64>, Option<f64>),
    SetVideoFx(VideoFxConfig),
    SelectVideoTrack(Option<usize>),
    SelectAudioTrack(Option<usize>),
    Unload,
    Shutdown,
}

pub struct PlayerHandle {
    tx: Sender<PlayerCommand>,
    pub shared: Arc<Mutex<PlayerSharedState>>,
    worker: Option<JoinHandle<()>>,
}

impl PlayerHandle {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(PlayerSharedState::default()));
        let shared_clone = Arc::clone(&shared);

        let worker = thread::Builder::new()
            .name("cinerust-av-engine".to_string())
            .spawn(move || run_player_worker(rx, shared_clone))
            .expect("Failed to spawn CineRust playback thread");

        Self {
            tx,
            shared,
            worker: Some(worker),
        }
    }

    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn snapshot_state(&self) -> PlayerSharedState {
        self.shared.lock().unwrap().clone()
    }

    pub fn export_current_frame_png(&self, out_path: &Path) -> Result<(), String> {
        let guard = self.shared.lock().unwrap();
        let frame = guard
            .latest_frame
            .as_ref()
            .ok_or_else(|| "No video frame is currently rendered".to_string())?;
        image::save_buffer(
            out_path,
            &frame.rgba,
            frame.width,
            frame.height,
            image::ColorType::Rgba8,
        )
        .map_err(|e| format!("Failed to save snapshot PNG: {e}"))
    }
}

impl Drop for PlayerHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(PlayerCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

struct ActiveSession {
    decoder: MfMediaDecoder,
    audio_sink: Option<WaveOutSink>,
    video_queue: VecDeque<DecodedVideoFrame>,
    history_frames: VecDeque<DecodedVideoFrame>,
    raw_current_frame: Option<DecodedVideoFrame>,
    decoder_eos: bool,
    video_only_clock: f64,
    last_tick: Instant,
    fps_window_start: Instant,
    fps_window_frames: u64,
    measured_fps: f64,
    dropped_frames: u64,
    frames_decoded: u64,
}

fn run_player_worker(rx: Receiver<PlayerCommand>, shared: Arc<Mutex<PlayerSharedState>>) {
    let mut session: Option<ActiveSession> = None;
    let mut eq = GraphicEq5::default();
    let mut analyzer = AudioAnalyzer::default();
    let mut fx_cfg = VideoFxConfig::default();
    let mut is_playing = false;
    let mut volume = 0.85f32;
    let mut muted = false;
    let mut speed = 1.0f64;
    let mut loop_a: Option<f64> = None;
    let mut loop_b: Option<f64> = None;
    let mut selected_video_ordinal: Option<usize> = Some(0);
    let mut selected_audio_ordinal: Option<usize> = Some(0);
    let mut seq_counter = 1u64;

    loop {
        // Drain pending control messages
        let first_cmd = if is_playing {
            match rx.try_recv() {
                Ok(c) => Some(c),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => break,
            }
        } else {
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };

        let mut cmds = Vec::new();
        if let Some(c) = first_cmd {
            cmds.push(c);
        }
        while let Ok(c) = rx.try_recv() {
            cmds.push(c);
        }

        let mut should_exit = false;
        for cmd in cmds {
            match cmd {
                PlayerCommand::Shutdown => {
                    should_exit = true;
                    break;
                }
                PlayerCommand::Load { path, auto_play } => {
                    session = None;
                    is_playing = false;
                    loop_a = None;
                    loop_b = None;
                    selected_video_ordinal = Some(0);
                    selected_audio_ordinal = Some(0);
                    eq.reset_states();

                    match open_session(
                        &path,
                        &mut eq,
                        speed,
                        selected_video_ordinal,
                        selected_audio_ordinal,
                    ) {
                        Ok(mut new_sess) => {
                            let info = new_sess.decoder.info().clone();
                            // Pre-decode first video frame so canvas displays immediately
                            let mut initial_frame: Option<DecodedVideoFrame> = None;
                            if info.has_video {
                                for _ in 0..24 {
                                    match new_sess.decoder.read_next_packet() {
                                        Ok(DecodedPacket::Video(vf)) => {
                                            new_sess.frames_decoded += 1;
                                            initial_frame = Some(vf);
                                            break;
                                        }
                                        Ok(DecodedPacket::Audio(mut ac)) => {
                                            eq.process_stereo_in_place(&mut ac.samples);
                                            analyzer.analyze_stereo(&ac.samples, ac.sample_rate);
                                            if auto_play {
                                                if let Some(ref mut sink) = new_sess.audio_sink {
                                                    sink.write_stereo_f32(
                                                        ac.pts_secs,
                                                        &ac.samples,
                                                        volume,
                                                        muted,
                                                    );
                                                }
                                            }
                                        }
                                        Ok(DecodedPacket::EndOfStream) => {
                                            new_sess.decoder_eos = true;
                                            break;
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }

                            let mut guard = shared.lock().unwrap();
                            guard.has_media = true;
                            guard.ended = false;
                            guard.error_message = None;
                            guard.current_path = Some(path.clone());
                            guard.file_name = path
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "Media".to_string());
                            guard.stream_info = Some(info.clone());
                            guard.loop_a_secs = None;
                            guard.loop_b_secs = None;
                            guard.telemetry = TelemetrySnapshot {
                                duration_secs: info.duration_secs,
                                audio_virtual_fallback: new_sess
                                    .audio_sink
                                    .as_ref()
                                    .map(|s| s.is_virtual_fallback())
                                    .unwrap_or(false),
                                ..Default::default()
                            };
                            if let Some(vf) = initial_frame {
                                seq_counter += 1;
                                let (rgba, hist) =
                                    process_frame_rgba(&vf.rgba, vf.width, vf.height, &fx_cfg);
                                guard.video_hist = hist;
                                guard.telemetry.current_pts = vf.pts_secs;
                                guard.telemetry.frames_decoded = new_sess.frames_decoded;
                                guard.latest_frame = Some(Arc::new(ProcessedFrame {
                                    width: vf.width,
                                    height: vf.height,
                                    pts_secs: vf.pts_secs,
                                    rgba,
                                    seq_id: seq_counter,
                                }));
                                new_sess.raw_current_frame = Some(vf);
                            } else {
                                guard.latest_frame = None;
                                guard.video_hist = VideoHistogram::default();
                            }
                            is_playing = auto_play;
                            guard.is_playing = is_playing;
                            if let Some(ref mut sink) = new_sess.audio_sink {
                                sink.set_paused(!is_playing);
                            }
                            new_sess.last_tick = Instant::now();
                            session = Some(new_sess);
                        }
                        Err(err) => {
                            let mut guard = shared.lock().unwrap();
                            guard.has_media = false;
                            guard.is_playing = false;
                            guard.error_message = Some(err);
                            guard.stream_info = None;
                            guard.latest_frame = None;
                        }
                    }
                }
                PlayerCommand::Play => {
                    if let Some(ref mut sess) = session {
                        let was_ended = shared.lock().unwrap().ended;
                        if was_ended {
                            let _ = perform_seek(sess, 0.0, &mut eq, &mut fx_cfg, &shared, &mut seq_counter);
                        }
                        is_playing = true;
                        sess.last_tick = Instant::now();
                        if let Some(ref mut sink) = sess.audio_sink {
                            sink.set_paused(false);
                        }
                        let mut guard = shared.lock().unwrap();
                        guard.is_playing = true;
                        guard.ended = false;
                    }
                }
                PlayerCommand::Pause => {
                    is_playing = false;
                    if let Some(ref mut sess) = session {
                        if let Some(ref mut sink) = sess.audio_sink {
                            sink.set_paused(true);
                        }
                    }
                    shared.lock().unwrap().is_playing = false;
                }
                PlayerCommand::TogglePlayPause => {
                    if is_playing {
                        is_playing = false;
                        if let Some(ref mut sess) = session {
                            if let Some(ref mut sink) = sess.audio_sink {
                                sink.set_paused(true);
                            }
                        }
                        shared.lock().unwrap().is_playing = false;
                    } else if let Some(ref mut sess) = session {
                        let was_ended = shared.lock().unwrap().ended;
                        if was_ended {
                            let _ = perform_seek(sess, 0.0, &mut eq, &mut fx_cfg, &shared, &mut seq_counter);
                        }
                        is_playing = true;
                        sess.last_tick = Instant::now();
                        if let Some(ref mut sink) = sess.audio_sink {
                            sink.set_paused(false);
                        }
                        let mut guard = shared.lock().unwrap();
                        guard.is_playing = true;
                        guard.ended = false;
                    }
                }
                PlayerCommand::Stop => {
                    is_playing = false;
                    if let Some(ref mut sess) = session {
                        let _ = perform_seek(sess, 0.0, &mut eq, &mut fx_cfg, &shared, &mut seq_counter);
                        if let Some(ref mut sink) = sess.audio_sink {
                            sink.set_paused(true);
                        }
                    }
                    let mut guard = shared.lock().unwrap();
                    guard.is_playing = false;
                    guard.ended = false;
                    guard.audio_meters = analyzer.decay_idle().clone();
                }
                PlayerCommand::Seek(target_secs) => {
                    if let Some(ref mut sess) = session {
                        let _ = perform_seek(
                            sess,
                            target_secs,
                            &mut eq,
                            &mut fx_cfg,
                            &shared,
                            &mut seq_counter,
                        );
                    }
                }
                PlayerCommand::StepForward => {
                    is_playing = false;
                    if let Some(ref mut sess) = session {
                        if let Some(ref mut sink) = sess.audio_sink {
                            sink.set_paused(true);
                        }
                        step_forward(sess, &mut fx_cfg, &shared, &mut seq_counter);
                    }
                    shared.lock().unwrap().is_playing = false;
                }
                PlayerCommand::StepBackward => {
                    is_playing = false;
                    if let Some(ref mut sess) = session {
                        if let Some(ref mut sink) = sess.audio_sink {
                            sink.set_paused(true);
                        }
                        step_backward(sess, &mut fx_cfg, &shared, &mut seq_counter);
                    }
                    shared.lock().unwrap().is_playing = false;
                }
                PlayerCommand::SetVolume(v) => {
                    volume = v.clamp(0.0, 1.5);
                    shared.lock().unwrap().volume = volume;
                }
                PlayerCommand::SetMuted(m) => {
                    muted = m;
                    shared.lock().unwrap().muted = muted;
                }
                PlayerCommand::SetSpeed(s) => {
                    speed = s.clamp(0.25, 2.5);
                    if let Some(ref mut sess) = session {
                        if let Some(ref mut sink) = sess.audio_sink {
                            sink.set_speed(speed);
                        }
                    }
                    shared.lock().unwrap().speed = speed;
                }
                PlayerCommand::SetEq { enabled, gains_db } => {
                    eq.enabled = enabled;
                    eq.set_gains(gains_db);
                }
                PlayerCommand::SetLoopAB(a, b) => {
                    loop_a = a;
                    loop_b = b;
                    let mut guard = shared.lock().unwrap();
                    guard.loop_a_secs = loop_a;
                    guard.loop_b_secs = loop_b;
                }
                PlayerCommand::SetVideoFx(cfg) => {
                    fx_cfg = cfg;
                    if let Some(ref sess) = session {
                        if let Some(ref raw) = sess.raw_current_frame {
                            seq_counter += 1;
                            let (rgba, hist) =
                                process_frame_rgba(&raw.rgba, raw.width, raw.height, &fx_cfg);
                            let mut guard = shared.lock().unwrap();
                            guard.video_hist = hist;
                            guard.latest_frame = Some(Arc::new(ProcessedFrame {
                                width: raw.width,
                                height: raw.height,
                                pts_secs: raw.pts_secs,
                                rgba,
                                seq_id: seq_counter,
                            }));
                        }
                    }
                }
                PlayerCommand::SelectVideoTrack(v_ord) => {
                    selected_video_ordinal = v_ord;
                    reopen_at_current_pos(
                        &mut session,
                        &mut is_playing,
                        &mut eq,
                        &mut fx_cfg,
                        speed,
                        selected_video_ordinal,
                        selected_audio_ordinal,
                        &shared,
                        &mut seq_counter,
                    );
                }
                PlayerCommand::SelectAudioTrack(a_ord) => {
                    selected_audio_ordinal = a_ord;
                    reopen_at_current_pos(
                        &mut session,
                        &mut is_playing,
                        &mut eq,
                        &mut fx_cfg,
                        speed,
                        selected_video_ordinal,
                        selected_audio_ordinal,
                        &shared,
                        &mut seq_counter,
                    );
                }
                PlayerCommand::Unload => {
                    session = None;
                    is_playing = false;
                    loop_a = None;
                    loop_b = None;
                    eq.reset_states();
                    let mut guard = shared.lock().unwrap();
                    guard.is_playing = false;
                    guard.has_media = false;
                    guard.ended = false;
                    guard.current_path = None;
                    guard.file_name = "No Media Loaded".to_string();
                    guard.error_message = None;
                    guard.stream_info = None;
                    guard.latest_frame = None;
                    guard.loop_a_secs = None;
                    guard.loop_b_secs = None;
                    guard.telemetry = TelemetrySnapshot::default();
                    guard.audio_meters = analyzer.decay_idle().clone();
                }
            }
        }

        if should_exit {
            break;
        }

        if is_playing {
            if let Some(ref mut sess) = session {
                let tick_res = tick_playback(
                    sess,
                    &mut eq,
                    &mut analyzer,
                    &fx_cfg,
                    volume,
                    muted,
                    speed,
                    loop_a,
                    loop_b,
                    &shared,
                    &mut seq_counter,
                );
                if tick_res == TickOutcome::Ended {
                    is_playing = false;
                    let mut guard = shared.lock().unwrap();
                    guard.is_playing = false;
                    guard.ended = true;
                }
            }
            thread::sleep(Duration::from_millis(4));
        } else {
            let mut guard = shared.lock().unwrap();
            guard.audio_meters = analyzer.decay_idle().clone();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reopen_at_current_pos(
    session: &mut Option<ActiveSession>,
    is_playing: &mut bool,
    eq: &mut GraphicEq5,
    fx_cfg: &mut VideoFxConfig,
    speed: f64,
    selected_video_ordinal: Option<usize>,
    selected_audio_ordinal: Option<usize>,
    shared: &Arc<Mutex<PlayerSharedState>>,
    seq_counter: &mut u64,
) {
    let (maybe_path, resume_pts) = {
        let guard = shared.lock().unwrap();
        (guard.current_path.clone(), guard.telemetry.current_pts)
    };
    let Some(path) = maybe_path else {
        return;
    };
    let was_playing = *is_playing;
    *session = None;
    eq.reset_states();

    match open_session(
        &path,
        eq,
        speed,
        selected_video_ordinal,
        selected_audio_ordinal,
    ) {
        Ok(mut new_sess) => {
            let info = new_sess.decoder.info().clone();
            let _ = perform_seek(
                &mut new_sess,
                resume_pts.max(0.0),
                eq,
                fx_cfg,
                shared,
                seq_counter,
            );
            if let Some(ref mut sink) = new_sess.audio_sink {
                sink.set_paused(!was_playing);
            }
            new_sess.last_tick = Instant::now();
            let mut guard = shared.lock().unwrap();
            guard.telemetry.audio_virtual_fallback = new_sess
                .audio_sink
                .as_ref()
                .map(|s| s.is_virtual_fallback())
                .unwrap_or(false);
            guard.stream_info = Some(info.clone());
            if !info.has_video {
                guard.latest_frame = None;
            }
            guard.is_playing = was_playing;
            *is_playing = was_playing;
            *session = Some(new_sess);
        }
        Err(err) => {
            let mut guard = shared.lock().unwrap();
            guard.error_message = Some(err);
            guard.is_playing = false;
            *is_playing = false;
        }
    }
}

fn open_session(
    path: &Path,
    eq: &mut GraphicEq5,
    speed: f64,
    selected_video_ordinal: Option<usize>,
    selected_audio_ordinal: Option<usize>,
) -> Result<ActiveSession, String> {
    let decoder = MfMediaDecoder::open_with_selection(
        path,
        true,
        selected_video_ordinal,
        selected_audio_ordinal,
    )?;
    let info = decoder.info().clone();
    let audio_sink = if info.has_audio {
        eq.set_sample_rate(info.audio_sample_rate);
        let mut sink = WaveOutSink::new(info.audio_sample_rate);
        sink.set_speed(speed);
        Some(sink)
    } else {
        None
    };

    Ok(ActiveSession {
        decoder,
        audio_sink,
        video_queue: VecDeque::new(),
        history_frames: VecDeque::new(),
        raw_current_frame: None,
        decoder_eos: false,
        video_only_clock: 0.0,
        last_tick: Instant::now(),
        fps_window_start: Instant::now(),
        fps_window_frames: 0,
        measured_fps: info.fps,
        dropped_frames: 0,
        frames_decoded: 0,
    })
}

fn perform_seek(
    sess: &mut ActiveSession,
    target_secs: f64,
    eq: &mut GraphicEq5,
    fx_cfg: &VideoFxConfig,
    shared: &Arc<Mutex<PlayerSharedState>>,
    seq_counter: &mut u64,
) -> Result<(), String> {
    let dur = sess.decoder.info().duration_secs;
    let clamped = if dur > 0.0 {
        target_secs.clamp(0.0, dur)
    } else {
        target_secs.max(0.0)
    };
    sess.decoder.seek_seconds(clamped)?;
    sess.video_queue.clear();
    sess.history_frames.clear();
    sess.decoder_eos = false;
    sess.video_only_clock = clamped;
    sess.last_tick = Instant::now();
    eq.reset_states();
    if let Some(ref mut sink) = sess.audio_sink {
        sink.reset(clamped);
    }

    // Decode first frame at seek position so UI scrubs visibly even while paused
    let mut preview_frame: Option<DecodedVideoFrame> = None;
    if sess.decoder.info().has_video {
        for _ in 0..32 {
            match sess.decoder.read_next_packet() {
                Ok(DecodedPacket::Video(vf)) => {
                    sess.frames_decoded += 1;
                    if vf.pts_secs + 0.04 >= clamped || preview_frame.is_none() {
                        preview_frame = Some(vf);
                        if preview_frame.as_ref().unwrap().pts_secs + 0.04 >= clamped {
                            break;
                        }
                    }
                }
                Ok(DecodedPacket::Audio(_)) => {}
                Ok(DecodedPacket::EndOfStream) => {
                    sess.decoder_eos = true;
                    break;
                }
                Err(_) => break,
            }
        }
    }

    let mut guard = shared.lock().unwrap();
    guard.ended = false;
    guard.telemetry.current_pts = clamped;
    guard.telemetry.master_clock = clamped;
    if let Some(vf) = preview_frame {
        *seq_counter += 1;
        let (rgba, hist) = process_frame_rgba(&vf.rgba, vf.width, vf.height, fx_cfg);
        guard.video_hist = hist;
        guard.telemetry.current_pts = vf.pts_secs;
        guard.latest_frame = Some(Arc::new(ProcessedFrame {
            width: vf.width,
            height: vf.height,
            pts_secs: vf.pts_secs,
            rgba,
            seq_id: *seq_counter,
        }));
        sess.raw_current_frame = Some(vf);
    }
    Ok(())
}

fn step_forward(
    sess: &mut ActiveSession,
    fx_cfg: &VideoFxConfig,
    shared: &Arc<Mutex<PlayerSharedState>>,
    seq_counter: &mut u64,
) {
    let next_vf = if let Some(vf) = sess.video_queue.pop_front() {
        Some(vf)
    } else if !sess.decoder_eos {
        let mut found = None;
        for _ in 0..32 {
            match sess.decoder.read_next_packet() {
                Ok(DecodedPacket::Video(vf)) => {
                    sess.frames_decoded += 1;
                    found = Some(vf);
                    break;
                }
                Ok(DecodedPacket::Audio(_)) => {}
                Ok(DecodedPacket::EndOfStream) => {
                    sess.decoder_eos = true;
                    break;
                }
                Err(_) => break,
            }
        }
        found
    } else {
        None
    };

    if let Some(vf) = next_vf {
        if let Some(prev) = sess.raw_current_frame.take() {
            if sess.history_frames.len() >= 30 {
                sess.history_frames.pop_front();
            }
            sess.history_frames.push_back(prev);
        }
        sess.video_only_clock = vf.pts_secs;
        if let Some(ref mut sink) = sess.audio_sink {
            sink.reset(vf.pts_secs);
        }
        *seq_counter += 1;
        let (rgba, hist) = process_frame_rgba(&vf.rgba, vf.width, vf.height, fx_cfg);
        let mut guard = shared.lock().unwrap();
        guard.video_hist = hist;
        guard.telemetry.current_pts = vf.pts_secs;
        guard.telemetry.master_clock = vf.pts_secs;
        guard.telemetry.frames_decoded = sess.frames_decoded;
        guard.latest_frame = Some(Arc::new(ProcessedFrame {
            width: vf.width,
            height: vf.height,
            pts_secs: vf.pts_secs,
            rgba,
            seq_id: *seq_counter,
        }));
        sess.raw_current_frame = Some(vf);
    }
}

fn step_backward(
    sess: &mut ActiveSession,
    fx_cfg: &VideoFxConfig,
    shared: &Arc<Mutex<PlayerSharedState>>,
    seq_counter: &mut u64,
) {
    if let Some(prev_vf) = sess.history_frames.pop_back() {
        if let Some(cur) = sess.raw_current_frame.take() {
            sess.video_queue.push_front(cur);
        }
        sess.video_only_clock = prev_vf.pts_secs;
        if let Some(ref mut sink) = sess.audio_sink {
            sink.reset(prev_vf.pts_secs);
        }
        *seq_counter += 1;
        let (rgba, hist) = process_frame_rgba(&prev_vf.rgba, prev_vf.width, prev_vf.height, fx_cfg);
        let mut guard = shared.lock().unwrap();
        guard.video_hist = hist;
        guard.telemetry.current_pts = prev_vf.pts_secs;
        guard.telemetry.master_clock = prev_vf.pts_secs;
        guard.latest_frame = Some(Arc::new(ProcessedFrame {
            width: prev_vf.width,
            height: prev_vf.height,
            pts_secs: prev_vf.pts_secs,
            rgba,
            seq_id: *seq_counter,
        }));
        sess.raw_current_frame = Some(prev_vf);
    }
}

#[derive(PartialEq, Eq)]
enum TickOutcome {
    Running,
    Ended,
}

#[allow(clippy::too_many_arguments)]
fn tick_playback(
    sess: &mut ActiveSession,
    eq: &mut GraphicEq5,
    analyzer: &mut AudioAnalyzer,
    fx_cfg: &VideoFxConfig,
    volume: f32,
    muted: bool,
    speed: f64,
    loop_a: Option<f64>,
    loop_b: Option<f64>,
    shared: &Arc<Mutex<PlayerSharedState>>,
    seq_counter: &mut u64,
) -> TickOutcome {
    let dt = sess.last_tick.elapsed().as_secs_f64().min(0.1);
    sess.last_tick = Instant::now();

    let has_video = sess.decoder.info().has_video;
    let has_audio = sess.decoder.info().has_audio;

    if let Some(ref mut sink) = sess.audio_sink {
        sink.reclaim_completed();
    }

    // Read up to 8 packets when lookahead queues have capacity
    let mut pulls = 0usize;
    while !sess.decoder_eos && pulls < 8 {
        let need_video = has_video && sess.video_queue.len() < 12;
        let need_audio = sess
            .audio_sink
            .as_ref()
            .map(|s| s.queued_ms() < 180.0)
            .unwrap_or(false);
        if !need_video && !need_audio {
            break;
        }
        pulls += 1;

        match sess.decoder.read_next_packet() {
            Ok(DecodedPacket::Video(vf)) => {
                sess.frames_decoded += 1;
                sess.video_queue.push_back(vf);
            }
            Ok(DecodedPacket::Audio(mut ac)) => {
                eq.process_stereo_in_place(&mut ac.samples);
                let meters = analyzer.analyze_stereo(&ac.samples, ac.sample_rate).clone();
                if let Some(ref mut sink) = sess.audio_sink {
                    sink.write_stereo_f32(ac.pts_secs, &ac.samples, volume, muted);
                }
                shared.lock().unwrap().audio_meters = meters;
            }
            Ok(DecodedPacket::EndOfStream) => {
                sess.decoder_eos = true;
                break;
            }
            Err(err) => {
                shared.lock().unwrap().error_message = Some(err);
                sess.decoder_eos = true;
                break;
            }
        }
    }

    let master_clock = if let Some(ref sink) = sess.audio_sink {
        if let Some(clk) = sink.clock_secs() {
            sess.video_only_clock = clk;
            clk
        } else {
            sess.video_only_clock += dt * speed;
            sess.video_only_clock
        }
    } else {
        sess.video_only_clock += dt * speed;
        sess.video_only_clock
    };

    // Enforce A-B loop
    if let (Some(a), Some(b)) = (loop_a, loop_b) {
        if b > a + 0.05 && master_clock >= b {
            let _ = perform_seek(sess, a, eq, fx_cfg, shared, seq_counter);
            return TickOutcome::Running;
        }
    }

    let mut presented_frame: Option<DecodedVideoFrame> = None;
    let mut last_drift_ms = 0.0f64;

    while let Some(front) = sess.video_queue.front() {
        let drift = front.pts_secs - master_clock;
        if drift > 0.005 {
            last_drift_ms = drift * 1000.0;
            break;
        }
        if drift < -0.080 && sess.video_queue.len() > 1 {
            // Drop late frame to maintain lip-sync
            let _ = sess.video_queue.pop_front();
            sess.dropped_frames += 1;
            continue;
        }
        last_drift_ms = drift * 1000.0;
        presented_frame = sess.video_queue.pop_front();
        break;
    }

    if let Some(vf) = presented_frame {
        sess.fps_window_frames += 1;
        let elapsed_fps = sess.fps_window_start.elapsed().as_secs_f64();
        if elapsed_fps >= 0.5 {
            sess.measured_fps = sess.fps_window_frames as f64 / elapsed_fps;
            sess.fps_window_start = Instant::now();
            sess.fps_window_frames = 0;
        }

        if let Some(prev) = sess.raw_current_frame.take() {
            if sess.history_frames.len() >= 30 {
                sess.history_frames.pop_front();
            }
            sess.history_frames.push_back(prev);
        }

        *seq_counter += 1;
        let (rgba, hist) = process_frame_rgba(&vf.rgba, vf.width, vf.height, fx_cfg);
        let mut guard = shared.lock().unwrap();
        guard.video_hist = hist;
        guard.telemetry.current_pts = vf.pts_secs;
        guard.telemetry.master_clock = master_clock;
        guard.telemetry.av_drift_ms = last_drift_ms;
        guard.telemetry.decoded_fps = sess.measured_fps;
        guard.telemetry.dropped_frames = sess.dropped_frames;
        guard.telemetry.frames_decoded = sess.frames_decoded;
        guard.telemetry.video_queue_len = sess.video_queue.len();
        guard.telemetry.audio_queued_ms = sess
            .audio_sink
            .as_ref()
            .map(|s| s.queued_ms())
            .unwrap_or(0.0);
        guard.latest_frame = Some(Arc::new(ProcessedFrame {
            width: vf.width,
            height: vf.height,
            pts_secs: vf.pts_secs,
            rgba,
            seq_id: *seq_counter,
        }));
        sess.raw_current_frame = Some(vf);
    } else {
        let mut guard = shared.lock().unwrap();
        guard.telemetry.master_clock = master_clock;
        if !has_video {
            guard.telemetry.current_pts = master_clock;
        }
        guard.telemetry.video_queue_len = sess.video_queue.len();
        guard.telemetry.frames_decoded = sess.frames_decoded;
        guard.telemetry.dropped_frames = sess.dropped_frames;
        guard.telemetry.audio_queued_ms = sess
            .audio_sink
            .as_ref()
            .map(|s| s.queued_ms())
            .unwrap_or(0.0);
    }

    let audio_drained = sess
        .audio_sink
        .as_ref()
        .map(|s| s.queued_ms() < 15.0)
        .unwrap_or(true);

    if sess.decoder_eos && sess.video_queue.is_empty() && (!has_audio || audio_drained) {
        // Also stop if virtual fallback mode finished its duration
        let dur = sess.decoder.info().duration_secs;
        if sess
            .audio_sink
            .as_ref()
            .map(|s| s.is_virtual_fallback())
            .unwrap_or(false)
            && dur > 0.0
            && master_clock + 0.05 < dur
        {
            return TickOutcome::Running;
        }
        return TickOutcome::Ended;
    }

    TickOutcome::Running
}
