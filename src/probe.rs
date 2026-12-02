use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// A single structural atom, chunk, or EBML element inside a multimedia container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerNode {
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub description: String,
    pub hex_preview: String,
    pub children: Vec<ContainerNode>,
}

/// Classification of an elementary stream track inside a multimedia container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DetectedTrackKind {
    Video,
    Audio,
    Subtitle,
}

/// Metadata for an individual video, audio, or embedded subtitle track discovered by the container parser.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedTrack {
    pub track_number: u32,
    pub kind: DetectedTrackKind,
    pub codec_id: String,
    pub codec_name: String,
    pub language: Option<String>,
    pub name: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub bit_depth: Option<u16>,
}

/// Summary report produced by the pure-Rust container & bitstream inspector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaProbeReport {
    pub file_name: String,
    pub file_path: String,
    pub file_size: u64,
    pub container_format: String,
    pub magic_hex: String,
    pub detected_video_codec: Option<String>,
    pub detected_audio_codec: Option<String>,
    pub resolution: Option<(u32, u32)>,
    pub frame_rate: Option<f64>,
    pub duration_secs: Option<f64>,
    pub audio_sample_rate: Option<u32>,
    pub audio_channels: Option<u16>,
    pub audio_bit_depth: Option<u16>,
    pub keyframe_count: Option<usize>,
    pub total_samples: Option<usize>,
    pub tracks: Vec<DetectedTrack>,
    pub box_tree: Vec<ContainerNode>,
}

impl MediaProbeReport {
    fn empty(file_name: String, file_path: String, file_size: u64, magic_hex: String) -> Self {
        Self {
            file_name,
            file_path,
            file_size,
            container_format: "Unknown Binary Stream".to_string(),
            magic_hex,
            detected_video_codec: None,
            detected_audio_codec: None,
            resolution: None,
            frame_rate: None,
            duration_secs: None,
            audio_sample_rate: None,
            audio_channels: None,
            audio_bit_depth: None,
            keyframe_count: None,
            total_samples: None,
            tracks: Vec::new(),
            box_tree: Vec::new(),
        }
    }
}

/// Probes a multimedia file on disk without relying on external decoders.
pub fn probe_media_file(path: &Path) -> Result<MediaProbeReport, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Failed to stat file: {e}"))?;
    let file_size = meta.len();
    let mut file = File::open(path).map_err(|e| format!("Failed to open file: {e}"))?;

    // Read up to 16 MiB into memory for structural parsing (covers headers/indices of virtually all files;
    // for larger files we still read the leading header/moov or parse sequentially via bounded slices).
    const MAX_PROBE_READ: usize = 16 * 1024 * 1024;
    let to_read = (file_size as usize).min(MAX_PROBE_READ);
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf)
        .map_err(|e| format!("Failed to read media header: {e}"))?;

    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".to_string());
    let file_path = path.to_string_lossy().into_owned();

    let mut report = probe_media_bytes(&buf, &file_name, &file_path, file_size);

    // If MP4 has moov located past 16 MiB, scan top-level box headers across the file to locate it.
    if file_size as usize > MAX_PROBE_READ && report.container_format.starts_with("ISO-BMFF") {
        let has_moov = report.box_tree.iter().any(|n| n.name == "moov");
        if !has_moov {
            let _ = probe_large_isobmff_tail(path, file_size, &mut report);
        }
    } else if file_size as usize > MAX_PROBE_READ
        && report.container_format.contains("AVI")
        && report.keyframe_count.is_none()
    {
        let _ = probe_large_riff_idx1(path, file_size, &mut report);
    }

    ensure_fallback_tracks(&mut report);
    Ok(report)
}

/// Probes an in-memory media byte buffer and builds the container box tree and codec metadata.
pub fn probe_media_bytes(
    data: &[u8],
    file_name: &str,
    file_path: &str,
    total_file_size: u64,
) -> MediaProbeReport {
    let magic_hex = format_hex_preview(data, 16);
    let mut report = MediaProbeReport::empty(
        file_name.to_string(),
        file_path.to_string(),
        total_file_size,
        magic_hex,
    );

    if data.len() < 4 {
        return report;
    }

    if data.len() >= 12 && &data[0..4] == b"RIFF" {
        parse_riff(data, &mut report);
    } else if is_isobmff_start(data) {
        parse_isobmff(data, &mut report);
    } else if data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        parse_ebml(data, &mut report);
    } else if data.starts_with(b"OggS") {
        parse_ogg(data, &mut report);
    } else if data.starts_with(b"fLaC") {
        parse_flac(data, &mut report);
    } else if is_mpeg_ts(data) {
        parse_mpeg_ts(data, &mut report);
    } else if data.starts_with(b"ID3") || (data[0] == 0xFF && (data[1] & 0xE0) == 0xE0) {
        parse_mp3(data, &mut report);
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        parse_gif(data, &mut report);
    }

    ensure_fallback_tracks(&mut report);
    report
}

fn ensure_fallback_tracks(report: &mut MediaProbeReport) {
    if !report.tracks.is_empty() {
        return;
    }
    let mut next_num = 1u32;
    if let Some(ref vcodec) = report.detected_video_codec {
        report.tracks.push(DetectedTrack {
            track_number: next_num,
            kind: DetectedTrackKind::Video,
            codec_id: vcodec.clone(),
            codec_name: vcodec.clone(),
            language: None,
            name: None,
            is_default: true,
            is_forced: false,
            width: report.resolution.map(|r| r.0),
            height: report.resolution.map(|r| r.1),
            fps: report.frame_rate,
            sample_rate: None,
            channels: None,
            bit_depth: None,
        });
        next_num += 1;
    }
    if let Some(ref acodec) = report.detected_audio_codec {
        report.tracks.push(DetectedTrack {
            track_number: next_num,
            kind: DetectedTrackKind::Audio,
            codec_id: acodec.clone(),
            codec_name: acodec.clone(),
            language: None,
            name: None,
            is_default: true,
            is_forced: false,
            width: None,
            height: None,
            fps: None,
            sample_rate: report.audio_sample_rate,
            channels: report.audio_channels,
            bit_depth: report.audio_bit_depth,
        });
    }
}

/// Reads up to `max_len` bytes from `path` at `offset` and formats a 16-byte/row Hex + ASCII dump.
pub fn read_file_hex_dump(path: &Path, offset: u64, max_len: usize) -> Result<Vec<String>, String> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path).map_err(|e| format!("Failed to open file: {e}"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Seek failed: {e}"))?;
    let mut buf = vec![0u8; max_len.min(4096)];
    let n = file.read(&mut buf).map_err(|e| format!("Read failed: {e}"))?;
    buf.truncate(n);

    let mut lines = Vec::new();
    for (row_idx, chunk) in buf.chunks(16).enumerate() {
        let addr = offset + (row_idx * 16) as u64;
        let mut hex_part = String::with_capacity(49);
        let mut ascii_part = String::with_capacity(16);
        for i in 0..16 {
            if i == 8 {
                hex_part.push(' ');
            }
            if let Some(&b) = chunk.get(i) {
                hex_part.push_str(&format!("{b:02X} "));
                ascii_part.push(if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '.'
                });
            } else {
                hex_part.push_str("   ");
            }
        }
        lines.push(format!("{addr:08X}: {hex_part} |{ascii_part}|"));
    }
    Ok(lines)
}

/// Computes `(media_payload_bytes, metadata_overhead_bytes)` from the parsed container tree.
pub fn compute_payload_ratio(report: &MediaProbeReport) -> (u64, u64) {
    fn sum_payload_nodes(nodes: &[ContainerNode]) -> u64 {
        let mut total = 0u64;
        for n in nodes {
            if matches!(
                n.name.as_str(),
                "mdat" | "LIST (movi)" | "data" | "Cluster" | "MPEG Audio Frame" | "OggS Page 0"
            ) {
                total = total.saturating_add(n.size);
            } else if !n.children.is_empty() {
                total = total.saturating_add(sum_payload_nodes(&n.children));
            }
        }
        total
    }

    let payload = sum_payload_nodes(&report.box_tree).min(report.file_size);
    let overhead = report.file_size.saturating_sub(payload);
    (payload, overhead)
}

