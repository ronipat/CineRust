use std::ffi::c_void;
use std::path::Path;

#[cfg(windows)]
use windows::core::{Interface, GUID, HSTRING, PCSTR, PCWSTR, PROPVARIANT};
#[cfg(windows)]
use windows::Win32::Foundation::{BOOL, FreeLibrary, HMODULE};
#[cfg(windows)]
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFSample, IMFSourceReader,
    MFAudioFormat_AAC, MFAudioFormat_ALAC, MFAudioFormat_DTS, MFAudioFormat_DTS_HD,
    MFAudioFormat_DTS_RAW, MFAudioFormat_Dolby_AC3, MFAudioFormat_Dolby_DDPlus,
    MFAudioFormat_FLAC, MFAudioFormat_Float, MFAudioFormat_MP3, MFAudioFormat_Opus,
    MFAudioFormat_PCM, MFAudioFormat_Vorbis, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video, MFShutdown, MFStartup,
    MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_MJPG,
    MFVideoFormat_NV12, MFVideoFormat_RGB24, MFVideoFormat_RGB32, MFVideoFormat_VP80,
    MFVideoFormat_VP90, MFVideoFormat_YUY2, MFSTARTUP_FULL, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ANY_STREAM,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_MEDIASOURCE, MF_VERSION,
};
#[cfg(windows)]
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW, SetDllDirectoryW};

/// Decoded RGBA video frame ready for post-processing and GPU texture upload.
#[derive(Debug, Clone)]
pub struct DecodedVideoFrame {
    pub width: u32,
    pub height: u32,
    pub pts_secs: f64,
    pub rgba: Vec<u8>,
}

/// Decoded interleaved stereo f32 PCM audio chunk.
#[derive(Debug, Clone)]
pub struct DecodedAudioChunk {
    pub pts_secs: f64,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Result of pulling one packet from the media decoder.
#[derive(Debug)]
pub enum DecodedPacket {
    Video(DecodedVideoFrame),
    Audio(DecodedAudioChunk),
    EndOfStream,
}

/// Negotiated video pixel format produced by Media Foundation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoOutputFormat {
    Rgb32,
    Nv12,
    Yuy2,
}

impl VideoOutputFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rgb32 => "RGB32 (BGRA)",
            Self::Nv12 => "NV12 (4:2:0 Semi-Planar)",
            Self::Yuy2 => "YUY2 (4:2:2 Packed)",
        }
    }
}

/// Negotiated audio PCM format produced by Media Foundation or the FFmpeg audio bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioOutputFormat {
    Float32,
    Pcm16,
    Pcm8,
    CompressedFfmpeg,
}

/// Track descriptor combining Windows Media Foundation stream indices with parsed container metadata.
#[derive(Debug, Clone)]
pub struct StreamTrackInfo {
    pub ordinal: usize,
    pub track_number: u32,
    pub mf_stream_index: Option<u32>,
    pub codec_name: String,
    pub codec_id: String,
    pub language: Option<String>,
    pub name: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
    pub details: String,
}

impl StreamTrackInfo {
    pub fn display_label(&self) -> String {
        let mut parts = vec![format!("Track {}", self.ordinal + 1)];
        if let Some(ref name) = self.name {
            if !name.is_empty() {
                parts.push(format!(": {name}"));
            }
        }
        if let Some(ref lang) = self.language {
            if !lang.is_empty() {
                parts.push(format!(" [{lang}]"));
            }
        }
        if self.is_forced {
            let already = self
                .name
                .as_deref()
                .map(|n| n.to_ascii_lowercase().contains("forced"))
                .unwrap_or(false);
            if !already {
                parts.push(" [Forced]".to_string());
            }
        }
        parts.push(format!(" — {}", self.codec_name));
        if !self.details.is_empty() {
            parts.push(format!(" ({})", self.details));
        }
        parts.concat()
    }
}

/// Stream metadata reported after opening a media file in Windows Media Foundation.
#[derive(Debug, Clone)]
pub struct MediaStreamInfo {
    pub container_format: String,
    pub duration_secs: f64,
    pub has_video: bool,
    pub has_audio: bool,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub native_video_codec: String,
    pub decoded_video_format: String,
    pub native_audio_codec: String,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub audio_bits_per_sample: u16,
    pub video_tracks: Vec<StreamTrackInfo>,
    pub audio_tracks: Vec<StreamTrackInfo>,
    pub subtitle_tracks: Vec<StreamTrackInfo>,
    pub active_video_track: Option<usize>,
    pub active_audio_track: Option<usize>,
}

#[cfg(windows)]
pub struct MfMediaDecoder {
    reader: IMFSourceReader,
    info: MediaStreamInfo,
    video_stream_idx: Option<u32>,
    audio_stream_idx: Option<u32>,
    video_format: VideoOutputFormat,
    video_stride: i32,
    audio_format: AudioOutputFormat,
    ffmpeg_audio: Option<FfmpegAudioDecoder>,
    source_audio_channels: u16,
    source_audio_bits: u16,
    video_eos: bool,
    audio_eos: bool,
    mf_started: bool,
}

#[cfg(windows)]
impl Drop for MfMediaDecoder {
    fn drop(&mut self) {
        if self.mf_started {
            unsafe {
                let _ = MFShutdown();
            }
        }
    }
}

