use crate::cast_remux::{
    needs_cast_audio_remux, probe_keyframe_anchor_secs, stream_remuxed_fmp4_with_cancel,
};
use crate::mf_decoder::MediaStreamInfo;
use crate::subtitles::SubtitleTrack;
use native_tls::TlsConnector;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Public Cast Types & Controller Handle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastProtocol {
    DlnaUpnp,
    GoogleCast,
    AirPlay,
}

impl CastProtocol {
    pub fn badge(self) -> &'static str {
        match self {
            Self::DlnaUpnp => "DLNA",
            Self::GoogleCast => "CAST",
            Self::AirPlay => "AIRPLAY",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CastDevice {
    pub id: String,
    pub name: String,
    pub model: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub protocol: CastProtocol,
    pub av_transport_url: Option<String>,
    pub rendering_control_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CastPlaybackState {
    Idle,
    Connecting,
    Playing,
    Paused,
    Stopped,
    Error(String),
}

#[derive(Debug, Clone)]
pub struct CastSnapshot {
    pub scanning: bool,
    pub devices: Vec<CastDevice>,
    pub active_device: Option<CastDevice>,
    pub state: CastPlaybackState,
    pub lan_ip: Option<Ipv4Addr>,
    pub server_port: u16,
    pub stream_url: Option<String>,
    pub watch_page_url: Option<String>,
    pub position_secs: f64,
    pub position_updated_at: Option<Instant>,
    pub playback_speed: f64,
    pub duration_secs: f64,
    pub web_clients_served: u64,
    pub status_note: Option<String>,
    pub audio_transcoded: bool,
}

impl CastSnapshot {
    /// True when a hardware receiver (DLNA / Google Cast / AirPlay) session is active.
    pub fn is_active(&self) -> bool {
        self.active_device.is_some()
            && matches!(
                self.state,
                CastPlaybackState::Connecting
                    | CastPlaybackState::Playing
                    | CastPlaybackState::Paused
            )
    }

    /// Smoothly interpolated live position in seconds between remote status polls.
    pub fn live_position_secs(&self) -> f64 {
        let mut pos = self.position_secs.max(0.0);
        if self.state == CastPlaybackState::Playing {
            if let Some(t) = self.position_updated_at {
                pos += t.elapsed().as_secs_f64() * self.playback_speed.clamp(0.25, 2.5);
            }
        }
        if self.duration_secs > 0.1 {
            pos.min(self.duration_secs)
        } else {
            pos
        }
    }
}

#[derive(Debug, Clone)]
pub enum CastCommand {
    Play,
    Pause,
    Seek(f64),
    SetVolume(f32),
    Stop,
}

/// Control actions sent back from a connected `/watch` web receiver so the PC app stays aligned.
#[derive(Debug, Clone)]
pub enum WebControlEvent {
    Play,
    Pause,
    Seek(f64),
}

struct ServedMedia {
    token: String,
    file_path: Option<PathBuf>,
    file_name: String,
    title: String,
    mime_type: String,
    subtitle_track: Option<SubtitleTrack>,
    subtitle_vtt: Option<String>,
    sub_rev: u64,
    sub_delay_ms: i64,
    use_audio_remux: bool,
    audio_track_ordinal: Option<usize>,
    duration_secs: f64,
    live_playing: bool,
    live_pts: f64,
    live_speed: f64,
    live_updated_at: Instant,
    state_rev: u64,
}

impl Default for ServedMedia {
    fn default() -> Self {
        Self {
            token: "init".to_string(),
            file_path: None,
            file_name: String::new(),
            title: "CineRust Stream".to_string(),
            mime_type: "video/mp4".to_string(),
            subtitle_track: None,
            subtitle_vtt: None,
            sub_rev: 0,
            sub_delay_ms: 0,
            use_audio_remux: false,
            audio_track_ordinal: None,
            duration_secs: 0.0,
            live_playing: false,
            live_pts: 0.0,
            live_speed: 1.0,
            live_updated_at: Instant::now(),
            state_rev: 1,
        }
    }
}

struct CastShared {
    scanning: bool,
    devices: Vec<CastDevice>,
    active_device: Option<CastDevice>,
    state: CastPlaybackState,
    lan_ip: Option<Ipv4Addr>,
    stream_url: Option<String>,
    watch_page_url: Option<String>,
    position_secs: f64,
    position_updated_at: Option<Instant>,
    playback_speed: f64,
    duration_secs: f64,
    status_note: Option<String>,
    audio_transcoded: bool,
}

pub struct CastManager {
    server_port: u16,
    served: Arc<RwLock<ServedMedia>>,
    shared: Arc<RwLock<CastShared>>,
    web_clients_served: Arc<AtomicU64>,
    token_seq: AtomicU64,
    session_gen: Arc<AtomicU64>,
    remux_gen: Arc<AtomicU64>,
    active_session_tx: Option<Sender<CastCommand>>,
    active_session_stop: Option<Arc<AtomicBool>>,
    web_ctrl_rx: Mutex<Receiver<WebControlEvent>>,
    server_stop: Arc<AtomicBool>,
}

impl CastManager {
    pub fn new() -> Result<Self, String> {
        let served = Arc::new(RwLock::new(ServedMedia::default()));
        let web_clients_served = Arc::new(AtomicU64::new(0));
        let server_stop = Arc::new(AtomicBool::new(false));
        let remux_gen = Arc::new(AtomicU64::new(1));
        let (web_ctrl_tx, web_ctrl_rx) = mpsc::channel();
        let server_port = spawn_http_media_server(
            Arc::clone(&served),
            Arc::clone(&web_clients_served),
            web_ctrl_tx,
            Arc::clone(&server_stop),
            Arc::clone(&remux_gen),
        )?;

        let lan_ip = detect_local_lan_ip(None);
        let watch_url = lan_ip.map(|ip| format!("http://{ip}:{server_port}/watch"));

        let shared = Arc::new(RwLock::new(CastShared {
            scanning: false,
            devices: Vec::new(),
            active_device: None,
            state: CastPlaybackState::Idle,
            lan_ip,
            stream_url: None,
            watch_page_url: watch_url,
            position_secs: 0.0,
            position_updated_at: None,
            playback_speed: 1.0,
            duration_secs: 0.0,
            status_note: None,
            audio_transcoded: false,
        }));

        Ok(Self {
            server_port,
            served,
            shared,
            web_clients_served,
            token_seq: AtomicU64::new(1),
            session_gen: Arc::new(AtomicU64::new(1)),
            remux_gen,
            active_session_tx: None,
            active_session_stop: None,
            web_ctrl_rx: Mutex::new(web_ctrl_rx),
            server_stop,
        })
    }

    pub fn snapshot(&self) -> CastSnapshot {
        let s = self.shared.read().unwrap();
        CastSnapshot {
            scanning: s.scanning,
            devices: s.devices.clone(),
            active_device: s.active_device.clone(),
            state: s.state.clone(),
            lan_ip: s.lan_ip,
            server_port: self.server_port,
            stream_url: s.stream_url.clone(),
            watch_page_url: s.watch_page_url.clone(),
            position_secs: s.position_secs,
            position_updated_at: s.position_updated_at,
            playback_speed: s.playback_speed,
            duration_secs: s.duration_secs,
            web_clients_served: self.web_clients_served.load(Ordering::Relaxed),
            status_note: s.status_note.clone(),
            audio_transcoded: s.audio_transcoded,
        }
    }

    pub fn try_recv_web_control(&self) -> Option<WebControlEvent> {
        self.web_ctrl_rx.lock().ok()?.try_recv().ok()
    }

    /// Lightweight continuous sync keeping the LAN HTTP server & `/watch` web receiver
    /// strictly aligned with what is currently playing in CineRust (media, subtitles,
    /// subtitle delay, play/pause, speed, and live timestamp).
    #[allow(clippy::too_many_arguments)]
    pub fn sync_live_playback(
        &self,
        path: Option<&Path>,
        title: &str,
        duration_secs: f64,
        playing: bool,
        pts_secs: f64,
        speed: f64,
        subtitles: Option<&SubtitleTrack>,
        sub_version: u64,
        sub_delay_ms: i64,
        stream_info: Option<&MediaStreamInfo>,
    ) {
        let mut m = self.served.write().unwrap();

        let Some(p) = path else {
            if m.file_path.is_some() {
                m.file_path = None;
                m.file_name.clear();
                m.title = "No Media Loaded".to_string();
                m.subtitle_track = None;
                m.subtitle_vtt = None;
                m.use_audio_remux = false;
                m.audio_track_ordinal = None;
                m.live_playing = false;
                m.live_pts = 0.0;
                m.duration_secs = 0.0;
                m.live_updated_at = Instant::now();
                m.state_rev = m.state_rev.wrapping_add(1);
                drop(m);
                let mut s = self.shared.write().unwrap();
                s.stream_url = None;
                s.duration_secs = 0.0;
                s.audio_transcoded = false;
            }
            return;
        };

        let want_remux = stream_info
            .map(|info| needs_cast_audio_remux(info, p))
            .unwrap_or(false);
        let want_aud_ord = stream_info.and_then(|info| info.active_audio_track);

        let mut media_changed = false;
        if m.file_path.as_deref() != Some(p)
            || m.use_audio_remux != want_remux
            || m.audio_track_ordinal != want_aud_ord
        {
            let seq = self.token_seq.fetch_add(1, Ordering::Relaxed);
            m.token = format!("cr{seq}");
            m.file_path = Some(p.to_path_buf());
            m.file_name = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "video.mp4".to_string());
            m.title = title.to_string();
            m.mime_type = if want_remux {
                "video/mp4".to_string()
            } else {
                guess_mime_type(p).to_string()
            };
            m.use_audio_remux = want_remux;
            m.audio_track_ordinal = want_aud_ord;
            m.duration_secs = duration_secs;
            media_changed = true;
        } else if (m.duration_secs - duration_secs).abs() > 0.25 && duration_secs > 0.0 {
            m.duration_secs = duration_secs;
        }

        let sub_changed = media_changed
            || m.sub_rev != sub_version
            || m.sub_delay_ms != sub_delay_ms
            || (subtitles.is_some() != m.subtitle_vtt.is_some());
        if sub_changed {
            m.subtitle_track = subtitles.cloned();
            m.subtitle_vtt =
                subtitles.map(|tr| subtitle_track_to_webvtt_with_delay(tr, sub_delay_ms));
            m.sub_rev = sub_version;
            m.sub_delay_ms = sub_delay_ms;
        }

        let prev_expected = if m.live_playing {
            m.live_pts + m.live_updated_at.elapsed().as_secs_f64() * m.live_speed
        } else {
            m.live_pts
        };
        let clamped_pts = pts_secs.max(0.0);
        let clamped_speed = speed.clamp(0.25, 2.5);
        let jump_detected = (clamped_pts - prev_expected).abs() > 0.45;
        let state_flipped = media_changed
            || sub_changed
            || m.live_playing != playing
            || (m.live_speed - clamped_speed).abs() > 0.01
            || jump_detected;

        m.live_playing = playing;
        m.live_pts = clamped_pts;
        m.live_speed = clamped_speed;
        m.live_updated_at = Instant::now();
        if state_flipped {
            m.state_rev = m.state_rev.wrapping_add(1);
        }

        let token_clone = m.token.clone();
        let file_name_clone = m.file_name.clone();
        drop(m);

        if media_changed {
            let mut s = self.shared.write().unwrap();
            let lan_ip = s.lan_ip.or_else(|| {
                let ip = detect_local_lan_ip(None);
                s.lan_ip = ip;
                ip
            });
            if let Some(ip) = lan_ip {
                let encoded = url_encode_path_segment(&file_name_clone);
                let base = format!("http://{ip}:{}", self.server_port);
                s.stream_url = Some(if want_remux {
                    format!("{base}/remux/{token_clone}/stream.mp4")
                } else {
                    format!("{base}/media/{token_clone}/{encoded}")
                });
                s.watch_page_url = Some(format!("{base}/watch"));
            }
            if s.active_device.is_none() {
                s.duration_secs = duration_secs;
                s.audio_transcoded = want_remux;
            }
        }
    }

    /// Ensures the local HTTP server is serving the given media file & subtitles,
    /// returning `(stream_base_url, subtitle_base_url, watch_page_url, is_remuxed, actual_start_secs)`.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_media(
        &self,
        path: &Path,
        title: &str,
        duration_secs: f64,
        start_secs: f64,
        subtitles: Option<&SubtitleTrack>,
        sub_delay_ms: i64,
        stream_info: Option<&MediaStreamInfo>,
        target_ip: Option<Ipv4Addr>,
    ) -> Result<(String, Option<String>, String, bool, f64), String> {
        let cached_ip = self.shared.read().unwrap().lan_ip;
        let lan_ip = match target_ip {
            Some(target) => detect_local_lan_ip(Some(target)).or(cached_ip),
            None => cached_ip.or_else(|| detect_local_lan_ip(None)),
        }
        .ok_or_else(|| {
            "No active LAN IPv4 network found. Connect to Wi-Fi or Ethernet first.".to_string()
        })?;

        let want_remux = stream_info
            .map(|info| needs_cast_audio_remux(info, path))
            .unwrap_or(false);
        let want_aud_ord = stream_info.and_then(|info| info.active_audio_track);
        let actual_start = if want_remux && start_secs > 0.25 {
            probe_keyframe_anchor_secs(path, start_secs)
        } else {
            start_secs.max(0.0)
        };

        let seq = self.token_seq.fetch_add(1, Ordering::Relaxed);
        let token = format!("cr{seq}");
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "video.mp4".to_string());
        let mime_type = if want_remux {
            "video/mp4".to_string()
        } else {
            guess_mime_type(path).to_string()
        };
        let sub_vtt = subtitles.map(|tr| subtitle_track_to_webvtt_with_delay(tr, sub_delay_ms));
        let has_sub = sub_vtt.is_some();

        {
            let mut m = self.served.write().unwrap();
            m.token = token.clone();
            m.file_path = Some(path.to_path_buf());
            m.file_name = file_name.clone();
            m.title = title.to_string();
            m.mime_type = mime_type;
            m.subtitle_track = subtitles.cloned();
            m.subtitle_vtt = sub_vtt;
            m.sub_delay_ms = sub_delay_ms;
            m.use_audio_remux = want_remux;
            m.audio_track_ordinal = want_aud_ord;
            m.duration_secs = duration_secs;
            m.live_pts = actual_start;
            m.live_updated_at = Instant::now();
            m.state_rev = m.state_rev.wrapping_add(1);
        }

        let encoded_name = url_encode_path_segment(&file_name);
        let base = format!("http://{lan_ip}:{}", self.server_port);
        let stream_base_url = if want_remux {
            format!("{base}/remux/{token}/stream.mp4")
        } else {
            format!("{base}/media/{token}/{encoded_name}")
        };
        let sub_base_url = if has_sub {
            Some(format!("{base}/subtitles/{token}.vtt"))
        } else {
            None
        };
        let watch_url = format!("{base}/watch");

        {
            let mut s = self.shared.write().unwrap();
            s.lan_ip = Some(lan_ip);
            s.stream_url = Some(stream_base_url.clone());
            s.watch_page_url = Some(watch_url.clone());
            s.duration_secs = duration_secs;
            s.audio_transcoded = want_remux;
        }

        Ok((stream_base_url, sub_base_url, watch_url, want_remux, actual_start))
    }

    /// Launches a fast parallel multi-protocol LAN scan (SSDP DLNA + mDNS Google Cast & AirPlay),
    /// streaming discovered devices into `CastSnapshot.devices` immediately as they respond.
    pub fn start_scan(&self) {
        {
            let mut s = self.shared.write().unwrap();
            if s.scanning {
                return;
            }
            s.scanning = true;
            s.lan_ip = detect_local_lan_ip(None);
            if let Some(ip) = s.lan_ip {
                s.watch_page_url = Some(format!("http://{ip}:{}/watch", self.server_port));
            }
        }

        let shared = Arc::clone(&self.shared);
        thread::Builder::new()
            .name("cinerust-cast-scan".to_string())
            .spawn(move || {
                discover_lan_devices_incremental(Duration::from_millis(1500), Arc::clone(&shared));
                shared.write().unwrap().scanning = false;
            })
            .ok();
    }

    /// Probes a user-entered IPv4 address directly in parallel (useful when router blocks multicast).
    pub fn add_manual_ip(&self, ip_str: &str) -> Result<String, String> {
        let ip: Ipv4Addr = ip_str
            .trim()
            .parse()
            .map_err(|_| "Enter a valid LAN IPv4 address (e.g. 192.168.1.50)".to_string())?;

        {
            let mut s = self.shared.write().unwrap();
            s.status_note = Some(format!("Probing {ip} (Google Cast / DLNA / AirPlay)..."));
        }

        let shared = Arc::clone(&self.shared);
        thread::Builder::new()
            .name("cinerust-cast-manual".to_string())
            .spawn(move || {
                if let Some(dev) = probe_manual_device(ip) {
                    let found_name = dev.name.clone();
                    let found_proto = dev.protocol.badge();
                    upsert_device(&shared, dev);
                    shared.write().unwrap().status_note =
                        Some(format!("Found {found_name} ({found_proto})"));
                } else {
                    shared.write().unwrap().status_note = Some(format!(
                        "No Cast, DLNA, or AirPlay receiver responded at {ip}. Use the Web Link below for browser devices."
                    ));
                }
            })
            .ok();
        Ok(format!("Probing {ip} on LAN..."))
    }

