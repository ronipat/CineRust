use crate::probe::{read_ebml_id, read_ebml_uint, read_ebml_vint_size};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// A single timed subtitle cue.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleCue {
    pub start_secs: f64,
    pub end_secs: f64,
    pub text: String,
}

/// Collection of subtitle cues loaded from `.srt` or `.vtt`.
#[derive(Debug, Clone, Default)]
pub struct SubtitleTrack {
    pub source_name: String,
    pub cues: Vec<SubtitleCue>,
}

impl SubtitleTrack {
    pub fn load_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read subtitle file '{}': {e}", path.display()))?;
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Subtitles".to_string());
        Ok(Self::parse_str(&raw, name))
    }

    pub fn parse_str(input: &str, source_name: String) -> Self {
        let cleaned = input.trim_start_matches('\u{FEFF}').replace("\r\n", "\n");
        let mut cues = Vec::new();

        for block in cleaned.split("\n\n") {
            let lines: Vec<&str> = block
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect();
            if lines.is_empty() {
                continue;
            }
            // Skip WEBVTT header or NOTE blocks
            if lines[0].starts_with("WEBVTT") || lines[0].starts_with("NOTE") {
                continue;
            }

            let time_idx = lines.iter().position(|l| l.contains("-->"));
            let Some(t_idx) = time_idx else {
                continue;
            };

            let Some((start_secs, end_secs)) = parse_timestamp_range(lines[t_idx]) else {
                continue;
            };

            let body = lines[t_idx + 1..].join("\n");
            let text = strip_subtitle_tags(&body);
            if !text.is_empty() {
                cues.push(SubtitleCue {
                    start_secs,
                    end_secs,
                    text,
                });
            }
        }

        cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        Self { source_name, cues }
    }

    /// Returns active subtitle text at `pts_secs` shifted by `delay_ms`.
    pub fn active_cue_at(&self, pts_secs: f64, delay_ms: i64) -> Option<&str> {
        let shifted = pts_secs - (delay_ms as f64 / 1000.0);
        self.cues
            .iter()
            .find(|c| shifted >= c.start_secs && shifted <= c.end_secs)
            .map(|c| c.text.as_str())
    }
}

fn parse_timestamp_range(line: &str) -> Option<(f64, f64)> {
    let (lhs, rhs_full) = line.split_once("-->")?;
    let rhs = rhs_full.split_whitespace().next()?;
    let start = parse_timestamp(lhs.trim())?;
    let end = parse_timestamp(rhs.trim())?;
    Some((start, end))
}

fn parse_timestamp(ts: &str) -> Option<f64> {
    let normalized = ts.replace(',', ".");
    let parts: Vec<&str> = normalized.split(':').collect();
    match parts.len() {
        3 => {
            let h: f64 = parts[0].parse().ok()?;
            let m: f64 = parts[1].parse().ok()?;
            let s: f64 = parts[2].parse().ok()?;
            Some(h * 3600.0 + m * 60.0 + s)
        }
        2 => {
            let m: f64 = parts[0].parse().ok()?;
            let s: f64 = parts[1].parse().ok()?;
            Some(m * 60.0 + s)
        }
        _ => None,
    }
}

