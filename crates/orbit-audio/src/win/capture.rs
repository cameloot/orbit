use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use orbit_core::EncodedAudioPacket;
use orbit_gpu::qpc_100ns;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::BLOB;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, Interface, implement};

use super::common::{AudioThread, float_stereo_48k};
use super::sessions::{
    audio_session_pids, communication_on_device, is_default_render, process_loopback_supported, process_table,
    render_device,
};
use crate::codec::ContentEncoder;
use crate::mixer::{SourceFifo, TICKS_PER_SEC, frames_to_ticks, soft_clip};
use crate::{AudioCaptureConfig, AudioError, AudioStats, is_communication_app};

/// Mixer runs this far behind real time so every source has delivered.
const SLACK_TICKS: i64 = 200_000; // 20 ms
const RESCAN_EVERY: Duration = Duration::from_secs(1);

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion {
    tx: std::sync::Mutex<Option<SyncSender<()>>>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        _op: windows::core::Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        if let Some(tx) = self.tx.lock().ok().and_then(|mut g| g.take()) {
            let _ = tx.send(());
        }
        Ok(())
    }
}

struct Source {
    /// 0 for the default output device (system audio).
    pid: u32,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    fifo: SourceFifo,
    delivered: bool,
    gain: f32,
    /// Device format when Windows couldn't convert to 48 kHz stereo itself.
    conv: Option<Converter>,
}

/// Interleaved float at any rate and channel count to 48 kHz stereo
/// (first two channels, linear interpolation).
struct Converter {
    channels: usize,
    step: f64,
    pos: f64,
    prev: [f32; 2],
    out: Vec<f32>,
}

impl Converter {
    fn run(&mut self, input: &[f32]) -> &[f32] {
        self.out.clear();
        let frames = input.len() / self.channels;
        let at = |i: usize| -> [f32; 2] {
            let f = &input[i * self.channels..];
            [f[0], if self.channels > 1 { f[1] } else { f[0] }]
        };
        // `pos` runs from -1 (the previous packet's last frame) onward.
        while self.pos < frames as f64 - 1.0 {
            let i = self.pos.floor();
            let t = (self.pos - i) as f32;
            let a = if i < 0.0 { self.prev } else { at(i as usize) };
            let b = at((i + 1.0) as usize);
            self.out.push(a[0] + (b[0] - a[0]) * t);
            self.out.push(a[1] + (b[1] - a[1]) * t);
            self.pos += self.step;
        }
        if frames > 0 {
            self.prev = at(frames - 1);
            self.pos -= frames as f64;
        }
        &self.out
    }
}

/// Plays the last `frames` of silence through the converter's timeline.
fn silent_frames(conv: &Option<Converter>, frames: usize) -> usize {
    conv.as_ref().map_or(frames, |c| (frames as f64 / c.step) as usize)
}

/// Loopback of the default output device: everything it plays.
fn activate_system(id: Option<&str>) -> Result<Source, AudioError> {
    use windows::Win32::System::Com::CLSCTX_ALL;
    // SAFETY: COM calls on interfaces we own; the mix format is freed with
    // CoTaskMemFree after reading it.
    unsafe {
        let device = render_device(id)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        let fmt = float_stereo_48k();
        let mut conv = None;
        let converted = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            200_000,
            0,
            &fmt.Format,
            None,
        );
        let client = if converted.is_ok() {
            client
        } else {
            // Older drivers: take the device's own format and convert here.
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            let (channels, rate, bits, tag) =
                ((*mix).nChannels as usize, (*mix).nSamplesPerSec, (*mix).wBitsPerSample, (*mix).wFormatTag);
            let float = tag == windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT as u16
                || (tag == windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE as u16 && {
                    std::ptr::addr_of!((*(mix as *const WAVEFORMATEXTENSIBLE)).SubFormat).read_unaligned()
                }
                    == windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
            let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200_000, 0, mix, None);
            windows::Win32::System::Com::CoTaskMemFree(Some(mix as *const _));
            r?;
            if !float || bits != 32 || channels == 0 || rate == 0 {
                return Err(AudioError::Device);
            }
            conv = Some(Converter {
                channels,
                step: f64::from(rate) / 48_000.0,
                pos: 0.0,
                prev: [0.0; 2],
                out: Vec::new(),
            });
            client
        };
        let event = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(event)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok(Source { pid: 0, client, capture, event, fifo: SourceFifo::default(), delivered: false, gain: 1.0, conv })
    }
}

/// Mutes Orbit's own playback while it captures system audio, or the
/// other screens' sound would be sent back to everyone.
pub(crate) static SUPPRESS_PLAYBACK: AtomicBool = AtomicBool::new(false);

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: stopping a started client and closing our own event handle.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

/// Whether process loopback actually activates here (Windows 10 2004+ has
/// it undocumented). Runs on its own thread.
pub(crate) fn probe_process_loopback() -> bool {
    let _t = AudioThread::enter();
    activate(std::process::id()).is_ok()
}