    /// Starts casting the given local media file to a discovered `CastDevice`.
    #[allow(clippy::too_many_arguments)]
    pub fn cast_to_device(
        &mut self,
        device: CastDevice,
        media_path: &Path,
        title: &str,
        duration_secs: f64,
        start_secs: f64,
        subtitles: Option<&SubtitleTrack>,
        sub_delay_ms: i64,
        stream_info: Option<&MediaStreamInfo>,
    ) -> Result<(), String> {
        self.stop_casting();

        let (stream_base_url, sub_base_url, _watch_url, is_remuxed, actual_start_secs) = self
            .prepare_media(
                media_path,
                title,
                duration_secs,
                start_secs,
                subtitles,
                sub_delay_ms,
                stream_info,
                Some(device.ip),
            )?;
        let mime = if is_remuxed {
            "video/mp4".to_string()
        } else {
            guess_mime_type(media_path).to_string()
        };

        {
            let mut s = self.shared.write().unwrap();
            s.active_device = Some(device.clone());
            s.state = CastPlaybackState::Connecting;
            s.position_secs = actual_start_secs;
            s.position_updated_at = None;
            s.playback_speed = 1.0;
            s.duration_secs = duration_secs;
            s.audio_transcoded = is_remuxed;
        }

        let (tx, rx) = mpsc::channel::<CastCommand>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let shared = Arc::clone(&self.shared);
        let my_gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let session_gen = Arc::clone(&self.session_gen);
        let remux_gen = Arc::clone(&self.remux_gen);
        let title_owned = title.to_string();
        let media_path_owned = media_path.to_path_buf();

        let dlna_stream_url = if is_remuxed && actual_start_secs > 0.1 {
            format!("{stream_base_url}?t={actual_start_secs:.3}")
        } else {
            stream_base_url.clone()
        };
        let dlna_sub_url = sub_base_url.as_ref().map(|u| {
            if is_remuxed && actual_start_secs > 0.1 {
                format!("{u}?offset={actual_start_secs:.3}")
            } else {
                u.clone()
            }
        });

        thread::Builder::new()
            .name("cinerust-cast-session".to_string())
            .spawn(move || match device.protocol {
                CastProtocol::DlnaUpnp => run_dlna_session(
                    device,
                    dlna_stream_url,
                    dlna_sub_url,
                    mime,
                    title_owned,
                    duration_secs,
                    if is_remuxed { 0.0 } else { actual_start_secs },
                    rx,
                    stop_clone,
                    shared,
                    session_gen,
                    my_gen,
                ),
                CastProtocol::GoogleCast => run_google_cast_session(
                    device,
                    media_path_owned,
                    stream_base_url,
                    sub_base_url,
                    mime,
                    title_owned,
                    duration_secs,
                    actual_start_secs,
                    is_remuxed,
                    rx,
                    stop_clone,
                    shared,
                    session_gen,
                    my_gen,
                    remux_gen,
                ),
                CastProtocol::AirPlay => run_airplay_session(
                    device,
                    dlna_stream_url,
                    duration_secs,
                    if is_remuxed { 0.0 } else { actual_start_secs },
                    rx,
                    stop_clone,
                    shared,
                    session_gen,
                    my_gen,
                ),
            })
            .map_err(|e| format!("Failed to spawn cast session thread: {e}"))?;

        self.active_session_tx = Some(tx);
        self.active_session_stop = Some(stop_flag);
        Ok(())
    }

    pub fn send_command(&self, cmd: CastCommand) {
        if let Some(ref tx) = self.active_session_tx {
            let _ = tx.send(cmd);
        }
    }

    pub fn stop_casting(&mut self) {
        // Bump generations so retiring session & any paused remux HTTP worker exit cleanly
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        self.remux_gen.fetch_add(1, Ordering::SeqCst);
        // Send Stop command WITHOUT flipping stop_flag beforehand, so the worker cleanly
        // executes remote STOP + receiver app shutdown + CLOSE before closing the socket!
        if let Some(tx) = self.active_session_tx.take() {
            let _ = tx.send(CastCommand::Stop);
        }
        self.active_session_stop = None;
        let mut s = self.shared.write().unwrap();
        s.active_device = None;
        s.state = CastPlaybackState::Idle;
        s.position_updated_at = None;
    }
}

impl Drop for CastManager {
    fn drop(&mut self) {
        let had_session = self.active_session_tx.is_some();
        self.stop_casting();
        if had_session {
            // Brief grace window so the remote TV receives STOP + CLOSE before process exit
            thread::sleep(Duration::from_millis(180));
        }
        self.server_stop.store(true, Ordering::Relaxed);
        // Unblock the blocking TcpListener::accept() immediately on drop
        let _ = TcpStream::connect_timeout(
            &SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.server_port)),
            Duration::from_millis(50),
        );
    }
}

fn upsert_device(shared: &Arc<RwLock<CastShared>>, dev: CastDevice) {
    let mut s = shared.write().unwrap();
    if let Some(existing) = s
        .devices
        .iter_mut()
        .find(|d| d.id == dev.id || (d.ip == dev.ip && d.protocol == dev.protocol))
    {
        *existing = dev;
    } else {
        s.devices.push(dev);
    }
    s.devices
        .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
}

// ---------------------------------------------------------------------------
// Active LAN IPv4 Detection
// ---------------------------------------------------------------------------

pub fn detect_local_lan_ip(target: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
    let probe_targets: Vec<SocketAddrV4> = if let Some(t) = target {
        vec![SocketAddrV4::new(t, 80)]
    } else {
        vec![
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 1), 80),
            SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 80),
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 80),
        ]
    };

    for dest in probe_targets {
        if let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) {
            if sock.connect(dest).is_ok() {
                if let Ok(SocketAddr::V4(local)) = sock.local_addr() {
                    let ip = *local.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        return Some(ip);
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Fast HTTP/1.1 Keep-Alive Byte-Range Media, Live Sync & Web Receiver Server
// ---------------------------------------------------------------------------

const STREAM_BUF_BYTES: usize = 256 * 1024;
const MAX_HTTP_CHUNK_BYTES: usize = 64 * 1024;

/// Enables `TCP_NODELAY`, OS TCP Keep-Alive (15s idle, 3s probe interval on Windows so Wi-Fi APs
/// never silently drop idle/paused connections and half-open peers are detected cleanly), and
/// optional larger kernel send buffer for smooth Wi-Fi streaming.
fn configure_cast_tcp_socket(stream: &TcpStream, send_buf_bytes: Option<i32>) {
    let _ = stream.set_nodelay(true);

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;

        #[repr(C)]
        struct TcpKeepalive {
            onoff: u32,
            keepalivetime: u32,
            keepaliveinterval: u32,
        }

        const SOL_SOCKET: i32 = 0xFFFF;
        const SO_KEEPALIVE: i32 = 0x0008;
        const SO_SNDBUF: i32 = 0x1001;
        const SIO_KEEPALIVE_VALS: u32 = 0x9800_0004;

        #[link(name = "ws2_32")]
        extern "system" {
            fn setsockopt(
                s: usize,
                level: i32,
                optname: i32,
                optval: *const core::ffi::c_void,
                optlen: i32,
            ) -> i32;
            fn WSAIoctl(
                s: usize,
                dw_io_control_code: u32,
                lpv_in_buffer: *const core::ffi::c_void,
                cb_in_buffer: u32,
                lpv_out_buffer: *mut core::ffi::c_void,
                cb_out_buffer: u32,
                lpcb_bytes_returned: *mut u32,
                lp_overlapped: *mut core::ffi::c_void,
                lp_completion_routine: *mut core::ffi::c_void,
            ) -> i32;
        }

        let raw = stream.as_raw_socket() as usize;
        unsafe {
            let one: i32 = 1;
            let _ = setsockopt(
                raw,
                SOL_SOCKET,
                SO_KEEPALIVE,
                &one as *const i32 as *const core::ffi::c_void,
                std::mem::size_of::<i32>() as i32,
            );
            let ka = TcpKeepalive {
                onoff: 1,
                keepalivetime: 15_000,
                keepaliveinterval: 3_000,
            };
            let mut returned: u32 = 0;
            let _ = WSAIoctl(
                raw,
                SIO_KEEPALIVE_VALS,
                &ka as *const TcpKeepalive as *const core::ffi::c_void,
                std::mem::size_of::<TcpKeepalive>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if let Some(sz) = send_buf_bytes {
                let _ = setsockopt(
                    raw,
                    SOL_SOCKET,
                    SO_SNDBUF,
                    &sz as *const i32 as *const core::ffi::c_void,
                    std::mem::size_of::<i32>() as i32,
                );
            }
        }
    }

    #[cfg(not(windows))]
    {
        let _ = send_buf_bytes;
    }
}

fn spawn_http_media_server(
    served: Arc<RwLock<ServedMedia>>,
    clients_counter: Arc<AtomicU64>,
    web_ctrl_tx: Sender<WebControlEvent>,
    stop: Arc<AtomicBool>,
    remux_gen: Arc<AtomicU64>,
) -> Result<u16, String> {
    let listener = TcpListener::bind("0.0.0.0:0")
        .map_err(|e| format!("Failed to bind LAN Cast HTTP server: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();
    let peer_remux: Arc<Mutex<HashMap<IpAddr, Arc<AtomicBool>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    thread::Builder::new()
        .name("cinerust-cast-http".to_string())
        .spawn(move || {
            for incoming in listener.incoming() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(stream) = incoming {
                    let served_c = Arc::clone(&served);
                    let counter_c = Arc::clone(&clients_counter);
                    let ctrl_tx = web_ctrl_tx.clone();
                    let stop_c = Arc::clone(&stop);
                    let rgen_c = Arc::clone(&remux_gen);
                    let peer_remux_c = Arc::clone(&peer_remux);
                    thread::Builder::new()
                        .name("cinerust-http-conn".to_string())
                        .spawn(move || {
                            handle_http_connection(
                                stream,
                                served_c,
                                counter_c,
                                ctrl_tx,
                                stop_c,
                                rgen_c,
                                peer_remux_c,
                            );
                        })
                        .ok();
                }
            }
        })
        .map_err(|e| format!("Failed to start LAN Cast HTTP server thread: {e}"))?;

    Ok(port)
}

fn parse_query_f64(query: &str, key: &str) -> Option<f64> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return v.parse::<f64>().ok().filter(|x| x.is_finite());
            }
        }
    }
    None
}

/// Chunked HTTP/1.1 streaming writer with 64 KB Wi-Fi-friendly chunks, pause-safe backpressure,
/// and immediate cancellation on seek/stop/reconnect.
struct ChunkedTcpWriter<'a> {
    stream: &'a mut TcpStream,
    server_stop: &'a AtomicBool,
    peer_cancel: &'a AtomicBool,
    remux_gen: &'a AtomicU64,
    my_gen: u64,
}

impl<'a> ChunkedTcpWriter<'a> {
    fn is_canceled(&self) -> bool {
        self.server_stop.load(Ordering::Relaxed)
            || self.peer_cancel.load(Ordering::Relaxed)
            || self.remux_gen.load(Ordering::SeqCst) != self.my_gen
    }

    fn write_all_pause_safe(&mut self, mut data: &[u8]) -> std::io::Result<()> {
        while !data.is_empty() {
            if self.is_canceled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "remux canceled",
                ));
            }
            match self.stream.write(data) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "client closed",
                    ));
                }
                Ok(n) => data = &data[n..],
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::TimedOut
                        || e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::Interrupted =>
                {
                    // TV/browser paused playback and TCP receive window filled — stay alive!
                    // OS TCP Keep-Alive probes will return ConnectionReset/Aborted if peer dies.
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn finish(&mut self) {
        if !self.is_canceled() {
            let _ = self.write_all_pause_safe(b"0\r\n\r\n");
            let _ = self.stream.flush();
        }
    }
}

