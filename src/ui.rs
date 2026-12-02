use crate::cast::{
    CastCommand, CastDevice, CastManager, CastPlaybackState, CastProtocol, CastSnapshot,
    WebControlEvent,
};
use crate::i18n::AppLanguage;
use crate::mf_decoder::{MediaStreamInfo, StreamTrackInfo};
use crate::player::{PlayerCommand, PlayerHandle, PlayerSharedState};
use crate::probe::{ContainerNode, MediaProbeReport};
use crate::storage::PersistedAppConfig;
use crate::subtitles::{extract_embedded_subtitle_track, SubtitleTrack};
use crate::ui_theme::{
    hairline_h, hairline_v, icon_svg, kbd_badge, make_app_icon_render_image, make_tooltip,
    metric_summary_card, rgba_frame_to_render_image, router_card, section_heading, status_pill,
    with_alpha, RouterTheme, VectorIcon, FONT_MONO, FONT_UI,
};
use crate::video_fx::{AspectRatioMode, VideoFilterMode, VideoFxConfig};
use gpui::{
    anchored, canvas, deferred, div, fill, img, point, prelude::*, px, quad, rgb, rgba, size,
    AnyElement, App, Bounds, ClipboardItem, Context, Corner, Corners, Div, Edges, ExternalPaths,
    FocusHandle, Focusable, FontWeight, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, RenderImage, Rgba, ScrollWheelEvent,
    SharedString, Size, Stateful, TextRun, Timer, Window,
};
use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveSubtitleSource {
    None,
    Embedded(usize),
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopMenuId {
    Media,
    Playback,
    Audio,
    Video,
    Subtitle,
    Tools,
    View,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubmenuId {
    RecentMedia,
    Speed,
    AbLoop,
    AudioTrack,
    VideoTrack,
    AspectRatio,
    VideoFilter,
    SubtitleTrack,
    SubtitleDelay,
    Language,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BottomPopup {
    Subtitles,
    AspectRatio,
    Speed,
}

struct SubExtractResult {
    req_id: u64,
    ordinal: usize,
    label: String,
    result: Result<SubtitleTrack, String>,
    silent: bool,
}

struct ProbeAsyncResult {
    path: PathBuf,
    report: Result<MediaProbeReport, String>,
}

#[derive(Debug, Clone)]
struct ResumePrompt {
    path: PathBuf,
    file_name: String,
    saved_pos_secs: f64,
    auto_play_if_restart: bool,
}

pub struct CineRustApp {
    focus_handle: FocusHandle,
    player: PlayerHandle,
    screenshots_dir: PathBuf,
    config_dir: PathBuf,
    config: PersistedAppConfig,
    config_dirty: bool,
    last_config_save: Instant,
    dark_mode: bool,
    language: AppLanguage,
    playlist: Vec<PathBuf>,

    subtitles: Option<SubtitleTrack>,
    external_subtitle: Option<SubtitleTrack>,
    active_sub_source: ActiveSubtitleSource,
    subtitle_delay_ms: i64,
    auto_select_embedded_sub: bool,
    loaded_media_init_path: Option<PathBuf>,
    sub_req_id: u64,
    sub_extracting: bool,
    sub_rx: Option<Receiver<SubExtractResult>>,

    probed_report: Option<MediaProbeReport>,
    probe_rx: Option<Receiver<ProbeAsyncResult>>,
    expanded_tree_nodes: HashSet<String>,

    video_fx: VideoFxConfig,
    aspect_mode: AspectRatioMode,
    loop_a_draft: Option<f64>,
    loop_b_draft: Option<f64>,

    show_info_overlay: bool,
    show_playlist: bool,
    show_media_info_modal: bool,
    show_shortcuts_modal: bool,
    show_about_modal: bool,
    resume_prompt: Option<ResumePrompt>,
    last_resume_record: Instant,

    cast_manager: Option<CastManager>,
    show_cast_modal: bool,
    manual_cast_ip: String,
    cast_ip_focused: bool,
    pending_recast_device: Option<CastDevice>,
    last_cast_live_push: Instant,
    last_cast_push_path: Option<PathBuf>,
    last_cast_push_playing: bool,
    last_cast_push_sub_ver: u64,
    last_cast_push_sub_delay: i64,
    last_cast_push_speed: f64,
    last_cast_push_pts: f64,

    open_menu: Option<TopMenuId>,
    open_submenu: Option<SubmenuId>,
    open_bottom_popup: Option<BottomPopup>,
    file_dialog_open: bool,

    seeking_timeline: bool,
    dragging_volume: bool,
    seekbar_bounds: Rc<Cell<Bounds<Pixels>>>,
    volume_bounds: Rc<Cell<Bounds<Pixels>>>,
    last_mouse_pos: Option<Point<Pixels>>,
    last_mouse_activity: Instant,

    always_on_top: bool,
    fullscreen: bool,
    pending_theme_apply_frames: u8,
    pending_always_on_top_apply: bool,
    icon_applied: bool,

    current_frame_image: Option<Arc<RenderImage>>,
    current_frame_dims: (u32, u32),
    welcome_icon_image: Option<Arc<RenderImage>>,
    last_frame_seq: u64,
    toast: Option<(String, Instant)>,
}

impl Focusable for CineRustApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl CineRustApp {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        screenshots_dir: PathBuf,
        config_dir: PathBuf,
        initial_file: Option<PathBuf>,
    ) -> Self {
        let mut config = PersistedAppConfig::load_or_default(&config_dir);
        config
            .recent_files
            .retain(|p| !is_synthetic_sample(Path::new(p)) && Path::new(p).exists());
        // Never start pinned above other apps even if an older config saved true
        config.always_on_top = false;
        let _ = config.save(&config_dir);

        let dark_mode = config.dark_mode;
        let language = config.language;
        let initial_theme = RouterTheme::from_mode(dark_mode);
        window.set_window_title(language.window_title());
        #[cfg(windows)]
        {
            win32_window::apply_window_icon(window);
            win32_window::apply_window_theme(window, &initial_theme);
            win32_window::apply_always_on_top(window, false);
        }

        let player = PlayerHandle::spawn();
        player.send(PlayerCommand::SetVolume(config.volume));
        player.send(PlayerCommand::SetMuted(config.muted));
        player.send(PlayerCommand::SetEq {
            enabled: false,
            gains_db: [0.0; 5],
        });
        let video_fx = VideoFxConfig::default();
        player.send(PlayerCommand::SetVideoFx(video_fx.clone()));

        let mut playlist: Vec<PathBuf> = config.recent_files.iter().map(PathBuf::from).collect();
        let startup_file = if let Some(f) = initial_file {
            if !playlist.contains(&f) {
                playlist.insert(0, f.clone());
            }
            Some((f, true))
        } else if let Some(last) = config
            .last_played_file
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| !is_synthetic_sample(p) && p.exists())
        {
            if !playlist.contains(&last) {
                playlist.insert(0, last.clone());
            }
            Some((last, false))
        } else {
            playlist.first().cloned().map(|f| (f, false))
        };

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);

        let mut app = Self {
            focus_handle,
            player,
            screenshots_dir,
            config_dir,
            config,
            config_dirty: false,
            last_config_save: Instant::now(),
            dark_mode,
            language,
            playlist,
            subtitles: None,
            external_subtitle: None,
            active_sub_source: ActiveSubtitleSource::None,
            subtitle_delay_ms: 0,
            auto_select_embedded_sub: false,
            loaded_media_init_path: None,
            sub_req_id: 0,
            sub_extracting: false,
            sub_rx: None,
            probed_report: None,
            probe_rx: None,
            expanded_tree_nodes: HashSet::new(),
            video_fx,
            aspect_mode: AspectRatioMode::AutoFit,
            loop_a_draft: None,
            loop_b_draft: None,
            show_info_overlay: false,
            show_playlist: false,
            show_media_info_modal: false,
            show_shortcuts_modal: false,
            show_about_modal: false,
            resume_prompt: None,
            last_resume_record: Instant::now() - Duration::from_secs(5),
            cast_manager: CastManager::new().ok(),
            show_cast_modal: false,
            manual_cast_ip: String::new(),
            cast_ip_focused: false,
            pending_recast_device: None,
            last_cast_live_push: Instant::now() - Duration::from_secs(10),
            last_cast_push_path: None,
            last_cast_push_playing: false,
            last_cast_push_sub_ver: 0,
            last_cast_push_sub_delay: 0,
            last_cast_push_speed: 1.0,
            last_cast_push_pts: 0.0,
            open_menu: None,
            open_submenu: None,
            open_bottom_popup: None,
            file_dialog_open: false,
            seeking_timeline: false,
            dragging_volume: false,
            seekbar_bounds: Rc::new(Cell::new(Bounds::default())),
            volume_bounds: Rc::new(Cell::new(Bounds::default())),
            last_mouse_pos: None,
            last_mouse_activity: Instant::now(),
            always_on_top: false,
            fullscreen: false,
            pending_theme_apply_frames: 4,
            pending_always_on_top_apply: true,
            icon_applied: true,
            current_frame_image: None,
            current_frame_dims: (0, 0),
            welcome_icon_image: None,
            last_frame_seq: 0,
            toast: None,
        };

        if let Some((path, auto_play)) = startup_file {
            app.load_media_path(&path, auto_play);
        }

        // Persist playback position cleanly before closing the window
        let entity_for_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            if let Some(ent) = entity_for_close.upgrade() {
                ent.update(cx, |this, _cx| {
                    this.save_position_before_exit();
                });
            }
            true
        });

        // Adaptive GPU refresh driver: 60Hz while playing video, 12Hz while casting, ~6Hz idle
        cx.spawn(async move |this, cx| {
            loop {
                let delay = this
                    .update(cx, |app, cx| {
                        let d = app.tick_background();
                        cx.notify();
                        d
                    })
                    .unwrap_or(Duration::from_millis(120));
                Timer::after(delay).await;
            }
        })
        .detach();

        app
    }

    pub fn save_position_before_exit(&mut self) {
        let state = self.player.snapshot_state();
        let cast_snap = self.cast_manager.as_ref().map(|m| m.snapshot());
        self.record_current_playback_position(&state, cast_snap.as_ref(), true);
    }

    fn tick_background(&mut self) -> Duration {
        let state = self.player.snapshot_state();
        let cast_snap = self.cast_manager.as_ref().map(|m| m.snapshot());
        let cast_ref = cast_snap.as_ref();

        self.poll_background_tasks(&state, cast_ref);

        let cast_active_now = cast_ref.map(|s| s.is_active()).unwrap_or(false);
        if state.has_media
            && (state.is_playing || cast_active_now || state.telemetry.current_pts >= 5.0)
            && self.last_resume_record.elapsed() >= Duration::from_secs(2)
        {
            self.record_current_playback_position(&state, cast_ref, false);
        }

        self.flush_config_if_due(&state);

        // Expire finished toast
        if let Some((_, until)) = self.toast {
            if Instant::now() >= until {
                self.toast = None;
            }
        }

        let cast_playing = cast_ref
            .map(|s| s.state == CastPlaybackState::Playing)
            .unwrap_or(false);
        let has_new_frame = state
            .latest_frame
            .as_ref()
            .map(|lf| lf.seq_id != self.last_frame_seq)
            .unwrap_or(false);
        if state.is_playing || has_new_frame || self.sub_extracting || self.toast.is_some() {
            Duration::from_millis(16)
        } else if cast_playing || cast_active_now || self.show_cast_modal {
            Duration::from_millis(80)
        } else {
            Duration::from_millis(160)
        }
    }

    fn theme(&self) -> RouterTheme {
        RouterTheme::from_mode(self.dark_mode)
    }

    fn is_any_menu_open(&self) -> bool {
        self.open_menu.is_some() || self.open_bottom_popup.is_some()
    }

    fn close_all_menus(&mut self) {
        self.open_menu = None;
        self.open_submenu = None;
        self.open_bottom_popup = None;
    }

    fn set_language(&mut self, window: &mut Window, lang: AppLanguage) {
        if self.language == lang {
            return;
        }
        self.language = lang;
        self.config.language = lang;
        let _ = self.config.save(&self.config_dir);
        window.set_window_title(lang.window_title());
        self.set_toast(lang.t("Language: English", "Bahasa: Bahasa Indonesia"));
    }

    fn toggle_theme(&mut self, window: &mut Window) {
        self.dark_mode = !self.dark_mode;
        let t = self.theme();
        #[cfg(windows)]
        win32_window::apply_window_theme(window, &t);
        self.pending_theme_apply_frames = 4;
        self.mark_config_dirty();
        let l = self.language;
        self.set_toast(if self.dark_mode {
            l.t("Theme: 9Router Dark", "Tema: Gelap")
        } else {
            l.t("Theme: 9Router Light", "Tema: Terang")
        });
    }

    fn mark_config_dirty(&mut self) {
        self.config_dirty = true;
    }

    fn flush_config_if_due(&mut self, state: &PlayerSharedState) {
        if self.config_dirty && self.last_config_save.elapsed() >= Duration::from_millis(650) {
            self.config.volume = state.volume;
            self.config.muted = state.muted;
            self.config.always_on_top = false;
            self.config.dark_mode = self.dark_mode;
            self.config.language = self.language;
            let _ = self.config.save(&self.config_dir);
            self.config_dirty = false;
            self.last_config_save = Instant::now();
        }
    }

    fn record_current_playback_position(
        &mut self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        force_save_now: bool,
    ) {
        if !state.has_media {
            return;
        }
        let Some(ref cur_path) = state.current_path else {
            return;
        };
        if is_synthetic_sample(cur_path) {
            return;
        }
        if let Some(ref prompt) = self.resume_prompt {
            if &prompt.path == cur_path {
                return;
            }
        }
        let eff_pos = cast_snap
            .filter(|s| s.is_active())
            .map(|s| s.live_position_secs())
            .unwrap_or(state.telemetry.current_pts);
        let dur = state.telemetry.duration_secs;
        self.config.record_resume_position(cur_path, eff_pos, dur);
        self.last_resume_record = Instant::now();
        if force_save_now {
            self.config.volume = state.volume;
            self.config.muted = state.muted;
            self.config.always_on_top = false;
            self.config.dark_mode = self.dark_mode;
            self.config.language = self.language;
            let _ = self.config.save(&self.config_dir);
            self.config_dirty = false;
            self.last_config_save = Instant::now();
        } else {
            self.mark_config_dirty();
        }
    }

    fn load_media_path(&mut self, path: &Path, auto_play: bool) {
        let prev_state = self.player.snapshot_state();
        let prev_cast = self.cast_manager.as_ref().map(|m| m.snapshot());
        if prev_state.has_media && prev_state.current_path.as_deref() != Some(path) {
            self.record_current_playback_position(&prev_state, prev_cast.as_ref(), true);
        }

        if !self.playlist.iter().any(|p| p == path) {
            self.playlist.insert(0, path.to_path_buf());
        }
        if !is_synthetic_sample(path) {
            self.config.push_recent(path);
            self.mark_config_dirty();
        }

        let saved_resume_pos = if !is_synthetic_sample(path) {
            self.config.resume_position_for(path)
        } else {
            None
        };
        if let Some(saved_pos) = saved_resume_pos {
            let fname = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            self.resume_prompt = Some(ResumePrompt {
                path: path.to_path_buf(),
                file_name: fname,
                saved_pos_secs: saved_pos,
                auto_play_if_restart: auto_play,
            });
        } else {
            self.resume_prompt = None;
        }

        self.sub_req_id += 1;
        self.sub_extracting = false;
        self.sub_rx = None;
        self.subtitle_delay_ms = 0;
        self.loop_a_draft = None;
        self.loop_b_draft = None;
        self.probed_report = None;
        self.expanded_tree_nodes.clear();
        self.loaded_media_init_path = None;

        let mut effective_auto_play = if self.resume_prompt.is_some() {
            false
        } else {
            auto_play
        };
        if let Some(ref mgr) = self.cast_manager {
            let snap = mgr.snapshot();
            if snap.is_active() {
                self.pending_recast_device = snap.active_device;
                effective_auto_play = false;
            }
        }

        let srt_sidecar = path.with_extension("srt");
        let vtt_sidecar = path.with_extension("vtt");
        if srt_sidecar.exists() {
            if let Ok(tr) = SubtitleTrack::load_file(&srt_sidecar) {
                self.external_subtitle = Some(tr.clone());
                self.subtitles = Some(tr);
                self.active_sub_source = ActiveSubtitleSource::External;
                self.auto_select_embedded_sub = false;
            } else {
                self.external_subtitle = None;
                self.subtitles = None;
                self.active_sub_source = ActiveSubtitleSource::None;
                self.auto_select_embedded_sub = true;
            }
        } else if vtt_sidecar.exists() {
            if let Ok(tr) = SubtitleTrack::load_file(&vtt_sidecar) {
                self.external_subtitle = Some(tr.clone());
                self.subtitles = Some(tr);
                self.active_sub_source = ActiveSubtitleSource::External;
                self.auto_select_embedded_sub = false;
            } else {
                self.external_subtitle = None;
                self.subtitles = None;
                self.active_sub_source = ActiveSubtitleSource::None;
                self.auto_select_embedded_sub = true;
            }
        } else {
            self.external_subtitle = None;
            self.subtitles = None;
            self.active_sub_source = ActiveSubtitleSource::None;
            self.auto_select_embedded_sub = true;
        }

        let (ptx, prx) = mpsc::channel();
        let probe_path = path.to_path_buf();
        thread::Builder::new()
            .name("cinerust-probe".to_string())
            .spawn(move || {
                let report = crate::probe::probe_media_file(&probe_path);
                let _ = ptx.send(ProbeAsyncResult {
                    path: probe_path,
                    report,
                });
            })
            .ok();
        self.probe_rx = Some(prx);

        self.player.send(PlayerCommand::Load {
            path: path.to_path_buf(),
            auto_play: effective_auto_play,
        });
    }

    fn close_media(&mut self, window: &mut Window) {
        let cur_state = self.player.snapshot_state();
        let cur_cast = self.cast_manager.as_ref().map(|m| m.snapshot());
        self.record_current_playback_position(&cur_state, cur_cast.as_ref(), true);
        self.resume_prompt = None;
        self.sub_req_id += 1;
        self.sub_extracting = false;
        self.sub_rx = None;
        self.subtitles = None;
        self.external_subtitle = None;
        self.active_sub_source = ActiveSubtitleSource::None;
        self.auto_select_embedded_sub = false;
        self.loaded_media_init_path = None;
        self.probed_report = None;
        self.probe_rx = None;
        self.expanded_tree_nodes.clear();
        self.loop_a_draft = None;
        self.loop_b_draft = None;
        if let Some(old) = self.current_frame_image.take() {
            let _ = window.drop_image(old);
        }
        self.current_frame_dims = (0, 0);
        self.last_frame_seq = 0;
        self.pending_recast_device = None;
        if let Some(ref mut mgr) = self.cast_manager {
            mgr.stop_casting();
            mgr.sync_live_playback(None, "No Media Loaded", 0.0, false, 0.0, 1.0, None, 0, 0, None);
        }
        self.last_cast_push_path = None;
        self.player.send(PlayerCommand::Unload);
    }

    fn start_embedded_subtitle_extraction(
        &mut self,
        media_path: &Path,
        track: &StreamTrackInfo,
        silent: bool,
    ) {
        self.sub_req_id += 1;
        let req_id = self.sub_req_id;
        let ordinal = track.ordinal;
        let track_number = track.track_number;
        let label = track.display_label();
        self.active_sub_source = ActiveSubtitleSource::Embedded(ordinal);
        self.sub_extracting = true;
        if !silent {
            let l = self.language;
            self.set_toast(format!(
                "{} #{}...",
                l.t("Loading embedded subtitle track", "Memuat trek subtitel tertanam"),
                ordinal + 1
            ));
        }

        let (tx, rx) = mpsc::channel();
        let path_owned = media_path.to_path_buf();
        let label_owned = label.clone();
        thread::Builder::new()
            .name("cinerust-sub-extract".to_string())
            .spawn(move || {
                let result = extract_embedded_subtitle_track(&path_owned, track_number, &label_owned);
                let _ = tx.send(SubExtractResult {
                    req_id,
                    ordinal,
                    label: label_owned,
                    result,
                    silent,
                });
            })
            .ok();
        self.sub_rx = Some(rx);
    }

    fn poll_background_tasks(
        &mut self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
    ) {
        if let Some(ref rx) = self.probe_rx {
            if let Ok(msg) = rx.try_recv() {
                if state.current_path.as_ref() == Some(&msg.path) {
                    if let Ok(rep) = msg.report {
                        self.probed_report = Some(rep);
                    }
                }
                self.probe_rx = None;
            }
        }

        if let Some(ref rx) = self.sub_rx {
            if let Ok(msg) = rx.try_recv() {
                self.sub_extracting = false;
                self.sub_rx = None;
                if msg.req_id == self.sub_req_id {
                    match msg.result {
                        Ok(track) => {
                            let count = track.cues.len();
                            self.subtitles = Some(track);
                            self.active_sub_source = ActiveSubtitleSource::Embedded(msg.ordinal);
                            if !msg.silent {
                                let l = self.language;
                                self.set_toast(format!(
                                    "{} {} ({count} {})",
                                    l.t("Loaded", "Dimuat"),
                                    msg.label,
                                    l.t("cues", "baris")
                                ));
                            }
                        }
                        Err(err) => {
                            self.subtitles = None;
                            self.active_sub_source = ActiveSubtitleSource::None;
                            if !msg.silent {
                                self.set_toast(err);
                            }
                        }
                    }
                }
            }
        }

        if state.has_media && self.loaded_media_init_path.as_ref() != state.current_path.as_ref() {
            if let (Some(ref cur_path), Some(ref info)) = (&state.current_path, &state.stream_info) {
                self.loaded_media_init_path = Some(cur_path.clone());
                if self.auto_select_embedded_sub && !info.subtitle_tracks.is_empty() {
                    self.auto_select_embedded_sub = false;
                    if let Some(best) =
                        pick_preferred_embedded_subtitle(&info.subtitle_tracks, self.language)
                    {
                        self.start_embedded_subtitle_extraction(cur_path, &best, true);
                    }
                }
            }
        }

        if !self.sub_extracting && state.has_media && self.pending_recast_device.is_some() {
            if let Some(ref cur_path) = state.current_path {
                if self.loaded_media_init_path.as_ref() == Some(cur_path) {
                    if let Some(dev) = self.pending_recast_device.take() {
                        let dev_name = dev.name.clone();
                        if let Some(ref mut mgr) = self.cast_manager {
                            match mgr.cast_to_device(
                                dev,
                                cur_path,
                                &state.file_name,
                                state.telemetry.duration_secs,
                                0.0,
                                self.subtitles.as_ref(),
                                self.subtitle_delay_ms,
                                state.stream_info.as_ref(),
                            ) {
                                Ok(()) => {
                                    self.player.send(PlayerCommand::Pause);
                                    let l = self.language;
                                    self.set_toast(format!(
                                        "{} {dev_name}...",
                                        l.t("Casting to", "Menayangkan ke")
                                    ));
                                }
                                Err(err) => {
                                    let l = self.language;
                                    self.set_toast(format!(
                                        "{}: {err}",
                                        l.t("Cast failed", "Transmisi gagal")
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut web_events = Vec::new();
        if let Some(ref mgr) = self.cast_manager {
            while let Some(ev) = mgr.try_recv_web_control() {
                web_events.push(ev);
            }
        }
        let cast_active = cast_snap.map(|s| s.is_active()).unwrap_or(false);
        for ev in web_events {
            match ev {
                WebControlEvent::Play => {
                    if cast_active {
                        if let Some(ref mgr) = self.cast_manager {
                            mgr.send_command(CastCommand::Play);
                        }
                    } else if state.has_media {
                        self.player.send(PlayerCommand::Play);
                    }
                }
                WebControlEvent::Pause => {
                    if cast_active {
                        if let Some(ref mgr) = self.cast_manager {
                            mgr.send_command(CastCommand::Pause);
                        }
                    } else if state.has_media {
                        self.player.send(PlayerCommand::Pause);
                    }
                }
                WebControlEvent::Seek(pts) => {
                    if cast_active {
                        if let Some(ref mgr) = self.cast_manager {
                            mgr.send_command(CastCommand::Seek(pts));
                        }
                    } else if state.has_media {
                        self.player.send(PlayerCommand::Seek(pts));
                    }
                }
            }
        }

        self.sync_live_cast_state(state, cast_snap, false);
    }

    fn sync_live_cast_state(
        &mut self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        force: bool,
    ) {
        if self.cast_manager.is_none() {
            return;
        }
        let (eff_playing, eff_pts, eff_speed) = if let Some(cs) = cast_snap.filter(|s| s.is_active()) {
            (
                cs.state == CastPlaybackState::Playing,
                cs.live_position_secs(),
                cs.playback_speed,
            )
        } else {
            (state.is_playing, state.telemetry.current_pts, state.speed)
        };

        let cur_path = if state.has_media {
            state.current_path.as_deref()
        } else {
            None
        };
        let path_changed = self.last_cast_push_path.as_deref() != cur_path;
        let playing_changed = self.last_cast_push_playing != eff_playing;
        let sub_changed = self.last_cast_push_sub_ver != self.sub_req_id
            || self.last_cast_push_sub_delay != self.subtitle_delay_ms;
        let speed_changed = (self.last_cast_push_speed - eff_speed).abs() > 0.01;
        let elapsed = self.last_cast_live_push.elapsed();
        let expected_pts = if self.last_cast_push_playing {
            self.last_cast_push_pts + elapsed.as_secs_f64() * self.last_cast_push_speed
        } else {
            self.last_cast_push_pts
        };
        let jump_detected = (eff_pts - expected_pts).abs() > 0.35;
        let periodic_due = elapsed >= Duration::from_millis(180)
            && (eff_playing || (eff_pts - self.last_cast_push_pts).abs() > 0.05);

        if force
            || path_changed
            || playing_changed
            || (sub_changed && !self.sub_extracting)
            || speed_changed
            || jump_detected
            || periodic_due
        {
            if let Some(ref mgr) = self.cast_manager {
                mgr.sync_live_playback(
                    cur_path,
                    &state.file_name,
                    state.telemetry.duration_secs,
                    eff_playing,
                    eff_pts,
                    eff_speed,
                    self.subtitles.as_ref(),
                    self.sub_req_id,
                    self.subtitle_delay_ms,
                    state.stream_info.as_ref(),
                );
            }
            self.last_cast_live_push = Instant::now();
            self.last_cast_push_path = cur_path.map(Path::to_path_buf);
            self.last_cast_push_playing = eff_playing;
            if !self.sub_extracting {
                self.last_cast_push_sub_ver = self.sub_req_id;
                self.last_cast_push_sub_delay = self.subtitle_delay_ms;
            }
            self.last_cast_push_speed = eff_speed;
            self.last_cast_push_pts = eff_pts;
        }
    }

    fn toggle_play_pause_unified(
        &mut self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
    ) {
        self.resume_prompt = None;
        if let Some(cs) = cast_snap.filter(|s| s.is_active()) {
            let pausing = cs.state == CastPlaybackState::Playing;
            if pausing {
                self.record_current_playback_position(state, cast_snap, true);
            }
            if let Some(ref mgr) = self.cast_manager {
                mgr.send_command(if pausing {
                    CastCommand::Pause
                } else {
                    CastCommand::Play
                });
            }
        } else if state.has_media {
            if state.is_playing {
                self.record_current_playback_position(state, cast_snap, true);
            }
            self.player.send(PlayerCommand::TogglePlayPause);
        }
    }

    fn seek_unified(
        &mut self,
        target_secs: f64,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
    ) {
        let clamped = target_secs.max(0.0);
        self.resume_prompt = None;
        if let Some(ref cur_path) = state.current_path {
            if !is_synthetic_sample(cur_path) {
                self.config
                    .record_resume_position(cur_path, clamped, state.telemetry.duration_secs);
                self.mark_config_dirty();
            }
        }
        if cast_snap.map(|s| s.is_active()).unwrap_or(false) {
            if let Some(ref mgr) = self.cast_manager {
                mgr.send_command(CastCommand::Seek(clamped));
            }
        } else if state.has_media {
            self.player.send(PlayerCommand::Seek(clamped));
        }
    }

    fn stop_unified(&mut self, state: &PlayerSharedState, cast_snap: Option<&CastSnapshot>) {
        if cast_snap.map(|s| s.is_active()).unwrap_or(false) {
            self.stop_casting_and_align_local(cast_snap);
        } else if state.has_media {
            self.player.send(PlayerCommand::Stop);
        }
    }

    fn set_volume_unified(
        &mut self,
        next_vol: f32,
        muted: bool,
        cast_snap: Option<&CastSnapshot>,
    ) {
        let clamped = next_vol.clamp(0.0, 1.2);
        if muted && clamped > 0.01 {
            self.player.send(PlayerCommand::SetMuted(false));
        }
        self.player.send(PlayerCommand::SetVolume(clamped));
        self.mark_config_dirty();
        if cast_snap.map(|s| s.is_active()).unwrap_or(false) {
            if let Some(ref mgr) = self.cast_manager {
                mgr.send_command(CastCommand::SetVolume(clamped.min(1.0)));
            }
        }
    }

    fn toggle_mute_unified(
        &mut self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
    ) {
        let next_muted = !state.muted;
        self.player.send(PlayerCommand::SetMuted(next_muted));
        self.mark_config_dirty();
        if cast_snap.map(|s| s.is_active()).unwrap_or(false) {
            if let Some(ref mgr) = self.cast_manager {
                let target_vol = if next_muted {
                    0.0
                } else {
                    state.volume.min(1.0)
                };
                mgr.send_command(CastCommand::SetVolume(target_vol));
            }
        }
    }

    fn stop_casting_and_align_local(&mut self, cast_snap: Option<&CastSnapshot>) {
        let cur_state = self.player.snapshot_state();
        self.record_current_playback_position(&cur_state, cast_snap, true);
        let resume_pts = cast_snap
            .filter(|s| s.is_active())
            .map(|s| s.live_position_secs());
        self.pending_recast_device = None;
        if let Some(ref mut mgr) = self.cast_manager {
            mgr.stop_casting();
        }
        if let Some(pts) = resume_pts {
            if pts > 0.2 {
                self.player.send(PlayerCommand::Seek(pts));
            }
        }
        let l = self.language;
        self.set_toast(l.t("Cast session disconnected", "Sesi transmisi diputus"));
    }

    fn open_cast_modal(
        &mut self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
    ) {
        self.show_cast_modal = true;
        self.cast_ip_focused = false;
        self.sync_live_cast_state(state, cast_snap, true);
        if let Some(ref mgr) = self.cast_manager {
            mgr.start_scan();
        }
    }

    fn cast_to_device_now(
        &mut self,
        dev: CastDevice,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
    ) {
        let l = self.language;
        if let Some(ref media_path) = state.current_path {
            let dev_name = dev.name.clone();
            let start_at = cast_snap
                .filter(|s| s.is_active())
                .map(|s| s.live_position_secs())
                .unwrap_or(state.telemetry.current_pts);
            if let Some(ref mut mgr) = self.cast_manager {
                match mgr.cast_to_device(
                    dev,
                    media_path,
                    &state.file_name,
                    state.telemetry.duration_secs,
                    start_at,
                    self.subtitles.as_ref(),
                    self.subtitle_delay_ms,
                    state.stream_info.as_ref(),
                ) {
                    Ok(()) => {
                        self.player.send(PlayerCommand::Pause);
                        self.set_toast(format!(
                            "{} {dev_name}...",
                            l.t("Casting to", "Menayangkan ke")
                        ));
                    }
                    Err(err) => {
                        self.set_toast(format!(
                            "{}: {err}",
                            l.t("Cast failed", "Transmisi gagal")
                        ));
                    }
                }
            }
        } else {
            self.set_toast(l.t(
                "Open a video file first before casting",
                "Buka file video terlebih dahulu sebelum transmisi",
            ));
        }
    }

    fn probe_manual_cast_ip(&mut self) {
        let ip_txt = self.manual_cast_ip.trim().to_string();
        if ip_txt.is_empty() {
            return;
        }
        if let Some(ref mgr) = self.cast_manager {
            match mgr.add_manual_ip(&ip_txt) {
                Ok(msg) => self.set_toast(msg),
                Err(err) => self.set_toast(err),
            }
        }
    }

    fn play_adjacent(&mut self, state: &PlayerSharedState, delta: isize) {
        if self.playlist.is_empty() {
            return;
        }
        let cur_idx = state
            .current_path
            .as_ref()
            .and_then(|p| self.playlist.iter().position(|item| item == p))
            .unwrap_or(0) as isize;
        let len = self.playlist.len() as isize;
        let next_idx = ((cur_idx + delta).rem_euclid(len)) as usize;
        let next_path = self.playlist[next_idx].clone();
        self.load_media_path(&next_path, true);
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(3)));
    }

    fn toggle_always_on_top(&mut self, window: &mut Window) {
        self.always_on_top = !self.always_on_top;
        #[cfg(windows)]
        win32_window::apply_always_on_top(window, self.always_on_top);
        self.pending_always_on_top_apply = false;
        self.mark_config_dirty();
        let l = self.language;
        self.set_toast(if self.always_on_top {
            l.t("Always on Top: ON", "Selalu di Atas: AKTIF")
        } else {
            l.t("Always on Top: OFF", "Selalu di Atas: NONAKTIF")
        });
    }

    fn toggle_fullscreen(&mut self, window: &mut Window) {
        let was_fs = window.is_fullscreen();
        window.toggle_fullscreen();
        self.fullscreen = !was_fs;
        self.last_mouse_activity = Instant::now();
        self.close_all_menus();
        if was_fs {
            self.pending_theme_apply_frames = 4;
            self.pending_always_on_top_apply = true;
        }
    }

    fn open_file_dialog(&mut self, cx: &mut Context<Self>) {
        if self.file_dialog_open {
            return;
        }
        self.file_dialog_open = true;
        let filter_label = self
            .language
            .t("Video & Audio Files", "File Video & Audio")
            .to_string();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("cinerust-open-media-dialog".to_string())
            .spawn(move || {
                let picked = rfd::FileDialog::new()
                    .add_filter(
                        &filter_label,
                        &[
                            "mp4", "mkv", "avi", "mov", "webm", "wmv", "m4v", "ts", "mpg", "mpeg",
                            "flv", "wav", "mp3", "flac", "aac", "m4a", "ogg",
                        ],
                    )
                    .pick_files();
                let _ = tx.send(picked);
            })
            .ok();

        cx.spawn(async move |this, cx| {
            let picked = loop {
                match rx.try_recv() {
                    Ok(res) => break res,
                    Err(mpsc::TryRecvError::Disconnected) => break None,
                    Err(mpsc::TryRecvError::Empty) => {
                        Timer::after(Duration::from_millis(40)).await;
                    }
                }
            };
            let _ = this.update(cx, |app, cx| {
                app.file_dialog_open = false;
                if let Some(paths) = picked {
                    if let Some(first) = paths.first().cloned() {
                        for p in paths.iter().skip(1) {
                            if !app.playlist.iter().any(|x| x == p) {
                                app.playlist.push(p.clone());
                            }
                        }
                        app.load_media_path(&first, true);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_subtitle_dialog(&mut self, cx: &mut Context<Self>) {
        if self.file_dialog_open {
            return;
        }
        self.file_dialog_open = true;
        let filter_label = self
            .language
            .t("Subtitle Files", "File Subtitel")
            .to_string();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("cinerust-open-sub-dialog".to_string())
            .spawn(move || {
                let picked = rfd::FileDialog::new()
                    .add_filter(&filter_label, &["srt", "vtt"])
                    .pick_file();
                let _ = tx.send(picked);
            })
            .ok();

        cx.spawn(async move |this, cx| {
            let picked = loop {
                match rx.try_recv() {
                    Ok(res) => break res,
                    Err(mpsc::TryRecvError::Disconnected) => break None,
                    Err(mpsc::TryRecvError::Empty) => {
                        Timer::after(Duration::from_millis(40)).await;
                    }
                }
            };
            let _ = this.update(cx, |app, cx| {
                app.file_dialog_open = false;
                if let Some(path) = picked {
                    app.load_external_subtitle_path(&path);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_external_subtitle_path(&mut self, path: &Path) {
        let l = self.language;
        match SubtitleTrack::load_file(path) {
            Ok(track) => {
                let count = track.cues.len();
                self.sub_req_id += 1;
                self.sub_extracting = false;
                self.external_subtitle = Some(track.clone());
                self.subtitles = Some(track);
                self.active_sub_source = ActiveSubtitleSource::External;
                self.set_toast(format!(
                    "{} ({count} {})",
                    l.t("Loaded external subtitle", "Subtitel eksternal dimuat"),
                    l.t("cues", "baris")
                ));
            }
            Err(e) => self.set_toast(format!(
                "{}: {e}",
                l.t("Subtitle error", "Kesalahan subtitel")
            )),
        }
    }

    fn save_screenshot(&mut self) {
        let l = self.language;
        let _ = std::fs::create_dir_all(&self.screenshots_dir);
        let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
        let out_path = self.screenshots_dir.join(format!("cinerust_shot_{stamp}.png"));
        match self.player.export_current_frame_png(&out_path) {
            Ok(()) => self.set_toast(format!(
                "{}: {}",
                l.t("Snapshot saved", "Tangkapan layar disimpan"),
                out_path.display()
            )),
            Err(e) => self.set_toast(format!(
                "{}: {e}",
                l.t("Snapshot failed", "Tangkapan layar gagal")
            )),
        }
    }

    fn reset_filters_and_sync(&mut self) {
        self.video_fx = VideoFxConfig::default();
        self.aspect_mode = AspectRatioMode::AutoFit;
        self.subtitle_delay_ms = 0;
        self.loop_a_draft = None;
        self.loop_b_draft = None;
        self.player.send(PlayerCommand::SetVideoFx(self.video_fx.clone()));
        self.player.send(PlayerCommand::SetSpeed(1.0));
        self.player.send(PlayerCommand::SetLoopAB(None, None));
        let l = self.language;
        self.set_toast(l.t(
            "Reset video filters, aspect ratio, speed & subtitle sync",
            "Filter video, rasio aspek, kecepatan & sinkronisasi subtitel diatur ulang",
        ));
    }

    fn confirm_resume_continue(&mut self, cast_snap: Option<&CastSnapshot>) {
        let Some(prompt) = self.resume_prompt.take() else {
            return;
        };
        let saved_hms = format_hms(prompt.saved_pos_secs);
        let target = prompt.saved_pos_secs.max(0.0);
        if cast_snap.map(|s| s.is_active()).unwrap_or(false) {
            if let Some(ref mgr) = self.cast_manager {
                mgr.send_command(CastCommand::Seek(target));
                mgr.send_command(CastCommand::Play);
            }
        } else {
            self.player.send(PlayerCommand::Seek(target));
            self.player.send(PlayerCommand::Play);
        }
        let l = self.language;
        self.set_toast(format!(
            "{} {saved_hms}",
            l.t("Resumed at", "Dilanjutkan dari")
        ));
    }

    fn confirm_resume_restart(&mut self) {
        let Some(prompt) = self.resume_prompt.take() else {
            return;
        };
        self.config.clear_resume_position(&prompt.path);
        self.mark_config_dirty();
        self.player.send(PlayerCommand::Seek(0.0));
        if prompt.auto_play_if_restart {
            self.player.send(PlayerCommand::Play);
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.player.snapshot_state();
        let cast_snap = self.cast_manager.as_ref().map(|m| m.snapshot());
        let cast_ref = cast_snap.as_ref();
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let ctrl = ks.modifiers.control;

        // Direct IP text input handling inside Cast modal
        if self.show_cast_modal && self.cast_ip_focused {
            match key {
                "escape" => {
                    self.cast_ip_focused = false;
                    cx.notify();
                    return;
                }
                "enter" => {
                    self.probe_manual_cast_ip();
                    cx.notify();
                    return;
                }
                "backspace" => {
                    self.manual_cast_ip.pop();
                    cx.notify();
                    return;
                }
                "delete" => {
                    self.manual_cast_ip.clear();
                    cx.notify();
                    return;
                }
                "v" if ctrl => {
                    if let Some(item) = cx.read_from_clipboard() {
                        if let Some(txt) = item.text() {
                            for ch in txt.chars() {
                                if ch.is_ascii_alphanumeric() || ch == '.' || ch == ':' || ch == '-' {
                                    if self.manual_cast_ip.len() < 48 {
                                        self.manual_cast_ip.push(ch);
                                    }
                                }
                            }
                            cx.notify();
                        }
                    }
                    return;
                }
                _ => {
                    if !ctrl && !ks.modifiers.alt && !ks.modifiers.platform {
                        if let Some(ref ch_str) = ks.key_char {
                            for ch in ch_str.chars() {
                                if !ch.is_control() && self.manual_cast_ip.len() < 48 {
                                    self.manual_cast_ip.push(ch);
                                }
                            }
                            cx.notify();
                            return;
                        }
                    }
                }
            }
        }

        // Instant Enter confirmation while Continue Playback? prompt is open
        if self.resume_prompt.is_some() && key == "enter" {
            self.confirm_resume_continue(cast_ref);
            cx.notify();
            return;
        }

        match key {
            "o" if ctrl => {
                self.close_all_menus();
                self.open_file_dialog(cx);
            }
            "k" if ctrl => {
                self.close_all_menus();
                if self.show_cast_modal {
                    self.show_cast_modal = false;
                    self.cast_ip_focused = false;
                } else {
                    self.open_cast_modal(&state, cast_ref);
                }
            }
            "i" if ctrl => {
                self.close_all_menus();
                self.show_media_info_modal = !self.show_media_info_modal;
            }
            "i" if !ctrl => {
                self.show_info_overlay = !self.show_info_overlay;
            }
            "space" if state.has_media => {
                self.toggle_play_pause_unified(&state, cast_ref);
            }
            "left" if state.has_media => {
                let cur_pos = cast_ref
                    .filter(|s| s.is_active())
                    .map(|s| s.live_position_secs())
                    .unwrap_or(state.telemetry.current_pts);
                self.seek_unified((cur_pos - 10.0).max(0.0), &state, cast_ref);
            }
            "right" if state.has_media => {
                let cur_pos = cast_ref
                    .filter(|s| s.is_active())
                    .map(|s| s.live_position_secs())
                    .unwrap_or(state.telemetry.current_pts);
                self.seek_unified(cur_pos + 10.0, &state, cast_ref);
            }
            "up" => {
                self.set_volume_unified(state.volume + 0.05, state.muted, cast_ref);
            }
            "down" => {
                self.set_volume_unified(state.volume - 0.05, state.muted, cast_ref);
            }
            "m" if !ctrl => {
                self.toggle_mute_unified(&state, cast_ref);
            }
            "s" if !ctrl && state.has_media => {
                self.save_screenshot();
            }
            "f11" => {
                self.toggle_fullscreen(window);
            }
            "escape" => {
                if self.is_any_menu_open() {
                    self.close_all_menus();
                } else if self.resume_prompt.is_some()
                    || self.show_media_info_modal
                    || self.show_shortcuts_modal
                    || self.show_about_modal
                    || self.show_cast_modal
                {
                    self.resume_prompt = None;
                    self.show_media_info_modal = false;
                    self.show_shortcuts_modal = false;
                    self.show_about_modal = false;
                    self.show_cast_modal = false;
                    self.cast_ip_focused = false;
                } else if window.is_fullscreen() {
                    self.toggle_fullscreen(window);
                }
            }
            _ => return,
        }
        cx.notify();
    }

    fn handle_dropped_files(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        for p in paths.paths() {
            let ext = p
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "srt" || ext == "vtt" {
                self.load_external_subtitle_path(p);
            } else {
                self.load_media_path(p, true);
            }
        }
        cx.notify();
    }

    fn handle_scroll_wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        if self.show_playlist
            || self.show_media_info_modal
            || self.show_cast_modal
            || self.show_shortcuts_modal
            || self.show_about_modal
            || self.resume_prompt.is_some()
            || self.is_any_menu_open()
        {
            return;
        }
        let dy = f32::from(event.delta.pixel_delta(px(24.0)).y);
        if dy.abs() > 0.5 {
            let state = self.player.snapshot_state();
            let cast_snap = self.cast_manager.as_ref().map(|m| m.snapshot());
            let delta = if dy > 0.0 { 0.05 } else { -0.05 };
            self.set_volume_unified(state.volume + delta, state.muted, cast_snap.as_ref());
            cx.notify();
        }
    }

    fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.last_mouse_pos = Some(event.position);
        self.last_mouse_activity = Instant::now();

        if self.seeking_timeline {
            let bounds = self.seekbar_bounds.get();
            let w = f32::from(bounds.size.width);
            if w > 1.0 {
                let frac = ((f32::from(event.position.x) - f32::from(bounds.origin.x)) / w)
                    .clamp(0.0, 1.0) as f64;
                let state = self.player.snapshot_state();
                let cast_snap = self.cast_manager.as_ref().map(|m| m.snapshot());
                let dur = state.telemetry.duration_secs.max(0.001);
                self.seek_unified(frac * dur, &state, cast_snap.as_ref());
                cx.notify();
            }
        } else if self.dragging_volume {
            let bounds = self.volume_bounds.get();
            let w = f32::from(bounds.size.width);
            if w > 1.0 {
                let frac = ((f32::from(event.position.x) - f32::from(bounds.origin.x)) / w)
                    .clamp(0.0, 1.0);
                let state = self.player.snapshot_state();
                let cast_snap = self.cast_manager.as_ref().map(|m| m.snapshot());
                self.set_volume_unified(frac * 1.2, state.muted, cast_snap.as_ref());
                cx.notify();
            }
        } else if self.fullscreen || self.seekbar_bounds.get().contains(&event.position) {
            cx.notify();
        }
    }

    fn handle_mouse_up(&mut self, _event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.seeking_timeline || self.dragging_volume {
            self.seeking_timeline = false;
            self.dragging_volume = false;
            cx.notify();
        }
    }
}

impl Render for CineRustApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Sync Win32 DWM titlebar/border colors, icon & Z-order
        let t = self.theme();
        self.fullscreen = window.is_fullscreen();
        #[cfg(windows)]
        {
            if !self.icon_applied {
                win32_window::apply_window_icon(window);
                self.icon_applied = true;
            }
            if self.pending_theme_apply_frames > 0 {
                self.pending_theme_apply_frames -= 1;
                win32_window::apply_window_theme(window, &t);
            }
            if self.pending_always_on_top_apply {
                self.pending_always_on_top_apply = false;
                win32_window::apply_always_on_top(window, self.always_on_top);
            }
        }

        let state = self.player.snapshot_state();
        let cast_snap = self.cast_manager.as_ref().map(|m| m.snapshot());
        let cast_ref = cast_snap.as_ref();

        // Keep DirectX 11 Polychrome texture atlas leak-free:
        // Drop welcome icon when media is loaded, and drop old frame immediately on swap.
        if state.has_media {
            if let Some(icon_img) = self.welcome_icon_image.take() {
                let _ = window.drop_image(icon_img);
            }
            if let Some(ref lf) = state.latest_frame {
                if lf.seq_id != self.last_frame_seq {
                    if let Some(new_img) = rgba_frame_to_render_image(lf.width, lf.height, &lf.rgba) {
                        if let Some(old_img) = self.current_frame_image.replace(new_img) {
                            let _ = window.drop_image(old_img);
                        }
                        self.current_frame_dims = (lf.width, lf.height);
                        self.last_frame_seq = lf.seq_id;
                    }
                }
            }
        } else {
            if let Some(old_img) = self.current_frame_image.take() {
                let _ = window.drop_image(old_img);
            }
            self.current_frame_dims = (0, 0);
            if self.welcome_icon_image.is_none() {
                self.welcome_icon_image = make_app_icon_render_image();
            }
        }

        let win_h = f32::from(window.viewport_size().height);
        let show_bottom_bar = if !self.fullscreen || !state.is_playing || !state.has_media {
            true
        } else {
            let near_bottom = self
                .last_mouse_pos
                .map(|p| f32::from(p.y) >= win_h - 116.0)
                .unwrap_or(false);
            let recently_active = self.last_mouse_activity.elapsed() < Duration::from_millis(2600);
            near_bottom
                || recently_active
                || self.is_any_menu_open()
                || self.seeking_timeline
                || self.dragging_volume
        };

        let cast_active_stage = cast_ref.map(|s| s.is_active()).unwrap_or(false);
        let stage_bg = if state.has_media || cast_active_stage {
            t.stage_bg
        } else {
            t.bg
        };

        let mut root = div()
            .id("cinerust_root")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .font_family(FONT_UI)
            .text_color(t.text_main)
            .relative()
            .overflow_hidden()
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.handle_dropped_files(paths, cx);
            }))
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _window, cx| {
                this.handle_scroll_wheel(ev, cx);
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _window, cx| {
                this.handle_mouse_move(ev, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _window, cx| {
                    this.handle_mouse_up(ev, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseDownEvent, _window, cx| {
                    let mut changed = false;
                    if this.is_any_menu_open() {
                        this.close_all_menus();
                        changed = true;
                    }
                    if this.cast_ip_focused {
                        this.cast_ip_focused = false;
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            );

        // Top menu & toolbar (hidden in fullscreen)
        if !self.fullscreen {
            root = root.child(self.render_top_bar(&state, cast_ref, &t, cx));
        }

        // Middle workspace: Video stage + optional right Playlist drawer
        let mut middle = div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_row()
            .bg(stage_bg)
            .relative()
            .child(self.render_video_stage(&state, cast_ref, show_bottom_bar, &t, cx));

        if self.show_playlist && !self.fullscreen {
            middle = middle.child(self.render_playlist_drawer(&state, &t, cx));
        }
        root = root.child(middle);

        // Bottom transport bar (windowed) OR auto-hiding floating glass capsule (fullscreen)
        if !self.fullscreen {
            if show_bottom_bar {
                root = root.child(self.render_bottom_bar(&state, cast_ref, &t, cx));
            }
        } else if show_bottom_bar {
            root = root.child(self.render_floating_fullscreen_bar(&state, cast_ref, cx));
        }

        // Modals (highest deferred priority)
        if self.show_media_info_modal {
            root = root.child(deferred(self.render_media_info_modal(&state, &t, cx)).with_priority(3));
        }
        if self.show_cast_modal {
            root = root.child(deferred(self.render_cast_modal(&state, cast_ref, &t, cx)).with_priority(3));
        }
        if self.show_shortcuts_modal {
            root = root.child(deferred(self.render_shortcuts_modal(&t, cx)).with_priority(3));
        }
        if self.show_about_modal {
            root = root.child(deferred(self.render_about_modal(&t, cx)).with_priority(3));
        }
        if self.resume_prompt.is_some() {
            root = root.child(
                deferred(self.render_resume_prompt_modal(&state, cast_ref, &t, cx)).with_priority(4),
            );
        }

        root
    }
}

// ---------------------------------------------------------------------------
// Top Bar & Desktop Cascading Menus
// ---------------------------------------------------------------------------

impl CineRustApp {
    fn render_top_bar(
        &self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.language;
        let is_casting = cast_snap.map(|s| s.is_active()).unwrap_or(false);

        let mut left = div().flex().items_center().gap(px(2.0));
        let menus: &[(TopMenuId, &str)] = &[
            (TopMenuId::Media, l.t("Media", "Media")),
            (TopMenuId::Playback, l.t("Playback", "Pemutaran")),
            (TopMenuId::Audio, l.t("Audio", "Audio")),
            (TopMenuId::Video, l.t("Video", "Video")),
            (TopMenuId::Subtitle, l.t("Subtitle", "Subtitel")),
            (TopMenuId::Tools, l.t("Tools", "Alat")),
            (TopMenuId::View, l.t("View", "Tampilan")),
            (TopMenuId::Help, l.t("Help", "Bantuan")),
        ];

        for &(menu_id, label) in menus {
            let is_open = self.open_menu == Some(menu_id);
            let bg_col = if is_open { t.brand_tint } else { rgba(0x00000000) };
            let txt_col = if is_open { t.brand } else { t.text_main };
            let hover_bg = if is_open { t.brand_tint } else { t.surface_hover };

            let trigger = div()
                .id(("top_menu", menu_id as usize))
                .px(px(8.0))
                .h(px(24.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .cursor_pointer()
                .bg(bg_col)
                .hover(move |s| s.bg(hover_bg))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(txt_col)
                .child(label.to_string())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        this.open_bottom_popup = None;
                        this.open_submenu = None;
                        if this.open_menu == Some(menu_id) {
                            this.open_menu = None;
                        } else {
                            this.open_menu = Some(menu_id);
                        }
                        cx.notify();
                    }),
                )
                .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                    if *hovered && this.open_menu.is_some() && this.open_menu != Some(menu_id) {
                        this.open_menu = Some(menu_id);
                        this.open_submenu = None;
                        cx.notify();
                    }
                }));

            let mut wrapper = div().relative().child(trigger);
            if is_open {
                let dropdown = self.render_menu_dropdown(menu_id, state, cast_snap, t, cx);
                wrapper = wrapper.child(
                    deferred(
                        anchored()
                            .anchor(Corner::TopLeft)
                            .offset(point(px(0.0), px(4.0)))
                            .snap_to_window_with_margin(px(6.0))
                            .child(dropdown),
                    )
                    .with_priority(1),
                );
            }
            left = left.child(wrapper);
        }

        // Top-right actions: Media Info (single consolidated button), Theme, Cast, Playlist, Fullscreen
        let mut right = div().flex().items_center().gap(px(5.0));

        if state.has_media {
            if let Some(ref info) = state.stream_info {
                let tip = self.build_media_info_tooltip(info);
                right = right.child(
                    self.header_action_button(
                        "top_media_info",
                        VectorIcon::Info,
                        Some(l.t("Media Info", "Info Media")),
                        self.show_media_info_modal,
                        tip,
                        t,
                        cx.listener(|this, _ev: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.show_media_info_modal = !this.show_media_info_modal;
                            cx.notify();
                        }),
                    ),
                );
                right = right.child(hairline_v(15.0, t.border));
            }
        }

        let (theme_icon, theme_tip) = if self.dark_mode {
            (
                VectorIcon::Sun,
                l.t("Switch to Light Theme", "Beralih ke Tema Terang"),
            )
        } else {
            (
                VectorIcon::Moon,
                l.t("Switch to Dark Theme", "Beralih ke Tema Gelap"),
            )
        };
        right = right.child(self.header_action_button(
            "top_theme_toggle",
            theme_icon,
            None,
            false,
            theme_tip.to_string(),
            t,
            cx.listener(|this, _ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.close_all_menus();
                this.toggle_theme(window);
                cx.notify();
            }),
        ));

        let cast_tip = if is_casting {
            l.t(
                "Casting Active — Click to manage Cast device (Ctrl+K)",
                "Transmisi Aktif — Klik untuk mengelola perangkat (Ctrl+K)",
            )
        } else {
            l.t(
                "Cast to Device on Same Network (Ctrl+K)",
                "Transmisi ke Perangkat di Jaringan Sama (Ctrl+K)",
            )
        };
        right = right.child(self.header_action_button(
            "top_cast_btn",
            VectorIcon::Cast,
            Some(l.t("Cast", "Transmisi")),
            is_casting || self.show_cast_modal,
            cast_tip.to_string(),
            t,
            cx.listener(|this, _ev: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.close_all_menus();
                if this.show_cast_modal {
                    this.show_cast_modal = false;
                    this.cast_ip_focused = false;
                } else {
                    let st = this.player.snapshot_state();
                    let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                    this.open_cast_modal(&st, cs.as_ref());
                }
                cx.notify();
            }),
        ));

        right = right.child(self.header_action_button(
            "top_playlist_btn",
            VectorIcon::Playlist,
            Some(l.t("Playlist", "Daftar Putar")),
            self.show_playlist,
            l.t("Toggle Playlist Sidebar", "Tampilkan / Sembunyikan Daftar Putar")
                .to_string(),
            t,
            cx.listener(|this, _ev: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.close_all_menus();
                this.show_playlist = !this.show_playlist;
                cx.notify();
            }),
        ));

        // Primary Coral Fullscreen CTA
        let fs_hover = t.brand_hover;
        let fs_btn = div()
            .id("top_fullscreen_btn")
            .h(px(24.0))
            .px(px(9.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .cursor_pointer()
            .bg(t.brand)
            .border_1()
            .border_color(t.brand_hover)
            .hover(move |s| s.bg(fs_hover))
            .child(icon_svg(VectorIcon::FullscreenEnter, 11.5, rgb(0xFFFFFF)))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(l.t("Fullscreen", "Layar Penuh").to_string()),
            )
            .tooltip(make_tooltip(
                l.t(
                    "Toggle Borderless Fullscreen (F11)",
                    "Alihkan Layar Penuh Tanpa Bingkai (F11)",
                ),
                *t,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.toggle_fullscreen(window);
                    cx.notify();
                }),
            );
        right = right.child(fs_btn);

        div()
            .w_full()
            .h(px(36.0))
            .flex_none()
            .px(px(10.0))
            .flex()
            .items_center()
            .justify_between()
            .bg(t.surface)
            .border_t_1()
            .border_b_1()
            .border_color(t.border)
            .child(left)
            .child(right)
    }

    fn build_media_info_tooltip(&self, info: &MediaStreamInfo) -> String {
        let l = self.language;
        let vid_short = compact_video_name(&info.native_video_codec);
        let vid_part = if info.has_video {
            format!("V: {vid_short} {}x{}", info.width, info.height)
        } else {
            l.t("Audio Only", "Audio Saja").to_string()
        };
        let aud_short = compact_audio_name(&info.native_audio_codec);
        let aud_count = info.audio_tracks.len();
        let aud_part = if aud_count > 1 {
            format!("A: {aud_short} {}ch ({aud_count})", info.audio_channels)
        } else if info.has_audio {
            format!("A: {aud_short} {}ch", info.audio_channels)
        } else {
            format!("A: {}", l.t("None", "Tidak ada"))
        };
        let sub_part = if self.sub_extracting {
            format!("SUB: {}", l.t("loading...", "memuat..."))
        } else if !info.subtitle_tracks.is_empty() {
            format!(
                "SUB: {} {}",
                info.subtitle_tracks.len(),
                l.t("embedded", "tertanam")
            )
        } else if self.subtitles.is_some() {
            format!("SUB: {}", l.t("external", "eksternal"))
        } else {
            "SUB: 0".to_string()
        };
        format!(
            "{vid_part}  •  {aud_part}  •  {sub_part}\n{}",
            l.t(
                "Click to open Codec & Media Information (Ctrl+I)",
                "Klik untuk membuka Informasi Kodek & Media (Ctrl+I)"
            )
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn header_action_button(
        &self,
        id: &'static str,
        icon: VectorIcon,
        label: Option<&str>,
        active: bool,
        tooltip_txt: String,
        t: &RouterTheme,
        on_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let bg = if active { t.brand_tint } else { t.surface_2 };
        let border = if active { t.brand } else { t.border };
        let fg = if active { t.brand } else { t.text_main };
        let h_bg = if active { t.brand_tint } else { t.surface_hover };
        let h_border = t.brand;

        let mut btn = div()
            .id(id)
            .h(px(24.0))
            .px(px(if label.is_some() { 8.0 } else { 6.0 }))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.0))
            .cursor_pointer()
            .bg(bg)
            .border_1()
            .border_color(border)
            .hover(move |s| s.bg(h_bg).border_color(h_border))
            .child(icon_svg(icon, 12.0, fg))
            .tooltip(make_tooltip(tooltip_txt, *t))
            .on_mouse_down(MouseButton::Left, on_down);

        if let Some(txt) = label {
            btn = btn.child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg)
                    .child(txt.to_string()),
            );
        }
        btn
    }

    fn menu_shell(&self, width_px: f32, t: &RouterTheme) -> Div {
        div()
            .w(px(width_px))
            .p(px(4.0))
            .rounded(px(9.0))
            .bg(t.card)
            .border_1()
            .border_color(t.border)
            .shadow(t.menu_shadow())
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                cx.stop_propagation();
            })
    }

    fn menu_divider_row(&self, t: &RouterTheme) -> Div {
        div().w_full().py(px(3.0)).px(px(4.0)).child(hairline_h(t.border_subtle))
    }

    fn menu_empty_item(&self, label: &str, t: &RouterTheme) -> Div {
        div()
            .w_full()
            .px(px(10.0))
            .py(px(5.0))
            .text_size(px(11.0))
            .text_color(t.text_muted)
            .child(label.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    fn menu_action_row(
        &self,
        id: impl Into<SharedString>,
        label: &str,
        shortcut: Option<&str>,
        enabled: bool,
        danger: bool,
        t: &RouterTheme,
        on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let fg = if !enabled {
            t.text_muted
        } else if danger {
            t.danger
        } else {
            t.text_main
        };
        let hover_bg = if !enabled {
            rgba(0x00000000)
        } else if danger {
            with_alpha(t.danger, 0.14)
        } else {
            t.brand_tint
        };
        let hover_fg = if !enabled {
            t.text_muted
        } else if danger {
            t.danger
        } else {
            t.brand
        };

        let mut row = div()
            .id(id.into())
            .w_full()
            .h(px(26.0))
            .px(px(8.0))
            .rounded(px(5.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                    .on_mouse_down(MouseButton::Left, on_click)
            })
            .child(div().flex_1().truncate().child(label.to_string()));

        if let Some(sc) = shortcut {
            row = row.child(
                div()
                    .flex_none()
                    .font_family(FONT_MONO)
                    .text_size(px(10.0))
                    .text_color(t.text_muted)
                    .child(sc.to_string()),
            );
        }
        row
    }

    #[allow(clippy::too_many_arguments)]
    fn menu_toggle_row(
        &self,
        id: impl Into<SharedString>,
        label: &str,
        checked: bool,
        radio: bool,
        shortcut: Option<&str>,
        enabled: bool,
        t: &RouterTheme,
        on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let fg = if !enabled {
            t.text_muted
        } else if checked {
            t.brand
        } else {
            t.text_main
        };
        let hover_bg = if enabled { t.brand_tint } else { rgba(0x00000000) };

        let indicator: AnyElement = if checked {
            if radio {
                div()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(t.brand)
                    .into_any_element()
            } else {
                icon_svg(VectorIcon::Check, 11.0, t.brand).into_any_element()
            }
        } else {
            div().size(px(11.0)).into_any_element()
        };

        let mut row = div()
            .id(id.into())
            .w_full()
            .h(px(26.0))
            .px(px(7.0))
            .rounded(px(5.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .text_size(px(11.5))
            .font_weight(if checked {
                FontWeight::BOLD
            } else {
                FontWeight::SEMIBOLD
            })
            .text_color(fg)
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, on_click)
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .w(px(12.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(indicator),
                    )
                    .child(div().flex_1().truncate().child(label.to_string())),
            );

        if let Some(sc) = shortcut {
            row = row.child(
                div()
                    .flex_none()
                    .font_family(FONT_MONO)
                    .text_size(px(10.0))
                    .text_color(t.text_muted)
                    .child(sc.to_string()),
            );
        }
        row
    }

    #[allow(clippy::too_many_arguments)]
    fn menu_submenu_row(
        &self,
        sub_id: SubmenuId,
        label: &str,
        hint: Option<&str>,
        parent_w: f32,
        sub_panel: Div,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_open = self.open_submenu == Some(sub_id);
        let bg = if is_open { t.brand_tint } else { rgba(0x00000000) };
        let fg = if is_open { t.brand } else { t.text_main };
        let hover_bg = t.brand_tint;

        let mut right_box = div().flex().flex_none().items_center().gap(px(4.0));
        if let Some(h) = hint {
            right_box = right_box.child(
                div()
                    .font_family(FONT_MONO)
                    .text_size(px(9.5))
                    .text_color(t.text_muted)
                    .child(h.to_string()),
            );
        }
        right_box = right_box.child(icon_svg(
            VectorIcon::ChevronRight,
            10.5,
            if is_open { t.brand } else { t.text_muted },
        ));

        let row = div()
            .id(("submenu_row", sub_id as usize))
            .w_full()
            .h(px(26.0))
            .px(px(8.0))
            .rounded(px(5.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .cursor_pointer()
            .bg(bg)
            .hover(move |s| s.bg(hover_bg))
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .child(div().flex_1().truncate().child(label.to_string()))
            .child(right_box)
            .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                if *hovered && this.open_submenu != Some(sub_id) {
                    this.open_submenu = Some(sub_id);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _ev: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    this.open_submenu = Some(sub_id);
                    cx.notify();
                }),
            );

        let mut wrapper = div().relative().w_full().child(row);
        if is_open {
            // Outer dropdown is already inside `deferred(...)`; GPUI forbids nesting `deferred(...)`
            // inside another `deferred(...)`. Plain `anchored()` positions cleanly without `defer_draw`.
            wrapper = wrapper.child(
                anchored()
                    .anchor(Corner::TopLeft)
                    .offset(point(px(parent_w - 4.0), px(-30.0)))
                    .snap_to_window_with_margin(px(6.0))
                    .child(sub_panel),
            );
        }
        wrapper
    }

    fn render_menu_dropdown(
        &self,
        menu_id: TopMenuId,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.language;
        let info_opt = state.stream_info.as_ref();

        match menu_id {
            TopMenuId::Media => {
                let w = 216.0;
                let mut recent_sub = self.menu_shell(246.0, t);
                if self.playlist.is_empty() {
                    recent_sub = recent_sub
                        .child(self.menu_empty_item(l.t("No recent files", "Belum ada file terbaru"), t));
                } else {
                    for (idx, p) in self.playlist.iter().take(10).enumerate() {
                        let p_clone = p.clone();
                        let name = p
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.display().to_string());
                        let is_cur = state.current_path.as_ref() == Some(p);
                        recent_sub = recent_sub.child(self.menu_toggle_row(
                            format!("recent_{idx}"),
                            &truncate_middle(&name, 30),
                            is_cur,
                            true,
                            None,
                            true,
                            t,
                            cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.close_all_menus();
                                this.load_media_path(&p_clone, true);
                                cx.notify();
                            }),
                        ));
                    }
                }
                let recent_hint = if self.playlist.is_empty() {
                    None
                } else {
                    Some(format!("{}", self.playlist.len().min(10)))
                };

                self.menu_shell(w, t)
                    .child(self.menu_action_row(
                        "m_open",
                        l.t("Open File...", "Buka File..."),
                        Some("Ctrl+O"),
                        true,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.open_file_dialog(cx);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "m_open_sub",
                        l.t("Open Subtitle File...", "Buka File Subtitel..."),
                        None,
                        true,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.open_subtitle_dialog(cx);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_submenu_row(
                        SubmenuId::RecentMedia,
                        l.t("Recent Media", "Media Terbaru"),
                        recent_hint.as_deref(),
                        w,
                        recent_sub,
                        t,
                        cx,
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_action_row(
                        "m_close",
                        l.t("Close Media", "Tutup Media"),
                        None,
                        state.has_media,
                        false,
                        t,
                        cx.listener(|this, _ev, window, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.close_media(window);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "m_quit",
                        l.t("Quit", "Keluar"),
                        Some("Alt+F4"),
                        true,
                        true,
                        t,
                        cx.listener(|this, _ev, window, cx| {
                            cx.stop_propagation();
                            this.save_position_before_exit();
                            window.remove_window();
                            cx.quit();
                        }),
                    ))
            }

            TopMenuId::Playback => {
                let w = 232.0;
                let eff_playing = cast_snap
                    .filter(|s| s.is_active())
                    .map(|s| s.state == CastPlaybackState::Playing)
                    .unwrap_or(state.is_playing);
                let cur = cast_snap
                    .filter(|s| s.is_active())
                    .map(|s| s.live_position_secs())
                    .unwrap_or(state.telemetry.current_pts);
                let has_multi = self.playlist.len() > 1;

                let mut speed_sub = self.menu_shell(142.0, t);
                for spd in [0.5_f64, 0.75, 1.0, 1.25, 1.5, 2.0] {
                    let lbl = if (spd - 1.0).abs() < 0.01 {
                        "1.00x (Normal)".to_string()
                    } else {
                        format!("{spd:.2}x")
                    };
                    speed_sub = speed_sub.child(self.menu_toggle_row(
                        format!("spd_{spd}"),
                        &lbl,
                        (state.speed - spd).abs() < 0.01,
                        true,
                        None,
                        true,
                        t,
                        cx.listener(move |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.player.send(PlayerCommand::SetSpeed(spd));
                            cx.notify();
                        }),
                    ));
                }

                let ab_active = self.loop_a_draft.is_some() || self.loop_b_draft.is_some();
                let cur_s = format_hms(cur);
                let ab_sub = self
                    .menu_shell(196.0, t)
                    .child(self.menu_action_row(
                        "ab_a",
                        l.t("Set Point A", "Atur Titik A"),
                        Some(&cur_s),
                        state.has_media,
                        false,
                        t,
                        cx.listener(move |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.loop_a_draft = Some(cur);
                            this.player
                                .send(PlayerCommand::SetLoopAB(this.loop_a_draft, this.loop_b_draft));
                            let lang = this.language;
                            this.set_toast(format!(
                                "{}: {}",
                                lang.t("Loop Point A set", "Titik Ulangi A diatur"),
                                format_hms(cur)
                            ));
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "ab_b",
                        l.t("Set Point B", "Atur Titik B"),
                        Some(&cur_s),
                        state.has_media,
                        false,
                        t,
                        cx.listener(move |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.loop_b_draft = Some(cur);
                            this.player
                                .send(PlayerCommand::SetLoopAB(this.loop_a_draft, this.loop_b_draft));
                            let lang = this.language;
                            this.set_toast(format!(
                                "{}: {}",
                                lang.t("Loop Point B set", "Titik Ulangi B diatur"),
                                format_hms(cur)
                            ));
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_action_row(
                        "ab_clr",
                        l.t("Clear A-B Loop", "Hapus Ulangi A-B"),
                        None,
                        ab_active,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.loop_a_draft = None;
                            this.loop_b_draft = None;
                            this.player.send(PlayerCommand::SetLoopAB(None, None));
                            let lang = this.language;
                            this.set_toast(lang.t("A-B Loop cleared", "Ulangi A-B dihapus"));
                            cx.notify();
                        }),
                    ));

                let spd_hint = format!("{:.2}x", state.speed);
                let ab_hint = if ab_active {
                    l.t("Active", "Aktif")
                } else {
                    l.t("Off", "Mati")
                };

                self.menu_shell(w, t)
                    .child(self.menu_action_row(
                        "pb_pp",
                        if eff_playing {
                            l.t("Pause", "Jeda")
                        } else {
                            l.t("Play", "Putar")
                        },
                        Some(l.t("Space", "Spasi")),
                        state.has_media,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.toggle_play_pause_unified(&st, cs.as_ref());
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "pb_stop",
                        l.t("Stop", "Berhenti"),
                        None,
                        state.has_media,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.stop_unified(&st, cs.as_ref());
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "pb_prev",
                        l.t("Previous Track", "Trek Sebelumnya"),
                        None,
                        has_multi,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            let st = this.player.snapshot_state();
                            this.play_adjacent(&st, -1);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "pb_next",
                        l.t("Next Track", "Trek Berikutnya"),
                        None,
                        has_multi,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            let st = this.player.snapshot_state();
                            this.play_adjacent(&st, 1);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_submenu_row(
                        SubmenuId::Speed,
                        l.t("Speed", "Kecepatan"),
                        Some(&spd_hint),
                        w,
                        speed_sub,
                        t,
                        cx,
                    ))
                    .child(self.menu_action_row(
                        "pb_fwd",
                        l.t("Jump Forward (+10s)", "Maju (+10 dtk)"),
                        Some(l.t("Right", "Kanan")),
                        state.has_media,
                        false,
                        t,
                        cx.listener(move |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.seek_unified(cur + 10.0, &st, cs.as_ref());
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "pb_bwd",
                        l.t("Jump Backward (-10s)", "Mundur (-10 dtk)"),
                        Some(l.t("Left", "Kiri")),
                        state.has_media,
                        false,
                        t,
                        cx.listener(move |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.seek_unified((cur - 10.0).max(0.0), &st, cs.as_ref());
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "pb_sf",
                        l.t("Step Frame Forward", "Maju 1 Frame"),
                        None,
                        state.has_media,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.player.send(PlayerCommand::StepForward);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "pb_sb",
                        l.t("Step Frame Backward", "Mundur 1 Frame"),
                        None,
                        state.has_media,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.player.send(PlayerCommand::StepBackward);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_submenu_row(
                        SubmenuId::AbLoop,
                        l.t("A-B Loop", "Ulangi A-B"),
                        Some(ab_hint),
                        w,
                        ab_sub,
                        t,
                        cx,
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_action_row(
                        "pb_cast",
                        l.t("Cast to Device...", "Transmisi ke Perangkat..."),
                        Some("Ctrl+K"),
                        true,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.open_cast_modal(&st, cs.as_ref());
                            cx.notify();
                        }),
                    ))
            }

            TopMenuId::Audio => {
                let w = 220.0;
                let aud_hint = info_opt
                    .filter(|i| !i.audio_tracks.is_empty())
                    .map(|i| format!("{}", i.audio_tracks.len()));
                let active_aud = info_opt.and_then(|i| i.active_audio_track);
                let mut aud_sub = self.menu_shell(268.0, t).child(self.menu_toggle_row(
                    "aud_off",
                    l.t("Disable Audio", "Nonaktifkan Audio"),
                    active_aud.is_none() && state.has_media,
                    true,
                    None,
                    state.has_media,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.close_all_menus();
                        this.player.send(PlayerCommand::SelectAudioTrack(None));
                        let lang = this.language;
                        this.set_toast(lang.t("Audio disabled", "Audio dinonaktifkan"));
                        cx.notify();
                    }),
                ));
                if let Some(info) = info_opt {
                    aud_sub = aud_sub.child(self.menu_divider_row(t));
                    if info.audio_tracks.is_empty() {
                        aud_sub = aud_sub.child(self.menu_empty_item(
                            l.t("No audio tracks detected", "Tidak ada trek audio terdeteksi"),
                            t,
                        ));
                    } else {
                        for tr in &info.audio_tracks {
                            let ord = tr.ordinal;
                            let lbl = tr.display_label();
                            let lbl_toast = lbl.clone();
                            let clickable = tr.mf_stream_index.is_some();
                            aud_sub = aud_sub.child(self.menu_toggle_row(
                                format!("aud_tr_{ord}"),
                                &lbl,
                                active_aud == Some(ord),
                                true,
                                None,
                                clickable,
                                t,
                                cx.listener(move |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.close_all_menus();
                                    this.player.send(PlayerCommand::SelectAudioTrack(Some(ord)));
                                    this.set_toast(format!("Audio: {lbl_toast}"));
                                    cx.notify();
                                }),
                            ));
                        }
                    }
                } else {
                    aud_sub = aud_sub.child(self.menu_divider_row(t)).child(
                        self.menu_empty_item(
                            l.t("No media loaded", "Belum ada media dimuat"),
                            t,
                        ),
                    );
                }

                self.menu_shell(w, t)
                    .child(self.menu_submenu_row(
                        SubmenuId::AudioTrack,
                        l.t("Audio Track", "Trek Audio"),
                        aud_hint.as_deref(),
                        w,
                        aud_sub,
                        t,
                        cx,
                    ))
                    .child(self.menu_action_row(
                        "aud_info",
                        l.t("Audio Engine Info...", "Info Mesin Audio..."),
                        None,
                        state.has_media,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.show_media_info_modal = true;
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_action_row(
                        "aud_up",
                        l.t("Volume Up (+5%)", "Volume Naik (+5%)"),
                        Some(l.t("Up", "Atas")),
                        true,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.set_volume_unified(st.volume + 0.05, st.muted, cs.as_ref());
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "aud_dn",
                        l.t("Volume Down (-5%)", "Volume Turun (-5%)"),
                        Some(l.t("Down", "Bawah")),
                        true,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.set_volume_unified(st.volume - 0.05, st.muted, cs.as_ref());
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_toggle_row(
                        "aud_mute",
                        l.t("Mute", "Bisukan"),
                        state.muted,
                        false,
                        Some("M"),
                        true,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.toggle_mute_unified(&st, cs.as_ref());
                            cx.notify();
                        }),
                    ))
            }

            TopMenuId::Video => {
                let w = 224.0;
                let vid_hint = info_opt
                    .filter(|i| !i.video_tracks.is_empty())
                    .map(|i| format!("{}", i.video_tracks.len()));
                let active_vid = info_opt.and_then(|i| i.active_video_track);

                let mut vid_sub = self.menu_shell(262.0, t).child(self.menu_toggle_row(
                    "vid_off",
                    l.t("Disable Video", "Nonaktifkan Video"),
                    active_vid.is_none() && state.has_media,
                    true,
                    None,
                    state.has_media,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.close_all_menus();
                        this.player.send(PlayerCommand::SelectVideoTrack(None));
                        let lang = this.language;
                        this.set_toast(lang.t("Video disabled", "Video dinonaktifkan"));
                        cx.notify();
                    }),
                ));
                if let Some(info) = info_opt {
                    vid_sub = vid_sub.child(self.menu_divider_row(t));
                    if info.video_tracks.is_empty() {
                        vid_sub = vid_sub.child(self.menu_empty_item(
                            l.t("No video tracks detected", "Tidak ada trek video terdeteksi"),
                            t,
                        ));
                    } else {
                        for tr in &info.video_tracks {
                            let ord = tr.ordinal;
                            let lbl = tr.display_label();
                            let lbl_toast = lbl.clone();
                            let clickable = tr.mf_stream_index.is_some();
                            vid_sub = vid_sub.child(self.menu_toggle_row(
                                format!("vid_tr_{ord}"),
                                &lbl,
                                active_vid == Some(ord),
                                true,
                                None,
                                clickable,
                                t,
                                cx.listener(move |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.close_all_menus();
                                    this.player.send(PlayerCommand::SelectVideoTrack(Some(ord)));
                                    this.set_toast(format!("Video: {lbl_toast}"));
                                    cx.notify();
                                }),
                            ));
                        }
                    }
                } else {
                    vid_sub = vid_sub.child(self.menu_divider_row(t)).child(
                        self.menu_empty_item(
                            l.t("No media loaded", "Belum ada media dimuat"),
                            t,
                        ),
                    );
                }

                let mut aspect_sub = self.menu_shell(156.0, t);
                for mode in AspectRatioMode::ALL {
                    aspect_sub = aspect_sub.child(self.menu_toggle_row(
                        format!("asp_{mode:?}"),
                        l.aspect_label(mode),
                        self.aspect_mode == mode,
                        true,
                        None,
                        true,
                        t,
                        cx.listener(move |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.aspect_mode = mode;
                            cx.notify();
                        }),
                    ));
                }

                let mut filter_sub = self.menu_shell(176.0, t);
                for mode in VideoFilterMode::ALL {
                    filter_sub = filter_sub.child(self.menu_toggle_row(
                        format!("flt_{mode:?}"),
                        l.filter_label(mode),
                        self.video_fx.filter_mode == mode,
                        true,
                        None,
                        true,
                        t,
                        cx.listener(move |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.video_fx.filter_mode = mode;
                            this.player
                                .send(PlayerCommand::SetVideoFx(this.video_fx.clone()));
                            let lang = this.language;
                            this.set_toast(format!(
                                "{}: {}",
                                lang.t("Video Filter", "Filter Video"),
                                lang.filter_label(mode)
                            ));
                            cx.notify();
                        }),
                    ));
                }

                self.menu_shell(w, t)
                    .child(self.menu_submenu_row(
                        SubmenuId::VideoTrack,
                        l.t("Video Track", "Trek Video"),
                        vid_hint.as_deref(),
                        w,
                        vid_sub,
                        t,
                        cx,
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_toggle_row(
                        "vid_fs",
                        l.t("Fullscreen", "Layar Penuh"),
                        self.fullscreen,
                        false,
                        Some("F11"),
                        true,
                        t,
                        cx.listener(|this, _ev, window, cx| {
                            cx.stop_propagation();
                            this.toggle_fullscreen(window);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_toggle_row(
                        "vid_aot",
                        l.t("Always on Top", "Selalu di Atas"),
                        self.always_on_top,
                        false,
                        None,
                        true,
                        t,
                        cx.listener(|this, _ev, window, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.toggle_always_on_top(window);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_submenu_row(
                        SubmenuId::AspectRatio,
                        l.t("Aspect Ratio", "Rasio Aspek"),
                        Some(l.aspect_short(self.aspect_mode)),
                        w,
                        aspect_sub,
                        t,
                        cx,
                    ))
                    .child(self.menu_submenu_row(
                        SubmenuId::VideoFilter,
                        l.t("Video Filter", "Filter Video"),
                        Some(l.filter_label(self.video_fx.filter_mode)),
                        w,
                        filter_sub,
                        t,
                        cx,
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_action_row(
                        "vid_shot",
                        l.t("Take Snapshot (PNG)", "Tangkapan Layar (PNG)"),
                        Some("S"),
                        state.has_media,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.save_screenshot();
                            cx.notify();
                        }),
                    ))
            }

            TopMenuId::Subtitle => {
                let w = 232.0;
                let sub_count = info_opt.map(|i| i.subtitle_tracks.len()).unwrap_or(0)
                    + usize::from(self.external_subtitle.is_some());
                let sub_hint = if sub_count > 0 {
                    Some(format!("{sub_count}"))
                } else {
                    None
                };

                let sub_tracks_panel = self.render_subtitle_track_list(state, 272.0, false, t, cx);
                let delay_hint = format!("{:+} ms", self.subtitle_delay_ms);
                let delay_sub = self
                    .menu_shell(200.0, t)
                    .child(self.menu_action_row(
                        "sub_d_plus",
                        l.t("Delay Subtitles", "Tunda Subtitel"),
                        Some("+100 ms"),
                        true,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.subtitle_delay_ms += 100;
                            let lang = this.language;
                            this.set_toast(format!(
                                "{}: {:+} ms",
                                lang.t("Subtitle delay", "Jeda subtitel"),
                                this.subtitle_delay_ms
                            ));
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_action_row(
                        "sub_d_minus",
                        l.t("Advance Subtitles", "Percepat Subtitel"),
                        Some("-100 ms"),
                        true,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.subtitle_delay_ms -= 100;
                            let lang = this.language;
                            this.set_toast(format!(
                                "{}: {:+} ms",
                                lang.t("Subtitle delay", "Jeda subtitel"),
                                this.subtitle_delay_ms
                            ));
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_action_row(
                        "sub_d_rst",
                        l.t("Reset Delay", "Atur Ulang Jeda"),
                        Some("0 ms"),
                        self.subtitle_delay_ms != 0,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.subtitle_delay_ms = 0;
                            let lang = this.language;
                            this.set_toast(lang.t(
                                "Subtitle delay reset: 0 ms",
                                "Jeda subtitel diatur ulang: 0 ms",
                            ));
                            cx.notify();
                        }),
                    ));

                self.menu_shell(w, t)
                    .child(self.menu_action_row(
                        "sub_add",
                        l.t("Add Subtitle File...", "Tambah File Subtitel..."),
                        None,
                        true,
                        false,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.open_subtitle_dialog(cx);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_submenu_row(
                        SubmenuId::SubtitleTrack,
                        l.t("Subtitle Track", "Trek Subtitel"),
                        sub_hint.as_deref(),
                        w,
                        sub_tracks_panel,
                        t,
                        cx,
                    ))
                    .child(self.menu_submenu_row(
                        SubmenuId::SubtitleDelay,
                        l.t("Subtitle Sync / Delay", "Sinkronisasi / Jeda Subtitel"),
                        Some(&delay_hint),
                        w,
                        delay_sub,
                        t,
                        cx,
                    ))
            }

            TopMenuId::Tools => self
                .menu_shell(246.0, t)
                .child(self.menu_action_row(
                    "tl_info",
                    l.t("Codec & Media Information", "Informasi Kodek & Media"),
                    Some("Ctrl+I"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.close_all_menus();
                        this.show_media_info_modal = true;
                        cx.notify();
                    }),
                ))
                .child(self.menu_action_row(
                    "tl_reset",
                    l.t("Reset All Filters & Sync", "Atur Ulang Semua Filter & Sinkronisasi"),
                    None,
                    true,
                    false,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.close_all_menus();
                        this.reset_filters_and_sync();
                        cx.notify();
                    }),
                )),

            TopMenuId::View => {
                let w = 218.0;
                let mut lang_sub = self.menu_shell(176.0, t);
                for lang_opt in AppLanguage::ALL {
                    lang_sub = lang_sub.child(self.menu_toggle_row(
                        format!("lang_{}", lang_opt.code()),
                        lang_opt.native_name(),
                        self.language == lang_opt,
                        true,
                        Some(lang_opt.code()),
                        true,
                        t,
                        cx.listener(move |this, _ev, window, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.set_language(window, lang_opt);
                            cx.notify();
                        }),
                    ));
                }

                self.menu_shell(w, t)
                    .child(self.menu_toggle_row(
                        "vw_pl",
                        l.t("Playlist Sidebar", "Panel Daftar Putar"),
                        self.show_playlist,
                        false,
                        None,
                        true,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.show_playlist = !this.show_playlist;
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_toggle_row(
                        "vw_hud",
                        l.t("Stream Info HUD", "Overlay Info Aliran"),
                        self.show_info_overlay,
                        false,
                        Some("I"),
                        true,
                        t,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.show_info_overlay = !this.show_info_overlay;
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_toggle_row(
                        "vw_dark",
                        l.t("Dark Mode", "Mode Gelap"),
                        self.dark_mode,
                        false,
                        None,
                        true,
                        t,
                        cx.listener(|this, _ev, window, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            this.toggle_theme(window);
                            cx.notify();
                        }),
                    ))
                    .child(self.menu_submenu_row(
                        SubmenuId::Language,
                        l.t("Language", "Bahasa"),
                        Some(l.code()),
                        w,
                        lang_sub,
                        t,
                        cx,
                    ))
                    .child(self.menu_divider_row(t))
                    .child(self.menu_toggle_row(
                        "vw_fs",
                        l.t("Fullscreen", "Layar Penuh"),
                        self.fullscreen,
                        false,
                        Some("F11"),
                        true,
                        t,
                        cx.listener(|this, _ev, window, cx| {
                            cx.stop_propagation();
                            this.toggle_fullscreen(window);
                            cx.notify();
                        }),
                    ))
            }

            TopMenuId::Help => self
                .menu_shell(196.0, t)
                .child(self.menu_action_row(
                    "hlp_keys",
                    l.t("Keyboard Shortcuts", "Pintasan Keyboard"),
                    None,
                    true,
                    false,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.close_all_menus();
                        this.show_shortcuts_modal = true;
                        cx.notify();
                    }),
                ))
                .child(self.menu_action_row(
                    "hlp_about",
                    l.t("About CineRust", "Tentang CineRust"),
                    None,
                    true,
                    false,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.close_all_menus();
                        this.show_about_modal = true;
                        cx.notify();
                    }),
                )),
        }
    }

    fn render_subtitle_track_list(
        &self,
        state: &PlayerSharedState,
        width_px: f32,
        include_add_button: bool,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.language;
        let mut panel = self.menu_shell(width_px, t).child(self.menu_toggle_row(
            "sub_tr_off",
            l.t("Disable Subtitles", "Nonaktifkan Subtitel"),
            self.active_sub_source == ActiveSubtitleSource::None,
            true,
            None,
            true,
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.close_all_menus();
                this.sub_req_id += 1;
                this.sub_extracting = false;
                this.subtitles = None;
                this.active_sub_source = ActiveSubtitleSource::None;
                let lang = this.language;
                this.set_toast(lang.t("Subtitles disabled", "Subtitel dinonaktifkan"));
                cx.notify();
            }),
        ));

        if let Some(ref info) = state.stream_info {
            if !info.subtitle_tracks.is_empty() {
                panel = panel.child(self.menu_divider_row(t));
                for sub_tr in &info.subtitle_tracks {
                    let tr_clone = sub_tr.clone();
                    let cur_path = state.current_path.clone();
                    let selected =
                        self.active_sub_source == ActiveSubtitleSource::Embedded(sub_tr.ordinal);
                    panel = panel.child(self.menu_toggle_row(
                        format!("sub_emb_{}", sub_tr.ordinal),
                        &sub_tr.display_label(),
                        selected,
                        true,
                        None,
                        true,
                        t,
                        cx.listener(move |this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.close_all_menus();
                            if let Some(ref p) = cur_path {
                                this.start_embedded_subtitle_extraction(p, &tr_clone, false);
                            }
                            cx.notify();
                        }),
                    ));
                }
            }
        }

        if let Some(ref ext) = self.external_subtitle {
            let ext_clone = ext.clone();
            panel = panel.child(self.menu_divider_row(t)).child(self.menu_toggle_row(
                "sub_ext_item",
                &format!("{}: {}", l.t("External", "Eksternal"), ext.source_name),
                self.active_sub_source == ActiveSubtitleSource::External,
                true,
                None,
                true,
                t,
                cx.listener(move |this, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.close_all_menus();
                    this.sub_req_id += 1;
                    this.sub_extracting = false;
                    this.subtitles = Some(ext_clone.clone());
                    this.active_sub_source = ActiveSubtitleSource::External;
                    cx.notify();
                }),
            ));
        }

        if include_add_button {
            panel = panel.child(self.menu_divider_row(t)).child(self.menu_action_row(
                "sub_quick_add",
                l.t(
                    "Add Subtitle File (.srt / .vtt)...",
                    "Tambah File Subtitel (.srt / .vtt)...",
                ),
                None,
                true,
                false,
                t,
                cx.listener(|this, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.close_all_menus();
                    this.open_subtitle_dialog(cx);
                    cx.notify();
                }),
            ));
        }

        panel
    }
}

