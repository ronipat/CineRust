use crate::audio_out::GraphicEq5;
use crate::mf_decoder::{DecodedPacket, MfMediaDecoder};
use crate::sample_gen::{
    draw_text_rgba_top_down, render_smpte_bgra_top_down, synthesize_test_audio_sample,
};
use crate::video_fx::{process_frame_rgba, VideoFxConfig};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

#[cfg(windows)]
use windows::core::HSTRING;
#[cfg(windows)]
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFByteStream, IMFSinkWriter, MFAudioFormat_AAC, MFAudioFormat_PCM,
    MFCreateAttributes, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFMediaType_Audio, MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_H264,
    MFVideoFormat_RGB32, MFVideoInterlace_Progressive, MFSTARTUP_FULL, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION,
};
#[cfg(windows)]
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

/// Summary returned after transcoding or exporting a clip.
#[derive(Debug, Clone)]
pub struct TranscodeSummary {
    pub output_path: String,
    pub video_frames_written: u64,
    pub audio_samples_written: u64,
    pub output_bytes: u64,
}

#[cfg(windows)]
struct MfSessionGuard;

#[cfg(windows)]
impl MfSessionGuard {
    fn start() -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL)
                .map_err(|e| format!("MFStartup failed: {e}"))?;
        }
        Ok(Self)
    }
}