impl<'a> Write for ChunkedTcpWriter<'a> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // Emit crisp 64 KB HTTP chunks so Wi-Fi packets interleave smoothly with CastV2 TLS
        // heartbeats and cancellation responds immediately.
        for piece in buf.chunks(MAX_HTTP_CHUNK_BYTES) {
            let header = format!("{:X}\r\n", piece.len());
            self.write_all_pause_safe(header.as_bytes())?;
            self.write_all_pause_safe(piece)?;
            self.write_all_pause_safe(b"\r\n")?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

fn handle_http_connection(
    mut stream: TcpStream,
    served: Arc<RwLock<ServedMedia>>,
    clients_counter: Arc<AtomicU64>,
    web_ctrl_tx: Sender<WebControlEvent>,
    stop: Arc<AtomicBool>,
    remux_gen: Arc<AtomicU64>,
    peer_remux: Arc<Mutex<HashMap<IpAddr, Arc<AtomicBool>>>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(6)));
    configure_cast_tcp_socket(&stream, Some(256 * 1024));

    let mut reader = BufReader::with_capacity(16 * 1024, match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    // Reuse the open file handle & 256 KB buffer across Keep-Alive range requests
    let mut cached_file: Option<(String, File, u64)> = None;
    let mut io_buf: Vec<u8> = Vec::new();

    for _req_count in 0..256 {
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let mut req_line = String::new();
        match reader.read_line(&mut req_line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed_req = req_line.trim();
        if trimmed_req.is_empty() {
            continue;
        }

        let parts: Vec<&str> = trimmed_req.split_whitespace().collect();
        if parts.len() < 2 {
            break;
        }
        let method = parts[0].to_string();
        let (path_part, query_part) = match parts[1].split_once('?') {
            Some((p, q)) => (p, q),
            None => (parts[1], ""),
        };
        let raw_path = path_part.to_string();
        let query_str = query_part.to_string();
        let is_http_10 = parts.get(2).copied() == Some("HTTP/1.0");

        let mut range_header: Option<String> = None;
        let mut content_length: usize = 0;
        let mut client_wants_close = is_http_10;

        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':') {
                        let val = v.trim();
                        if k.eq_ignore_ascii_case("range") {
                            range_header = Some(val.to_string());
                        } else if k.eq_ignore_ascii_case("content-length") {
                            content_length = val.parse().unwrap_or(0);
                        } else if k.eq_ignore_ascii_case("connection") {
                            if val.eq_ignore_ascii_case("close") {
                                client_wants_close = true;
                            } else if val.eq_ignore_ascii_case("keep-alive") {
                                client_wants_close = false;
                            }
                        }
                    }
                }
            }
        }

        let mut body_bytes = Vec::new();
        if content_length > 0 && content_length <= 16 * 1024 {
            body_bytes.resize(content_length, 0);
            if reader.read_exact(&mut body_bytes).is_err() {
                break;
            }
        }

        let conn_hdr = if client_wants_close {
            "Connection: close"
        } else {
            "Connection: keep-alive\r\nKeep-Alive: timeout=15, max=256"
        };

        if method == "OPTIONS" {
            let resp = format!(
                "HTTP/1.1 204 No Content\r\n\
                 Access-Control-Allow-Origin: *\r\n\
                 Access-Control-Allow-Methods: GET, POST, HEAD, OPTIONS\r\n\
                 Access-Control-Allow-Headers: Range, Content-Type\r\n\
                 Content-Length: 0\r\n\
                 {conn_hdr}\r\n\r\n"
            );
            if stream.write_all(resp.as_bytes()).is_err() || client_wants_close {
                break;
            }
            continue;
        }

        if raw_path == "/api/state" {
            let json = {
                let m = served.read().unwrap();
                build_live_state_json(&m)
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: application/json; charset=utf-8\r\n\
                 Content-Length: {}\r\n\
                 Access-Control-Allow-Origin: *\r\n\
                 Cache-Control: no-store\r\n\
                 {conn_hdr}\r\n\r\n",
                json.len()
            );
            if stream.write_all(header.as_bytes()).is_err() {
                break;
            }
            if method != "HEAD" && stream.write_all(json.as_bytes()).is_err() {
                break;
            }
            if client_wants_close {
                break;
            }
            continue;
        }

        if raw_path == "/api/control" && method == "POST" {
            let mut ok = false;
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body_bytes) {
                match v.get("action").and_then(|x| x.as_str()).unwrap_or("") {
                    "play" => {
                        let _ = web_ctrl_tx.send(WebControlEvent::Play);
                        ok = true;
                    }
                    "pause" => {
                        let _ = web_ctrl_tx.send(WebControlEvent::Pause);
                        ok = true;
                    }
                    "seek" => {
                        if let Some(pts) = v.get("pts").and_then(|x| x.as_f64()) {
                            let _ = web_ctrl_tx.send(WebControlEvent::Seek(pts.max(0.0)));
                            ok = true;
                        }
                    }
                    _ => {}
                }
            }
            let rev = served.read().unwrap().state_rev;
            let resp_body = format!(r#"{{"ok":{ok},"rev":{rev}}}"#);
            let header = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: application/json; charset=utf-8\r\n\
                 Content-Length: {}\r\n\
                 Access-Control-Allow-Origin: *\r\n\
                 Cache-Control: no-store\r\n\
                 {conn_hdr}\r\n\r\n",
                resp_body.len()
            );
            if stream.write_all(header.as_bytes()).is_err()
                || stream.write_all(resp_body.as_bytes()).is_err()
                || client_wants_close
            {
                break;
            }
            continue;
        }

        if raw_path == "/favicon.ico" || raw_path == "/app-icon.png" {
            let (mime, bytes) = if raw_path == "/favicon.ico" {
                ("image/x-icon", crate::ui_theme::APP_ICON_ICO_BYTES)
            } else {
                ("image/png", crate::ui_theme::APP_ICON_PNG_BYTES)
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: {mime}\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: public, max-age=86400\r\n\
                 {conn_hdr}\r\n\r\n",
                bytes.len()
            );
            if stream.write_all(header.as_bytes()).is_err() {
                break;
            }
            if method != "HEAD" && stream.write_all(bytes).is_err() {
                break;
            }
            if client_wants_close {
                break;
            }
            continue;
        }

        if raw_path == "/" || raw_path == "/watch" {
            clients_counter.fetch_add(1, Ordering::Relaxed);
            let html = {
                let m = served.read().unwrap();
                build_web_receiver_html(&m)
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: text/html; charset=utf-8\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: no-store\r\n\
                 {conn_hdr}\r\n\r\n",
                html.len()
            );
            if stream.write_all(header.as_bytes()).is_err() {
                break;
            }
            if method != "HEAD" && stream.write_all(html.as_bytes()).is_err() {
                break;
            }
            if client_wants_close {
                break;
            }
            continue;
        }

        if raw_path.starts_with("/subtitles/") {
            let offset_secs = parse_query_f64(&query_str, "offset").unwrap_or(0.0);
            let vtt_opt = {
                let m = served.read().unwrap();
                if offset_secs.abs() > 0.05 {
                    m.subtitle_track
                        .as_ref()
                        .map(|tr| subtitle_track_to_webvtt_shifted(tr, m.sub_delay_ms, offset_secs))
                } else {
                    m.subtitle_vtt.clone()
                }
            };
            if let Some(vtt) = vtt_opt {
                let header = format!(
                    "HTTP/1.1 200 OK\r\n\
                     Content-Type: text/vtt; charset=utf-8\r\n\
                     Content-Length: {}\r\n\
                     Access-Control-Allow-Origin: *\r\n\
                     Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
                     Access-Control-Allow-Headers: Range, Content-Type\r\n\
                     Cache-Control: no-store\r\n\
                     {conn_hdr}\r\n\r\n",
                    vtt.len()
                );
                if stream.write_all(header.as_bytes()).is_err() {
                    break;
                }
                if method != "HEAD" && stream.write_all(vtt.as_bytes()).is_err() {
                    break;
                }
            } else {
                let resp = format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n{conn_hdr}\r\n\r\n"
                );
                if stream.write_all(resp.as_bytes()).is_err() {
                    break;
                }
            }
            if client_wants_close {
                break;
            }
            continue;
        }

        if raw_path.starts_with("/remux/") {
            let (file_path_opt, audio_ord) = {
                let m = served.read().unwrap();
                (m.file_path.clone(), m.audio_track_ordinal)
            };
            let Some(path) = file_path_opt else {
                let resp = format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n{conn_hdr}\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                break;
            };
            if method == "HEAD" {
                let resp = "HTTP/1.1 200 OK\r\n\
                    Content-Type: video/mp4\r\n\
                    Accept-Ranges: none\r\n\
                    Cache-Control: no-store\r\n\
                    Access-Control-Allow-Origin: *\r\n\
                    Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
                    Access-Control-Allow-Headers: Range, Content-Type\r\n\
                    transferMode.dlna.org: Streaming\r\n\
                    contentFeatures.dlna.org: DLNA.ORG_OP=00;DLNA.ORG_CI=1;DLNA.ORG_FLAGS=01700000000000000000000000000000\r\n\
                    Connection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
                break;
            }
            let start_t = parse_query_f64(&query_str, "t").unwrap_or(0.0).max(0.0);
            let header = "HTTP/1.1 200 OK\r\n\
                Content-Type: video/mp4\r\n\
                Transfer-Encoding: chunked\r\n\
                Accept-Ranges: none\r\n\
                Cache-Control: no-store\r\n\
                Access-Control-Allow-Origin: *\r\n\
                Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
                Access-Control-Allow-Headers: Range, Content-Type\r\n\
                transferMode.dlna.org: Streaming\r\n\
                contentFeatures.dlna.org: DLNA.ORG_OP=00;DLNA.ORG_CI=1;DLNA.ORG_FLAGS=01700000000000000000000000000000\r\n\
                Connection: close\r\n\r\n";
            if stream.write_all(header.as_bytes()).is_err() {
                break;
            }
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            let my_rgen = remux_gen.load(Ordering::SeqCst);
            let peer_ip = stream
                .peer_addr()
                .map(|a| a.ip())
                .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
            let my_cancel = Arc::new(AtomicBool::new(false));
            if let Ok(mut map) = peer_remux.lock() {
                if let Some(prev) = map.insert(peer_ip, Arc::clone(&my_cancel)) {
                    // Cancel any stale/zombie remux connection from the same Cast TV/client
                    prev.store(true, Ordering::Relaxed);
                }
            }
            let is_canceled = || {
                stop.load(Ordering::Relaxed)
                    || my_cancel.load(Ordering::Relaxed)
                    || remux_gen.load(Ordering::SeqCst) != my_rgen
            };
            let mut chunked = ChunkedTcpWriter {
                stream: &mut stream,
                server_stop: &stop,
                peer_cancel: &my_cancel,
                remux_gen: &remux_gen,
                my_gen: my_rgen,
            };
            let _ = stream_remuxed_fmp4_with_cancel(
                &path,
                start_t,
                audio_ord,
                None,
                &is_canceled,
                &mut chunked,
            );
            chunked.finish();
            if let Ok(mut map) = peer_remux.lock() {
                if map
                    .get(&peer_ip)
                    .map(|cur| Arc::ptr_eq(cur, &my_cancel))
                    .unwrap_or(false)
                {
                    map.remove(&peer_ip);
                }
            }
            break;
        }

        if raw_path.starts_with("/media/") {
            let (token, file_path_opt, mime) = {
                let m = served.read().unwrap();
                (m.token.clone(), m.file_path.clone(), m.mime_type.clone())
            };
            let Some(path) = file_path_opt else {
                let resp = format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n{conn_hdr}\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                if client_wants_close {
                    break;
                }
                continue;
            };

            let need_open = match cached_file {
                Some((ref tok, _, _)) => tok != &token,
                None => true,
            };
            if need_open {
                let Ok(file) = File::open(&path) else {
                    let resp = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n{conn_hdr}\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    break;
                };
                let Ok(meta) = file.metadata() else {
                    break;
                };
                cached_file = Some((token, file, meta.len()));
            }

            let Some((_, ref mut file, file_len)) = cached_file else {
                break;
            };
            if file_len == 0 {
                let resp = format!(
                    "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n{conn_hdr}\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
                if client_wants_close {
                    break;
                }
                continue;
            }

            let (status_line, start, end) = if let Some(ref rh) = range_header {
                match parse_http_range(rh, file_len) {
                    Some((s, e)) => ("HTTP/1.1 206 Partial Content", s, e),
                    None => {
                        let resp = format!(
                            "HTTP/1.1 416 Range Not Satisfiable\r\n\
                             Content-Range: bytes */{file_len}\r\n\
                             Content-Length: 0\r\n\
                             {conn_hdr}\r\n\r\n"
                        );
                        if stream.write_all(resp.as_bytes()).is_err() || client_wants_close {
                            break;
                        }
                        continue;
                    }
                }
            } else {
                ("HTTP/1.1 200 OK", 0, file_len - 1)
            };

            let content_len = end - start + 1;
            let mut header = format!(
                "{status_line}\r\n\
                 Content-Type: {mime}\r\n\
                 Content-Length: {content_len}\r\n\
                 Accept-Ranges: bytes\r\n\
                 Access-Control-Allow-Origin: *\r\n\
                 Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
                 Access-Control-Allow-Headers: Range, Content-Type\r\n\
                 Access-Control-Expose-Headers: Content-Range, Content-Length, Accept-Ranges\r\n\
                 transferMode.dlna.org: Streaming\r\n\
                 contentFeatures.dlna.org: DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\r\n"
            );
            if range_header.is_some() {
                header.push_str(&format!("Content-Range: bytes {start}-{end}/{file_len}\r\n"));
            }
            header.push_str(conn_hdr);
            header.push_str("\r\n\r\n");

            if stream.write_all(header.as_bytes()).is_err() {
                break;
            }
            if method == "HEAD" {
                if client_wants_close {
                    break;
                }
                continue;
            }

            if file.seek(SeekFrom::Start(start)).is_err() {
                break;
            }

            if io_buf.len() != STREAM_BUF_BYTES {
                io_buf.resize(STREAM_BUF_BYTES, 0);
            }

            let mut remaining = content_len;
            let mut write_failed = false;
            while remaining > 0 {
                if stop.load(Ordering::Relaxed) {
                    write_failed = true;
                    break;
                }
                let want = (remaining as usize).min(io_buf.len());
                match file.read(&mut io_buf[..want]) {
                    Ok(0) | Err(_) => {
                        write_failed = true;
                        break;
                    }
                    Ok(n) => {
                        if stream.write_all(&io_buf[..n]).is_err() {
                            write_failed = true;
                            break;
                        }
                        remaining -= n as u64;
                    }
                }
            }
            if write_failed || client_wants_close {
                break;
            }
            continue;
        }

        let resp = format!("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n{conn_hdr}\r\n\r\n");
        if stream.write_all(resp.as_bytes()).is_err() || client_wants_close {
            break;
        }
    }
}

