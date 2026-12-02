//! Live Zero-Copy H.264 Video + AAC-LC Stereo Audio Fragmented MP4 (fMP4) Remuxer for LAN Casting.
//!
//! Chromecast Default Media Receiver (`CC1AD845`) and web browsers (`<video>`) cannot software-decode
//! surround codecs like Dolby Digital Plus (`E-AC-3` / `DDP 5.1`), `AC-3`, `DTS`, or `TrueHD`,
//! resulting in silent video playback. This module demuxes the source via Windows Media Foundation
//! (`IMFSourceReader`), copies compressed H.264 video frames untouched (zero video re-encoding),
//! decodes surround audio through CineRust's FFmpeg/MF audio bridge, encodes Stereo AAC-LC via
//! Windows' built-in `CLSID_AACMFTEncoder`, and streams standards-compliant ISO-BMFF Fragmented MP4
//! (`ftyp` + `moov` + `moof`/`mdat`) chunks in real time.

use crate::mf_decoder::MediaStreamInfo;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(windows)]
use crate::mf_decoder::{configure_audio_output, decode_audio_sample, AudioOutputFormat, FfmpegAudioDecoder};
#[cfg(windows)]
use windows::core::{GUID, HSTRING, PROPVARIANT};
#[cfg(windows)]
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSample, IMFSourceReader, IMFTransform, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video, MFShutdown,
    MFStartup, MFVideoFormat_H264, MFSampleExtension_CleanPoint, MFSampleExtension_DecodeTimestamp,
    MFSTARTUP_FULL, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE, MF_MT_USER_DATA,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ANY_STREAM,
    MF_VERSION,
};
#[cfg(windows)]
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};

/// Returns `true` when casting this file should use live H.264-copy + Stereo AAC fMP4 remuxing
/// so Chromecast / Google TV Stick / web browsers get guaranteed audio playback.
pub fn needs_cast_audio_remux(info: &MediaStreamInfo, path: &Path) -> bool {
    if !info.has_audio {
        return false;
    }
    // Currently our zero-copy fMP4 muxer supports H.264/AVC video (or audio-only).
    if info.has_video {
        let vc = info.native_video_codec.to_ascii_lowercase();
        if !vc.contains("h.264") && !vc.contains("avc") && !vc.contains("h264") {
            return false;
        }
    }

    let ac = info.native_audio_codec.to_ascii_lowercase();
    let is_cast_native_audio =
        ac.contains("aac") || ac.contains("mp3") || ac.contains("opus");

    // Surround / non-web codecs (E-AC-3 / DDP 5.1, AC-3, DTS, TrueHD, FLAC, Vorbis, PCM, etc.)
    // MUST be transcoded to Stereo AAC-LC for Chromecast / browser sound!
    if !is_cast_native_audio {
        return true;
    }

    // Even if AAC/MP3/Opus, if the user chose a non-default audio track in a multi-track file,
    // remux so the receiver plays the exact selected audio language!
    if info.audio_tracks.len() > 1 && info.active_audio_track.unwrap_or(0) > 0 {
        return true;
    }

    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // Standard MP4/M4V/WebM with AAC/MP3/Opus can direct-play natively with full byte-range seek
    !matches!(ext.as_str(), "mp4" | "m4v" | "webm" | "mp3" | "m4a" | "aac")
}

/// Quickly probes the exact video keyframe timestamp (in seconds) where `IMFSourceReader`
/// lands when seeking to `target_secs`, so subtitles and remote timeline stay millisecond-aligned.
#[cfg(windows)]
pub fn probe_keyframe_anchor_secs(path: &Path, target_secs: f64) -> f64 {
    if target_secs <= 0.25 {
        return 0.0;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
            return target_secs;
        }
        let anchored = probe_keyframe_anchor_inner(path, target_secs).unwrap_or(target_secs);
        let _ = MFShutdown();
        anchored
    }
}

#[cfg(not(windows))]
pub fn probe_keyframe_anchor_secs(_path: &Path, target_secs: f64) -> f64 {
    target_secs.max(0.0)
}

#[cfg(windows)]
unsafe fn probe_keyframe_anchor_inner(path: &Path, target_secs: f64) -> Option<f64> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 1).ok()?;
    let url = HSTRING::from(path.as_os_str());
    let reader: IMFSourceReader = MFCreateSourceReaderFromURL(&url, &attrs.unwrap()).ok()?;

    let mut v_idx = None;
    for idx in 0u32..32 {
        let Ok(mt) = reader.GetNativeMediaType(idx, 0) else {
            break;
        };
        if mt.GetGUID(&MF_MT_MAJOR_TYPE).ok() == Some(MFMediaType_Video) {
            v_idx = Some(idx);
            break;
        }
    }
    let v_idx = v_idx?;
    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader.SetStreamSelection(v_idx, true).ok()?;

    let pos_100ns = (target_secs.max(0.0) * 10_000_000.0).round() as i64;
    let prop = PROPVARIANT::from(pos_100ns);
    let _ = reader.SetCurrentPosition(&GUID::zeroed(), &prop);

    for _ in 0..90 {
        let mut flags = 0u32;
        let mut ts_100ns = 0i64;
        let mut sample_opt: Option<IMFSample> = None;
        if reader
            .ReadSample(
                v_idx,
                0,
                None,
                Some(&mut flags),
                Some(&mut ts_100ns),
                Some(&mut sample_opt),
            )
            .is_err()
        {
            break;
        }
        if (flags & (MF_SOURCE_READERF_ERROR.0 as u32 | MF_SOURCE_READERF_ENDOFSTREAM.0 as u32)) != 0
        {
            break;
        }
        if let Some(sample) = sample_opt {
            let clean = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            if clean {
                return Some((ts_100ns as f64 / 10_000_000.0).max(0.0));
            }
            if let Ok(buf) = sample.ConvertToContiguousBuffer() {
                let mut ptr = std::ptr::null_mut();
                let mut len = 0u32;
                let mut is_idr = false;
                if buf.Lock(&mut ptr, None, Some(&mut len)).is_ok() {
                    if len > 0 && !ptr.is_null() {
                        let raw = std::slice::from_raw_parts(ptr, len as usize);
                        let nals = split_annexb_nals(raw);
                        is_idr = nals.iter().any(|n| !n.is_empty() && (n[0] & 0x1F) == 5);
                    }
                    let _ = buf.Unlock();
                }
                if is_idr {
                    return Some((ts_100ns as f64 / 10_000_000.0).max(0.0));
                }
            }
        }
    }
    None
}

/// Streams a zero-copy H.264 + live Stereo AAC-LC Fragmented MP4 (`video/mp4`) starting near
/// `start_secs` into `writer`. Stops cleanly when `stop_flag` is set, EOF is reached,
/// `max_duration_secs` (if `Some`) is emitted, or `writer` returns an I/O error (client disconnect).
pub fn stream_remuxed_fmp4<W: Write>(
    path: &Path,
    start_secs: f64,
    audio_track_ordinal: Option<usize>,
    max_duration_secs: Option<f64>,
    stop_flag: &AtomicBool,
    writer: &mut W,
) -> Result<u64, String> {
    let check = || stop_flag.load(Ordering::Relaxed);
    stream_remuxed_fmp4_with_cancel(
        path,
        start_secs,
        audio_track_ordinal,
        max_duration_secs,
        &check,
        writer,
    )
}

/// Same as [`stream_remuxed_fmp4`], accepting a custom cancellation predicate checked both on
/// packet reads and during live realtime pacing sleeps.
#[cfg(windows)]
pub fn stream_remuxed_fmp4_with_cancel<W: Write>(
    path: &Path,
    start_secs: f64,
    audio_track_ordinal: Option<usize>,
    max_duration_secs: Option<f64>,
    is_canceled: &dyn Fn() -> bool,
    writer: &mut W,
) -> Result<u64, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)
            .map_err(|e| format!("MFStartup failed: {e}"))?;
        let res = stream_remuxed_fmp4_inner(
            path,
            start_secs,
            audio_track_ordinal,
            max_duration_secs,
            is_canceled,
            writer,
        );
        let _ = MFShutdown();
        res
    }
}

