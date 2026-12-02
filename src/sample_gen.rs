use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

/// Paths to the default procedurally generated test media suite.
#[derive(Debug, Clone)]
pub struct GeneratedSamples {
    pub test_mp4_path: PathBuf,
    pub test_avi_path: PathBuf,
    pub test_srt_path: PathBuf,
    pub test_wav_path: PathBuf,
}

/// Ensures the default H.264/AAC MP4, SMPTE AVI, SubRip subtitles, and stereo WAV exist in `dir`.
pub fn ensure_default_samples(dir: &Path) -> Result<GeneratedSamples, String> {
    fs::create_dir_all(dir).map_err(|e| format!("Failed to create samples directory: {e}"))?;
    let mp4_path = dir.join("smpte_h264_aac_test.mp4");
    let mp4_srt_path = dir.join("smpte_h264_aac_test.srt");
    let avi_path = dir.join("smpte_hd_test_av.avi");
    let srt_path = dir.join("smpte_hd_test_av.srt");
    let wav_path = dir.join("stereo_harmonic_sweep.wav");

    if !avi_path.exists() || !srt_path.exists() {
        generate_test_avi(&avi_path, &srt_path, 5.0, 480, 270, 30)?;
    }
    if !mp4_path.exists() {
        crate::transcoder::encode_h264_aac_mp4_sample(&mp4_path, 5.0, 480, 270, 30)?;
    }
    if !mp4_srt_path.exists() {
        write_test_srt(&mp4_srt_path)?;
    }
    if !wav_path.exists() {
        generate_test_wav(&wav_path, 6.0, 44100)?;
    }

    Ok(GeneratedSamples {
        test_mp4_path: mp4_path,
        test_avi_path: avi_path,
        test_srt_path: srt_path,
        test_wav_path: wav_path,
    })
}