/// Activates a process-loopback client for `pid` and its whole process tree.
fn activate(pid: u32) -> Result<Source, AudioError> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // The PROPVARIANT only borrows `params`; ManuallyDrop prevents
    // PropVariantClear from trying to free our stack memory.
    let pv = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: &params as *const _ as *mut u8,
                    },
                },
            }),
        },
    });
    let (tx, rx) = sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Completion { tx: std::sync::Mutex::new(Some(tx)) }.into();
    // SAFETY: `params`/`pv` outlive the synchronous wait below; all other
    // calls are on interfaces we own.
    unsafe {
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*pv),
            &handler,
        )?;
        rx.recv_timeout(Duration::from_secs(5)).map_err(|_| AudioError::Device)?;
        let mut hr = HRESULT(0);
        let mut unk = None;
        op.GetActivateResult(&mut hr, &mut unk)?;
        hr.ok()?;
        let client: IAudioClient = unk.ok_or(AudioError::Device)?.cast()?;
        let fmt = float_stereo_48k();
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            200_000,
            0,
            &fmt.Format,
            None,
        )?;
        let event = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(event)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok(Source { pid, client, capture, event, fifo: SourceFifo::default(), delivered: false, gain: 1.0, conv: None })
    }
}

pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Number of application process trees captured at start.
    pub sources: usize,
}