#[cfg(windows)]
impl MfMediaDecoder {
    /// Opens a media file via Windows Media Foundation (`IMFSourceReader`) and negotiates
    /// decoded video (`RGB32`/`NV12`/`YUY2`) and audio (`Float32`/`PCM16`) streams.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_with_selection(path, true, Some(0), Some(0))
    }

    /// Opens only the audio stream (deselecting video decoding) for ultra-fast waveform scanning.
    pub fn open_audio_only(path: &Path) -> Result<Self, String> {
        Self::open_with_selection(path, false, None, Some(0))
    }

    /// Opens a media file selecting specific zero-based video and audio track ordinals (`None` disables).
    pub fn open_with_selection(
        path: &Path,
        decode_video: bool,
        selected_video_ordinal: Option<usize>,
        selected_audio_ordinal: Option<usize>,
    ) -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL)
                .map_err(|e| format!("MFStartup failed: {e}"))?;
        }

        let init_res = unsafe {
            Self::open_inner(
                path,
                decode_video,
                selected_video_ordinal,
                selected_audio_ordinal,
            )
        };
        if init_res.is_err() {
            unsafe {
                let _ = MFShutdown();
            }
        }
        init_res
    }

    unsafe fn open_inner(
        path: &Path,
        decode_video: bool,
        selected_video_ordinal: Option<usize>,
        selected_audio_ordinal: Option<usize>,
    ) -> Result<Self, String> {
        use crate::probe::{probe_media_file, DetectedTrack, DetectedTrackKind};

        let probe_report = probe_media_file(path).ok();
        let container_format = probe_report
            .as_ref()
            .map(|r| r.container_format.clone())
            .unwrap_or_else(|| "Windows Media Foundation Stream".to_string());

        let mut probed_video: Vec<DetectedTrack> = Vec::new();
        let mut probed_audio: Vec<DetectedTrack> = Vec::new();
        let mut probed_sub: Vec<DetectedTrack> = Vec::new();
        if let Some(ref rep) = probe_report {
            for t in &rep.tracks {
                match t.kind {
                    DetectedTrackKind::Video => probed_video.push(t.clone()),
                    DetectedTrackKind::Audio => probed_audio.push(t.clone()),
                    DetectedTrackKind::Subtitle => probed_sub.push(t.clone()),
                }
            }
        }

        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2)
            .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
        if let Some(ref attr) = attrs {
            let _ = attr.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
        }

        let url = HSTRING::from(path.as_os_str());
        let reader = MFCreateSourceReaderFromURL(&url, attrs.as_ref())
            .map_err(|e| format!("Media Foundation failed to open '{}': {e}", path.display()))?;

        // Query container duration from presentation descriptor
        let duration_secs = match reader.GetPresentationAttribute(
            MF_SOURCE_READER_MEDIASOURCE.0 as u32,
            &MF_PD_DURATION,
        ) {
            Ok(pv) => {
                let ticks = u64::try_from(&pv)
                    .ok()
                    .or_else(|| i64::try_from(&pv).ok().map(|v| v.max(0) as u64))
                    .unwrap_or(0);
                ticks as f64 / 10_000_000.0
            }
            Err(_) => probe_report.as_ref().and_then(|r| r.duration_secs).unwrap_or(0.0),
        };

        struct MfVidStream {
            mf_idx: u32,
            codec: String,
            width: u32,
            height: u32,
            fps: f64,
        }
        struct MfAudStream {
            mf_idx: u32,
            codec: String,
            sr: u32,
            ch: u16,
        }

        let mut mf_videos: Vec<MfVidStream> = Vec::new();
        let mut mf_audios: Vec<MfAudStream> = Vec::new();

        // Enumerate all native streams and deselect everything initially
        for idx in 0..32u32 {
            let Ok(native_mt) = reader.GetNativeMediaType(idx, 0) else {
                break;
            };
            let _ = reader.SetStreamSelection(idx, BOOL(0));
            let Ok(major) = native_mt.GetGUID(&MF_MT_MAJOR_TYPE) else {
                continue;
            };
            if major == MFMediaType_Video {
                let codec = native_mt
                    .GetGUID(&MF_MT_SUBTYPE)
                    .map(|g| describe_mf_video_subtype(&g))
                    .unwrap_or_else(|_| "Video".to_string());
                let (mut w, mut h) = (0u32, 0u32);
                if let Ok(packed) = native_mt.GetUINT64(&MF_MT_FRAME_SIZE) {
                    w = (packed >> 32) as u32;
                    h = (packed & 0xFFFF_FFFF) as u32;
                }
                let mut stream_fps = 30.0f64;
                if let Ok(packed_fps) = native_mt.GetUINT64(&MF_MT_FRAME_RATE) {
                    let num = (packed_fps >> 32) as f64;
                    let den = (packed_fps & 0xFFFF_FFFF) as f64;
                    if den > 0.0 && num > 0.0 {
                        stream_fps = num / den;
                    }
                }
                mf_videos.push(MfVidStream {
                    mf_idx: idx,
                    codec,
                    width: w,
                    height: h,
                    fps: stream_fps,
                });
            } else if major == MFMediaType_Audio {
                let codec = native_mt
                    .GetGUID(&MF_MT_SUBTYPE)
                    .map(|g| describe_mf_audio_subtype(&g))
                    .unwrap_or_else(|_| "Audio".to_string());
                let sr = native_mt
                    .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                    .unwrap_or(48000);
                let ch = native_mt
                    .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                    .unwrap_or(2) as u16;
                mf_audios.push(MfAudStream {
                    mf_idx: idx,
                    codec,
                    sr,
                    ch,
                });
            }
        }

        if mf_videos.is_empty() && mf_audios.is_empty() {
            return Err("No playable video or audio streams found in media file".to_string());
        }

        let active_video_track = if decode_video {
            selected_video_ordinal.filter(|&o| o < mf_videos.len())
        } else {
            None
        };
        let active_audio_track = selected_audio_ordinal.filter(|&o| o < mf_audios.len());

        let mut video_stream_idx: Option<u32> = None;
        let mut native_video_codec = "None".to_string();
        let mut width = 0u32;
        let mut height = 0u32;
        let mut fps = 30.0f64;
        let mut video_format = VideoOutputFormat::Rgb32;
        let mut video_stride = 0i32;

        if let Some(v_ord) = active_video_track {
            let mv = &mf_videos[v_ord];
            video_stream_idx = Some(mv.mf_idx);
            let _ = reader.SetStreamSelection(mv.mf_idx, BOOL(1));
            native_video_codec = mv.codec.clone();
            width = mv.width;
            height = mv.height;
            fps = mv.fps;
            let (fmt, w, h, stride) = configure_video_output(&reader, mv.mf_idx)?;
            video_format = fmt;
            if w > 0 && h > 0 {
                width = w;
                height = h;
            }
            video_stride = stride;
        } else if !decode_video && !mf_videos.is_empty() {
            native_video_codec = mf_videos[0].codec.clone();
            width = mf_videos[0].width;
            height = mf_videos[0].height;
            fps = mf_videos[0].fps;
        } else if !mf_videos.is_empty() {
            native_video_codec = "Disabled".to_string();
        }

        let mut audio_stream_idx: Option<u32> = None;
        let mut native_audio_codec = if mf_audios.is_empty() {
            "None".to_string()
        } else {
            "Disabled".to_string()
        };
        let mut audio_format = AudioOutputFormat::Float32;
        let mut audio_sample_rate = 44100u32;
        let mut source_audio_channels = 2u16;
        let mut source_audio_bits = 32u16;
        let mut ffmpeg_audio: Option<FfmpegAudioDecoder> = None;
        let mut final_active_audio = active_audio_track;

        if let Some(a_ord) = active_audio_track {
            let ma = &mf_audios[a_ord];
            audio_stream_idx = Some(ma.mf_idx);
            let _ = reader.SetStreamSelection(ma.mf_idx, BOOL(1));
            native_audio_codec = ma.codec.clone();
            if let Some((fmt, sr, ch, bps, ff_dec)) = configure_audio_output(&reader, ma.mf_idx)? {
                audio_format = fmt;
                audio_sample_rate = sr;
                source_audio_channels = ch;
                source_audio_bits = bps;
                if ff_dec.is_some() {
                    native_audio_codec = format!("{native_audio_codec} [FFmpeg Bridge]");
                }
                ffmpeg_audio = ff_dec;
            } else {
                // Keep video playback functional even if host lacks an audio codec decoder
                let _ = reader.SetStreamSelection(ma.mf_idx, BOOL(0));
                audio_stream_idx = None;
                final_active_audio = None;
                native_audio_codec = format!("{native_audio_codec} (Unsupported on host — Muted)");
            }
        }

        let vid_count = mf_videos.len().max(probed_video.len());
        let mut video_tracks = Vec::with_capacity(vid_count);
        for ord in 0..vid_count {
            let mv = mf_videos.get(ord);
            let pv = probed_video.get(ord);
            let w = mv.map(|m| m.width).filter(|&v| v > 0).or_else(|| pv.and_then(|p| p.width)).unwrap_or(0);
            let h = mv.map(|m| m.height).filter(|&v| v > 0).or_else(|| pv.and_then(|p| p.height)).unwrap_or(0);
            let tr_fps = mv.map(|m| m.fps).filter(|&v| v > 0.0).or_else(|| pv.and_then(|p| p.fps)).unwrap_or(0.0);
            let mut details = String::new();
            if w > 0 && h > 0 {
                details.push_str(&format!("{w}x{h}"));
            }
            if tr_fps > 0.0 {
                if !details.is_empty() {
                    details.push_str(" @ ");
                }
                details.push_str(&format!("{tr_fps:.2} fps"));
            }
            video_tracks.push(StreamTrackInfo {
                ordinal: ord,
                track_number: pv.map(|p| p.track_number).unwrap_or(ord as u32 + 1),
                mf_stream_index: mv.map(|m| m.mf_idx),
                codec_name: mv
                    .map(|m| m.codec.clone())
                    .or_else(|| pv.map(|p| p.codec_name.clone()))
                    .unwrap_or_else(|| "Video".to_string()),
                codec_id: pv.map(|p| p.codec_id.clone()).unwrap_or_default(),
                language: pv.and_then(|p| p.language.clone()),
                name: pv.and_then(|p| p.name.clone()),
                is_default: pv.map(|p| p.is_default).unwrap_or(ord == 0),
                is_forced: pv.map(|p| p.is_forced).unwrap_or(false),
                details,
            });
        }

        let aud_count = mf_audios.len().max(probed_audio.len());
        let mut audio_tracks = Vec::with_capacity(aud_count);
        for ord in 0..aud_count {
            let ma = mf_audios.get(ord);
            let pa = probed_audio.get(ord);
            let sr = pa.and_then(|p| p.sample_rate).or_else(|| ma.map(|m| m.sr)).unwrap_or(48000);
            let ch = pa.and_then(|p| p.channels).or_else(|| ma.map(|m| m.ch)).unwrap_or(2);
            let codec_name = ma
                .map(|m| m.codec.clone())
                .or_else(|| pa.map(|p| p.codec_name.clone()))
                .unwrap_or_else(|| "Audio".to_string());
            audio_tracks.push(StreamTrackInfo {
                ordinal: ord,
                track_number: pa.map(|p| p.track_number).unwrap_or(ord as u32 + 1),
                mf_stream_index: ma.map(|m| m.mf_idx),
                codec_name,
                codec_id: pa.map(|p| p.codec_id.clone()).unwrap_or_default(),
                language: pa.and_then(|p| p.language.clone()),
                name: pa.and_then(|p| p.name.clone()),
                is_default: pa.map(|p| p.is_default).unwrap_or(ord == 0),
                is_forced: pa.map(|p| p.is_forced).unwrap_or(false),
                details: format!("{sr} Hz, {ch} ch"),
            });
        }

        let subtitle_tracks: Vec<StreamTrackInfo> = probed_sub
            .into_iter()
            .enumerate()
            .map(|(ord, ps)| {
                let details = if ps.is_forced {
                    "Forced Embedded".to_string()
                } else if ps.is_default {
                    "Default Embedded".to_string()
                } else {
                    "Embedded".to_string()
                };
                StreamTrackInfo {
                    ordinal: ord,
                    track_number: ps.track_number,
                    mf_stream_index: None,
                    codec_name: ps.codec_name,
                    codec_id: ps.codec_id,
                    language: ps.language,
                    name: ps.name,
                    is_default: ps.is_default,
                    is_forced: ps.is_forced,
                    details,
                }
            })
            .collect();

        let info = MediaStreamInfo {
            container_format,
            duration_secs,
            has_video: video_stream_idx.is_some(),
            has_audio: audio_stream_idx.is_some(),
            width,
            height,
            fps,
            native_video_codec,
            decoded_video_format: if video_stream_idx.is_some() {
                video_format.as_str().to_string()
            } else {
                "N/A".to_string()
            },
            native_audio_codec,
            audio_sample_rate,
            audio_channels: source_audio_channels,
            audio_bits_per_sample: source_audio_bits,
            video_tracks,
            audio_tracks,
            subtitle_tracks,
            active_video_track,
            active_audio_track: final_active_audio,
        };

        Ok(Self {
            reader,
            info,
            video_stream_idx,
            audio_stream_idx,
            video_format,
            video_stride,
            audio_format,
            ffmpeg_audio,
            source_audio_channels,
            source_audio_bits,
            video_eos: video_stream_idx.is_none(),
            audio_eos: audio_stream_idx.is_none(),
            mf_started: true,
        })
    }

    pub fn info(&self) -> &MediaStreamInfo {
        &self.info
    }

    /// Seeks all selected streams to `target_secs` (using `TIME_FORMAT_MEDIA_TIME`).
    pub fn seek_seconds(&mut self, target_secs: f64) -> Result<(), String> {
        let ticks = (target_secs.max(0.0) * 10_000_000.0).round() as i64;
        let pos = PROPVARIANT::from(ticks);
        let guid_null = GUID::zeroed();
        unsafe {
            let _ = self.reader.Flush(MF_SOURCE_READER_ALL_STREAMS.0 as u32);
            self.reader
                .SetCurrentPosition(&guid_null, &pos)
                .map_err(|e| format!("SetCurrentPosition failed: {e}"))?;
        }
        self.video_eos = self.video_stream_idx.is_none();
        self.audio_eos = self.audio_stream_idx.is_none();
        if let Some(ref mut ff) = self.ffmpeg_audio {
            ff.flush();
        }
        Ok(())
    }

    /// Pulls and decodes the next available video frame or audio chunk.
    pub fn read_next_packet(&mut self) -> Result<DecodedPacket, String> {
        loop {
            if self.video_eos && self.audio_eos {
                return Ok(DecodedPacket::EndOfStream);
            }

            let mut actual_idx = 0u32;
            let mut flags = 0u32;
            let mut timestamp_100ns = 0i64;
            let mut sample: Option<IMFSample> = None;

            unsafe {
                self.reader
                    .ReadSample(
                        MF_SOURCE_READER_ANY_STREAM.0 as u32,
                        0,
                        Some(&mut actual_idx),
                        Some(&mut flags),
                        Some(&mut timestamp_100ns),
                        Some(&mut sample),
                    )
                    .map_err(|e| format!("ReadSample failed: {e}"))?;
            }

            if (flags & MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                return Err("Media Foundation stream decoder reported MF_SOURCE_READERF_ERROR".to_string());
            }

            if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                unsafe {
                    self.refresh_stream_type(actual_idx);
                }
            }

            let is_eos = (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0;
            if is_eos {
                if Some(actual_idx) == self.video_stream_idx {
                    self.video_eos = true;
                } else if Some(actual_idx) == self.audio_stream_idx {
                    self.audio_eos = true;
                }
            }

            let Some(sample) = sample else {
                if self.video_eos && self.audio_eos {
                    return Ok(DecodedPacket::EndOfStream);
                }
                continue;
            };

            let pts_secs = (timestamp_100ns.max(0) as f64) / 10_000_000.0;

            if Some(actual_idx) == self.video_stream_idx {
                let frame = unsafe {
                    decode_video_sample(
                        &sample,
                        self.info.width,
                        self.info.height,
                        self.video_format,
                        self.video_stride,
                        pts_secs,
                    )?
                };
                return Ok(DecodedPacket::Video(frame));
            } else if Some(actual_idx) == self.audio_stream_idx {
                let chunk = unsafe {
                    decode_audio_sample(
                        &sample,
                        self.info.audio_sample_rate,
                        self.source_audio_channels,
                        self.source_audio_bits,
                        self.audio_format,
                        self.ffmpeg_audio.as_mut(),
                        pts_secs,
                    )?
                };
                if chunk.samples.is_empty() {
                    continue;
                }
                self.info.audio_sample_rate = chunk.sample_rate;
                return Ok(DecodedPacket::Audio(chunk));
            }
        }
    }

    unsafe fn refresh_stream_type(&mut self, stream_idx: u32) {
        let Ok(mt) = self.reader.GetCurrentMediaType(stream_idx) else {
            return;
        };
        if Some(stream_idx) == self.video_stream_idx {
            if let Ok(sub) = mt.GetGUID(&MF_MT_SUBTYPE) {
                self.video_format = if sub == MFVideoFormat_NV12 {
                    VideoOutputFormat::Nv12
                } else if sub == MFVideoFormat_YUY2 {
                    VideoOutputFormat::Yuy2
                } else {
                    VideoOutputFormat::Rgb32
                };
                self.info.decoded_video_format = self.video_format.as_str().to_string();
            }
            if let Ok(sz) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
                self.info.width = (sz >> 32) as u32;
                self.info.height = (sz & 0xFFFF_FFFF) as u32;
            }
            if let Ok(stride) = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
                self.video_stride = stride as i32;
            }
        } else if Some(stream_idx) == self.audio_stream_idx {
            if let Ok(sr) = mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) {
                self.info.audio_sample_rate = sr;
            }
            if let Ok(ch) = mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) {
                self.source_audio_channels = ch as u16;
                self.info.audio_channels = ch as u16;
            }
            if let Ok(bps) = mt.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) {
                self.source_audio_bits = bps as u16;
                self.info.audio_bits_per_sample = bps as u16;
            }
        }
    }
}

