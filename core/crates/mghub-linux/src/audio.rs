//! Linux audio adapters: PulseAudio monitor capture and CPAL playback.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use libpulse_binding as pulse;
use libpulse_simple_binding as psimple;
use pulse::callbacks::ListResult;
use pulse::context::{Context, FlagSet, State as ContextState};
use pulse::mainloop::standard::{IterateResult, Mainloop};
use pulse::sample::{Format as PulseFormat, Spec};
use pulse::stream::Direction;

use mghub_core::streaming::{
    pcm_le_to_i16, AudioCodecParams, MediaListener, OPUS_SAMPLE_RATE,
};

use crate::config::adapters;

/// A selectable PulseAudio monitor source (sink output capture).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorSource {
    pub name: String,
    pub label: String,
}

/// Discover PulseAudio/PipeWire monitor sources. Blocks up to the configured
/// timeout; callers on the UI thread should invoke this off the main loop.
pub fn list_monitor_sources() -> Vec<MonitorSource> {
    let Some(mut mainloop) = Mainloop::new() else {
        return Vec::new();
    };
    let Some(mut context) = Context::new(&mainloop, "mghub") else {
        return Vec::new();
    };
    if context
        .connect(None, FlagSet::NOAUTOSPAWN, None)
        .is_err()
    {
        return Vec::new();
    }

    let started = Instant::now();
    loop {
        match context.get_state() {
            ContextState::Ready => break,
            ContextState::Failed | ContextState::Terminated => return Vec::new(),
            _ => {
                if started.elapsed() >= adapters::PULSE_DISCOVERY_TIMEOUT {
                    context.disconnect();
                    return Vec::new();
                }
                match mainloop.iterate(true) {
                    IterateResult::Success(_) => {}
                    _ => return Vec::new(),
                }
            }
        }
    }

    let sources: Rc<RefCell<Vec<MonitorSource>>> = Rc::new(RefCell::new(Vec::new()));
    let done = Rc::new(Cell::new(false));
    let collect = sources.clone();
    let finished = done.clone();
    let introspector = context.introspect();
    let _op = introspector.get_source_info_list(move |result| match result {
        ListResult::Item(info) => {
            if info.monitor_of_sink.is_none() {
                return;
            }
            let Some(name) = info.name.as_ref() else {
                return;
            };
            let description = info
                .description
                .as_ref()
                .map(|d| d.trim().to_string())
                .filter(|d| !d.is_empty());
            let label = match description {
                Some(desc) if desc != name.as_ref() => format!("{desc} ({name})"),
                _ => name.to_string(),
            };
            collect.borrow_mut().push(MonitorSource {
                name: name.to_string(),
                label,
            });
        }
        ListResult::End | ListResult::Error => finished.set(true),
    });

    while !done.get() {
        if started.elapsed() >= adapters::PULSE_DISCOVERY_TIMEOUT {
            break;
        }
        match mainloop.iterate(true) {
            IterateResult::Success(_) => {}
            _ => break,
        }
    }

    context.disconnect();
    let mut list = sources.borrow().clone();
    list.sort_by(|a, b| a.label.cmp(&b.label));
    list
}

/// Parameters for one outgoing monitor-capture session.
#[derive(Clone, Debug)]
pub struct CaptureConfig {
    pub stream_id: String,
    pub source: String,
    pub channels: u8,
    pub stop: Arc<AtomicBool>,
}

/// Start a blocking monitor capture loop on a dedicated thread. Frames are
/// queued into the core; the thread exits when `stop` is set or Pulse errors.
pub fn spawn_capture(
    node: Arc<mghub_core::Node>,
    config: CaptureConfig,
    on_error: impl FnOnce(String) + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let frame_bytes = AudioCodecParams::try_new(config.channels)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error.to_string()))?
        .frame_bytes();
    std::thread::Builder::new()
        .name(format!(
            "mghub-capture-{}",
            &config.stream_id[..config.stream_id.len().min(8)]
        ))
        .spawn(move || run_capture(node, config, frame_bytes, on_error))
}