impl AudioCapture {
    pub fn start(
        cfg: AudioCaptureConfig,
        mut sink: Box<dyn FnMut(EncodedAudioPacket) + Send>,
        on_stats: Arc<dyn Fn(AudioStats) + Send + Sync>,
    ) -> Result<Self, AudioError> {
        let system = cfg.system;
        let device = cfg.device.clone();
        if !system && !process_loopback_supported() {
            return Err(AudioError::Unsupported);
        }
        let apps: Vec<String> = cfg.apps.iter().filter(|a| !is_communication_app(a)).cloned().collect();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let (ready_tx, ready_rx) = sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("orbit-audio-capture".into())
            .spawn(move || {
                let _t = AudioThread::enter();
                let mut sources: Vec<Source> = Vec::new();
                let mut blocked = false;
                if system {
                    let talk = communication_on_device(device.as_deref());
                    blocked = talk.is_some();
                    if let Some(app) = talk {
                        tracing::info!(app, "system audio held back for a communication app");
                    }
                    match activate_system(device.as_deref()) {
                        Ok(s) => sources.push(s),
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    }
                    SUPPRESS_PLAYBACK.store(is_default_render(device.as_deref()), Ordering::Relaxed);
                }
                // Orbit itself (room audio, notification sounds) is never a source.
                let me = std::process::id();
                // Discovery and activation occur on the capture thread after
                // readiness, never blocking the room on an empty selection.
                let automatic = cfg.automatic_apps;
                let mut failed = std::collections::HashMap::<u32, Instant>::new();
                let mut encoder = match ContentEncoder::new(cfg.bitrate_kbps) {
                    Ok(e) => e,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(sources.len()));
                tracing::info!(sources = sources.len(), system, "audio capture running");

                let frame = ContentEncoder::samples_per_frame();
                let frame_ticks = frames_to_ticks(frame as i64);
                let base = cfg.clock_base_100ns;
                let mut next_start = qpc_100ns() - base - SLACK_TICKS;
                let mut mix = vec![0f32; frame * 2];
                let mut seq = 0u32;
                let mut last_scan = Instant::now() - RESCAN_EVERY;
                let (mut bytes, mut peak, mut stats_at) = (0u64, 0f32, Instant::now());

                while !stop2.load(Ordering::Relaxed) {
                    // Wait for any source (or time out to keep the mixer ticking).
                    let events: Vec<HANDLE> = sources.iter().map(|s| s.event).collect();
                    // SAFETY: handles are owned by live `Source`s.
                    unsafe {
                        if events.is_empty() {
                            std::thread::sleep(Duration::from_millis(5));
                        } else {
                            let r = WaitForMultipleObjects(&events, false, 5);
                            let _ = r == WAIT_TIMEOUT;
                        }
                    }
                    let now_ticks = qpc_100ns() - base;
                    let mut dead = Vec::new();
                    for (i, s) in sources.iter_mut().enumerate() {
                        if drain(s, base, now_ticks).is_err() {
                            dead.push(i);
                        }
                    }
                    for i in dead.into_iter().rev() {
                        let s = sources.remove(i);
                        tracing::info!(pid = s.pid, "audio source ended");
                    }

                    // Apps started after the room was created are picked up here.
                    if system && last_scan.elapsed() >= RESCAN_EVERY {
                        last_scan = Instant::now();
                        let talk = communication_on_device(device.as_deref());
                        if talk.is_some() != blocked {
                            match &talk {
                                Some(app) => tracing::info!(app, "system audio held back for a communication app"),
                                None => tracing::info!("system audio released"),
                            }
                            blocked = talk.is_some();
                        }
                        SUPPRESS_PLAYBACK.store(is_default_render(device.as_deref()), Ordering::Relaxed);
                        // The default device changed (or vanished): follow it.
                        if sources.is_empty()
                            && let Ok(s) = activate_system(device.as_deref())
                        {
                            tracing::info!("system audio source reopened");
                            sources.push(s);
                        }
                    } else if last_scan.elapsed() >= RESCAN_EVERY {
                        last_scan = Instant::now();
                        let table = process_table();
                        let sessions = if automatic { audio_session_pids().unwrap_or_default() } else { Vec::new() };
                        let roots = crate::routing::capture_roots(
                            &table,
                            &sessions,
                            if automatic { None } else { Some(apps.as_slice()) },
                            &cfg.excluded_apps,
                            me,
                        );
                        // Remove stale or newly blocked trees before mixing.
                        sources.retain(|s| roots.contains(&s.pid));
                        failed.retain(|pid, at| roots.contains(pid) && at.elapsed() < Duration::from_secs(10));
                        // At most one activation per scan, and avoid hammering
                        // a broken driver or repeatedly failing process.
                        if let Some(pid) = roots
                            .into_iter()
                            .find(|pid| !failed.contains_key(pid) && !sources.iter().any(|s| s.pid == *pid))
                        {
                            match activate(pid) {
                                Ok(mut s) => {
                                    if let Some((name, _)) = table.get(&pid) {
                                        s.gain = f32::from(
                                            cfg.app_gains
                                                .get(&name.to_ascii_lowercase())
                                                .copied()
                                                .unwrap_or(100)
                                                .min(100),
                                        ) / 100.0;
                                    }
                                    tracing::info!(pid, "audio source added");
                                    sources.push(s);
                                }
                                Err(e) => {
                                    tracing::debug!(pid, error = %e, "audio source unavailable");
                                    failed.insert(pid, Instant::now());
                                }
                            }
                        }
                    }

                    // Cut frames on the shared timeline (silence when idle).
                    let now = qpc_100ns() - base;
                    // After suspension or a stalled audio thread, do not emit
                    // seconds of obsolete audio in a tight catch-up loop.
                    if now - next_start > TICKS_PER_SEC {
                        let fresh = now - SLACK_TICKS - frame_ticks;
                        let skipped = (fresh - next_start).max(0) / frame_ticks;
                        seq = seq.wrapping_add(skipped as u32);
                        next_start = fresh;
                    }
                    while now >= next_start + frame_ticks + SLACK_TICKS {
                        mix.iter_mut().for_each(|s| *s = 0.0);
                        for s in sources.iter_mut() {
                            s.delivered |= s.fifo.mix_into(next_start, &mut mix, s.gain);
                        }
                        // A conversation on the same device must never go out.
                        if blocked {
                            mix.iter_mut().for_each(|s| *s = 0.0);
                        }
                        peak = peak.max(soft_clip(&mut mix));
                        match encoder.encode(&mix) {
                            Ok(packet) => {
                                bytes += packet.len() as u64;
                                sink(EncodedAudioPacket {
                                    epoch: cfg.epoch,
                                    seq,
                                    pts_us: next_start / 10,
                                    data: Bytes::copy_from_slice(packet),
                                });
                                seq = seq.wrapping_add(1);
                            }
                            Err(e) => tracing::warn!(error = %e, "opus encode failed"),
                        }
                        next_start += frame_ticks;
                    }

                    let el = stats_at.elapsed();
                    if el >= Duration::from_secs(1) {
                        on_stats(AudioStats {
                            active_sources: sources.iter().filter(|s| s.delivered).count() as u32,
                            bitrate_kbps: (bytes as f32 * 8.0 / 1000.0 / el.as_secs_f32()) as u32,
                            peak,
                            blocked,
                        });
                        sources.iter_mut().for_each(|s| s.delivered = false);
                        (bytes, peak, stats_at) = (0, 0.0, Instant::now());
                    }
                }
            })
            .map_err(|e| AudioError::Api(e.to_string()))?;
        let sources = ready_rx.recv().map_err(|_| AudioError::Device)??;
        Ok(Self { stop, thread: Some(thread), sources })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
            SUPPRESS_PLAYBACK.store(false, Ordering::Relaxed);
        }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn drain(s: &mut Source, base: i64, now_ticks: i64) -> windows::core::Result<()> {
    // SAFETY: GetBuffer returns a pointer valid for `frames * 8` bytes until
    // ReleaseBuffer, which we call before the next GetBuffer.
    unsafe {
        loop {
            if s.capture.GetNextPacketSize()? == 0 {
                return Ok(());
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            let mut qpc = 0u64;
            s.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
            let n = frames as usize;
            let ticks = if qpc > 0 { qpc as i64 - base } else { now_ticks - frames_to_ticks(n as i64) };
            let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null();
            if silent {
                let out = silent_frames(&s.conv, n);
                s.fifo.push(ticks, None, out);
            } else if let Some(c) = s.conv.as_mut() {
                let pcm = std::slice::from_raw_parts(data as *const f32, n * c.channels);
                let out = c.run(pcm);
                s.fifo.push(ticks, Some(out), out.len() / 2);
            } else {
                let pcm = std::slice::from_raw_parts(data as *const f32, n * 2);
                s.fifo.push(ticks, Some(pcm), n);
            }
            s.capture.ReleaseBuffer(frames)?;
        }
    }
}