/// Generates a standards-compliant RIFF AVI (24-bit BGR DIB video + 44.1 kHz 16-bit Stereo PCM)
/// along with a synchronized `.srt` subtitle track for A/V sync, color, and DSP testing.
pub fn generate_test_avi(
    avi_path: &Path,
    srt_path: &Path,
    duration_secs: f64,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<(), String> {
    let fps = fps.max(1);
    let width = width.max(64);
    let height = height.max(64);
    let num_frames = ((duration_secs * fps as f64).round() as u32).max(1);
    let sample_rate = 44100u32;
    let channels = 2u16;
    let bits_per_sample = 16u16;
    let block_align = channels * (bits_per_sample / 8); // 4 bytes
    let byte_rate = sample_rate * block_align as u32;

    let row_stride = ((width * 3 + 3) & !3) as usize;
    let frame_bytes = row_stride * height as usize;

    // Build `hdrl` payload
    let us_per_frame = 1_000_000u32 / fps;
    let total_audio_frames = ((num_frames as f64 / fps as f64) * sample_rate as f64).round() as u32;
    let avg_audio_samples_per_frame = (sample_rate / fps) + 1;
    let max_bytes_per_sec = frame_bytes as u32 * fps + byte_rate;

    let mut avih = Vec::with_capacity(56);
    avih.extend_from_slice(&us_per_frame.to_le_bytes()); // dwMicroSecPerFrame
    avih.extend_from_slice(&max_bytes_per_sec.to_le_bytes()); // dwMaxBytesPerSec
    avih.extend_from_slice(&0u32.to_le_bytes()); // dwPaddingGranularity
    avih.extend_from_slice(&0x0000_0110u32.to_le_bytes()); // AVIF_HASINDEX | AVIF_ISINTERLEAVED
    avih.extend_from_slice(&num_frames.to_le_bytes()); // dwTotalFrames
    avih.extend_from_slice(&0u32.to_le_bytes()); // dwInitialFrames
    avih.extend_from_slice(&2u32.to_le_bytes()); // dwStreams
    avih.extend_from_slice(&(frame_bytes as u32).to_le_bytes()); // dwSuggestedBufferSize
    avih.extend_from_slice(&width.to_le_bytes()); // dwWidth
    avih.extend_from_slice(&height.to_le_bytes()); // dwHeight
    avih.extend_from_slice(&[0u8; 16]); // dwReserved[4]

    // Video strh + strf
    let mut v_strh = Vec::with_capacity(56);
    v_strh.extend_from_slice(b"vids");
    v_strh.extend_from_slice(b"DIB ");
    v_strh.extend_from_slice(&0u32.to_le_bytes()); // dwFlags
    v_strh.extend_from_slice(&0u16.to_le_bytes()); // wPriority
    v_strh.extend_from_slice(&0u16.to_le_bytes()); // wLanguage
    v_strh.extend_from_slice(&0u32.to_le_bytes()); // dwInitialFrames
    v_strh.extend_from_slice(&1u32.to_le_bytes()); // dwScale
    v_strh.extend_from_slice(&fps.to_le_bytes()); // dwRate
    v_strh.extend_from_slice(&0u32.to_le_bytes()); // dwStart
    v_strh.extend_from_slice(&num_frames.to_le_bytes()); // dwLength
    v_strh.extend_from_slice(&(frame_bytes as u32).to_le_bytes()); // dwSuggestedBufferSize
    v_strh.extend_from_slice(&10000u32.to_le_bytes()); // dwQuality
    v_strh.extend_from_slice(&(frame_bytes as u32).to_le_bytes()); // dwSampleSize
    v_strh.extend_from_slice(&0i16.to_le_bytes());
    v_strh.extend_from_slice(&0i16.to_le_bytes());
    v_strh.extend_from_slice(&(width as i16).to_le_bytes());
    v_strh.extend_from_slice(&(height as i16).to_le_bytes());

    let mut v_strf = Vec::with_capacity(40);
    v_strf.extend_from_slice(&40u32.to_le_bytes()); // biSize
    v_strf.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    v_strf.extend_from_slice(&(height as i32).to_le_bytes()); // biHeight (+ = bottom-up BGR DIB)
    v_strf.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    v_strf.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
    v_strf.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    v_strf.extend_from_slice(&(frame_bytes as u32).to_le_bytes()); // biSizeImage
    v_strf.extend_from_slice(&0i32.to_le_bytes());
    v_strf.extend_from_slice(&0i32.to_le_bytes());
    v_strf.extend_from_slice(&0u32.to_le_bytes());
    v_strf.extend_from_slice(&0u32.to_le_bytes());

    let v_strl = wrap_list(
        b"strl",
        &[wrap_chunk(b"strh", &v_strh), wrap_chunk(b"strf", &v_strf)].concat(),
    );

    // Audio strh + strf
    let mut a_strh = Vec::with_capacity(56);
    a_strh.extend_from_slice(b"auds");
    a_strh.extend_from_slice(&[0u8; 4]);
    a_strh.extend_from_slice(&0u32.to_le_bytes());
    a_strh.extend_from_slice(&0u16.to_le_bytes());
    a_strh.extend_from_slice(&0u16.to_le_bytes());
    a_strh.extend_from_slice(&0u32.to_le_bytes());
    a_strh.extend_from_slice(&(block_align as u32).to_le_bytes()); // dwScale
    a_strh.extend_from_slice(&byte_rate.to_le_bytes()); // dwRate
    a_strh.extend_from_slice(&0u32.to_le_bytes()); // dwStart
    a_strh.extend_from_slice(&total_audio_frames.to_le_bytes()); // dwLength
    a_strh.extend_from_slice(&(avg_audio_samples_per_frame * block_align as u32).to_le_bytes());
    a_strh.extend_from_slice(&u32::MAX.to_le_bytes());
    a_strh.extend_from_slice(&(block_align as u32).to_le_bytes());
    a_strh.extend_from_slice(&[0u8; 8]);

    let mut a_strf = Vec::with_capacity(18);
    a_strf.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    a_strf.extend_from_slice(&channels.to_le_bytes());
    a_strf.extend_from_slice(&sample_rate.to_le_bytes());
    a_strf.extend_from_slice(&byte_rate.to_le_bytes());
    a_strf.extend_from_slice(&block_align.to_le_bytes());
    a_strf.extend_from_slice(&bits_per_sample.to_le_bytes());
    a_strf.extend_from_slice(&0u16.to_le_bytes()); // cbSize

    let a_strl = wrap_list(
        b"strl",
        &[wrap_chunk(b"strh", &a_strh), wrap_chunk(b"strf", &a_strf)].concat(),
    );

    let hdrl = wrap_list(b"hdrl", &[wrap_chunk(b"avih", &avih), v_strl, a_strl].concat());

    // Build `movi` payload and `idx1` table
    let mut movi_payload = Vec::with_capacity(
        4 + num_frames as usize * (frame_bytes + 8 + (sample_rate / fps) as usize * 4 + 16),
    );
    movi_payload.extend_from_slice(b"movi");

    let mut idx1_entries: Vec<([u8; 4], u32, u32, u32)> =
        Vec::with_capacity(num_frames as usize * 2);
    let mut frame_buf = vec![0u8; frame_bytes];
    let mut audio_cursor = 0u32;

    for f in 0..num_frames {
        let t_secs = f as f64 / fps as f64;
        render_smpte_test_frame(&mut frame_buf, width, height, row_stride, f, num_frames, t_secs);

        let v_offset = movi_payload.len() as u32;
        movi_payload.extend_from_slice(b"00dc");
        movi_payload.extend_from_slice(&(frame_bytes as u32).to_le_bytes());
        movi_payload.extend_from_slice(&frame_buf);
        if frame_bytes & 1 == 1 {
            movi_payload.push(0);
        }
        idx1_entries.push((*b"00dc", 0x0000_0010, v_offset, frame_bytes as u32));

        // Exact sample target up to frame f + 1 to maintain zero drift
        let target_audio_end = (((f + 1) as f64 / fps as f64) * sample_rate as f64)
            .round()
            .min(total_audio_frames as f64) as u32;
        let samples_this_chunk = target_audio_end.saturating_sub(audio_cursor);

        if samples_this_chunk > 0 {
            let chunk_bytes = (samples_this_chunk * block_align as u32) as usize;
            let a_offset = movi_payload.len() as u32;
            movi_payload.extend_from_slice(b"01wb");
            movi_payload.extend_from_slice(&(chunk_bytes as u32).to_le_bytes());

            for s in 0..samples_this_chunk {
                let sample_idx = audio_cursor + s;
                let t = sample_idx as f64 / sample_rate as f64;
                let (l, r) = synthesize_test_audio_sample(t);
                movi_payload.extend_from_slice(&l.to_le_bytes());
                movi_payload.extend_from_slice(&r.to_le_bytes());
            }
            if chunk_bytes & 1 == 1 {
                movi_payload.push(0);
            }
            idx1_entries.push((*b"01wb", 0x0000_0010, a_offset, chunk_bytes as u32));
            audio_cursor = target_audio_end;
        }
    }

    let movi_chunk_header_len = 8u32;
    let movi_list_size = movi_payload.len() as u32;

    let mut idx1_payload = Vec::with_capacity(idx1_entries.len() * 16);
    for (id, flags, offset, size) in idx1_entries {
        idx1_payload.extend_from_slice(&id);
        idx1_payload.extend_from_slice(&flags.to_le_bytes());
        idx1_payload.extend_from_slice(&offset.to_le_bytes());
        idx1_payload.extend_from_slice(&size.to_le_bytes());
    }
    let idx1 = wrap_chunk(b"idx1", &idx1_payload);

    let riff_payload_len = 4 + hdrl.len() + movi_chunk_header_len as usize + movi_payload.len() + idx1.len();

    let file = File::create(avi_path).map_err(|e| format!("Failed to create test AVI: {e}"))?;
    let mut writer = BufWriter::new(file);
    writer.write_all(b"RIFF").map_err(|e| e.to_string())?;
    writer
        .write_all(&(riff_payload_len as u32).to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer.write_all(b"AVI ").map_err(|e| e.to_string())?;
    writer.write_all(&hdrl).map_err(|e| e.to_string())?;
    writer.write_all(b"LIST").map_err(|e| e.to_string())?;
    writer
        .write_all(&movi_list_size.to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer.write_all(&movi_payload).map_err(|e| e.to_string())?;
    writer.write_all(&idx1).map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())?;

    write_test_srt(srt_path)?;
    Ok(())
}

/// Generates a standalone 44.1 kHz 16-bit Stereo PCM WAV file with rich multi-harmonic tones.
pub fn generate_test_wav(wav_path: &Path, duration_secs: f64, sample_rate: u32) -> Result<(), String> {
    let total_samples = ((duration_secs * sample_rate as f64).round() as u32).max(1);
    let data_bytes = total_samples * 4;
    let riff_size = 36 + data_bytes;

    let file = File::create(wav_path).map_err(|e| format!("Failed to create test WAV: {e}"))?;
    let mut w = BufWriter::new(file);
    w.write_all(b"RIFF").map_err(|e| e.to_string())?;
    w.write_all(&riff_size.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(b"WAVE").map_err(|e| e.to_string())?;
    w.write_all(b"fmt ").map_err(|e| e.to_string())?;
    w.write_all(&16u32.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&1u16.to_le_bytes()).map_err(|e| e.to_string())?; // PCM
    w.write_all(&2u16.to_le_bytes()).map_err(|e| e.to_string())?; // Stereo
    w.write_all(&sample_rate.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&(sample_rate * 4).to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&4u16.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&16u16.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(b"data").map_err(|e| e.to_string())?;
    w.write_all(&data_bytes.to_le_bytes()).map_err(|e| e.to_string())?;

    for i in 0..total_samples {
        let t = i as f64 / sample_rate as f64;
        let sweep = (2.0 * std::f64::consts::PI * (110.0 + 380.0 * (t / duration_secs)) * t).sin();
        let chord = synthesize_test_audio_sample(t);
        let l = ((chord.0 as f64 * 0.65) + sweep * 7000.0)
            .clamp(-32767.0, 32767.0) as i16;
        let r = ((chord.1 as f64 * 0.65) - sweep * 5000.0)
            .clamp(-32767.0, 32767.0) as i16;
        w.write_all(&l.to_le_bytes()).map_err(|e| e.to_string())?;
        w.write_all(&r.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn write_test_srt(srt_path: &Path) -> Result<(), String> {
    let content = "\
1
00:00:00,000 --> 00:00:01,000
CineRust Test Stream: 75% SMPTE Color Bars + 44.1 kHz Stereo PCM

2
00:00:01,000 --> 00:00:02,000
Sync Marker 1.0s — Notice white frame flash aligned with 880 Hz audio pip

3
00:00:02,000 --> 00:00:03,000
Try Video FX -> Luma Only (Y) or Chroma (CbCr) to inspect YCbCr planes

4
00:00:03,000 --> 00:00:04,000
Try Audio DSP -> 5-Band Biquad EQ & live 32-band Cooley-Tukey FFT Spectrum

5
00:00:04,000 --> 00:00:05,000
Inspect RIFF/AVI chunks & byte offsets inside the Bitstream & Box Tree tab
";
    fs::write(srt_path, content).map_err(|e| format!("Failed to write test SRT: {e}"))
}

fn wrap_chunk(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len() + 1);
    out.extend_from_slice(id);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        out.push(0);
    }
    out
}

fn wrap_list(list_type: &[u8; 4], children: &[u8]) -> Vec<u8> {
    let size = (4 + children.len()) as u32;
    let mut out = Vec::with_capacity(12 + children.len());
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(list_type);
    out.extend_from_slice(children);
    out
}

pub(crate) fn synthesize_test_audio_sample(t: f64) -> (i16, i16) {
    use std::f64::consts::PI;
    // Alternating C-major / A-minor harmonic triad + gentle bass pulse
    let root = if (t as u32) % 2 == 0 { 261.63 } else { 220.00 };
    let third = if (t as u32) % 2 == 0 { 329.63 } else { 261.63 };
    let fifth = 392.00;
    let bass = root * 0.5;

    let env = 0.7 + 0.3 * (2.0 * PI * 1.5 * t).sin();
    let base_l = (2.0 * PI * bass * t).sin() * 0.30
        + (2.0 * PI * root * t).sin() * 0.25
        + (2.0 * PI * third * t).sin() * 0.18
        + (2.0 * PI * fifth * t).sin() * 0.12;
    let base_r = (2.0 * PI * bass * t).sin() * 0.30
        + (2.0 * PI * root * t).sin() * 0.18
        + (2.0 * PI * third * t).sin() * 0.25
        + (2.0 * PI * (fifth * 2.0) * t).sin() * 0.10;

    // 880 Hz sync pip during the first 65 ms of each whole second
    let frac = t - t.floor();
    let pip = if frac < 0.065 {
        let pip_env = 1.0 - (frac / 0.065);
        (2.0 * PI * 880.0 * t).sin() * 0.45 * pip_env
    } else {
        0.0
    };

    let l = ((base_l * env + pip) * 18000.0).clamp(-32767.0, 32767.0) as i16;
    let r = ((base_r * env + pip) * 18000.0).clamp(-32767.0, 32767.0) as i16;
    (l, r)
}

/// Renders a 24-bit BGR bottom-up DIB frame into `buf`.
fn render_smpte_test_frame(
    buf: &mut [u8],
    width: u32,
    height: u32,
    row_stride: usize,
    frame_idx: u32,
    total_frames: u32,
    t_secs: f64,
) {
    render_smpte_pixels(
        buf,
        width,
        height,
        row_stride,
        3,
        true,
        true,
        frame_idx,
        total_frames,
        t_secs,
    );
}

/// Renders a top-down 32-bit BGRA (`MFVideoFormat_RGB32`) SMPTE test frame into `buf`.
pub(crate) fn render_smpte_bgra_top_down(
    buf: &mut [u8],
    width: u32,
    height: u32,
    frame_idx: u32,
    total_frames: u32,
    t_secs: f64,
) {
    render_smpte_pixels(
        buf,
        width,
        height,
        width as usize * 4,
        4,
        false,
        true,
        frame_idx,
        total_frames,
        t_secs,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_smpte_pixels(
    buf: &mut [u8],
    width: u32,
    height: u32,
    row_stride: usize,
    bpp: usize,
    bottom_up: bool,
    is_bgr: bool,
    frame_idx: u32,
    total_frames: u32,
    t_secs: f64,
) {
    // 75% SMPTE bars in RGB
    const BARS: [[u8; 3]; 7] = [
        [191, 191, 191], // White 75%
        [191, 191, 0],   // Yellow
        [0, 191, 191],   // Cyan
        [0, 191, 0],     // Green
        [191, 0, 191],   // Magenta
        [191, 0, 0],     // Red
        [0, 0, 191],     // Blue
    ];

    let bar_end_y = (height * 46) / 100;
    let grad_end_y = (height * 54) / 100;
    let progress_start_y = (height * 86) / 100;
    let progress_end_y = (height * 92) / 100;

    // Flash white border for 2 frames at exact second boundaries (0.0s, 1.0s, 2.0s, ...)
    let frac = t_secs - t_secs.floor();
    let flash_sync = frac < 0.070;

    // Animated bouncing orb center
    let orb_x = (width as f64 * 0.12)
        + (width as f64 * 0.76) * (0.5 + 0.5 * (t_secs * 1.9).sin());
    let orb_y = (height as f64 * 0.69) + (height as f64 * 0.08) * (t_secs * 3.8).cos();
    let orb_r = (height as f64 * 0.065).max(8.0);

    let progress_x = ((frame_idx + 1) as f64 / total_frames.max(1) as f64 * width as f64) as u32;

    for y in 0..height {
        let mem_row = if bottom_up {
            (height - 1 - y) as usize
        } else {
            y as usize
        };
        let row_offset = mem_row * row_stride;

        for x in 0..width {
            let [mut r, mut g, mut b] = if flash_sync
                && (x < 6 || x >= width - 6 || y < 6 || y >= height - 6)
            {
                [255, 255, 255]
            } else if y < bar_end_y {
                let idx = ((x * 7) / width).min(6) as usize;
                BARS[idx]
            } else if y < grad_end_y {
                let luma = ((x * 255) / width.max(1)) as u8;
                [luma, luma, luma]
            } else if y >= progress_start_y && y < progress_end_y {
                if x < progress_x {
                    [0, 210, 255]
                } else {
                    [34, 40, 52]
                }
            } else {
                // Dark studio grid background
                let grid = if x % 32 == 0 || y % 32 == 0 { 26u8 } else { 15u8 };
                [grid, grid + 3, grid + 10]
            };

            // Glowing animated radar orb in middle workspace
            if y >= grad_end_y && y < progress_start_y {
                let dx = x as f64 - orb_x;
                let dy = y as f64 - orb_y;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < orb_r * 1.8 {
                    let glow = (1.0 - dist / (orb_r * 1.8)).powf(2.2);
                    if dist < orb_r {
                        r = 255;
                        g = 195;
                        b = 45;
                    } else {
                        g = (g as f64 + glow * 210.0).min(255.0) as u8;
                        b = (b as f64 + glow * 255.0).min(255.0) as u8;
                    }
                }
            }

            let px = row_offset + (x as usize) * bpp;
            if is_bgr {
                buf[px] = b;
                buf[px + 1] = g;
                buf[px + 2] = r;
            } else {
                buf[px] = r;
                buf[px + 1] = g;
                buf[px + 2] = b;
            }
            if bpp == 4 {
                buf[px + 3] = 255;
            }
        }
    }

    // Overlay crisp 5x7 bitmap HUD text (`FRAME 042  01.40S`)
    let label = format!("FRAME {:03}  {:.2}S", frame_idx, t_secs);
    draw_text_5x7(
        buf,
        width,
        height,
        row_stride,
        bpp,
        bottom_up,
        is_bgr,
        18,
        grad_end_y + 18,
        2,
        &label,
        [240, 248, 255],
    );
    if flash_sync {
        draw_text_5x7(
            buf,
            width,
            height,
            row_stride,
            bpp,
            bottom_up,
            is_bgr,
            18,
            grad_end_y + 40,
            2,
            "SYNC PIP 880HZ",
            [255, 190, 40],
        );
    }
}

pub(crate) fn draw_text_rgba_top_down(
    buf: &mut [u8],
    width: u32,
    height: u32,
    start_x: u32,
    start_y: u32,
    scale: u32,
    text: &str,
    rgb: [u8; 3],
) {
    draw_text_5x7(
        buf,
        width,
        height,
        width as usize * 4,
        4,
        false,
        false,
        start_x,
        start_y,
        scale,
        text,
        rgb,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_text_5x7(
    buf: &mut [u8],
    width: u32,
    height: u32,
    row_stride: usize,
    bpp: usize,
    bottom_up: bool,
    is_bgr: bool,
    start_x: u32,
    start_y: u32,
    scale: u32,
    text: &str,
    rgb: [u8; 3],
) {
    let mut cx = start_x;
    for ch in text.chars() {
        let glyph = glyph_5x7(ch);
        for (row_idx, &bits) in glyph.iter().enumerate() {
            for col in 0..5u32 {
                if (bits & (1 << (4 - col))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let x = cx + col * scale + sx;
                            let y = start_y + row_idx as u32 * scale + sy;
                            if x < width && y < height {
                                let mem_row = if bottom_up {
                                    (height - 1 - y) as usize
                                } else {
                                    y as usize
                                };
                                let px = mem_row * row_stride + x as usize * bpp;
                                if is_bgr {
                                    buf[px] = rgb[2];
                                    buf[px + 1] = rgb[1];
                                    buf[px + 2] = rgb[0];
                                } else {
                                    buf[px] = rgb[0];
                                    buf[px + 1] = rgb[1];
                                    buf[px + 2] = rgb[2];
                                }
                                if bpp == 4 {
                                    buf[px + 3] = 255;
                                }
                            }
                        }
                    }
                }
            }
        }
        cx += 6 * scale;
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        _ => [0x00; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::probe_media_file;

    #[test]
    fn test_generate_and_probe_default_samples() {
        let dir = std::env::temp_dir().join("cinerust_sample_gen_test");
        let _ = fs::remove_dir_all(&dir);
        let samples = ensure_default_samples(&dir).expect("generate default samples");

        assert!(samples.test_mp4_path.exists());
        assert!(samples.test_avi_path.exists());
        assert!(samples.test_srt_path.exists());
        assert!(samples.test_wav_path.exists());
        assert!(fs::metadata(&samples.test_mp4_path).unwrap().len() > 20_000);
        assert!(fs::metadata(&samples.test_avi_path).unwrap().len() > 100_000);
        assert!(fs::metadata(&samples.test_wav_path).unwrap().len() > 100_000);

        let mp4_probe = probe_media_file(&samples.test_mp4_path).expect("probe generated MP4");
        assert!(mp4_probe.container_format.contains("ISO-BMFF"));
        assert_eq!(mp4_probe.resolution, Some((480, 270)));
        assert_eq!(mp4_probe.detected_video_codec.as_deref(), Some("H.264 / MPEG-4 AVC"));
        assert_eq!(mp4_probe.detected_audio_codec.as_deref(), Some("AAC (MPEG-4 Audio)"));

        let avi_probe = probe_media_file(&samples.test_avi_path).expect("probe generated AVI");
        assert!(avi_probe.container_format.contains("AVI"));
        assert_eq!(avi_probe.resolution, Some((480, 270)));
        assert!((avi_probe.frame_rate.unwrap_or(0.0) - 30.0).abs() < 0.5);
        assert_eq!(avi_probe.audio_sample_rate, Some(44100));
        assert_eq!(avi_probe.audio_channels, Some(2));
        assert_eq!(avi_probe.audio_bit_depth, Some(16));
        assert!(avi_probe.keyframe_count.unwrap_or(0) >= 150);

        let wav_probe = probe_media_file(&samples.test_wav_path).expect("probe generated WAV");
        assert!(wav_probe.container_format.contains("WAV"));
        assert_eq!(wav_probe.audio_sample_rate, Some(44100));
        assert_eq!(wav_probe.audio_channels, Some(2));
        assert!((wav_probe.duration_secs.unwrap_or(0.0) - 6.0).abs() < 0.05);

        let _ = fs::remove_dir_all(&dir);
    }
}