#[cfg(windows)]
unsafe fn configure_video_output(
    reader: &IMFSourceReader,
    stream_idx: u32,
) -> Result<(VideoOutputFormat, u32, u32, i32), String> {
    let candidates = [
        (MFVideoFormat_RGB32, VideoOutputFormat::Rgb32),
        (MFVideoFormat_NV12, VideoOutputFormat::Nv12),
        (MFVideoFormat_YUY2, VideoOutputFormat::Yuy2),
    ];

    let mut chosen = VideoOutputFormat::Rgb32;
    let mut configured = false;

    for (guid, fmt) in candidates {
        let mt = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType failed: {e}"))?;
        let _ = mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
        let _ = mt.SetGUID(&MF_MT_SUBTYPE, &guid);
        if reader.SetCurrentMediaType(stream_idx, None, &mt).is_ok() {
            chosen = fmt;
            configured = true;
            break;
        }
    }

    if !configured {
        return Err("Unable to negotiate RGB32, NV12, or YUY2 decoded video format".to_string());
    }

    let cur = reader
        .GetCurrentMediaType(stream_idx)
        .map_err(|e| format!("GetCurrentMediaType(video) failed: {e}"))?;

    let (width, height) = match cur.GetUINT64(&MF_MT_FRAME_SIZE) {
        Ok(sz) => ((sz >> 32) as u32, (sz & 0xFFFF_FFFF) as u32),
        Err(_) => (0, 0),
    };

    let default_stride = match cur.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
        Ok(s) => s as i32,
        Err(_) => match chosen {
            VideoOutputFormat::Rgb32 => (width * 4) as i32,
            VideoOutputFormat::Nv12 => width as i32,
            VideoOutputFormat::Yuy2 => (width * 2) as i32,
        },
    };

    Ok((chosen, width, height, default_stride))
}