fn run_capture(
    node: Arc<mghub_core::Node>,
    config: CaptureConfig,
    frame_bytes: usize,
    on_error: impl FnOnce(String),
) {
    let spec = Spec {
        format: PulseFormat::S16le,
        rate: OPUS_SAMPLE_RATE,
        channels: config.channels,
    };
    let attr = pulse::def::BufferAttr {
        maxlength: u32::MAX,
        tlength: u32::MAX,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: frame_bytes as u32,
    };
    let simple = match psimple::Simple::new(
        None,
        "mghub",
        Direction::Record,
        Some(&config.source),
        "Audio cast",
        &spec,
        None,
        Some(&attr),
    ) {
        Ok(simple) => simple,
        Err(error) => {
            let reason = error
                .to_string()
                .unwrap_or_else(|| "PulseAudio monitor capture failed".into());
            on_error(format!("Audio capture could not start: {reason}"));
            node.stop_stream(&config.stream_id);
            return;
        }
    };

    let mut buffer = vec![0u8; frame_bytes];
    while !config.stop.load(Ordering::Relaxed) {
        if let Err(error) = simple.read(&mut buffer) {
            if !config.stop.load(Ordering::Relaxed) {
                let reason = error
                    .to_string()
                    .unwrap_or_else(|| "PulseAudio read failed".into());
                on_error(format!("Audio capture stopped: {reason}"));
                node.stop_stream(&config.stream_id);
            }
            break;
        }
        if let Err(error) = node.send_media_frame(
            &config.stream_id,
            mghub_core::streaming::MediaFrame::Audio(buffer.clone()),
        ) {
            if matches!(error, mghub_core::Error::Closed) {
                break;
            }
        }
    }
}

/// Receives decoded audio from the core and plays it on the default output.
#[derive(Default)]
pub struct AudioPlayback {
    streams: Mutex<HashMap<String, PlaybackStream>>,
}

struct PlaybackStream {
    sender: mpsc::SyncSender<Vec<i16>>,
    _stream: cpal::Stream,
    input_rate: u32,
    input_channels: u8,
    output_rate: u32,
    output_channels: u16,
}

impl AudioPlayback {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn play(&self, stream_id: &str, pcm: Vec<u8>, sample_rate: u32, channels: u8) {
        if channels == 0 || sample_rate == 0 {
            return;
        }
        let samples = pcm_le_to_i16(&pcm);
        let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let needs_new = guard.get(stream_id).is_none_or(|existing| {
            existing.input_rate != sample_rate || existing.input_channels != channels
        });
        if needs_new {
            guard.remove(stream_id);
            match PlaybackStream::open(sample_rate, channels) {
                Ok(stream) => {
                    guard.insert(stream_id.to_string(), stream);
                }
                Err(error) => {
                    tracing::warn!("audio playback unavailable: {error}");
                    return;
                }
            }
        }
        let Some(stream) = guard.get(stream_id) else {
            return;
        };
        let converted = convert_pcm(
            &samples,
            channels,
            sample_rate,
            stream.output_channels,
            stream.output_rate,
        );
        if let Err(mpsc::TrySendError::Disconnected(_)) = stream.sender.try_send(converted) {
            guard.remove(stream_id);
        }
    }