pub fn parse_http_range(header: &str, file_len: u64) -> Option<(u64, u64)> {
    if file_len == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    let first_range = spec.split(',').next()?.trim();
    let (start_s, end_s) = first_range.split_once('-')?;

    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = file_len.saturating_sub(suffix);
        return Some((start, file_len - 1));
    }

    let start: u64 = start_s.parse().ok()?;
    if start >= file_len {
        return None;
    }
    let end = if end_s.is_empty() {
        file_len - 1
    } else {
        let parsed_end: u64 = end_s.parse().ok()?;
        parsed_end.min(file_len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn build_live_state_json(m: &ServedMedia) -> String {
    let has_media = m.file_path.is_some();
    let encoded_name = url_encode_path_segment(&m.file_name);
    let media_src = if has_media {
        Some(if m.use_audio_remux {
            format!("/remux/{}/stream.mp4", m.token)
        } else {
            format!("/media/{}/{}", m.token, encoded_name)
        })
    } else {
        None
    };
    let sub_src = if has_media && m.subtitle_vtt.is_some() {
        Some(format!("/subtitles/{}.vtt?v={}", m.token, m.sub_rev))
    } else {
        None
    };
    let age_ms = m.live_updated_at.elapsed().as_millis() as u64;
    serde_json::json!({
        "token": m.token,
        "hasMedia": has_media,
        "title": m.title,
        "mediaSrc": media_src,
        "isRemux": m.use_audio_remux,
        "subSrc": sub_src,
        "subRev": m.sub_rev,
        "playing": m.live_playing,
        "pts": m.live_pts,
        "speed": m.live_speed,
        "duration": m.duration_secs,
        "ageMs": age_ms,
        "rev": m.state_rev,
    })
    .to_string()
}

fn build_web_receiver_html(m: &ServedMedia) -> String {
    let title = html_escape(if m.file_path.is_some() {
        &m.title
    } else {
        "Waiting for CineRust..."
    });
    format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<link rel="icon" type="image/png" href="/app-icon.png">
<link rel="apple-touch-icon" href="/app-icon.png">
<title>{title} — CineRust Cast</title>
<style>
*{{box-sizing:border-box}}
body{{margin:0;background:#0e0e11;color:#f3f4f6;font-family:system-ui,-apple-system,Segoe UI,sans-serif;display:flex;flex-direction:column;min-height:100vh}}
header{{padding:10px 14px;background:#1e1e22;border-bottom:1px solid #32323a;display:flex;align-items:center;gap:10px;flex-wrap:wrap;font-size:13px;font-weight:600}}
.brand-icon{{width:22px;height:22px;display:block;flex-shrink:0}}
.badge{{background:rgba(229,106,74,.18);color:#E56A4A;border:1px solid rgba(229,106,74,.5);padding:2px 8px;border-radius:6px;font-size:11px;font-weight:700}}
.title{{flex:1;min-width:140px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}}
.pill{{font-size:11px;font-weight:700;padding:3px 9px;border-radius:6px;border:1px solid #32323a;background:#26262c;color:#c5c8d0;cursor:pointer}}
.pill.on{{background:rgba(34,197,94,.16);border-color:rgba(34,197,94,.55);color:#22c55e}}
.pill.warn{{background:rgba(245,158,11,.18);border-color:rgba(245,158,11,.55);color:#f59e0b}}
main{{flex:1;display:flex;align-items:center;justify-content:center;padding:10px;position:relative}}
video{{width:100%;max-width:1280px;max-height:86vh;background:#000;border-radius:10px;box-shadow:0 12px 36px rgba(0,0,0,.6)}}
video::cue{{background:transparent !important;background-color:transparent !important;color:#fffcf2;text-shadow:0 2px 4px #000,0 0 3px #000,1px 1px 0 #000,-1px -1px 0 #000;font-weight:700}}
.empty{{background:#1e1e22;border:1px solid #32323a;border-radius:12px;padding:24px 28px;max-width:420px;text-align:center;color:#9ca3af;font-size:13px;display:none}}
.unmute{{position:absolute;top:18px;left:50%;transform:translateX(-50%);background:#E56A4A;color:#fff;border:none;border-radius:999px;padding:7px 16px;font-size:12px;font-weight:700;cursor:pointer;box-shadow:0 6px 20px rgba(229,106,74,.45);display:none;z-index:10}}
</style>
</head>
<body>
<header>
  <img class="brand-icon" src="/app-icon.png" alt="CineRust">
  <span class="badge">CINERUST CAST</span>
  <span id="title" class="title">{title}</span>
  <button id="syncToggle" class="pill on" title="Keep playback locked to CineRust PC app">Auto-Sync: ON</button>
  <button id="syncNow" class="pill" title="Jump immediately to PC timestamp">Sync Now</button>
</header>
<main>
  <button id="unmuteBtn" class="unmute">Tap to Unmute Audio</button>
  <div id="empty" class="empty">Open a video in CineRust on your PC — playback will appear and sync automatically.</div>
  <video id="v" controls playsinline preload="auto"></video>
</main>
<script>
const v = document.getElementById('v');
const titleEl = document.getElementById('title');
const emptyEl = document.getElementById('empty');
const syncToggle = document.getElementById('syncToggle');
const syncNow = document.getElementById('syncNow');
const unmuteBtn = document.getElementById('unmuteBtn');

let autoSync = true;
let curToken = '';
let curSubKey = '';
let remuxBasePts = 0;
let applyingSync = false;
let suppressLocalUntil = 0;
let suppressRemoteUntil = 0;
let lastState = null;

function setApplying(ms) {{
  applyingSync = true;
  suppressLocalUntil = performance.now() + ms;
  setTimeout(() => {{ if (performance.now() >= suppressLocalUntil - 10) applyingSync = false; }}, ms);
}}

function sendControl(action, pts) {{
  if (!autoSync || applyingSync || performance.now() < suppressLocalUntil) return;
  suppressRemoteUntil = performance.now() + 750;
  fetch('/api/control', {{
    method: 'POST',
    headers: {{ 'Content-Type': 'application/json' }},
    body: JSON.stringify(pts !== undefined ? {{ action, pts }} : {{ action }})
  }}).catch(() => {{}});
}}

v.addEventListener('play', () => sendControl('play'));
v.addEventListener('pause', () => sendControl('pause'));
v.addEventListener('seeked', () => {{
  if (lastState && lastState.isRemux) return;
  sendControl('seek', v.currentTime);
}});

unmuteBtn.addEventListener('click', () => {{
  v.muted = false;
  v.play().catch(() => {{}});
  unmuteBtn.style.display = 'none';
}});

syncToggle.addEventListener('click', () => {{
  autoSync = !autoSync;
  syncToggle.textContent = autoSync ? 'Auto-Sync: ON' : 'Auto-Sync: OFF';
  syncToggle.className = autoSync ? 'pill on' : 'pill';
  if (autoSync && lastState) applyState(lastState, 0, true);
}});

syncNow.addEventListener('click', () => {{
  if (lastState) applyState(lastState, 0, true);
}});

function updateTrack(subSrc, subKey) {{
  if (subKey === curSubKey) return;
  curSubKey = subKey;
  v.querySelectorAll('track').forEach(t => t.remove());
  if (subSrc) {{
    const tr = document.createElement('track');
    tr.kind = 'subtitles';
    tr.label = 'Subtitles';
    tr.src = subSrc;
    tr.default = true;
    v.appendChild(tr);
    setTimeout(() => {{
      if (v.textTracks && v.textTracks.length > 0) v.textTracks[0].mode = 'showing';
    }}, 80);
  }}
}}

function tryAutoPlay() {{
  const p = v.play();
  if (p && p.catch) {{
    p.catch(() => {{
      v.muted = true;
      unmuteBtn.style.display = 'inline-block';
      v.play().catch(() => {{}});
    }});
  }}
}}

function loadRemuxAt(st, targetPts) {{
  remuxBasePts = Math.max(0, targetPts);
  setApplying(1800);
  v.src = st.mediaSrc + '?t=' + remuxBasePts.toFixed(2);
  const effSub = st.subSrc ? (st.subSrc + '&offset=' + remuxBasePts.toFixed(2)) : null;
  const subKey = (st.token || '') + ':' + (effSub || '') + ':' + (st.subRev || 0);
  updateTrack(effSub, subKey);
  const onMeta = () => {{
    setApplying(1000);
    v.playbackRate = st.speed || 1.0;
    if (st.playing) tryAutoPlay(); else v.pause();
  }};
  v.addEventListener('loadedmetadata', onMeta, {{ once: true }});
  v.load();
}}

function applyState(st, rttMs, forceJump) {{
  lastState = st;
  if (!st.hasMedia || !st.mediaSrc) {{
    v.style.display = 'none';
    emptyEl.style.display = 'block';
    titleEl.textContent = 'Waiting for CineRust...';
    if (curToken) {{
      curToken = '';
      remuxBasePts = 0;
      v.pause();
      v.removeAttribute('src');
      v.load();
    }}
    return;
  }}

  v.style.display = 'block';
  emptyEl.style.display = 'none';
  titleEl.textContent = st.title || 'CineRust Stream';
  document.title = (st.title || 'CineRust') + ' — CineRust Cast';

  const expectedPts = Math.max(0, st.playing
    ? st.pts + ((st.ageMs + rttMs * 0.5) / 1000.0) * (st.speed || 1.0)
    : st.pts);

  if (st.token !== curToken) {{
    curToken = st.token;
    if (st.isRemux) {{
      loadRemuxAt(st, expectedPts);
      return;
    }}
    remuxBasePts = 0;
    setApplying(1200);
    v.src = st.mediaSrc;
    const subKey = (st.token || '') + ':' + (st.subSrc || '') + ':' + (st.subRev || 0);
    updateTrack(st.subSrc, subKey);
    const onMeta = () => {{
      setApplying(900);
      if (expectedPts > 0.3 && (!isFinite(v.duration) || expectedPts < v.duration)) {{
        v.currentTime = expectedPts;
      }}
      v.playbackRate = st.speed || 1.0;
      if (st.playing) tryAutoPlay(); else v.pause();
    }};
    v.addEventListener('loadedmetadata', onMeta, {{ once: true }});
    v.load();
    return;
  }}

  if (st.isRemux) {{
    const effSub = st.subSrc ? (st.subSrc + '&offset=' + remuxBasePts.toFixed(2)) : null;
    const subKey = (st.token || '') + ':' + (effSub || '') + ':' + (st.subRev || 0);
    updateTrack(effSub, subKey);
  }} else {{
    const subKey = (st.token || '') + ':' + (st.subSrc || '') + ':' + (st.subRev || 0);
    updateTrack(st.subSrc, subKey);
  }}

  if (!autoSync && !forceJump) return;
  if (!forceJump && performance.now() < suppressRemoteUntil) return;
  if (v.readyState < 1) return;

  const baseSpeed = st.speed || 1.0;
  if (st.playing && v.paused) {{
    setApplying(600);
    tryAutoPlay();
  }} else if (!st.playing && !v.paused) {{
    setApplying(600);
    v.pause();
  }}

  const curMediaPts = (st.isRemux ? remuxBasePts : 0) + v.currentTime;
  const drift = expectedPts - curMediaPts;
  const absDrift = Math.abs(drift);
  if (st.isRemux) {{
    if (forceJump || absDrift > 3.5) {{
      loadRemuxAt(st, expectedPts);
      return;
    }}
    if (st.playing && absDrift > 0.25) {{
      v.playbackRate = drift > 0 ? baseSpeed * 1.05 : Math.max(0.25, baseSpeed * 0.95);
    }} else if (Math.abs(v.playbackRate - baseSpeed) > 0.005) {{
      v.playbackRate = baseSpeed;
    }}
    return;
  }}

  if (forceJump || absDrift > 0.70 || (!st.playing && absDrift > 0.15)) {{
    setApplying(700);
    if (!isFinite(v.duration) || expectedPts <= v.duration) {{
      v.currentTime = expectedPts;
    }}
    v.playbackRate = baseSpeed;
  }} else if (st.playing && absDrift > 0.18) {{
    v.playbackRate = drift > 0 ? baseSpeed * 1.06 : Math.max(0.25, baseSpeed * 0.94);
  }} else {{
    if (Math.abs(v.playbackRate - baseSpeed) > 0.005) v.playbackRate = baseSpeed;
  }}
}}

async function pollState() {{
  const t0 = performance.now();
  try {{
    const res = await fetch('/api/state', {{ cache: 'no-store' }});
    if (res.ok) {{
      const st = await res.json();
      const rtt = Math.min(400, performance.now() - t0);
      applyState(st, rtt, false);
    }}
  }} catch (_) {{}}
  setTimeout(pollState, 380);
}}

pollState();
</script>
</body>
</html>"#
    )
}

pub fn subtitle_track_to_webvtt(track: &SubtitleTrack) -> String {
    subtitle_track_to_webvtt_with_delay(track, 0)
}

pub fn subtitle_track_to_webvtt_with_delay(track: &SubtitleTrack, delay_ms: i64) -> String {
    subtitle_track_to_webvtt_shifted(track, delay_ms, 0.0)
}

pub fn subtitle_track_to_webvtt_shifted(
    track: &SubtitleTrack,
    delay_ms: i64,
    offset_secs: f64,
) -> String {
    let shift = delay_ms as f64 / 1000.0 - offset_secs;
    let mut out = String::from("WEBVTT\n\n");
    let mut cue_num = 1usize;
    for cue in &track.cues {
        let e = cue.end_secs + shift;
        if e <= 0.05 {
            continue;
        }
        let s = (cue.start_secs + shift).max(0.0);
        let e_clamped = e.max(s + 0.05);
        out.push_str(&format!("{cue_num}\n"));
        out.push_str(&format!(
            "{} --> {}\n",
            format_vtt_time(s),
            format_vtt_time(e_clamped)
        ));
        out.push_str(cue.text.trim());
        out.push_str("\n\n");
        cue_num += 1;
    }
    out
}

fn format_vtt_time(secs: f64) -> String {
    let total_ms = (secs.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    let s = total_s % 60;
    let m = (total_s / 60) % 60;
    let h = total_s / 3600;
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

pub fn guess_mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "wmv" => "video/x-ms-wmv",
        "ts" => "video/mp2t",
        "mpg" | "mpeg" => "video/mpeg",
        "flv" => "video/x-flv",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "aac" | "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        _ => "video/mp4",
    }
}

fn url_encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn html_escape(s: &str) -> String {
    xml_escape(s)
}

// ---------------------------------------------------------------------------
// Fast HTTP/1.1 Response Reader (Zero 3-Second Keep-Alive EOF Stalls!)
// ---------------------------------------------------------------------------

pub fn read_http_response<R: Read>(reader_in: R) -> Result<(String, String), String> {
    let mut reader = BufReader::new(reader_in);
    let mut status_line = String::new();
    let n = reader.read_line(&mut status_line).map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("Empty HTTP response".to_string());
    }
    let status = status_line.trim().to_string();

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    let val = v.trim();
                    if k.eq_ignore_ascii_case("content-length") {
                        content_length = val.parse::<usize>().ok();
                    } else if k.eq_ignore_ascii_case("transfer-encoding")
                        && val.to_ascii_lowercase().contains("chunked")
                    {
                        is_chunked = true;
                    }
                }
            }
        }
    }

    let body = if let Some(len) = content_length {
        let capped = len.min(2 * 1024 * 1024);
        let mut buf = vec![0u8; capped];
        let mut got = 0usize;
        while got < capped {
            match reader.read(&mut buf[got..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => got += k,
            }
        }
        String::from_utf8_lossy(&buf[..got]).into_owned()
    } else if is_chunked {
        let mut out = Vec::new();
        loop {
            let mut size_line = String::new();
            if reader.read_line(&mut size_line).unwrap_or(0) == 0 {
                break;
            }
            let hex_part = size_line.trim().split(';').next().unwrap_or("0").trim();
            let chunk_len = usize::from_str_radix(hex_part, 16).unwrap_or(0);
            if chunk_len == 0 {
                break;
            }
            let capped = chunk_len.min(1024 * 1024);
            let mut chunk = vec![0u8; capped];
            if reader.read_exact(&mut chunk).is_err() {
                break;
            }
            out.extend_from_slice(&chunk);
            let mut crlf = String::new();
            let _ = reader.read_line(&mut crlf);
        }
        String::from_utf8_lossy(&out).into_owned()
    } else {
        let mut raw = Vec::new();
        let _ = reader.read_to_end(&mut raw);
        String::from_utf8_lossy(&raw).into_owned()
    };

    Ok((status, body))
}

// ---------------------------------------------------------------------------
// Fast Parallel & Incremental LAN Discovery (SSDP DLNA + mDNS Cast & AirPlay)
// ---------------------------------------------------------------------------

fn discover_lan_devices_incremental(timeout: Duration, shared: Arc<RwLock<CastShared>>) {
    let s1 = Arc::clone(&shared);
    let s2 = Arc::clone(&shared);
    let h_ssdp = thread::spawn(move || discover_ssdp_dlna_incremental(timeout, s1));
    let h_mdns = thread::spawn(move || discover_mdns_incremental(timeout, s2));
    let _ = h_ssdp.join();
    let _ = h_mdns.join();
}

fn discover_ssdp_dlna_incremental(timeout: Duration, shared: Arc<RwLock<CastShared>>) {
    let bind_ip = detect_local_lan_ip(None).unwrap_or(Ipv4Addr::UNSPECIFIED);
    let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(bind_ip, 0)) else {
        return;
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));

    let multicast_addr = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
    let search_targets = [
        "urn:schemas-upnp-org:device:MediaRenderer:1",
        "urn:schemas-upnp-org:service:AVTransport:1",
    ];
    let send_burst = |sock: &UdpSocket| {
        for st in search_targets {
            let req = format!(
                "M-SEARCH * HTTP/1.1\r\n\
                 HOST: 239.255.255.250:1900\r\n\
                 MAN: \"ssdp:discover\"\r\n\
                 MX: 1\r\n\
                 ST: {st}\r\n\r\n"
            );
            let _ = sock.send_to(req.as_bytes(), multicast_addr);
        }
    };
    send_burst(&sock);

    let started = Instant::now();
    let deadline = started + timeout;
    let mut second_burst_sent = false;
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut fetch_handles = Vec::new();
    let mut buf = [0u8; 4096];

    while Instant::now() < deadline {
        if !second_burst_sent && started.elapsed() >= Duration::from_millis(320) {
            send_burst(&sock);
            second_burst_sent = true;
        }
        if let Ok((n, peer)) = sock.recv_from(&mut buf) {
            if let IpAddr::V4(ip) = peer.ip() {
                if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                    let mut loc: Option<String> = None;
                    for line in text.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("location") {
                                loc = Some(v.trim().to_string());
                            }
                        }
                    }
                    if let Some(url) = loc {
                        if seen_urls.insert(url.clone()) {
                            let sh = Arc::clone(&shared);
                            fetch_handles.push(thread::spawn(move || {
                                if let Ok(xml) = http_get_text(&url, Duration::from_millis(900)) {
                                    if let Some(dev) = parse_upnp_device_xml(&url, ip, &xml) {
                                        upsert_device(&sh, dev);
                                    }
                                }
                            }));
                        }
                    }
                }
            }
        }
    }

    for h in fetch_handles {
        let _ = h.join();
    }
}

pub fn parse_upnp_device_xml(
    location_url: &str,
    peer_ip: Ipv4Addr,
    xml: &str,
) -> Option<CastDevice> {
    let av_control_rel = extract_upnp_service_control_url(xml, "AVTransport")?;
    let rc_control_rel = extract_upnp_service_control_url(xml, "RenderingControl");

    let url_base = extract_xml_tag(xml, "URLBase").unwrap_or_else(|| location_url.to_string());
    let av_url = resolve_http_url(&url_base, &av_control_rel)?;
    let rc_url = rc_control_rel.and_then(|rel| resolve_http_url(&url_base, &rel));

    let name = extract_xml_tag(xml, "friendlyName")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("DLNA Renderer ({peer_ip})"));
    let mfg = extract_xml_tag(xml, "manufacturer").unwrap_or_default();
    let mdl = extract_xml_tag(xml, "modelName").unwrap_or_default();
    let model = match (mfg.is_empty(), mdl.is_empty()) {
        (false, false) => format!("{mfg} {mdl}"),
        (false, true) => mfg,
        (true, false) => mdl,
        (true, true) => "UPnP MediaRenderer".to_string(),
    };
    let port = parse_http_url(&av_url).map(|(_, p, _)| p).unwrap_or(80);
    let udn = extract_xml_tag(xml, "UDN").unwrap_or_else(|| format!("{peer_ip}:{port}"));

    Some(CastDevice {
        id: format!("dlna:{udn}"),
        name,
        model,
        ip: peer_ip,
        port,
        protocol: CastProtocol::DlnaUpnp,
        av_transport_url: Some(av_url),
        rendering_control_url: rc_url,
    })
}

fn extract_upnp_service_control_url(xml: &str, service_keyword: &str) -> Option<String> {
    let mut rest = xml;
    while let Some(start) = rest.find("<service>") {
        rest = &rest[start + 9..];
        let Some(end) = rest.find("</service>") else {
            break;
        };
        let block = &rest[..end];
        if let Some(stype) = extract_xml_tag(block, "serviceType") {
            if stype.contains(service_keyword) {
                if let Some(ctrl) = extract_xml_tag(block, "controlURL") {
                    return Some(ctrl);
                }
            }
        }
        rest = &rest[end + 10..];
    }
    None
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    if let Some(s) = xml.find(&open) {
        let after = &xml[s + open.len()..];
        if let Some(e) = after.find(&close) {
            return Some(after[..e].trim().to_string());
        }
    }
    None
}

fn parse_http_url(url: &str) -> Option<(String, u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().ok()?),
        None => (host_port.to_string(), 80),
    };
    Some((host, port, path.to_string()))
}

fn resolve_http_url(base: &str, rel: &str) -> Option<String> {
    let rel_t = rel.trim();
    if rel_t.starts_with("http://") {
        return Some(rel_t.to_string());
    }
    let (host, port, base_path) = parse_http_url(base)?;
    if rel_t.starts_with('/') {
        Some(format!("http://{host}:{port}{rel_t}"))
    } else {
        let dir = match base_path.rfind('/') {
            Some(i) => &base_path[..=i],
            None => "/",
        };
        Some(format!("http://{host}:{port}{dir}{rel_t}"))
    }
}

fn http_get_text(url: &str, timeout: Duration) -> Result<String, String> {
    let (host, port, path) = parse_http_url(url).ok_or_else(|| "Invalid URL".to_string())?;
    let addr = format!("{host}:{port}");
    let sock_addr: SocketAddr = addr
        .parse()
        .or_else(|_| {
            std::net::ToSocketAddrs::to_socket_addrs(&addr)
                .ok()
                .and_then(|mut it| it.next())
                .ok_or(())
        })
        .map_err(|_| format!("Cannot resolve {addr}"))?;

    let mut stream =
        TcpStream::connect_timeout(&sock_addr, timeout).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let _ = stream.set_nodelay(true);

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\nUser-Agent: CineRust/1.0\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let (_status, body) = read_http_response(stream)?;
    Ok(body)
}

// ---------------------------------------------------------------------------
// mDNS / DNS-SD Discovery for Google Cast & AirPlay (224.0.0.251:5353)
// ---------------------------------------------------------------------------

fn discover_mdns_incremental(timeout: Duration, shared: Arc<RwLock<CastShared>>) {
    let bind_ip = detect_local_lan_ip(None).unwrap_or(Ipv4Addr::UNSPECIFIED);
    let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(bind_ip, 0)) else {
        return;
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));

    let mdns_dest = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    let send_queries = |sock: &UdpSocket| {
        for service in ["_googlecast._tcp.local", "_airplay._tcp.local"] {
            let query = build_mdns_ptr_query(service);
            let _ = sock.send_to(&query, mdns_dest);
        }
    };
    send_queries(&sock);

    let started = Instant::now();
    let deadline = started + timeout;
    let mut second_sent = false;
    let mut buf = [0u8; 4096];

    while Instant::now() < deadline {
        if !second_sent && started.elapsed() >= Duration::from_millis(320) {
            send_queries(&sock);
            second_sent = true;
        }
        if let Ok((n, peer)) = sock.recv_from(&mut buf) {
            let peer_v4 = match peer.ip() {
                IpAddr::V4(ip) => Some(ip),
                _ => None,
            };
            for dev in parse_mdns_response(&buf[..n], peer_v4) {
                upsert_device(&shared, dev);
            }
        }
    }
}

fn build_mdns_ptr_query(service: &str) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in service.split('.') {
        pkt.push(label.len() as u8);
        pkt.extend_from_slice(label.as_bytes());
    }
    pkt.push(0);
    // QTYPE = PTR (12), QCLASS = IN (1) with QU bit (0x8001) for unicast reply
    pkt.extend_from_slice(&[0x00, 0x0C, 0x80, 0x01]);
    pkt
}

pub fn parse_mdns_response(pkt: &[u8], fallback_ip: Option<Ipv4Addr>) -> Vec<CastDevice> {
    if pkt.len() < 12 {
        return Vec::new();
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let nscount = u16::from_be_bytes([pkt[8], pkt[9]]) as usize;
    let arcount = u16::from_be_bytes([pkt[10], pkt[11]]) as usize;

    let mut pos = 12usize;
    for _ in 0..qdcount {
        let Some(next) = skip_dns_name(pkt, pos) else {
            return Vec::new();
        };
        pos = next + 4;
        if pos > pkt.len() {
            return Vec::new();
        }
    }

    let mut srv_map: HashMap<String, (u16, String)> = HashMap::new();
    let mut txt_map: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut a_map: HashMap<String, Ipv4Addr> = HashMap::new();
    let mut ptr_services: Vec<(String, String)> = Vec::new();

    let total_rr = ancount + nscount + arcount;
    for _ in 0..total_rr {
        let Some((name, after_name)) = read_dns_name(pkt, pos) else {
            break;
        };
        if after_name + 10 > pkt.len() {
            break;
        }
        let rtype = u16::from_be_bytes([pkt[after_name], pkt[after_name + 1]]);
        let rdlen = u16::from_be_bytes([pkt[after_name + 8], pkt[after_name + 9]]) as usize;
        let rdata_start = after_name + 10;
        let rdata_end = rdata_start + rdlen;
        if rdata_end > pkt.len() {
            break;
        }

        let name_lc = name.to_ascii_lowercase();
        match rtype {
            12 => {
                if let Some((target, _)) = read_dns_name(pkt, rdata_start) {
                    ptr_services.push((name_lc, target));
                }
            }
            33 => {
                if rdlen >= 6 {
                    let port = u16::from_be_bytes([pkt[rdata_start + 4], pkt[rdata_start + 5]]);
                    if let Some((target, _)) = read_dns_name(pkt, rdata_start + 6) {
                        srv_map.insert(name_lc, (port, target.to_ascii_lowercase()));
                    }
                }
            }
            16 => {
                let mut kv = HashMap::new();
                let mut tpos = rdata_start;
                while tpos < rdata_end {
                    let l = pkt[tpos] as usize;
                    tpos += 1;
                    if tpos + l > rdata_end {
                        break;
                    }
                    if let Ok(s) = std::str::from_utf8(&pkt[tpos..tpos + l]) {
                        if let Some((k, v)) = s.split_once('=') {
                            kv.insert(k.to_ascii_lowercase(), v.to_string());
                        }
                    }
                    tpos += l;
                }
                txt_map.insert(name_lc, kv);
            }
            1 => {
                if rdlen == 4 {
                    let ip = Ipv4Addr::new(
                        pkt[rdata_start],
                        pkt[rdata_start + 1],
                        pkt[rdata_start + 2],
                        pkt[rdata_start + 3],
                    );
                    a_map.insert(name_lc, ip);
                }
            }
            _ => {}
        }

        pos = rdata_end;
    }

    let mut out = Vec::new();
    let mut instances: Vec<(CastProtocol, String)> = Vec::new();
    for (svc, inst) in ptr_services {
        if svc.contains("_googlecast._tcp") {
            instances.push((CastProtocol::GoogleCast, inst));
        } else if svc.contains("_airplay._tcp") {
            instances.push((CastProtocol::AirPlay, inst));
        }
    }
    for key in srv_map.keys() {
        if key.contains("_googlecast._tcp")
            && !instances.iter().any(|(_, i)| i.eq_ignore_ascii_case(key))
        {
            instances.push((CastProtocol::GoogleCast, key.clone()));
        } else if key.contains("_airplay._tcp")
            && !instances.iter().any(|(_, i)| i.eq_ignore_ascii_case(key))
        {
            instances.push((CastProtocol::AirPlay, key.clone()));
        }
    }

    for (proto, inst) in instances {
        let inst_lc = inst.to_ascii_lowercase();
        let (port, host) = match srv_map.get(&inst_lc) {
            Some((p, h)) => (*p, Some(h.clone())),
            None => (
                if proto == CastProtocol::GoogleCast {
                    8009
                } else {
                    7000
                },
                None,
            ),
        };
        let ip = host
            .as_ref()
            .and_then(|h| a_map.get(h).copied())
            .or(fallback_ip);
        let Some(ip) = ip else {
            continue;
        };
        let txt = txt_map.get(&inst_lc);
        let friendly = txt
            .and_then(|m| m.get("fn").cloned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                inst.split('.')
                    .next()
                    .unwrap_or("Cast Device")
                    .to_string()
            });
        let model = txt
            .and_then(|m| m.get("md").or_else(|| m.get("model")).cloned())
            .unwrap_or_else(|| match proto {
                CastProtocol::GoogleCast => "Google Cast / Android TV".to_string(),
                CastProtocol::AirPlay => "AirPlay Receiver".to_string(),
                CastProtocol::DlnaUpnp => "DLNA Renderer".to_string(),
            });

        out.push(CastDevice {
            id: format!("{}:{ip}:{port}", proto.badge().to_ascii_lowercase()),
            name: friendly,
            model,
            ip,
            port,
            protocol: proto,
            av_transport_url: None,
            rendering_control_url: None,
        });
    }
    out
}

fn skip_dns_name(pkt: &[u8], start: usize) -> Option<usize> {
    read_dns_name(pkt, start).map(|(_, next)| next)
}

fn read_dns_name(pkt: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut pos = start;
    let mut end_pos = None;
    let mut jumps = 0usize;

    loop {
        if pos >= pkt.len() || jumps > 16 {
            return None;
        }
        let len = pkt[pos];
        if len == 0 {
            if end_pos.is_none() {
                end_pos = Some(pos + 1);
            }
            break;
        }
        if (len & 0xC0) == 0xC0 {
            if pos + 1 >= pkt.len() {
                return None;
            }
            if end_pos.is_none() {
                end_pos = Some(pos + 2);
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (pkt[pos + 1] as usize);
            pos = ptr;
            jumps += 1;
            continue;
        }
        let l = len as usize;
        pos += 1;
        if pos + l > pkt.len() {
            return None;
        }
        labels.push(String::from_utf8_lossy(&pkt[pos..pos + l]).into_owned());
        pos += l;
    }

    Some((labels.join("."), end_pos.unwrap_or(pos)))
}

/// Probes Google Cast, AirPlay, and common DLNA XML endpoints IN PARALLEL (~700ms max).
fn probe_manual_device(ip: Ipv4Addr) -> Option<CastDevice> {
    let timeout = Duration::from_millis(700);
    let result: Mutex<Option<CastDevice>> = Mutex::new(None);
    let result_ref = &result;

    thread::scope(|scope| {
        scope.spawn(move || {
            if TcpStream::connect_timeout(&SocketAddr::V4(SocketAddrV4::new(ip, 8009)), timeout)
                .is_ok()
            {
                let mut g = result_ref.lock().unwrap();
                if g.is_none() {
                    *g = Some(CastDevice {
                        id: format!("manual:cast:{ip}:8009"),
                        name: format!("Cast Device ({ip})"),
                        model: "Google Cast (Manual IP)".to_string(),
                        ip,
                        port: 8009,
                        protocol: CastProtocol::GoogleCast,
                        av_transport_url: None,
                        rendering_control_url: None,
                    });
                }
            }
        });

        scope.spawn(move || {
            if TcpStream::connect_timeout(&SocketAddr::V4(SocketAddrV4::new(ip, 7000)), timeout)
                .is_ok()
            {
                let mut g = result_ref.lock().unwrap();
                if g.is_none() {
                    *g = Some(CastDevice {
                        id: format!("manual:airplay:{ip}:7000"),
                        name: format!("AirPlay Device ({ip})"),
                        model: "AirPlay (Manual IP)".to_string(),
                        ip,
                        port: 7000,
                        protocol: CastProtocol::AirPlay,
                        av_transport_url: None,
                        rendering_control_url: None,
                    });
                }
            }
        });

        for (port, path) in [
            (9197u16, "/dmr"),
            (7676, "/smp_7_"),
            (52235, "/dmr/SamsungMRDesc.xml"),
            (49152, "/description.xml"),
            (1400, "/xml/device_description.xml"),
        ] {
            scope.spawn(move || {
                let url = format!("http://{ip}:{port}{path}");
                if let Ok(xml) = http_get_text(&url, timeout) {
                    if let Some(mut dev) = parse_upnp_device_xml(&url, ip, &xml) {
                        dev.id = format!("manual:dlna:{ip}:{port}");
                        let mut g = result_ref.lock().unwrap();
                        if g.is_none() {
                            *g = Some(dev);
                        }
                    }
                }
            });
        }
    });

    result.into_inner().unwrap()
}

// ---------------------------------------------------------------------------
// DLNA / UPnP SOAP AVTransport Session Worker (Fast + Accurate Seek Sync)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn run_dlna_session(
    device: CastDevice,
    stream_url: String,
    sub_url: Option<String>,
    mime: String,
    title: String,
    duration_secs: f64,
    start_secs: f64,
    rx: Receiver<CastCommand>,
    stop_flag: Arc<AtomicBool>,
    shared: Arc<RwLock<CastShared>>,
    session_gen: Arc<AtomicU64>,
    my_gen: u64,
) {
    let Some(ref av_url) = device.av_transport_url else {
        set_cast_state_if_current(
            &shared,
            &session_gen,
            my_gen,
            CastPlaybackState::Error("Missing DLNA AVTransport URL".into()),
        );
        return;
    };

    let dur_hms = format_soap_hms(duration_secs);
    let sub_tag = sub_url
        .as_deref()
        .map(|u| {
            format!(
                "<sec:CaptionInfoEx sec:type=\"vtt\">{}</sec:CaptionInfoEx>",
                xml_escape(u)
            )
        })
        .unwrap_or_default();
    let didl = format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
         xmlns:sec=\"http://www.sec.co.kr/\">\
         <item id=\"0\" parentID=\"-1\" restricted=\"1\">\
         <dc:title>{}</dc:title>\
         <upnp:class>object.item.videoItem</upnp:class>\
         <res protocolInfo=\"http-get:*:{}:DLNA.ORG_OP=01;DLNA.ORG_CI=0\" duration=\"{}\">{}</res>\
         {sub_tag}\
         </item></DIDL-Lite>",
        xml_escape(&title),
        xml_escape(&mime),
        dur_hms,
        xml_escape(&stream_url)
    );

    let set_uri_body = format!(
        "<u:SetAVTransportURI xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
         <InstanceID>0</InstanceID>\
         <CurrentURI>{}</CurrentURI>\
         <CurrentURIMetaData>{}</CurrentURIMetaData>\
         </u:SetAVTransportURI>",
        xml_escape(&stream_url),
        xml_escape(&didl)
    );

    if let Err(e) = send_soap_action(
        av_url,
        "urn:schemas-upnp-org:service:AVTransport:1#SetAVTransportURI",
        &set_uri_body,
    ) {
        set_cast_state_if_current(
            &shared,
            &session_gen,
            my_gen,
            CastPlaybackState::Error(format!("DLNA SetURI failed: {e}")),
        );
        return;
    }

    let play_body = "<u:Play xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
        <InstanceID>0</InstanceID><Speed>1</Speed></u:Play>";
    if let Err(e) = send_soap_action(
        av_url,
        "urn:schemas-upnp-org:service:AVTransport:1#Play",
        play_body,
    ) {
        set_cast_state_if_current(
            &shared,
            &session_gen,
            my_gen,
            CastPlaybackState::Error(format!("DLNA Play failed: {e}")),
        );
        return;
    }

    // Wait until TV finishes TRANSITIONING -> PLAYING before issuing initial Seek
    // so Smart TVs do not silently ignore start_secs and begin at 00:00.
    if start_secs > 1.0 {
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        let transport_body = "<u:GetTransportInfo xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
            <InstanceID>0</InstanceID></u:GetTransportInfo>";
        let mut saw_playing = false;
        while Instant::now() < ready_deadline && !stop_flag.load(Ordering::Relaxed) {
            if let Ok(resp) = send_soap_action(
                av_url,
                "urn:schemas-upnp-org:service:AVTransport:1#GetTransportInfo",
                transport_body,
            ) {
                if let Some(st) = extract_xml_tag(&resp, "CurrentTransportState") {
                    if st.eq_ignore_ascii_case("PLAYING") {
                        saw_playing = true;
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(160));
        }
        if !saw_playing && !stop_flag.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(250));
        }
        let seek_body = format!(
            "<u:Seek xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
             <InstanceID>0</InstanceID><Unit>REL_TIME</Unit><Target>{}</Target></u:Seek>",
            format_soap_hms(start_secs)
        );
        let _ = send_soap_action(
            av_url,
            "urn:schemas-upnp-org:service:AVTransport:1#Seek",
            &seek_body,
        );

        // Verify once 500ms later; retry if TV ignored the first seek while buffering
        if start_secs > 5.0 && !stop_flag.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(500));
            let pos_body = "<u:GetPositionInfo xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
                <InstanceID>0</InstanceID></u:GetPositionInfo>";
            if let Ok(resp) = send_soap_action(
                av_url,
                "urn:schemas-upnp-org:service:AVTransport:1#GetPositionInfo",
                pos_body,
            ) {
                if let Some(rel) = extract_xml_tag(&resp, "RelTime") {
                    if let Some(secs) = parse_soap_hms(&rel) {
                        if secs < 3.0 {
                            let _ = send_soap_action(
                                av_url,
                                "urn:schemas-upnp-org:service:AVTransport:1#Seek",
                                &seek_body,
                            );
                        }
                    }
                }
            }
        }
    }

    update_cast_pos_and_state_if_current(
        &shared,
        &session_gen,
        my_gen,
        start_secs.max(0.0),
        CastPlaybackState::Playing,
    );
    let mut last_poll = Instant::now();

    while !stop_flag.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(CastCommand::Play) => {
                if send_soap_action(
                    av_url,
                    "urn:schemas-upnp-org:service:AVTransport:1#Play",
                    play_body,
                )
                .is_ok()
                {
                    let cur = shared.read().unwrap().position_secs;
                    update_cast_pos_and_state_if_current(
                        &shared,
                        &session_gen,
                        my_gen,
                        cur,
                        CastPlaybackState::Playing,
                    );
                }
            }
            Ok(CastCommand::Pause) => {
                let body = "<u:Pause xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
                    <InstanceID>0</InstanceID></u:Pause>";
                if send_soap_action(
                    av_url,
                    "urn:schemas-upnp-org:service:AVTransport:1#Pause",
                    body,
                )
                .is_ok()
                {
                    let live = {
                        let s = shared.read().unwrap();
                        let mut p = s.position_secs;
                        if let Some(t) = s.position_updated_at {
                            p += t.elapsed().as_secs_f64();
                        }
                        p
                    };
                    update_cast_pos_and_state_if_current(
                        &shared,
                        &session_gen,
                        my_gen,
                        live,
                        CastPlaybackState::Paused,
                    );
                }
            }
            Ok(CastCommand::Seek(secs)) => {
                let clamped = secs.max(0.0);
                let target = format_soap_hms(clamped);
                let body = format!(
                    "<u:Seek xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
                     <InstanceID>0</InstanceID><Unit>REL_TIME</Unit><Target>{target}</Target></u:Seek>"
                );
                let _ = send_soap_action(
                    av_url,
                    "urn:schemas-upnp-org:service:AVTransport:1#Seek",
                    &body,
                );
                if session_gen.load(Ordering::SeqCst) == my_gen {
                    let mut s = shared.write().unwrap();
                    s.position_secs = clamped;
                    s.position_updated_at = Some(Instant::now());
                }
            }
            Ok(CastCommand::SetVolume(vol)) => {
                if let Some(ref rc_url) = device.rendering_control_url {
                    let pct = (vol.clamp(0.0, 1.0) * 100.0).round() as u32;
                    let body = format!(
                        "<u:SetVolume xmlns:u=\"urn:schemas-upnp-org:service:RenderingControl:1\">\
                         <InstanceID>0</InstanceID><Channel>Master</Channel><DesiredVolume>{pct}</DesiredVolume></u:SetVolume>"
                    );
                    let _ = send_soap_action(
                        rc_url,
                        "urn:schemas-upnp-org:service:RenderingControl:1#SetVolume",
                        &body,
                    );
                }
            }
            Ok(CastCommand::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let body = "<u:Stop xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
                    <InstanceID>0</InstanceID></u:Stop>";
                let _ = send_soap_action(
                    av_url,
                    "urn:schemas-upnp-org:service:AVTransport:1#Stop",
                    body,
                );
                set_cast_state_if_current(&shared, &session_gen, my_gen, CastPlaybackState::Stopped);
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if last_poll.elapsed() >= Duration::from_millis(1500) {
            last_poll = Instant::now();
            let pos_body = "<u:GetPositionInfo xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
                <InstanceID>0</InstanceID></u:GetPositionInfo>";
            if let Ok(resp) = send_soap_action(
                av_url,
                "urn:schemas-upnp-org:service:AVTransport:1#GetPositionInfo",
                pos_body,
            ) {
                if let Some(rel) = extract_xml_tag(&resp, "RelTime") {
                    if let Some(secs) = parse_soap_hms(&rel) {
                        let mut s = shared.write().unwrap();
                        s.position_secs = secs;
                        s.position_updated_at = Some(Instant::now());
                    }
                }
            }
            let transport_body = "<u:GetTransportInfo xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
                <InstanceID>0</InstanceID></u:GetTransportInfo>";
            if let Ok(resp) = send_soap_action(
                av_url,
                "urn:schemas-upnp-org:service:AVTransport:1#GetTransportInfo",
                transport_body,
            ) {
                if let Some(st) = extract_xml_tag(&resp, "CurrentTransportState") {
                    let mut s = shared.write().unwrap();
                    if st.eq_ignore_ascii_case("PLAYING") {
                        s.state = CastPlaybackState::Playing;
                    } else if st.eq_ignore_ascii_case("PAUSED_PLAYBACK") {
                        s.state = CastPlaybackState::Paused;
                    }
                }
            }
        }
    }
}

fn send_soap_action(url: &str, soap_action: &str, body_inner: &str) -> Result<String, String> {
    let (host, port, path) = parse_http_url(url).ok_or_else(|| "Invalid SOAP URL".to_string())?;
    let envelope = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body>{body_inner}</s:Body></s:Envelope>"
    );
    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|_| format!("Invalid address {host}:{port}"))?;
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_nodelay(true);

    let req = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\n\
         Content-Length: {}\r\n\
         SOAPACTION: \"{soap_action}\"\r\n\
         Connection: close\r\n\r\n\
         {envelope}",
        envelope.len()
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let (status, body) = read_http_response(stream)?;
    if !status.contains(" 200 ") && !status.contains(" 204 ") {
        return Err(status);
    }
    Ok(body)
}

fn format_soap_hms(secs: f64) -> String {
    let t = secs.max(0.0).floor() as u64;
    let h = t / 3600;
    let m = (t % 3600) / 60;
    let s = t % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn parse_soap_hms(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let h: f64 = parts[0].parse().ok()?;
    let m: f64 = parts[1].parse().ok()?;
    let sec: f64 = parts[2].parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + sec)
}

// ---------------------------------------------------------------------------
// Native Google Cast / Chromecast CastV2 Session Worker (TLS TCP port 8009)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastV2Message {
    pub source_id: String,
    pub destination_id: String,
    pub namespace: String,
    pub payload_utf8: String,
}