// ---------------------------------------------------------------------------
// DirectX 11 GPU Video Stage, Outlined Subtitles, HUD, Welcome & Cast Pill
// ---------------------------------------------------------------------------

impl CineRustApp {
    fn render_video_stage(
        &self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        bottom_bar_visible: bool,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.language;
        let cast_active = cast_snap.map(|s| s.is_active()).unwrap_or(false);
        let has_video = state
            .stream_info
            .as_ref()
            .map(|i| i.has_video)
            .unwrap_or(false);

        // 1. Playback Error State
        if let Some(ref err) = state.error_message {
            return div()
                .flex_1()
                .size_full()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .child(self.render_router_grid_canvas(*t))
                .child(
                    div()
                        .w(px(460.0))
                        .max_w_full()
                        .mx(px(16.0))
                        .p(px(20.0))
                        .rounded(px(14.0))
                        .bg(t.card)
                        .border_1()
                        .border_color(t.danger)
                        .shadow(t.elevated_shadow())
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.0))
                        .child(status_pill(
                            l.t("PLAYBACK ERROR", "KESALAHAN PEMUTARAN"),
                            t.danger,
                        ))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(t.text_main)
                                .text_center()
                                .child(err.clone()),
                        ),
                );
        }

        // 2. Idle / Welcome State
        if !state.has_media {
            let recent_items: Vec<PathBuf> = self.playlist.iter().take(2).cloned().collect();
            let has_recent = !recent_items.is_empty();
            let cta_hover = t.brand_hover;

            let mut card = div()
                .w(px(430.0))
                .max_w_full()
                .mx(px(16.0))
                .px(px(22.0))
                .py(px(18.0))
                .rounded(px(14.0))
                .bg(t.card)
                .border_1()
                .border_color(t.border)
                .shadow(t.elevated_shadow())
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0));

            if let Some(ref icon_img) = self.welcome_icon_image {
                card = card.child(
                    div()
                        .size(px(48.0))
                        .rounded(px(11.0))
                        .overflow_hidden()
                        .mb(px(2.0))
                        .child(img(icon_img.clone()).size(px(48.0))),
                );
            }

            card = card
                .child(
                    div()
                        .text_size(px(18.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(t.text_main)
                        .child(l.t("CineRust Video Player", "Pemutar Video CineRust").to_string()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .text_center()
                        .child(
                            l.t(
                                "Drop any video or subtitle file — MKV, MP4, AVI, MOV, WebM",
                                "Seret file video atau subtitel ke sini — MKV, MP4, AVI, MOV, WebM",
                            )
                            .to_string(),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap(px(6.0))
                        .my(px(4.0))
                        .child(status_pill(
                            l.t("Hardware Video", "Video Perangkat Keras"),
                            t.info,
                        ))
                        .child(status_pill("Dolby E-AC-3 / DTS", t.success))
                        .child(status_pill(
                            l.t("Embedded MKV Subs", "Subtitel MKV"),
                            t.warning,
                        )),
                )
                .child(
                    div()
                        .id("welcome_open_btn")
                        .mt(px(4.0))
                        .h(px(32.0))
                        .px(px(18.0))
                        .rounded(px(7.0))
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .cursor_pointer()
                        .bg(t.brand)
                        .border_1()
                        .border_color(t.brand_hover)
                        .shadow(t.coral_glow_shadow())
                        .hover(move |s| s.bg(cta_hover))
                        .child(icon_svg(VectorIcon::FolderOpen, 13.5, rgb(0xFFFFFF)))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(l.t("Open Video File...", "Buka File Video...").to_string()),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.open_file_dialog(cx);
                                cx.notify();
                            }),
                        ),
                );

            if has_recent {
                card = card
                    .child(div().w_full().my(px(4.0)).child(hairline_h(t.border_subtle)))
                    .child(
                        div()
                            .text_size(px(9.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_muted)
                            .child(l.t("QUICK RESUME", "LANJUTKAN CEPAT").to_string()),
                    );
                for (idx, path) in recent_items.into_iter().enumerate() {
                    let name = path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    let short = truncate_middle(&name, 46);
                    let h_bg = t.brand_tint;
                    let h_b = t.brand;
                    let h_fg = t.brand;
                    card = card.child(
                        div()
                            .id(("quick_resume", idx))
                            .w_full()
                            .h(px(24.0))
                            .px(px(9.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .cursor_pointer()
                            .bg(t.bg_alt)
                            .border_1()
                            .border_color(t.border_subtle)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_secondary)
                            .hover(move |s| s.bg(h_bg).border_color(h_b).text_color(h_fg))
                            .child(icon_svg(VectorIcon::Play, 9.5, t.brand))
                            .child(div().flex_1().truncate().child(short))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.load_media_path(&path, true);
                                    cx.notify();
                                }),
                            ),
                    );
                }
            }

            return div()
                .flex_1()
                .size_full()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .child(self.render_router_grid_canvas(*t))
                .child(card);
        }

        // 3. Active Video / Cast / Audio Stage
        let frame_img = if !cast_active && has_video {
            self.current_frame_image.clone()
        } else {
            None
        };
        let frame_dims = self.current_frame_dims;
        let aspect_mode = self.aspect_mode;
        let sub_text = if !cast_active {
            self.subtitles
                .as_ref()
                .and_then(|tr| tr.active_cue_at(state.telemetry.current_pts, self.subtitle_delay_ms))
                .map(|s| s.to_string())
        } else {
            None
        };
        let sub_bottom_pad = if self.fullscreen && bottom_bar_visible {
            96.0_f32
        } else {
            28.0_f32
        };

        let video_canvas = canvas(
            |bounds, _window, _cx| bounds,
            move |bounds, _, window, cx| {
                if let Some(ref img_arc) = frame_img {
                    let target = compute_aspect_bounds(bounds, frame_dims, aspect_mode);
                    let _ = window.paint_image(
                        target,
                        Corners::default(),
                        img_arc.clone(),
                        0,
                        false,
                    );
                }
                if let Some(ref text) = sub_text {
                    paint_transparent_outlined_subtitle(bounds, text, sub_bottom_pad, window, cx);
                }
            },
        )
        .size_full();

        let mut stage = div()
            .id("video_stage_surface")
            .flex_1()
            .size_full()
            .relative()
            .bg(t.stage_bg)
            .child(video_canvas)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if this.is_any_menu_open() {
                        this.close_all_menus();
                        cx.notify();
                        return;
                    }
                    let st = this.player.snapshot_state();
                    let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                    if ev.click_count >= 2 {
                        // Reverse click-1 toggle so double-clicking fullscreen keeps playback state intact
                        this.toggle_play_pause_unified(&st, cs.as_ref());
                        this.toggle_fullscreen(window);
                    } else {
                        this.toggle_play_pause_unified(&st, cs.as_ref());
                    }
                    cx.notify();
                }),
            );

        // Audio-Only centered status card (hidden while casting so app screen stays blank)
        if !cast_active && !has_video {
            let mut audio_card = div()
                .w(px(420.0))
                .p(px(20.0))
                .rounded(px(16.0))
                .bg(with_alpha(t.card, 0.93))
                .border_1()
                .border_color(t.border)
                .shadow(t.elevated_shadow())
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.0))
                .child(status_pill(
                    l.t("AUDIO STREAM ACTIVE", "ALIRAN AUDIO AKTIF"),
                    t.success,
                ))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_main)
                        .child(truncate_middle(&state.file_name, 46)),
                );
            if let Some(ref info) = state.stream_info {
                audio_card = audio_card.child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(format!(
                            "{}  •  {} Hz  •  {} ch",
                            info.native_audio_codec, info.audio_sample_rate, info.audio_channels
                        )),
                );
            }
            stage = stage.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(audio_card),
            );
        }

        // Stream Telemetry HUD (`I`) — hidden while casting
        if self.show_info_overlay && !cast_active {
            if let Some(hud) = self.render_telemetry_hud(state, t) {
                stage = stage.child(hud);
            }
        }

        // Clickable Active Cast Status Pill (when Cast modal is closed)
        if !self.show_cast_modal {
            if let Some(snap) = cast_snap.filter(|s| s.is_active()) {
                if let Some(ref dev) = snap.active_device {
                    let status_prefix = match snap.state {
                        CastPlaybackState::Connecting => l.t("Connecting", "Menghubungkan"),
                        CastPlaybackState::Paused => l.t("Cast Paused", "Transmisi Dijeda"),
                        _ => l.t("Casting", "Menayangkan"),
                    };
                    let dot_col = match snap.state {
                        CastPlaybackState::Playing => t.success,
                        _ => t.warning,
                    };
                    let label = format!(
                        "{status_prefix} → {}  •  {}",
                        truncate_middle(&dev.name, 22),
                        format_hms(snap.live_position_secs())
                    );
                    let h_b = t.brand;
                    stage = stage.child(
                        div()
                            .id("stage_cast_pill")
                            .absolute()
                            .top(px(12.0))
                            .right(px(14.0))
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(999.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .bg(with_alpha(t.card, 0.92))
                            .border_1()
                            .border_color(dot_col)
                            .shadow(t.elevated_shadow())
                            .hover(move |s| s.border_color(h_b))
                            .child(icon_svg(VectorIcon::Cast, 11.5, dot_col))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_main)
                                    .child(label),
                            )
                            .tooltip(make_tooltip(
                                l.t(
                                    "Click to control or disconnect Cast device",
                                    "Klik untuk mengontrol atau memutuskan perangkat transmisi",
                                ),
                                *t,
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    let st = this.player.snapshot_state();
                                    let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                                    this.open_cast_modal(&st, cs.as_ref());
                                    cx.notify();
                                }),
                            ),
                    );
                }
            }
        }

        // Smooth fading top-center Toast pill
        if let Some((ref msg, until)) = self.toast {
            let now = Instant::now();
            if now < until {
                let remaining = until.saturating_duration_since(now).as_secs_f32();
                let alpha = (remaining / 0.4).clamp(0.0, 1.0);
                stage = stage.child(
                    div()
                        .absolute()
                        .top(px(12.0))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .h(px(26.0))
                                .px(px(12.0))
                                .rounded(px(999.0))
                                .flex()
                                .items_center()
                                .gap(px(7.0))
                                .bg(with_alpha(t.card, 0.93 * alpha))
                                .border_1()
                                .border_color(with_alpha(t.brand, 0.8 * alpha))
                                .shadow(t.elevated_shadow())
                                .child(
                                    div()
                                        .size(px(5.5))
                                        .rounded_full()
                                        .bg(with_alpha(t.brand, alpha)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(with_alpha(t.text_main, alpha))
                                        .child(msg.clone()),
                                ),
                        ),
                );
            }
        }

        div().flex_1().size_full().child(stage)
    }

    fn render_router_grid_canvas(&self, t: RouterTheme) -> Div {
        div().absolute().inset_0().child(
            canvas(
                |bounds, _w, _cx| bounds,
                move |bounds, _, window, _cx| {
                    let grid_col = if t.dark_mode {
                        rgba(0xFFFFFF08)
                    } else {
                        rgba(0x1111130A)
                    };
                    let step = 36.0_f32;
                    let left = f32::from(bounds.origin.x);
                    let top = f32::from(bounds.origin.y);
                    let right = left + f32::from(bounds.size.width);
                    let bottom = top + f32::from(bounds.size.height);

                    let mut x = left + step;
                    while x < right {
                        window.paint_quad(fill(
                            Bounds::new(point(px(x), px(top)), size(px(1.0), bounds.size.height)),
                            grid_col,
                        ));
                        x += step;
                    }
                    let mut y = top + step;
                    while y < bottom {
                        window.paint_quad(fill(
                            Bounds::new(point(px(left), px(y)), size(bounds.size.width, px(1.0))),
                            grid_col,
                        ));
                        y += step;
                    }
                },
            )
            .size_full(),
        )
    }

    fn render_telemetry_hud(&self, state: &PlayerSharedState, t: &RouterTheme) -> Option<Div> {
        let info = state.stream_info.as_ref()?;
        let l = self.language;
        let glass = RouterTheme::fullscreen_glass(t.dark_mode);
        let rows = [
            (l.t("FORMAT", "FORMAT"), info.container_format.clone(), t.brand),
            (
                l.t("VIDEO", "VIDEO"),
                format!(
                    "{} ({}×{} @ {:.2} fps)",
                    compact_video_name(&info.native_video_codec),
                    info.width,
                    info.height,
                    info.fps
                ),
                t.info,
            ),
            (
                l.t("AUDIO", "AUDIO"),
                format!(
                    "{} ({} Hz, {} ch) [{} trk]",
                    compact_audio_name(&info.native_audio_codec),
                    info.audio_sample_rate,
                    info.audio_channels,
                    info.audio_tracks.len()
                ),
                t.success,
            ),
            (
                l.t("SYNC", "SINK"),
                format!(
                    "{} sub • {} {:+.1} ms • {:.1} fps",
                    info.subtitle_tracks.len(),
                    l.t("Drift", "Selisih"),
                    state.telemetry.av_drift_ms,
                    state.telemetry.decoded_fps
                ),
                t.warning,
            ),
        ];

        let mut hud = div()
            .absolute()
            .top(px(12.0))
            .left(px(12.0))
            .w(px(334.0))
            .p(px(10.0))
            .rounded(px(10.0))
            .bg(glass.surface)
            .border_1()
            .border_color(glass.border)
            .shadow(t.elevated_shadow())
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .pb(px(4.0))
                    .border_b_1()
                    .border_color(glass.border_subtle)
                    .child(div().size(px(6.0)).rounded_full().bg(t.brand))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_secondary)
                            .child(
                                l.t("LIVE STREAM TELEMETRY", "TELEMETRI ALIRAN LANGSUNG")
                                    .to_string(),
                            ),
                    ),
            );

        for (lbl, val, accent) in rows {
            hud = hud.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(48.0))
                            .flex_none()
                            .text_size(px(9.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(accent)
                            .child(lbl.to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_family(FONT_MONO)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .truncate()
                            .child(val),
                    ),
            );
        }

        Some(hud)
    }
}