    /// Stop playback streams that are no longer live in core state.
    pub fn retain_streams(&self, live: &[String]) {
        let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|id, _| live.iter().any(|live_id| live_id == id));
    }

    pub fn stop_all(&self) {
        self.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

impl MediaListener for AudioPlayback {
    fn on_audio_frame(&self, stream_id: &str, pcm: Vec<u8>, sample_rate: u32, channels: u8) {
        self.play(stream_id, pcm, sample_rate, channels);
    }

    fn on_video_frame(&self, _stream_id: &str, _jpeg: Vec<u8>, _width: u32, _height: u32) {
        // Screen rendering is not part of the Linux M5 scope; frames are
        // dropped rather than blocking the receive task.
    }
}

impl PlaybackStream {
    fn open(sample_rate: u32, channels: u8) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no output device".to_string())?;
        let (supported, output_channels, output_rate) =
            choose_output_config(&device, sample_rate, channels as u16)?;
        let format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let (sender, receiver) = mpsc::sync_channel(adapters::PLAYBACK_QUEUE_FRAMES);
        let stream = build_stream(&device, &config, format, receiver)
            .map_err(|e| format!("could not open output stream: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("could not start output stream: {e}"))?;
        Ok(Self {
            sender,
            _stream: stream,
            input_rate: sample_rate,
            input_channels: channels,
            output_rate,
            output_channels,
        })
    }
}

fn choose_output_config(
    device: &cpal::Device,
    sample_rate: u32,
    channels: u16,
) -> Result<(cpal::SupportedStreamConfig, u16, u32), String> {
    let mut fallback = None;
    if let Ok(configs) = device.supported_output_configs() {
        for range in configs {
            let rate_ok =
                range.min_sample_rate() <= sample_rate && sample_rate <= range.max_sample_rate();
            if range.channels() == channels && rate_ok {
                let supported = range.with_sample_rate(sample_rate);
                return Ok((supported, supported.channels(), sample_rate));
            }
            if rate_ok && fallback.is_none() {
                fallback = Some(range.with_sample_rate(sample_rate));
            }
        }
    }
    if let Some(supported) = fallback {
        return Ok((
            supported,
            supported.channels(),
            supported.sample_rate(),
        ));
    }
    let default = device
        .default_output_config()
        .map_err(|e| format!("no default output configuration: {e}"))?;
    Ok((default, default.channels(), default.sample_rate()))
}

fn build_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    receiver: mpsc::Receiver<Vec<i16>>,
) -> Result<cpal::Stream, String> {
    match format {
        SampleFormat::I16 => build_typed::<i16>(device, config, receiver),
        SampleFormat::U16 => build_typed::<u16>(device, config, receiver),
        SampleFormat::I32 => build_typed::<i32>(device, config, receiver),
        SampleFormat::U32 => build_typed::<u32>(device, config, receiver),
        SampleFormat::F32 => build_typed::<f32>(device, config, receiver),
        SampleFormat::F64 => build_typed::<f64>(device, config, receiver),
        SampleFormat::I64 => build_typed::<i64>(device, config, receiver),
        SampleFormat::U64 => build_typed::<u64>(device, config, receiver),
        SampleFormat::I8 => build_typed::<i8>(device, config, receiver),
        SampleFormat::U8 => build_typed::<u8>(device, config, receiver),
        other => Err(format!("unsupported output sample format: {other}")),
    }
}

fn build_typed<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    receiver: mpsc::Receiver<Vec<i16>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<i16> + 'static,
{
    let mut pending = Vec::<i16>::new();
    let mut position = 0usize;
    device.build_output_stream(
        config.clone(),
        move |output: &mut [T], _info| {
            for sample in output.iter_mut() {
                if position >= pending.len() {
                    match receiver.try_recv() {
                        Ok(chunk) => {
                            pending = chunk;
                            position = 0;
                        }
                        Err(_) => {
                            *sample = T::EQUILIBRIUM;
                            continue;
                        }
                    }
                }
                if position < pending.len() {
                    *sample = T::from_sample(pending[position]);
                    position += 1;
                } else {
                    *sample = T::EQUILIBRIUM;
                }
            }
        },
        |error| tracing::warn!("audio output stream error: {error}"),
        None,
    )
    .map_err(|e| e.to_string())
}

/// Convert PCM16 frames between channel layouts and sample rates using linear
/// interpolation. Same-rate/same-channel input is returned unchanged.
fn convert_pcm(
    input: &[i16],
    in_channels: u8,
    in_rate: u32,
    out_channels: u16,
    out_rate: u32,
) -> Vec<i16> {
    let in_ch = in_channels as usize;
    let out_ch = out_channels as usize;
    if in_ch == 0 || out_ch == 0 {
        return Vec::new();
    }
    if in_ch == out_ch && in_rate == out_rate {
        return input.to_vec();
    }
    let frames = input.len() / in_ch;
    if frames == 0 {
        return Vec::new();
    }
    let out_frames = if in_rate == out_rate {
        frames
    } else {
        ((frames as u64 * out_rate as u64) / in_rate as u64).max(1) as usize
    };
    let mut output = Vec::with_capacity(out_frames * out_ch);
    for frame_index in 0..out_frames {
        let source_pos = if out_frames <= 1 {
            0.0
        } else {
            frame_index as f64 * (in_rate as f64 / out_rate as f64)
        };
        let lower = source_pos.floor() as usize;
        let upper = (lower + 1).min(frames - 1);
        let frac = source_pos - lower as f64;
        for channel in 0..out_ch {
            let src_channel = if out_ch == 1 {
                // Mix down to mono when the output is mono.
                let sum: i32 = (0..in_ch)
                    .map(|c| input[lower * in_ch + c] as i32)
                    .sum();
                let sum_up: i32 = (0..in_ch)
                    .map(|c| input[upper * in_ch + c] as i32)
                    .sum();
                let a = sum as f64 / in_ch as f64;
                let b = sum_up as f64 / in_ch as f64;
                (a + (b - a) * frac).round().clamp(i16::MIN as f64, i16::MAX as f64) as i16
            } else {
                let c = channel.min(in_ch - 1);
                let a = input[lower * in_ch + c] as f64;
                let b = input[upper * in_ch + c] as f64;
                (a + (b - a) * frac).round().clamp(i16::MIN as f64, i16::MAX as f64) as i16
            };
            output.push(src_channel);
        }
    }
    output
}