#[cfg(windows)]
pub(crate) unsafe fn configure_audio_output(
    reader: &IMFSourceReader,
    stream_idx: u32,
) -> Result<Option<(AudioOutputFormat, u32, u16, u16, Option<FfmpegAudioDecoder>)>, String> {
    let candidates = [
        (MFAudioFormat_Float, AudioOutputFormat::Float32),
        (MFAudioFormat_PCM, AudioOutputFormat::Pcm16),
    ];

    let mut chosen = AudioOutputFormat::Float32;
    let mut configured = false;

    for (guid, fmt) in candidates {
        let mt = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType failed: {e}"))?;
        let _ = mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio);
        let _ = mt.SetGUID(&MF_MT_SUBTYPE, &guid);
        if reader.SetCurrentMediaType(stream_idx, None, &mt).is_ok() {
            chosen = fmt;
            configured = true;
            break;
        }
    }

    if !configured {
        // Fallback to native compressed stream packets + dynamic FFmpeg bridge (E-AC-3, AC-3, DTS, etc.)
        let Ok(native_mt) = reader.GetNativeMediaType(stream_idx, 0) else {
            return Ok(None);
        };
        let _ = reader.SetCurrentMediaType(stream_idx, None, &native_mt);
        let sub = native_mt.GetGUID(&MF_MT_SUBTYPE).unwrap_or(GUID::zeroed());
        let sr = native_mt
            .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
            .unwrap_or(48000);
        let ch = native_mt
            .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
            .unwrap_or(6) as u16;

        return match FfmpegAudioDecoder::open_for_guid(&sub) {
            Ok(ff_dec) => Ok(Some((
                AudioOutputFormat::CompressedFfmpeg,
                sr,
                ch.max(1),
                32,
                Some(ff_dec),
            ))),
            Err(_) => Ok(None),
        };
    }

    let cur = reader
        .GetCurrentMediaType(stream_idx)
        .map_err(|e| format!("GetCurrentMediaType(audio) failed: {e}"))?;

    let sub = cur.GetGUID(&MF_MT_SUBTYPE).unwrap_or(MFAudioFormat_PCM);
    let sr = cur.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(44100);
    let ch = cur.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(2) as u16;
    let bps = cur.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(16) as u16;

    let actual_fmt = if sub == MFAudioFormat_Float {
        AudioOutputFormat::Float32
    } else if bps <= 8 {
        AudioOutputFormat::Pcm8
    } else {
        let _ = chosen;
        AudioOutputFormat::Pcm16
    };

    Ok(Some((actual_fmt, sr, ch.max(1), bps, None)))
}