fn format_hex_preview(slice: &[u8], max_bytes: usize) -> String {
    let take = slice.len().min(max_bytes);
    slice[..take]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn fourcc_string(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '.'
            }
        })
        .collect()
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    data.get(off..off + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    data.get(off..off + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_i32_le(data: &[u8], off: usize) -> Option<i32> {
    data.get(off..off + 4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u16_be(data: &[u8], off: usize) -> Option<u16> {
    data.get(off..off + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
}

fn read_u32_be(data: &[u8], off: usize) -> Option<u32> {
    data.get(off..off + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64_be(data: &[u8], off: usize) -> Option<u64> {
    data.get(off..off + 8)
        .map(|b| u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

fn is_isobmff_start(data: &[u8]) -> bool {
    if data.len() < 8 {
        return false;
    }
    matches!(
        &data[4..8],
        b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pnot"
    )
}

fn probe_large_isobmff_tail(
    path: &Path,
    file_size: u64,
    report: &mut MediaProbeReport,
) -> Result<(), String> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut offset = 0u64;
    let mut header = [0u8; 16];
    let mut visited = 0usize;

    while offset + 8 <= file_size && visited < 64 {
        visited += 1;
        file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        let n = file.read(&mut header).map_err(|e| e.to_string())?;
        if n < 8 {
            break;
        }
        let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as u64;
        let box_type = fourcc_string(&header[4..8]);
        let (box_size, hdr_len) = if size32 == 1 && n >= 16 {
            let s64 = u64::from_be_bytes([
                header[8], header[9], header[10], header[11], header[12], header[13], header[14],
                header[15],
            ]);
            (s64, 16u64)
        } else if size32 == 0 {
            (file_size - offset, 8u64)
        } else {
            (size32, 8u64)
        };
        if box_size < hdr_len {
            break;
        }
        if box_type == "moov" && box_size <= 16 * 1024 * 1024 {
            file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
            let mut moov_buf = vec![0u8; box_size as usize];
            if file.read_exact(&mut moov_buf).is_ok() {
                let mut nodes = parse_isobmff_boxes(&moov_buf, offset, 0, report);
                report.box_tree.append(&mut nodes);
            }
            break;
        }
        offset = offset.saturating_add(box_size);
    }
    Ok(())
}

fn probe_large_riff_idx1(
    path: &Path,
    file_size: u64,
    report: &mut MediaProbeReport,
) -> Result<(), String> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut offset = 12u64;
    let mut hdr = [0u8; 8];
    let mut visited = 0usize;

    while offset + 8 <= file_size && visited < 64 {
        visited += 1;
        file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let id = fourcc_string(&hdr[0..4]);
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        if id == "idx1" && size <= 16 * 1024 * 1024 {
            let mut idx_buf = vec![0u8; size as usize];
            if file.read_exact(&mut idx_buf).is_ok() {
                let entries = idx_buf.len() / 16;
                let mut keyframes = 0usize;
                for i in 0..entries.min(8192) {
                    let flags = read_u32_le(&idx_buf, i * 16 + 4).unwrap_or(0);
                    if (flags & 0x10) != 0 {
                        keyframes += 1;
                    }
                }
                report.keyframe_count = Some(keyframes);
                let node = ContainerNode {
                    name: "idx1".to_string(),
                    offset,
                    size: size + 8,
                    description: format!(
                        "AVI Old Index: {entries} chunk entries ({keyframes} flagged keyframes)"
                    ),
                    hex_preview: format_hex_preview(&idx_buf, 16),
                    children: Vec::new(),
                };
                if let Some(root) = report.box_tree.first_mut() {
                    root.children.push(node);
                }
            }
            break;
        }
        let padded = size + (size & 1);
        let next = offset.saturating_add(8 + padded);
        if next <= offset {
            break;
        }
        offset = next;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ISO-BMFF (MP4 / MOV / M4A) Parser
// ---------------------------------------------------------------------------

fn parse_isobmff(data: &[u8], report: &mut MediaProbeReport) {
    report.container_format = "ISO-BMFF (MP4 / MOV)".to_string();
    report.box_tree = parse_isobmff_boxes(data, 0, 0, report);
}

fn parse_isobmff_boxes(
    slice: &[u8],
    base_offset: u64,
    depth: usize,
    report: &mut MediaProbeReport,
) -> Vec<ContainerNode> {
    if depth > 10 {
        return Vec::new();
    }
    let mut nodes = Vec::new();
    let mut pos = 0usize;
    let mut count = 0usize;

    while pos + 8 <= slice.len() && count < 256 {
        count += 1;
        let size32 = match read_u32_be(slice, pos) {
            Some(v) => v as u64,
            None => break,
        };
        let box_type = fourcc_string(&slice[pos + 4..pos + 8]);
        let (box_size, header_len) = if size32 == 1 {
            let Some(size64) = read_u64_be(slice, pos + 8) else {
                break;
            };
            (size64, 16usize)
        } else if size32 == 0 {
            ((slice.len() - pos) as u64, 8usize)
        } else {
            (size32, 8usize)
        };

        if box_size < header_len as u64 {
            break;
        }

        let avail = (slice.len() - pos) as u64;
        let clamped_len = box_size.min(avail) as usize;
        let payload = &slice[pos + header_len..pos + clamped_len];
        let abs_offset = base_offset + pos as u64;
        let mut desc = describe_isobmff_box(&box_type, payload, report);
        let mut children = Vec::new();

        if box_type == "trak" {
            if let Some(track) = parse_isobmff_trak(payload, report.tracks.len() as u32 + 1) {
                report.tracks.push(track);
            }
        }

        if is_isobmff_container_box(&box_type) {
            let child_skip = if box_type == "meta" && payload.len() >= 4 {
                4
            } else {
                0
            };
            if payload.len() > child_skip {
                children = parse_isobmff_boxes(
                    &payload[child_skip..],
                    abs_offset + header_len as u64 + child_skip as u64,
                    depth + 1,
                    report,
                );
            }
        } else if box_type == "stsd" && payload.len() >= 8 {
            children = parse_stsd_entries(
                payload,
                abs_offset + header_len as u64,
                depth + 1,
                report,
            );
            if !children.is_empty() && desc.is_empty() {
                desc = format!("{} sample description(s)", children.len());
            }
        }

        nodes.push(ContainerNode {
            name: box_type,
            offset: abs_offset,
            size: box_size,
            description: desc,
            hex_preview: format_hex_preview(payload, 16),
            children,
        });

        if box_size > avail {
            break;
        }
        pos += clamped_len;
    }

    nodes
}

fn is_isobmff_container_box(box_type: &str) -> bool {
    matches!(
        box_type,
        "moov" | "trak" | "edts" | "mdia" | "minf" | "dinf" | "stbl" | "udta" | "meta" | "mvex"
            | "moof" | "traf"
    )
}

fn describe_isobmff_box(
    box_type: &str,
    payload: &[u8],
    report: &mut MediaProbeReport,
) -> String {
    match box_type {
        "ftyp" if payload.len() >= 8 => {
            let major = fourcc_string(&payload[0..4]);
            let minor = read_u32_be(payload, 4).unwrap_or(0);
            let mut brands = Vec::new();
            let mut off = 8;
            while off + 4 <= payload.len() {
                brands.push(fourcc_string(&payload[off..off + 4]));
                off += 4;
            }
            if major.trim() == "qt" {
                report.container_format = "ISO-BMFF (QuickTime MOV)".to_string();
            } else {
                report.container_format = format!("ISO-BMFF (MP4 / {})", major.trim());
            }
            format!(
                "Major brand '{}', minor v{}, compatible: [{}]",
                major.trim(),
                minor,
                brands.join(", ")
            )
        }
        "mvhd" if payload.len() >= 20 => {
            let version = payload[0];
            if version == 0 && payload.len() >= 20 {
                let timescale = read_u32_be(payload, 12).unwrap_or(1);
                let duration = read_u32_be(payload, 16).unwrap_or(0);
                let secs = if timescale > 0 {
                    duration as f64 / timescale as f64
                } else {
                    0.0
                };
                if secs > 0.0 {
                    report.duration_secs = Some(secs);
                }
                format!("Timescale: {timescale} Hz, Duration: {secs:.3}s")
            } else if version == 1 && payload.len() >= 32 {
                let timescale = read_u32_be(payload, 20).unwrap_or(1);
                let duration = read_u64_be(payload, 24).unwrap_or(0);
                let secs = if timescale > 0 {
                    duration as f64 / timescale as f64
                } else {
                    0.0
                };
                if secs > 0.0 {
                    report.duration_secs = Some(secs);
                }
                format!("Timescale: {timescale} Hz, Duration: {secs:.3}s (64-bit)")
            } else {
                "Movie Header".to_string()
            }
        }
        "tkhd" if payload.len() >= 84 => {
            let version = payload[0];
            let (w_off, h_off) = if version == 1 { (88, 92) } else { (76, 80) };
            if let (Some(w_fp), Some(h_fp)) = (read_u32_be(payload, w_off), read_u32_be(payload, h_off))
            {
                let w = w_fp >> 16;
                let h = h_fp >> 16;
                if w > 0 && h > 0 && report.resolution.is_none() {
                    report.resolution = Some((w, h));
                }
                return format!("Track dimensions: {w}x{h}");
            }
            "Track Header".to_string()
        }
        "mdhd" if payload.len() >= 20 => {
            let version = payload[0];
            if version == 0 && payload.len() >= 20 {
                let ts = read_u32_be(payload, 12).unwrap_or(1);
                let dur = read_u32_be(payload, 16).unwrap_or(0);
                let secs = if ts > 0 { dur as f64 / ts as f64 } else { 0.0 };
                format!("Media timescale: {ts} Hz, duration: {secs:.3}s")
            } else {
                "Media Header".to_string()
            }
        }
        "hdlr" if payload.len() >= 12 => {
            let handler = fourcc_string(&payload[8..12]);
            let role = match handler.as_str() {
                "vide" => "Video Track",
                "soun" => "Audio Track",
                "sbtl" | "text" => "Subtitle Track",
                _ => "Metadata/Other",
            };
            format!("Handler '{handler}' ({role})")
        }
        "stts" if payload.len() >= 8 => {
            let entry_count = read_u32_be(payload, 4).unwrap_or(0);
            let mut total_samples = 0u64;
            let mut first_delta = 0u32;
            for i in 0..(entry_count as usize).min(64) {
                let off = 8 + i * 8;
                if let (Some(sc), Some(sd)) = (read_u32_be(payload, off), read_u32_be(payload, off + 4))
                {
                    if i == 0 {
                        first_delta = sd;
                    }
                    total_samples += sc as u64;
                }
            }
            if total_samples > 0 && report.total_samples.is_none() {
                report.total_samples = Some(total_samples as usize);
            }
            format!("Decoding Time-to-Sample: {entry_count} entries, {total_samples} samples (delta0={first_delta})")
        }
        "stss" if payload.len() >= 8 => {
            let sync_count = read_u32_be(payload, 4).unwrap_or(0) as usize;
            report.keyframe_count = Some(sync_count);
            format!("Sync Sample Table: {sync_count} IDR keyframes")
        }
        "stsz" if payload.len() >= 12 => {
            let uniform_size = read_u32_be(payload, 4).unwrap_or(0);
            let sample_count = read_u32_be(payload, 8).unwrap_or(0);
            format!("Sample Size Table: {sample_count} samples (uniform={uniform_size})")
        }
        "mdat" => format!("Media Data Payload ({} bytes)", payload.len()),
        "moov" => "Movie Metadata Container".to_string(),
        "trak" => "Elementary Stream Track".to_string(),
        "mdia" => "Media Information Container".to_string(),
        "minf" => "Media Info Header Container".to_string(),
        "stbl" => "Sample Table (Index & Codec Config)".to_string(),
        _ => String::new(),
    }
}

fn parse_stsd_entries(
    payload: &[u8],
    base_offset: u64,
    depth: usize,
    report: &mut MediaProbeReport,
) -> Vec<ContainerNode> {
    let mut entries = Vec::new();
    let count = read_u32_be(payload, 4).unwrap_or(0).min(16);
    let mut pos = 8usize;

    for _ in 0..count {
        if pos + 8 > payload.len() {
            break;
        }
        let entry_size = read_u32_be(payload, pos).unwrap_or(0) as usize;
        if entry_size < 8 || pos + entry_size > payload.len() {
            break;
        }
        let fourcc = fourcc_string(&payload[pos + 4..pos + 8]);
        let entry_payload = &payload[pos + 8..pos + entry_size];
        let mut desc = map_mp4_codec_fourcc(&fourcc).to_string();
        let mut children = Vec::new();

        // Video SampleEntry has 78 bytes after 8-byte box header (16+8+4+4+4+4+2+2+4+4+4+2+32+2+2 = 78 bytes).
        if is_video_fourcc(&fourcc) && entry_payload.len() >= 78 {
            report.detected_video_codec = Some(map_mp4_codec_fourcc(&fourcc).to_string());
            let w = read_u16_be(entry_payload, 24).unwrap_or(0) as u32;
            let h = read_u16_be(entry_payload, 26).unwrap_or(0) as u32;
            if w > 0 && h > 0 {
                report.resolution = Some((w, h));
                desc = format!("{desc} ({w}x{h})");
            }
            children = parse_isobmff_boxes(
                &entry_payload[78..],
                base_offset + pos as u64 + 8 + 78,
                depth + 1,
                report,
            );
        } else if is_audio_fourcc(&fourcc) && entry_payload.len() >= 28 {
            report.detected_audio_codec = Some(map_mp4_codec_fourcc(&fourcc).to_string());
            let channels = read_u16_be(entry_payload, 16).unwrap_or(2);
            let bit_depth = read_u16_be(entry_payload, 18).unwrap_or(16);
            let sample_rate_fixed = read_u32_be(entry_payload, 24).unwrap_or(0);
            let sr = sample_rate_fixed >> 16;
            if sr > 0 {
                report.audio_sample_rate = Some(sr);
            }
            report.audio_channels = Some(channels);
            report.audio_bit_depth = Some(bit_depth);
            desc = format!("{desc} ({sr} Hz, {channels} ch, {bit_depth}-bit)");
            children = parse_isobmff_boxes(
                &entry_payload[28..],
                base_offset + pos as u64 + 8 + 28,
                depth + 1,
                report,
            );
        }

        entries.push(ContainerNode {
            name: fourcc,
            offset: base_offset + pos as u64,
            size: entry_size as u64,
            description: desc,
            hex_preview: format_hex_preview(entry_payload, 16),
            children,
        });

        pos += entry_size;
    }

    entries
}

fn is_video_fourcc(cc: &str) -> bool {
    matches!(
        cc,
        "avc1" | "avc3" | "hvc1" | "hev1" | "av01" | "vp09" | "vp08" | "mp4v" | "vvc1" | "vvi1"
    )
}

fn is_audio_fourcc(cc: &str) -> bool {
    matches!(
        cc,
        "mp4a" | "Opus" | "fLaC" | "alac" | "ac-3" | "ec-3" | "lpcm" | "sowt" | "twos"
    )
}

fn is_subtitle_fourcc(cc: &str) -> bool {
    matches!(cc, "tx3g" | "wvtt" | "stpp" | "c608" | "c708" | "mp4s" | "text" | "sbtl")
}

fn map_mp4_codec_fourcc(cc: &str) -> &'static str {
    match cc {
        "avc1" | "avc3" => "H.264 / MPEG-4 AVC",
        "hvc1" | "hev1" => "H.265 / HEVC",
        "av01" => "AV1 (AOMedia Video 1)",
        "vp09" => "VP9",
        "vp08" => "VP8",
        "vvc1" | "vvi1" => "H.266 / VVC",
        "mp4v" => "MPEG-4 Visual",
        "mp4a" => "AAC (MPEG-4 Audio)",
        "Opus" => "Opus Audio",
        "fLaC" => "FLAC Lossless Audio",
        "alac" => "Apple Lossless (ALAC)",
        "ac-3" => "Dolby Digital (AC-3)",
        "ec-3" => "Dolby Digital Plus (E-AC-3)",
        "tx3g" => "Timed Text (MPEG-4 / 3GPP)",
        "wvtt" => "WebVTT Subtitles",
        "stpp" => "TTML / XML Subtitles",
        "c608" | "c708" => "CEA-608/708 Closed Captions",
        "mp4s" => "DVD / VobSub Subtitles",
        _ => "ISO-BMFF Elementary Stream",
    }
}

fn parse_isobmff_trak(trak_payload: &[u8], fallback_num: u32) -> Option<DetectedTrack> {
    fn iter_boxes<'a>(slice: &'a [u8], mut f: impl FnMut(&str, &'a [u8])) {
        let mut pos = 0usize;
        while pos + 8 <= slice.len() {
            let Some(size32) = read_u32_be(slice, pos) else {
                break;
            };
            let box_type = fourcc_string(&slice[pos + 4..pos + 8]);
            let (box_size, hdr) = if size32 == 1 {
                let Some(s64) = read_u64_be(slice, pos + 8) else {
                    break;
                };
                (s64 as usize, 16usize)
            } else if size32 == 0 {
                (slice.len() - pos, 8usize)
            } else {
                (size32 as usize, 8usize)
            };
            if box_size < hdr || pos + box_size > slice.len() {
                break;
            }
            f(&box_type, &slice[pos + hdr..pos + box_size]);
            pos += box_size;
        }
    }

    let mut track_number = fallback_num;
    let mut kind: Option<DetectedTrackKind> = None;
    let mut language: Option<String> = None;
    let mut name: Option<String> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut sample_rate: Option<u32> = None;
    let mut channels: Option<u16> = None;
    let mut bit_depth: Option<u16> = None;
    let mut codec_id = String::new();
    let mut codec_name = String::new();

    iter_boxes(trak_payload, |btype, payload| match btype {
        "tkhd" if payload.len() >= 84 => {
            let ver = payload[0];
            let (id_off, w_off, h_off) = if ver == 1 { (20, 88, 92) } else { (12, 76, 80) };
            if let Some(tid) = read_u32_be(payload, id_off) {
                if tid > 0 {
                    track_number = tid;
                }
            }
            if let (Some(w_fp), Some(h_fp)) = (read_u32_be(payload, w_off), read_u32_be(payload, h_off)) {
                let w = w_fp >> 16;
                let h = h_fp >> 16;
                if w > 0 && h > 0 {
                    width = Some(w);
                    height = Some(h);
                }
            }
        }
        "mdia" => {
            iter_boxes(payload, |mtype, mpayload| match mtype {
                "mdhd" if mpayload.len() >= 22 => {
                    let ver = mpayload[0];
                    let lang_off = if ver == 1 { 32 } else { 20 };
                    if let Some(packed) = read_u16_be(mpayload, lang_off) {
                        let c1 = (((packed >> 10) & 0x1F) as u8).saturating_add(0x60);
                        let c2 = (((packed >> 5) & 0x1F) as u8).saturating_add(0x60);
                        let c3 = ((packed & 0x1F) as u8).saturating_add(0x60);
                        if c1.is_ascii_lowercase() && c2.is_ascii_lowercase() && c3.is_ascii_lowercase() {
                            let code = format!("{}{}{}", c1 as char, c2 as char, c3 as char);
                            if code != "und" {
                                language = Some(code);
                            }
                        }
                    }
                }
                "hdlr" if mpayload.len() >= 12 => {
                    let h = fourcc_string(&mpayload[8..12]);
                    kind = match h.as_str() {
                        "vide" => Some(DetectedTrackKind::Video),
                        "soun" => Some(DetectedTrackKind::Audio),
                        "sbtl" | "text" | "subp" => Some(DetectedTrackKind::Subtitle),
                        _ => kind,
                    };
                    if mpayload.len() > 24 {
                        let raw = String::from_utf8_lossy(&mpayload[24..])
                            .trim_matches(|c: char| c == '\0' || c.is_control())
                            .trim()
                            .to_string();
                        if !raw.is_empty() && raw != "VideoHandler" && raw != "SoundHandler" {
                            name = Some(raw);
                        }
                    }
                }
                "minf" => {
                    iter_boxes(mpayload, |itype, ipayload| {
                        if itype == "stbl" {
                            iter_boxes(ipayload, |stype, spayload| {
                                if stype == "stsd" && spayload.len() >= 16 {
                                    let entry_size = read_u32_be(spayload, 8).unwrap_or(0) as usize;
                                    if entry_size >= 8 && 8 + entry_size <= spayload.len() {
                                        let cc = fourcc_string(&spayload[12..16]);
                                        let entry_payload = &spayload[16..8 + entry_size];
                                        codec_id = cc.clone();
                                        codec_name = map_mp4_codec_fourcc(&cc).to_string();
                                        if is_video_fourcc(&cc) && entry_payload.len() >= 78 {
                                            kind.get_or_insert(DetectedTrackKind::Video);
                                            let w = read_u16_be(entry_payload, 24).unwrap_or(0) as u32;
                                            let h = read_u16_be(entry_payload, 26).unwrap_or(0) as u32;
                                            if w > 0 && h > 0 {
                                                width = Some(w);
                                                height = Some(h);
                                            }
                                        } else if is_audio_fourcc(&cc) && entry_payload.len() >= 28 {
                                            kind.get_or_insert(DetectedTrackKind::Audio);
                                            channels = Some(read_u16_be(entry_payload, 16).unwrap_or(2));
                                            bit_depth = Some(read_u16_be(entry_payload, 18).unwrap_or(16));
                                            let sr = read_u32_be(entry_payload, 24).unwrap_or(0) >> 16;
                                            if sr > 0 {
                                                sample_rate = Some(sr);
                                            }
                                        } else if is_subtitle_fourcc(&cc) {
                                            kind.get_or_insert(DetectedTrackKind::Subtitle);
                                        }
                                    }
                                }
                            });
                        }
                    });
                }
                _ => {}
            });
        }
        _ => {}
    });

    let kind = kind?;
    if codec_id.is_empty() {
        codec_id = match kind {
            DetectedTrackKind::Video => "vide".to_string(),
            DetectedTrackKind::Audio => "soun".to_string(),
            DetectedTrackKind::Subtitle => "sbtl".to_string(),
        };
        codec_name = match kind {
            DetectedTrackKind::Video => "MP4 Video".to_string(),
            DetectedTrackKind::Audio => "MP4 Audio".to_string(),
            DetectedTrackKind::Subtitle => "MP4 Subtitles".to_string(),
        };
    }

    Some(DetectedTrack {
        track_number,
        kind,
        codec_id,
        codec_name,
        language,
        name,
        is_default: fallback_num == 1,
        is_forced: false,
        width: if kind == DetectedTrackKind::Video { width } else { None },
        height: if kind == DetectedTrackKind::Video { height } else { None },
        fps: None,
        sample_rate,
        channels,
        bit_depth,
    })
}

// ---------------------------------------------------------------------------
// RIFF (AVI / WAV) Parser
// ---------------------------------------------------------------------------

fn parse_riff(data: &[u8], report: &mut MediaProbeReport) {
    let riff_size = read_u32_le(data, 4).unwrap_or(0) as u64 + 8;
    let form_type = fourcc_string(&data[8..12]);
    report.container_format = match form_type.as_str() {
        "AVI " => "RIFF / AVI (Audio Video Interleave)".to_string(),
        "WAVE" => "RIFF / WAV (Waveform Audio)".to_string(),
        _ => format!("RIFF ({})", form_type.trim()),
    };

    let children = parse_riff_chunks(data, 12, 0, report);
    report.box_tree = vec![ContainerNode {
        name: format!("RIFF ({})", form_type.trim()),
        offset: 0,
        size: riff_size,
        description: format!("Little-endian RIFF container ({form_type})"),
        hex_preview: format_hex_preview(data, 16),
        children,
    }];
}

fn parse_riff_chunks(
    data: &[u8],
    start: usize,
    depth: usize,
    report: &mut MediaProbeReport,
) -> Vec<ContainerNode> {
    if depth > 6 {
        return Vec::new();
    }
    let mut nodes = Vec::new();
    let mut pos = start;
    let mut chunk_count = 0usize;
    let mut current_stream_type = String::new();

    while pos + 8 <= data.len() && chunk_count < 256 {
        chunk_count += 1;
        let id = fourcc_string(&data[pos..pos + 4]);
        let size = read_u32_le(data, pos + 4).unwrap_or(0) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(size).min(data.len());
        let payload = &data[payload_start..payload_end];

        let mut children = Vec::new();
        let mut desc = String::new();

        if id == "LIST" && payload.len() >= 4 {
            let list_type = fourcc_string(&payload[0..4]);
            desc = format!("LIST '{list_type}'");
            // Keep movi chunk listing concise so large AVIs stay fast & legible
            if list_type == "movi" {
                children = summarize_movi_chunks(payload, payload_start as u64);
            } else {
                children =
                    parse_riff_chunks(&data[..payload_end], payload_start + 4, depth + 1, report);
            }
            nodes.push(ContainerNode {
                name: format!("LIST ({list_type})"),
                offset: pos as u64,
                size: size as u64 + 8,
                description: desc,
                hex_preview: format_hex_preview(payload, 16),
                children,
            });
        } else {
            match id.as_str() {
                "avih" if payload.len() >= 40 => {
                    let us_per_frame = read_u32_le(payload, 0).unwrap_or(0);
                    let total_frames = read_u32_le(payload, 16).unwrap_or(0);
                    let streams = read_u32_le(payload, 24).unwrap_or(0);
                    let width = read_u32_le(payload, 32).unwrap_or(0);
                    let height = read_u32_le(payload, 36).unwrap_or(0);
                    if width > 0 && height > 0 {
                        report.resolution = Some((width, height));
                    }
                    if us_per_frame > 0 {
                        let fps = 1_000_000.0 / us_per_frame as f64;
                        report.frame_rate = Some(fps);
                        if total_frames > 0 {
                            report.duration_secs = Some(total_frames as f64 / fps);
                        }
                    }
                    report.total_samples = Some(total_frames as usize);
                    desc = format!(
                        "{width}x{height}, {total_frames} frames, {streams} streams, {us_per_frame} us/frame"
                    );
                }
                "strh" if payload.len() >= 8 => {
                    let fcc_type = fourcc_string(&payload[0..4]);
                    let fcc_handler = fourcc_string(&payload[4..8]);
                    current_stream_type = fcc_type.clone();
                    let rate = read_u32_le(payload, 24).unwrap_or(0);
                    let scale = read_u32_le(payload, 20).unwrap_or(1).max(1);
                    let length = read_u32_le(payload, 32).unwrap_or(0);
                    if fcc_type == "vids" {
                        let fps = rate as f64 / scale as f64;
                        if fps > 0.0 && report.frame_rate.is_none() {
                            report.frame_rate = Some(fps);
                        }
                        if fcc_handler.trim().is_empty() || fcc_handler == "DIB " {
                            report.detected_video_codec =
                                Some("Uncompressed RGB / DIB".to_string());
                        } else {
                            report.detected_video_codec =
                                Some(format!("AVI Video ({})", fcc_handler.trim()));
                        }
                    } else if fcc_type == "auds" {
                        if report.detected_audio_codec.is_none() {
                            report.detected_audio_codec =
                                Some(format!("AVI Audio ({})", fcc_handler.trim()));
                        }
                    }
                    desc = format!(
                        "Stream '{fcc_type}' handler='{}', rate={rate}/{scale}, len={length}",
                        fcc_handler.trim()
                    );
                }
                "strf" => {
                    if current_stream_type == "vids" && payload.len() >= 20 {
                        let w = read_i32_le(payload, 4).unwrap_or(0).unsigned_abs();
                        let h = read_i32_le(payload, 8).unwrap_or(0).unsigned_abs();
                        let bit_count = read_u16_le(payload, 14).unwrap_or(24);
                        let compression = read_u32_le(payload, 16).unwrap_or(0);
                        if w > 0 && h > 0 {
                            report.resolution = Some((w, h));
                        }
                        let codec_name = if compression == 0 {
                            format!("Uncompressed RGB {bit_count}-bit (BI_RGB)")
                        } else {
                            let cc = fourcc_string(&payload[16..20]);
                            format!("Video FourCC '{cc}' ({bit_count}-bit)")
                        };
                        report.detected_video_codec = Some(codec_name.clone());
                        desc = format!("BITMAPINFOHEADER: {w}x{h}, {codec_name}");
                    } else if (current_stream_type == "auds" || report.container_format.contains("WAV"))
                        && payload.len() >= 16
                    {
                        desc = parse_waveformatex(payload, report);
                    }
                }
                "fmt " if payload.len() >= 16 => {
                    desc = parse_waveformatex(payload, report);
                    // Estimate WAV duration if data chunk is known later; also store fmt info
                }
                "data" => {
                    if let (Some(sr), Some(ch), Some(bps)) = (
                        report.audio_sample_rate,
                        report.audio_channels,
                        report.audio_bit_depth,
                    ) {
                        let byte_rate = sr as f64 * ch as f64 * (bps as f64 / 8.0);
                        if byte_rate > 0.0 {
                            let effective_bytes = size as f64;
                            report.duration_secs = Some(effective_bytes / byte_rate);
                        }
                    }
                    desc = format!("PCM Audio Data ({size} bytes)");
                }
                "idx1" => {
                    let entries = size / 16;
                    let mut keyframes = 0usize;
                    for i in 0..entries.min(4096) {
                        let flags = read_u32_le(payload, i * 16 + 4).unwrap_or(0);
                        if (flags & 0x10) != 0 {
                            keyframes += 1;
                        }
                    }
                    report.keyframe_count = Some(keyframes);
                    desc = format!("AVI Old Index: {entries} chunk entries ({keyframes} flagged keyframes)");
                }
                _ => {
                    desc = format!("Chunk ({size} bytes)");
                }
            }

            nodes.push(ContainerNode {
                name: id,
                offset: pos as u64,
                size: size as u64 + 8,
                description: desc,
                hex_preview: format_hex_preview(payload, 16),
                children,
            });
        }

        // RIFF chunks are word-aligned (padded to even byte boundary)
        let padded = size + (size & 1);
        let next = payload_start.saturating_add(padded);
        if next <= pos {
            break;
        }
        pos = next;
    }

    nodes
}

fn summarize_movi_chunks(movi_payload: &[u8], payload_offset: u64) -> Vec<ContainerNode> {
    let mut nodes = Vec::new();
    let mut pos = 4usize; // skip "movi" FourCC
    let mut preview_count = 0usize;
    while pos + 8 <= movi_payload.len() && preview_count < 12 {
        let id = fourcc_string(&movi_payload[pos..pos + 4]);
        let size = read_u32_le(movi_payload, pos + 4).unwrap_or(0) as usize;
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(size).min(movi_payload.len());
        let label = if id.ends_with("dc") || id.ends_with("db") {
            "Compressed/Uncompressed Video Frame"
        } else if id.ends_with("wb") {
            "Audio Wave Chunk"
        } else {
            "Stream Chunk"
        };
        nodes.push(ContainerNode {
            name: id,
            offset: payload_offset + pos as u64,
            size: size as u64 + 8,
            description: format!("{label} ({size} bytes)"),
            hex_preview: format_hex_preview(&movi_payload[data_start..data_end], 16),
            children: Vec::new(),
        });
        preview_count += 1;
        let next = data_start.saturating_add(size + (size & 1));
        if next <= pos {
            break;
        }
        pos = next;
    }
    nodes
}

fn parse_waveformatex(payload: &[u8], report: &mut MediaProbeReport) -> String {
    let format_tag = read_u16_le(payload, 0).unwrap_or(1);
    let channels = read_u16_le(payload, 2).unwrap_or(2);
    let sample_rate = read_u32_le(payload, 4).unwrap_or(44100);
    let bits = read_u16_le(payload, 14).unwrap_or(16);
    report.audio_channels = Some(channels);
    report.audio_sample_rate = Some(sample_rate);
    report.audio_bit_depth = Some(bits);
    let fmt_name = match format_tag {
        0x0001 => "Linear PCM (LPCM)",
        0x0003 => "IEEE Float PCM",
        0x0055 => "MP3 (MPEG Layer-3)",
        0x00FF => "AAC",
        _ => "WAVE Format Tag",
    };
    report.detected_audio_codec = Some(format!("{fmt_name} {bits}-bit"));
    format!("WAVEFORMATEX: {fmt_name}, {sample_rate} Hz, {channels} ch, {bits}-bit")
}

// ---------------------------------------------------------------------------
// Matroska / WebM (EBML) Parser
// ---------------------------------------------------------------------------

fn parse_ebml(data: &[u8], report: &mut MediaProbeReport) {
    report.container_format = "Matroska / WebM (EBML)".to_string();
    report.box_tree = parse_ebml_elements(data, 0, 0, report);
}

pub(crate) fn read_ebml_id(data: &[u8], pos: usize) -> Option<(u32, usize)> {
    let first = *data.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || pos + len > data.len() {
        return None;
    }
    let mut id = 0u32;
    for i in 0..len {
        id = (id << 8) | data[pos + i] as u32;
    }
    Some((id, len))
}

pub(crate) fn read_ebml_vint_size(data: &[u8], pos: usize) -> Option<(u64, usize, bool)> {
    let first = *data.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || pos + len > data.len() {
        return None;
    }
    let mask = if len >= 8 { 0u8 } else { 0xFFu8 >> len };
    let mut val = (first & mask) as u64;
    let mut all_ones = (first & mask) == mask;
    for i in 1..len {
        let b = data[pos + i];
        val = (val << 8) | b as u64;
        if b != 0xFF {
            all_ones = false;
        }
    }
    Some((val, len, all_ones))
}

fn parse_ebml_elements(
    slice: &[u8],
    base_offset: u64,
    depth: usize,
    report: &mut MediaProbeReport,
) -> Vec<ContainerNode> {
    if depth > 7 {
        return Vec::new();
    }
    let mut nodes = Vec::new();
    let mut pos = 0usize;
    let mut count = 0usize;

    while pos < slice.len() && count < 128 {
        let Some((id, id_len)) = read_ebml_id(slice, pos) else {
            break;
        };
        let Some((size, size_len, unknown_size)) = read_ebml_vint_size(slice, pos + id_len) else {
            break;
        };
        let hdr_len = id_len + size_len;
        let payload_len = if unknown_size {
            slice.len() - pos - hdr_len
        } else {
            (size as usize).min(slice.len() - pos - hdr_len)
        };
        let payload = &slice[pos + hdr_len..pos + hdr_len + payload_len];
        let (name, is_master) = ebml_element_meta(id);
        let desc;
        let mut children = Vec::new();

        if is_master {
            children = parse_ebml_elements(
                payload,
                base_offset + pos as u64 + hdr_len as u64,
                depth + 1,
                report,
            );
            if id == 0xAE {
                parse_ebml_track_entry(payload, report);
            }
            desc = format!("EBML Master (0x{id:X})");
        } else {
            desc = interpret_ebml_leaf(id, payload, report);
        }

        nodes.push(ContainerNode {
            name: name.to_string(),
            offset: base_offset + pos as u64,
            size: hdr_len as u64 + payload_len as u64,
            description: desc,
            hex_preview: format_hex_preview(payload, 16),
            children,
        });

        count += 1;
        pos += hdr_len + payload_len;
    }

    nodes
}

fn ebml_element_meta(id: u32) -> (&'static str, bool) {
    match id {
        0x1A45DFA3 => ("EBMLHeader", true),
        0x4282 => ("DocType", false),
        0xEC => ("Void", false),
        0x18538067 => ("Segment", true),
        0x114D9B74 => ("SeekHead", true),
        0x1549A966 => ("Info", true),
        0x2AD7B1 => ("TimestampScale", false),
        0x4489 => ("Duration", false),
        0x4D80 => ("MuxingApp", false),
        0x5741 => ("WritingApp", false),
        0x1654AE6B => ("Tracks", true),
        0xAE => ("TrackEntry", true),
        0xD7 => ("TrackNumber", false),
        0x83 => ("TrackType", false),
        0x88 => ("FlagDefault", false),
        0x55AA => ("FlagForced", false),
        0x536E => ("Name", false),
        0x22B59C => ("Language", false),
        0x22B59D => ("LanguageBCP47", false),
        0x23E383 => ("DefaultDuration", false),
        0x86 => ("CodecID", false),
        0xE0 => ("Video", true),
        0xB0 => ("PixelWidth", false),
        0xBA => ("PixelHeight", false),
        0xE1 => ("Audio", true),
        0xB5 => ("SamplingFrequency", false),
        0x9F => ("Channels", false),
        0x6264 => ("BitDepth", false),
        0x1F43B675 => ("Cluster", true),
        0xE7 => ("Timestamp", false),
        0xA3 => ("SimpleBlock", false),
        0x1C53BB6B => ("Cues", true),
        _ => ("EBMLElement", false),
    }
}

pub(crate) fn read_ebml_uint(payload: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in payload.iter().take(8) {
        v = (v << 8) | b as u64;
    }
    v
}

fn read_ebml_float(payload: &[u8]) -> Option<f64> {
    if payload.len() == 4 {
        Some(f32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as f64)
    } else if payload.len() == 8 {
        Some(f64::from_be_bytes([
            payload[0], payload[1], payload[2], payload[3], payload[4], payload[5], payload[6],
            payload[7],
        ]))
    } else {
        None
    }
}

fn map_ebml_codec_id(codec: &str) -> &str {
    match codec {
        "V_MPEG4/ISO/AVC" => "H.264 / AVC (V_MPEG4/ISO/AVC)",
        "V_MPEGH/ISO/HEVC" => "H.265 / HEVC (V_MPEGH/ISO/HEVC)",
        "V_AV1" => "AV1 (V_AV1)",
        "V_VP9" => "VP9 (V_VP9)",
        "V_VP8" => "VP8 (V_VP8)",
        "V_MPEG2" => "MPEG-2 Video (V_MPEG2)",
        "A_OPUS" => "Opus (A_OPUS)",
        "A_VORBIS" => "Vorbis (A_VORBIS)",
        "A_AAC" | "A_AAC/MPEG4/LC" | "A_AAC/MPEG4/LC/SBR" | "A_AAC/MPEG2/LC" => "AAC (A_AAC)",
        "A_FLAC" => "FLAC (A_FLAC)",
        "A_AC3" => "Dolby Digital AC-3 (A_AC3)",
        "A_EAC3" => "Dolby Digital Plus E-AC-3 (A_EAC3)",
        "A_TRUEHD" => "Dolby TrueHD (A_TRUEHD)",
        "A_DTS" | "A_DTS/EXPRESS" | "A_DTS/LOSSLESS" => "DTS Surround (A_DTS)",
        "A_MPEG/L3" => "MP3 (A_MPEG/L3)",
        "A_PCM/INT/LIT" | "A_PCM/FLOAT/IEEE" => "Linear PCM (A_PCM)",
        "S_TEXT/UTF8" => "UTF-8 Subtitles (SRT)",
        "S_TEXT/ASS" => "ASS Subtitles (S_TEXT/ASS)",
        "S_TEXT/SSA" => "SSA Subtitles (S_TEXT/SSA)",
        "S_TEXT/WEBVTT" => "WebVTT Subtitles (S_TEXT/WEBVTT)",
        "S_HDMV/PGS" => "Blu-ray PGS Bitmap Subtitles (S_HDMV/PGS)",
        "S_VOBSUB" => "DVD VobSub Bitmap Subtitles (S_VOBSUB)",
        "S_DVBSUB" => "DVB Subtitles (S_DVBSUB)",
        _ => codec,
    }
}

fn interpret_ebml_leaf(id: u32, payload: &[u8], report: &mut MediaProbeReport) -> String {
    match id {
        0x4282 => {
            let doc = String::from_utf8_lossy(payload).trim_end_matches('\0').to_string();
            if doc == "webm" {
                report.container_format = "WebM (Matroska Profile)".to_string();
            } else if doc == "matroska" {
                report.container_format = "Matroska (MKV / EBML)".to_string();
            }
            format!("DocType = '{doc}'")
        }
        0xEC => format!("Void padding ({} bytes)", payload.len()),
        0x4D80 | 0x5741 | 0x536E => {
            let s = String::from_utf8_lossy(payload).trim_end_matches('\0').to_string();
            format!("String = '{s}'")
        }
        0x22B59C | 0x22B59D => {
            let lang = String::from_utf8_lossy(payload).trim_end_matches('\0').to_string();
            format!("Language = '{lang}'")
        }
        0xD7 => format!("TrackNumber = {}", read_ebml_uint(payload)),
        0x88 => format!("FlagDefault = {}", read_ebml_uint(payload) != 0),
        0x55AA => format!("FlagForced = {}", read_ebml_uint(payload) != 0),
        0x23E383 => {
            let ns = read_ebml_uint(payload);
            if ns > 0 {
                format!("DefaultDuration = {ns} ns ({:.3} fps)", 1_000_000_000.0 / ns as f64)
            } else {
                "DefaultDuration = 0 ns".to_string()
            }
        }
        0x86 => {
            let codec = String::from_utf8_lossy(payload).trim_end_matches('\0').to_string();
            let friendly = map_ebml_codec_id(&codec).to_string();
            if codec.starts_with("V_") {
                report.detected_video_codec = Some(friendly.clone());
            } else if codec.starts_with("A_") {
                report.detected_audio_codec = Some(friendly.clone());
            }
            format!("CodecID = {friendly}")
        }
        0x83 => {
            let tt = read_ebml_uint(payload);
            let label = match tt {
                1 => "Video",
                2 => "Audio",
                17 => "Subtitle",
                _ => "Other",
            };
            format!("TrackType = {tt} ({label})")
        }
        0xB0 => {
            let w = read_ebml_uint(payload) as u32;
            let h = report.resolution.map(|r| r.1).unwrap_or(0);
            report.resolution = Some((w, h));
            format!("PixelWidth = {w}")
        }
        0xBA => {
            let h = read_ebml_uint(payload) as u32;
            let w = report.resolution.map(|r| r.0).unwrap_or(0);
            report.resolution = Some((w, h));
            format!("PixelHeight = {h}")
        }
        0xB5 => {
            let sr = read_ebml_float(payload).unwrap_or(48000.0);
            report.audio_sample_rate = Some(sr.round() as u32);
            format!("SamplingFrequency = {sr:.0} Hz")
        }
        0x9F => {
            let ch = read_ebml_uint(payload) as u16;
            report.audio_channels = Some(ch);
            format!("Channels = {ch}")
        }
        0x6264 => {
            let bd = read_ebml_uint(payload) as u16;
            report.audio_bit_depth = Some(bd);
            format!("BitDepth = {bd}-bit")
        }
        0x4489 => {
            let dur_ticks = read_ebml_float(payload).unwrap_or(0.0);
            // Default Matroska TimecodeScale is 1_000_000 ns (1 ms per tick)
            let secs = dur_ticks / 1000.0;
            if secs > 0.0 {
                report.duration_secs = Some(secs);
            }
            format!("Duration = {secs:.3}s")
        }
        _ => format!("Element 0x{id:X} ({} bytes)", payload.len()),
    }
}

fn parse_ebml_track_entry(payload: &[u8], report: &mut MediaProbeReport) {
    let mut track_number = 0u32;
    let mut track_type = 0u64;
    let mut codec_id = String::new();
    let mut lang_iso = None::<String>;
    let mut lang_bcp47 = None::<String>;
    let mut name = None::<String>;
    let mut is_default = true;
    let mut is_forced = false;
    let mut width = None::<u32>;
    let mut height = None::<u32>;
    let mut fps = None::<f64>;
    let mut sample_rate = None::<u32>;
    let mut channels = None::<u16>;
    let mut bit_depth = None::<u16>;

    let mut pos = 0usize;
    while pos < payload.len() {
        let Some((id, id_len)) = read_ebml_id(payload, pos) else {
            break;
        };
        let Some((size, size_len, unknown)) = read_ebml_vint_size(payload, pos + id_len) else {
            break;
        };
        let hdr = id_len + size_len;
        let avail = payload.len() - pos - hdr;
        let plen = if unknown {
            avail
        } else {
            size.min(avail as u64) as usize
        };
        let child = &payload[pos + hdr..pos + hdr + plen];
        match id {
            0xD7 => track_number = read_ebml_uint(child) as u32,
            0x83 => track_type = read_ebml_uint(child),
            0x86 => {
                codec_id = String::from_utf8_lossy(child)
                    .trim_end_matches('\0')
                    .to_string()
            }
            0x88 => is_default = read_ebml_uint(child) != 0,
            0x55AA => is_forced = read_ebml_uint(child) != 0,
            0x536E => {
                let s = String::from_utf8_lossy(child)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    name = Some(s);
                }
            }
            0x22B59C => {
                let s = String::from_utf8_lossy(child)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    lang_iso = Some(s);
                }
            }
            0x22B59D => {
                let s = String::from_utf8_lossy(child)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    lang_bcp47 = Some(s);
                }
            }
            0x23E383 => {
                let ns = read_ebml_uint(child);
                if ns > 0 {
                    let rate = 1_000_000_000.0 / ns as f64;
                    if (1.0..=240.0).contains(&rate) {
                        fps = Some(rate);
                    }
                }
            }
            0xE0 => {
                let mut vpos = 0usize;
                while vpos < child.len() {
                    let Some((vid, vid_len)) = read_ebml_id(child, vpos) else {
                        break;
                    };
                    let Some((vsize, vsize_len, vunk)) = read_ebml_vint_size(child, vpos + vid_len)
                    else {
                        break;
                    };
                    let vhdr = vid_len + vsize_len;
                    let vavail = child.len() - vpos - vhdr;
                    let vlen = if vunk {
                        vavail
                    } else {
                        vsize.min(vavail as u64) as usize
                    };
                    let vleaf = &child[vpos + vhdr..vpos + vhdr + vlen];
                    match vid {
                        0xB0 => width = Some(read_ebml_uint(vleaf) as u32),
                        0xBA => height = Some(read_ebml_uint(vleaf) as u32),
                        _ => {}
                    }
                    vpos += vhdr + vlen;
                }
            }
            0xE1 => {
                let mut apos = 0usize;
                while apos < child.len() {
                    let Some((aid, aid_len)) = read_ebml_id(child, apos) else {
                        break;
                    };
                    let Some((asize, asize_len, aunk)) = read_ebml_vint_size(child, apos + aid_len)
                    else {
                        break;
                    };
                    let ahdr = aid_len + asize_len;
                    let aavail = child.len() - apos - ahdr;
                    let alen = if aunk {
                        aavail
                    } else {
                        asize.min(aavail as u64) as usize
                    };
                    let aleaf = &child[apos + ahdr..apos + ahdr + alen];
                    match aid {
                        0xB5 => sample_rate = read_ebml_float(aleaf).map(|f| f.round() as u32),
                        0x9F => channels = Some(read_ebml_uint(aleaf) as u16),
                        0x6264 => bit_depth = Some(read_ebml_uint(aleaf) as u16),
                        _ => {}
                    }
                    apos += ahdr + alen;
                }
            }
            _ => {}
        }
        pos += hdr + plen;
    }

    let kind = match track_type {
        1 => DetectedTrackKind::Video,
        2 => DetectedTrackKind::Audio,
        17 => DetectedTrackKind::Subtitle,
        _ => {
            if codec_id.starts_with("V_") {
                DetectedTrackKind::Video
            } else if codec_id.starts_with("A_") {
                DetectedTrackKind::Audio
            } else if codec_id.starts_with("S_") {
                DetectedTrackKind::Subtitle
            } else {
                return;
            }
        }
    };

    if track_number == 0 {
        track_number = report.tracks.len() as u32 + 1;
    }
    let codec_name = if codec_id.is_empty() {
        format!("{kind:?} Track")
    } else {
        map_ebml_codec_id(&codec_id).to_string()
    };
    if kind == DetectedTrackKind::Video && report.frame_rate.is_none() {
        report.frame_rate = fps;
    }

    report.tracks.push(DetectedTrack {
        track_number,
        kind,
        codec_id,
        codec_name,
        language: lang_bcp47.or(lang_iso),
        name,
        is_default,
        is_forced,
        width,
        height,
        fps,
        sample_rate,
        channels,
        bit_depth,
    });
}

// ---------------------------------------------------------------------------
// Other Formats: Ogg, FLAC, MPEG-TS, MP3, GIF
// ---------------------------------------------------------------------------

fn parse_ogg(data: &[u8], report: &mut MediaProbeReport) {
    report.container_format = "Ogg Container (RFC 3533)".to_string();
    let mut codec = "Ogg Stream";
    if data.windows(8).any(|w| w == b"OpusHead") {
        codec = "Opus (Ogg Opus)";
    } else if data.windows(6).any(|w| w == b"vorbis") {
        codec = "Vorbis";
    } else if data.windows(6).any(|w| w == b"theora") {
        codec = "Theora Video";
    }
    report.detected_audio_codec = Some(codec.to_string());
    report.box_tree = vec![ContainerNode {
        name: "OggS Page 0".to_string(),
        offset: 0,
        size: data.len() as u64,
        description: format!("Detected {codec} bitstream"),
        hex_preview: format_hex_preview(data, 16),
        children: Vec::new(),
    }];
}

fn parse_flac(data: &[u8], report: &mut MediaProbeReport) {
    report.container_format = "FLAC Native Stream".to_string();
    report.detected_audio_codec = Some("FLAC Lossless Audio".to_string());
    if data.len() >= 26 {
        let sr = ((data[18] as u32) << 12) | ((data[19] as u32) << 4) | ((data[20] as u32) >> 4);
        let ch = (((data[20] >> 1) & 0x07) + 1) as u16;
        let bps = ((((data[20] & 0x01) << 4) | (data[21] >> 4)) + 1) as u16;
        report.audio_sample_rate = Some(sr);
        report.audio_channels = Some(ch);
        report.audio_bit_depth = Some(bps);
    }
    report.box_tree = vec![ContainerNode {
        name: "fLaC STREAMINFO".to_string(),
        offset: 0,
        size: data.len() as u64,
        description: "FLAC Stream Marker & Metadata Block".to_string(),
        hex_preview: format_hex_preview(data, 16),
        children: Vec::new(),
    }];
}

fn is_mpeg_ts(data: &[u8]) -> bool {
    data.len() >= 376 && data[0] == 0x47 && data[188] == 0x47
}

fn parse_mpeg_ts(data: &[u8], report: &mut MediaProbeReport) {
    report.container_format = "MPEG-2 Transport Stream (188-byte TS packets)".to_string();
    let packets = (data.len() / 188).min(8);
    let mut children = Vec::new();
    for i in 0..packets {
        let pkt = &data[i * 188..(i + 1) * 188];
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | pkt[2] as u16;
        children.push(ContainerNode {
            name: format!("TS Packet #{i}"),
            offset: (i * 188) as u64,
            size: 188,
            description: format!("Sync=0x47, PID=0x{pid:04X}"),
            hex_preview: format_hex_preview(pkt, 16),
            children: Vec::new(),
        });
    }
    report.box_tree = children;
}

fn parse_mp3(data: &[u8], report: &mut MediaProbeReport) {
    report.container_format = "MPEG Audio Elementary Stream (MP3)".to_string();
    report.detected_audio_codec = Some("MP3 (MPEG-1/2 Audio Layer III)".to_string());
    report.box_tree = vec![ContainerNode {
        name: if data.starts_with(b"ID3") {
            "ID3v2 Tag + MPEG Frames".to_string()
        } else {
            "MPEG Audio Frame".to_string()
        },
        offset: 0,
        size: data.len() as u64,
        description: "MPEG Layer III Bitstream".to_string(),
        hex_preview: format_hex_preview(data, 16),
        children: Vec::new(),
    }];
}

fn parse_gif(data: &[u8], report: &mut MediaProbeReport) {
    report.container_format = "GIF Animated Image".to_string();
    report.detected_video_codec = Some("LZW Palette Animation".to_string());
    if data.len() >= 10 {
        let w = read_u16_le(data, 6).unwrap_or(0) as u32;
        let h = read_u16_le(data, 8).unwrap_or(0) as u32;
        report.resolution = Some((w, h));
    }
    report.box_tree = vec![ContainerNode {
        name: "GIF Header".to_string(),
        offset: 0,
        size: data.len() as u64,
        description: "Logical Screen Descriptor".to_string(),
        hex_preview: format_hex_preview(data, 16),
        children: Vec::new(),
    }];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_box(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn test_probe_synthetic_isobmff_mp4() {
        let mut ftyp_payload = Vec::new();
        ftyp_payload.extend_from_slice(b"isom");
        ftyp_payload.extend_from_slice(&512u32.to_be_bytes());
        ftyp_payload.extend_from_slice(b"isommp42avc1");
        let ftyp = make_box(b"ftyp", &ftyp_payload);

        // mvhd v0: 4 bytes ver/flags + 8 bytes times + 4 bytes timescale + 4 bytes duration + 80 bytes tail
        let mut mvhd_payload = vec![0u8; 100];
        mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd_payload[16..20].copy_from_slice(&12500u32.to_be_bytes()); // 12.5s
        let mvhd = make_box(b"mvhd", &mvhd_payload);

        // avc1 visual sample entry (78 bytes header + empty)
        let mut avc1_payload = vec![0u8; 78];
        avc1_payload[24..26].copy_from_slice(&1920u16.to_be_bytes());
        avc1_payload[26..28].copy_from_slice(&1080u16.to_be_bytes());
        let avc1 = make_box(b"avc1", &avc1_payload);

        let mut stsd_payload = vec![0u8; 8];
        stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd_payload.extend_from_slice(&avc1);
        let stsd = make_box(b"stsd", &stsd_payload);

        let mut stss_payload = vec![0u8; 16];
        stss_payload[4..8].copy_from_slice(&2u32.to_be_bytes());
        let stss = make_box(b"stss", &stss_payload);

        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&stsd);
        stbl_payload.extend_from_slice(&stss);
        let stbl = make_box(b"stbl", &stbl_payload);
        let minf = make_box(b"minf", &stbl);
        let mdia = make_box(b"mdia", &minf);
        let trak = make_box(b"trak", &mdia);
        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        moov_payload.extend_from_slice(&trak);
        let moov = make_box(b"moov", &moov_payload);

        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&ftyp);
        mp4.extend_from_slice(&moov);

        let rep = probe_media_bytes(&mp4, "synthetic.mp4", "synthetic.mp4", mp4.len() as u64);
        assert!(rep.container_format.contains("ISO-BMFF"));
        assert_eq!(rep.detected_video_codec.as_deref(), Some("H.264 / MPEG-4 AVC"));
        assert_eq!(rep.resolution, Some((1920, 1080)));
        assert_eq!(rep.keyframe_count, Some(2));
        assert!((rep.duration_secs.unwrap_or(0.0) - 12.5).abs() < 0.01);
        assert_eq!(rep.box_tree.len(), 2);
        assert_eq!(rep.box_tree[0].name, "ftyp");
        assert_eq!(rep.box_tree[1].name, "moov");
    }

    #[test]
    fn test_probe_synthetic_ebml_mkv() {
        fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(id);
            let len = payload.len();
            assert!(len < 126);
            out.push(0x80 | (len as u8));
            out.extend_from_slice(payload);
            out
        }

        let doctype = ebml_elem(&[0x42, 0x82], b"matroska");
        let header = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &doctype);

        let pw = ebml_elem(&[0xB0], &1280u16.to_be_bytes());
        let ph = ebml_elem(&[0xBA], &720u16.to_be_bytes());
        let mut vid_p = Vec::new();
        vid_p.extend_from_slice(&pw);
        vid_p.extend_from_slice(&ph);
        let vid = ebml_elem(&[0xE0], &vid_p);
        let v_num = ebml_elem(&[0xD7], &[1]);
        let v_type = ebml_elem(&[0x83], &[1]);
        let v_codec = ebml_elem(&[0x86], b"V_AV1");
        let mut te_v = Vec::new();
        te_v.extend_from_slice(&v_num);
        te_v.extend_from_slice(&v_type);
        te_v.extend_from_slice(&v_codec);
        te_v.extend_from_slice(&vid);
        let track_v = ebml_elem(&[0xAE], &te_v);

        let a_num = ebml_elem(&[0xD7], &[2]);
        let a_type = ebml_elem(&[0x83], &[2]);
        let a_lang = ebml_elem(&[0x22, 0xB5, 0x9D], b"en");
        let a_codec = ebml_elem(&[0x86], b"A_OPUS");
        let mut te_a = Vec::new();
        te_a.extend_from_slice(&a_num);
        te_a.extend_from_slice(&a_type);
        te_a.extend_from_slice(&a_lang);
        te_a.extend_from_slice(&a_codec);
        let track_a = ebml_elem(&[0xAE], &te_a);

        let s_num = ebml_elem(&[0xD7], &[3]);
        let s_type = ebml_elem(&[0x83], &[17]);
        let s_lang = ebml_elem(&[0x22, 0xB5, 0x9D], b"id");
        let s_name = ebml_elem(&[0x53, 0x6E], b"Indonesian Forced");
        let s_forced = ebml_elem(&[0x55, 0xAA], &[1]);
        let s_codec = ebml_elem(&[0x86], b"S_TEXT/UTF8");
        let mut te_s = Vec::new();
        te_s.extend_from_slice(&s_num);
        te_s.extend_from_slice(&s_type);
        te_s.extend_from_slice(&s_lang);
        te_s.extend_from_slice(&s_name);
        te_s.extend_from_slice(&s_forced);
        te_s.extend_from_slice(&s_codec);
        let track_s = ebml_elem(&[0xAE], &te_s);

        let mut tracks_p = Vec::new();
        tracks_p.extend_from_slice(&track_v);
        tracks_p.extend_from_slice(&track_a);
        tracks_p.extend_from_slice(&track_s);
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks_p);
        let seg = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &tracks);

        let mut mkv = Vec::new();
        mkv.extend_from_slice(&header);
        mkv.extend_from_slice(&seg);

        let rep = probe_media_bytes(&mkv, "synthetic.mkv", "synthetic.mkv", mkv.len() as u64);
        assert_eq!(rep.container_format, "Matroska (MKV / EBML)");
        assert_eq!(rep.detected_video_codec.as_deref(), Some("AV1 (V_AV1)"));
        assert_eq!(rep.detected_audio_codec.as_deref(), Some("Opus (A_OPUS)"));
        assert_eq!(rep.resolution, Some((1280, 720)));
        assert_eq!(rep.tracks.len(), 3);
        assert_eq!(rep.tracks[0].kind, DetectedTrackKind::Video);
        assert_eq!(rep.tracks[1].language.as_deref(), Some("en"));
        assert_eq!(rep.tracks[2].kind, DetectedTrackKind::Subtitle);
        assert_eq!(rep.tracks[2].language.as_deref(), Some("id"));
        assert_eq!(rep.tracks[2].name.as_deref(), Some("Indonesian Forced"));
        assert!(rep.tracks[2].is_forced);
    }
}