fn strip_subtitle_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_angle = false;
    let mut in_brace = false;
    for ch in input.chars() {
        match ch {
            '<' => in_angle = true,
            '>' => in_angle = false,
            '{' => in_brace = true,
            '}' => in_brace = false,
            _ if !in_angle && !in_brace => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Extracts an embedded text subtitle track (`S_TEXT/UTF8`, `ASS`, `SSA`, `WebVTT`)
/// directly from a Matroska / WebM file using indexed `Cues` or a sequential cluster scan.
pub fn extract_embedded_subtitle_track(
    path: &Path,
    track_number: u32,
    track_label: &str,
) -> Result<SubtitleTrack, String> {
    let mut file = File::open(path)
        .map_err(|e| format!("Failed to open media for subtitle extraction: {e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Failed to stat media file: {e}"))?
        .len();

    let head_len = (file_len as usize).min(256 * 1024);
    let mut head = vec![0u8; head_len];
    file.read_exact(&mut head)
        .map_err(|e| format!("Failed to read container header: {e}"))?;

    if !head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Err(
            "Embedded subtitle extraction supports Matroska / WebM (MKV) containers.".to_string(),
        );
    }

    let (segment_data_offset, timestamp_scale_ns, cues_rel_pos) =
        parse_mkv_segment_header(&head)?;

    let mut cues = Vec::new();
    if let Some(cues_rel) = cues_rel_pos {
        let cues_abs = segment_data_offset.saturating_add(cues_rel);
        if cues_abs < file_len {
            if let Ok(indexed) = extract_mkv_cues_via_index(
                &mut file,
                file_len,
                segment_data_offset,
                cues_abs,
                timestamp_scale_ns,
                track_number,
            ) {
                cues = indexed;
            }
        }
    }

    if cues.is_empty() {
        cues = extract_mkv_cues_via_cluster_scan(
            &mut file,
            file_len,
            segment_data_offset,
            timestamp_scale_ns,
            track_number,
        )?;
    }

    if cues.is_empty() {
        return Err(format!(
            "No text subtitle cues found for embedded track #{track_number} (bitmap/PGS tracks require external .srt/.vtt)."
        ));
    }

    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    Ok(SubtitleTrack {
        source_name: track_label.to_string(),
        cues,
    })
}

fn parse_mkv_segment_header(head: &[u8]) -> Result<(u64, u64, Option<u64>), String> {
    let mut pos = 0usize;
    let mut segment_data_offset = None;

    while pos < head.len() {
        let Some((id, id_len)) = read_ebml_id(head, pos) else {
            break;
        };
        let Some((size, size_len, unknown)) = read_ebml_vint_size(head, pos + id_len) else {
            break;
        };
        let hdr = id_len + size_len;
        if id == 0x18538067 {
            segment_data_offset = Some((pos + hdr) as u64);
            break;
        }
        let step = if unknown {
            break;
        } else {
            size.min((head.len() - pos - hdr) as u64) as usize
        };
        pos += hdr + step;
    }

    let seg_off = segment_data_offset
        .ok_or_else(|| "Matroska Segment element not found in file header".to_string())?;
    let mut timestamp_scale_ns = 1_000_000u64;
    let mut cues_rel_pos = None;

    let slice = &head[seg_off as usize..];
    let mut spos = 0usize;
    while spos < slice.len() {
        let Some((id, id_len)) = read_ebml_id(slice, spos) else {
            break;
        };
        let Some((size, size_len, unknown)) = read_ebml_vint_size(slice, spos + id_len) else {
            break;
        };
        let hdr = id_len + size_len;
        if id == 0x1F43B675 {
            break;
        }
        let plen = if unknown {
            slice.len() - spos - hdr
        } else {
            size.min((slice.len() - spos - hdr) as u64) as usize
        };
        let payload = &slice[spos + hdr..spos + hdr + plen];
        if id == 0x1549A966 {
            if let Some(scale) = parse_info_timestamp_scale(payload) {
                timestamp_scale_ns = scale;
            }
        } else if id == 0x114D9B74 && cues_rel_pos.is_none() {
            cues_rel_pos = parse_seekhead_for_id(payload, 0x1C53BB6B);
        }
        spos += hdr + plen;
    }

    Ok((seg_off, timestamp_scale_ns, cues_rel_pos))
}

fn parse_info_timestamp_scale(info_payload: &[u8]) -> Option<u64> {
    let mut pos = 0usize;
    while pos < info_payload.len() {
        let (id, id_len) = read_ebml_id(info_payload, pos)?;
        let (size, size_len, unknown) = read_ebml_vint_size(info_payload, pos + id_len)?;
        let hdr = id_len + size_len;
        let plen = if unknown {
            info_payload.len() - pos - hdr
        } else {
            size.min((info_payload.len() - pos - hdr) as u64) as usize
        };
        if id == 0x2AD7B1 {
            let v = read_ebml_uint(&info_payload[pos + hdr..pos + hdr + plen]);
            if v > 0 {
                return Some(v);
            }
        }
        pos += hdr + plen;
    }
    None
}

fn parse_seekhead_for_id(seekhead_payload: &[u8], target_id: u32) -> Option<u64> {
    let mut pos = 0usize;
    while pos < seekhead_payload.len() {
        let (id, id_len) = read_ebml_id(seekhead_payload, pos)?;
        let (size, size_len, unknown) = read_ebml_vint_size(seekhead_payload, pos + id_len)?;
        let hdr = id_len + size_len;
        let plen = if unknown {
            seekhead_payload.len() - pos - hdr
        } else {
            size.min((seekhead_payload.len() - pos - hdr) as u64) as usize
        };
        let entry = &seekhead_payload[pos + hdr..pos + hdr + plen];
        if id == 0x4DBB {
            let mut epos = 0usize;
            let mut seek_id = None;
            let mut seek_pos = None;
            while epos < entry.len() {
                let Some((eid, eid_len)) = read_ebml_id(entry, epos) else {
                    break;
                };
                let Some((esize, esize_len, eunk)) = read_ebml_vint_size(entry, epos + eid_len)
                else {
                    break;
                };
                let ehdr = eid_len + esize_len;
                let eplen = if eunk {
                    entry.len() - epos - ehdr
                } else {
                    esize.min((entry.len() - epos - ehdr) as u64) as usize
                };
                let child = &entry[epos + ehdr..epos + ehdr + eplen];
                if eid == 0x53AB {
                    seek_id = Some(read_ebml_uint(child) as u32);
                } else if eid == 0x53AC {
                    seek_pos = Some(read_ebml_uint(child));
                }
                epos += ehdr + eplen;
            }
            if seek_id == Some(target_id) {
                return seek_pos;
            }
        }
        pos += hdr + plen;
    }
    None
}

fn read_at_max(file: &mut File, offset: u64, file_len: u64, max_bytes: usize) -> Result<Vec<u8>, String> {
    if offset >= file_len {
        return Ok(Vec::new());
    }
    let to_read = (file_len - offset).min(max_bytes as u64) as usize;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Seek failed at {offset}: {e}"))?;
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf)
        .map_err(|e| format!("Read failed at {offset}: {e}"))?;
    Ok(buf)
}