impl CastV2Message {
    pub fn encode_protobuf(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.payload_utf8.len() + 96);
        out.push(0x08);
        out.push(0x00);
        write_pb_string(&mut out, 2, &self.source_id);
        write_pb_string(&mut out, 3, &self.destination_id);
        write_pb_string(&mut out, 4, &self.namespace);
        out.push(0x28);
        out.push(0x00);
        write_pb_string(&mut out, 6, &self.payload_utf8);
        out
    }

    pub fn decode_protobuf(mut data: &[u8]) -> Option<Self> {
        let mut source_id = String::new();
        let mut destination_id = String::new();
        let mut namespace = String::new();
        let mut payload_utf8 = String::new();

        while !data.is_empty() {
            let tag = read_pb_varint(&mut data)?;
            let field_num = tag >> 3;
            let wire_type = tag & 0x07;
            match wire_type {
                0 => {
                    let _ = read_pb_varint(&mut data)?;
                }
                2 => {
                    let len = read_pb_varint(&mut data)? as usize;
                    if len > data.len() {
                        return None;
                    }
                    let slice = &data[..len];
                    data = &data[len..];
                    match field_num {
                        2 => source_id = String::from_utf8_lossy(slice).into_owned(),
                        3 => destination_id = String::from_utf8_lossy(slice).into_owned(),
                        4 => namespace = String::from_utf8_lossy(slice).into_owned(),
                        6 => payload_utf8 = String::from_utf8_lossy(slice).into_owned(),
                        _ => {}
                    }
                }
                5 => {
                    if data.len() < 4 {
                        return None;
                    }
                    data = &data[4..];
                }
                1 => {
                    if data.len() < 8 {
                        return None;
                    }
                    data = &data[8..];
                }
                _ => return None,
            }
        }
        Some(Self {
            source_id,
            destination_id,
            namespace,
            payload_utf8,
        })
    }
}

