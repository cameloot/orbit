//! Hands received media to per-screen consumers (decode and audio threads).
//!
//! Bounded channels only: when a consumer falls behind, the frame is refused
//! here and the caller asks for a keyframe instead of building up latency.

use std::collections::HashMap;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};

use orbit_core::{EncodedAudioPacket, EncodedVideoFrame};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    /// The consumer is behind: the frame was dropped.
    Full,
    /// Nobody consumes this screen.
    Unrouted,
}

struct Route {
    video: SyncSender<EncodedVideoFrame>,
    audio: Option<SyncSender<EncodedAudioPacket>>,
}

#[derive(Default)]
pub struct MediaRouter {
    routes: Mutex<HashMap<u32, Route>>,
}

impl MediaRouter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u32, Route>> {
        self.routes.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Routes `stream`'s video (and optionally audio) to these consumers.
    pub fn attach(
        &self,
        stream: u32,
        video: SyncSender<EncodedVideoFrame>,
        audio: Option<SyncSender<EncodedAudioPacket>>,
    ) {
        self.lock().insert(stream, Route { video, audio });
    }

    /// Changes only the audio consumer of an attached screen.
    pub fn set_audio(&self, stream: u32, audio: Option<SyncSender<EncodedAudioPacket>>) {
        if let Some(r) = self.lock().get_mut(&stream) {
            r.audio = audio;
        }
    }

    pub fn detach(&self, stream: u32) {
        self.lock().remove(&stream);
    }

    pub fn video(&self, stream: u32, frame: EncodedVideoFrame) -> Delivery {
        let routes = self.lock();
        let Some(r) = routes.get(&stream) else { return Delivery::Unrouted };
        match r.video.try_send(frame) {
            Ok(()) => Delivery::Delivered,
            Err(TrySendError::Full(_)) => Delivery::Full,
            Err(TrySendError::Disconnected(_)) => Delivery::Unrouted,
        }
    }

    pub fn audio(&self, stream: u32, packet: EncodedAudioPacket) {
        if let Some(Some(a)) = self.lock().get(&stream).map(|r| r.audio.as_ref()) {
            let _ = a.try_send(packet);
        }
    }
}