#[cfg(windows)]
unsafe fn decode_video_sample(
    sample: &IMFSample,
    width: u32,
    height: u32,
    format: VideoOutputFormat,
    default_stride: i32,
    pts_secs: f64,
) -> Result<DecodedVideoFrame, String> {
    if width == 0 || height == 0 {
        return Err("Video frame has zero width or height".to_string());
    }
    let media_buf = sample
        .ConvertToContiguousBuffer()
        .map_err(|e| format!("ConvertToContiguousBuffer failed: {e}"))?;

    let mut rgba = vec![0u8; (width * height * 4) as usize];

    if let Ok(buf2d) = media_buf.cast::<IMF2DBuffer>() {
        let mut scanline0: *mut u8 = std::ptr::null_mut();
        let mut pitch: i32 = 0;
        if buf2d.Lock2D(&mut scanline0, &mut pitch).is_ok() {
            convert_locked_video_planes(
                scanline0,
                pitch as isize,
                usize::MAX,
                width,
                height,
                format,
                &mut rgba,
            );
            let _ = buf2d.Unlock2D();
            return Ok(DecodedVideoFrame {
                width,
                height,
                pts_secs,
                rgba,
            });
        }
    }

    let mut data_ptr: *mut u8 = std::ptr::null_mut();
    let mut max_len = 0u32;
    let mut cur_len = 0u32;
    media_buf
        .Lock(&mut data_ptr, Some(&mut max_len), Some(&mut cur_len))
        .map_err(|e| format!("IMFMediaBuffer::Lock failed: {e}"))?;

    let pitch = if default_stride != 0 {
        default_stride as isize
    } else {
        match format {
            VideoOutputFormat::Rgb32 => (width * 4) as isize,
            VideoOutputFormat::Nv12 => width as isize,
            VideoOutputFormat::Yuy2 => (width * 2) as isize,
        }
    };

    let scanline0 = if pitch < 0 {
        let abs_pitch = (-pitch) as usize;
        let needed = abs_pitch.saturating_mul((height - 1) as usize);
        if (cur_len as usize) > needed {
            data_ptr.add(needed)
        } else {
            data_ptr
        }
    } else {
        data_ptr
    };

    convert_locked_video_planes(
        scanline0,
        pitch,
        cur_len as usize,
        width,
        height,
        format,
        &mut rgba,
    );

    let _ = media_buf.Unlock();
    Ok(DecodedVideoFrame {
        width,
        height,
        pts_secs,
        rgba,
    })
}

unsafe fn convert_locked_video_planes(
    scanline0: *const u8,
    pitch: isize,
    total_len: usize,
    width: u32,
    height: u32,
    format: VideoOutputFormat,
    rgba_out: &mut [u8],
) {
    let w = width as usize;
    let h = height as usize;

    match format {
        VideoOutputFormat::Rgb32 => {
            for y in 0..h {
                let row_ptr = scanline0.offset(y as isize * pitch);
                let row = std::slice::from_raw_parts(row_ptr, w * 4);
                let dst_off = y * w * 4;
                for x in 0..w {
                    let s = x * 4;
                    let d = dst_off + x * 4;
                    // Windows RGB32 in memory is [B, G, R, X]
                    rgba_out[d] = row[s + 2];
                    rgba_out[d + 1] = row[s + 1];
                    rgba_out[d + 2] = row[s];
                    rgba_out[d + 3] = 255;
                }
            }
        }
        VideoOutputFormat::Nv12 => {
            let abs_pitch = pitch.unsigned_abs().max(w);
            let uv_base = if pitch >= 0 {
                scanline0.add(abs_pitch * h)
            } else {
                scanline0.offset(h as isize * pitch)
            };
            let max_uv_rows = if total_len == usize::MAX {
                h / 2
            } else {
                total_len.saturating_sub(abs_pitch * h) / abs_pitch
            };
            for y in 0..h {
                let y_row = std::slice::from_raw_parts(scanline0.offset(y as isize * pitch), w);
                let uv_idx = (y / 2).min(max_uv_rows.saturating_sub(1));
                let uv_row = std::slice::from_raw_parts(uv_base.add(uv_idx * abs_pitch), w);
                let dst_off = y * w * 4;
                for x in 0..w {
                    let yy = y_row[x];
                    let uv_pair = (x & !1).min(w.saturating_sub(2));
                    let cb = uv_row[uv_pair];
                    let cr = uv_row[uv_pair + 1];
                    let [r, g, b] = ycbcr_bt709_to_rgb(yy, cb, cr);
                    let d = dst_off + x * 4;
                    rgba_out[d] = r;
                    rgba_out[d + 1] = g;
                    rgba_out[d + 2] = b;
                    rgba_out[d + 3] = 255;
                }
            }
        }
        VideoOutputFormat::Yuy2 => {
            for y in 0..h {
                let row = std::slice::from_raw_parts(scanline0.offset(y as isize * pitch), w * 2);
                let dst_off = y * w * 4;
                let mut x = 0usize;
                while x + 1 < w {
                    let s = x * 2;
                    let y0 = row[s];
                    let cb = row[s + 1];
                    let y1 = row[s + 2];
                    let cr = row[s + 3];
                    let [r0, g0, b0] = ycbcr_bt709_to_rgb(y0, cb, cr);
                    let [r1, g1, b1] = ycbcr_bt709_to_rgb(y1, cb, cr);
                    let d0 = dst_off + x * 4;
                    rgba_out[d0] = r0;
                    rgba_out[d0 + 1] = g0;
                    rgba_out[d0 + 2] = b0;
                    rgba_out[d0 + 3] = 255;
                    let d1 = d0 + 4;
                    rgba_out[d1] = r1;
                    rgba_out[d1 + 1] = g1;
                    rgba_out[d1 + 2] = b1;
                    rgba_out[d1 + 3] = 255;
                    x += 2;
                }
            }
        }
    }
}

#[inline]
fn ycbcr_bt709_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let c = y as f32 - 16.0;
    let d = cb as f32 - 128.0;
    let e = cr as f32 - 128.0;
    let r = (1.1644 * c + 1.7927 * e).round().clamp(0.0, 255.0) as u8;
    let g = (1.1644 * c - 0.2132 * d - 0.5329 * e)
        .round()
        .clamp(0.0, 255.0) as u8;
    let b = (1.1644 * c + 2.1124 * d).round().clamp(0.0, 255.0) as u8;
    [r, g, b]
}

#[cfg(windows)]
pub(crate) unsafe fn decode_audio_sample(
    sample: &IMFSample,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    format: AudioOutputFormat,
    ffmpeg_audio: Option<&mut FfmpegAudioDecoder>,
    pts_secs: f64,
) -> Result<DecodedAudioChunk, String> {
    let media_buf = sample
        .ConvertToContiguousBuffer()
        .map_err(|e| format!("Audio ConvertToContiguousBuffer failed: {e}"))?;

    let mut data_ptr: *mut u8 = std::ptr::null_mut();
    let mut max_len = 0u32;
    let mut cur_len = 0u32;
    media_buf
        .Lock(&mut data_ptr, Some(&mut max_len), Some(&mut cur_len))
        .map_err(|e| format!("Audio IMFMediaBuffer::Lock failed: {e}"))?;

    let raw = std::slice::from_raw_parts(data_ptr, cur_len as usize);

    if format == AudioOutputFormat::CompressedFfmpeg {
        let decoded = if let Some(ff) = ffmpeg_audio {
            ff.decode_packet(raw, sample_rate)
        } else {
            Ok((Vec::new(), sample_rate))
        };
        let _ = media_buf.Unlock();
        let (stereo, actual_sr) = decoded?;
        return Ok(DecodedAudioChunk {
            pts_secs,
            sample_rate: actual_sr.max(8000),
            channels: 2,
            samples: stereo,
        });
    }

    let ch = (channels as usize).max(1);
    let mut mono_or_multi: Vec<f32> = Vec::new();

    match format {
        AudioOutputFormat::Float32 => {
            let count = raw.len() / 4;
            mono_or_multi.reserve(count);
            for chunk in raw.chunks_exact(4) {
                let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                mono_or_multi.push(if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 });
            }
        }
        AudioOutputFormat::Pcm16 => {
            let _ = bits_per_sample;
            let count = raw.len() / 2;
            mono_or_multi.reserve(count);
            for chunk in raw.chunks_exact(2) {
                let s = i16::from_le_bytes([chunk[0], chunk[1]]);
                mono_or_multi.push(s as f32 / 32768.0);
            }
        }
        AudioOutputFormat::Pcm8 => {
            mono_or_multi.reserve(raw.len());
            for &b in raw {
                mono_or_multi.push((b as f32 - 128.0) / 128.0);
            }
        }
        AudioOutputFormat::CompressedFfmpeg => unreachable!(),
    }

    let _ = media_buf.Unlock();

    // Normalize any channel layout into interleaved Stereo [L, R]
    let frames = mono_or_multi.len() / ch;
    let mut stereo = Vec::with_capacity(frames * 2);
    for f in 0..frames {
        let base = f * ch;
        let l = mono_or_multi[base];
        let r = if ch >= 2 { mono_or_multi[base + 1] } else { l };
        stereo.push(l);
        stereo.push(r);
    }

    Ok(DecodedAudioChunk {
        pts_secs,
        sample_rate,
        channels: 2,
        samples: stereo,
    })
}