fn write_pb_varint(buf: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        buf.push(b);
        if v == 0 {
            break;
        }
    }
}

fn read_pb_varint(data: &mut &[u8]) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        if data.is_empty() {
            return None;
        }
        let b = data[0];
        *data = &data[1..];
        result |= ((b & 0x7F) as u64) << shift;
        if (b & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

fn write_pb_string(buf: &mut Vec<u8>, field_num: u64, s: &str) {
    write_pb_varint(buf, (field_num << 3) | 2);
    write_pb_varint(buf, s.len() as u64);
    buf.extend_from_slice(s.as_bytes());
}

fn cast_send_msg<W: Write>(stream: &mut W, msg: &CastV2Message) -> Result<(), String> {
    let payload = msg.encode_protobuf();
    let len = (payload.len() as u32).to_be_bytes();
    stream.write_all(&len).map_err(|e| e.to_string())?;
    stream.write_all(&payload).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())
}

fn cast_try_read_msg_tls(
    tls: &mut native_tls::TlsStream<TcpStream>,
) -> Result<Option<CastV2Message>, String> {
    // 100ms idle poll timeout so normal Wi-Fi latency spikes don't spuriously interrupt reads
    let _ = tls.get_ref().set_read_timeout(Some(Duration::from_millis(100)));
    let mut len_buf = [0u8; 4];
    loop {
        match tls.read(&mut len_buf[0..1]) {
            Ok(0) => return Err("Cast device closed connection".to_string()),
            Ok(_) => break,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Ok(None);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }

    // Once a frame starts arriving, switch to a generous 8s timeout so Wi-Fi bursts never drop mid-frame
    let _ = tls.get_ref().set_read_timeout(Some(Duration::from_secs(8)));
    tls.read_exact(&mut len_buf[1..4])
        .map_err(|e| e.to_string())?;

    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > 512 * 1024 {
        return Err("Invalid CastV2 frame length".to_string());
    }
    let mut body = vec![0u8; len];
    tls.read_exact(&mut body).map_err(|e| e.to_string())?;
    Ok(CastV2Message::decode_protobuf(&body))
}

fn connect_google_cast_tls(
    ip: Ipv4Addr,
    port: u16,
) -> Result<native_tls::TlsStream<TcpStream>, String> {
    let addr = SocketAddr::V4(SocketAddrV4::new(ip, port));
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("Connect failed: {e}"))?;
    // Generous 6-second timeout during TLS handshake + OS TCP Keep-Alive for stable Wi-Fi
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(6)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(6)));
    configure_cast_tcp_socket(&tcp, None);

    let connector = TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()
        .map_err(|e| format!("TLS init failed: {e}"))?;

    connector
        .connect(&ip.to_string(), tcp)
        .map_err(|e| format!("Cast TLS failed: {e}"))
}

fn cast_transparent_text_track_style() -> serde_json::Value {
    serde_json::json!({
        "backgroundColor": "#00000000",
        "foregroundColor": "#FFFCF2FF",
        "edgeType": "OUTLINE",
        "edgeColor": "#000000EE",
        "fontScale": 1.05,
        "fontStyle": "BOLD",
        "fontGenericFamily": "SANS_SERIF",
        "windowType": "NONE",
        "windowColor": "#00000000"
    })
}