// ---------------------------------------------------------------------------
// Bottom Transport Bar & Fullscreen Floating Frosted Glass Capsule
// ---------------------------------------------------------------------------

impl CineRustApp {
    fn render_bottom_bar(
        &self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .w_full()
            .h(px(66.0))
            .flex_none()
            .px(px(12.0))
            .py(px(6.0))
            .bg(t.surface)
            .border_t_1()
            .border_color(t.border)
            .flex()
            .flex_col()
            .justify_between()
            .child(self.render_transport_controls_inner(state, cast_snap, t, cx))
    }

    fn render_floating_fullscreen_bar(
        &self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        cx: &mut Context<Self>,
    ) -> Div {
        let glass = RouterTheme::fullscreen_glass(self.dark_mode);
        div()
            .absolute()
            .bottom(px(14.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w(px(720.0))
                    .max_w_full()
                    .mx(px(28.0))
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(13.0))
                    .bg(glass.surface)
                    .border_1()
                    .border_color(glass.border)
                    .shadow(glass.elevated_shadow())
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                        cx.stop_propagation();
                    })
                    .child(self.render_transport_controls_inner(state, cast_snap, &glass, cx)),
            )
    }

    fn render_transport_controls_inner(
        &self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.language;
        let cast_active = cast_snap.map(|s| s.is_active()).unwrap_or(false);
        let eff_playing = cast_snap
            .filter(|s| s.is_active())
            .map(|s| s.state == CastPlaybackState::Playing)
            .unwrap_or(state.is_playing);
        let dur = state.telemetry.duration_secs.max(0.001);
        let raw_cur = cast_snap
            .filter(|s| s.is_active())
            .map(|s| s.live_position_secs())
            .unwrap_or(state.telemetry.current_pts);
        let cur = raw_cur.clamp(0.0, dur);

        // Row 1: Monospace Current Time + GPU-Painted Interactive Timeline Seekbar + Duration
        let row1 = div()
            .w_full()
            .h(px(20.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_none()
                    .font_family(FONT_MONO)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(if cast_active { t.success } else { t.brand })
                    .child(format_hms(cur)),
            )
            .child(self.render_seekbar(cur, dur, state.has_media, cast_active, t, cx))
            .child(
                div()
                    .flex_none()
                    .font_family(FONT_MONO)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_muted)
                    .child(format_hms(state.telemetry.duration_secs)),
            );

        // Row 2 Left: Primary Play/Pause + Stop + -10s + +10s + Prev/Next + A-B loop badge
        let pp_bg = if state.has_media { t.brand } else { t.surface_2 };
        let pp_hover = if state.has_media {
            t.brand_hover
        } else {
            t.surface_2
        };
        let pp_fg = if state.has_media {
            rgb(0xFFFFFF)
        } else {
            t.text_muted
        };
        let pp_tip = if eff_playing {
            l.t("Pause (Space)", "Jeda (Spasi)")
        } else {
            l.t("Play (Space)", "Putar (Spasi)")
        };

        let mut row2_left = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .id("btn_play_pause")
                    .w(px(30.0))
                    .h(px(26.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(pp_bg)
                    .border_1()
                    .border_color(if state.has_media {
                        t.brand_hover
                    } else {
                        t.border
                    })
                    .when(state.has_media, |d| {
                        d.cursor_pointer()
                            .shadow(t.coral_glow_shadow())
                            .hover(move |s| s.bg(pp_hover))
                    })
                    .child(icon_svg(
                        if eff_playing {
                            VectorIcon::Pause
                        } else {
                            VectorIcon::Play
                        },
                        12.5,
                        pp_fg,
                    ))
                    .tooltip(make_tooltip(pp_tip, *t))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            let st = this.player.snapshot_state();
                            let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                            this.toggle_play_pause_unified(&st, cs.as_ref());
                            cx.notify();
                        }),
                    ),
            )
            .child(self.transport_icon_btn(
                "btn_stop",
                VectorIcon::Stop,
                if cast_active {
                    l.t("Stop & Disconnect Cast", "Hentikan & Putus Transmisi")
                } else {
                    l.t("Stop Playback", "Hentikan Pemutaran")
                },
                false,
                state.has_media,
                t,
                cx.listener(|this, _ev, _w, cx| {
                    cx.stop_propagation();
                    let st = this.player.snapshot_state();
                    let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                    this.stop_unified(&st, cs.as_ref());
                    cx.notify();
                }),
            ))
            .child(self.transport_icon_btn(
                "btn_skip_back",
                VectorIcon::SkipBack,
                l.t("Jump Backward 10s (Left)", "Mundur 10 dtk (Kiri)"),
                false,
                state.has_media,
                t,
                cx.listener(move |this, _ev, _w, cx| {
                    cx.stop_propagation();
                    let st = this.player.snapshot_state();
                    let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                    this.seek_unified((cur - 10.0).max(0.0), &st, cs.as_ref());
                    cx.notify();
                }),
            ))
            .child(self.transport_icon_btn(
                "btn_skip_fwd",
                VectorIcon::SkipForward,
                l.t("Jump Forward 10s (Right)", "Maju 10 dtk (Kanan)"),
                false,
                state.has_media,
                t,
                cx.listener(move |this, _ev, _w, cx| {
                    cx.stop_propagation();
                    let st = this.player.snapshot_state();
                    let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                    this.seek_unified(cur + 10.0, &st, cs.as_ref());
                    cx.notify();
                }),
            ));

        if self.playlist.len() > 1 {
            row2_left = row2_left
                .child(hairline_v(15.0, t.border))
                .child(self.transport_icon_btn(
                    "btn_prev_tr",
                    VectorIcon::PrevTrack,
                    l.t("Previous Track", "Trek Sebelumnya"),
                    false,
                    true,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        let st = this.player.snapshot_state();
                        this.play_adjacent(&st, -1);
                        cx.notify();
                    }),
                ))
                .child(self.transport_icon_btn(
                    "btn_next_tr",
                    VectorIcon::NextTrack,
                    l.t("Next Track", "Trek Berikutnya"),
                    false,
                    true,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        let st = this.player.snapshot_state();
                        this.play_adjacent(&st, 1);
                        cx.notify();
                    }),
                ));
        }

        if self.loop_a_draft.is_some() || self.loop_b_draft.is_some() {
            let ab_text = match (self.loop_a_draft, self.loop_b_draft) {
                (Some(a), Some(b)) => format!("A-B {}–{}", format_hms(a), format_hms(b)),
                (Some(a), None) => format!("{}: {}", l.t("Loop A", "Ulangi A"), format_hms(a)),
                (None, Some(b)) => format!("{}: {}", l.t("Loop B", "Ulangi B"), format_hms(b)),
                _ => String::new(),
            };
            row2_left = row2_left.child(
                div()
                    .id("btn_ab_clear_pill")
                    .ml(px(3.0))
                    .cursor_pointer()
                    .child(status_pill(ab_text, t.warning))
                    .tooltip(make_tooltip(
                        l.t("Click to clear A-B loop", "Klik untuk hapus ulangi A-B"),
                        *t,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _ev, _w, cx| {
                            cx.stop_propagation();
                            this.loop_a_draft = None;
                            this.loop_b_draft = None;
                            this.player.send(PlayerCommand::SetLoopAB(None, None));
                            let lang = this.language;
                            this.set_toast(lang.t("A-B Loop cleared", "Ulangi A-B dihapus"));
                            cx.notify();
                        }),
                    ),
            );
        }

        // Row 2 Right: Mute + Volume Slider + Speed + Aspect + Quick Subs + Snapshot + (Exit Fullscreen)
        let vol_icon = if state.muted || state.volume <= 0.005 {
            VectorIcon::VolumeMute
        } else if state.volume < 0.55 {
            VectorIcon::VolumeLow
        } else {
            VectorIcon::VolumeHigh
        };
        let vol_tip = if state.muted {
            l.t("Unmute Audio (M)", "Bunyikan Audio (M)")
        } else {
            l.t("Mute Audio (M)", "Bisukan Audio (M)")
        };

        let mut row2_right = div()
            .flex()
            .items_center()
            .gap(px(5.0))
            .child(self.transport_icon_btn(
                "btn_mute",
                vol_icon,
                vol_tip,
                state.muted,
                true,
                t,
                cx.listener(|this, _ev, _w, cx| {
                    cx.stop_propagation();
                    let st = this.player.snapshot_state();
                    let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                    this.toggle_mute_unified(&st, cs.as_ref());
                    cx.notify();
                }),
            ))
            .child(self.render_volume_slider(state.volume, state.muted, t, cx))
            .child(hairline_v(15.0, t.border));

        // Speed upward popup selector
        let spd_open = self.open_bottom_popup == Some(BottomPopup::Speed);
        let spd_trigger = self.compact_selector_btn(
            "btn_speed_sel",
            format!("{:.2}x", state.speed),
            true,
            spd_open,
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.open_menu = None;
                this.open_submenu = None;
                this.open_bottom_popup = if this.open_bottom_popup == Some(BottomPopup::Speed) {
                    None
                } else {
                    Some(BottomPopup::Speed)
                };
                cx.notify();
            }),
        );
        let mut spd_wrap = div().relative().child(spd_trigger);
        if spd_open {
            let menu_theme = self.theme();
            let mut panel = self.menu_shell(128.0, &menu_theme);
            for spd in [0.5_f64, 0.75, 1.0, 1.25, 1.5, 2.0] {
                panel = panel.child(self.menu_toggle_row(
                    format!("q_spd_{spd}"),
                    &format!("{spd:.2}x"),
                    (state.speed - spd).abs() < 0.01,
                    true,
                    None,
                    true,
                    &menu_theme,
                    cx.listener(move |this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.close_all_menus();
                        this.player.send(PlayerCommand::SetSpeed(spd));
                        cx.notify();
                    }),
                ));
            }
            spd_wrap = spd_wrap.child(
                deferred(
                    anchored()
                        .anchor(Corner::BottomRight)
                        .offset(point(px(56.0), px(-30.0)))
                        .snap_to_window_with_margin(px(6.0))
                        .child(panel),
                )
                .with_priority(2),
            );
        }
        row2_right = row2_right.child(spd_wrap);

        // Aspect Ratio upward popup selector
        let asp_open = self.open_bottom_popup == Some(BottomPopup::AspectRatio);
        let asp_trigger = self.compact_selector_btn(
            "btn_aspect_sel",
            l.aspect_short(self.aspect_mode).to_string(),
            false,
            asp_open,
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.open_menu = None;
                this.open_submenu = None;
                this.open_bottom_popup =
                    if this.open_bottom_popup == Some(BottomPopup::AspectRatio) {
                        None
                    } else {
                        Some(BottomPopup::AspectRatio)
                    };
                cx.notify();
            }),
        );
        let mut asp_wrap = div().relative().child(asp_trigger);
        if asp_open {
            let menu_theme = self.theme();
            let mut panel = self.menu_shell(156.0, &menu_theme);
            for mode in AspectRatioMode::ALL {
                panel = panel.child(self.menu_toggle_row(
                    format!("q_asp_{mode:?}"),
                    l.aspect_label(mode),
                    self.aspect_mode == mode,
                    true,
                    None,
                    true,
                    &menu_theme,
                    cx.listener(move |this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.close_all_menus();
                        this.aspect_mode = mode;
                        cx.notify();
                    }),
                ));
            }
            asp_wrap = asp_wrap.child(
                deferred(
                    anchored()
                        .anchor(Corner::BottomRight)
                        .offset(point(px(74.0), px(-30.0)))
                        .snap_to_window_with_margin(px(6.0))
                        .child(panel),
                )
                .with_priority(2),
            );
        }
        row2_right = row2_right.child(asp_wrap);

        // Quick Subtitle Track Switcher upward popup
        let sub_open = self.open_bottom_popup == Some(BottomPopup::Subtitles);
        let sub_active = self.active_sub_source != ActiveSubtitleSource::None;
        let sub_tip = if self.sub_extracting {
            l.t(
                "Extracting embedded subtitles...",
                "Mengekstrak subtitel tertanam...",
            )
        } else if sub_active {
            l.t(
                "Subtitles Active — Click to switch track",
                "Subtitel Aktif — Klik untuk ganti trek",
            )
        } else {
            l.t(
                "Subtitles — Click to select or load track",
                "Subtitel — Klik untuk memilih atau memuat trek",
            )
        };
        let mut sub_wrap = div().relative().child(self.transport_icon_btn(
            "btn_quick_subs",
            VectorIcon::Subtitles,
            sub_tip,
            sub_active || sub_open,
            state.has_media,
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.open_menu = None;
                this.open_submenu = None;
                this.open_bottom_popup = if this.open_bottom_popup == Some(BottomPopup::Subtitles) {
                    None
                } else {
                    Some(BottomPopup::Subtitles)
                };
                cx.notify();
            }),
        ));
        if sub_open {
            let menu_theme = self.theme();
            let panel = self.render_subtitle_track_list(state, 256.0, true, &menu_theme, cx);
            sub_wrap = sub_wrap.child(
                deferred(
                    anchored()
                        .anchor(Corner::BottomRight)
                        .offset(point(px(26.0), px(-30.0)))
                        .snap_to_window_with_margin(px(6.0))
                        .child(panel),
                )
                .with_priority(2),
            );
        }
        row2_right = row2_right.child(sub_wrap);

        // Snapshot PNG button (NO duplicate Cast button on bottom transport bar!)
        row2_right = row2_right.child(self.transport_icon_btn(
            "btn_snapshot",
            VectorIcon::Camera,
            l.t("Take Snapshot PNG (S)", "Ambil Tangkapan Layar PNG (S)"),
            false,
            state.has_media,
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.save_screenshot();
                cx.notify();
            }),
        ));

        if self.fullscreen {
            row2_right = row2_right.child(self.transport_icon_btn(
                "btn_exit_fs",
                VectorIcon::FullscreenExit,
                l.t("Exit Fullscreen (Esc / F11)", "Keluar Layar Penuh (Esc / F11)"),
                false,
                true,
                t,
                cx.listener(|this, _ev, window, cx| {
                    cx.stop_propagation();
                    this.toggle_fullscreen(window);
                    cx.notify();
                }),
            ));
        }

        let row2 = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .child(row2_left)
            .child(row2_right);

        div().w_full().flex().flex_col().gap(px(4.0)).child(row1).child(row2)
    }

    #[allow(clippy::too_many_arguments)]
    fn transport_icon_btn(
        &self,
        id: &'static str,
        icon: VectorIcon,
        tip: &str,
        active: bool,
        enabled: bool,
        t: &RouterTheme,
        on_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let bg = if active { t.brand_tint } else { t.surface_2 };
        let border = if active { t.brand } else { t.border };
        let fg = if !enabled {
            t.text_muted
        } else if active {
            t.brand
        } else {
            t.text_main
        };
        let h_bg = if active { t.brand_tint } else { t.surface_hover };
        let h_border = t.brand;

        div()
            .id(id)
            .size(px(26.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .bg(bg)
            .border_1()
            .border_color(border)
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(h_bg).border_color(h_border))
                    .on_mouse_down(MouseButton::Left, on_down)
            })
            .child(icon_svg(icon, 12.5, fg))
            .tooltip(make_tooltip(tip.to_string(), *t))
    }

    fn compact_selector_btn(
        &self,
        id: &'static str,
        label: String,
        mono: bool,
        active: bool,
        t: &RouterTheme,
        on_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let bg = if active { t.brand_tint } else { t.surface_2 };
        let border = if active { t.brand } else { t.border };
        let fg = if active { t.brand } else { t.text_main };
        let h_bg = if active { t.brand_tint } else { t.surface_hover };
        let h_border = t.brand;

        div()
            .id(id)
            .h(px(26.0))
            .px(px(7.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .bg(bg)
            .border_1()
            .border_color(border)
            .hover(move |s| s.bg(h_bg).border_color(h_border))
            .on_mouse_down(MouseButton::Left, on_down)
            .child(
                div()
                    .font_family(if mono { FONT_MONO } else { FONT_UI })
                    .text_size(px(10.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(fg)
                    .child(label),
            )
            .child(icon_svg(VectorIcon::ChevronDown, 9.5, t.text_muted))
    }

    fn render_seekbar(
        &self,
        cur: f64,
        dur: f64,
        has_media: bool,
        cast_active: bool,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let bounds_cell = self.seekbar_bounds.clone();
        let bounds_for_down = self.seekbar_bounds.clone();
        let last_pos = self.last_mouse_pos;
        let seeking = self.seeking_timeline;
        let loop_a = self.loop_a_draft;
        let loop_b = self.loop_b_draft;
        let frac = if has_media && dur > 0.001 {
            (cur / dur).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let theme = *t;

        let hover_preview = if has_media {
            let b = self.seekbar_bounds.get();
            let w = f32::from(b.size.width);
            if w > 1.0 {
                last_pos
                    .filter(|p| b.contains(p) || seeking)
                    .map(|p| {
                        let f = ((f32::from(p.x) - f32::from(b.origin.x)) / w).clamp(0.0, 1.0);
                        (f, format_hms(f as f64 * dur))
                    })
            } else {
                None
            }
        } else {
            None
        };

        let mut container = div()
            .id("timeline_seekbar")
            .flex_1()
            .h(px(20.0))
            .relative()
            .when(has_media, |d| d.cursor_pointer())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    let st = this.player.snapshot_state();
                    if !st.has_media {
                        return;
                    }
                    let b = bounds_for_down.get();
                    let w = f32::from(b.size.width);
                    if w > 1.0 {
                        let f = ((f32::from(ev.position.x) - f32::from(b.origin.x)) / w)
                            .clamp(0.0, 1.0) as f64;
                        let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                        let d = st.telemetry.duration_secs.max(0.001);
                        this.seeking_timeline = true;
                        this.seek_unified(f * d, &st, cs.as_ref());
                        cx.notify();
                    }
                }),
            )
            .child(
                canvas(
                    move |bounds, _w, _cx| {
                        bounds_cell.set(bounds);
                        bounds
                    },
                    move |bounds, _, window, _cx| {
                        let w = f32::from(bounds.size.width);
                        let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                        let left = f32::from(bounds.origin.x);
                        let hovered = last_pos.map(|p| bounds.contains(&p)).unwrap_or(false) || seeking;
                        let track_h = if hovered && has_media { 6.0_f32 } else { 4.0_f32 };
                        let track_y = cy - track_h * 0.5;
                        let r = track_h * 0.5;

                        // Background rail
                        window.paint_quad(quad(
                            Bounds::new(point(px(left), px(track_y)), size(px(w), px(track_h))),
                            Corners::all(px(r)),
                            theme.surface_2,
                            Edges::default(),
                            rgba(0x00000000),
                            gpui::BorderStyle::Solid,
                        ));

                        // A-B Loop span & pins
                        if has_media && dur > 0.001 {
                            if let (Some(a), Some(b_t)) = (loop_a, loop_b) {
                                let fa = (a.min(b_t) / dur).clamp(0.0, 1.0) as f32;
                                let fb = (a.max(b_t) / dur).clamp(0.0, 1.0) as f32;
                                let span_w = ((fb - fa) * w).max(2.0);
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(px(left + fa * w), px(track_y)),
                                        size(px(span_w), px(track_h)),
                                    ),
                                    with_alpha(theme.warning, 0.45),
                                ));
                            }
                            for pt in [loop_a, loop_b].into_iter().flatten() {
                                let fp = (pt / dur).clamp(0.0, 1.0) as f32;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(px(left + fp * w - 1.0), px(cy - 6.0)),
                                        size(px(2.0), px(12.0)),
                                    ),
                                    theme.warning,
                                ));
                            }
                        }

                        // Progress fill
                        let fill_col = if cast_active { theme.success } else { theme.brand };
                        let fill_w = (w * frac).clamp(0.0, w);
                        if fill_w > 0.5 {
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(left), px(track_y)),
                                    size(px(fill_w), px(track_h)),
                                ),
                                Corners::all(px(r)),
                                fill_col,
                                Edges::default(),
                                rgba(0x00000000),
                                gpui::BorderStyle::Solid,
                            ));
                        }

                        // Glowing thumb
                        if has_media && (hovered || fill_w > 0.5) {
                            let thumb_r = if hovered { 6.0_f32 } else { 4.5_f32 };
                            let tx = left + fill_w;
                            if hovered {
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(tx - thumb_r - 3.0), px(cy - thumb_r - 3.0)),
                                        size(px((thumb_r + 3.0) * 2.0), px((thumb_r + 3.0) * 2.0)),
                                    ),
                                    Corners::all(px(thumb_r + 3.0)),
                                    with_alpha(fill_col, 0.25),
                                    Edges::default(),
                                    rgba(0x00000000),
                                    gpui::BorderStyle::Solid,
                                ));
                            }
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(tx - thumb_r), px(cy - thumb_r)),
                                    size(px(thumb_r * 2.0), px(thumb_r * 2.0)),
                                ),
                                Corners::all(px(thumb_r)),
                                rgb(0xFFFFFF),
                                Edges::all(px(2.0)),
                                fill_col,
                                gpui::BorderStyle::Solid,
                            ));
                        }
                    },
                )
                .size_full(),
            );

        // Hover timestamp preview pill floating cleanly above seekbar
        if let Some((h_frac, ts_text)) = hover_preview {
            let b = self.seekbar_bounds.get();
            let w = f32::from(b.size.width);
            let pill_x = (h_frac * w - 28.0).clamp(0.0, (w - 58.0).max(0.0));
            container = container.child(
                div()
                    .absolute()
                    .left(px(pill_x))
                    .top(px(-24.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .bg(t.card)
                    .border_1()
                    .border_color(t.border)
                    .shadow(t.menu_shadow())
                    .font_family(FONT_MONO)
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_main)
                    .child(ts_text),
            );
        }

        div().flex_1().min_w(px(60.0)).child(container)
    }

    fn render_volume_slider(
        &self,
        volume: f32,
        muted: bool,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let bounds_cell = self.volume_bounds.clone();
        let bounds_for_down = self.volume_bounds.clone();
        let eff_vol = if muted { 0.0 } else { volume.clamp(0.0, 1.2) };
        let frac = (eff_vol / 1.2).clamp(0.0, 1.0);
        let pct_tip = format!("{}%", (eff_vol * 100.0).round() as u32);
        let theme = *t;
        let dragging = self.dragging_volume;
        let last_pos = self.last_mouse_pos;

        div()
            .id("volume_slider")
            .w(px(76.0))
            .h(px(22.0))
            .cursor_pointer()
            .tooltip(make_tooltip(pct_tip, *t))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    let b = bounds_for_down.get();
                    let w = f32::from(b.size.width);
                    if w > 1.0 {
                        let f = ((f32::from(ev.position.x) - f32::from(b.origin.x)) / w)
                            .clamp(0.0, 1.0);
                        let st = this.player.snapshot_state();
                        let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                        this.dragging_volume = true;
                        this.set_volume_unified(f * 1.2, st.muted, cs.as_ref());
                        cx.notify();
                    }
                }),
            )
            .child(
                canvas(
                    move |bounds, _w, _cx| {
                        bounds_cell.set(bounds);
                        bounds
                    },
                    move |bounds, _, window, _cx| {
                        let w = f32::from(bounds.size.width);
                        let left = f32::from(bounds.origin.x);
                        let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                        let hovered = last_pos.map(|p| bounds.contains(&p)).unwrap_or(false) || dragging;
                        let th = if hovered { 5.0_f32 } else { 4.0_f32 };
                        let ty = cy - th * 0.5;
                        let fill_col = if eff_vol > 1.02 {
                            theme.warning
                        } else {
                            theme.brand
                        };

                        window.paint_quad(quad(
                            Bounds::new(point(px(left), px(ty)), size(px(w), px(th))),
                            Corners::all(px(th * 0.5)),
                            theme.surface_2,
                            Edges::default(),
                            rgba(0x00000000),
                            gpui::BorderStyle::Solid,
                        ));

                        // 100% unity marker tick
                        let x100 = left + w * (1.0 / 1.2);
                        window.paint_quad(fill(
                            Bounds::new(point(px(x100), px(cy - 4.5)), size(px(1.0), px(9.0))),
                            theme.border,
                        ));

                        let fw = (w * frac).clamp(0.0, w);
                        if fw > 0.5 {
                            window.paint_quad(quad(
                                Bounds::new(point(px(left), px(ty)), size(px(fw), px(th))),
                                Corners::all(px(th * 0.5)),
                                fill_col,
                                Edges::default(),
                                rgba(0x00000000),
                                gpui::BorderStyle::Solid,
                            ));
                        }

                        let tr = if hovered { 5.2_f32 } else { 4.2_f32 };
                        window.paint_quad(quad(
                            Bounds::new(
                                point(px(left + fw - tr), px(cy - tr)),
                                size(px(tr * 2.0), px(tr * 2.0)),
                            ),
                            Corners::all(px(tr)),
                            rgb(0xFFFFFF),
                            Edges::all(px(1.8)),
                            fill_col,
                            gpui::BorderStyle::Solid,
                        ));
                    },
                )
                .size_full(),
            )
    }
}