#[cfg(not(windows))]
pub fn stream_remuxed_fmp4_with_cancel<W: Write>(
    _path: &Path,
    _start_secs: f64,
    _audio_track_ordinal: Option<usize>,
    _max_duration_secs: Option<f64>,
    _is_canceled: &dyn Fn() -> bool,
    _writer: &mut W,
) -> Result<u64, String> {
    Err("Live fMP4 audio remux requires Windows Media Foundation".to_string())
}

// ---------------------------------------------------------------------------
// Windows Media Foundation Compressed Video + Live AAC-LC Encoder Pipeline
// ---------------------------------------------------------------------------

#[cfg(windows)]
const CLSID_AAC_MFT_ENCODER: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);

#[cfg(windows)]
const VIDEO_TIMESCALE: u64 = 90_000;

#[cfg(windows)]
struct MfAacEncoder {
    mft: IMFTransform,
    sample_rate: u32,
    audio_specific_config: Vec<u8>,
    provides_samples: bool,
    min_out_buf_size: u32,
    pcm_carry: Vec<i16>,
    pts_samples: u64,
}

#[cfg(windows)]
impl MfAacEncoder {
    unsafe fn new(sample_rate: u32) -> Result<Self, String> {
        let target_sr = if sample_rate == 44100 { 44100 } else { 48000 };
        let mft: IMFTransform = CoCreateInstance(&CLSID_AAC_MFT_ENCODER, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("Failed to instantiate Windows AAC Encoder MFT: {e}"))?;

        let in_type = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(in): {e}"))?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(|e| e.to_string())?;
        in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.to_string())?;
        in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, target_sr).map_err(|e| e.to_string())?;
        in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).map_err(|e| e.to_string())?;
        in_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).map_err(|e| e.to_string())?;
        in_type
            .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, target_sr * 4)
            .map_err(|e| e.to_string())?;

        let out_type = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(out): {e}"))?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(|e| e.to_string())?;
        out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.to_string())?;
        out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, target_sr).map_err(|e| e.to_string())?;
        out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).map_err(|e| e.to_string())?;
        out_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24000).map_err(|e| e.to_string())?;
        out_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(|e| e.to_string())?;
        out_type
            .SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)
            .map_err(|e| e.to_string())?;

        // Microsoft AAC Encoder MFT requires SetOutputType BEFORE or AFTER SetInputType; try Input->Output then Output->Input
        if mft.SetInputType(0, &in_type, 0).is_err() || mft.SetOutputType(0, &out_type, 0).is_err() {
            mft.SetOutputType(0, &out_type, 0)
                .map_err(|e| format!("AAC MFT SetOutputType failed: {e}"))?;
            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("AAC MFT SetInputType failed: {e}"))?;
        }

        let actual_out = mft
            .GetOutputCurrentType(0)
            .map_err(|e| format!("AAC MFT GetOutputCurrentType failed: {e}"))?;
        let asc = extract_aac_audio_specific_config(&actual_out, target_sr);

        let stream_info = mft
            .GetOutputStreamInfo(0)
            .map_err(|e| format!("AAC MFT GetOutputStreamInfo failed: {e}"))?;
        let provides_samples = (stream_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
        let min_out_buf_size = stream_info.cbSize.max(4096);

        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

        Ok(Self {
            mft,
            sample_rate: target_sr,
            audio_specific_config: asc,
            provides_samples,
            min_out_buf_size,
            pcm_carry: Vec::with_capacity(4096),
            pts_samples: 0,
        })
    }

    unsafe fn push_stereo_f32(
        &mut self,
        stereo_f32: &[f32],
        src_sr: u32,
        out_frames: &mut Vec<Vec<u8>>,
    ) -> Result<(), String> {
        if stereo_f32.is_empty() {
            return Ok(());
        }
        if src_sr == self.sample_rate || src_sr == 0 {
            self.pcm_carry.reserve(stereo_f32.len());
            for &s in stereo_f32 {
                let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                self.pcm_carry.push(v);
            }
        } else {
            // Clean linear stereo resample when source sample rate != 48000/44100
            let src_frames = stereo_f32.len() / 2;
            if src_frames < 2 {
                return Ok(());
            }
            let ratio = self.sample_rate as f64 / src_sr as f64;
            let dst_frames = ((src_frames as f64) * ratio).round() as usize;
            self.pcm_carry.reserve(dst_frames * 2);
            for i in 0..dst_frames {
                let pos = i as f64 / ratio;
                let idx0 = (pos.floor() as usize).min(src_frames - 1);
                let idx1 = (idx0 + 1).min(src_frames - 1);
                let frac = (pos - idx0 as f64) as f32;
                let l = stereo_f32[idx0 * 2] * (1.0 - frac) + stereo_f32[idx1 * 2] * frac;
                let r = stereo_f32[idx0 * 2 + 1] * (1.0 - frac) + stereo_f32[idx1 * 2 + 1] * frac;
                self.pcm_carry.push((l.clamp(-1.0, 1.0) * 32767.0).round() as i16);
                self.pcm_carry.push((r.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            }
        }

        // Feed clean 1024-sample stereo frames (2048 i16 values = 4096 bytes)
        const CHUNK_I16: usize = 1024 * 2;
        while self.pcm_carry.len() >= CHUNK_I16 {
            let chunk: Vec<i16> = self.pcm_carry.drain(..CHUNK_I16).collect();
            self.feed_i16_chunk(&chunk, out_frames)?;
        }
        Ok(())
    }

    unsafe fn feed_i16_chunk(
        &mut self,
        interleaved_i16: &[i16],
        out_frames: &mut Vec<Vec<u8>>,
    ) -> Result<(), String> {
        let byte_len = interleaved_i16.len() * 2;
        let sample = MFCreateSample().map_err(|e| e.to_string())?;
        let buffer = MFCreateMemoryBuffer(byte_len as u32).map_err(|e| e.to_string())?;
        let mut ptr = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None).map_err(|e| e.to_string())?;
        std::ptr::copy_nonoverlapping(interleaved_i16.as_ptr() as *const u8, ptr, byte_len);
        buffer.Unlock().map_err(|e| e.to_string())?;
        buffer.SetCurrentLength(byte_len as u32).map_err(|e| e.to_string())?;
        sample.AddBuffer(&buffer).map_err(|e| e.to_string())?;

        let frame_count = (interleaved_i16.len() / 2) as u64;
        let pts_100ns = (self.pts_samples * 10_000_000 / self.sample_rate as u64) as i64;
        let dur_100ns = (frame_count * 10_000_000 / self.sample_rate as u64) as i64;
        let _ = sample.SetSampleTime(pts_100ns);
        let _ = sample.SetSampleDuration(dur_100ns);
        self.pts_samples += frame_count;

        if self.mft.ProcessInput(0, &sample, 0).is_err() {
            // Drain first if input buffer was full, then retry
            self.drain_output(out_frames)?;
            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(|e| format!("AAC MFT ProcessInput failed: {e}"))?;
        }
        self.drain_output(out_frames)
    }

    unsafe fn drain_output(&mut self, out_frames: &mut Vec<Vec<u8>>) -> Result<(), String> {
        loop {
            let mut out_sample_opt: Option<IMFSample> = None;
            if !self.provides_samples {
                let s = MFCreateSample().map_err(|e| e.to_string())?;
                let b = MFCreateMemoryBuffer(self.min_out_buf_size).map_err(|e| e.to_string())?;
                s.AddBuffer(&b).map_err(|e| e.to_string())?;
                out_sample_opt = Some(s);
            }
            let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(out_sample_opt),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let res = self.mft.ProcessOutput(0, &mut out_buf, &mut status);

            // Always reclaim ManuallyDrop handles so COM refs never leak
            let sample_taken = std::mem::ManuallyDrop::take(&mut out_buf[0].pSample);
            let _events_taken = std::mem::ManuallyDrop::take(&mut out_buf[0].pEvents);

            match res {
                Ok(()) => {
                    if let Some(sample) = sample_taken {
                        if let Ok(buf) = sample.ConvertToContiguousBuffer() {
                            let mut ptr = std::ptr::null_mut();
                            let mut cur_len = 0u32;
                            if buf.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
                                if cur_len > 0 && !ptr.is_null() {
                                    let bytes =
                                        std::slice::from_raw_parts(ptr, cur_len as usize).to_vec();
                                    out_frames.push(bytes);
                                }
                                let _ = buf.Unlock();
                            }
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(_) => break,
            }
        }
        Ok(())
    }

    unsafe fn finish(&mut self, out_frames: &mut Vec<Vec<u8>>) {
        let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        let _ = self.drain_output(out_frames);
    }
}

#[cfg(windows)]
unsafe fn extract_aac_audio_specific_config(mt: &IMFMediaType, sample_rate: u32) -> Vec<u8> {
    if let Ok(len) = mt.GetBlobSize(&MF_MT_USER_DATA) {
        if len > 12 && len <= 64 {
            let mut blob = vec![0u8; len as usize];
            if mt.GetBlob(&MF_MT_USER_DATA, &mut blob, None).is_ok() {
                return blob[12..].to_vec();
            }
        }
    }
    // Standard 2-byte AAC-LC AudioSpecificConfig fallback:
    // objectType=2 (AAC-LC, 5 bits), sr_idx (4 bits: 3=48kHz, 4=44.1kHz), ch=2 (4 bits), 000
    let sr_idx: u16 = if sample_rate == 44100 { 4 } else { 3 };
    let val: u16 = (2 << 11) | (sr_idx << 7) | (2 << 3);
    val.to_be_bytes().to_vec()
}

#[cfg(windows)]
struct VideoSamplePacket {
    avcc_data: Vec<u8>,
    pts_90k: i64,
    dts_90k: Option<i64>,
    is_keyframe: bool,
}

#[cfg(windows)]
unsafe fn stream_remuxed_fmp4_inner<W: Write>(
    path: &Path,
    start_secs: f64,
    audio_track_ordinal: Option<usize>,
    max_duration_secs: Option<f64>,
    is_canceled: &dyn Fn() -> bool,
    writer: &mut W,
) -> Result<u64, String> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 2).map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
    let attrs = attrs.unwrap();
    let url = HSTRING::from(path.as_os_str());
    let reader: IMFSourceReader = MFCreateSourceReaderFromURL(&url, &attrs)
        .map_err(|e| format!("MFCreateSourceReaderFromURL failed: {e}"))?;

    // Enumerate video and audio streams cleanly
    let mut video_stream_idx: Option<u32> = None;
    let mut audio_streams: Vec<u32> = Vec::new();
    for idx in 0u32..32 {
        let Ok(mt) = reader.GetNativeMediaType(idx, 0) else {
            break;
        };
        let Ok(major) = mt.GetGUID(&MF_MT_MAJOR_TYPE) else {
            continue;
        };
        if major == MFMediaType_Video && video_stream_idx.is_none() {
            if let Ok(sub) = mt.GetGUID(&MF_MT_SUBTYPE) {
                if sub == MFVideoFormat_H264 {
                    video_stream_idx = Some(idx);
                }
            }
        } else if major == MFMediaType_Audio {
            audio_streams.push(idx);
        }
    }

    let chosen_audio_idx = audio_track_ordinal
        .and_then(|ord| audio_streams.get(ord).copied())
        .or_else(|| audio_streams.first().copied());

    if video_stream_idx.is_none() && chosen_audio_idx.is_none() {
        return Err("No H.264 video or audio stream found for remux".to_string());
    }

    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);

    // Configure video stream as NATIVE COMPRESSED PASSTHROUGH (zero video decoding!)
    let mut width = 1920u32;
    let mut height = 1080u32;
    let mut fps = 24.0f64;
    let mut avcc_config: Option<Vec<u8>> = None;

    if let Some(v_idx) = video_stream_idx {
        reader
            .SetStreamSelection(v_idx, true)
            .map_err(|e| format!("Select video stream failed: {e}"))?;
        if let Ok(vmt) = reader.GetCurrentMediaType(v_idx) {
            if let Ok(sz) = vmt.GetUINT64(&MF_MT_FRAME_SIZE) {
                let w = (sz >> 32) as u32;
                let h = (sz & 0xFFFF_FFFF) as u32;
                if w > 0 && h > 0 {
                    width = w;
                    height = h;
                }
            }
            if let Ok(fr) = vmt.GetUINT64(&MF_MT_FRAME_RATE) {
                let num = (fr >> 32) as u32;
                let den = (fr & 0xFFFF_FFFF) as u32;
                if num > 0 && den > 0 {
                    fps = (num as f64 / den as f64).clamp(1.0, 120.0);
                }
            }
            if let Ok(blob_len) = vmt.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                if blob_len >= 7 && blob_len <= 4096 {
                    let mut seq_hdr = vec![0u8; blob_len as usize];
                    if vmt
                        .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut seq_hdr, None)
                        .is_ok()
                    {
                        avcc_config = parse_h264_config_to_avcc(&seq_hdr);
                    }
                }
            }
        }
    }

    // Configure audio stream via CineRust's tested MF + FFmpeg bridge -> Windows AAC Encoder MFT
    let mut audio_cfg: Option<(
        u32,
        AudioOutputFormat,
        u32,
        u16,
        u16,
        Option<FfmpegAudioDecoder>,
        MfAacEncoder,
    )> = None;

    if let Some(a_idx) = chosen_audio_idx {
        reader
            .SetStreamSelection(a_idx, true)
            .map_err(|e| format!("Select audio stream failed: {e}"))?;
        if let Some((fmt, sr, ch, bps, ff)) = configure_audio_output(&reader, a_idx)? {
            let aac = MfAacEncoder::new(sr)?;
            audio_cfg = Some((a_idx, fmt, sr, ch, bps, ff, aac));
        }
    }

    // Seek to requested timestamp before reading packets
    if start_secs > 0.25 {
        let pos_100ns = (start_secs.max(0.0) * 10_000_000.0).round() as i64;
        let prop = PROPVARIANT::from(pos_100ns);
        let _ = reader.SetCurrentPosition(&GUID::zeroed(), &prop);
        if let Some((_, _, _, _, _, Some(ref mut ff), _)) = audio_cfg {
            ff.flush();
        }
    }

    let nominal_frame_dur_90k = ((VIDEO_TIMESCALE as f64) / fps).round().max(1.0) as u64;
    let has_video = video_stream_idx.is_some();

    let mut init_sent = false;
    let mut total_written = 0u64;
    let mut seq_num = 1u32;

    let mut seen_first_keyframe = !has_video;
    let mut base_video_pts_90k: Option<i64> = None;
    let mut base_audio_pts_secs: Option<f64> = None;
    let mut next_video_dts_90k = 0u64;
    let mut next_audio_dts_samples = 0u64;

    let mut pending_video: Vec<VideoSamplePacket> = Vec::with_capacity(64);
    let mut pending_video_bytes: usize = 0;
    let mut pending_aac: Vec<Vec<u8>> = Vec::with_capacity(128);
    let mut sps_cache: Vec<Vec<u8>> = Vec::new();
    let mut pps_cache: Vec<Vec<u8>> = Vec::new();

    // Live realtime pacing: burst the first 12s for instant playback start, then stay ~20s
    // ahead of wall clock so Wi-Fi radios and TV Stick RAM buffers are never saturated.
    // Disabled in bounded tests (when max_duration_secs.is_some()).
    let enable_realtime_pacing = max_duration_secs.is_none();
    let mut stream_wall_start: Option<Instant> = None;

    let mut video_eos = !has_video;
    let mut audio_eos = audio_cfg.is_none();

    let emit_init_if_ready = |avcc: &Option<Vec<u8>>,
                                  audio_info: Option<(u32, &[u8])>,
                                  w: &mut W,
                                  total: &mut u64|
     -> Result<bool, String> {
        if has_video && avcc.is_none() {
            return Ok(false);
        }
        let init_bytes = build_fmp4_init_segment(
            width,
            height,
            avcc.as_deref(),
            audio_info,
        );
        w.write_all(&init_bytes).map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())?;
        *total += init_bytes.len() as u64;
        Ok(true)
    };

    while !is_canceled() && !(video_eos && audio_eos) {
        let mut actual_stream = 0u32;
        let mut flags = 0u32;
        let mut timestamp_100ns = 0i64;
        let mut sample_opt: Option<IMFSample> = None;

        reader
            .ReadSample(
                MF_SOURCE_READER_ANY_STREAM.0 as u32,
                0,
                Some(&mut actual_stream),
                Some(&mut flags),
                Some(&mut timestamp_100ns),
                Some(&mut sample_opt),
            )
            .map_err(|e| format!("ReadSample(remux) failed: {e}"))?;

        if (flags & MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
            break;
        }
        if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
            if let Some((a_idx, _, ref mut sr, ref mut ch, ref mut bps, _, _)) = audio_cfg {
                if actual_stream == a_idx {
                    if let Ok(mt) = reader.GetCurrentMediaType(a_idx) {
                        if let Ok(v) = mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) {
                            *sr = v;
                        }
                        if let Ok(v) = mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) {
                            *ch = v as u16;
                        }
                        if let Ok(v) = mt.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) {
                            *bps = v as u16;
                        }
                    }
                }
            }
        }
        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            if Some(actual_stream) == video_stream_idx {
                video_eos = true;
            }
            if audio_cfg.as_ref().map(|c| c.0) == Some(actual_stream) {
                audio_eos = true;
            }
            continue;
        }

        let Some(sample) = sample_opt else {
            continue;
        };

        if Some(actual_stream) == video_stream_idx {
            let Ok(buf) = sample.ConvertToContiguousBuffer() else {
                continue;
            };
            let mut ptr = std::ptr::null_mut();
            let mut cur_len = 0u32;
            if buf.Lock(&mut ptr, None, Some(&mut cur_len)).is_err() {
                continue;
            }
            let raw_bytes = if cur_len > 0 && !ptr.is_null() {
                std::slice::from_raw_parts(ptr, cur_len as usize).to_vec()
            } else {
                Vec::new()
            };
            let _ = buf.Unlock();
            if raw_bytes.is_empty() {
                continue;
            }

            let clean_point = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let (avcc_frame, has_idr) =
                convert_h264_sample_to_avcc(&raw_bytes, &mut sps_cache, &mut pps_cache);
            if avcc_config.is_none() && !sps_cache.is_empty() && !pps_cache.is_empty() {
                avcc_config = build_avcc_box_payload(&sps_cache, &pps_cache);
            }
            if avcc_frame.is_empty() {
                continue;
            }

            let is_keyframe = clean_point || has_idr;
            if !seen_first_keyframe {
                if !is_keyframe {
                    continue;
                }
                seen_first_keyframe = true;
            }

            let pts_90k = ((timestamp_100ns as f64 / 10_000_000.0) * VIDEO_TIMESCALE as f64).round() as i64;
            let dts_90k = sample
                .GetUINT64(&MFSampleExtension_DecodeTimestamp)
                .ok()
                .map(|d| ((d as i64 as f64 / 10_000_000.0) * VIDEO_TIMESCALE as f64).round() as i64);

            if base_video_pts_90k.is_none() {
                base_video_pts_90k = Some(pts_90k);
                base_audio_pts_secs = Some(timestamp_100ns as f64 / 10_000_000.0);
            }

            // Flush previous fragment cleanly at IDR boundaries (>= 0.8s) OR cap mid-GOP at
            // 2.0s / 2 MB so long 10s WEB-DL GOPs never stall the TV buffer or burst Wi-Fi.
            let buffered_dur_90k = pending_video.len() as u64 * nominal_frame_dur_90k;
            let flush_at_keyframe =
                is_keyframe && !pending_video.is_empty() && buffered_dur_90k >= VIDEO_TIMESCALE * 4 / 5;
            let flush_mid_gop_cap = !pending_video.is_empty()
                && (buffered_dur_90k >= VIDEO_TIMESCALE * 2 || pending_video_bytes >= 2 * 1024 * 1024);
            if flush_at_keyframe || flush_mid_gop_cap {
                if !init_sent {
                    let a_info = audio_cfg
                        .as_ref()
                        .map(|c| (c.6.sample_rate, c.6.audio_specific_config.as_slice()));
                    if emit_init_if_ready(&avcc_config, a_info, writer, &mut total_written)? {
                        init_sent = true;
                        stream_wall_start = Some(Instant::now());
                    }
                }
                if init_sent {
                    let next_gop_pts = if is_keyframe {
                        Some((pts_90k - base_video_pts_90k.unwrap_or(0)).max(0) as u64)
                    } else {
                        None
                    };
                    let frag = build_fmp4_fragment(
                        seq_num,
                        &pending_video,
                        base_video_pts_90k.unwrap_or(0),
                        next_video_dts_90k,
                        next_gop_pts,
                        nominal_frame_dur_90k,
                        &pending_aac,
                        next_audio_dts_samples,
                    );
                    let write_t0 = Instant::now();
                    writer.write_all(&frag).map_err(|e| e.to_string())?;
                    writer.flush().map_err(|e| e.to_string())?;
                    let write_elapsed = write_t0.elapsed();
                    // If TCP backpressure blocked while TV was paused, shift pacing clock forward
                    // so resuming playback does not unleash a huge unpaced burst!
                    if write_elapsed > Duration::from_millis(1200) {
                        if let Some(ref mut t0) = stream_wall_start {
                            *t0 += write_elapsed;
                        }
                    }
                    total_written += frag.len() as u64;
                    seq_num += 1;

                    let emitted_v_dur = compute_fragment_video_duration(
                        pending_video.len(),
                        next_video_dts_90k,
                        next_gop_pts,
                        nominal_frame_dur_90k,
                    );
                    next_video_dts_90k += emitted_v_dur;
                    next_audio_dts_samples += pending_aac.len() as u64 * 1024;
                    pending_video.clear();
                    pending_video_bytes = 0;
                    pending_aac.clear();

                    let emitted_secs = next_video_dts_90k as f64 / VIDEO_TIMESCALE as f64;
                    if let Some(max_d) = max_duration_secs {
                        if emitted_secs >= max_d {
                            return Ok(total_written);
                        }
                    } else if enable_realtime_pacing && emitted_secs > 12.0 {
                        if let Some(t0) = stream_wall_start {
                            while !is_canceled() {
                                let lead = emitted_secs - t0.elapsed().as_secs_f64();
                                if lead <= 20.0 {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(40));
                            }
                        }
                    }
                }
            }

            pending_video_bytes += avcc_frame.len();
            pending_video.push(VideoSamplePacket {
                avcc_data: avcc_frame,
                pts_90k,
                dts_90k,
                is_keyframe,
            });
        } else if let Some((a_idx, fmt, sr, ch, bps, ref mut ff, ref mut aac)) = audio_cfg {
            if actual_stream == a_idx {
                let pts_secs = timestamp_100ns as f64 / 10_000_000.0;
                // Wait until the first video keyframe anchors the timeline so A/V starts in lockstep
                if has_video {
                    if let Some(anchor) = base_audio_pts_secs {
                        if pts_secs + 0.06 < anchor {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                if let Ok(chunk) = decode_audio_sample(
                    &sample,
                    sr,
                    ch,
                    bps,
                    fmt,
                    ff.as_mut(),
                    pts_secs,
                ) {
                    if !chunk.samples.is_empty() {
                        aac.push_stereo_f32(&chunk.samples, chunk.sample_rate, &mut pending_aac)?;
                    }
                }

                // Audio-only flush every ~1 second (~47 AAC frames)
                if !has_video && pending_aac.len() >= 47 {
                    if !init_sent {
                        let a_info = Some((aac.sample_rate, aac.audio_specific_config.as_slice()));
                        if emit_init_if_ready(&None, a_info, writer, &mut total_written)? {
                            init_sent = true;
                            stream_wall_start = Some(Instant::now());
                        }
                    }
                    if init_sent {
                        let frag = build_fmp4_fragment(
                            seq_num,
                            &[],
                            0,
                            0,
                            None,
                            nominal_frame_dur_90k,
                            &pending_aac,
                            next_audio_dts_samples,
                        );
                        let write_t0 = Instant::now();
                        writer.write_all(&frag).map_err(|e| e.to_string())?;
                        writer.flush().map_err(|e| e.to_string())?;
                        let write_elapsed = write_t0.elapsed();
                        if write_elapsed > Duration::from_millis(1200) {
                            if let Some(ref mut t0) = stream_wall_start {
                                *t0 += write_elapsed;
                            }
                        }
                        total_written += frag.len() as u64;
                        seq_num += 1;
                        next_audio_dts_samples += pending_aac.len() as u64 * 1024;
                        pending_aac.clear();
                        let emitted_secs = next_audio_dts_samples as f64 / aac.sample_rate as f64;
                        if let Some(max_d) = max_duration_secs {
                            if emitted_secs >= max_d {
                                return Ok(total_written);
                            }
                        } else if enable_realtime_pacing && emitted_secs > 12.0 {
                            if let Some(t0) = stream_wall_start {
                                while !is_canceled() {
                                    let lead = emitted_secs - t0.elapsed().as_secs_f64();
                                    if lead <= 20.0 {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(40));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Drain remaining AAC encoder frames and flush final fragment
    if let Some((_, _, _, _, _, _, ref mut aac)) = audio_cfg {
        aac.finish(&mut pending_aac);
    }
    if (!pending_video.is_empty() || !pending_aac.is_empty()) && !is_canceled() {
        if !init_sent {
            let a_info = audio_cfg
                .as_ref()
                .map(|c| (c.6.sample_rate, c.6.audio_specific_config.as_slice()));
            if emit_init_if_ready(&avcc_config, a_info, writer, &mut total_written)? {
                init_sent = true;
            }
        }
        if init_sent {
            let frag = build_fmp4_fragment(
                seq_num,
                &pending_video,
                base_video_pts_90k.unwrap_or(0),
                next_video_dts_90k,
                None,
                nominal_frame_dur_90k,
                &pending_aac,
                next_audio_dts_samples,
            );
            let _ = writer.write_all(&frag);
            let _ = writer.flush();
            total_written += frag.len() as u64;
        }
    }

    Ok(total_written)
}

// ---------------------------------------------------------------------------
// H.264 Annex-B / AVCC Helpers
// ---------------------------------------------------------------------------

fn parse_h264_config_to_avcc(raw: &[u8]) -> Option<Vec<u8>> {
    // Already an ISO-BMFF avcC decoder configuration record?
    if raw.len() >= 7 && raw[0] == 1 && (raw[4] & 0xFC) == 0xFC && (raw[5] & 0xE0) == 0xE0 {
        return Some(raw.to_vec());
    }
    let mut sps_list = Vec::new();
    let mut pps_list = Vec::new();
    for nal in split_annexb_nals(raw) {
        if nal.is_empty() {
            continue;
        }
        match nal[0] & 0x1F {
            7 => sps_list.push(nal.to_vec()),
            8 => pps_list.push(nal.to_vec()),
            _ => {}
        }
    }
    build_avcc_box_payload(&sps_list, &pps_list)
}

fn build_avcc_box_payload(sps_list: &[Vec<u8>], pps_list: &[Vec<u8>]) -> Option<Vec<u8>> {
    let first_sps = sps_list.first()?;
    if first_sps.len() < 4 || pps_list.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(64);
    out.push(1); // configurationVersion
    out.push(first_sps[1]); // AVCProfileIndication
    out.push(first_sps[2]); // profile_compatibility
    out.push(first_sps[3]); // AVCLevelIndication
    out.push(0xFF); // 6 reserved 1-bits + lengthSizeMinusOne=3 (4-byte NAL lengths)
    let sps_cnt = sps_list.len().min(31);
    out.push(0xE0 | (sps_cnt as u8));
    for sps in sps_list.iter().take(sps_cnt) {
        out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        out.extend_from_slice(sps);
    }
    let pps_cnt = pps_list.len().min(255);
    out.push(pps_cnt as u8);
    for pps in pps_list.iter().take(pps_cnt) {
        out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        out.extend_from_slice(pps);
    }
    Some(out)
}

fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            } else if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut out = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let nal_start = starts[idx].1;
        let nal_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if nal_end > nal_start {
            out.push(&data[nal_start..nal_end]);
        }
    }
    out
}

fn split_avcc_nals(data: &[u8]) -> Option<Vec<&[u8]>> {
    let mut pos = 0usize;
    let mut nals = Vec::new();
    while pos + 4 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
            as usize;
        pos += 4;
        if len == 0 || pos + len > data.len() {
            return None;
        }
        nals.push(&data[pos..pos + len]);
        pos += len;
    }
    if pos == data.len() && !nals.is_empty() {
        Some(nals)
    } else {
        None
    }
}

fn convert_h264_sample_to_avcc(
    raw: &[u8],
    sps_cache: &mut Vec<Vec<u8>>,
    pps_cache: &mut Vec<Vec<u8>>,
) -> (Vec<u8>, bool) {
    let nals = {
        let annexb = split_annexb_nals(raw);
        if !annexb.is_empty() {
            annexb
        } else if let Some(avcc) = split_avcc_nals(raw) {
            avcc
        } else {
            vec![raw]
        }
    };

    let mut out = Vec::with_capacity(raw.len() + 16);
    let mut has_idr = false;

    for nal in nals {
        if nal.is_empty() {
            continue;
        }
        let ntype = nal[0] & 0x1F;
        match ntype {
            7 => {
                if sps_cache.is_empty() {
                    sps_cache.push(nal.to_vec());
                }
                continue;
            }
            8 => {
                if pps_cache.is_empty() {
                    pps_cache.push(nal.to_vec());
                }
                continue;
            }
            9 => continue, // Skip AUD in avc1 MP4 samples
            5 => has_idr = true,
            _ => {}
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }

    (out, has_idr)
}

// ---------------------------------------------------------------------------
// Pure-Rust ISO-14496-12 Fragmented MP4 (fMP4) Box Builder
// ---------------------------------------------------------------------------

fn write_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn write_full_box(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let size = (12 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.push(version);
    out.push(((flags >> 16) & 0xFF) as u8);
    out.push(((flags >> 8) & 0xFF) as u8);
    out.push((flags & 0xFF) as u8);
    out.extend_from_slice(payload);
    out
}

fn unity_matrix() -> [u8; 36] {
    let mut m = [0u8; 36];
    m[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    m[16..20].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    m[32..36].copy_from_slice(&0x4000_0000u32.to_be_bytes());
    m
}

pub fn build_fmp4_init_segment(
    width: u32,
    height: u32,
    avcc_payload: Option<&[u8]>,
    audio_info: Option<(u32, &[u8])>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(1024);

    // ftyp
    let mut ftyp = Vec::with_capacity(28);
    ftyp.extend_from_slice(b"isom");
    ftyp.extend_from_slice(&512u32.to_be_bytes());
    ftyp.extend_from_slice(b"isomiso5iso6mp41avc1");
    out.extend_from_slice(&write_box(b"ftyp", &ftyp));

    // moov
    let mut moov = Vec::with_capacity(768);

    // mvhd (v0)
    let mut mvhd = Vec::with_capacity(96);
    mvhd.extend_from_slice(&0u32.to_be_bytes()); // creation
    mvhd.extend_from_slice(&0u32.to_be_bytes()); // modification
    mvhd.extend_from_slice(&1000u32.to_be_bytes()); // timescale
    mvhd.extend_from_slice(&0u32.to_be_bytes()); // duration = 0 (fragmented)
    mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    mvhd.extend_from_slice(&[0u8; 10]); // reserved
    mvhd.extend_from_slice(&unity_matrix());
    mvhd.extend_from_slice(&[0u8; 24]); // pre_defined
    mvhd.extend_from_slice(&3u32.to_be_bytes()); // next_track_ID
    moov.extend_from_slice(&write_full_box(b"mvhd", 0, 0, &mvhd));

    let mut mvex = Vec::new();

    if let Some(avcc) = avcc_payload {
        moov.extend_from_slice(&build_video_trak(1, width, height, avcc));
        mvex.extend_from_slice(&build_trex(1));
    }

    if let Some((sr, asc)) = audio_info {
        moov.extend_from_slice(&build_audio_trak(2, sr, asc));
        mvex.extend_from_slice(&build_trex(2));
    }

    moov.extend_from_slice(&write_box(b"mvex", &mvex));
    out.extend_from_slice(&write_box(b"moov", &moov));
    out
}

fn build_trex(track_id: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(20);
    p.extend_from_slice(&track_id.to_be_bytes());
    p.extend_from_slice(&1u32.to_be_bytes()); // default_sample_description_index
    p.extend_from_slice(&0u32.to_be_bytes()); // default_sample_duration
    p.extend_from_slice(&0u32.to_be_bytes()); // default_sample_size
    p.extend_from_slice(&0u32.to_be_bytes()); // default_sample_flags
    write_full_box(b"trex", 0, 0, &p)
}

fn build_dinf() -> Vec<u8> {
    let url = write_full_box(b"url ", 0, 1, &[]);
    let mut dref = Vec::with_capacity(4 + url.len());
    dref.extend_from_slice(&1u32.to_be_bytes());
    dref.extend_from_slice(&url);
    write_box(b"dinf", &write_full_box(b"dref", 0, 0, &dref))
}

fn build_empty_stbl_tail() -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&write_full_box(b"stts", 0, 0, &0u32.to_be_bytes()));
    out.extend_from_slice(&write_full_box(b"stsc", 0, 0, &0u32.to_be_bytes()));
    let mut stsz = [0u8; 8];
    stsz[0..4].copy_from_slice(&0u32.to_be_bytes());
    stsz[4..8].copy_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&write_full_box(b"stsz", 0, 0, &stsz));
    out.extend_from_slice(&write_full_box(b"stco", 0, 0, &0u32.to_be_bytes()));
    out
}

fn build_video_trak(track_id: u32, width: u32, height: u32, avcc: &[u8]) -> Vec<u8> {
    let mut tkhd = Vec::with_capacity(80);
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // creation
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // modification
    tkhd.extend_from_slice(&track_id.to_be_bytes());
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // reserved
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // duration
    tkhd.extend_from_slice(&[0u8; 8]); // reserved
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // layer
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // alternate_group
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // volume (0 for video)
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // reserved
    tkhd.extend_from_slice(&unity_matrix());
    tkhd.extend_from_slice(&(width << 16).to_be_bytes());
    tkhd.extend_from_slice(&(height << 16).to_be_bytes());
    let tkhd_box = write_full_box(b"tkhd", 0, 3, &tkhd);

    let mut mdhd = Vec::with_capacity(20);
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&(90_000u32).to_be_bytes());
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&0x55C4u16.to_be_bytes()); // und
    mdhd.extend_from_slice(&0u16.to_be_bytes());
    let mdhd_box = write_full_box(b"mdhd", 0, 0, &mdhd);

    let mut hdlr = Vec::with_capacity(34);
    hdlr.extend_from_slice(&0u32.to_be_bytes());
    hdlr.extend_from_slice(b"vide");
    hdlr.extend_from_slice(&[0u8; 12]);
    hdlr.extend_from_slice(b"VideoHandler\0");
    let hdlr_box = write_full_box(b"hdlr", 0, 0, &hdlr);

    let vmhd_box = write_full_box(b"vmhd", 0, 1, &[0u8; 8]);

    let mut avc1 = Vec::with_capacity(78 + avcc.len() + 8);
    avc1.extend_from_slice(&[0u8; 6]); // reserved
    avc1.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    avc1.extend_from_slice(&[0u8; 16]); // pre_defined + reserved
    avc1.extend_from_slice(&(width as u16).to_be_bytes());
    avc1.extend_from_slice(&(height as u16).to_be_bytes());
    avc1.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi
    avc1.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi
    avc1.extend_from_slice(&0u32.to_be_bytes()); // reserved
    avc1.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    avc1.extend_from_slice(&[0u8; 32]); // compressorname
    avc1.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
    avc1.extend_from_slice(&0xFFFFu16.to_be_bytes()); // pre_defined = -1
    avc1.extend_from_slice(&write_box(b"avcC", avcc));

    let avc1_box = write_box(b"avc1", &avc1);
    let mut stsd = Vec::with_capacity(4 + avc1_box.len());
    stsd.extend_from_slice(&1u32.to_be_bytes());
    stsd.extend_from_slice(&avc1_box);
    let stsd_box = write_full_box(b"stsd", 0, 0, &stsd);

    let mut stbl = Vec::new();
    stbl.extend_from_slice(&stsd_box);
    stbl.extend_from_slice(&build_empty_stbl_tail());
    let stbl_box = write_box(b"stbl", &stbl);

    let mut minf = Vec::new();
    minf.extend_from_slice(&vmhd_box);
    minf.extend_from_slice(&build_dinf());
    minf.extend_from_slice(&stbl_box);
    let minf_box = write_box(b"minf", &minf);

    let mut mdia = Vec::new();
    mdia.extend_from_slice(&mdhd_box);
    mdia.extend_from_slice(&hdlr_box);
    mdia.extend_from_slice(&minf_box);
    let mdia_box = write_box(b"mdia", &mdia);

    let mut trak = Vec::new();
    trak.extend_from_slice(&tkhd_box);
    trak.extend_from_slice(&mdia_box);
    write_box(b"trak", &trak)
}

fn build_audio_trak(track_id: u32, sample_rate: u32, asc: &[u8]) -> Vec<u8> {
    let mut tkhd = Vec::with_capacity(80);
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&track_id.to_be_bytes());
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&0u32.to_be_bytes());
    tkhd.extend_from_slice(&[0u8; 8]);
    tkhd.extend_from_slice(&0u16.to_be_bytes());
    tkhd.extend_from_slice(&1u16.to_be_bytes()); // alternate_group
    tkhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    tkhd.extend_from_slice(&0u16.to_be_bytes());
    tkhd.extend_from_slice(&unity_matrix());
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // width
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // height
    let tkhd_box = write_full_box(b"tkhd", 0, 3, &tkhd);

    let mut mdhd = Vec::with_capacity(20);
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&sample_rate.to_be_bytes());
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&0x55C4u16.to_be_bytes());
    mdhd.extend_from_slice(&0u16.to_be_bytes());
    let mdhd_box = write_full_box(b"mdhd", 0, 0, &mdhd);

    let mut hdlr = Vec::with_capacity(34);
    hdlr.extend_from_slice(&0u32.to_be_bytes());
    hdlr.extend_from_slice(b"soun");
    hdlr.extend_from_slice(&[0u8; 12]);
    hdlr.extend_from_slice(b"SoundHandler\0");
    let hdlr_box = write_full_box(b"hdlr", 0, 0, &hdlr);

    let smhd_box = write_full_box(b"smhd", 0, 0, &[0u8; 4]);

    // esds descriptor for MPEG-4 AAC-LC
    let mut dec_spec = Vec::with_capacity(2 + asc.len());
    dec_spec.push(0x05); // DecoderSpecificInfoTag
    dec_spec.push(asc.len() as u8);
    dec_spec.extend_from_slice(asc);

    let mut dec_cfg = Vec::with_capacity(15 + dec_spec.len());
    dec_cfg.push(0x04); // DecoderConfigDescrTag
    dec_cfg.push((13 + dec_spec.len()) as u8);
    dec_cfg.push(0x40); // objectTypeIndication: MPEG-4 Audio
    dec_cfg.push(0x15); // streamType: AudioStream (5 << 2 | 1)
    dec_cfg.extend_from_slice(&[0x00, 0x18, 0x00]); // bufferSizeDB
    dec_cfg.extend_from_slice(&192_000u32.to_be_bytes()); // maxBitrate
    dec_cfg.extend_from_slice(&192_000u32.to_be_bytes()); // avgBitrate
    dec_cfg.extend_from_slice(&dec_spec);

    let sl_cfg = [0x06u8, 0x01, 0x02]; // SLConfigDescrTag

    let mut es_descr = Vec::with_capacity(5 + dec_cfg.len() + sl_cfg.len());
    es_descr.push(0x03); // ES_DescrTag
    es_descr.push((3 + dec_cfg.len() + sl_cfg.len()) as u8);
    es_descr.extend_from_slice(&(track_id as u16).to_be_bytes());
    es_descr.push(0x00); // flags
    es_descr.extend_from_slice(&dec_cfg);
    es_descr.extend_from_slice(&sl_cfg);
    let esds_box = write_full_box(b"esds", 0, 0, &es_descr);

    let mut mp4a = Vec::with_capacity(28 + esds_box.len());
    mp4a.extend_from_slice(&[0u8; 6]); // reserved
    mp4a.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    mp4a.extend_from_slice(&[0u8; 8]); // reserved
    mp4a.extend_from_slice(&2u16.to_be_bytes()); // channelcount = 2
    mp4a.extend_from_slice(&16u16.to_be_bytes()); // samplesize = 16
    mp4a.extend_from_slice(&0u16.to_be_bytes()); // pre_defined
    mp4a.extend_from_slice(&0u16.to_be_bytes()); // reserved
    mp4a.extend_from_slice(&(sample_rate << 16).to_be_bytes()); // samplerate 16.16
    mp4a.extend_from_slice(&esds_box);

    let mp4a_box = write_box(b"mp4a", &mp4a);
    let mut stsd = Vec::with_capacity(4 + mp4a_box.len());
    stsd.extend_from_slice(&1u32.to_be_bytes());
    stsd.extend_from_slice(&mp4a_box);
    let stsd_box = write_full_box(b"stsd", 0, 0, &stsd);

    let mut stbl = Vec::new();
    stbl.extend_from_slice(&stsd_box);
    stbl.extend_from_slice(&build_empty_stbl_tail());
    let stbl_box = write_box(b"stbl", &stbl);

    let mut minf = Vec::new();
    minf.extend_from_slice(&smhd_box);
    minf.extend_from_slice(&build_dinf());
    minf.extend_from_slice(&stbl_box);
    let minf_box = write_box(b"minf", &minf);

    let mut mdia = Vec::new();
    mdia.extend_from_slice(&mdhd_box);
    mdia.extend_from_slice(&hdlr_box);
    mdia.extend_from_slice(&minf_box);
    let mdia_box = write_box(b"mdia", &mdia);

    let mut trak = Vec::new();
    trak.extend_from_slice(&tkhd_box);
    trak.extend_from_slice(&mdia_box);
    write_box(b"trak", &trak)
}