fn extract_mkv_cues_via_index(
    file: &mut File,
    file_len: u64,
    segment_data_offset: u64,
    cues_abs_offset: u64,
    timestamp_scale_ns: u64,
    track_number: u32,
) -> Result<Vec<SubtitleCue>, String> {
    let hdr_buf = read_at_max(file, cues_abs_offset, file_len, 16)?;
    let (id, id_len) = read_ebml_id(&hdr_buf, 0).ok_or("Invalid MKV Cues ID")?;
    if id != 0x1C53BB6B {
        return Err("SeekHead offset did not point to MKV Cues".to_string());
    }
    let (size, size_len, _) =
        read_ebml_vint_size(&hdr_buf, id_len).ok_or("Invalid MKV Cues size")?;
    let payload_offset = cues_abs_offset + (id_len + size_len) as u64;
    let payload_len = size.min(4 * 1024 * 1024) as usize;
    let cues_payload = read_at_max(file, payload_offset, file_len, payload_len)?;

    let mut targets: Vec<(u64, u64, u64, Option<u64>)> = Vec::new();
    let mut pos = 0usize;
    while pos < cues_payload.len() {
        let Some((cid, cid_len)) = read_ebml_id(&cues_payload, pos) else {
            break;
        };
        let Some((csize, csize_len, cunk)) = read_ebml_vint_size(&cues_payload, pos + cid_len)
        else {
            break;
        };
        let chdr = cid_len + csize_len;
        let cplen = if cunk {
            cues_payload.len() - pos - chdr
        } else {
            csize.min((cues_payload.len() - pos - chdr) as u64) as usize
        };
        if cid == 0xBB {
            let cue_pt = &cues_payload[pos + chdr..pos + chdr + cplen];
            let mut cue_time = 0u64;
            let mut p = 0usize;
            while p < cue_pt.len() {
                let Some((pid, pid_len)) = read_ebml_id(cue_pt, p) else {
                    break;
                };
                let Some((psize, psize_len, punk)) = read_ebml_vint_size(cue_pt, p + pid_len) else {
                    break;
                };
                let phdr = pid_len + psize_len;
                let pplen = if punk {
                    cue_pt.len() - p - phdr
                } else {
                    psize.min((cue_pt.len() - p - phdr) as u64) as usize
                };
                let child = &cue_pt[p + phdr..p + phdr + pplen];
                if pid == 0xB3 {
                    cue_time = read_ebml_uint(child);
                } else if pid == 0xB7 {
                    let mut ctrack = 0u32;
                    let mut ccluster = None;
                    let mut crel = None;
                    let mut cdur = None;
                    let mut q = 0usize;
                    while q < child.len() {
                        let Some((qid, qid_len)) = read_ebml_id(child, q) else {
                            break;
                        };
                        let Some((qsize, qsize_len, qunk)) =
                            read_ebml_vint_size(child, q + qid_len)
                        else {
                            break;
                        };
                        let qhdr = qid_len + qsize_len;
                        let qplen = if qunk {
                            child.len() - q - qhdr
                        } else {
                            qsize.min((child.len() - q - qhdr) as u64) as usize
                        };
                        let qval = &child[q + qhdr..q + qhdr + qplen];
                        match qid {
                            0xF7 => ctrack = read_ebml_uint(qval) as u32,
                            0xF1 => ccluster = Some(read_ebml_uint(qval)),
                            0xF0 => crel = Some(read_ebml_uint(qval)),
                            0xB2 => cdur = Some(read_ebml_uint(qval)),
                            _ => {}
                        }
                        q += qhdr + qplen;
                    }
                    if ctrack == track_number {
                        if let (Some(cl_pos), Some(rel_pos)) = (ccluster, crel) {
                            targets.push((cue_time, cl_pos, rel_pos, cdur));
                        }
                    }
                }
                p += phdr + pplen;
            }
        }
        pos += chdr + cplen;
    }

    let tick_secs = timestamp_scale_ns as f64 / 1_000_000_000.0;
    let mut cached_cluster: Option<(u64, u64)> = None;
    let mut result = Vec::with_capacity(targets.len());

    for (cue_time, cl_rel, blk_rel, cue_dur) in targets {
        let cluster_abs = segment_data_offset.saturating_add(cl_rel);
        let cluster_data_abs = if let Some((c_key, c_data)) = cached_cluster {
            if c_key == cluster_abs {
                c_data
            } else {
                let Some(d) = resolve_cluster_data_offset(file, cluster_abs, file_len) else {
                    continue;
                };
                cached_cluster = Some((cluster_abs, d));
                d
            }
        } else {
            let Some(d) = resolve_cluster_data_offset(file, cluster_abs, file_len) else {
                continue;
            };
            cached_cluster = Some((cluster_abs, d));
            d
        };

        let blk_abs = cluster_data_abs.saturating_add(blk_rel);
        let Ok(blk_buf) = read_at_max(file, blk_abs, file_len, 4096) else {
            continue;
        };
        if let Some((text, block_dur)) =
            parse_subtitle_block_element(&blk_buf, track_number)
        {
            let start_secs = cue_time as f64 * tick_secs;
            let dur_ticks = block_dur.or(cue_dur).unwrap_or(0);
            let dur_secs = if dur_ticks > 0 {
                (dur_ticks as f64 * tick_secs).clamp(0.15, 30.0)
            } else {
                2.5
            };
            result.push(SubtitleCue {
                start_secs,
                end_secs: start_secs + dur_secs,
                text,
            });
        }
    }

    Ok(result)
}

