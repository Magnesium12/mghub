//! Linux media-stream coordinator.
//!
//! `MediaHub` bridges core streaming APIs with platform audio:
//! * outgoing audio capture is armed after the user explicitly starts a cast,
//!   and only begins reading a PulseAudio monitor source once the peer accepts
//!   the stream (consent is therefore enforced by the sender adapter);
//! * decoded incoming audio is handed to the CPAL playback adapter;
//! * source discovery runs off the GTK thread and caches the last list.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_channel::Sender;
use mghub_core::state::{NodeState, StreamStatus};
use mghub_core::streaming::MediaListener;
use mghub_core::Node;

use crate::audio::{self, AudioPlayback, CaptureConfig, MonitorSource};
use crate::ui::UiMessage;

struct ArmedCapture {
    source: String,
    channels: u8,
}

struct ActiveCapture {
    stop: Arc<AtomicBool>,
}

/// Owns Linux capture/playback sessions and cached monitor sources.
pub struct MediaHub {
    node: Arc<Node>,
    ui_tx: Sender<UiMessage>,
    sources: Mutex<Vec<MonitorSource>>,
    sources_generation: AtomicU64,
    refreshing: AtomicBool,
    /// Serializes capture reconciliation so concurrent state updates and arm
    /// calls cannot start two capture threads for the same stream.
    sync_lock: Mutex<()>,
    armed: Mutex<HashMap<String, ArmedCapture>>,
    captures: Mutex<HashMap<String, ActiveCapture>>,
    playback: AudioPlayback,
}

impl MediaHub {
    pub fn new(node: Arc<Node>, ui_tx: Sender<UiMessage>) -> Arc<Self> {
        let hub = Arc::new(Self {
            node,
            ui_tx,
            sources: Mutex::new(Vec::new()),
            sources_generation: AtomicU64::new(0),
            refreshing: AtomicBool::new(false),
            sync_lock: Mutex::new(()),
            armed: Mutex::new(HashMap::new()),
            captures: Mutex::new(HashMap::new()),
            playback: AudioPlayback::new(),
        });
        hub.refresh_sources();
        hub
    }

    /// Start an off-thread refresh of available PulseAudio monitor sources.
    pub fn refresh_sources(self: &Arc<Self>) {
        if self.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        let hub = self.clone();
        if std::thread::Builder::new()
            .name("mghub-pulse-sources".into())
            .spawn(move || {
                let list = audio::list_monitor_sources();
                *hub.sources.lock().unwrap_or_else(|e| e.into_inner()) = list;
                hub.sources_generation.fetch_add(1, Ordering::AcqRel);
                hub.refreshing.store(false, Ordering::Release);
            })
            .is_err()
        {
            // Allow a later click to retry if the OS could not spawn a thread,
            // and advance the generation so any refresh poll stops waiting.
            self.sources_generation.fetch_add(1, Ordering::AcqRel);
            self.refreshing.store(false, Ordering::Release);
        }
    }

    pub fn sources(&self) -> Vec<MonitorSource> {
        self.sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn sources_generation(&self) -> u64 {
        self.sources_generation.load(Ordering::Acquire)
    }

    /// Remember that an accepted outgoing audio stream should capture `source`.
    pub fn arm_audio_capture(&self, stream_id: &str, source: &str, channels: u8) {
        let _guard = self.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.armed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                stream_id.to_string(),
                ArmedCapture {
                    source: source.to_string(),
                    channels,
                },
            );
        // The peer may have accepted the stream before the adapter armed its
        // capture (the arm call runs after start_stream returns). Reconcile
        // immediately so an already-Active stream still starts recording.
        let state = self.node.state();
        self.sync_state_locked(&state);
    }

    /// Synchronize capture/playback sessions with the latest core state.
    pub fn sync_state(&self, state: &NodeState) {
        let _guard = self.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.sync_state_locked(state);
    }

    /// Lock order: `sync_lock` -> `armed` -> `captures`.
    fn sync_state_locked(&self, state: &NodeState) {
        let live: HashMap<&str, &mghub_core::state::StreamView> = state
            .streams
            .iter()
            .filter(|stream| {
                matches!(stream.status, StreamStatus::Pending | StreamStatus::Active)
            })
            .map(|stream| (stream.id.as_str(), stream))
            .collect();

        let to_start: Vec<(String, ArmedCapture)> = {
            let mut armed = self.armed.lock().unwrap_or_else(|e| e.into_inner());
            let stale: Vec<String> = armed
                .keys()
                .filter(|id| !live.contains_key(id.as_str()))
                .cloned()
                .collect();
            for id in stale {
                armed.remove(&id);
            }

            let mut captures = self.captures.lock().unwrap_or_else(|e| e.into_inner());
            let finished: Vec<String> = captures
                .keys()
                .filter(|id| !live.contains_key(id.as_str()))
                .cloned()
                .collect();
            for id in finished {
                if let Some(capture) = captures.remove(&id) {
                    capture.stop.store(true, Ordering::Relaxed);
                }
            }

            armed
                .iter()
                .filter_map(|(id, config)| {
                    let stream = live.get(id.as_str())?;
                    if stream.status == StreamStatus::Active && !captures.contains_key(id) {
                        Some((
                            id.clone(),
                            ArmedCapture {
                                source: config.source.clone(),
                                channels: config.channels,
                            },
                        ))
                    } else {
                        None
                    }
                })
                .collect()
        };

        for (stream_id, config) in to_start {
            let stop = Arc::new(AtomicBool::new(false));
            let tx = self.ui_tx.clone();
            let capture_config = CaptureConfig {
                stream_id: stream_id.clone(),
                source: config.source,
                channels: config.channels,
                stop: stop.clone(),
            };
            match audio::spawn_capture(
                self.node.clone(),
                capture_config,
                move |message| {
                    let _ = tx.try_send(UiMessage::Error(message));
                },
            ) {
                Ok(_handle) => {
                    self.captures
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(stream_id, ActiveCapture { stop });
                }
                Err(error) => {
                    let _ = self
                        .ui_tx
                        .try_send(UiMessage::Error(format!(
                            "Audio capture could not start: {error}"
                        )));
                    self.armed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&stream_id);
                    self.node.stop_stream(&stream_id);
                }
            }
        }

        let live_ids: Vec<String> = live.keys().map(|id| (*id).to_string()).collect();
        self.playback.retain_streams(&live_ids);
    }

    /// Stop all capture and playback threads (application shutdown).
    pub fn shutdown(&self) {
        let _guard = self.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.armed.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let mut captures = self.captures.lock().unwrap_or_else(|e| e.into_inner());
        for (_, capture) in captures.drain() {
            capture.stop.store(true, Ordering::Relaxed);
        }
        self.playback.stop_all();
    }
}

impl MediaListener for MediaHub {
    fn on_audio_frame(&self, stream_id: &str, pcm: Vec<u8>, sample_rate: u32, channels: u8) {
        self.playback.play(stream_id, pcm, sample_rate, channels);
    }

    fn on_video_frame(&self, _stream_id: &str, _jpeg: Vec<u8>, _width: u32, _height: u32) {
        // Linux M5 does not render screen streams; keep the receive path live.
    }
}