// ---------------------------------------------------------------------------
// Right Collapsible Playlist Drawer
// ---------------------------------------------------------------------------

impl CineRustApp {
    fn render_playlist_drawer(
        &self,
        state: &PlayerSharedState,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.language;
        let has_items = !self.playlist.is_empty();
        let add_hover = t.brand_hover;
        let clr_hover = t.surface_hover;

        let header = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .pb(px(7.0))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon_svg(VectorIcon::Playlist, 13.0, t.brand))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .child(l.t("Playlist", "Daftar Putar").to_string()),
                    )
                    .child(status_pill(self.playlist.len().to_string(), t.brand)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id("pl_add_btn")
                            .h(px(22.0))
                            .px(px(7.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .bg(t.brand)
                            .border_1()
                            .border_color(t.brand_hover)
                            .hover(move |s| s.bg(add_hover))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(l.t("+ Add", "+ Tambah").to_string())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.open_file_dialog(cx);
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("pl_clear_btn")
                            .h(px(22.0))
                            .px(px(7.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .bg(t.surface_2)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_muted)
                            .when(has_items, |d| {
                                d.cursor_pointer()
                                    .hover(move |s| s.bg(clr_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _ev, _w, cx| {
                                            cx.stop_propagation();
                                            this.playlist.clear();
                                            this.config.recent_files.clear();
                                            this.mark_config_dirty();
                                            cx.notify();
                                        }),
                                    )
                            })
                            .child(l.t("Clear", "Hapus").to_string()),
                    ),
            );

        let body: AnyElement = if !has_items {
            let cta_h = t.brand_hover;
            router_card(t)
                .items_center()
                .gap(px(5.0))
                .py(px(14.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_main)
                        .child(l.t("Your playlist is empty", "Daftar putar masih kosong").to_string()),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(t.text_muted)
                        .text_center()
                        .child(
                            l.t(
                                "Add video or audio files to queue.",
                                "Tambahkan file video atau audio ke antrean.",
                            )
                            .to_string(),
                        ),
                )
                .child(
                    div()
                        .id("pl_empty_add")
                        .mt(px(4.0))
                        .h(px(26.0))
                        .px(px(12.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .cursor_pointer()
                        .bg(t.brand)
                        .hover(move |s| s.bg(cta_h))
                        .child(icon_svg(VectorIcon::FolderOpen, 11.5, rgb(0xFFFFFF)))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(l.t("Add Media", "Tambah Media").to_string()),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.open_file_dialog(cx);
                                cx.notify();
                            }),
                        ),
                )
                .into_any_element()
        } else {
            let mut list = div()
                .id("playlist_scroll")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(4.0));
            for (idx, p) in self.playlist.iter().enumerate() {
                let is_cur = state.current_path.as_ref() == Some(p);
                let p_clone = p.clone();
                let name = p
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string());
                let parent_hint = p
                    .parent()
                    .and_then(|par| par.file_name())
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();

                let row_bg = if is_cur { t.brand_tint } else { t.bg_alt };
                let row_border = if is_cur { t.brand } else { t.border_subtle };
                let h_bg = if is_cur { t.brand_tint } else { t.surface_hover };
                let h_b = if is_cur { t.brand } else { t.border };

                let leading: AnyElement = if is_cur {
                    icon_svg(VectorIcon::Play, 9.5, t.brand).into_any_element()
                } else {
                    div().size(px(4.5)).rounded_full().bg(t.text_muted).into_any_element()
                };

                let mut text_col = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(if is_cur {
                                FontWeight::BOLD
                            } else {
                                FontWeight::SEMIBOLD
                            })
                            .text_color(if is_cur { t.brand } else { t.text_main })
                            .truncate()
                            .child(name),
                    );
                if !parent_hint.is_empty() {
                    text_col = text_col.child(
                        div()
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_muted)
                            .truncate()
                            .child(parent_hint),
                    );
                }

                list = list.child(
                    div()
                        .id(("pl_item", idx))
                        .w_full()
                        .px(px(9.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .cursor_pointer()
                        .bg(row_bg)
                        .border_1()
                        .border_color(row_border)
                        .hover(move |s| s.bg(h_bg).border_color(h_b))
                        .tooltip(make_tooltip(p.display().to_string(), *t))
                        .child(leading)
                        .child(text_col)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.load_media_path(&p_clone, true);
                                cx.notify();
                            }),
                        ),
                );
            }
            list.into_any_element()
        };

        div()
            .w(px(248.0))
            .flex_none()
            .h_full()
            .p(px(10.0))
            .bg(t.surface)
            .border_l_1()
            .border_color(t.border)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(header)
            .child(body)
    }
}