fn graceful_google_cast_disconnect(
    tls: &mut native_tls::TlsStream<TcpStream>,
    sender_id: &str,
    transport_id: Option<&str>,
    session_id: Option<&str>,
    media_session_id: Option<i64>,
    req_id: &mut u64,
) {
    let _ = tls.get_ref().set_write_timeout(Some(Duration::from_secs(2)));
    // 1. Stop active media playback cleanly
    if let (Some(tid), Some(msid)) = (transport_id, media_session_id) {
        let p = format!(
            r#"{{"type":"STOP","mediaSessionId":{msid},"requestId":{}}}"#,
            *req_id
        );
        *req_id += 1;
        let _ = cast_send_msg(
            tls,
            &CastV2Message {
                source_id: sender_id.into(),
                destination_id: tid.into(),
                namespace: "urn:x-cast:com.google.cast.media".into(),
                payload_utf8: p,
            },
        );
    }

    // 2. Stop the Default Media Receiver app (CC1AD845) on receiver-0 so the TV exits cleanly
    let stop_receiver_payload = if let Some(sid) = session_id {
        let p = format!(
            r#"{{"type":"STOP","sessionId":"{sid}","requestId":{}}}"#,
            *req_id
        );
        *req_id += 1;
        Some(p)
    } else if transport_id.is_some() {
        let p = format!(r#"{{"type":"STOP","requestId":{}}}"#, *req_id);
        *req_id += 1;
        Some(p)
    } else {
        None
    };
    if let Some(p) = stop_receiver_payload {
        let _ = cast_send_msg(
            tls,
            &CastV2Message {
                source_id: sender_id.into(),
                destination_id: "receiver-0".into(),
                namespace: "urn:x-cast:com.google.cast.receiver".into(),
                payload_utf8: p,
            },
        );
        // Brief pause so the TV Stick processes receiver STOP before channel CLOSE
        thread::sleep(Duration::from_millis(75));
    }

    // 3. Send CastV2 CLOSE frames on both app transport and receiver-0 channels
    if let Some(tid) = transport_id {
        let _ = cast_send_msg(
            tls,
            &CastV2Message {
                source_id: sender_id.into(),
                destination_id: tid.into(),
                namespace: "urn:x-cast:com.google.cast.tp.connection".into(),
                payload_utf8: r#"{"type":"CLOSE"}"#.into(),
            },
        );
    }
    let _ = cast_send_msg(
        tls,
        &CastV2Message {
            source_id: sender_id.into(),
            destination_id: "receiver-0".into(),
            namespace: "urn:x-cast:com.google.cast.tp.connection".into(),
            payload_utf8: r#"{"type":"CLOSE"}"#.into(),
        },
    );
    let _ = tls.flush();
    thread::sleep(Duration::from_millis(45));
}

#[allow(clippy::too_many_arguments)]
fn send_cast_load(
    tls: &mut native_tls::TlsStream<TcpStream>,
    sender_id: &str,
    tid: &str,
    stream_base_url: &str,
    sub_base_url: Option<&str>,
    mime: &str,
    title: &str,
    duration_secs: f64,
    start_secs: f64,
    is_remuxed: bool,
    req_id: &mut u64,
) -> Result<(), String> {
    let load_req = *req_id;
    let content_url = if is_remuxed {
        format!("{stream_base_url}?t={:.3}&r={load_req}", start_secs.max(0.0))
    } else {
        stream_base_url.to_string()
    };
    let mut media_obj = serde_json::json!({
        "contentId": content_url,
        "streamType": "BUFFERED",
        "contentType": mime,
        "textTrackStyle": cast_transparent_text_track_style(),
        "metadata": {
            "metadataType": 0,
            "title": title,
        }
    });
    if duration_secs > 0.5 {
        media_obj["duration"] = serde_json::json!(duration_secs);
    }
    let mut load_obj = serde_json::json!({
        "type": "LOAD",
        "requestId": load_req,
        "autoplay": true,
        "currentTime": if is_remuxed { 0.0 } else { start_secs.max(0.0) },
    });
    *req_id += 1;
    if let Some(su) = sub_base_url {
        let track_url = if is_remuxed && start_secs > 0.1 {
            format!("{su}?offset={start_secs:.3}")
        } else {
            su.to_string()
        };
        media_obj["tracks"] = serde_json::json!([{
            "trackId": 1,
            "type": "TEXT",
            "trackContentId": track_url,
            "trackContentType": "text/vtt",
            "name": "Subtitles",
            "language": "en-US",
            "subtype": "SUBTITLES"
        }]);
        load_obj["activeTrackIds"] = serde_json::json!([1]);
    }
    load_obj["media"] = media_obj;
    cast_send_msg(
        tls,
        &CastV2Message {
            source_id: sender_id.into(),
            destination_id: tid.into(),
            namespace: "urn:x-cast:com.google.cast.media".into(),
            payload_utf8: load_obj.to_string(),
        },
    )
}

fn set_cast_status_note_if_current(
    shared: &Arc<RwLock<CastShared>>,
    session_gen: &Arc<AtomicU64>,
    my_gen: u64,
    note: Option<String>,
) {
    if session_gen.load(Ordering::SeqCst) == my_gen {
        shared.write().unwrap().status_note = note;
    }
}

#[allow(clippy::too_many_arguments)]
fn run_google_cast_session(
    device: CastDevice,
    media_path: PathBuf,
    stream_base_url: String,
    sub_base_url: Option<String>,
    mime: String,
    title: String,
    duration_secs: f64,
    start_secs: f64,
    is_remuxed: bool,
    rx: Receiver<CastCommand>,
    stop_flag: Arc<AtomicBool>,
    shared: Arc<RwLock<CastShared>>,
    session_gen: Arc<AtomicU64>,
    my_gen: u64,
    remux_gen: Arc<AtomicU64>,
) {
    const MAX_RECONNECT_ATTEMPTS: u32 = 6;
    const BACKOFF_MS: [u64; 6] = [600, 1200, 2000, 3000, 4000, 5000];

    let sender_id = "sender-cinerust";
    let mut req_id = 1u64;

    // Persistent playback state preserved seamlessly across Wi-Fi auto-reconnects
    let mut stream_base_secs: f64 = if is_remuxed { start_secs.max(0.0) } else { 0.0 };
    let mut last_known_pos: f64 = start_secs.max(0.0);
    let mut user_paused = false;
    let mut has_ever_connected = false;
    let mut reconnect_attempts = 0u32;
    let mut buffering_recoveries = 0u32;

    'outer: loop {
        if stop_flag.load(Ordering::Relaxed) || session_gen.load(Ordering::SeqCst) != my_gen {
            return;
        }

        let mut tls = match connect_google_cast_tls(device.ip, device.port) {
            Ok(s) => s,
            Err(e) => {
                if !has_ever_connected || reconnect_attempts >= MAX_RECONNECT_ATTEMPTS {
                    set_cast_status_note_if_current(&shared, &session_gen, my_gen, None);
                    set_cast_state_if_current(
                        &shared,
                        &session_gen,
                        my_gen,
                        CastPlaybackState::Error(if has_ever_connected {
                            format!("Cast disconnected (reconnect failed): {e}")
                        } else {
                            e
                        }),
                    );
                    return;
                }
                reconnect_attempts += 1;
                let wait_ms = BACKOFF_MS[(reconnect_attempts as usize - 1).min(BACKOFF_MS.len() - 1)];
                set_cast_status_note_if_current(
                    &shared,
                    &session_gen,
                    my_gen,
                    Some(format!(
                        "Reconnecting to {} ({reconnect_attempts}/{MAX_RECONNECT_ATTEMPTS})...",
                        device.name
                    )),
                );
                set_cast_state_if_current(
                    &shared,
                    &session_gen,
                    my_gen,
                    CastPlaybackState::Connecting,
                );
                let deadline = Instant::now() + Duration::from_millis(wait_ms);
                while Instant::now() < deadline {
                    if stop_flag.load(Ordering::Relaxed)
                        || session_gen.load(Ordering::SeqCst) != my_gen
                    {
                        return;
                    }
                    match rx.try_recv() {
                        Ok(CastCommand::Stop) | Err(mpsc::TryRecvError::Disconnected) => return,
                        _ => {}
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                continue 'outer;
            }
        };

        let reattach_mode = has_ever_connected;
        has_ever_connected = true;

        // Always CONNECT to receiver-0 first
        if cast_send_msg(
            &mut tls,
            &CastV2Message {
                source_id: sender_id.into(),
                destination_id: "receiver-0".into(),
                namespace: "urn:x-cast:com.google.cast.tp.connection".into(),
                payload_utf8: r#"{"type":"CONNECT"}"#.into(),
            },
        )
        .is_err()
        {
            reconnect_attempts += 1;
            continue 'outer;
        }

        // On initial connect, launch Default Media Receiver immediately.
        // On auto-reconnect, query RECEIVER_STATUS first so if CC1AD845 is STILL playing on the TV
        // we re-attach seamlessly with ZERO video interruption!
        let init_payload = if reattach_mode {
            let p = format!(r#"{{"type":"GET_STATUS","requestId":{req_id}}}"#);
            req_id += 1;
            p
        } else {
            let p = format!(
                r#"{{"type":"LAUNCH","appId":"CC1AD845","requestId":{req_id}}}"#
            );
            req_id += 1;
            p
        };
        if cast_send_msg(
            &mut tls,
            &CastV2Message {
                source_id: sender_id.into(),
                destination_id: "receiver-0".into(),
                namespace: "urn:x-cast:com.google.cast.receiver".into(),
                payload_utf8: init_payload,
            },
        )
        .is_err()
        {
            reconnect_attempts += 1;
            continue 'outer;
        }

        let mut transport_id: Option<String> = None;
        let mut receiver_session_id: Option<String> = None;
        let mut media_session_id: Option<i64> = None;
        let mut sub_style_enforced = false;
        let mut loaded = false;
        let mut relaunch_sent = !reattach_mode;
        let mut awaiting_reattach_media_status: Option<Instant> = None;
        let mut last_ping = Instant::now();
        let mut last_rx = Instant::now();
        let mut last_status_poll = Instant::now();
        let mut buffering_since: Option<Instant> = None;
        let launch_deadline = Instant::now() + Duration::from_secs(18);
        let mut need_reconnect = false;
        let mut last_err_msg = String::new();

        while !stop_flag.load(Ordering::Relaxed) {
            if session_gen.load(Ordering::SeqCst) != my_gen {
                graceful_google_cast_disconnect(
                    &mut tls,
                    sender_id,
                    transport_id.as_deref(),
                    receiver_session_id.as_deref(),
                    media_session_id,
                    &mut req_id,
                );
                return;
            }

            // Heartbeat watchdog: send PING every 4s and reconnect if TV goes silent > 14s
            if last_rx.elapsed() >= Duration::from_secs(14) {
                last_err_msg = "Cast heartbeat timed out".to_string();
                need_reconnect = true;
                break;
            }
            if last_ping.elapsed() >= Duration::from_secs(4) {
                last_ping = Instant::now();
                if let Err(e) = cast_send_msg(
                    &mut tls,
                    &CastV2Message {
                        source_id: sender_id.into(),
                        destination_id: "receiver-0".into(),
                        namespace: "urn:x-cast:com.google.cast.tp.heartbeat".into(),
                        payload_utf8: r#"{"type":"PING"}"#.into(),
                    },
                ) {
                    last_err_msg = e;
                    need_reconnect = true;
                    break;
                }
            }

            // If we re-attached to CC1AD845 on reconnect and no active media responded within 3.5s,
            // resume playback automatically from last_known_pos!
            if let Some(since) = awaiting_reattach_media_status {
                if since.elapsed() >= Duration::from_millis(3500) {
                    awaiting_reattach_media_status = None;
                    if let Some(ref tid) = transport_id {
                        let resume_at = if is_remuxed {
                            remux_gen.fetch_add(1, Ordering::SeqCst);
                            let a = probe_keyframe_anchor_secs(&media_path, last_known_pos);
                            stream_base_secs = a;
                            a
                        } else {
                            last_known_pos
                        };
                        sub_style_enforced = false;
                        if let Err(e) = send_cast_load(
                            &mut tls,
                            sender_id,
                            tid,
                            &stream_base_url,
                            sub_base_url.as_deref(),
                            &mime,
                            &title,
                            duration_secs,
                            resume_at,
                            is_remuxed,
                            &mut req_id,
                        ) {
                            last_err_msg = e;
                            need_reconnect = true;
                            break;
                        }
                        loaded = true;
                    }
                }
            }

            // Stuck-BUFFERING auto-recovery: if TV Stick stalls buffering for >= 14s while playing,
            // cleanly restart the remux stream from last_known_pos without requiring user reconnect!
            if let Some(buf_t0) = buffering_since {
                let buf_elapsed = buf_t0.elapsed();
                if buf_elapsed >= Duration::from_secs(2)
                    && session_gen.load(Ordering::SeqCst) == my_gen
                {
                    let mut s = shared.write().unwrap();
                    if s.state == CastPlaybackState::Playing {
                        s.state = CastPlaybackState::Connecting;
                        s.position_updated_at = None;
                    }
                }
                if is_remuxed
                    && !user_paused
                    && buf_elapsed >= Duration::from_secs(14)
                    && buffering_recoveries < 3
                {
                    if let Some(ref tid) = transport_id {
                        buffering_recoveries += 1;
                        buffering_since = Some(Instant::now());
                        remux_gen.fetch_add(1, Ordering::SeqCst);
                        let anchored = probe_keyframe_anchor_secs(&media_path, last_known_pos);
                        stream_base_secs = anchored;
                        sub_style_enforced = false;
                        set_cast_status_note_if_current(
                            &shared,
                            &session_gen,
                            my_gen,
                            Some(format!(
                                "Stream stalled — auto-recovering ({buffering_recoveries}/3)..."
                            )),
                        );
                        if let Err(e) = send_cast_load(
                            &mut tls,
                            sender_id,
                            tid,
                            &stream_base_url,
                            sub_base_url.as_deref(),
                            &mime,
                            &title,
                            duration_secs,
                            anchored,
                            true,
                            &mut req_id,
                        ) {
                            last_err_msg = e;
                            need_reconnect = true;
                            break;
                        }
                    }
                }
            }

            // Poll media status every 2.0s so timeline stays tightly synced without flooding TV
            if loaded && last_status_poll.elapsed() >= Duration::from_millis(2000) {
                last_status_poll = Instant::now();
                if let Some(ref tid) = transport_id {
                    let p = format!(r#"{{"type":"GET_STATUS","requestId":{req_id}}}"#);
                    req_id += 1;
                    if let Err(e) = cast_send_msg(
                        &mut tls,
                        &CastV2Message {
                            source_id: sender_id.into(),
                            destination_id: tid.clone(),
                            namespace: "urn:x-cast:com.google.cast.media".into(),
                            payload_utf8: p,
                        },
                    ) {
                        last_err_msg = e;
                        need_reconnect = true;
                        break;
                    }
                }
            }

            if transport_id.is_none() && Instant::now() > launch_deadline {
                last_err_msg = "Timed out waiting for Cast receiver app".to_string();
                need_reconnect = true;
                break;
            }

            match cast_try_read_msg_tls(&mut tls) {
                Ok(Some(msg)) => {
                    last_rx = Instant::now();
                    if msg.namespace == "urn:x-cast:com.google.cast.tp.heartbeat" {
                        if msg.payload_utf8.contains("PING") {
                            if let Err(e) = cast_send_msg(
                                &mut tls,
                                &CastV2Message {
                                    source_id: sender_id.into(),
                                    destination_id: msg.source_id,
                                    namespace: "urn:x-cast:com.google.cast.tp.heartbeat".into(),
                                    payload_utf8: r#"{"type":"PONG"}"#.into(),
                                },
                            ) {
                                last_err_msg = e;
                                need_reconnect = true;
                                break;
                            }
                        }
                    } else if let Ok(v) = serde_json::from_str::<serde_json::Value>(&msg.payload_utf8)
                    {
                        let msg_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
                        if msg_type == "CLOSE" {
                            // TV closed the session or app channel — try seamless reconnect
                            last_err_msg = "Receiver closed transport channel".to_string();
                            need_reconnect = true;
                            break;
                        } else if msg_type == "LAUNCH_ERROR" {
                            let reason = v
                                .get("reason")
                                .and_then(|r| r.as_str())
                                .unwrap_or("Receiver rejected launch");
                            set_cast_state_if_current(
                                &shared,
                                &session_gen,
                                my_gen,
                                CastPlaybackState::Error(format!("Cast launch error: {reason}")),
                            );
                            return;
                        } else if msg_type == "LOAD_FAILED" {
                            let code = v
                                .get("detailedErrorCode")
                                .and_then(|c| c.as_i64())
                                .map(|c| format!(" (code {c})"))
                                .unwrap_or_default();
                            set_cast_status_note_if_current(&shared, &session_gen, my_gen, None);
                            set_cast_state_if_current(
                                &shared,
                                &session_gen,
                                my_gen,
                                CastPlaybackState::Error(format!(
                                    "Cast TV failed to load stream{code}. Allow CineRust in Windows Firewall or check video/audio format."
                                )),
                            );
                            return;
                        } else if msg_type == "RECEIVER_STATUS" && !loaded {
                            let mut found_cc1 = false;
                            if let Some(apps) = v
                                .pointer("/status/applications")
                                .and_then(|a| a.as_array())
                            {
                                for app in apps {
                                    // Only target Default Media Receiver (CC1AD845), never Backdrop!
                                    let app_id =
                                        app.get("appId").and_then(|x| x.as_str()).unwrap_or("");
                                    if app_id != "CC1AD845" {
                                        continue;
                                    }
                                    found_cc1 = true;
                                    if let Some(sid) =
                                        app.get("sessionId").and_then(|x| x.as_str())
                                    {
                                        receiver_session_id = Some(sid.to_string());
                                    }
                                    if let Some(tid) =
                                        app.get("transportId").and_then(|x| x.as_str())
                                    {
                                        transport_id = Some(tid.to_string());
                                        if let Err(e) = cast_send_msg(
                                            &mut tls,
                                            &CastV2Message {
                                                source_id: sender_id.into(),
                                                destination_id: tid.to_string(),
                                                namespace:
                                                    "urn:x-cast:com.google.cast.tp.connection"
                                                        .into(),
                                                payload_utf8: r#"{"type":"CONNECT"}"#.into(),
                                            },
                                        ) {
                                            last_err_msg = e;
                                            need_reconnect = true;
                                            break;
                                        }

                                        if reattach_mode && !relaunch_sent {
                                            // Re-attach cleanly without interrupting active playback!
                                            let p = format!(
                                                r#"{{"type":"GET_STATUS","requestId":{req_id}}}"#
                                            );
                                            req_id += 1;
                                            if let Err(e) = cast_send_msg(
                                                &mut tls,
                                                &CastV2Message {
                                                    source_id: sender_id.into(),
                                                    destination_id: tid.to_string(),
                                                    namespace: "urn:x-cast:com.google.cast.media"
                                                        .into(),
                                                    payload_utf8: p,
                                                },
                                            ) {
                                                last_err_msg = e;
                                                need_reconnect = true;
                                                break;
                                            }
                                            awaiting_reattach_media_status = Some(Instant::now());
                                        } else {
                                            let resume_at = if is_remuxed {
                                                let a = if relaunch_sent && reattach_mode {
                                                    remux_gen.fetch_add(1, Ordering::SeqCst);
                                                    probe_keyframe_anchor_secs(
                                                        &media_path,
                                                        last_known_pos,
                                                    )
                                                } else {
                                                    start_secs.max(0.0)
                                                };
                                                stream_base_secs = a;
                                                a
                                            } else {
                                                last_known_pos
                                            };
                                            if let Err(e) = send_cast_load(
                                                &mut tls,
                                                sender_id,
                                                tid,
                                                &stream_base_url,
                                                sub_base_url.as_deref(),
                                                &mime,
                                                &title,
                                                duration_secs,
                                                resume_at,
                                                is_remuxed,
                                                &mut req_id,
                                            ) {
                                                last_err_msg = e;
                                                need_reconnect = true;
                                                break;
                                            }
                                            loaded = true;
                                            if session_gen.load(Ordering::SeqCst) == my_gen {
                                                let mut s = shared.write().unwrap();
                                                s.position_secs = resume_at;
                                                s.position_updated_at = None;
                                                s.state = CastPlaybackState::Connecting;
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                            if need_reconnect {
                                break;
                            }
                            // On auto-reconnect, if CC1AD845 is no longer running on TV, re-launch it!
                            if !found_cc1 && !relaunch_sent {
                                relaunch_sent = true;
                                let p = format!(
                                    r#"{{"type":"LAUNCH","appId":"CC1AD845","requestId":{req_id}}}"#
                                );
                                req_id += 1;
                                if let Err(e) = cast_send_msg(
                                    &mut tls,
                                    &CastV2Message {
                                        source_id: sender_id.into(),
                                        destination_id: "receiver-0".into(),
                                        namespace: "urn:x-cast:com.google.cast.receiver".into(),
                                        payload_utf8: p,
                                    },
                                ) {
                                    last_err_msg = e;
                                    need_reconnect = true;
                                    break;
                                }
                            }
                        } else if msg_type == "MEDIA_STATUS" {
                            if let Some(st) = v.pointer("/status/0") {
                                if let Some(msid) =
                                    st.get("mediaSessionId").and_then(|x| x.as_i64())
                                {
                                    media_session_id = Some(msid);
                                    if awaiting_reattach_media_status.is_some() {
                                        awaiting_reattach_media_status = None;
                                        loaded = true;
                                        reconnect_attempts = 0;
                                        set_cast_status_note_if_current(
                                            &shared,
                                            &session_gen,
                                            my_gen,
                                            None,
                                        );
                                    }
                                    // Enforce transparent subtitle style via EDIT_TRACKS_INFO as well
                                    if sub_base_url.is_some() && !sub_style_enforced {
                                        if let Some(ref tid) = transport_id {
                                            let edit_obj = serde_json::json!({
                                                "type": "EDIT_TRACKS_INFO",
                                                "mediaSessionId": msid,
                                                "activeTrackIds": [1],
                                                "textTrackStyle": cast_transparent_text_track_style(),
                                                "requestId": req_id,
                                            });
                                            req_id += 1;
                                            let _ = cast_send_msg(
                                                &mut tls,
                                                &CastV2Message {
                                                    source_id: sender_id.into(),
                                                    destination_id: tid.clone(),
                                                    namespace: "urn:x-cast:com.google.cast.media"
                                                        .into(),
                                                    payload_utf8: edit_obj.to_string(),
                                                },
                                            );
                                            sub_style_enforced = true;
                                        }
                                    }
                                }
                                if let Some(ct) = st.get("currentTime").and_then(|x| x.as_f64()) {
                                    let pos = if is_remuxed {
                                        stream_base_secs + ct
                                    } else {
                                        ct
                                    };
                                    if pos.is_finite() && pos >= 0.0 {
                                        last_known_pos = pos;
                                    }
                                }
                                if session_gen.load(Ordering::SeqCst) == my_gen {
                                    let mut s = shared.write().unwrap();
                                    if !is_remuxed {
                                        if let Some(dur) =
                                            st.pointer("/media/duration").and_then(|x| x.as_f64())
                                        {
                                            if dur > 0.5 {
                                                s.duration_secs = dur;
                                            }
                                        }
                                    }
                                    s.position_secs = last_known_pos;
                                    if let Some(ps) =
                                        st.get("playerState").and_then(|x| x.as_str())
                                    {
                                        match ps {
                                            "PLAYING" => {
                                                s.state = CastPlaybackState::Playing;
                                                s.position_updated_at = Some(Instant::now());
                                                s.status_note = None;
                                                buffering_since = None;
                                                buffering_recoveries = 0;
                                                reconnect_attempts = 0;
                                                user_paused = false;
                                            }
                                            "BUFFERING" => {
                                                // Debounce tiny <2s Wi-Fi buffer blips so UI doesn't flicker
                                                let since =
                                                    *buffering_since.get_or_insert_with(Instant::now);
                                                if since.elapsed() >= Duration::from_secs(2)
                                                    || s.state != CastPlaybackState::Playing
                                                {
                                                    s.state = CastPlaybackState::Connecting;
                                                    s.position_updated_at = None;
                                                }
                                            }
                                            "PAUSED" => {
                                                s.state = CastPlaybackState::Paused;
                                                s.position_updated_at = None;
                                                s.status_note = None;
                                                buffering_since = None;
                                                reconnect_attempts = 0;
                                                user_paused = true;
                                            }
                                            "IDLE" => {
                                                let reason = st
                                                    .get("idleReason")
                                                    .and_then(|x| x.as_str())
                                                    .unwrap_or("");
                                                buffering_since = None;
                                                if reason == "ERROR" {
                                                    // Try one clean stream reload on transient ERROR before giving up
                                                    if is_remuxed && buffering_recoveries < 2 {
                                                        if let Some(ref tid) = transport_id {
                                                            buffering_recoveries += 1;
                                                            s.state = CastPlaybackState::Connecting;
                                                            s.position_updated_at = None;
                                                            s.status_note = Some(format!(
                                                                "Stream interrupted — recovering ({buffering_recoveries}/2)..."
                                                            ));
                                                            drop(s);
                                                            remux_gen
                                                                .fetch_add(1, Ordering::SeqCst);
                                                            let anchored =
                                                                probe_keyframe_anchor_secs(
                                                                    &media_path,
                                                                    last_known_pos,
                                                                );
                                                            stream_base_secs = anchored;
                                                            sub_style_enforced = false;
                                                            if let Err(e) = send_cast_load(
                                                                &mut tls,
                                                                sender_id,
                                                                tid,
                                                                &stream_base_url,
                                                                sub_base_url.as_deref(),
                                                                &mime,
                                                                &title,
                                                                duration_secs,
                                                                anchored,
                                                                true,
                                                                &mut req_id,
                                                            ) {
                                                                last_err_msg = e;
                                                                need_reconnect = true;
                                                                break;
                                                            }
                                                            continue;
                                                        }
                                                    }
                                                    s.state = CastPlaybackState::Error(
                                                        "Cast TV could not play this stream (check Windows Firewall or codec support).".into(),
                                                    );
                                                } else if reason == "FINISHED" {
                                                    s.state = CastPlaybackState::Stopped;
                                                } else {
                                                    s.state = CastPlaybackState::Stopped;
                                                }
                                                s.position_updated_at = None;
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            } else if awaiting_reattach_media_status.is_some() {
                                // TV replied with empty media status array -> resume from last_known_pos!
                                awaiting_reattach_media_status = None;
                                if let Some(ref tid) = transport_id {
                                    let resume_at = if is_remuxed {
                                        remux_gen.fetch_add(1, Ordering::SeqCst);
                                        let a = probe_keyframe_anchor_secs(
                                            &media_path,
                                            last_known_pos,
                                        );
                                        stream_base_secs = a;
                                        a
                                    } else {
                                        last_known_pos
                                    };
                                    sub_style_enforced = false;
                                    if let Err(e) = send_cast_load(
                                        &mut tls,
                                        sender_id,
                                        tid,
                                        &stream_base_url,
                                        sub_base_url.as_deref(),
                                        &mime,
                                        &title,
                                        duration_secs,
                                        resume_at,
                                        is_remuxed,
                                        &mut req_id,
                                    ) {
                                        last_err_msg = e;
                                        need_reconnect = true;
                                        break;
                                    }
                                    loaded = true;
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    last_err_msg = e;
                    need_reconnect = true;
                    break;
                }
            }

            // Process outgoing UI commands immediately
            loop {
                match rx.try_recv() {
                    Ok(CastCommand::Play) => {
                        user_paused = false;
                        if let (Some(ref tid), Some(msid)) = (&transport_id, media_session_id) {
                            let p = format!(
                                r#"{{"type":"PLAY","mediaSessionId":{msid},"requestId":{req_id}}}"#
                            );
                            req_id += 1;
                            if let Err(e) = cast_send_msg(
                                &mut tls,
                                &CastV2Message {
                                    source_id: sender_id.into(),
                                    destination_id: tid.clone(),
                                    namespace: "urn:x-cast:com.google.cast.media".into(),
                                    payload_utf8: p,
                                },
                            ) {
                                last_err_msg = e;
                                need_reconnect = true;
                                break;
                            }
                            let cur = shared.read().unwrap().position_secs;
                            last_known_pos = cur;
                            update_cast_pos_and_state_if_current(
                                &shared,
                                &session_gen,
                                my_gen,
                                cur,
                                CastPlaybackState::Playing,
                            );
                        }
                    }
                    Ok(CastCommand::Pause) => {
                        user_paused = true;
                        buffering_since = None;
                        if let (Some(ref tid), Some(msid)) = (&transport_id, media_session_id) {
                            let p = format!(
                                r#"{{"type":"PAUSE","mediaSessionId":{msid},"requestId":{req_id}}}"#
                            );
                            req_id += 1;
                            if let Err(e) = cast_send_msg(
                                &mut tls,
                                &CastV2Message {
                                    source_id: sender_id.into(),
                                    destination_id: tid.clone(),
                                    namespace: "urn:x-cast:com.google.cast.media".into(),
                                    payload_utf8: p,
                                },
                            ) {
                                last_err_msg = e;
                                need_reconnect = true;
                                break;
                            }
                            let live = {
                                let s = shared.read().unwrap();
                                let mut pos = s.position_secs;
                                if let Some(t) = s.position_updated_at {
                                    pos += t.elapsed().as_secs_f64();
                                }
                                pos
                            };
                            last_known_pos = live;
                            update_cast_pos_and_state_if_current(
                                &shared,
                                &session_gen,
                                my_gen,
                                live,
                                CastPlaybackState::Paused,
                            );
                        }
                    }
                    Ok(CastCommand::Seek(secs)) => {
                        let clamped = secs.max(0.0);
                        last_known_pos = clamped;
                        buffering_since = Some(Instant::now());
                        buffering_recoveries = 0;
                        if is_remuxed {
                            if let Some(ref tid) = transport_id {
                                remux_gen.fetch_add(1, Ordering::SeqCst);
                                let anchored = probe_keyframe_anchor_secs(&media_path, clamped);
                                stream_base_secs = anchored;
                                last_known_pos = anchored;
                                sub_style_enforced = false;
                                if let Err(e) = send_cast_load(
                                    &mut tls,
                                    sender_id,
                                    tid,
                                    &stream_base_url,
                                    sub_base_url.as_deref(),
                                    &mime,
                                    &title,
                                    duration_secs,
                                    anchored,
                                    true,
                                    &mut req_id,
                                ) {
                                    last_err_msg = e;
                                    need_reconnect = true;
                                    break;
                                }
                                if session_gen.load(Ordering::SeqCst) == my_gen {
                                    let mut s = shared.write().unwrap();
                                    s.position_secs = anchored;
                                    s.position_updated_at = None;
                                    s.state = CastPlaybackState::Connecting;
                                }
                            }
                        } else if let (Some(ref tid), Some(msid)) =
                            (&transport_id, media_session_id)
                        {
                            let p = format!(
                                r#"{{"type":"SEEK","mediaSessionId":{msid},"currentTime":{clamped:.2},"requestId":{req_id}}}"#
                            );
                            req_id += 1;
                            if let Err(e) = cast_send_msg(
                                &mut tls,
                                &CastV2Message {
                                    source_id: sender_id.into(),
                                    destination_id: tid.clone(),
                                    namespace: "urn:x-cast:com.google.cast.media".into(),
                                    payload_utf8: p,
                                },
                            ) {
                                last_err_msg = e;
                                need_reconnect = true;
                                break;
                            }
                            if session_gen.load(Ordering::SeqCst) == my_gen {
                                let mut s = shared.write().unwrap();
                                s.position_secs = clamped;
                                s.position_updated_at = Some(Instant::now());
                            }
                        }
                    }
                    Ok(CastCommand::SetVolume(vol)) => {
                        let level = vol.clamp(0.0, 1.0);
                        let p = format!(
                            r#"{{"type":"SET_VOLUME","volume":{{"level":{level:.2}}},"requestId":{req_id}}}"#
                        );
                        req_id += 1;
                        if let Err(e) = cast_send_msg(
                            &mut tls,
                            &CastV2Message {
                                source_id: sender_id.into(),
                                destination_id: "receiver-0".into(),
                                namespace: "urn:x-cast:com.google.cast.receiver".into(),
                                payload_utf8: p,
                            },
                        ) {
                            last_err_msg = e;
                            need_reconnect = true;
                            break;
                        }
                    }
                    Ok(CastCommand::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                        graceful_google_cast_disconnect(
                            &mut tls,
                            sender_id,
                            transport_id.as_deref(),
                            receiver_session_id.as_deref(),
                            media_session_id,
                            &mut req_id,
                        );
                        set_cast_status_note_if_current(&shared, &session_gen, my_gen, None);
                        set_cast_state_if_current(
                            &shared,
                            &session_gen,
                            my_gen,
                            CastPlaybackState::Stopped,
                        );
                        return;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }

            if need_reconnect {
                break;
            }
        }

        if !need_reconnect {
            graceful_google_cast_disconnect(
                &mut tls,
                sender_id,
                transport_id.as_deref(),
                receiver_session_id.as_deref(),
                media_session_id,
                &mut req_id,
            );
            return;
        }

        // Seamless automatic reconnect on transient Wi-Fi drop!
        drop(tls);
        if stop_flag.load(Ordering::Relaxed) || session_gen.load(Ordering::SeqCst) != my_gen {
            return;
        }
        if reconnect_attempts >= MAX_RECONNECT_ATTEMPTS {
            set_cast_status_note_if_current(&shared, &session_gen, my_gen, None);
            set_cast_state_if_current(
                &shared,
                &session_gen,
                my_gen,
                CastPlaybackState::Error(format!(
                    "Cast connection lost after {MAX_RECONNECT_ATTEMPTS} reconnect attempts: {last_err_msg}"
                )),
            );
            return;
        }
        reconnect_attempts += 1;
        let wait_ms = BACKOFF_MS[(reconnect_attempts as usize - 1).min(BACKOFF_MS.len() - 1)];
        // Snapshot the latest interpolated position before reconnecting
        if session_gen.load(Ordering::SeqCst) == my_gen {
            let mut s = shared.write().unwrap();
            let mut live_pos = s.position_secs;
            if let Some(t0) = s.position_updated_at {
                live_pos += t0.elapsed().as_secs_f64();
            }
            if live_pos.is_finite() && live_pos > last_known_pos {
                last_known_pos = live_pos;
            }
            s.position_secs = last_known_pos;
            s.position_updated_at = None;
            s.state = CastPlaybackState::Connecting;
            s.status_note = Some(format!(
                "Connection unstable — reconnecting to {} ({reconnect_attempts}/{MAX_RECONNECT_ATTEMPTS})...",
                device.name
            ));
        }
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        while Instant::now() < deadline {
            if stop_flag.load(Ordering::Relaxed) || session_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }
            match rx.try_recv() {
                Ok(CastCommand::Stop) | Err(mpsc::TryRecvError::Disconnected) => return,
                _ => {}
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

// ---------------------------------------------------------------------------
// AirPlay HTTP Receiver Worker (Compatible AirPlay Devices on port 7000)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn run_airplay_session(
    device: CastDevice,
    stream_url: String,
    duration_secs: f64,
    start_secs: f64,
    rx: Receiver<CastCommand>,
    stop_flag: Arc<AtomicBool>,
    shared: Arc<RwLock<CastShared>>,
    session_gen: Arc<AtomicU64>,
    my_gen: u64,
) {
    let frac = if duration_secs > 0.1 {
        (start_secs / duration_secs).clamp(0.0, 0.99)
    } else {
        0.0
    };
    let body = format!("Content-Location: {stream_url}\nStart-Position: {frac:.4}\n\n");
    if let Err(e) = airplay_post(device.ip, device.port, "/play", &body) {
        set_cast_state_if_current(
            &shared,
            &session_gen,
            my_gen,
            CastPlaybackState::Error(format!("AirPlay failed: {e}")),
        );
        return;
    }
    update_cast_pos_and_state_if_current(
        &shared,
        &session_gen,
        my_gen,
        start_secs.max(0.0),
        CastPlaybackState::Playing,
    );
    let mut last_poll = Instant::now();

    while !stop_flag.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(CastCommand::Play) => {
                let _ = airplay_post(device.ip, device.port, "/rate?value=1.000000", "");
                let cur = shared.read().unwrap().position_secs;
                update_cast_pos_and_state_if_current(
                    &shared,
                    &session_gen,
                    my_gen,
                    cur,
                    CastPlaybackState::Playing,
                );
            }
            Ok(CastCommand::Pause) => {
                let _ = airplay_post(device.ip, device.port, "/rate?value=0.000000", "");
                let live = {
                    let s = shared.read().unwrap();
                    let mut p = s.position_secs;
                    if let Some(t) = s.position_updated_at {
                        p += t.elapsed().as_secs_f64();
                    }
                    p
                };
                update_cast_pos_and_state_if_current(
                    &shared,
                    &session_gen,
                    my_gen,
                    live,
                    CastPlaybackState::Paused,
                );
            }
            Ok(CastCommand::Seek(secs)) => {
                let clamped = secs.max(0.0);
                let path = format!("/scrub?position={clamped:.2}");
                let _ = airplay_post(device.ip, device.port, &path, "");
                if session_gen.load(Ordering::SeqCst) == my_gen {
                    let mut s = shared.write().unwrap();
                    s.position_secs = clamped;
                    s.position_updated_at = Some(Instant::now());
                }
            }
            Ok(CastCommand::SetVolume(_)) => {}
            Ok(CastCommand::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = airplay_post(device.ip, device.port, "/stop", "");
                set_cast_state_if_current(&shared, &session_gen, my_gen, CastPlaybackState::Stopped);
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if last_poll.elapsed() >= Duration::from_millis(1500) {
            last_poll = Instant::now();
            if let Ok(scrub) = http_get_text(
                &format!("http://{}:{}/scrub", device.ip, device.port),
                Duration::from_millis(700),
            ) {
                for line in scrub.lines() {
                    if let Some(val) = line.strip_prefix("position:") {
                        if let Ok(pos) = val.trim().parse::<f64>() {
                            if session_gen.load(Ordering::SeqCst) == my_gen {
                                let mut s = shared.write().unwrap();
                                s.position_secs = pos.max(0.0);
                                s.position_updated_at = Some(Instant::now());
                            }
                        }
                    }
                }
            }
        }
    }
}

fn airplay_post(ip: Ipv4Addr, port: u16, path: &str, body: &str) -> Result<(), String> {
    let addr = SocketAddr::V4(SocketAddrV4::new(ip, port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_nodelay(true);
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {ip}:{port}\r\nUser-Agent: MediaControl/1.0\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let (status, _) = read_http_response(stream)?;
    if !status.contains(" 200 ") && !status.contains(" 204 ") {
        return Err(status);
    }
    Ok(())
}

fn set_cast_state_if_current(
    shared: &Arc<RwLock<CastShared>>,
    session_gen: &AtomicU64,
    my_gen: u64,
    state: CastPlaybackState,
) {
    if session_gen.load(Ordering::SeqCst) == my_gen {
        shared.write().unwrap().state = state;
    }
}

fn update_cast_pos_and_state_if_current(
    shared: &Arc<RwLock<CastShared>>,
    session_gen: &AtomicU64,
    my_gen: u64,
    pos: f64,
    state: CastPlaybackState,
) {
    if session_gen.load(Ordering::SeqCst) == my_gen {
        let mut s = shared.write().unwrap();
        s.position_secs = pos.max(0.0);
        s.position_updated_at = Some(Instant::now());
        s.state = state;
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subtitles::SubtitleCue;

    #[test]
    fn test_http_range_parser() {
        assert_eq!(parse_http_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_http_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_http_range("bytes=-200", 1000), Some((800, 999)));
        assert_eq!(parse_http_range("bytes=0-5000", 1000), Some((0, 999)));
        assert_eq!(parse_http_range("bytes=1000-", 1000), None);
        assert_eq!(parse_http_range("bytes=500-400", 1000), None);
    }

    #[test]
    fn test_read_http_response_content_length_and_chunked() {
        let cl_resp = b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: keep-alive\r\n\r\nHello WorldEXTRA_TRAILING";
        let (st, body) = read_http_response(&cl_resp[..]).expect("parse content-length");
        assert!(st.contains("200 OK"));
        assert_eq!(body, "Hello World");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nCineR\r\n3\r\nust\r\n0\r\n\r\n";
        let (st2, body2) = read_http_response(&chunked[..]).expect("parse chunked");
        assert!(st2.contains("200 OK"));
        assert_eq!(body2, "CineRust");
    }

    #[test]
    fn test_castv2_protobuf_roundtrip() {
        let orig = CastV2Message {
            source_id: "sender-cinerust".into(),
            destination_id: "receiver-0".into(),
            namespace: "urn:x-cast:com.google.cast.receiver".into(),
            payload_utf8: r#"{"type":"LAUNCH","appId":"CC1AD845","requestId":1}"#.into(),
        };
        let encoded = orig.encode_protobuf();
        let decoded = CastV2Message::decode_protobuf(&encoded).expect("decode CastV2Message");
        assert_eq!(decoded, orig);

        // Verify transparent subtitle style enforces alpha-00 background & window
        let style = cast_transparent_text_track_style();
        assert_eq!(style["backgroundColor"], "#00000000");
        assert_eq!(style["windowType"], "NONE");
        assert_eq!(style["windowColor"], "#00000000");
        assert_eq!(style["edgeType"], "OUTLINE");
    }

    #[test]
    fn test_upnp_dlna_xml_parser() {
        let xml = r#"<root><device>
            <friendlyName>Living Room OLED TV</friendlyName>
            <manufacturer>LG Electronics</manufacturer>
            <modelName>OLED55C3</modelName>
            <UDN>uuid:1234-5678</UDN>
            <serviceList>
                <service>
                    <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
                    <controlURL>/upnp/control/AVTransport1</controlURL>
                </service>
                <service>
                    <serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
                    <controlURL>/upnp/control/RenderingControl1</controlURL>
                </service>
            </serviceList>
        </device></root>"#;

        let dev = parse_upnp_device_xml(
            "http://192.168.1.44:1400/xml/device_description.xml",
            Ipv4Addr::new(192, 168, 1, 44),
            xml,
        )
        .expect("parse UPnP XML");
        assert_eq!(dev.name, "Living Room OLED TV");
        assert_eq!(dev.model, "LG Electronics OLED55C3");
        assert_eq!(
            dev.av_transport_url.as_deref(),
            Some("http://192.168.1.44:1400/upnp/control/AVTransport1")
        );
        assert_eq!(
            dev.rendering_control_url.as_deref(),
            Some("http://192.168.1.44:1400/upnp/control/RenderingControl1")
        );
    }

    #[test]
    fn test_mdns_googlecast_packet_parser() {
        let mut pkt = vec![0u8; 12];
        pkt[2] = 0x84;
        pkt[7] = 4;

        let push_name = |buf: &mut Vec<u8>, name: &str| {
            for label in name.split('.') {
                buf.push(label.len() as u8);
                buf.extend_from_slice(label.as_bytes());
            }
            buf.push(0);
        };

        push_name(&mut pkt, "_googlecast._tcp.local");
        pkt.extend_from_slice(&12u16.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&120u32.to_be_bytes());
        let mut rdata = Vec::new();
        push_name(&mut rdata, "LivingRoom._googlecast._tcp.local");
        pkt.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        pkt.extend_from_slice(&rdata);

        push_name(&mut pkt, "LivingRoom._googlecast._tcp.local");
        pkt.extend_from_slice(&33u16.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&120u32.to_be_bytes());
        let mut srv = vec![0, 0, 0, 0];
        srv.extend_from_slice(&8009u16.to_be_bytes());
        push_name(&mut srv, "cast-host.local");
        pkt.extend_from_slice(&(srv.len() as u16).to_be_bytes());
        pkt.extend_from_slice(&srv);

        push_name(&mut pkt, "LivingRoom._googlecast._tcp.local");
        pkt.extend_from_slice(&16u16.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&120u32.to_be_bytes());
        let mut txt = Vec::new();
        for kv in ["fn=Bedroom Chromecast", "md=Chromecast Ultra"] {
            txt.push(kv.len() as u8);
            txt.extend_from_slice(kv.as_bytes());
        }
        pkt.extend_from_slice(&(txt.len() as u16).to_be_bytes());
        pkt.extend_from_slice(&txt);

        push_name(&mut pkt, "cast-host.local");
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&120u32.to_be_bytes());
        pkt.extend_from_slice(&4u16.to_be_bytes());
        pkt.extend_from_slice(&[192, 168, 1, 77]);

        let devices = parse_mdns_response(&pkt, None);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "Bedroom Chromecast");
        assert_eq!(devices[0].model, "Chromecast Ultra");
        assert_eq!(devices[0].ip, Ipv4Addr::new(192, 168, 1, 77));
        assert_eq!(devices[0].port, 8009);
        assert_eq!(devices[0].protocol, CastProtocol::GoogleCast);
    }

    #[test]
    fn test_cast_http_keep_alive_range_subtitles_and_live_sync() {
        let mgr = CastManager::new().expect("spawn CastManager HTTP server");
        let tmp = std::env::temp_dir().join("cinerust_cast_http_test.mp4");
        let payload = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        std::fs::write(&tmp, payload).expect("write test payload");

        let sub = SubtitleTrack {
            source_name: "test.srt".into(),
            cues: vec![SubtitleCue {
                start_secs: 1.5,
                end_secs: 4.25,
                text: "Hello Cast TV!".into(),
            }],
        };

        mgr.sync_live_playback(
            Some(&tmp),
            "Test Movie",
            120.0,
            true,
            42.5,
            1.25,
            Some(&sub),
            7,
            500, // +500ms subtitle delay -> cue shifts to 2.0..4.75
            None,
        );

        let port = mgr.server_port;

        // Verify live sync JSON state + Keep-Alive reuse on ONE TCP connection
        let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).expect("connect keepalive");
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let req1 = format!(
            "GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\n"
        );
        s.write_all(req1.as_bytes()).unwrap();
        let (st1, body1) = read_http_response(&mut s).expect("state response");
        assert!(st1.contains("200 OK"));
        let v: serde_json::Value = serde_json::from_str(&body1).expect("parse state json");
        assert_eq!(v["hasMedia"], true);
        assert_eq!(v["title"], "Test Movie");
        assert_eq!(v["playing"], true);
        assert_eq!(v["pts"], 42.5);
        assert_eq!(v["speed"], 1.25);
        assert_eq!(v["subRev"], 7);
        let media_path = v["mediaSrc"].as_str().expect("mediaSrc").to_string();
        let sub_path = v["subSrc"].as_str().expect("subSrc").to_string();

        // Second request on the SAME Keep-Alive TCP socket: byte range!
        let req2 = format!(
            "GET {media_path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nRange: bytes=10-19\r\nConnection: keep-alive\r\n\r\n"
        );
        s.write_all(req2.as_bytes()).unwrap();
        let (st2, body2) = read_http_response(&mut s).expect("range response");
        assert!(st2.contains("206 Partial Content"));
        assert_eq!(body2, "ABCDEFGHIJ");

        // Third request on the SAME Keep-Alive socket: POST /api/control!
        let ctrl_body = r#"{"action":"seek","pts":88.25}"#;
        let req3 = format!(
            "POST /api/control HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ctrl_body}",
            ctrl_body.len()
        );
        s.write_all(req3.as_bytes()).unwrap();
        let (st3, body3) = read_http_response(&mut s).expect("control response");
        assert!(st3.contains("200 OK"));
        assert!(body3.contains("\"ok\":true"));

        match mgr.try_recv_web_control() {
            Some(WebControlEvent::Seek(p)) => assert!((p - 88.25).abs() < 0.01),
            other => panic!("Expected Seek(88.25), got {other:?}"),
        }

        // Verify delayed WebVTT subtitle endpoint
        let vtt_resp = http_get_text(
            &format!("http://127.0.0.1:{port}{sub_path}"),
            Duration::from_secs(2),
        )
        .expect("fetch VTT");
        assert!(vtt_resp.starts_with("WEBVTT"));
        assert!(vtt_resp.contains("00:00:02.000 --> 00:00:04.750"));
        assert!(vtt_resp.contains("Hello Cast TV!"));

        // Verify HTML Web Receiver page
        let html = http_get_text(
            &format!("http://127.0.0.1:{port}/watch"),
            Duration::from_secs(2),
        )
        .expect("fetch /watch");
        assert!(html.contains("CINERUST CAST"));
        assert!(html.contains("/api/state"));

        let _ = std::fs::remove_file(&tmp);
    }
}
