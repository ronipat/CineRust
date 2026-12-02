# CineRust

GPU-accelerated native Windows Video Player written in Rust using [GPUI](https://gpui.rs) (DirectX 11, DirectWrite, DirectComposition).

## Features

- **Hardware Video & Surround Audio Playback**: Windows Media Foundation H.264 / HEVC / AV1 decoding paired with live FFmpeg DLL audio bridging for Dolby Digital Plus (E-AC-3), AC-3, and DTS surround downmixing.
- **GPUI DirectX 11 Interface**: Native 60fps video presentation, DirectWrite typography, GPU-cached SVG icons, interactive hover-preview timeline seekbar, Dark & Light themes synced with Windows DWM titlebar colors, and auto-hiding fullscreen glass controls.
- **Container & Track Prober**: Pure-Rust Matroska/WebM EBML and ISO-BMFF/MP4/MOV container inspector with instant Video, Audio, and Embedded Subtitle track switching.
- **Transparent Outlined Subtitles**: Extracts embedded MKV UTF-8 / ASS / WebVTT tracks and loads external `.srt` / `.vtt` files with crisp transparent-background outlined rendering.
- **Same-Network LAN Casting**: SSDP/DLNA, mDNS Google Cast, AirPlay, manual IP probing, live H.264-copy + Stereo AAC-LC fMP4 remuxer, automatic CastV2 reconnect, blank local screen while casting, and a universal `/watch` HTML5 web receiver.
- **Bilingual & Smart Resume**: Full English and Bahasa Indonesia localization (`View → Language`) and automatic per-file playback timestamp persistence with a **Continue Playback?** prompt on startup or reopen.

## Building (Windows)

```bash
cargo test
cargo build --release
```

On Windows GNU toolchains without the Windows SDK `fxc.exe`, [`.cargo/config.toml`](.cargo/config.toml) points `GPUI_FXC_PATH` to `tools/fxc.exe` (compiled from [`tools/fxc_shim.c`](tools/fxc_shim.c) using Windows' built-in `d3dcompiler_47.dll`) so release builds precompile DirectX 11 HLSL shaders cleanly.