// ---------------------------------------------------------------------------
// 5 Compact 9Router Modals
// ---------------------------------------------------------------------------

impl CineRustApp {
    fn modal_backdrop(
        &self,
        id: &'static str,
        t: &RouterTheme,
        on_backdrop_close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
        card: Div,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .absolute()
            .inset_0()
            .bg(t.backdrop)
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, on_backdrop_close)
            .child(card.on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                cx.stop_propagation();
            }))
    }

    fn modal_shell(&self, width_px: f32, t: &RouterTheme) -> Div {
        div()
            .w(px(width_px))
            .max_w_full()
            .mx(px(16.0))
            .p(px(12.0))
            .rounded(px(11.0))
            .bg(t.surface)
            .border_1()
            .border_color(t.border)
            .shadow(t.elevated_shadow())
            .flex()
            .flex_col()
            .gap(px(8.0))
    }

    #[allow(clippy::too_many_arguments)]
    fn modal_header(
        &self,
        id: &'static str,
        icon: VectorIcon,
        title: &str,
        subtitle: &str,
        badge_text: &str,
        badge_col: Rgba,
        t: &RouterTheme,
        on_close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Div {
        let close_h = t.surface_hover;
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .size(px(28.0))
                            .flex_none()
                            .rounded(px(7.0))
                            .bg(t.brand)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon_svg(icon, 14.0, rgb(0xFFFFFF))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_main)
                                    .truncate()
                                    .child(title.to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_muted)
                                    .truncate()
                                    .child(subtitle.to_string()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(status_pill(badge_text.to_string(), badge_col))
                    .child(
                        div()
                            .id(id)
                            .size(px(22.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(close_h))
                            .child(icon_svg(VectorIcon::Close, 11.5, t.text_muted))
                            .on_mouse_down(MouseButton::Left, on_close),
                    ),
            )
    }

    fn modal_footer_close(
        &self,
        id: &'static str,
        t: &RouterTheme,
        on_close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Div {
        let l = self.language;
        let h_bg = t.surface_hover;
        div()
            .w_full()
            .pt(px(6.0))
            .border_t_1()
            .border_color(t.border_subtle)
            .flex()
            .justify_end()
            .child(
                div()
                    .id(id)
                    .h(px(25.0))
                    .px(px(14.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .bg(t.surface_2)
                    .border_1()
                    .border_color(t.border)
                    .hover(move |s| s.bg(h_bg))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_main)
                    .child(l.t("Close", "Tutup").to_string())
                    .on_mouse_down(MouseButton::Left, on_close),
            )
    }

    // 1. Codec & Media Information Modal
    fn render_media_info_modal(
        &self,
        state: &PlayerSharedState,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let l = self.language;
        let status_label = if state.has_media {
            l.t("STREAMING", "MEMUTAR")
        } else {
            l.t("IDLE", "SIAGA")
        };
        let status_col = if state.has_media { t.success } else { t.text_muted };

        let mut card = self.modal_shell(520.0, t).child(self.modal_header(
            "close_media_info_x",
            VectorIcon::Info,
            l.t("Codec & Media Information", "Informasi Kodek & Media"),
            &truncate_middle(&state.file_name, 52),
            status_label,
            status_col,
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_media_info_modal = false;
                cx.notify();
            }),
        ));

        if !state.has_media {
            card = card.child(router_card(t).child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(
                        l.t(
                            "Open a video or audio file to inspect detected container atoms, elementary streams, and embedded subtitles.",
                            "Buka file video atau audio untuk memeriksa kontainer, aliran media, dan subtitel tertanam yang terdeteksi.",
                        )
                        .to_string(),
                    ),
            ));
        } else {
            let mut scroll = div()
                .id("media_info_scroll")
                .w_full()
                .max_h(px(340.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(10.0));

            if let Some(ref info) = state.stream_info {
                let short_container = info
                    .container_format
                    .split('(')
                    .next()
                    .unwrap_or(&info.container_format)
                    .trim();
                let res_val = if info.has_video {
                    format!("{}×{}", info.width, info.height)
                } else {
                    l.t("Audio Only", "Audio Saja").to_string()
                };
                let aud_val = if info.has_audio {
                    format!(
                        "{} {}ch",
                        compact_audio_name(&info.native_audio_codec),
                        info.audio_channels
                    )
                } else {
                    l.t("Muted / None", "Bisu / Kosong").to_string()
                };
                let sub_val = format!(
                    "{} {}",
                    info.subtitle_tracks.len(),
                    l.t("Embedded", "Tertanam")
                );
                let sub_sub = if self.subtitles.is_some() {
                    l.t("Active overlay", "Overlay aktif")
                } else {
                    l.t("Disabled", "Nonaktif")
                };

                scroll = scroll.child(
                    div()
                        .w_full()
                        .flex()
                        .gap(px(6.0))
                        .child(metric_summary_card(
                            l.t("CONTAINER", "KONTAINER"),
                            short_container,
                            &format_hms(info.duration_secs),
                            t.brand,
                            t,
                        ))
                        .child(metric_summary_card(
                            l.t("VIDEO STREAM", "ALIRAN VIDEO"),
                            &res_val,
                            &format!(
                                "{} @ {:.2} fps",
                                compact_video_name(&info.native_video_codec),
                                info.fps
                            ),
                            t.info,
                            t,
                        ))
                        .child(metric_summary_card(
                            l.t("AUDIO PIPELINE", "PIPA AUDIO"),
                            &aud_val,
                            &format!("{} Hz", info.audio_sample_rate),
                            t.success,
                            t,
                        ))
                        .child(metric_summary_card(
                            l.t("SUBTITLES", "SUBTITEL"),
                            &sub_val,
                            sub_sub,
                            t.warning,
                            t,
                        )),
                );

                // Video Tracks
                let mut v_sec = div().w_full().flex().flex_col().gap(px(4.0)).child(
                    section_heading(
                        l.t("Video Tracks", "Trek Video"),
                        info.video_tracks.len(),
                        t.info,
                        t,
                    ),
                );
                if info.video_tracks.is_empty() {
                    v_sec = v_sec.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .child(l.t("No video tracks", "Tidak ada trek video").to_string()),
                    );
                } else {
                    for tr in &info.video_tracks {
                        let ord = tr.ordinal;
                        let active = info.active_video_track == Some(ord);
                        let clickable = tr.mf_stream_index.is_some();
                        v_sec = v_sec.child(self.track_card(
                            format!("mi_vid_{ord}"),
                            tr,
                            active,
                            clickable,
                            t,
                            cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.player.send(PlayerCommand::SelectVideoTrack(Some(ord)));
                                cx.notify();
                            }),
                        ));
                    }
                }
                scroll = scroll.child(v_sec);

                // Audio Tracks
                let mut a_sec = div().w_full().flex().flex_col().gap(px(4.0)).child(
                    section_heading(
                        l.t("Audio Tracks", "Trek Audio"),
                        info.audio_tracks.len(),
                        t.success,
                        t,
                    ),
                );
                if info.audio_tracks.is_empty() {
                    a_sec = a_sec.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .child(l.t("No audio tracks", "Tidak ada trek audio").to_string()),
                    );
                } else {
                    for tr in &info.audio_tracks {
                        let ord = tr.ordinal;
                        let active = info.active_audio_track == Some(ord);
                        let clickable = tr.mf_stream_index.is_some();
                        a_sec = a_sec.child(self.track_card(
                            format!("mi_aud_{ord}"),
                            tr,
                            active,
                            clickable,
                            t,
                            cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.player.send(PlayerCommand::SelectAudioTrack(Some(ord)));
                                cx.notify();
                            }),
                        ));
                    }
                }
                scroll = scroll.child(a_sec);

                // Embedded Subtitle Tracks
                let mut s_sec = div().w_full().flex().flex_col().gap(px(4.0)).child(
                    section_heading(
                        l.t("Embedded Subtitle Tracks", "Trek Subtitel Tertanam"),
                        info.subtitle_tracks.len(),
                        t.warning,
                        t,
                    ),
                );
                if info.subtitle_tracks.is_empty() {
                    s_sec = s_sec.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .child(
                                l.t(
                                    "No embedded subtitle tracks detected in container",
                                    "Tidak ada trek subtitel tertanam dalam kontainer",
                                )
                                .to_string(),
                            ),
                    );
                } else {
                    for tr in &info.subtitle_tracks {
                        let tr_clone = tr.clone();
                        let cur_path = state.current_path.clone();
                        let active =
                            self.active_sub_source == ActiveSubtitleSource::Embedded(tr.ordinal);
                        s_sec = s_sec.child(self.track_card(
                            format!("mi_sub_{}", tr.ordinal),
                            tr,
                            active,
                            true,
                            t,
                            cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                if let Some(ref p) = cur_path {
                                    this.start_embedded_subtitle_extraction(p, &tr_clone, false);
                                }
                                cx.notify();
                            }),
                        ));
                    }
                }
                scroll = scroll.child(s_sec);
            }

            // Expandable Container Box / EBML Bitstream Tree
            if let Some(ref rep) = self.probed_report {
                let root_key = "root_tree".to_string();
                let root_open = self.expanded_tree_nodes.contains(&root_key);
                let mut tree_card = router_card(t).gap(px(4.0)).child(
                    div()
                        .id("tree_root_toggle")
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .cursor_pointer()
                        .child(icon_svg(
                            if root_open {
                                VectorIcon::ChevronDown
                            } else {
                                VectorIcon::ChevronRight
                            },
                            11.0,
                            t.brand,
                        ))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(t.text_main)
                                .child(format!(
                                    "{} ({} {})",
                                    l.t(
                                        "Container Box / EBML Bitstream Tree",
                                        "Struktur Kontainer / Pohon Bitstream EBML"
                                    ),
                                    rep.box_tree.len(),
                                    l.t("root elements", "elemen utama")
                                )),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                if !this.expanded_tree_nodes.remove(&root_key) {
                                    this.expanded_tree_nodes.insert(root_key.clone());
                                }
                                cx.notify();
                            }),
                        ),
                );
                if root_open {
                    for (idx, node) in rep.box_tree.iter().take(48).enumerate() {
                        tree_card = tree_card.child(self.render_container_node(
                            node,
                            format!("n_{idx}"),
                            0,
                            t,
                            cx,
                        ));
                    }
                }
                scroll = scroll.child(tree_card);
            }

            card = card.child(scroll);
        }

        card = card.child(self.modal_footer_close(
            "close_media_info_btn",
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_media_info_modal = false;
                cx.notify();
            }),
        ));

        self.modal_backdrop(
            "media_info_backdrop",
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_media_info_modal = false;
                cx.notify();
            }),
            card,
        )
    }

    fn track_card(
        &self,
        id: String,
        tr: &StreamTrackInfo,
        active: bool,
        clickable: bool,
        t: &RouterTheme,
        on_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let l = self.language;
        let bg = if active { t.brand_tint } else { t.bg_alt };
        let border = if active { t.brand } else { t.border_subtle };
        let h_bg = if active { t.brand_tint } else { t.surface_hover };
        let h_b = t.brand;

        let mut row = div()
            .id(SharedString::from(id))
            .w_full()
            .px(px(9.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .when(clickable, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(h_bg).border_color(h_b))
                    .on_mouse_down(MouseButton::Left, on_down)
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(11.5))
                    .font_weight(if active {
                        FontWeight::BOLD
                    } else {
                        FontWeight::SEMIBOLD
                    })
                    .text_color(if active { t.brand } else { t.text_main })
                    .truncate()
                    .child(tr.display_label()),
            );

        if active {
            row = row.child(status_pill(l.t("ACTIVE", "AKTIF"), t.brand));
        } else if clickable {
            row = row.child(
                div()
                    .flex_none()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_muted)
                    .child(l.t("Select", "Pilih").to_string()),
            );
        }
        row
    }

    fn render_container_node(
        &self,
        node: &ContainerNode,
        key: String,
        depth: usize,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let indent = (depth as f32) * 14.0 + 12.0;
        let heading = format!(
            "{} @ 0x{:X} ({} B) — {}",
            node.name, node.offset, node.size, node.description
        );
        if node.children.is_empty() || depth >= 4 {
            return div()
                .pl(px(indent))
                .font_family(FONT_MONO)
                .text_size(px(10.5))
                .text_color(t.text_secondary)
                .truncate()
                .child(heading);
        }

        let is_open = self.expanded_tree_nodes.contains(&key);
        let key_toggle = key.clone();
        let mut col = div().w_full().flex().flex_col().gap(px(2.0)).child(
            div()
                .id(SharedString::from(format!("tn_{key}")))
                .pl(px(indent - 12.0))
                .flex()
                .items_center()
                .gap(px(4.0))
                .cursor_pointer()
                .child(icon_svg(
                    if is_open {
                        VectorIcon::ChevronDown
                    } else {
                        VectorIcon::ChevronRight
                    },
                    9.5,
                    t.text_muted,
                ))
                .child(
                    div()
                        .flex_1()
                        .font_family(FONT_MONO)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_main)
                        .truncate()
                        .child(heading),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, _w, cx| {
                        cx.stop_propagation();
                        if !this.expanded_tree_nodes.remove(&key_toggle) {
                            this.expanded_tree_nodes.insert(key_toggle.clone());
                        }
                        cx.notify();
                    }),
                ),
        );

        if is_open {
            for (idx, ch) in node.children.iter().take(48).enumerate() {
                col = col.child(self.render_container_node(
                    ch,
                    format!("{key}_{idx}"),
                    depth + 1,
                    t,
                    cx,
                ));
            }
        }
        col
    }

    // 2. Cast to Device Modal
    fn render_cast_modal(
        &self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let l = self.language;

        let Some(snap) = cast_snap else {
            let card = self
                .modal_shell(420.0, t)
                .child(self.modal_header(
                    "close_cast_offline_x",
                    VectorIcon::Cast,
                    l.t("Cast to Device", "Transmisi ke Perangkat"),
                    l.t(
                        "Local network streaming server unavailable",
                        "Server streaming jaringan lokal tidak tersedia",
                    ),
                    l.t("OFFLINE", "LURING"),
                    t.danger,
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.show_cast_modal = false;
                        cx.notify();
                    }),
                ))
                .child(router_card(t).child(
                    div()
                        .text_size(px(11.0))
                        .text_color(t.text_muted)
                        .child(
                            l.t(
                                "Could not bind the local LAN HTTP streaming port. Check Windows Firewall permissions and restart CineRust.",
                                "Tidak dapat membuka port HTTP LAN lokal. Periksa izin Windows Firewall lalu mulai ulang CineRust.",
                            )
                            .to_string(),
                        ),
                ))
                .child(self.modal_footer_close(
                    "close_cast_offline_btn",
                    t,
                    cx.listener(|this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.show_cast_modal = false;
                        cx.notify();
                    }),
                ));
            return self.modal_backdrop(
                "cast_offline_backdrop",
                t,
                cx.listener(|this, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.show_cast_modal = false;
                    cx.notify();
                }),
                card,
            );
        };

        let subtitle = if let Some(ip) = snap.lan_ip {
            format!(
                "LAN {ip}  •  {}",
                l.t("Same Wi-Fi / Network", "Wi-Fi / Jaringan Sama")
            )
        } else {
            l.t(
                "No active LAN IPv4 network detected",
                "Tidak ada jaringan LAN IPv4 aktif terdeteksi",
            )
            .to_string()
        };
        let (pill_text, pill_col) = match &snap.state {
            CastPlaybackState::Playing => (l.t("CASTING", "MENAYANGKAN"), t.success),
            CastPlaybackState::Paused => (l.t("PAUSED", "DIJEDA"), t.warning),
            CastPlaybackState::Connecting => (l.t("CONNECTING", "MENGHUBUNGKAN"), t.warning),
            CastPlaybackState::Error(_) => (l.t("ERROR", "GALAT"), t.danger),
            _ if snap.scanning => (l.t("SCANNING", "MEMINDAI"), t.info),
            _ => (l.t("READY", "SIAP"), t.brand),
        };

        let mut card = self.modal_shell(424.0, t).child(self.modal_header(
            "close_cast_x",
            VectorIcon::Cast,
            l.t("Cast to Device", "Transmisi ke Perangkat"),
            &subtitle,
            pill_text,
            pill_col,
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_cast_modal = false;
                this.cast_ip_focused = false;
                cx.notify();
            }),
        ));

        // Active Remote Control Card
        if let Some(ref active_dev) = snap.active_device {
            let proto_col = cast_protocol_color(active_dev.protocol, t);
            let live_pos = snap.live_position_secs();
            let time_str = if snap.duration_secs > 1.0 {
                format!(
                    "{} / {}",
                    format_hms(live_pos),
                    format_hms(snap.duration_secs)
                )
            } else {
                format_hms(live_pos)
            };

            let top_row = div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .min_w(px(0.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(t.text_main)
                                .truncate()
                                .child(truncate_middle(&active_dev.name, 22)),
                        )
                        .child(status_pill(active_dev.protocol.badge(), proto_col))
                        .when(snap.audio_transcoded, |d| {
                            d.child(status_pill("AAC AUDIO", t.info))
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(FONT_MONO)
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(t.brand)
                        .child(time_str),
                );

            let mut active_card = div()
                .w_full()
                .p(px(9.0))
                .rounded(px(8.0))
                .bg(t.brand_tint)
                .border_1()
                .border_color(t.brand)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(top_row);

            if let CastPlaybackState::Error(ref err_msg) = snap.state {
                active_card = active_card.child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.danger)
                        .child(err_msg.clone()),
                );
            } else if snap.state == CastPlaybackState::Connecting {
                if let Some(ref note) = snap.status_note {
                    active_card = active_card.child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.warning)
                            .child(note.clone()),
                    );
                }
            }

            let is_error = matches!(snap.state, CastPlaybackState::Error(_));
            let brand_h = t.brand_hover;
            let surf_h = t.surface_hover;
            let mut ctrl_left = div().flex().items_center().gap(px(5.0));

            if is_error {
                let retry_dev = active_dev.clone();
                let can_retry = state.has_media;
                ctrl_left = ctrl_left.child(
                    div()
                        .id("cast_retry_btn")
                        .h(px(23.0))
                        .px(px(10.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .bg(if can_retry { t.brand } else { t.surface_2 })
                        .border_1()
                        .border_color(if can_retry { t.brand_hover } else { t.border })
                        .when(can_retry, |d| {
                            d.cursor_pointer()
                                .hover(move |s| s.bg(brand_h))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        let st = this.player.snapshot_state();
                                        let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                                        this.cast_to_device_now(retry_dev.clone(), &st, cs.as_ref());
                                        cx.notify();
                                    }),
                                )
                        })
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if can_retry { rgb(0xFFFFFF) } else { t.text_muted })
                        .child(l.t("Retry Cast", "Coba Lagi").to_string()),
                );
            } else {
                let is_playing = snap.state == CastPlaybackState::Playing;
                ctrl_left = ctrl_left
                    .child(
                        div()
                            .id("cast_pp_btn")
                            .h(px(23.0))
                            .px(px(10.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .bg(t.brand)
                            .border_1()
                            .border_color(t.brand_hover)
                            .hover(move |s| s.bg(brand_h))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(
                                if is_playing {
                                    l.t("Pause", "Jeda")
                                } else {
                                    l.t("Play", "Putar")
                                }
                                .to_string(),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    if let Some(ref mgr) = this.cast_manager {
                                        mgr.send_command(if is_playing {
                                            CastCommand::Pause
                                        } else {
                                            CastCommand::Play
                                        });
                                    }
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("cast_m15_btn")
                            .h(px(23.0))
                            .px(px(8.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.border)
                            .hover(move |s| s.bg(surf_h))
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .child("-15s")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    if let Some(ref mgr) = this.cast_manager {
                                        mgr.send_command(CastCommand::Seek(
                                            (live_pos - 15.0).max(0.0),
                                        ));
                                    }
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("cast_p15_btn")
                            .h(px(23.0))
                            .px(px(8.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.border)
                            .hover(move |s| s.bg(surf_h))
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .child("+15s")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    if let Some(ref mgr) = this.cast_manager {
                                        mgr.send_command(CastCommand::Seek(live_pos + 15.0));
                                    }
                                    cx.notify();
                                }),
                            ),
                    );
            }

            let dng_hover = with_alpha(t.danger, 0.14);
            let ctrl_row = div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(ctrl_left)
                .child(
                    div()
                        .id("cast_disconnect_btn")
                        .h(px(23.0))
                        .px(px(10.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .bg(t.surface)
                        .border_1()
                        .border_color(t.danger)
                        .hover(move |s| s.bg(dng_hover))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(t.danger)
                        .child(l.t("Disconnect", "Putuskan").to_string())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, _w, cx| {
                                cx.stop_propagation();
                                let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                                this.stop_casting_and_align_local(cs.as_ref());
                                cx.notify();
                            }),
                        ),
                );
            active_card = active_card.child(ctrl_row);
            card = card.child(active_card);
        }

        // Ready Devices Header + Rescan
        let scan_h = t.surface_hover;
        card = card.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(t.text_main)
                                .child(l.t("Ready Devices", "Perangkat Siap").to_string()),
                        )
                        .child(status_pill(snap.devices.len().to_string(), t.brand)),
                )
                .child(
                    div()
                        .id("cast_rescan_btn")
                        .h(px(22.0))
                        .px(px(9.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .bg(t.surface_2)
                        .border_1()
                        .border_color(t.border)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if snap.scanning {
                            t.text_muted
                        } else {
                            t.text_main
                        })
                        .when(!snap.scanning, |d| {
                            d.cursor_pointer()
                                .hover(move |s| s.bg(scan_h))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        if let Some(ref mgr) = this.cast_manager {
                                            mgr.start_scan();
                                        }
                                        cx.notify();
                                    }),
                                )
                        })
                        .child(
                            if snap.scanning {
                                l.t("Scanning...", "Memindai...")
                            } else {
                                l.t("Rescan", "Pindai Ulang")
                            }
                            .to_string(),
                        ),
                ),
        );

        // Device List
        let mut dev_scroll = div()
            .id("cast_devices_scroll")
            .w_full()
            .max_h(px(150.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(5.0));

        if snap.devices.is_empty() {
            let headline = if snap.scanning {
                l.t(
                    "Scanning your Wi-Fi / LAN for ready receivers...",
                    "Memindai Wi-Fi / LAN untuk perangkat penerima...",
                )
            } else {
                l.t(
                    "No Smart TV, Chromecast, or AirPlay receiver found yet.",
                    "Belum ada Smart TV, Chromecast, atau penerima AirPlay ditemukan.",
                )
            };
            dev_scroll = dev_scroll.child(
                router_card(t)
                    .gap(px(3.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_main)
                            .child(headline.to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(t.text_muted)
                            .child(
                                l.t(
                                    "Make sure the TV or Cast device is on the same Wi-Fi network, probe its IP below, or open the LAN Watch URL on any device browser.",
                                    "Pastikan TV atau perangkat berada di Wi-Fi yang sama, periksa IP di bawah, atau buka URL Tonton LAN di browser perangkat lain.",
                                )
                                .to_string(),
                            ),
                    ),
            );
        } else {
            for (idx, dev) in snap.devices.iter().enumerate() {
                let is_active = snap
                    .active_device
                    .as_ref()
                    .map(|a| a.id == dev.id)
                    .unwrap_or(false);
                let proto_col = cast_protocol_color(dev.protocol, t);
                let dev_clone = dev.clone();
                let brand_h = t.brand_hover;
                let dng_h = with_alpha(t.danger, 0.14);

                let action_btn = if is_active {
                    div()
                        .id(("cast_dev_stop", idx))
                        .h(px(23.0))
                        .px(px(10.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .bg(t.surface)
                        .border_1()
                        .border_color(t.danger)
                        .hover(move |s| s.bg(dng_h))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(t.danger)
                        .child(l.t("Stop", "Hentikan").to_string())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, _w, cx| {
                                cx.stop_propagation();
                                let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                                this.stop_casting_and_align_local(cs.as_ref());
                                cx.notify();
                            }),
                        )
                } else {
                    let can_cast = state.has_media;
                    div()
                        .id(("cast_dev_go", idx))
                        .h(px(23.0))
                        .px(px(11.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .bg(if can_cast { t.brand } else { t.surface_2 })
                        .border_1()
                        .border_color(if can_cast { t.brand_hover } else { t.border })
                        .when(can_cast, |d| {
                            d.cursor_pointer()
                                .hover(move |s| s.bg(brand_h))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        let st = this.player.snapshot_state();
                                        let cs = this.cast_manager.as_ref().map(|m| m.snapshot());
                                        this.cast_to_device_now(
                                            dev_clone.clone(),
                                            &st,
                                            cs.as_ref(),
                                        );
                                        cx.notify();
                                    }),
                                )
                        })
                        .when(!can_cast, |d| {
                            d.tooltip(make_tooltip(
                                l.t(
                                    "Open a video file first to cast",
                                    "Buka file video terlebih dahulu untuk transmisi",
                                ),
                                *t,
                            ))
                        })
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if can_cast { rgb(0xFFFFFF) } else { t.text_muted })
                        .child(l.t("Cast", "Tayang").to_string())
                };

                dev_scroll = dev_scroll.child(
                    div()
                        .w_full()
                        .px(px(9.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(if is_active { t.brand_tint } else { t.bg_alt })
                        .border_1()
                        .border_color(if is_active { t.brand } else { t.border })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(t.text_main)
                                                .truncate()
                                                .child(truncate_middle(&dev.name, 26)),
                                        )
                                        .child(status_pill(dev.protocol.badge(), proto_col)),
                                )
                                .child(
                                    div()
                                        .font_family(FONT_MONO)
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(t.text_muted)
                                        .truncate()
                                        .child(format!(
                                            "{}  •  {}:{}",
                                            truncate_middle(&dev.model, 24),
                                            dev.ip,
                                            dev.port
                                        )),
                                ),
                        )
                        .child(action_btn),
                );
            }
        }
        card = card.child(dev_scroll);

        // Direct LAN IP Probe Input Card
        let ip_empty = self.manual_cast_ip.trim().is_empty();
        let probe_h = t.surface_hover;
        let ip_display = if self.manual_cast_ip.is_empty() && !self.cast_ip_focused {
            l.t(
                "Direct Device IP (e.g. 192.168.1.50)",
                "IP Perangkat Langsung (mis. 192.168.1.50)",
            )
            .to_string()
        } else if self.cast_ip_focused {
            format!("{}|", self.manual_cast_ip)
        } else {
            self.manual_cast_ip.clone()
        };

        let mut ip_card = router_card(t).gap(px(4.0)).child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("cast_ip_input")
                        .flex_1()
                        .h(px(26.0))
                        .px(px(8.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .cursor_text()
                        .bg(t.surface)
                        .border_1()
                        .border_color(if self.cast_ip_focused {
                            t.brand
                        } else {
                            t.border
                        })
                        .font_family(FONT_MONO)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if self.manual_cast_ip.is_empty() && !self.cast_ip_focused {
                            t.text_muted
                        } else {
                            t.text_main
                        })
                        .child(ip_display)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                cx.stop_propagation();
                                this.cast_ip_focused = true;
                                this.focus_handle.focus(window);
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    div()
                        .id("cast_probe_ip_btn")
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .bg(t.surface_2)
                        .border_1()
                        .border_color(t.border)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if ip_empty { t.text_muted } else { t.text_main })
                        .when(!ip_empty, |d| {
                            d.cursor_pointer()
                                .hover(move |s| s.bg(probe_h))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        this.probe_manual_cast_ip();
                                        cx.notify();
                                    }),
                                )
                        })
                        .child(l.t("Probe IP", "Cek IP").to_string()),
                ),
        );
        if let Some(ref note) = snap.status_note {
            ip_card = ip_card.child(
                div()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_muted)
                    .child(note.clone()),
            );
        }
        card = card.child(ip_card);

        // Universal Same-Wi-Fi Web Browser Receiver Card
        let live_badge = if state.has_media && snap.watch_page_url.is_some() {
            let txt = if snap.web_clients_served > 0 {
                format!("LIVE • {}", snap.web_clients_served)
            } else {
                "LIVE".to_string()
            };
            status_pill(txt, t.success)
        } else {
            status_pill(l.t("IDLE", "SIAGA"), t.text_muted)
        };

        let mut web_card = router_card(t)
            .gap(px(5.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .child(
                                l.t(
                                    "Watch on Any Device Browser",
                                    "Tonton di Browser Perangkat Lain",
                                )
                                .to_string(),
                            ),
                    )
                    .child(live_badge),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(t.text_muted)
                    .child(
                        l.t(
                            "Live-synced with CineRust playback & subtitles on any phone, tablet, laptop, or TV browser:",
                            "Tersinkron langsung dengan pemutaran & subtitel CineRust di browser ponsel, tablet, laptop, atau TV:",
                        )
                        .to_string(),
                    ),
            );

        if let Some(ref url) = snap.watch_page_url {
            let url_copy = url.clone();
            let brand_h = t.brand_hover;
            web_card = web_card.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .h(px(25.0))
                            .px(px(8.0))
                            .rounded(px(5.0))
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.brand)
                                    .truncate()
                                    .child(url.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id("cast_copy_url_btn")
                            .h(px(25.0))
                            .px(px(10.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .bg(t.brand)
                            .border_1()
                            .border_color(t.brand_hover)
                            .hover(move |s| s.bg(brand_h))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(l.t("Copy URL", "Salin URL").to_string())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        url_copy.clone(),
                                    ));
                                    let lang = this.language;
                                    this.set_toast(format!(
                                        "{}: {url_copy}",
                                        lang.t("Copied LAN Watch URL", "URL Tonton LAN disalin")
                                    ));
                                    cx.notify();
                                }),
                            ),
                    ),
            );
            if !state.has_media {
                web_card = web_card.child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.warning)
                        .child(
                            l.t(
                                "Open a video in CineRust to stream over this link.",
                                "Buka video di CineRust untuk menayangkan lewat tautan ini.",
                            )
                            .to_string(),
                        ),
                );
            }
        } else {
            web_card = web_card.child(
                div()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.warning)
                    .child(
                        l.t(
                            "Connect this PC to Wi-Fi or Ethernet to generate a LAN Watch URL.",
                            "Hubungkan PC ini ke Wi-Fi atau Ethernet untuk membuat URL Tonton LAN.",
                        )
                        .to_string(),
                    ),
            );
        }
        card = card.child(web_card);

        card = card.child(self.modal_footer_close(
            "close_cast_btn",
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_cast_modal = false;
                this.cast_ip_focused = false;
                cx.notify();
            }),
        ));

        self.modal_backdrop(
            "cast_modal_backdrop",
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_cast_modal = false;
                this.cast_ip_focused = false;
                cx.notify();
            }),
            card,
        )
    }

    // 3. Keyboard Shortcuts Modal
    fn render_shortcuts_modal(&self, t: &RouterTheme, cx: &mut Context<Self>) -> Stateful<Div> {
        let l = self.language;
        let shortcuts = [
            ("Ctrl + O", l.t("Open Video / Media File", "Buka File Video / Media")),
            (
                "Ctrl + K",
                l.t(
                    "Cast to Device (Same Network)",
                    "Transmisi ke Perangkat (Jaringan Sama)",
                ),
            ),
            (
                l.t("Space / Click", "Spasi / Klik"),
                l.t("Play / Pause Video", "Putar / Jeda Video"),
            ),
            (
                l.t("F11 / Double-Click", "F11 / Klik Ganda"),
                l.t("Toggle Borderless Fullscreen", "Alihkan Layar Penuh"),
            ),
            ("Esc", l.t("Exit Fullscreen", "Keluar Layar Penuh")),
            (
                l.t("Left / Right", "Kiri / Kanan"),
                l.t("Jump Backward / Forward (±10s)", "Mundur / Maju (±10 dtk)"),
            ),
            (
                l.t("Up / Down / Scroll", "Atas / Bawah / Gulir"),
                l.t("Adjust Volume (±5%)", "Atur Volume (±5%)"),
            ),
            ("M", l.t("Mute / Unmute Audio", "Bisukan / Bunyikan Audio")),
            (
                "I",
                l.t("Toggle Stream Info HUD Overlay", "Tampilkan / Sembunyikan Info Aliran"),
            ),
            (
                "Ctrl + I",
                l.t("Open Codec & Media Information", "Buka Informasi Kodek & Media"),
            ),
            (
                "S",
                l.t("Save Current Frame Snapshot (PNG)", "Simpan Tangkapan Layar (PNG)"),
            ),
        ];

        let mut list = router_card(t).gap(px(4.0));
        for (k, desc) in shortcuts {
            list = list.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(kbd_badge(k, 128.0, t))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_main)
                            .child(desc.to_string()),
                    ),
            );
        }

        let card = self
            .modal_shell(378.0, t)
            .child(self.modal_header(
                "close_keys_x",
                VectorIcon::Keyboard,
                l.t("Keyboard & Mouse Shortcuts", "Pintasan Keyboard & Mouse"),
                l.t(
                    "Player navigation and control bindings",
                    "Navigasi dan tombol kontrol pemutar",
                ),
                l.t("HOTKEYS", "PINTASAN"),
                t.info,
                t,
                cx.listener(|this, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.show_shortcuts_modal = false;
                    cx.notify();
                }),
            ))
            .child(list)
            .child(self.modal_footer_close(
                "close_keys_btn",
                t,
                cx.listener(|this, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.show_shortcuts_modal = false;
                    cx.notify();
                }),
            ));

        self.modal_backdrop(
            "keys_backdrop",
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_shortcuts_modal = false;
                cx.notify();
            }),
            card,
        )
    }

    // 4. About CineRust Modal
    fn render_about_modal(&self, t: &RouterTheme, cx: &mut Context<Self>) -> Stateful<Div> {
        let l = self.language;
        let features = [
            (
                l.t(
                    "GPUI DirectX 11 GPU-Accelerated UI",
                    "Antarmuka GPU DirectX 11 Berbasis GPUI",
                ),
                l.t(
                    "Powered by Zed's GPUI Rust framework with DirectWrite typography, crisp GPU-cached SVG icons, and 60fps video frame presentation.",
                    "Didukung framework GPUI Rust dari Zed dengan tipografi DirectWrite, ikon SVG berakselerasi GPU, dan pemutaran video 60fps.",
                ),
                t.brand,
            ),
            (
                l.t(
                    "Hardware Video & FFmpeg Audio Bridge",
                    "Video Perangkat Keras & Jembatan Audio FFmpeg",
                ),
                l.t(
                    "Windows Media Foundation H.264/HEVC/AV1 decoding paired with live E-AC-3, AC-3, and DTS surround downmixing.",
                    "Dekode H.264/HEVC/AV1 Windows Media Foundation dipadukan downmix surround E-AC-3, AC-3, dan DTS secara langsung.",
                ),
                t.info,
            ),
            (
                l.t(
                    "Pure-Rust Container Track Prober",
                    "Pemeriksa Trek Kontainer Pure-Rust",
                ),
                l.t(
                    "Inspects Matroska/WebM EBML TrackEntries and ISO-BMFF/MP4/MOV atoms with per-track language and codec badges.",
                    "Memeriksa Matroska/WebM EBML TrackEntries dan atom ISO-BMFF/MP4/MOV beserta label bahasa dan kodek tiap trek.",
                ),
                t.success,
            ),
            (
                l.t(
                    "Embedded MKV Subtitle Extractor",
                    "Ekstraktor Subtitel MKV Tertanam",
                ),
                l.t(
                    "Extracts embedded UTF-8, ASS/SSA, and WebVTT subtitle tracks via Matroska Cues index or sequential cluster scan.",
                    "Mengekstrak trek subtitel UTF-8, ASS/SSA, dan WebVTT tertanam melalui indeks Matroska Cues atau pemindaian klaster.",
                ),
                t.warning,
            ),
        ];

        let mut card = self.modal_shell(392.0, t).child(self.modal_header(
            "close_about_x",
            VectorIcon::Play,
            l.t("CineRust Video Player", "Pemutar Video CineRust"),
            l.t(
                "Native Rust GPUI Windows Media & Surround Player",
                "Pemutar Media & Audio Surround Windows GPUI Rust",
            ),
            "v3.0 GPUI",
            t.brand,
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_about_modal = false;
                cx.notify();
            }),
        ));

        for (title, body, accent) in features {
            card = card.child(
                router_card(t)
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(icon_svg(VectorIcon::Sparkles, 11.0, accent))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(accent)
                                    .child(title.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .child(body.to_string()),
                    ),
            );
        }

        card = card.child(self.modal_footer_close(
            "close_about_btn",
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_about_modal = false;
                cx.notify();
            }),
        ));

        self.modal_backdrop(
            "about_backdrop",
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.show_about_modal = false;
                cx.notify();
            }),
            card,
        )
    }

    // 5. Continue Playback? Resume Modal
    fn render_resume_prompt_modal(
        &self,
        state: &PlayerSharedState,
        cast_snap: Option<&CastSnapshot>,
        t: &RouterTheme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let prompt = self.resume_prompt.clone().unwrap();
        let l = self.language;
        let saved_hms = format_hms(prompt.saved_pos_secs);
        let dur = state.telemetry.duration_secs;
        let pos_summary = if dur > 1.0 {
            format!(
                "{}: {} / {}",
                l.t("Last played at", "Terakhir diputar di"),
                saved_hms,
                format_hms(dur)
            )
        } else {
            format!(
                "{}: {}",
                l.t("Last played at", "Terakhir diputar di"),
                saved_hms
            )
        };

        let mut info_card = router_card(t)
            .gap(px(5.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_main)
                    .truncate()
                    .child(truncate_middle(&prompt.file_name, 46)),
            )
            .child(
                div()
                    .font_family(FONT_MONO)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_muted)
                    .child(pos_summary),
            );

        if dur > 1.0 {
            let frac = (prompt.saved_pos_secs / dur).clamp(0.0, 1.0) as f32;
            let bar_w = 324.0_f32;
            info_card = info_card.child(
                div()
                    .w_full()
                    .h(px(5.0))
                    .rounded(px(3.0))
                    .bg(t.surface_2)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(px((bar_w * frac).max(4.0)))
                            .rounded(px(3.0))
                            .bg(t.brand),
                    ),
            );
        }

        let cont_label = format!("{} ({saved_hms})", l.t("Continue", "Lanjutkan"));
        let brand_h = t.brand_hover;
        let surf_h = t.surface_hover;
        let cast_active_for_cont = cast_snap.cloned();

        let card = self
            .modal_shell(380.0, t)
            .child(self.modal_header(
                "close_resume_x",
                VectorIcon::Play,
                l.t("Continue Playback?", "Lanjutkan Pemutaran?"),
                l.t(
                    "Pick up right where you left off",
                    "Lanjutkan tepat dari posisi terakhir ditonton",
                ),
                &saved_hms,
                t.brand,
                t,
                cx.listener(|this, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.resume_prompt = None;
                    cx.notify();
                }),
            ))
            .child(info_card)
            .child(
                div()
                    .w_full()
                    .pt(px(4.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("resume_start_over_btn")
                            .h(px(26.0))
                            .px(px(12.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .bg(t.surface_2)
                            .border_1()
                            .border_color(t.border)
                            .hover(move |s| s.bg(surf_h))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .child(l.t("Start Over", "Mulai dari Awal").to_string())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.confirm_resume_restart();
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("resume_continue_btn")
                            .h(px(26.0))
                            .px(px(12.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .cursor_pointer()
                            .bg(t.brand)
                            .border_1()
                            .border_color(t.brand_hover)
                            .shadow(t.coral_glow_shadow())
                            .hover(move |s| s.bg(brand_h))
                            .child(icon_svg(VectorIcon::Play, 10.5, rgb(0xFFFFFF)))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(cont_label),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    this.confirm_resume_continue(cast_active_for_cont.as_ref());
                                    cx.notify();
                                }),
                            ),
                    ),
            );

        self.modal_backdrop(
            "resume_backdrop",
            t,
            cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                this.resume_prompt = None;
                cx.notify();
            }),
            card,
        )
    }
}