#[cfg(windows)]
impl Drop for MfSessionGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// Synthesizes a genuine H.264 (`avc1`) + AAC (`mp4a`) ISO-BMFF `.mp4` test movie
/// using Windows Media Foundation `IMFSinkWriter`.
#[cfg(windows)]
pub fn encode_h264_aac_mp4_sample(
    mp4_path: &Path,
    duration_secs: f64,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<(), String> {
    let _mf = MfSessionGuard::start()?;
    let w = (width.max(64) + 1) & !1;
    let h = (height.max(64) + 1) & !1;
    let fps = fps.max(1);
    let sample_rate = 44100u32;
    let num_frames = ((duration_secs * fps as f64).round() as u32).max(1);
    let frame_dur_100ns = 10_000_000i64 / fps as i64;

    let (writer, v_stream_opt, a_stream_opt) =
        unsafe { create_h264_aac_sink_writer(mp4_path, true, w, h, fps, 1, Some(sample_rate))? };
    let v_idx = v_stream_opt.ok_or_else(|| "Missing video sink stream".to_string())?;

    let mut bgra_buf = vec![0u8; (w * h * 4) as usize];
    let mut audio_cursor = 0u64;
    let total_audio_frames = ((num_frames as f64 / fps as f64) * sample_rate as f64).round() as u64;

    for f in 0..num_frames {
        let t_secs = f as f64 / fps as f64;
        render_smpte_bgra_top_down(&mut bgra_buf, w, h, f, num_frames, t_secs);
        let v_pts = f as i64 * frame_dur_100ns;
        unsafe {
            write_mf_buffer_sample(&writer, v_idx, &bgra_buf, v_pts, frame_dur_100ns)?;
        }

        if let Some(a_idx) = a_stream_opt {
            let target_end = (((f + 1) as f64 / fps as f64) * sample_rate as f64)
                .round()
                .min(total_audio_frames as f64) as u64;
            let count = target_end.saturating_sub(audio_cursor);
            if count > 0 {
                let mut pcm = Vec::with_capacity(count as usize * 4);
                for s in 0..count {
                    let idx = audio_cursor + s;
                    let t = idx as f64 / sample_rate as f64;
                    let (l, r) = synthesize_test_audio_sample(t);
                    pcm.extend_from_slice(&l.to_le_bytes());
                    pcm.extend_from_slice(&r.to_le_bytes());
                }
                let a_pts = (audio_cursor as i64 * 10_000_000) / sample_rate as i64;
                let a_dur = (count as i64 * 10_000_000) / sample_rate as i64;
                unsafe {
                    write_mf_buffer_sample(&writer, a_idx, &pcm, a_pts, a_dur)?;
                }
                audio_cursor = target_end;
            }
        }
    }

    unsafe {
        writer
            .Finalize()
            .map_err(|e| format!("IMFSinkWriter::Finalize failed: {e}"))?;
    }
    Ok(())
}

/// Transcodes a full file or `[start_secs..end_secs]` A-B clip into an H.264 + AAC `.mp4`
/// with the active `VideoFxConfig` and 5-band `GraphicEq5` baked into the output.
#[cfg(windows)]
pub fn transcode_clip_to_mp4(
    src_path: &Path,
    dst_mp4_path: &Path,
    start_secs: f64,
    end_secs: f64,
    fx: &VideoFxConfig,
    eq_gains: [f32; 5],
    eq_enabled: bool,
) -> Result<TranscodeSummary, String> {
    let _mf = MfSessionGuard::start()?;
    let mut decoder = MfMediaDecoder::open(src_path)?;
    let info = decoder.info().clone();
    if !info.has_video && !info.has_audio {
        return Err("Source file contains no video or audio streams".to_string());
    }

    let start = start_secs.max(0.0);
    let end = if end_secs > start + 0.05 {
        end_secs
    } else if info.duration_secs > start + 0.05 {
        info.duration_secs
    } else {
        f64::MAX
    };

    if start > 0.01 {
        decoder.seek_seconds(start)?;
    }

    let even_w = if info.has_video {
        (info.width.max(16) + 1) & !1
    } else {
        0
    };
    let even_h = if info.has_video {
        (info.height.max(16) + 1) & !1
    } else {
        0
    };
    let fps_num = (info.fps.clamp(1.0, 120.0) * 1000.0).round() as u32;
    let fps_den = 1000u32;
    let frame_dur_100ns = (10_000_000.0 / info.fps.clamp(1.0, 120.0)).round() as i64;

    let target_sr = if info.has_audio {
        Some(if info.audio_sample_rate == 48000 {
            48000
        } else {
            44100
        })
    } else {
        None
    };

    let (writer, v_stream_opt, a_stream_opt) = unsafe {
        create_h264_aac_sink_writer(
            dst_mp4_path,
            info.has_video,
            even_w,
            even_h,
            fps_num,
            fps_den,
            target_sr,
        )?
    };

    let mut eq = GraphicEq5::default();
    eq.enabled = eq_enabled;
    eq.set_sample_rate(info.audio_sample_rate.max(8000));
    eq.set_gains(eq_gains);

    let mut video_frames_written = 0u64;
    let mut audio_samples_written = 0u64;
    let mut last_v_pts = -1i64;
    let mut bgra_scratch = Vec::new();

    loop {
        match decoder.read_next_packet()? {
            DecodedPacket::EndOfStream => break,
            DecodedPacket::Video(vf) => {
                if vf.pts_secs + 0.015 < start {
                    continue;
                }
                if vf.pts_secs > end + 0.02 {
                    if !info.has_audio || audio_samples_written > 0 {
                        break;
                    }
                    continue;
                }
                if let Some(v_idx) = v_stream_opt {
                    let (rgba, _) = process_frame_rgba(&vf.rgba, vf.width, vf.height, fx);
                    rgba_to_top_down_bgra(
                        &rgba,
                        vf.width,
                        vf.height,
                        even_w,
                        even_h,
                        &mut bgra_scratch,
                    );
                    let mut pts_100ns = ((vf.pts_secs - start).max(0.0) * 10_000_000.0).round() as i64;
                    if pts_100ns <= last_v_pts {
                        pts_100ns = last_v_pts + frame_dur_100ns.max(1);
                    }
                    last_v_pts = pts_100ns;
                    unsafe {
                        write_mf_buffer_sample(
                            &writer,
                            v_idx,
                            &bgra_scratch,
                            pts_100ns,
                            frame_dur_100ns,
                        )?;
                    }
                    video_frames_written += 1;
                }
            }
            DecodedPacket::Audio(mut ac) => {
                if ac.pts_secs + 0.05 < start {
                    continue;
                }
                if ac.pts_secs > end + 0.02 {
                    break;
                }
                if let (Some(a_idx), Some(out_sr)) = (a_stream_opt, target_sr) {
                    eq.process_stereo_in_place(&mut ac.samples);
                    let resampled = resample_stereo_f32(&ac.samples, ac.sample_rate, out_sr);
                    let frames = (resampled.len() / 2) as u64;
                    if frames == 0 {
                        continue;
                    }
                    let mut pcm = Vec::with_capacity(frames as usize * 4);
                    for s in resampled {
                        pcm.extend_from_slice(
                            &((s * 32767.0).clamp(-32767.0, 32767.0) as i16).to_le_bytes(),
                        );
                    }
                    let a_pts = (audio_samples_written as i64 * 10_000_000) / out_sr as i64;
                    let a_dur = (frames as i64 * 10_000_000) / out_sr as i64;
                    unsafe {
                        write_mf_buffer_sample(&writer, a_idx, &pcm, a_pts, a_dur)?;
                    }
                    audio_samples_written += frames;
                }
            }
        }
    }

    unsafe {
        writer
            .Finalize()
            .map_err(|e| format!("IMFSinkWriter::Finalize failed: {e}"))?;
    }

    let output_bytes = std::fs::metadata(dst_mp4_path).map(|m| m.len()).unwrap_or(0);
    Ok(TranscodeSummary {
        output_path: dst_mp4_path.to_string_lossy().into_owned(),
        video_frames_written,
        audio_samples_written,
        output_bytes,
    })
}

/// Extracts audio from `src_path` (`start_secs..end_secs`) with 5-band Graphic EQ into a Stereo 16-bit WAV.
pub fn export_audio_to_wav(
    src_path: &Path,
    dst_wav_path: &Path,
    start_secs: f64,
    end_secs: f64,
    eq_gains: [f32; 5],
    eq_enabled: bool,
) -> Result<TranscodeSummary, String> {
    let mut decoder = MfMediaDecoder::open(src_path)?;
    let info = decoder.info().clone();
    if !info.has_audio {
        return Err("Source media does not contain an audio stream".to_string());
    }

    let start = start_secs.max(0.0);
    let end = if end_secs > start + 0.05 {
        end_secs
    } else if info.duration_secs > start + 0.05 {
        info.duration_secs
    } else {
        f64::MAX
    };

    if start > 0.01 {
        decoder.seek_seconds(start)?;
    }

    let sr = info.audio_sample_rate.max(8000);
    let mut eq = GraphicEq5::default();
    eq.enabled = eq_enabled;
    eq.set_sample_rate(sr);
    eq.set_gains(eq_gains);

    let file = File::create(dst_wav_path).map_err(|e| format!("Failed to create WAV: {e}"))?;
    let mut w = BufWriter::new(file);
    // Placeholder 44-byte WAV header
    w.write_all(&[0u8; 44]).map_err(|e| e.to_string())?;

    loop {
        match decoder.read_next_packet()? {
            DecodedPacket::EndOfStream => break,
            DecodedPacket::Video(_) => {}
            DecodedPacket::Audio(mut ac) => {
                if ac.pts_secs + 0.05 < start {
                    continue;
                }
                if ac.pts_secs > end + 0.02 {
                    break;
                }
                eq.process_stereo_in_place(&mut ac.samples);
                for s in ac.samples {
                    let v = (s * 32767.0).clamp(-32767.0, 32767.0) as i16;
                    w.write_all(&v.to_le_bytes()).map_err(|e| e.to_string())?;
                }
            }
        }
    }
    w.flush().map_err(|e| e.to_string())?;

    let mut raw_file = w.into_inner().map_err(|e| e.to_string())?;
    let total_len = raw_file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let data_bytes = total_len.saturating_sub(44) as u32;
    let riff_size = data_bytes.saturating_add(36);

    raw_file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    raw_file.write_all(b"RIFF").map_err(|e| e.to_string())?;
    raw_file.write_all(&riff_size.to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.write_all(b"WAVEfmt ").map_err(|e| e.to_string())?;
    raw_file.write_all(&16u32.to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.write_all(&1u16.to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.write_all(&2u16.to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.write_all(&sr.to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.write_all(&(sr * 4).to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.write_all(&4u16.to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.write_all(&16u16.to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.write_all(b"data").map_err(|e| e.to_string())?;
    raw_file.write_all(&data_bytes.to_le_bytes()).map_err(|e| e.to_string())?;
    raw_file.flush().map_err(|e| e.to_string())?;

    Ok(TranscodeSummary {
        output_path: dst_wav_path.to_string_lossy().into_owned(),
        video_frames_written: 0,
        audio_samples_written: (data_bytes / 4) as u64,
        output_bytes: total_len,
    })
}

/// Generates a `cols x rows` (e.g., 4x3) cinema storyboard contact sheet PNG with timestamp badges.
pub fn export_storyboard_contact_sheet(
    src_path: &Path,
    dst_png_path: &Path,
    cols: u32,
    rows: u32,
    fx: &VideoFxConfig,
) -> Result<(), String> {
    let mut decoder = MfMediaDecoder::open(src_path)?;
    let info = decoder.info().clone();
    if !info.has_video {
        return Err("Storyboard requires a video stream".to_string());
    }
    let dur = info.duration_secs.max(0.5);
    let cols = cols.clamp(2, 6);
    let rows = rows.clamp(1, 6);
    let tile_w = 320u32;
    let tile_h = 180u32;
    let gap = 12u32;
    let header_h = 40u32;

    let sheet_w = cols * tile_w + (cols + 1) * gap;
    let sheet_h = header_h + rows * tile_h + (rows + 1) * gap;
    let mut canvas = vec![0u8; (sheet_w * sheet_h * 4) as usize];

    // Fill obsidian cinema canvas
    for px in canvas.chunks_exact_mut(4) {
        px[0] = 13;
        px[1] = 15;
        px[2] = 20;
        px[3] = 255;
    }

    let title = format!(
        "CINERUST STORYBOARD {}X{}  {}X{}  {:.1}S",
        cols, rows, info.width, info.height, dur
    );
    draw_text_rgba_top_down(&mut canvas, sheet_w, sheet_h, gap, 14, 2, &title, [0, 210, 255]);

    let total_tiles = cols * rows;
    for i in 0..total_tiles {
        let target_t = ((i as f64 + 0.5) / total_tiles as f64) * dur;
        let _ = decoder.seek_seconds(target_t);

        let mut captured = None;
        for _ in 0..24 {
            match decoder.read_next_packet() {
                Ok(DecodedPacket::Video(vf)) => {
                    captured = Some(vf);
                    break;
                }
                Ok(DecodedPacket::Audio(_)) => {}
                Ok(DecodedPacket::EndOfStream) | Err(_) => break,
            }
        }

        let col = i % cols;
        let row = i / cols;
        let ox = gap + col * (tile_w + gap);
        let oy = header_h + gap + row * (tile_h + gap);

        if let Some(vf) = captured {
            let (fx_rgba, _) = process_frame_rgba(&vf.rgba, vf.width, vf.height, fx);
            blit_scaled_rgba(
                &fx_rgba,
                vf.width,
                vf.height,
                &mut canvas,
                sheet_w,
                ox,
                oy,
                tile_w,
                tile_h,
            );

            // Dark translucent timestamp pill at bottom-left of tile
            let badge_w = 104u32;
            let badge_h = 18u32;
            for by in (oy + tile_h - badge_h - 4)..(oy + tile_h - 4) {
                for bx in (ox + 6)..(ox + 6 + badge_w) {
                    let dst = ((by * sheet_w + bx) * 4) as usize;
                    canvas[dst] = 10;
                    canvas[dst + 1] = 14;
                    canvas[dst + 2] = 20;
                }
            }
            let mins = (vf.pts_secs / 60.0).floor() as u32;
            let rem = vf.pts_secs - (mins as f64 * 60.0);
            let stamp = format!("{mins:02}:{rem:05.2}");
            draw_text_rgba_top_down(
                &mut canvas,
                sheet_w,
                sheet_h,
                ox + 12,
                oy + tile_h - 17,
                2,
                &stamp,
                [255, 184, 0],
            );
        }
    }

    image::save_buffer(
        dst_png_path,
        &canvas,
        sheet_w,
        sheet_h,
        image::ColorType::Rgba8,
    )
    .map_err(|e| format!("Failed to save storyboard PNG: {e}"))
}

#[allow(clippy::too_many_arguments)]
fn blit_scaled_rgba(
    src: &[u8],
    sw: u32,
    sh: u32,
    dst: &mut [u8],
    dst_stride_px: u32,
    dx0: u32,
    dy0: u32,
    tw: u32,
    th: u32,
) {
    if sw == 0 || sh == 0 || tw == 0 || th == 0 {
        return;
    }
    for y in 0..th {
        let sy = ((y as u64 * sh as u64) / th as u64).min(sh as u64 - 1) as usize;
        for x in 0..tw {
            let sx = ((x as u64 * sw as u64) / tw as u64).min(sw as u64 - 1) as usize;
            let s_idx = (sy * sw as usize + sx) * 4;
            let d_idx = (((dy0 + y) * dst_stride_px + (dx0 + x)) * 4) as usize;
            dst[d_idx] = src[s_idx];
            dst[d_idx + 1] = src[s_idx + 1];
            dst[d_idx + 2] = src[s_idx + 2];
            dst[d_idx + 3] = 255;
        }
    }
}

fn rgba_to_top_down_bgra(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    out_bgra: &mut Vec<u8>,
) {
    out_bgra.resize((dst_w * dst_h * 4) as usize, 0);
    let copy_w = src_w.min(dst_w) as usize;
    let copy_h = src_h.min(dst_h) as usize;
    for y in 0..copy_h {
        let src_row = y * src_w as usize * 4;
        let dst_row = y * dst_w as usize * 4;
        for x in 0..copy_w {
            let s = src_row + x * 4;
            let d = dst_row + x * 4;
            out_bgra[d] = rgba[s + 2];
            out_bgra[d + 1] = rgba[s + 1];
            out_bgra[d + 2] = rgba[s];
            out_bgra[d + 3] = 255;
        }
    }
}

fn resample_stereo_f32(input: &[f32], in_sr: u32, out_sr: u32) -> Vec<f32> {
    if in_sr == out_sr || input.len() < 4 {
        return input.to_vec();
    }
    let in_frames = input.len() / 2;
    let ratio = out_sr as f64 / in_sr as f64;
    let out_frames = ((in_frames as f64 * ratio).round() as usize).max(1);
    let mut out = Vec::with_capacity(out_frames * 2);
    for o in 0..out_frames {
        let src_pos = (o as f64 / ratio).min((in_frames - 1) as f64);
        let i0 = src_pos.floor() as usize;
        let i1 = (i0 + 1).min(in_frames - 1);
        let frac = (src_pos - i0 as f64) as f32;
        out.push(input[i0 * 2] * (1.0 - frac) + input[i1 * 2] * frac);
        out.push(input[i0 * 2 + 1] * (1.0 - frac) + input[i1 * 2 + 1] * frac);
    }
    out
}

#[cfg(windows)]
unsafe fn create_h264_aac_sink_writer(
    mp4_path: &Path,
    has_video: bool,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    audio_sr: Option<u32>,
) -> Result<(IMFSinkWriter, Option<u32>, Option<u32>), String> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 2).map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
    if let Some(ref a) = attrs {
        let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
    }

    let url = HSTRING::from(mp4_path.as_os_str());
    let writer = MFCreateSinkWriterFromURL(&url, None::<&IMFByteStream>, attrs.as_ref())
        .map_err(|e| format!("MFCreateSinkWriterFromURL failed: {e}"))?;

    let mut video_stream_idx = None;
    if has_video && width > 0 && height > 0 {
        let frame_size = ((width as u64) << 32) | (height as u64);
        let frame_rate = ((fps_num.max(1) as u64) << 32) | (fps_den.max(1) as u64);
        let par = (1u64 << 32) | 1u64;

        let out_mt = windows::Win32::Media::MediaFoundation::MFCreateMediaType()
            .map_err(|e| format!("MFCreateMediaType(video out) failed: {e}"))?;
        out_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
        out_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
        out_mt.SetUINT32(&MF_MT_AVG_BITRATE, 1_800_000).map_err(|e| e.to_string())?;
        out_mt
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| e.to_string())?;
        out_mt.SetUINT64(&MF_MT_FRAME_SIZE, frame_size).map_err(|e| e.to_string())?;
        out_mt.SetUINT64(&MF_MT_FRAME_RATE, frame_rate).map_err(|e| e.to_string())?;
        out_mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par).map_err(|e| e.to_string())?;

        let v_idx = writer
            .AddStream(&out_mt)
            .map_err(|e| format!("AddStream(H.264) failed: {e}"))?;

        let in_mt = windows::Win32::Media::MediaFoundation::MFCreateMediaType()
            .map_err(|e| format!("MFCreateMediaType(video in) failed: {e}"))?;
        in_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
        in_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|e| e.to_string())?;
        in_mt
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| e.to_string())?;
        in_mt.SetUINT64(&MF_MT_FRAME_SIZE, frame_size).map_err(|e| e.to_string())?;
        in_mt.SetUINT64(&MF_MT_FRAME_RATE, frame_rate).map_err(|e| e.to_string())?;
        in_mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par).map_err(|e| e.to_string())?;
        // Positive stride signals top-down BGRA rows
        in_mt.SetUINT32(&MF_MT_DEFAULT_STRIDE, width * 4).map_err(|e| e.to_string())?;

        writer
            .SetInputMediaType(v_idx, &in_mt, None::<&IMFAttributes>)
            .map_err(|e| format!("SetInputMediaType(RGB32->H264) failed: {e}"))?;
        video_stream_idx = Some(v_idx);
    }

    let mut audio_stream_idx = None;
    if let Some(sr) = audio_sr {
        let mut added_audio = None;
        for avg_bytes_per_sec in [16000u32, 20000, 24000, 12000] {
            let out_mt = windows::Win32::Media::MediaFoundation::MFCreateMediaType()
                .map_err(|e| format!("MFCreateMediaType(audio out) failed: {e}"))?;
            let _ = out_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio);
            let _ = out_mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC);
            let _ = out_mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sr);
            let _ = out_mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2);
            let _ = out_mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16);
            let _ = out_mt.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes_per_sec);

            if let Ok(a_idx) = writer.AddStream(&out_mt) {
                let in_mt = windows::Win32::Media::MediaFoundation::MFCreateMediaType()
                    .map_err(|e| format!("MFCreateMediaType(audio in) failed: {e}"))?;
                let _ = in_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio);
                let _ = in_mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM);
                let _ = in_mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sr);
                let _ = in_mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2);
                let _ = in_mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16);
                let _ = in_mt.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4);
                let _ = in_mt.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sr * 4);

                if writer
                    .SetInputMediaType(a_idx, &in_mt, None::<&IMFAttributes>)
                    .is_ok()
                {
                    added_audio = Some(a_idx);
                    break;
                }
            }
        }
        audio_stream_idx = added_audio;
    }

    writer
        .BeginWriting()
        .map_err(|e| format!("IMFSinkWriter::BeginWriting failed: {e}"))?;

    Ok((writer, video_stream_idx, audio_stream_idx))
}

