use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::f32::consts::PI;
use std::time::Instant;

#[cfg(windows)]
use windows::core::PSTR;
#[cfg(windows)]
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutGetPosition, waveOutOpen, waveOutPause, waveOutPrepareHeader,
    waveOutReset, waveOutRestart, waveOutUnprepareHeader, waveOutWrite, CALLBACK_NULL, HWAVEOUT,
    WAVEFORMATEX, WAVEHDR, WAVE_FORMAT_PCM, WAVE_MAPPER, WHDR_DONE,
};
#[cfg(windows)]
use windows::Win32::Media::{MMTIME, TIME_SAMPLES};

pub const EQ_FREQS_HZ: [f32; 5] = [60.0, 250.0, 1000.0, 4000.0, 12000.0];
pub const EQ_LABELS: [&str; 5] = ["60 Hz", "250 Hz", "1 kHz", "4 kHz", "12 kHz"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EqPreset {
    Flat,
    CinemaBass,
    VocalClarity,
    TrebleSparkle,
    NightMode,
}

impl EqPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::CinemaBass => "Cinema Bass",
            Self::VocalClarity => "Vocal Clarity",
            Self::TrebleSparkle => "Treble Sparkle",
            Self::NightMode => "Night Mode",
        }
    }

    pub fn gains_db(self) -> [f32; 5] {
        match self {
            Self::Flat => [0.0, 0.0, 0.0, 0.0, 0.0],
            Self::CinemaBass => [6.5, 3.0, 0.0, 1.5, 3.0],
            Self::VocalClarity => [-3.0, -1.0, 4.5, 5.0, 1.5],
            Self::TrebleSparkle => [-1.0, 0.0, 1.5, 4.5, 6.5],
            Self::NightMode => [-5.0, 1.5, 3.5, 2.0, -3.5],
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl Default for BiquadCoeffs {
    fn default() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadState {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl BiquadState {
    #[inline]
    fn process(&mut self, x: f32, c: &BiquadCoeffs) -> f32 {
        let y = c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2;
        if !y.is_finite() {
            *self = Self::default();
            return 0.0;
        }
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// 5-Band RBJ Biquad Stereo Graphic Equalizer.
#[derive(Debug, Clone)]
pub struct GraphicEq5 {
    pub gains_db: [f32; 5],
    pub enabled: bool,
    sample_rate: u32,
    coeffs: [BiquadCoeffs; 5],
    states_l: [BiquadState; 5],
    states_r: [BiquadState; 5],
}

impl Default for GraphicEq5 {
    fn default() -> Self {
        let mut eq = Self {
            gains_db: [0.0; 5],
            enabled: true,
            sample_rate: 44100,
            coeffs: [BiquadCoeffs::default(); 5],
            states_l: [BiquadState::default(); 5],
            states_r: [BiquadState::default(); 5],
        };
        eq.recompute(44100);
        eq
    }
}

impl GraphicEq5 {
    pub fn set_gains(&mut self, gains_db: [f32; 5]) {
        let clamped = gains_db.map(|g| g.clamp(-12.0, 12.0));
        if clamped != self.gains_db {
            self.gains_db = clamped;
            self.recompute(self.sample_rate);
        }
    }

    pub fn apply_preset(&mut self, preset: EqPreset) {
        self.set_gains(preset.gains_db());
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(8000);
        if sr != self.sample_rate {
            self.recompute(sr);
            self.reset_states();
        }
    }

    pub fn reset_states(&mut self) {
        self.states_l = [BiquadState::default(); 5];
        self.states_r = [BiquadState::default(); 5];
    }

    fn recompute(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate.max(8000);
        for i in 0..5 {
            self.coeffs[i] = match i {
                0 => rbj_low_shelf(EQ_FREQS_HZ[i], 0.707, self.gains_db[i], self.sample_rate as f32),
                4 => rbj_high_shelf(EQ_FREQS_HZ[i], 0.707, self.gains_db[i], self.sample_rate as f32),
                _ => rbj_peaking(EQ_FREQS_HZ[i], 1.15, self.gains_db[i], self.sample_rate as f32),
            };
        }
    }

    /// Processes interleaved stereo samples in-place.
    pub fn process_stereo_in_place(&mut self, samples: &mut [f32]) {
        if !self.enabled || self.gains_db.iter().all(|g| g.abs() < 0.05) {
            return;
        }
        for frame in samples.chunks_exact_mut(2) {
            let mut l = frame[0];
            let mut r = frame[1];
            for band in 0..5 {
                let c = &self.coeffs[band];
                l = self.states_l[band].process(l, c);
                r = self.states_r[band].process(r, c);
            }
            frame[0] = l.clamp(-1.0, 1.0);
            frame[1] = r.clamp(-1.0, 1.0);
        }
    }
}

fn rbj_peaking(f0: f32, q: f32, gain_db: f32, fs: f32) -> BiquadCoeffs {
    if gain_db.abs() < 0.01 {
        return BiquadCoeffs::default();
    }
    let a = 10.0f32.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * (f0.min(fs * 0.45) / fs);
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / (2.0 * q);
    let a0 = 1.0 + alpha / a;
    BiquadCoeffs {
        b0: (1.0 + alpha * a) / a0,
        b1: (-2.0 * cos_w0) / a0,
        b2: (1.0 - alpha * a) / a0,
        a1: (-2.0 * cos_w0) / a0,
        a2: (1.0 - alpha / a) / a0,
    }
}

fn rbj_low_shelf(f0: f32, slope: f32, gain_db: f32, fs: f32) -> BiquadCoeffs {
    if gain_db.abs() < 0.01 {
        return BiquadCoeffs::default();
    }
    let a = 10.0f32.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * (f0.min(fs * 0.45) / fs);
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / 2.0 * ((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0).max(0.01).sqrt();
    let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
    let a0 = (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
    BiquadCoeffs {
        b0: (a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha)) / a0,
        b1: (2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0)) / a0,
        b2: (a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha)) / a0,
        a1: (-2.0 * ((a - 1.0) + (a + 1.0) * cos_w0)) / a0,
        a2: ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha) / a0,
    }
}

fn rbj_high_shelf(f0: f32, slope: f32, gain_db: f32, fs: f32) -> BiquadCoeffs {
    if gain_db.abs() < 0.01 {
        return BiquadCoeffs::default();
    }
    let a = 10.0f32.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * (f0.min(fs * 0.45) / fs);
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / 2.0 * ((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0).max(0.01).sqrt();
    let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
    let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
    BiquadCoeffs {
        b0: (a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha)) / a0,
        b1: (-2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0)) / a0,
        b2: (a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha)) / a0,
        a1: (2.0 * ((a - 1.0) - (a + 1.0) * cos_w0)) / a0,
        a2: ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha) / a0,
    }
}

/// Real-time audio levels, stereo oscilloscope, and 32-band logarithmic FFT spectrum.
#[derive(Debug, Clone)]
pub struct AudioMeterState {
    pub rms_l: f32,
    pub rms_r: f32,
    pub peak_l: f32,
    pub peak_r: f32,
    pub spectrum_32: [f32; 32],
    pub osc_left: [f32; 128],
    pub osc_right: [f32; 128],
}

impl Default for AudioMeterState {
    fn default() -> Self {
        Self {
            rms_l: 0.0,
            rms_r: 0.0,
            peak_l: 0.0,
            peak_r: 0.0,
            spectrum_32: [0.0; 32],
            osc_left: [0.0; 128],
            osc_right: [0.0; 128],
        }
    }
}

/// Computes FFT spectrum, RMS/Peak meters, and oscilloscope traces from stereo PCM chunks.
pub struct AudioAnalyzer {
    mono_ring: VecDeque<f32>,
    state: AudioMeterState,
}

impl Default for AudioAnalyzer {
    fn default() -> Self {
        Self {
            mono_ring: VecDeque::from(vec![0.0; 256]),
            state: AudioMeterState::default(),
        }
    }
}

impl AudioAnalyzer {
    pub fn analyze_stereo(&mut self, stereo: &[f32], sample_rate: u32) -> &AudioMeterState {
        if stereo.len() < 2 {
            return &self.state;
        }
        let frames = stereo.len() / 2;
        let mut sum_sq_l = 0.0f32;
        let mut sum_sq_r = 0.0f32;
        let mut pk_l = 0.0f32;
        let mut pk_r = 0.0f32;

        for frame in stereo.chunks_exact(2) {
            let l = frame[0];
            let r = frame[1];
            sum_sq_l += l * l;
            sum_sq_r += r * r;
            pk_l = pk_l.max(l.abs());
            pk_r = pk_r.max(r.abs());

            if self.mono_ring.len() >= 256 {
                self.mono_ring.pop_front();
            }
            self.mono_ring.push_back(0.5 * (l + r));
        }

        let inv_n = 1.0 / (frames.max(1) as f32);
        self.state.rms_l = (sum_sq_l * inv_n).sqrt().clamp(0.0, 1.0);
        self.state.rms_r = (sum_sq_r * inv_n).sqrt().clamp(0.0, 1.0);
        self.state.peak_l = (self.state.peak_l * 0.7).max(pk_l.clamp(0.0, 1.0));
        self.state.peak_r = (self.state.peak_r * 0.7).max(pk_r.clamp(0.0, 1.0));

        // Downsample / slice into 128-point stereo oscilloscope trace
        let step = (frames as f32 / 128.0).max(1.0);
        for i in 0..128 {
            let idx = ((i as f32 * step) as usize).min(frames - 1);
            self.state.osc_left[i] = stereo[idx * 2];
            self.state.osc_right[i] = stereo[idx * 2 + 1];
        }

        // Compute 256-point Hann-windowed FFT
        let bins = compute_fft_256_magnitudes(&self.mono_ring);
        let max_freq = (sample_rate as f32 * 0.5).max(8000.0);
        let min_freq = 40.0f32;
        let ratio = (max_freq / min_freq).powf(1.0 / 32.0);

        for band in 0..32 {
            let f_lo = min_freq * ratio.powi(band as i32);
            let f_hi = min_freq * ratio.powi((band + 1) as i32);
            let b_lo = ((f_lo * 256.0 / sample_rate as f32).floor() as usize).clamp(1, 127);
            let b_hi = ((f_hi * 256.0 / sample_rate as f32).ceil() as usize).clamp(b_lo, 127);
            let mut mag = 0.0f32;
            for b in b_lo..=b_hi {
                mag = mag.max(bins[b]);
            }
            // Convert magnitude to dB-scaled normalized bar height [0..1]
            let db = 20.0 * (mag + 1e-6).log10();
            let norm = ((db + 54.0) / 54.0).clamp(0.0, 1.0);
            let smoothed = if norm > self.state.spectrum_32[band] {
                norm
            } else {
                self.state.spectrum_32[band] * 0.75 + norm * 0.25
            };
            self.state.spectrum_32[band] = smoothed;
        }

        &self.state
    }

    pub fn decay_idle(&mut self) -> &AudioMeterState {
        self.state.rms_l *= 0.8;
        self.state.rms_r *= 0.8;
        self.state.peak_l *= 0.85;
        self.state.peak_r *= 0.85;
        for b in &mut self.state.spectrum_32 {
            *b *= 0.82;
        }
        &self.state
    }

    pub fn state(&self) -> &AudioMeterState {
        &self.state
    }
}

/// 256-point radix-2 Cooley-Tukey FFT returning normalized magnitude of bins `0..128`.
pub fn compute_fft_256_magnitudes(ring: &VecDeque<f32>) -> [f32; 128] {
    const N: usize = 256;
    let mut re = [0.0f32; N];
    let mut im = [0.0f32; N];

    for (i, &s) in ring.iter().take(N).enumerate() {
        let hann = 0.5 * (1.0 - (2.0 * PI * i as f32 / (N - 1) as f32).cos());
        re[i] = s * hann;
    }

    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..N {
        let mut bit = N >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Butterfly stages
    let mut len = 2usize;
    while len <= N {
        let half = len / 2;
        let angle = -2.0 * PI / (len as f32);
        let wlen_re = angle.cos();
        let wlen_im = angle.sin();
        let mut i = 0usize;
        while i < N {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
                let next_w_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_w_re;
            }
            i += len;
        }
        len <<= 1;
    }

    let mut mags = [0.0f32; 128];
    let scale = 2.0 / (N as f32 * 0.5); // compensate for Hann coherent gain (0.5)
    for k in 0..128 {
        mags[k] = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale;
    }
    mags
}

#[cfg(windows)]
struct SubmittedWaveBuf {
    hdr: WAVEHDR,
    _pcm: Vec<i16>,
}

/// Native Windows `waveOut` audio output sink with master clock tracking and speed resampling.
pub struct WaveOutSink {
    #[cfg(windows)]
    hwo: Option<HWAVEOUT>,
    #[cfg(windows)]
    in_flight: Vec<Box<SubmittedWaveBuf>>,
    sample_rate: u32,
    submitted_hw_frames: u64,
    anchor_media_secs: Option<f64>,
    anchor_hw_frames: u64,
    current_speed: f64,
    paused: bool,
    virtual_mode: bool,
    virtual_clock_base_secs: f64,
    virtual_anchor_instant: Instant,
}

// `HWAVEOUT` is owned exclusively by the dedicated playback worker thread.
unsafe impl Send for WaveOutSink {}

impl WaveOutSink {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(8000);
        #[cfg(windows)]
        let mut hwo_out = HWAVEOUT::default();
        #[cfg(windows)]
        let open_ok = unsafe {
            let wfx = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: sr,
                nAvgBytesPerSec: sr * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            waveOutOpen(
                Some(&mut hwo_out),
                WAVE_MAPPER,
                &wfx,
                0,
                0,
                CALLBACK_NULL,
            ) == 0
        };

        #[cfg(not(windows))]
        let open_ok = false;

        Self {
            #[cfg(windows)]
            hwo: if open_ok { Some(hwo_out) } else { None },
            #[cfg(windows)]
            in_flight: Vec::new(),
            sample_rate: sr,
            submitted_hw_frames: 0,
            anchor_media_secs: None,
            anchor_hw_frames: 0,
            current_speed: 1.0,
            paused: false,
            virtual_mode: !open_ok,
            virtual_clock_base_secs: 0.0,
            virtual_anchor_instant: Instant::now(),
        }
    }

    pub fn is_virtual_fallback(&self) -> bool {
        self.virtual_mode
    }

    pub fn set_speed(&mut self, speed: f64) {
        let clamped = speed.clamp(0.25, 2.5);
        if (clamped - self.current_speed).abs() > 1e-4 {
            // Re-anchor clock at current position before changing rate
            if let Some(cur) = self.clock_secs() {
                self.anchor_media_secs = Some(cur);
                self.anchor_hw_frames = self.hw_played_frames();
                self.virtual_clock_base_secs = cur;
                self.virtual_anchor_instant = Instant::now();
            }
            self.current_speed = clamped;
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        if paused {
            if let Some(cur) = self.clock_secs() {
                self.virtual_clock_base_secs = cur;
            }
            #[cfg(windows)]
            if let Some(hwo) = self.hwo {
                unsafe {
                    let _ = waveOutPause(hwo);
                }
            }
        } else {
            self.virtual_anchor_instant = Instant::now();
            #[cfg(windows)]
            if let Some(hwo) = self.hwo {
                unsafe {
                    let _ = waveOutRestart(hwo);
                }
            }
        }
        self.paused = paused;
    }

    pub fn reset(&mut self, new_media_secs: f64) {
        #[cfg(windows)]
        if let Some(hwo) = self.hwo {
            unsafe {
                let _ = waveOutReset(hwo);
                for mut buf in self.in_flight.drain(..) {
                    let _ = waveOutUnprepareHeader(
                        hwo,
                        &mut buf.hdr,
                        std::mem::size_of::<WAVEHDR>() as u32,
                    );
                }
            }
        }
        self.submitted_hw_frames = 0;
        self.anchor_media_secs = None;
        self.anchor_hw_frames = 0;
        self.virtual_clock_base_secs = new_media_secs;
        self.virtual_anchor_instant = Instant::now();
    }

    /// Reclaims finished `WAVEHDR` buffers so memory never grows unboundedly.
    pub fn reclaim_completed(&mut self) {
        #[cfg(windows)]
        if let Some(hwo) = self.hwo {
            let mut idx = 0usize;
            while idx < self.in_flight.len() {
                if (self.in_flight[idx].hdr.dwFlags & WHDR_DONE) != 0 {
                    let mut buf = self.in_flight.swap_remove(idx);
                    unsafe {
                        let _ = waveOutUnprepareHeader(
                            hwo,
                            &mut buf.hdr,
                            std::mem::size_of::<WAVEHDR>() as u32,
                        );
                    }
                } else {
                    idx += 1;
                }
            }
        }
    }

    /// Submits stereo float PCM samples (after applying volume and speed resampling) to `waveOut`.
    pub fn write_stereo_f32(&mut self, pts_secs: f64, stereo: &[f32], volume: f32, muted: bool) {
        self.reclaim_completed();
        if stereo.len() < 2 {
            return;
        }
        if self.anchor_media_secs.is_none() {
            self.anchor_media_secs = Some(pts_secs);
            self.anchor_hw_frames = self.hw_played_frames();
            self.virtual_clock_base_secs = pts_secs;
            self.virtual_anchor_instant = Instant::now();
        }

        let in_frames = stereo.len() / 2;
        let out_frames = ((in_frames as f64 / self.current_speed).round() as usize).max(1);
        let gain = if muted { 0.0 } else { volume.clamp(0.0, 1.5) };

        let mut pcm_i16 = Vec::with_capacity(out_frames * 2);
        for o in 0..out_frames {
            let src_pos = (o as f64 * self.current_speed).min((in_frames - 1) as f64);
            let i0 = src_pos.floor() as usize;
            let i1 = (i0 + 1).min(in_frames - 1);
            let frac = (src_pos - i0 as f64) as f32;
            let l = stereo[i0 * 2] * (1.0 - frac) + stereo[i1 * 2] * frac;
            let r = stereo[i0 * 2 + 1] * (1.0 - frac) + stereo[i1 * 2 + 1] * frac;
            pcm_i16.push((l * gain * 32767.0).clamp(-32767.0, 32767.0) as i16);
            pcm_i16.push((r * gain * 32767.0).clamp(-32767.0, 32767.0) as i16);
        }

        #[cfg(windows)]
        if let Some(hwo) = self.hwo {
            let byte_len = (pcm_i16.len() * std::mem::size_of::<i16>()) as u32;
            let mut boxed = Box::new(SubmittedWaveBuf {
                hdr: WAVEHDR::default(),
                _pcm: pcm_i16,
            });
            boxed.hdr.lpData = PSTR(boxed._pcm.as_mut_ptr() as *mut u8);
            boxed.hdr.dwBufferLength = byte_len;

            let prep = unsafe {
                waveOutPrepareHeader(
                    hwo,
                    &mut boxed.hdr,
                    std::mem::size_of::<WAVEHDR>() as u32,
                )
            };
            if prep == 0 {
                let wr = unsafe {
                    waveOutWrite(
                        hwo,
                        &mut boxed.hdr,
                        std::mem::size_of::<WAVEHDR>() as u32,
                    )
                };
                if wr == 0 {
                    self.submitted_hw_frames += out_frames as u64;
                    self.in_flight.push(boxed);
                    return;
                }
                unsafe {
                    let _ = waveOutUnprepareHeader(
                        hwo,
                        &mut boxed.hdr,
                        std::mem::size_of::<WAVEHDR>() as u32,
                    );
                }
            }
            // If waveOutWrite failed transiently, switch to virtual fallback timing
            self.virtual_mode = true;
        }

        self.submitted_hw_frames += out_frames as u64;
    }

    fn hw_played_frames(&self) -> u64 {
        #[cfg(windows)]
        if let Some(hwo) = self.hwo {
            let mut mmt = MMTIME {
                wType: TIME_SAMPLES,
                ..Default::default()
            };
            let res = unsafe {
                waveOutGetPosition(hwo, &mut mmt, std::mem::size_of::<MMTIME>() as u32)
            };
            if res == 0 {
                return unsafe { mmt.u.sample as u64 };
            }
        }
        0
    }

    pub fn queued_ms(&self) -> f64 {
        if self.virtual_mode {
            return 0.0;
        }
        let played = self.hw_played_frames();
        let queued = self.submitted_hw_frames.saturating_sub(played);
        (queued as f64 / self.sample_rate as f64) * 1000.0
    }

    /// Returns the active audio hardware playback clock in media seconds, if initialized.
    pub fn clock_secs(&self) -> Option<f64> {
        let anchor = self.anchor_media_secs?;
        if self.virtual_mode {
            if self.paused {
                return Some(self.virtual_clock_base_secs);
            }
            return Some(
                self.virtual_clock_base_secs
                    + self.virtual_anchor_instant.elapsed().as_secs_f64() * self.current_speed,
            );
        }
        let played = self.hw_played_frames().saturating_sub(self.anchor_hw_frames);
        Some(anchor + (played as f64 / self.sample_rate as f64) * self.current_speed)
    }
}

impl Drop for WaveOutSink {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(hwo) = self.hwo.take() {
            unsafe {
                let _ = waveOutReset(hwo);
                for mut buf in self.in_flight.drain(..) {
                    let _ = waveOutUnprepareHeader(
                        hwo,
                        &mut buf.hdr,
                        std::mem::size_of::<WAVEHDR>() as u32,
                    );
                }
                let _ = waveOutClose(hwo);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fft_and_eq_1000hz_sine() {
        let sample_rate = 44100u32;
        let freq = 1000.0f32;
        let mut stereo = Vec::with_capacity(512 * 2);
        for i in 0..512 {
            let s = 0.8 * (2.0 * PI * freq * (i as f32 / sample_rate as f32)).sin();
            stereo.push(s);
            stereo.push(s);
        }

        let mut eq = GraphicEq5::default();
        eq.set_sample_rate(sample_rate);
        eq.set_gains([0.0, 0.0, 6.0, 0.0, 0.0]); // +6 dB at 1 kHz

        let mut boosted = stereo.clone();
        eq.process_stereo_in_place(&mut boosted);

        let rms_before: f32 =
            (stereo.iter().map(|v| v * v).sum::<f32>() / stereo.len() as f32).sqrt();
        let rms_after: f32 =
            (boosted.iter().map(|v| v * v).sum::<f32>() / boosted.len() as f32).sqrt();
        assert!(
            rms_after > rms_before * 1.3,
            "1kHz boost should raise RMS: before={rms_before}, after={rms_after}"
        );

        let mut analyzer = AudioAnalyzer::default();
        let meters = analyzer.analyze_stereo(&stereo, sample_rate);
        assert!(meters.rms_l > 0.4);
        // Bin ~6 for 1000 Hz (1000 * 256 / 44100 = 5.8) sits in mid-spectrum bands (13..18)
        let max_band = meters
            .spectrum_32
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(idx, _)| idx)
            .unwrap();
        assert!(
            (12..=19).contains(&max_band),
            "expected peak FFT band around 1 kHz (12..19), got band {max_band}"
        );
    }
}