#[cfg(windows)]
pub(crate) struct FfmpegAudioDecoder {
    avcodec_mod: HMODULE,
    avutil_mod: HMODULE,
    ctx: *mut c_void,
    pkt: *mut c_void,
    frame: *mut c_void,
    avcodec_free_context: unsafe extern "C" fn(*mut *mut c_void),
    avcodec_flush_buffers: unsafe extern "C" fn(*mut c_void),
    avcodec_send_packet: unsafe extern "C" fn(*mut c_void, *const c_void) -> i32,
    avcodec_receive_frame: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32,
    av_packet_free: unsafe extern "C" fn(*mut *mut c_void),
    av_new_packet: unsafe extern "C" fn(*mut c_void, i32) -> i32,
    av_packet_unref: unsafe extern "C" fn(*mut c_void),
    av_frame_free: unsafe extern "C" fn(*mut *mut c_void),
    av_frame_unref: unsafe extern "C" fn(*mut c_void),
}

#[cfg(windows)]
impl FfmpegAudioDecoder {
    unsafe fn load_symbol<T>(module: HMODULE, name: &[u8]) -> Result<T, String> {
        let ptr = GetProcAddress(module, PCSTR(name.as_ptr()))
            .ok_or_else(|| format!("Missing FFmpeg symbol {:?}", String::from_utf8_lossy(name)))?;
        Ok(std::mem::transmute_copy(&ptr))
    }

    unsafe fn open_for_guid(sub: &GUID) -> Result<Self, String> {
        let codec_name: &'static [u8] = if *sub == MFAudioFormat_Dolby_DDPlus {
            b"eac3\0"
        } else if *sub == MFAudioFormat_Dolby_AC3 {
            b"ac3\0"
        } else if *sub == MFAudioFormat_DTS
            || *sub == MFAudioFormat_DTS_HD
            || *sub == MFAudioFormat_DTS_RAW
        {
            b"dca\0"
        } else if *sub == MFAudioFormat_Opus {
            b"opus\0"
        } else if *sub == MFAudioFormat_Vorbis {
            b"vorbis\0"
        } else if *sub == MFAudioFormat_FLAC {
            b"flac\0"
        } else if *sub == MFAudioFormat_ALAC {
            b"alac\0"
        } else if *sub == MFAudioFormat_AAC {
            b"aac\0"
        } else if *sub == MFAudioFormat_MP3 {
            b"mp3\0"
        } else {
            return Err("Unsupported compressed audio GUID for FFmpeg bridge".to_string());
        };

        let (avcodec_mod, avutil_mod) = Self::load_ffmpeg_dlls()?;

        let avcodec_find_decoder_by_name: unsafe extern "C" fn(*const u8) -> *const c_void =
            Self::load_symbol(avcodec_mod, b"avcodec_find_decoder_by_name\0")?;
        let avcodec_alloc_context3: unsafe extern "C" fn(*const c_void) -> *mut c_void =
            Self::load_symbol(avcodec_mod, b"avcodec_alloc_context3\0")?;
        let avcodec_open2: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> i32 =
            Self::load_symbol(avcodec_mod, b"avcodec_open2\0")?;
        let avcodec_free_context: unsafe extern "C" fn(*mut *mut c_void) =
            Self::load_symbol(avcodec_mod, b"avcodec_free_context\0")?;
        let avcodec_flush_buffers: unsafe extern "C" fn(*mut c_void) =
            Self::load_symbol(avcodec_mod, b"avcodec_flush_buffers\0")?;
        let avcodec_send_packet: unsafe extern "C" fn(*mut c_void, *const c_void) -> i32 =
            Self::load_symbol(avcodec_mod, b"avcodec_send_packet\0")?;
        let avcodec_receive_frame: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32 =
            Self::load_symbol(avcodec_mod, b"avcodec_receive_frame\0")?;
        let av_packet_alloc: unsafe extern "C" fn() -> *mut c_void =
            Self::load_symbol(avcodec_mod, b"av_packet_alloc\0")?;
        let av_packet_free: unsafe extern "C" fn(*mut *mut c_void) =
            Self::load_symbol(avcodec_mod, b"av_packet_free\0")?;
        let av_new_packet: unsafe extern "C" fn(*mut c_void, i32) -> i32 =
            Self::load_symbol(avcodec_mod, b"av_new_packet\0")?;
        let av_packet_unref: unsafe extern "C" fn(*mut c_void) =
            Self::load_symbol(avcodec_mod, b"av_packet_unref\0")?;

        let av_frame_alloc: unsafe extern "C" fn() -> *mut c_void =
            Self::load_symbol(avutil_mod, b"av_frame_alloc\0")?;
        let av_frame_free: unsafe extern "C" fn(*mut *mut c_void) =
            Self::load_symbol(avutil_mod, b"av_frame_free\0")?;
        let av_frame_unref: unsafe extern "C" fn(*mut c_void) =
            Self::load_symbol(avutil_mod, b"av_frame_unref\0")?;

        let codec = avcodec_find_decoder_by_name(codec_name.as_ptr());
        if codec.is_null() {
            return Err("FFmpeg decoder not found".to_string());
        }
        let ctx = avcodec_alloc_context3(codec);
        if ctx.is_null() {
            return Err("avcodec_alloc_context3 returned null".to_string());
        }
        if avcodec_open2(ctx, codec, std::ptr::null_mut()) < 0 {
            let mut ctx_ptr = ctx;
            avcodec_free_context(&mut ctx_ptr);
            return Err("avcodec_open2 failed".to_string());
        }

        let pkt = av_packet_alloc();
        let frame = av_frame_alloc();
        if pkt.is_null() || frame.is_null() {
            if !pkt.is_null() {
                let mut p = pkt;
                av_packet_free(&mut p);
            }
            if !frame.is_null() {
                let mut f = frame;
                av_frame_free(&mut f);
            }
            let mut ctx_ptr = ctx;
            avcodec_free_context(&mut ctx_ptr);
            return Err("Failed to allocate AVPacket/AVFrame".to_string());
        }

