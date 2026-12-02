/// Interactive engineering knowledge cards built into CineRust's Encyclopedia tab.
#[derive(Debug, Clone)]
pub struct EncyclopediaEntry {
    pub title: &'static str,
    pub category: &'static str,
    pub badge: &'static str,
    pub summary: &'static str,
    pub technical_specs: &'static [&'static str],
}

pub fn all_entries() -> &'static [EncyclopediaEntry] {
    &[
        EncyclopediaEntry {
            title: "AV1 (AOMedia Video 1)",
            category: "Video Codecs",
            badge: "Royalty-Free / 2018",
            summary: "Open, royalty-free next-gen video codec using 128x128 superblocks, multi-symbol arithmetic coding, and film grain synthesis. Delivers ~30% better bitrate efficiency than HEVC/VP9.",
            technical_specs: &[
                "Chroma: 4:2:0 / 4:2:2 / 4:4:4 (8, 10, 12-bit)",
                "Containers: MP4 (av01), MKV (V_AV1), WebM",
                "Hardware Decode: Intel 11th+ / Arc, NVIDIA RTX 30/40+, AMD RX 6000+",
            ],
        },
        EncyclopediaEntry {
            title: "H.265 / HEVC (MPEG-H Part 2)",
            category: "Video Codecs",
            badge: "4K & HDR Standard",
            summary: "Uses Coding Tree Units (up to 64x64) and 35 intra-prediction angles, cutting bitrates roughly in half compared to H.264 at equal perceptual quality.",
            technical_specs: &[
                "Profiles: Main (8-bit), Main 10 (10-bit HDR10 / Dolby Vision)",
                "Containers: MP4 (hvc1 / hev1), MKV (V_MPEGH/ISO/HEVC), MPEG-TS",
                "Entropy Coding: Context-Adaptive Binary Arithmetic Coding (CABAC)",
            ],
        },
        EncyclopediaEntry {
            title: "H.264 / AVC (MPEG-4 Part 10)",
            category: "Video Codecs",
            badge: "Universal Compatibility",
            summary: "Workhorse video codec using 16x16 macroblocks, integer DCT transforms, I/P/B frames, and CABAC/CAVLC entropy coding. Supported on virtually every GPU and OS.",
            technical_specs: &[
                "Profiles: Baseline, Main, High (8-bit 4:2:0), High 10",
                "NAL Units: SPS, PPS, IDR Keyframes, Slice Headers",
                "Containers: MP4 (avc1/avc3), MKV, FLV, MPEG-TS, AVI",
            ],
        },
        EncyclopediaEntry {
            title: "VP9 & H.266 / VVC",
            category: "Video Codecs",
            badge: "Web & Next-Gen",
            summary: "VP9 powers open web 4K streaming (YouTube/WebM) with 64x64 superblocks. H.266/VVC (2020) pushes compression another ~35-50% past HEVC with 128x128 QTMT blocks.",
            technical_specs: &[
                "VP9 FourCC: vp09 (MP4) / V_VP9 (MKV/WebM)",
                "VVC FourCC: vvc1 / vvi1 (MP4)",
                "Key Concept: Higher compression trades higher decoder compute for lower bandwidth",
            ],
        },
        EncyclopediaEntry {
            title: "Opus Audio Codec",
            category: "Audio Codecs",
            badge: "6-510 kbps / Ultra-Low Latency",
            summary: "IETF RFC 6716 hybrid codec blending SILK (speech linear prediction) and CELT (MDCT music coding). Unrivaled quality across both low-bitrate voice and transparent stereo.",
            technical_specs: &[
                "Sample Rates: Internal 48 kHz (resamples 8-48 kHz input)",
                "Latency: 5 ms to 66.5 ms (20 ms default frame)",
                "Containers: WebM, MKV (A_OPUS), Ogg, MP4 (Opus/dOps)",
            ],
        },
        EncyclopediaEntry {
            title: "AAC, MP3 & Dolby AC-3 / E-AC-3",
            category: "Audio Codecs",
            badge: "Lossy Psychoacoustic",
            summary: "Transforms PCM into frequency sub-bands via MDCT (AAC/AC-3) or hybrid filterbanks (MP3) and discards tones masked below human hearing thresholds.",
            technical_specs: &[
                "AAC-LC / HE-AAC: Standard MP4/HLS audio (mp4a), ~128-256 kbps stereo",
                "AC-3 / E-AC-3: Cinema & broadcast 5.1/7.1 surround up to 768 kbps",
                "MP3: Legacy MPEG-1 Layer III (pre-echo prone below 128 kbps)",
            ],
        },
        EncyclopediaEntry {
            title: "FLAC, ALAC & Linear PCM (LPCM)",
            category: "Audio Codecs",
            badge: "Lossless & Uncompressed",
            summary: "FLAC and ALAC apply linear predictive coding + Rice entropy coding for bit-exact archival (~45-60% size). LPCM stores raw amplitude samples directly.",
            technical_specs: &[
                "PCM Bitrate = SampleRate x BitDepth x Channels (CD = 1,411.2 kbps)",
                "Dynamic Range: ~6.02 x N + 1.76 dB (16-bit = 98.1 dB; 24-bit = 146 dB)",
                "Windows Audio: WASAPI & waveOut mix in Float32 or 16-bit LPCM",
            ],
        },
        EncyclopediaEntry {
            title: "ISO-BMFF (MP4 / MOV) Container",
            category: "Container Formats",
            badge: "Big-Endian Atoms / Boxes",
            summary: "Hierarchical tree of length-prefixed 4CC boxes: ftyp (brand), moov (header, mvhd, trak, mdia, minf, stbl), and mdat (interleaved packets). Fast-start MP4 places moov before mdat.",
            technical_specs: &[
                "stsd: Holds codec sample entries & decoder config (avcC, hvcC, av1C, esds)",
                "stss: Sync Sample Table listing IDR keyframe indices for seeking",
                "stts / ctts: DTS delta & PTS-DTS composition offset tables",
            ],
        },
        EncyclopediaEntry {
            title: "Matroska (MKV / WebM) & RIFF (AVI / WAV)",
            category: "Container Formats",
            badge: "EBML vs. RIFF",
            summary: "MKV uses variable-length EBML VINT IDs/sizes (Segment -> Info, Tracks, Cluster, Cues) supporting virtually any codec or ASS subtitle. RIFF/AVI uses little-endian chunks + idx1.",
            technical_specs: &[
                "MKV Magic: 1A 45 DF A3 (EBML Header -> DocType 'matroska' / 'webm')",
                "RIFF Magic: 'RIFF' + u32 size + 'AVI ' or 'WAVE'",
                "MPEG-TS: Fixed 188-byte streaming packets anchored on 0x47 sync bytes",
            ],
        },
        EncyclopediaEntry {
            title: "Color Spaces: YCbCr, Chroma Subsampling & NV12",
            category: "Color & Pixel Layouts",
            badge: "BT.601 / BT.709 / BT.2020",
            summary: "Separates human-sensitive brightness (Y') from color difference (Cb, Cr) so chroma can be subsampled 4:2:0 (50% bandwidth savings) without noticeable loss.",
            technical_specs: &[
                "BT.709 HD Luma: Y' = 0.2126 R' + 0.7152 G' + 0.0722 B'",
                "NV12 (4:2:0): Full WxH Y plane followed by interleaved Wx(H/2) UV plane",
                "HDR10 (PQ / ST 2084): 10-bit nonlinear luminance up to 10,000 nits",
            ],
        },
        EncyclopediaEntry {
            title: "GOP Architecture, PTS/DTS & A/V Synchronization",
            category: "Playback Engine",
            badge: "Master Clock Architecture",
            summary: "B-frames reference both past and future frames, requiring out-of-order decoding (DTS) before display sorting (PTS). Players anchor the Master Clock to audio hardware.",
            technical_specs: &[
                "Drift = Video_PTS - Audio_Hardware_Clock",
                "Video Ahead (> +5ms): Hold frame until audio clock advances",
                "Video Late (< -80ms): Drop late video frames to keep audio glitch-free",
            ],
        },
    ]
}