#[cfg(windows)]
fn compute_fragment_video_duration(
    frame_count: usize,
    base_dts_90k: u64,
    next_gop_rel_pts_90k: Option<u64>,
    nominal_frame_dur_90k: u64,
) -> u64 {
    if frame_count == 0 {
        return 0;
    }
    if let Some(next_pts) = next_gop_rel_pts_90k {
        if next_pts > base_dts_90k {
            let span = next_pts - base_dts_90k;
            let expected = frame_count as u64 * nominal_frame_dur_90k;
            if span >= expected / 2 && span <= expected * 2 {
                return span;
            }
        }
    }
    frame_count as u64 * nominal_frame_dur_90k
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn build_fmp4_fragment(
    seq_num: u32,
    video_samples: &[VideoSamplePacket],
    base_video_pts_90k: i64,
    video_base_dts_90k: u64,
    next_gop_rel_pts_90k: Option<u64>,
    nominal_frame_dur_90k: u64,
    aac_frames: &[Vec<u8>],
    audio_base_dts_samples: u64,
) -> Vec<u8> {
    let mfhd_box = write_full_box(b"mfhd", 0, 0, &seq_num.to_be_bytes());

    let mut video_data_total = 0usize;
    for v in video_samples {
        video_data_total += v.avcc_data.len();
    }
    let mut audio_data_total = 0usize;
    for a in aac_frames {
        audio_data_total += a.len();
    }

    // Build video traf (with placeholder data_offset patched once moof size is known)
    let mut video_traf_opt: Option<(Vec<u8>, usize)> = None;
    if !video_samples.is_empty() {
        let tfhd = write_full_box(b"tfhd", 0, 0x020000, &1u32.to_be_bytes());
        let tfdt = write_full_box(b"tfdt", 1, 0, &video_base_dts_90k.to_be_bytes());

        let total_dur = compute_fragment_video_duration(
            video_samples.len(),
            video_base_dts_90k,
            next_gop_rel_pts_90k,
            nominal_frame_dur_90k,
        );
        let n = video_samples.len() as u64;
        let base_dur = (total_dur / n).max(1);
        let rem = total_dur.saturating_sub(base_dur * n);

        let mut trun_payload = Vec::with_capacity(8 + video_samples.len() * 16);
        trun_payload.extend_from_slice(&(video_samples.len() as u32).to_be_bytes());
        let data_offset_in_trun_payload = trun_payload.len();
        trun_payload.extend_from_slice(&0i32.to_be_bytes()); // data_offset placeholder

        let mut cur_dts = video_base_dts_90k as i64;
        for (idx, vs) in video_samples.iter().enumerate() {
            let dur = if idx + 1 == video_samples.len() {
                base_dur + rem
            } else {
                base_dur
            };
            let rel_pts = vs.pts_90k - base_video_pts_90k;
            let sample_dts = vs
                .dts_90k
                .map(|d| d - base_video_pts_90k)
                .filter(|&d| (d - cur_dts).abs() < (VIDEO_TIMESCALE as i64 / 2))
                .unwrap_or(cur_dts);
            let cts = (rel_pts - sample_dts).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
            let sflags: u32 = if vs.is_keyframe {
                0x0200_0000
            } else {
                0x0101_0000
            };

            trun_payload.extend_from_slice(&(dur as u32).to_be_bytes());
            trun_payload.extend_from_slice(&(vs.avcc_data.len() as u32).to_be_bytes());
            trun_payload.extend_from_slice(&sflags.to_be_bytes());
            trun_payload.extend_from_slice(&cts.to_be_bytes());
            cur_dts += dur as i64;
        }
        // trun v1: signed composition_time_offset (supports B-frame negative/positive CTS cleanly!)
        let trun = write_full_box(b"trun", 1, 0x000F01, &trun_payload);

        let mut traf_body = Vec::with_capacity(tfhd.len() + tfdt.len() + trun.len());
        traf_body.extend_from_slice(&tfhd);
        traf_body.extend_from_slice(&tfdt);
        let data_offset_in_traf = 8 + traf_body.len() + 12 + data_offset_in_trun_payload;
        traf_body.extend_from_slice(&trun);
        video_traf_opt = Some((write_box(b"traf", &traf_body), data_offset_in_traf));
    }

    // Build audio traf
    let mut audio_traf_opt: Option<(Vec<u8>, usize)> = None;
    if !aac_frames.is_empty() {
        let tfhd = write_full_box(b"tfhd", 0, 0x020000, &2u32.to_be_bytes());
        let tfdt = write_full_box(b"tfdt", 1, 0, &audio_base_dts_samples.to_be_bytes());

        let mut trun_payload = Vec::with_capacity(8 + aac_frames.len() * 8);
        trun_payload.extend_from_slice(&(aac_frames.len() as u32).to_be_bytes());
        let data_offset_in_trun_payload = trun_payload.len();
        trun_payload.extend_from_slice(&0i32.to_be_bytes()); // data_offset placeholder
        for af in aac_frames {
            trun_payload.extend_from_slice(&1024u32.to_be_bytes());
            trun_payload.extend_from_slice(&(af.len() as u32).to_be_bytes());
        }
        let trun = write_full_box(b"trun", 0, 0x000301, &trun_payload);

        let mut traf_body = Vec::with_capacity(tfhd.len() + tfdt.len() + trun.len());
        traf_body.extend_from_slice(&tfhd);
        traf_body.extend_from_slice(&tfdt);
        let data_offset_in_traf = 8 + traf_body.len() + 12 + data_offset_in_trun_payload;
        traf_body.extend_from_slice(&trun);
        audio_traf_opt = Some((write_box(b"traf", &traf_body), data_offset_in_traf));
    }

    let mut moof_body = Vec::with_capacity(
        mfhd_box.len()
            + video_traf_opt.as_ref().map(|t| t.0.len()).unwrap_or(0)
            + audio_traf_opt.as_ref().map(|t| t.0.len()).unwrap_or(0),
    );
    moof_body.extend_from_slice(&mfhd_box);
    let video_patch_off = video_traf_opt.as_ref().map(|(_, rel)| 8 + moof_body.len() + *rel);
    if let Some((ref vt, _)) = video_traf_opt {
        moof_body.extend_from_slice(vt);
    }
    let audio_patch_off = audio_traf_opt.as_ref().map(|(_, rel)| 8 + moof_body.len() + *rel);
    if let Some((ref at, _)) = audio_traf_opt {
        moof_body.extend_from_slice(at);
    }

    let mut moof = write_box(b"moof", &moof_body);
    let moof_len = moof.len() as i32;
    if let Some(off) = video_patch_off {
        let data_off = moof_len + 8;
        moof[off..off + 4].copy_from_slice(&data_off.to_be_bytes());
    }
    if let Some(off) = audio_patch_off {
        let data_off = moof_len + 8 + video_data_total as i32;
        moof[off..off + 4].copy_from_slice(&data_off.to_be_bytes());
    }

    let mdat_size = (8 + video_data_total + audio_data_total) as u32;
    let mut out = Vec::with_capacity(moof.len() + mdat_size as usize);
    out.extend_from_slice(&moof);
    out.extend_from_slice(&mdat_size.to_be_bytes());
    out.extend_from_slice(b"mdat");
    for v in video_samples {
        out.extend_from_slice(&v.avcc_data);
    }
    for a in aac_frames {
        out.extend_from_slice(a);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_h264_annexb_to_avcc_and_init_segment() {
        let sps = [0x67u8, 0x64, 0x00, 0x28, 0xAC, 0xD9];
        let pps = [0x68u8, 0xEE, 0x3C, 0xB0];
        let mut seq = Vec::new();
        seq.extend_from_slice(&[0, 0, 0, 1]);
        seq.extend_from_slice(&sps);
        seq.extend_from_slice(&[0, 0, 0, 1]);
        seq.extend_from_slice(&pps);

        let avcc = parse_h264_config_to_avcc(&seq).expect("build avcC");
        assert_eq!(avcc[0], 1);
        assert_eq!(avcc[1], 0x64);
        assert_eq!(avcc[4], 0xFF);

        let init = build_fmp4_init_segment(1920, 1080, Some(&avcc), Some((48000, &[0x11, 0x90])));
        assert_eq!(&init[4..8], b"ftyp");
        assert!(init.windows(4).any(|w| w == b"moov"));
        assert!(init.windows(4).any(|w| w == b"avcC"));
        assert!(init.windows(4).any(|w| w == b"mp4a"));
        assert!(init.windows(4).any(|w| w == b"esds"));
        assert!(init.windows(4).any(|w| w == b"mvex"));
    }

    #[cfg(windows)]
    #[test]
    fn test_remux_eac3_mkv_to_fmp4_with_audible_aac() {
        use crate::mf_decoder::{DecodedPacket, MfMediaDecoder};
        use std::fs::File;
        use std::io::BufWriter;

        let Some(mkv_env) = std::env::var_os("CINERUST_TEST_MKV") else {
            return;
        };
        let mkv = Path::new(&mkv_env);
        if !mkv.exists() {
            return;
        }

        let tmp_mp4 = std::env::temp_dir().join("cinerust_remux_aac_test.mp4");
        let stop = AtomicBool::new(false);
        let bytes_written = {
            let f = File::create(&tmp_mp4).expect("create temp remux mp4");
            let mut bw = BufWriter::new(f);
            stream_remuxed_fmp4(mkv, 60.0, Some(0), Some(3.0), &stop, &mut bw)
                .expect("remux DDP5.1 MKV to fMP4+AAC")
        };
        assert!(bytes_written > 100_000, "expected substantial fMP4 bytes, got {bytes_written}");

        // Verify the remuxed fMP4 opens cleanly in Windows Media Foundation with BOTH H.264 + AAC!
        let mut dec = MfMediaDecoder::open(&tmp_mp4).expect("open remuxed fMP4 in MF");
        let info = dec.info().clone();
        assert!(info.has_video, "remuxed fMP4 missing video");
        assert!(info.has_audio, "remuxed fMP4 missing AAC audio");
        assert_eq!(info.width, 1920);
        assert!(
            info.native_audio_codec.to_ascii_lowercase().contains("aac"),
            "expected AAC audio codec in remuxed fMP4, got {}",
            info.native_audio_codec
        );

        let mut v_frames = 0usize;
        let mut a_samples = 0usize;
        let mut peak = 0.0f32;
        for _ in 0..300 {
            match dec.read_next_packet().expect("read remuxed fMP4 packet") {
                DecodedPacket::Video(_) => v_frames += 1,
                DecodedPacket::Audio(ac) => {
                    a_samples += ac.samples.len();
                    for &s in &ac.samples {
                        peak = peak.max(s.abs());
                    }
                }
                DecodedPacket::EndOfStream => break,
            }
            if v_frames >= 10 && a_samples >= 16384 && peak > 0.01 {
                break;
            }
        }
        println!(
            "Remuxed fMP4 verified: bytes={bytes_written} | {}x{} | audio='{}' {}Hz {}ch | v_frames={v_frames} | a_samples={a_samples} | peak={peak:.4}",
            info.width, info.height, info.native_audio_codec, info.audio_sample_rate, info.audio_channels
        );
        assert!(v_frames >= 5, "expected decoded H.264 frames from fMP4");
        assert!(a_samples >= 4096, "expected decoded AAC samples from fMP4");
        assert!(peak > 0.005, "expected audible non-silent AAC waveform, peak={peak}");

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    #[cfg(windows)]
    #[test]
    fn test_remux_bounded_fragments_across_02_51() {
        let Some(mkv_env) = std::env::var_os("CINERUST_TEST_MKV") else {
            return;
        };
        let mkv = Path::new(&mkv_env);
        if !mkv.exists() {
            return;
        }

        struct FragmentSizeTracker {
            max_write: usize,
            writes: usize,
            total: usize,
        }
        impl Write for FragmentSizeTracker {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.max_write = self.max_write.max(buf.len());
                self.writes += 1;
                self.total += buf.len();
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut tracker = FragmentSizeTracker {
            max_write: 0,
            writes: 0,
            total: 0,
        };
        let stop = AtomicBool::new(false);
        let written = stream_remuxed_fmp4(mkv, 166.0, Some(0), Some(7.0), &stop, &mut tracker)
            .expect("remux across 02:51 cleanly");
        println!(
            "Bounded remux across 02:51 verified: total={written}B | writes={} | max_frag={}B",
            tracker.writes, tracker.max_write
        );
        assert!(written > 200_000, "expected substantial remux output across 02:51");
        assert!(tracker.writes >= 4, "expected multiple bounded fragments, got {}", tracker.writes);
        assert!(
            tracker.max_write <= 3 * 1024 * 1024,
            "fragment too large for smooth Wi-Fi streaming: {}B",
            tracker.max_write
        );
    }
}