        Ok(Self {
            avcodec_mod,
            avutil_mod,
            ctx,
            pkt,
            frame,
            avcodec_free_context,
            avcodec_flush_buffers,
            avcodec_send_packet,
            avcodec_receive_frame,
            av_packet_free,
            av_new_packet,
            av_packet_unref,
            av_frame_free,
            av_frame_unref,
        })
    }

    unsafe fn load_ffmpeg_dlls() -> Result<(HMODULE, HMODULE), String> {
        let c_name = HSTRING::from("avcodec-61.dll");
        let u_name = HSTRING::from("avutil-59.dll");
        if let (Ok(c), Ok(u)) = (LoadLibraryW(&c_name), LoadLibraryW(&u_name)) {
            return Ok((c, u));
        }

        let candidate_dirs = [
            "C:\\Program Files\\AMD\\CNext\\CNext",
            "C:\\ffmpeg\\bin",
        ];
        for dir in candidate_dirs {
            let dll_path = Path::new(dir).join("avcodec-61.dll");
            if dll_path.exists() {
                let _ = SetDllDirectoryW(&HSTRING::from(dir));
                let u_res = LoadLibraryW(&u_name);
                let c_res = LoadLibraryW(&c_name);
                let _ = SetDllDirectoryW(PCWSTR::null());
                if let (Ok(c), Ok(u)) = (c_res, u_res) {
                    return Ok((c, u));
                }
            }
        }
        Err("avcodec-61.dll / avutil-59.dll not found on host".to_string())
    }

    pub(crate) fn flush(&mut self) {
        unsafe {
            (self.avcodec_flush_buffers)(self.ctx);
        }
    }

    unsafe fn decode_packet(
        &mut self,
        packet_bytes: &[u8],
        fallback_sr: u32,
    ) -> Result<(Vec<f32>, u32), String> {
        if packet_bytes.is_empty() {
            return Ok((Vec::new(), fallback_sr));
        }
        if (self.av_new_packet)(self.pkt, packet_bytes.len() as i32) < 0 {
            return Err("av_new_packet failed".to_string());
        }
        let dst_ptr = *(self.pkt.byte_add(24) as *const *mut u8);
        if !dst_ptr.is_null() {
            std::ptr::copy_nonoverlapping(packet_bytes.as_ptr(), dst_ptr, packet_bytes.len());
        }
        let send_res = (self.avcodec_send_packet)(self.ctx, self.pkt);
        (self.av_packet_unref)(self.pkt);
        if send_res < 0 {
            return Ok((Vec::new(), fallback_sr));
        }

        let mut stereo_out = Vec::new();
        let mut actual_sr = fallback_sr;

        while (self.avcodec_receive_frame)(self.ctx, self.frame) == 0 {
            let nb_samples = *(self.frame.byte_add(112) as *const i32);
            let fmt = *(self.frame.byte_add(116) as *const i32);
            let sr = *(self.frame.byte_add(192) as *const i32);
            let ch = *(self.frame.byte_add(412) as *const i32);
            if sr > 0 {
                actual_sr = sr as u32;
            }
            if nb_samples > 0 && ch > 0 {
                downmix_avframe_to_stereo(
                    self.frame,
                    nb_samples as usize,
                    fmt,
                    (ch as usize).min(8),
                    &mut stereo_out,
                );
            }
            (self.av_frame_unref)(self.frame);
        }

        Ok((stereo_out, actual_sr))
    }
}

#[cfg(windows)]
impl Drop for FfmpegAudioDecoder {
    fn drop(&mut self) {
        unsafe {
            (self.av_packet_free)(&mut self.pkt);
            (self.av_frame_free)(&mut self.frame);
            (self.avcodec_free_context)(&mut self.ctx);
            let _ = FreeLibrary(self.avcodec_mod);
            let _ = FreeLibrary(self.avutil_mod);
        }
    }
}

unsafe fn downmix_avframe_to_stereo(
    frame_ptr: *const c_void,
    nb_samples: usize,
    fmt: i32,
    ch: usize,
    out: &mut Vec<f32>,
) {
    let data = std::slice::from_raw_parts(frame_ptr as *const *const u8, 8);
    let read_ch = |c: usize, i: usize| -> f32 {
        if c >= ch {
            return 0.0;
        }
        let val = match fmt {
            // AV_SAMPLE_FMT_FLTP = 8
            8 => {
                if data[c].is_null() {
                    0.0
                } else {
                    *(data[c] as *const f32).add(i)
                }
            }
            // AV_SAMPLE_FMT_FLT = 3
            3 => {
                if data[0].is_null() {
                    0.0
                } else {
                    *(data[0] as *const f32).add(i * ch + c)
                }
            }
            // AV_SAMPLE_FMT_S16P = 6
            6 => {
                if data[c].is_null() {
                    0.0
                } else {
                    *(data[c] as *const i16).add(i) as f32 / 32768.0
                }
            }
            // AV_SAMPLE_FMT_S16 = 1
            1 => {
                if data[0].is_null() {
                    0.0
                } else {
                    *(data[0] as *const i16).add(i * ch + c) as f32 / 32768.0
                }
            }
            // AV_SAMPLE_FMT_S32P = 7
            7 => {
                if data[c].is_null() {
                    0.0
                } else {
                    *(data[c] as *const i32).add(i) as f32 / 2_147_483_648.0
                }
            }
            // AV_SAMPLE_FMT_S32 = 2
            2 => {
                if data[0].is_null() {
                    0.0
                } else {
                    *(data[0] as *const i32).add(i * ch + c) as f32 / 2_147_483_648.0
                }
            }
            _ => 0.0,
        };
        if val.is_finite() {
            val
        } else {
            0.0
        }
    };

    out.reserve(nb_samples * 2);
    for i in 0..nb_samples {
        let (l, r) = if ch == 1 {
            let m = read_ch(0, i);
            (m, m)
        } else if ch == 2 {
            (read_ch(0, i), read_ch(1, i))
        } else if ch >= 6 {
            // ITU-R BS.775 5.1/7.1 downmix: FL(0), FR(1), FC(2), LFE(3), SL(4), SR(5)
            let fl = read_ch(0, i);
            let fr = read_ch(1, i);
            let fc = read_ch(2, i);
            let sl = read_ch(4, i);
            let sr = read_ch(5, i);
            let (bl, br) = if ch >= 8 {
                (read_ch(6, i), read_ch(7, i))
            } else {
                (0.0, 0.0)
            };
            (
                (fl + 0.7071 * fc + 0.7071 * sl + 0.5 * bl) * 0.7071,
                (fr + 0.7071 * fc + 0.7071 * sr + 0.5 * br) * 0.7071,
            )
        } else {
            let fc = read_ch(2, i);
            (
                (read_ch(0, i) + 0.7071 * fc) * 0.7071,
                (read_ch(1, i) + 0.7071 * fc) * 0.7071,
            )
        };
        out.push(l.clamp(-1.0, 1.0));
        out.push(r.clamp(-1.0, 1.0));
    }
}