// ---------------------------------------------------------------------------
// GPU DirectWrite Transparent-Background Outlined Subtitle Renderer
// ---------------------------------------------------------------------------

fn paint_transparent_outlined_subtitle(
    bounds: Bounds<Pixels>,
    text: &str,
    bottom_padding: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return;
    }

    let stage_h = f32::from(bounds.size.height);
    let stage_w = f32::from(bounds.size.width);
    let font_size_f = if stage_h >= 760.0 { 25.0_f32 } else { 21.0_f32 };
    let font_size = px(font_size_f);
    let line_height_f = font_size_f * 1.28;
    let line_height = px(line_height_f);

    let font = gpui::font(FONT_UI).bold();

    let outline_col = Hsla::from(rgba(0x000000EE));
    let fg_col = Hsla::from(rgb(0xFFFCF2));
    let outline_offsets: [(f32, f32); 9] = [
        (-1.6, -1.6),
        (1.6, -1.6),
        (-1.6, 1.6),
        (1.6, 1.6),
        (-2.1, 0.0),
        (2.1, 0.0),
        (0.0, -2.1),
        (0.0, 2.1),
        (0.0, 3.2),
    ];

    let total_h = (lines.len() as f32) * line_height_f;
    let base_y = f32::from(bounds.origin.y) + stage_h - bottom_padding - total_h;
    let center_x = f32::from(bounds.origin.x) + stage_w * 0.5;
    let text_system = window.text_system().clone();

    for (idx, line_str) in lines.iter().enumerate() {
        let s: SharedString = (*line_str).to_string().into();
        let outline_runs = [TextRun {
            len: s.len(),
            font: font.clone(),
            color: outline_col,
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        let fg_runs = [TextRun {
            len: s.len(),
            font: font.clone(),
            color: fg_col,
            background_color: None,
            underline: None,
            strikethrough: None,
        }];

        let outline_shaped = text_system.shape_line(s.clone(), font_size, &outline_runs, None);
        let fg_shaped = text_system.shape_line(s, font_size, &fg_runs, None);
        let line_w = f32::from(fg_shaped.width);
        let x = center_x - line_w * 0.5;
        let y = base_y + (idx as f32) * line_height_f;

        for (dx, dy) in outline_offsets {
            let _ = outline_shaped.paint(point(px(x + dx), px(y + dy)), line_height, window, cx);
        }
        let _ = fg_shaped.paint(point(px(x), px(y)), line_height, window, cx);
    }
}

// ---------------------------------------------------------------------------
// Utility Helpers
// ---------------------------------------------------------------------------

fn compute_aspect_bounds(
    bounds: Bounds<Pixels>,
    native_dims: (u32, u32),
    mode: AspectRatioMode,
) -> Bounds<Pixels> {
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if bw <= 1.0 || bh <= 1.0 || mode == AspectRatioMode::Stretch {
        return bounds;
    }
    let target_aspect = match mode {
        AspectRatioMode::AutoFit => {
            if native_dims.1 > 0 {
                native_dims.0 as f32 / native_dims.1 as f32
            } else {
                16.0 / 9.0
            }
        }
        AspectRatioMode::Force16x9 => 16.0 / 9.0,
        AspectRatioMode::Force4x3 => 4.0 / 3.0,
        AspectRatioMode::Force21x9 => 21.0 / 9.0,
        AspectRatioMode::Stretch => bw / bh,
    };
    let avail_aspect = bw / bh;
    let (w, h) = if avail_aspect > target_aspect {
        (bh * target_aspect, bh)
    } else {
        (bw, bw / target_aspect)
    };
    let ox = f32::from(bounds.origin.x) + (bw - w) * 0.5;
    let oy = f32::from(bounds.origin.y) + (bh - h) * 0.5;
    Bounds::new(point(px(ox), px(oy)), Size::new(px(w), px(h)))
}

fn cast_protocol_color(protocol: CastProtocol, t: &RouterTheme) -> Rgba {
    match protocol {
        CastProtocol::DlnaUpnp => t.info,
        CastProtocol::GoogleCast => t.success,
        CastProtocol::AirPlay => t.warning,
    }
}

fn truncate_middle(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 6 {
        return text.to_string();
    }
    let keep_head = (max_chars - 1) * 2 / 3;
    let keep_tail = (max_chars - 1).saturating_sub(keep_head);
    let head: String = text.chars().take(keep_head).collect();
    let tail: String = text
        .chars()
        .skip(count.saturating_sub(keep_tail))
        .collect();
    format!("{head}…{tail}")
}

fn compact_video_name(raw: &str) -> &str {
    if raw.contains("H.264") {
        "H.264"
    } else if raw.contains("H.265") || raw.contains("HEVC") {
        "HEVC"
    } else if raw.contains("AV1") {
        "AV1"
    } else if raw.contains("VP9") {
        "VP9"
    } else if raw.contains("MJPEG") {
        "MJPEG"
    } else {
        raw.split(['(', '/']).next().unwrap_or(raw).trim()
    }
}

fn compact_audio_name(raw: &str) -> &str {
    if raw.contains("E-AC-3") {
        "E-AC-3"
    } else if raw.contains("AC-3") {
        "AC-3"
    } else if raw.contains("AAC") {
        "AAC"
    } else if raw.contains("Opus") {
        "Opus"
    } else if raw.contains("FLAC") {
        "FLAC"
    } else if raw.contains("DTS") {
        "DTS"
    } else if raw.contains("MP3") {
        "MP3"
    } else if raw.contains("PCM") {
        "PCM"
    } else {
        raw.split(['(', '[']).next().unwrap_or(raw).trim()
    }
}

fn pick_preferred_embedded_subtitle(
    tracks: &[StreamTrackInfo],
    lang: AppLanguage,
) -> Option<StreamTrackInfo> {
    let is_text = |t: &StreamTrackInfo| {
        let up = t.codec_id.to_ascii_uppercase();
        up.starts_with("S_TEXT") || up.is_empty() || up == "TX3G" || up == "WVTT"
    };
    if lang == AppLanguage::Indonesian {
        if let Some(id_track) = tracks.iter().find(|t| {
            is_text(t)
                && !t.is_forced
                && (t
                    .language
                    .as_deref()
                    .map(|l| {
                        let lc = l.to_ascii_lowercase();
                        lc == "id" || lc == "ind" || lc.starts_with("id-") || lc.contains("indon")
                    })
                    .unwrap_or(false)
                    || t.name
                        .as_deref()
                        .map(|n| n.to_ascii_lowercase().contains("indon"))
                        .unwrap_or(false))
        }) {
            return Some(id_track.clone());
        }
    }
    tracks
        .iter()
        .find(|t| is_text(t) && t.is_default && !t.is_forced)
        .or_else(|| tracks.iter().find(|t| is_text(t) && !t.is_forced))
        .or_else(|| tracks.iter().find(|t| is_text(t)))
        .cloned()
}

fn is_synthetic_sample(path: &Path) -> bool {
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    matches!(
        fname,
        "smpte_h264_aac_test.mp4" | "smpte_hd_test_av.avi" | "stereo_harmonic_sweep.wav"
    )
}

fn format_hms(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

// ---------------------------------------------------------------------------
// Native Windows DWM Titlebar Sync, PE App Icon & Z-Order Control
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win32_window {
    use crate::ui_theme::RouterTheme;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        LoadImageW, SendMessageW, SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG,
        ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, WM_SETICON,
    };

    fn resolve_hwnd<T: HasWindowHandle>(owner: &T) -> Option<HWND> {
        if let Ok(handle) = owner.window_handle() {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                return Some(HWND(win32.hwnd.get() as *mut core::ffi::c_void));
            }
        }
        None
    }

    pub fn apply_window_icon<T: HasWindowHandle>(owner: &T) {
        let Some(hwnd) = resolve_hwnd(owner) else {
            return;
        };
        unsafe {
            if let Ok(hmod) = GetModuleHandleW(None) {
                let res_id = PCWSTR(1usize as *const u16);
                if let Ok(big) = LoadImageW(
                    hmod,
                    res_id,
                    IMAGE_ICON,
                    48,
                    48,
                    LR_SHARED | LR_DEFAULTSIZE,
                ) {
                    let _ = SendMessageW(
                        hwnd,
                        WM_SETICON,
                        WPARAM(ICON_BIG as usize),
                        LPARAM(big.0 as isize),
                    );
                }
                if let Ok(small) = LoadImageW(hmod, res_id, IMAGE_ICON, 16, 16, LR_SHARED) {
                    let _ = SendMessageW(
                        hwnd,
                        WM_SETICON,
                        WPARAM(ICON_SMALL as usize),
                        LPARAM(small.0 as isize),
                    );
                }
            }
        }
    }

    pub fn apply_window_theme<T: HasWindowHandle>(owner: &T, t: &RouterTheme) {
        let Some(hwnd) = resolve_hwnd(owner) else {
            return;
        };
        let dark_val: i32 = if t.dark_mode { 1 } else { 0 };
        let caption_color: u32 = t.dwm_caption_colorref();
        let text_color: u32 = t.dwm_text_colorref();
        let border_color: u32 = t.dwm_border_colorref();
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_val as *const i32 as *const core::ffi::c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                &caption_color as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TEXT_COLOR,
                &text_color as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border_color as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOACTIVATE
                    | SWP_NOOWNERZORDER
                    | SWP_FRAMECHANGED,
            );
        }
    }

    pub fn apply_always_on_top<T: HasWindowHandle>(owner: &T, always_on_top: bool) {
        let Some(hwnd) = resolve_hwnd(owner) else {
            return;
        };
        let z_order = if always_on_top {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                z_order,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
    }
}
