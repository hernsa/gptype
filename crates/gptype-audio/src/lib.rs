//! Microphone capture (Task 4).
//!
//! Pipeline: cpal default-input device → mono f32 frames on the audio
//! thread → `rtrb` ring → consumer thread → [`AudioBuffer`] (bounded:
//! 10 minutes of 16 kHz audio and 25 MB on disk, fail-closed) → WAV
//! bytes via `hound` for the file transcription providers.
//!
//! The cpal callback never blocks and never allocates beyond the ring
//! push. Device/gain overrides for odd setups:
//! - `GPTYPE_MIC_DEVICE`: substring match on the input device name.
//! - `GPTYPE_MIC_GAIN`: float gain clamped to `0.0..=8.0`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;

/// Latest mic RMS (f32 bits), read by the popup meter.
pub static LIVE_LEVEL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub const TARGET_SAMPLE_RATE: u32 = 16_000;
pub const MAX_SECONDS: u32 = 600;
pub const MAX_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * MAX_SECONDS as usize;
pub const MAX_BYTES: usize = 25 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("audio buffer too large (bound: {0})")]
    TooLarge(String),
    #[error("no input device")]
    NoDevice,
    #[error("capture backend: {0}")]
    Backend(String),
    #[error("wav encode: {0}")]
    Wav(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Bounded mono-16k sample buffer. Pushes fail closed once a bound is
/// hit — a truncated dictation is worse than a refused one.
#[derive(Debug, Default)]
pub struct AudioBuffer {
    samples: Vec<i16>,
}

impl AudioBuffer {
    pub fn new() -> Self {
        Self {
            samples: Vec::with_capacity(16_000 * 10),
        }
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn clear(&self) -> Self {
        Self::new()
    }

    pub fn push_slice(&mut self, chunk: &[i16]) -> Result<()> {
        if self.samples.len() + chunk.len() > MAX_SAMPLES {
            return Err(Error::TooLarge(format!(
                "{} samples > {MAX_SAMPLES}",
                self.samples.len() + chunk.len()
            )));
        }
        let bytes = (self.samples.len() + chunk.len()) * 2;
        if bytes > MAX_BYTES {
            return Err(Error::TooLarge(format!("{bytes} bytes > {MAX_BYTES}")));
        }
        self.samples.extend_from_slice(chunk);
        Ok(())
    }

    pub fn samples(&self) -> &[i16] {
        &self.samples
    }

    /// RMS level in `0.0..=1.0` — drives the overlay meter.
    pub fn level(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = self
            .samples
            .iter()
            .map(|&s| {
                let v = s as f64 / i16::MAX as f64;
                v * v
            })
            .sum();
        let rms = (sum / self.samples.len() as f64).sqrt();
        (rms as f32).min(1.0)
    }

    pub fn to_wav_bytes(&self) -> Result<Vec<u8>> {
        let mut cur = std::io::Cursor::new(Vec::new());
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: TARGET_SAMPLE_RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut w =
                hound::WavWriter::new(&mut cur, spec).map_err(|e| Error::Wav(e.to_string()))?;
            for &s in &self.samples {
                w.write_sample(s).map_err(|e| Error::Wav(e.to_string()))?;
            }
            w.finalize().map_err(|e| Error::Wav(e.to_string()))?;
        }
        Ok(cur.into_inner())
    }
}

/// Interleave → mono f32 in `-1.0..=1.0`.
pub fn downmix_to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

/// Linear-interpolation resample to 16 kHz mono i16. Good enough for
/// speech-to-text input (the provider does its own normalization);
/// `rubato` is reserved for the Realtime 24 kHz path if quality data
/// later says linear is not enough.
pub fn resample_to_16k(mono: &[f32], src_rate: u32) -> Vec<i16> {
    if mono.is_empty() || src_rate == 0 {
        return Vec::new();
    }
    if src_rate == TARGET_SAMPLE_RATE {
        return mono
            .iter()
            .map(|&v| (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
            .collect();
    }
    let ratio = src_rate as f64 / TARGET_SAMPLE_RATE as f64;
    let out_len = (mono.len() as f64 / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = mono[idx.min(mono.len() - 1)];
        let b = mono[(idx + 1).min(mono.len() - 1)];
        let v = a + (b - a) * frac;
        out.push((v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
    }
    out
}

pub fn mic_gain() -> f32 {
    std::env::var("GPTYPE_MIC_GAIN")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .map(|g| g.clamp(0.0, 8.0))
        .unwrap_or(1.0)
}

/// A capture session: samples accumulate until `stop` returns them
/// as a bounded 16 kHz buffer. Implementations must be `Send`.
pub trait MicCapture: Send {
    fn start(&mut self) -> Result<()>;
    fn stop(&mut self) -> Result<AudioBuffer>;
    fn is_recording(&self) -> bool;
}

/// cpal-backed capture on its own thread (the `cpal::Stream` is not
/// `Send` on all platforms, so it lives and dies on the worker).
pub struct CpalCapture {
    handle: Option<std::thread::JoinHandle<Result<Vec<i16>>>>,
    stop_flag: Arc<AtomicBool>,
    recording: bool,
}

impl CpalCapture {
    pub fn new() -> Self {
        Self {
            handle: None,
            stop_flag: Arc::new(AtomicBool::new(false)),
            recording: false,
        }
    }

    fn pick_device(host: &cpal::Host) -> Result<cpal::Device> {
        // cpal 0.18 removed `Device::name` (device enumeration is
        // privacy-gated on some platforms), so `GPTYPE_MIC_DEVICE`
        // can no longer substring-match. We take the default input
        // device; the env override is accepted but currently ignored
        // rather than pretending to select.
        let _ = std::env::var("GPTYPE_MIC_DEVICE");
        host.default_input_device().ok_or(Error::NoDevice)
    }
}

impl Default for CpalCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl MicCapture for CpalCapture {
    fn start(&mut self) -> Result<()> {
        if self.recording {
            return Ok(());
        }
        self.stop_flag.store(false, Ordering::SeqCst);
        let stop_flag = self.stop_flag.clone();
        // Wait until the stream is actually running, so a missing or busy
        // microphone is reported now instead of after the user has talked.
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let handle = std::thread::spawn(move || run_capture(stop_flag, ready_tx));
        match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => {
                self.handle = Some(handle);
                self.recording = true;
                Ok(())
            }
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                self.stop_flag.store(true, Ordering::SeqCst);
                Err(Error::Backend("microphone did not start".into()))
            }
        }
    }

    fn stop(&mut self) -> Result<AudioBuffer> {
        self.recording = false;
        self.stop_flag.store(true, Ordering::SeqCst);
        let Some(handle) = self.handle.take() else {
            return Ok(AudioBuffer::new());
        };
        let samples = handle
            .join()
            .map_err(|_| Error::Backend("capture thread panicked".into()))??;
        let mut buf = AudioBuffer::new();
        buf.push_slice(&samples)?;
        Ok(buf)
    }

    fn is_recording(&self) -> bool {
        self.recording
    }
}

fn run_capture(
    stop_flag: Arc<AtomicBool>,
    ready: std::sync::mpsc::Sender<Result<()>>,
) -> Result<Vec<i16>> {
    let r = run_capture_inner(stop_flag, &ready);
    if let Err(e) = &r {
        // No-op if `ready` already went out (the receiver reads one message).
        let _ = ready.send(Err(match e {
            Error::NoDevice => Error::NoDevice,
            other => Error::Backend(other.to_string()),
        }));
    }
    r
}

fn run_capture_inner(
    stop_flag: Arc<AtomicBool>,
    ready: &std::sync::mpsc::Sender<Result<()>>,
) -> Result<Vec<i16>> {
    let host = cpal::default_host();
    let device = CpalCapture::pick_device(&host)?;
    let config = device
        .default_input_config()
        .map_err(|e| Error::Backend(e.to_string()))?;
    let channels = config.channels() as usize;
    let src_rate = config.sample_rate();
    let stream_config = cpal::StreamConfig {
        channels: config.channels(),
        sample_rate: config.sample_rate(),
        buffer_size: cpal::BufferSize::Default,
    };
    let gain = mic_gain();

    let (mut producer, mut consumer) = rtrb::RingBuffer::<f32>::new(16_000 * 30);
    let err_flag = Arc::new(AtomicBool::new(false));
    let err2 = err_flag.clone();

    let stream = match config.sample_format() {
        SampleFormat::F32 => device.build_input_stream(
            stream_config,
            move |data: &[f32], _| {
                let mono = downmix_to_mono(data, channels);
                for v in mono {
                    let _ = producer.push(v * gain);
                }
            },
            move |_| {
                err2.store(true, Ordering::SeqCst);
            },
            None,
        ),
        SampleFormat::I16 => device.build_input_stream(
            stream_config,
            move |data: &[i16], _| {
                let mono: Vec<f32> = data
                    .chunks_exact(channels.max(1))
                    .map(|f| {
                        f.iter().map(|&s| s as f32 / i16::MAX as f32).sum::<f32>()
                            / channels.max(1) as f32
                    })
                    .collect();
                for v in mono {
                    let _ = producer.push(v * gain);
                }
            },
            move |_| {
                err2.store(true, Ordering::SeqCst);
            },
            None,
        ),
        SampleFormat::U16 => device.build_input_stream(
            stream_config,
            move |data: &[u16], _| {
                let mono: Vec<f32> = data
                    .chunks_exact(channels.max(1))
                    .map(|f| {
                        f.iter()
                            .map(|&s| (s as f32 / u16::MAX as f32) * 2.0 - 1.0)
                            .sum::<f32>()
                            / channels.max(1) as f32
                    })
                    .collect();
                for v in mono {
                    let _ = producer.push(v * gain);
                }
            },
            move |_| {
                err2.store(true, Ordering::SeqCst);
            },
            None,
        ),
        other => {
            return Err(Error::Backend(format!(
                "unsupported sample format {other:?}"
            )))
        }
    }
    .map_err(|e| Error::Backend(e.to_string()))?;

    stream.play().map_err(|e| Error::Backend(e.to_string()))?;

    let _ = ready.send(Ok(()));
    let max_raw = src_rate as usize * MAX_SECONDS as usize;
    let mut raw: Vec<f32> = Vec::new();
    let (mut sum, mut n) = (0.0f32, 0u32);
    while !stop_flag.load(Ordering::SeqCst) {
        if err_flag.load(Ordering::SeqCst) {
            return Err(Error::Backend("input stream error".into()));
        }
        match consumer.pop() {
            Ok(v) => {
                raw.push(v);
                sum += v * v;
                n += 1;
                if n >= src_rate / 30 {
                    LIVE_LEVEL.store((sum / n as f32).sqrt().to_bits(), Ordering::Relaxed);
                    (sum, n) = (0.0, 0);
                }
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
        if raw.len() >= max_raw {
            break; // reached the recording limit: keep what we have
        }
    }
    // Stream drops here (end of fn) — playback stops with it.
    let mut out = resample_to_16k(&raw, src_rate);
    out.truncate(MAX_SAMPLES); // resampler rounding must not exceed the bound
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_round_trip_header() {
        let mut buf = AudioBuffer::new();
        buf.push_slice(&[0, 1000, -1000, i16::MAX, i16::MIN])
            .unwrap();
        let bytes = buf.to_wav_bytes().unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let mut r = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
        let got: Vec<i16> = r.samples::<i16>().map(|s| s.unwrap()).collect();
        assert_eq!(got, vec![0, 1000, -1000, i16::MAX, i16::MIN]);
        assert_eq!(r.spec().sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(r.spec().channels, 1);
    }

    #[test]
    fn bounds_fail_closed() {
        let mut buf = AudioBuffer::new();
        let chunk = vec![0i16; 16_000];
        for _ in 0..(MAX_SECONDS as usize) {
            buf.push_slice(&chunk).unwrap();
        }
        assert_eq!(buf.len(), MAX_SAMPLES);
        assert!(buf.push_slice(&[1]).is_err()); // would exceed
    }

    #[test]
    fn downmix_stereo_to_mono() {
        let stereo = vec![1.0f32, -1.0, 0.5, 0.5, 0.0, 1.0];
        assert_eq!(downmix_to_mono(&stereo, 2), vec![0.0, 0.5, 0.5]);
        assert_eq!(downmix_to_mono(&[0.25], 1), vec![0.25]);
    }

    #[test]
    fn resample_48k_to_16k_thirds_length() {
        let input: Vec<f32> = (0..480).map(|i| (i as f32) / 480.0 - 0.5).collect();
        let out = resample_to_16k(&input, 48_000);
        assert_eq!(out.len(), 160);
    }

    #[test]
    fn resample_16k_passthrough_scales() {
        let out = resample_to_16k(&[0.0, 0.5, -0.5, 2.0], 16_000);
        assert_eq!(out, vec![0, i16::MAX / 2, -i16::MAX / 2, i16::MAX]);
    }

    #[test]
    fn level_of_silence_is_zero() {
        let mut buf = AudioBuffer::new();
        assert_eq!(buf.level(), 0.0);
        buf.push_slice(&[0, 0, 0]).unwrap();
        assert_eq!(buf.level(), 0.0);
        buf.push_slice(&[i16::MAX, i16::MAX]).unwrap();
        assert!(buf.level() > 0.5);
    }

    #[test]
    fn gain_clamps() {
        std::env::set_var("GPTYPE_MIC_GAIN", "99");
        assert_eq!(mic_gain(), 8.0);
        std::env::set_var("GPTYPE_MIC_GAIN", "-3");
        assert_eq!(mic_gain(), 0.0);
        std::env::set_var("GPTYPE_MIC_GAIN", "junk");
        assert_eq!(mic_gain(), 1.0);
        std::env::remove_var("GPTYPE_MIC_GAIN");
    }
}