#[cfg(windows)]
unsafe fn write_mf_buffer_sample(
    writer: &IMFSinkWriter,
    stream_idx: u32,
    bytes: &[u8],
    pts_100ns: i64,
    dur_100ns: i64,
) -> Result<(), String> {
    let buf = MFCreateMemoryBuffer(bytes.len() as u32)
        .map_err(|e| format!("MFCreateMemoryBuffer failed: {e}"))?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    buf.Lock(&mut ptr, None, None)
        .map_err(|e| format!("IMFMediaBuffer::Lock failed: {e}"))?;
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    let _ = buf.Unlock();
    buf.SetCurrentLength(bytes.len() as u32)
        .map_err(|e| format!("SetCurrentLength failed: {e}"))?;

    let sample = MFCreateSample().map_err(|e| format!("MFCreateSample failed: {e}"))?;
    sample.AddBuffer(&buf).map_err(|e| format!("AddBuffer failed: {e}"))?;
    sample
        .SetSampleTime(pts_100ns)
        .map_err(|e| format!("SetSampleTime failed: {e}"))?;
    sample
        .SetSampleDuration(dur_100ns.max(1))
        .map_err(|e| format!("SetSampleDuration failed: {e}"))?;

    writer
        .WriteSample(stream_idx, &sample)
        .map_err(|e| format!("WriteSample failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::probe_media_file;
    use std::fs;

    #[test]
    fn test_h264_aac_mp4_encode_transcode_and_storyboard() {
        let dir = std::env::temp_dir().join("cinerust_transcoder_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mp4_path = dir.join("encoded_test.mp4");
        encode_h264_aac_mp4_sample(&mp4_path, 2.0, 480, 270, 30).expect("encode H.264+AAC MP4");
        assert!(fs::metadata(&mp4_path).unwrap().len() > 15_000);

        let probe = probe_media_file(&mp4_path).expect("probe encoded MP4");
        assert!(probe.container_format.contains("ISO-BMFF"));
        assert_eq!(probe.detected_video_codec.as_deref(), Some("H.264 / MPEG-4 AVC"));
        assert_eq!(probe.detected_audio_codec.as_deref(), Some("AAC (MPEG-4 Audio)"));
        assert_eq!(probe.resolution, Some((480, 270)));

        // Verify orientation via MfMediaDecoder: top row should contain SMPTE color bars (not dark grid)
        let mut dec = MfMediaDecoder::open(&mp4_path).expect("open encoded MP4 in MF");
        let mut first_frame = None;
        for _ in 0..30 {
            if let DecodedPacket::Video(vf) = dec.read_next_packet().expect("read frame") {
                first_frame = Some(vf);
                break;
            }
        }
        let vf = first_frame.expect("decoded video frame from encoded MP4");
        let top_row_avg_luma: f64 = vf.rgba[..(480 * 4)]
            .chunks_exact(4)
            .map(|px| 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64)
            .sum::<f64>()
            / 480.0;
        assert!(
            top_row_avg_luma > 60.0,
            "top row should hold bright SMPTE color bars (top-down), got avg luma {top_row_avg_luma:.1}"
        );

        // Clip transcode with Sepia FX + EQ
        let clip_path = dir.join("trimmed_fx.mp4");
        let fx = VideoFxConfig {
            filter_mode: crate::video_fx::VideoFilterMode::Sepia,
            ..Default::default()
        };
        let summary = transcode_clip_to_mp4(
            &mp4_path,
            &clip_path,
            0.2,
            1.4,
            &fx,
            [3.0, 0.0, 2.0, 0.0, 1.0],
            true,
        )
        .expect("transcode clip to MP4");
        assert!(summary.video_frames_written >= 15);
        assert!(summary.output_bytes > 5_000);

        // WAV extraction
        let wav_out = dir.join("extracted.wav");
        let wav_sum =
            export_audio_to_wav(&mp4_path, &wav_out, 0.0, 1.0, [0.0; 5], false).expect("extract WAV");
        assert!(wav_sum.audio_samples_written > 10_000);
        assert!(wav_sum.output_bytes > 40_000);

        // 4x3 Storyboard PNG
        let board_path = dir.join("storyboard.png");
        export_storyboard_contact_sheet(&mp4_path, &board_path, 4, 3, &VideoFxConfig::default())
            .expect("export storyboard PNG");
        assert!(fs::metadata(&board_path).unwrap().len() > 20_000);

        let _ = fs::remove_dir_all(&dir);
    }
}