#[cfg(windows)]
fn describe_mf_video_subtype(guid: &GUID) -> String {
    if *guid == MFVideoFormat_H264 {
        "H.264 / AVC".to_string()
    } else if *guid == MFVideoFormat_HEVC {
        "H.265 / HEVC".to_string()
    } else if *guid == MFVideoFormat_AV1 {
        "AV1".to_string()
    } else if *guid == MFVideoFormat_VP90 {
        "VP9".to_string()
    } else if *guid == MFVideoFormat_VP80 {
        "VP8".to_string()
    } else if *guid == MFVideoFormat_MJPG {
        "Motion JPEG (MJPEG)".to_string()
    } else if *guid == MFVideoFormat_RGB24 {
        "Uncompressed RGB24 (DIB)".to_string()
    } else if *guid == MFVideoFormat_RGB32 {
        "Uncompressed RGB32".to_string()
    } else if *guid == MFVideoFormat_NV12 {
        "NV12 YUV 4:2:0".to_string()
    } else if *guid == MFVideoFormat_YUY2 {
        "YUY2 YUV 4:2:2".to_string()
    } else {
        fourcc_from_guid(guid)
    }
}

#[cfg(windows)]
fn describe_mf_audio_subtype(guid: &GUID) -> String {
    if *guid == MFAudioFormat_AAC {
        "AAC (MPEG-4 Audio)".to_string()
    } else if *guid == MFAudioFormat_MP3 {
        "MP3 (MPEG Layer-3)".to_string()
    } else if *guid == MFAudioFormat_FLAC {
        "FLAC Lossless".to_string()
    } else if *guid == MFAudioFormat_Opus {
        "Opus".to_string()
    } else if *guid == MFAudioFormat_Vorbis {
        "Vorbis".to_string()
    } else if *guid == MFAudioFormat_Dolby_AC3 {
        "Dolby Digital (AC-3)".to_string()
    } else if *guid == MFAudioFormat_Dolby_DDPlus {
        "Dolby Digital Plus (E-AC-3)".to_string()
    } else if *guid == MFAudioFormat_DTS
        || *guid == MFAudioFormat_DTS_HD
        || *guid == MFAudioFormat_DTS_RAW
    {
        "DTS Surround".to_string()
    } else if *guid == MFAudioFormat_ALAC {
        "Apple Lossless (ALAC)".to_string()
    } else if *guid == MFAudioFormat_PCM {
        "Linear PCM (LPCM)".to_string()
    } else if *guid == MFAudioFormat_Float {
        "IEEE Float PCM".to_string()
    } else {
        fourcc_from_guid(guid)
    }
}

#[cfg(windows)]
fn fourcc_from_guid(guid: &GUID) -> String {
    let bytes = guid.data1.to_le_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        let s: String = bytes.iter().map(|&b| b as char).collect();
        format!("FourCC '{}'", s.trim())
    } else {
        format!("GUID({:08X})", guid.data1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample_gen::ensure_default_samples;
    use std::fs;

    #[test]
    fn test_mf_decode_generated_avi_and_seek() {
        let dir = std::env::temp_dir().join("cinerust_mf_decode_test");
        let _ = fs::remove_dir_all(&dir);
        let samples = ensure_default_samples(&dir).expect("create sample avi");

        let mut decoder = MfMediaDecoder::open(&samples.test_avi_path).expect("open AVI in MF");
        let info = decoder.info().clone();
        assert!(info.has_video);
        assert!(info.has_audio);
        assert_eq!(info.width, 480);
        assert_eq!(info.height, 270);
        assert_eq!(info.audio_sample_rate, 44100);
        assert!(info.duration_secs >= 4.5);

        let mut video_frames = Vec::new();
        let mut audio_chunks = Vec::new();

        for _ in 0..180 {
            match decoder.read_next_packet().expect("read MF packet") {
                DecodedPacket::Video(vf) => {
                    video_frames.push(vf);
                    if video_frames.len() >= 35 && !audio_chunks.is_empty() {
                        break;
                    }
                }
                DecodedPacket::Audio(ac) => audio_chunks.push(ac),
                DecodedPacket::EndOfStream => break,
            }
        }

        assert!(video_frames.len() >= 30, "expected >=30 decoded video frames, got {}", video_frames.len());
        assert!(!audio_chunks.is_empty(), "expected decoded audio chunks");

        let first = &video_frames[0];
        assert_eq!(first.width, 480);
        assert_eq!(first.height, 270);
        assert_eq!(first.rgba.len(), 480 * 270 * 4);
        // Verify non-black RGB content (SMPTE bars exist in top region)
        assert!(first.rgba.chunks_exact(4).any(|px| px[0] > 100 || px[1] > 100 || px[2] > 100));

        // Verify monotonic PTS
        for pair in video_frames.windows(2) {
            assert!(pair[1].pts_secs >= pair[0].pts_secs);
        }

        // Test seeking to 2.0s
        decoder.seek_seconds(2.0).expect("seek to 2.0s");
        let mut seek_pts = None;
        for _ in 0..40 {
            match decoder.read_next_packet().expect("read after seek") {
                DecodedPacket::Video(vf) => {
                    seek_pts = Some(vf.pts_secs);
                    break;
                }
                DecodedPacket::Audio(_) => {}
                DecodedPacket::EndOfStream => break,
            }
        }
        let pts = seek_pts.expect("expected video frame after seek");
        assert!(pts >= 1.5 && pts <= 2.6, "seek landed at unexpected PTS {pts:.3}s");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_mf_decode_eac3_mkv_if_present() {
        let Some(mkv_env) = std::env::var_os("CINERUST_TEST_MKV") else {
            return;
        };
        let mkv = Path::new(&mkv_env);
        if !mkv.exists() {
            return;
        }
        let mut decoder = MfMediaDecoder::open(mkv).expect("open DDP5.1 MKV");
        let info = decoder.info().clone();
        assert!(info.has_video);
        assert!(info.has_audio);
        assert_eq!(info.width, 1920);
        assert!(info.height >= 800 && info.height <= 1080);
        assert!(info.audio_tracks.len() >= 2, "expected multi-audio tracks");
        assert!(info.subtitle_tracks.len() >= 1, "expected embedded subtitle tracks");

        let mut got_video = 0usize;
        let mut got_audio_samples = 0usize;
        let mut max_abs_audio = 0.0f32;
        for _ in 0..240 {
            match decoder.read_next_packet().expect("read MKV packet") {
                DecodedPacket::Video(vf) => {
                    assert_eq!(vf.width, info.width);
                    assert_eq!(vf.height, info.height);
                    got_video += 1;
                }
                DecodedPacket::Audio(ac) => {
                    got_audio_samples += ac.samples.len();
                    for &s in &ac.samples {
                        max_abs_audio = max_abs_audio.max(s.abs());
                    }
                }
                DecodedPacket::EndOfStream => break,
            }
            if got_video >= 5 && got_audio_samples >= 4096 {
                break;
            }
        }
        assert!(got_video >= 1, "expected decoded 1080p video frames");
        assert!(
            got_audio_samples >= 1536,
            "expected decoded E-AC-3 audio samples, got {got_audio_samples}"
        );
        println!(
            "MKV E-AC-3 verified: {}x{} | audio='{}' | frames={} | samples={} | peak={:.4}",
            info.width, info.height, info.native_audio_codec, got_video, got_audio_samples, max_abs_audio
        );
    }
}