fn resolve_cluster_data_offset(file: &mut File, cluster_abs: u64, file_len: u64) -> Option<u64> {
    let chdr = read_at_max(file, cluster_abs, file_len, 16).ok()?;
    let (id, id_len) = read_ebml_id(&chdr, 0)?;
    if id != 0x1F43B675 {
        return None;
    }
    let (_, size_len, _) = read_ebml_vint_size(&chdr, id_len)?;
    Some(cluster_abs + (id_len + size_len) as u64)
}

fn extract_mkv_cues_via_cluster_scan(
    file: &mut File,
    file_len: u64,
    segment_data_offset: u64,
    timestamp_scale_ns: u64,
    track_number: u32,
) -> Result<Vec<SubtitleCue>, String> {
    let scan_limit = file_len.min(segment_data_offset.saturating_add(128 * 1024 * 1024));
    let tick_secs = timestamp_scale_ns as f64 / 1_000_000_000.0;
    let mut cues = Vec::new();
    let mut pos = segment_data_offset;
    let mut hdr = [0u8; 16];

    while pos + 4 < scan_limit {
        let to_read = (scan_limit - pos).min(16) as usize;
        file.seek(SeekFrom::Start(pos))
            .map_err(|e| format!("Cluster scan seek failed: {e}"))?;
        if file.read_exact(&mut hdr[..to_read]).is_err() {
            break;
        }
        let Some((id, id_len)) = read_ebml_id(&hdr[..to_read], 0) else {
            break;
        };
        let Some((size, size_len, unknown)) = read_ebml_vint_size(&hdr[..to_read], id_len) else {
            break;
        };
        let header_len = (id_len + size_len) as u64;
        let data_start = pos + header_len;
        let next_pos = if unknown {
            scan_limit
        } else {
            data_start.saturating_add(size).min(file_len)
        };

        if id == 0x1F43B675 {
            let mut cpos = data_start;
            let c_end = next_pos.min(scan_limit);
            let mut cluster_ts = 0u64;
            while cpos + 4 < c_end {
                let c_hdr_len = (c_end - cpos).min(16) as usize;
                file.seek(SeekFrom::Start(cpos))
                    .map_err(|e| format!("Cluster child seek failed: {e}"))?;
                if file.read_exact(&mut hdr[..c_hdr_len]).is_err() {
                    break;
                }
                let Some((bid, bid_len)) = read_ebml_id(&hdr[..c_hdr_len], 0) else {
                    break;
                };
                let Some((bsize, bsize_len, bunk)) =
                    read_ebml_vint_size(&hdr[..c_hdr_len], bid_len)
                else {
                    break;
                };
                let bhdr = (bid_len + bsize_len) as u64;
                let bdata = cpos + bhdr;
                let bnext = if bunk {
                    c_end
                } else {
                    bdata.saturating_add(bsize).min(c_end)
                };

                if bid == 0xE7 && bsize <= 8 {
                    if let Ok(ts_bytes) = read_at_max(file, bdata, file_len, bsize as usize) {
                        cluster_ts = read_ebml_uint(&ts_bytes);
                    }
                } else if (bid == 0xA0 || bid == 0xA3) && !bunk && bsize <= 16 * 1024 {
                    if let Ok(buf) =
                        read_at_max(file, cpos, file_len, (bhdr + bsize) as usize)
                    {
                        if let Some((rel_ts, text, block_dur)) =
                            parse_subtitle_block_with_ts(&buf, track_number)
                        {
                            let abs_ticks = (cluster_ts as i64 + rel_ts as i64).max(0) as u64;
                            let start_secs = abs_ticks as f64 * tick_secs;
                            let dur_secs = block_dur
                                .map(|d| (d as f64 * tick_secs).clamp(0.15, 30.0))
                                .unwrap_or(2.5);
                            cues.push(SubtitleCue {
                                start_secs,
                                end_secs: start_secs + dur_secs,
                                text,
                            });
                        }
                    }
                }
                if bnext <= cpos {
                    break;
                }
                cpos = bnext;
            }
        }

        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    Ok(cues)
}

fn parse_subtitle_block_element(buf: &[u8], expected_track: u32) -> Option<(String, Option<u64>)> {
    let (_, text, dur) = parse_subtitle_block_with_ts(buf, expected_track)?;
    Some((text, dur))
}

fn parse_subtitle_block_with_ts(
    buf: &[u8],
    expected_track: u32,
) -> Option<(i16, String, Option<u64>)> {
    let (id, id_len) = read_ebml_id(buf, 0)?;
    let (size, size_len, unknown) = read_ebml_vint_size(buf, id_len)?;
    let hdr = id_len + size_len;
    let plen = if unknown {
        buf.len().saturating_sub(hdr)
    } else {
        size.min(buf.len().saturating_sub(hdr) as u64) as usize
    };
    let payload = &buf[hdr..hdr + plen];

    if id == 0xA0 {
        let mut p = 0usize;
        let mut rel_ts = 0i16;
        let mut text = None;
        let mut dur = None;
        while p < payload.len() {
            let Some((cid, cid_len)) = read_ebml_id(payload, p) else {
                break;
            };
            let Some((csize, csize_len, cunk)) = read_ebml_vint_size(payload, p + cid_len) else {
                break;
            };
            let chdr = cid_len + csize_len;
            let cplen = if cunk {
                payload.len() - p - chdr
            } else {
                csize.min((payload.len() - p - chdr) as u64) as usize
            };
            let child = &payload[p + chdr..p + chdr + cplen];
            if cid == 0xA1 {
                if let Some((ts, t)) = decode_raw_mkv_block(child, expected_track) {
                    rel_ts = ts;
                    text = Some(t);
                }
            } else if cid == 0x9B {
                dur = Some(read_ebml_uint(child));
            }
            p += chdr + cplen;
        }
        text.map(|t| (rel_ts, t, dur))
    } else if id == 0xA1 || id == 0xA3 {
        let (ts, t) = decode_raw_mkv_block(payload, expected_track)?;
        Some((ts, t, None))
    } else {
        None
    }
}

fn decode_raw_mkv_block(block_payload: &[u8], expected_track: u32) -> Option<(i16, String)> {
    let (track_num, vlen, _) = read_ebml_vint_size(block_payload, 0)?;
    if track_num as u32 != expected_track || block_payload.len() < vlen + 3 {
        return None;
    }
    let rel_ts = i16::from_be_bytes([block_payload[vlen], block_payload[vlen + 1]]);
    let flags = block_payload[vlen + 2];
    if ((flags >> 1) & 0x03) != 0 {
        return None;
    }
    let raw_bytes = &block_payload[vlen + 3..];
    let raw_str = std::str::from_utf8(raw_bytes).ok()?;
    let cleaned = normalize_mkv_subtitle_text(raw_str);
    if cleaned.is_empty() {
        return None;
    }
    Some((rel_ts, cleaned))
}

fn normalize_mkv_subtitle_text(raw: &str) -> String {
    // Matroska ASS/SSA packets use `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`.
    let candidate = {
        let parts: Vec<&str> = raw.splitn(9, ',').collect();
        if parts.len() == 9
            && !parts[0].is_empty()
            && parts[0].trim().chars().all(|c| c.is_ascii_digit())
            && !parts[1].is_empty()
            && parts[1].trim().chars().all(|c| c.is_ascii_digit())
        {
            parts[8]
        } else {
            raw
        }
    };
    let with_newlines = candidate.replace("\\N", "\n").replace("\\n", "\n");
    strip_subtitle_tags(&with_newlines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample_gen::ensure_default_samples;
    use std::fs;

    #[test]
    fn test_parse_srt_and_vtt_lookup() {
        let dir = std::env::temp_dir().join("cinerust_subtitles_test");
        let _ = fs::remove_dir_all(&dir);
        let samples = ensure_default_samples(&dir).expect("generate test samples");

        let track = SubtitleTrack::load_file(&samples.test_srt_path).expect("load srt");
        assert_eq!(track.cues.len(), 5);
        assert!(track
            .active_cue_at(0.5, 0)
            .unwrap()
            .contains("SMPTE Color Bars"));
        assert!(track
            .active_cue_at(1.5, 0)
            .unwrap()
            .contains("880 Hz audio pip"));
        assert!(track
            .active_cue_at(3.5, 0)
            .unwrap()
            .contains("Cooley-Tukey FFT"));

        let vtt = "WEBVTT\n\n00:01.000 --> 00:02.500 align:center\n<i>Hello</i> {\\an8}<b>World</b>\n";
        let vtt_track = SubtitleTrack::parse_str(vtt, "test.vtt".to_string());
        assert_eq!(vtt_track.cues.len(), 1);
        assert_eq!(vtt_track.active_cue_at(1.5, 0), Some("Hello World"));
        assert_eq!(vtt_track.active_cue_at(1.5, 1000), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_extract_embedded_mkv_subtitles() {
        fn elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(id);
            let len = payload.len();
            assert!(len < 126);
            out.push(0x80 | (len as u8));
            out.extend_from_slice(payload);
            out
        }

        let dir = std::env::temp_dir().join("cinerust_mkv_sub_extract_test");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);

        // Build BlockGroup (#1) for Track 3 at +1500ms, duration 850ms: "Hello MKV"
        let mut block1_raw = vec![0x83, 0x05, 0xDC, 0x00];
        block1_raw.extend_from_slice(b"Hello MKV");
        let bg1 = elem(
            &[0xA0],
            &[elem(&[0xA1], &block1_raw), elem(&[0x9B], &850u16.to_be_bytes())].concat(),
        );
        let cluster_ts = elem(&[0xE7], &36000u16.to_be_bytes());
        let cluster_payload = [cluster_ts.as_slice(), bg1.as_slice()].concat();
        let cluster = elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_payload);

        let doc = elem(&[0x42, 0x82], b"matroska");
        let header = elem(&[0x1A, 0x45, 0xDF, 0xA3], &doc);
        let info = elem(&[0x15, 0x49, 0xA9, 0x66], &elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes()));

        // Case 1: sequential cluster scan (no Cues)
        let no_cues_seg = elem(&[0x18, 0x53, 0x80, 0x67], &[info.as_slice(), cluster.as_slice()].concat());
        let path_scan = dir.join("scan_sub.mkv");
        fs::write(&path_scan, [header.as_slice(), no_cues_seg.as_slice()].concat()).unwrap();
        let tr_scan = extract_embedded_subtitle_track(&path_scan, 3, "Track 3").unwrap();
        assert_eq!(tr_scan.cues.len(), 1);
        assert_eq!(tr_scan.cues[0].text, "Hello MKV");
        assert!((tr_scan.cues[0].start_secs - 37.5).abs() < 0.01);
        assert!((tr_scan.cues[0].end_secs - 38.35).abs() < 0.01);

        // Case 2: indexed extraction via SeekHead + Cues
        let seek_id = elem(&[0x53, 0xAB], &[0x1C, 0x53, 0xBB, 0x6B]);
        let dummy_seek = elem(
            &[0x4D, 0xBB],
            &[seek_id.as_slice(), elem(&[0x53, 0xAC], &0u32.to_be_bytes()).as_slice()].concat(),
        );
        let dummy_seekhead = elem(&[0x11, 0x4D, 0x9B, 0x74], &dummy_seek);
        let void_elem = elem(&[0xEC], &vec![0u8; 22]);
        let cluster_rel = dummy_seekhead.len() + void_elem.len() + info.len();
        let cues_rel = cluster_rel + cluster.len();

        let seek_pos = elem(&[0x53, 0xAC], &(cues_rel as u32).to_be_bytes());
        let seek = elem(&[0x4D, 0xBB], &[seek_id.as_slice(), seek_pos.as_slice()].concat());
        let seekhead = elem(&[0x11, 0x4D, 0x9B, 0x74], &seek);
        assert_eq!(seekhead.len(), dummy_seekhead.len());

        let cue_track_pos = elem(
            &[0xB7],
            &[
                elem(&[0xF7], &[3]),
                elem(&[0xF1], &(cluster_rel as u32).to_be_bytes()),
                elem(&[0xF0], &(cluster_ts.len() as u32).to_be_bytes()),
                elem(&[0xB2], &850u16.to_be_bytes()),
            ]
            .concat(),
        );
        let cue_pt = elem(
            &[0xBB],
            &[elem(&[0xB3], &37500u16.to_be_bytes()), cue_track_pos].concat(),
        );
        let cues = elem(&[0x1C, 0x53, 0xBB, 0x6B], &cue_pt);

        let seg_indexed = elem(
            &[0x18, 0x53, 0x80, 0x67],
            &[
                seekhead.as_slice(),
                void_elem.as_slice(),
                info.as_slice(),
                cluster.as_slice(),
                cues.as_slice(),
            ]
            .concat(),
        );
        let path_idx = dir.join("indexed_sub.mkv");
        fs::write(&path_idx, [header.as_slice(), seg_indexed.as_slice()].concat()).unwrap();
        let tr_idx = extract_embedded_subtitle_track(&path_idx, 3, "Indexed Track 3").unwrap();
        assert_eq!(tr_idx.cues.len(), 1);
        assert_eq!(tr_idx.cues[0].text, "Hello MKV");

        // Case 3: optional real MKV specified via CINERUST_TEST_MKV
        if let Some(mkv_env) = std::env::var_os("CINERUST_TEST_MKV") {
            let real_mkv = Path::new(&mkv_env);
            if real_mkv.exists() {
                let report = crate::probe::probe_media_file(real_mkv).unwrap();
                let sub_tracks: Vec<_> = report
                    .tracks
                    .iter()
                    .filter(|t| t.kind == crate::probe::DetectedTrackKind::Subtitle)
                    .collect();
                assert!(!sub_tracks.is_empty(), "Expected embedded subtitle tracks in real MKV");
                let last_sub = sub_tracks.last().unwrap();
                let extracted = extract_embedded_subtitle_track(
                    real_mkv,
                    last_sub.track_number,
                    "Embedded English",
                )
                .unwrap();
                println!(
                    "Real MKV embedded subtitles verified: detected={} tracks, extracted track #{} -> {} cues (first={:?})",
                    sub_tracks.len(),
                    last_sub.track_number,
                    extracted.cues.len(),
                    extracted.cues.first()
                );
                assert!(extracted.cues.len() > 100);
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
