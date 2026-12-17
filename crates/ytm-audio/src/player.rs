//! The player thread: runs the [`Mixer`] ahead of the output device and
//! answers commands from the app.

use crate::mixer::Mixer;
use crate::{Event, Settings, TrackRequest};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Audio queued ahead of the device. Small enough that seeking and effect
/// changes feel immediate (pausing is instant anyway).
const AHEAD_SECONDS: f64 = 0.2;
/// Room in the ring between the player thread and the device: one second
/// at the highest rate devices use.
const RING_SAMPLES: usize = 192_000 * 2;
/// Downloaded bytes that must be ahead of the decoder to keep playing, and
/// to start again after waiting (about 3 and 10 seconds of audio).
const AHEAD_BYTES: u64 = 48 * 1024;
const RESUME_BYTES: u64 = 160 * 1024;
const BLOCK_FRAMES: usize = 512;
const POSITION_EVERY: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerState {
    Stopped,
    Playing,
    Paused,
}

enum Command {
    Load(TrackRequest, bool),
    Preload(TrackRequest),
    ClearNext,
    Play,
    Pause,
    Stop,
    Seek(f64),
    Settings(Settings),
    Quit,
}

struct Shared {
    /// Read side of the sample ring. Only the device callback takes it,
    /// except while there is no device, so the callback never waits.
    consumer: Mutex<rtrb::Consumer<f32>>,
    /// Samples taken out of the ring so far.
    popped: AtomicU64,
    /// Samples pushed before this count are stale (from before a seek or a
    /// new track) and get dropped instead of played.
    discard_until: AtomicU64,
    volume: AtomicU32,
    paused: AtomicBool,
    device_lost: AtomicBool,
    /// Output device chosen by the user; `None` follows the system default.
    preferred: Mutex<Option<String>>,
    device_changed: AtomicBool,
}

impl Shared {
    fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }
}

/// Handle to the audio thread. Dropping it stops playback.
pub struct Player {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Player {
    /// Starts the audio thread. Events arrive on the returned receiver.
    /// Without an output device the player still runs, in real time, silently.
    pub fn start(settings: Settings) -> (Self, Receiver<Event>) {
        let (commands, command_rx) = unbounded();
        let (event_tx, events) = unbounded();
        let (producer, consumer) = rtrb::RingBuffer::new(RING_SAMPLES);
        let shared = Arc::new(Shared {
            consumer: Mutex::new(consumer),
            popped: AtomicU64::new(0),
            discard_until: AtomicU64::new(0),
            volume: AtomicU32::new(1.0f32.to_bits()),
            paused: AtomicBool::new(true),
            device_lost: AtomicBool::new(false),
            preferred: Mutex::new(None),
            device_changed: AtomicBool::new(false),
        });
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || run(command_rx, event_tx, thread_shared, producer, settings))
            .expect("spawn audio thread");
        (Self { commands, shared, thread: Some(thread) }, events)
    }

    /// Plays a track now, replacing the current one. With `paused`, it is
    /// loaded and positioned but waits for [`play`](Self::play).
    pub fn load(&self, track: TrackRequest, paused: bool) {
        let _ = self.commands.send(Command::Load(track, paused));
    }
    /// Sets the track that follows the current one.
    pub fn preload(&self, track: TrackRequest) {
        let _ = self.commands.send(Command::Preload(track));
    }
    pub fn clear_next(&self) {
        let _ = self.commands.send(Command::ClearNext);
    }
    pub fn play(&self) {
        let _ = self.commands.send(Command::Play);
    }
    pub fn pause(&self) {
        let _ = self.commands.send(Command::Pause);
    }
    pub fn stop(&self) {
        let _ = self.commands.send(Command::Stop);
    }
    pub fn seek(&self, seconds: f64) {
        let _ = self.commands.send(Command::Seek(seconds));
    }
    pub fn set_settings(&self, settings: Settings) {
        let _ = self.commands.send(Command::Settings(settings));
    }
    /// Plays through the named output device, or the system default with `None`.
    /// A device that is not connected falls back to the default until it returns.
    pub fn set_device(&self, name: Option<String>) {
        *self.shared.preferred.lock().unwrap() = name;
        self.shared.device_changed.store(true, Ordering::Relaxed);
    }

    /// Names of the output devices that are connected now.
    pub fn output_devices() -> Vec<String> {
        let host = cpal::default_host();
        let mut names: Vec<String> = host.output_devices().map(|list| list.filter_map(|d| d.name().ok()).collect()).unwrap_or_default();
        names.dedup();
        names
    }

    /// Volume from 0 to 1 on a perceptual scale.
    pub fn set_volume(&self, volume: f32) {
        let v = volume.clamp(0.0, 1.0);
        self.shared.volume.store((v * v).to_bits(), Ordering::Relaxed);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Output {
    _stream: cpal::Stream,
    rate: u32,
    device: String,
}

/// The device to play through: the preferred one if it is connected, else the default.
fn wanted_device(shared: &Shared) -> Option<cpal::Device> {
    let host = cpal::default_host();
    let preferred = shared.preferred.lock().unwrap().clone();
    if let Some(name) = preferred {
        if let Some(device) = host.output_devices().ok().and_then(|mut list| list.find(|d| d.name().is_ok_and(|n| n == name))) {
            return Some(device);
        }
    }
    host.default_output_device()
}

fn open_output(shared: &Arc<Shared>) -> Result<Output, String> {
    let device = wanted_device(shared).ok_or("no output device")?;
    let name = device.name().unwrap_or_default();
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let rate = config.sample_rate().0;
    let channels = config.channels() as usize;
    let stream_config: cpal::StreamConfig = config.config();
    let err_shared = shared.clone();
    let on_error = move |_err: cpal::StreamError| err_shared.device_lost.store(true, Ordering::Relaxed);
    macro_rules! build {
        ($t:ty) => {{
            let s = shared.clone();
            let mut level = 0.0f32;
            device.build_output_stream(&stream_config, move |data: &mut [$t], _| fill(data, channels, &s, &mut level), on_error, None)
        }};
    }
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => build!(f32),
        cpal::SampleFormat::I16 => build!(i16),
        cpal::SampleFormat::U16 => build!(u16),
        cpal::SampleFormat::I32 => build!(i32),
        other => return Err(format!("unsupported sample format {other}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Output { _stream: stream, rate, device: name })
}

/// Device callback: copies queued audio out, applying volume with a short
/// ramp so pausing and volume changes never click. Never waits on a lock.
fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(data: &mut [T], channels: usize, shared: &Shared, level: &mut f32) {
    let target = if shared.paused.load(Ordering::Relaxed) { 0.0 } else { shared.volume() };
    let step = 1.0 / 480.0;
    let mut consumer = shared.consumer.try_lock().ok();
    let mut popped = shared.popped.load(Ordering::Acquire);
    if let Some(c) = consumer.as_mut() {
        let stale = shared.discard_until.load(Ordering::Acquire).saturating_sub(popped) as usize;
        let n = stale.min(c.slots());
        if n > 0 {
            if let Ok(chunk) = c.read_chunk(n) {
                chunk.commit_all();
            }
            popped += n as u64;
        }
    }
    for frame in data.chunks_mut(channels.max(1)) {
        if (*level - target).abs() <= step {
            *level = target;
        } else if *level < target {
            *level += step;
        } else {
            *level -= step;
        }
        let (l, r) = if *level == 0.0 && target == 0.0 {
            (0.0, 0.0)
        } else {
            match consumer.as_mut().filter(|c| c.slots() >= 2) {
                Some(c) => {
                    let (l, r) = (c.pop().unwrap_or(0.0), c.pop().unwrap_or(0.0));
                    popped += 2;
                    (l * *level, r * *level)
                }
                None => (0.0, 0.0),
            }
        };
        match frame.len() {
            1 => frame[0] = T::from_sample((l + r) * 0.5),
            _ => {
                frame[0] = T::from_sample(l);
                frame[1] = T::from_sample(r);
                for extra in &mut frame[2..] {
                    *extra = T::from_sample(0.0f32);
                }
            }
        }
    }
    if consumer.is_some() {
        shared.popped.store(popped, Ordering::Release);
    }
}

/// The player thread's side of the sample ring.
struct Ring {
    producer: rtrb::Producer<f32>,
    pushed: u64,
}

impl Ring {
    /// Samples waiting to be played (stale ones not counted).
    fn queued(&self, shared: &Shared) -> usize {
        let from = shared.popped.load(Ordering::Acquire).max(shared.discard_until.load(Ordering::Acquire));
        self.pushed.saturating_sub(from) as usize
    }

    fn push(&mut self, samples: &[f32]) {
        let n = samples.len().min(self.producer.slots()) & !1;
        if let Ok(chunk) = self.producer.write_chunk_uninit(n) {
            chunk.fill_from_iter(samples[..n].iter().copied());
            self.pushed += n as u64;
        }
    }

    /// Drops everything queued: the device skips it.
    fn clear(&self, shared: &Shared) {
        shared.discard_until.store(self.pushed, Ordering::Release);
    }
}

fn run(commands: Receiver<Command>, events: Sender<Event>, shared: Arc<Shared>, producer: rtrb::Producer<f32>, mut settings: Settings) {
    let mut ring = Ring { producer, pushed: 0 };
    let mut buffering = false;
    let mut last_report: Option<Result<String, String>> = None;
    let mut output = report(open_output(&shared), &events, &mut last_report);
    let mut rate = output.as_ref().map(|o| o.rate).unwrap_or(48000);
    let mut mixer = Mixer::new(rate, settings.clone());
    let mut state = PlayerState::Stopped;
    let mut block = vec![0.0f32; BLOCK_FRAMES * 2];
    let mut ahead = (AHEAD_SECONDS * rate as f64) as usize * 2;
    let mut last_position = Instant::now();
    let mut last_drain = Instant::now();
    let mut last_reopen = Instant::now();
    let mut last_device_check = Instant::now();
    // What the mixer is playing, kept to rebuild it when the device rate changes.
    let mut current: Option<TrackRequest> = None;
    let mut next: Option<TrackRequest> = None;

    let set_state = |state: &mut PlayerState, new: PlayerState, shared: &Shared| {
        if *state != new {
            *state = new;
            shared.paused.store(new != PlayerState::Playing, Ordering::Relaxed);
            let _ = events.send(Event::State(new));
        }
    };

    loop {
        let wait = if state == PlayerState::Playing { Duration::from_millis(4) } else { Duration::from_millis(50) };
        let first = match commands.recv_timeout(wait) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        for command in first.into_iter().chain(std::iter::from_fn(|| commands.try_recv().ok())) {
            match command {
                Command::Load(track, paused) => {
                    ring.clear(&shared);
                    current = Some(track.clone());
                    next = None;
                    mixer.load(track);
                    let new = if mixer.is_idle() {
                        PlayerState::Stopped
                    } else if paused {
                        PlayerState::Paused
                    } else {
                        PlayerState::Playing
                    };
                    if state == new {
                        // Tell the app anyway: it waits for this to stop showing that it loads.
                        let _ = events.send(Event::State(new));
                    }
                    set_state(&mut state, new, &shared);
                }
                Command::Preload(track) => {
                    next = Some(track.clone());
                    mixer.preload(track);
                }
                Command::ClearNext => {
                    next = None;
                    mixer.clear_next();
                }
                Command::Play if !mixer.is_idle() => set_state(&mut state, PlayerState::Playing, &shared),
                Command::Play => {}
                Command::Pause if state == PlayerState::Playing => set_state(&mut state, PlayerState::Paused, &shared),
                Command::Pause => {}
                Command::Stop => {
                    ring.clear(&shared);
                    current = None;
                    next = None;
                    mixer.stop();
                    set_state(&mut state, PlayerState::Stopped, &shared);
                }
                Command::Seek(seconds) => {
                    ring.clear(&shared);
                    mixer.seek(seconds);
                    last_position = Instant::now() - POSITION_EVERY;
                }
                Command::Settings(new) => {
                    // Effects apply to audio not yet queued, which is at most AHEAD_SECONDS.
                    settings = new.clone();
                    mixer.set_settings(new);
                }
                Command::Quit => return,
            }
        }

        if shared.device_lost.swap(false, Ordering::Relaxed) {
            output = None;
        }
        // Follow the system's default device, like other players do.
        let asked = shared.device_changed.swap(false, Ordering::Relaxed);
        if asked || (output.is_some() && last_device_check.elapsed() > Duration::from_secs(2)) {
            last_device_check = Instant::now();
            let wanted = wanted_device(&shared).and_then(|d| d.name().ok());
            let changed = asked || wanted.is_some_and(|name| output.as_ref().is_some_and(|o| o.device != name));
            if changed {
                output = None;
                last_reopen = Instant::now() - Duration::from_secs(10);
            }
        }
        if output.is_none() && last_reopen.elapsed() > Duration::from_secs(2) {
            last_reopen = Instant::now();
            if let Some(o) = report(open_output(&shared), &events, &mut last_report) {
                if o.rate != rate {
                    // Decoders resample to the mixer's rate, so a new rate needs a new mixer.
                    let position = mixer.position();
                    ring.clear(&shared);
                    rate = o.rate;
                    ahead = (AHEAD_SECONDS * rate as f64) as usize * 2;
                    mixer = Mixer::new(rate, settings.clone());
                    if let (Some(track), Some((id, at, _))) = (current.clone(), position) {
                        let mut track = if track.id == id { track } else { next.clone().filter(|n| n.id == id).unwrap_or(track) };
                        track.start_at = at;
                        mixer.load(track);
                        if let Some(n) = next.clone().filter(|n| n.id != id) {
                            mixer.preload(n);
                        }
                        // The app already knows this track is playing.
                        mixer.take_events();
                    }
                }
                output = Some(o);
            }
        }

        if state == PlayerState::Playing {
            if output.is_none() {
                // No device: consume in real time so positions and track ends still advance.
                let frames = (last_drain.elapsed().as_secs_f64() * rate as f64) as usize;
                let n = (frames * 2).min(ring.queued(&shared));
                if n > 0 {
                    if let Ok(mut c) = shared.consumer.lock() {
                        let popped = shared.popped.load(Ordering::Acquire);
                        let stale = shared.discard_until.load(Ordering::Acquire).saturating_sub(popped) as usize;
                        let take = (stale + n).min(c.slots());
                        if let Ok(chunk) = c.read_chunk(take) {
                            chunk.commit_all();
                        }
                        shared.popped.store(popped + take as u64, Ordering::Release);
                    }
                }
            }
            last_drain = Instant::now();
            // A song still downloading: wait (in silence) instead of letting
            // the decoder block this thread, and resume with some margin.
            let ready = mixer.ready(if buffering { RESUME_BYTES } else { AHEAD_BYTES });
            if ready == buffering {
                let starved = !ready && ring.queued(&shared) == 0;
                if ready || starved {
                    buffering = !ready;
                    let _ = events.send(Event::Buffering(buffering));
                }
            }
            loop {
                if ring.queued(&shared) >= ahead || mixer.is_idle() || !mixer.ready(AHEAD_BYTES) || (buffering && !ready) {
                    break;
                }
                mixer.render(&mut block);
                ring.push(&block);
                for event in mixer.take_events() {
                    follow(&event, &mut current, &mut next);
                    let _ = events.send(event);
                }
            }
            if mixer.is_idle() && ring.queued(&shared) == 0 {
                set_state(&mut state, PlayerState::Stopped, &shared);
            }
        } else {
            last_drain = Instant::now();
        }
        for event in mixer.take_events() {
            follow(&event, &mut current, &mut next);
            let _ = events.send(event);
        }

        if last_position.elapsed() >= POSITION_EVERY {
            last_position = Instant::now();
            if let Some((id, position, duration)) = mixer.position() {
                let buffered = ring.queued(&shared) as f64 / 2.0 / rate as f64;
                let _ = events.send(Event::Position { id, position: (position - buffered).max(0.0), duration });
            }
        }
    }
}

/// Keeps the player's idea of the current track in step with the mixer.
fn follow(event: &Event, current: &mut Option<TrackRequest>, next: &mut Option<TrackRequest>) {
    match event {
        Event::TrackChanged { to, .. } if next.as_ref().is_some_and(|n| n.id == *to) => *current = next.take(),
        Event::Ended { id } if current.as_ref().is_some_and(|c| c.id == *id) => *current = None,
        _ => {}
    }
}

/// Tells the app when the output device opens or fails, once per change.
fn report(result: Result<Output, String>, events: &Sender<Event>, last: &mut Option<Result<String, String>>) -> Option<Output> {
    let now = result.as_ref().map(|o| o.device.clone()).map_err(Clone::clone);
    if last.as_ref() != Some(&now) {
        let event = match &now {
            Ok(device) => Event::Output { device: Some(device.clone()), error: None },
            Err(error) => Event::Output { device: None, error: Some(error.clone()) },
        };
        let _ = events.send(event);
        *last = Some(now);
    }
    result.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared_and_ring() -> (Arc<Shared>, Ring) {
        let (producer, consumer) = rtrb::RingBuffer::new(64);
        let shared = Arc::new(Shared {
            consumer: Mutex::new(consumer),
            popped: AtomicU64::new(0),
            discard_until: AtomicU64::new(0),
            volume: AtomicU32::new(1.0f32.to_bits()),
            paused: AtomicBool::new(false),
            device_lost: AtomicBool::new(false),
            preferred: Mutex::new(None),
            device_changed: AtomicBool::new(false),
        });
        (shared, Ring { producer, pushed: 0 })
    }

    #[test]
    fn the_device_skips_audio_cleared_by_a_seek() {
        let (shared, mut ring) = shared_and_ring();
        ring.push(&[9.0; 20]);
        assert_eq!(ring.queued(&shared), 20);
        ring.clear(&shared);
        assert_eq!(ring.queued(&shared), 0);
        let fresh: Vec<f32> = (1..=8).map(|i| i as f32 / 10.0).collect();
        ring.push(&fresh);
        assert_eq!(ring.queued(&shared), 8);

        let mut out = [0f32; 8];
        let mut level = 1.0;
        fill(&mut out, 2, &shared, &mut level);
        assert_eq!(out.to_vec(), fresh);
        assert_eq!(ring.queued(&shared), 0);
        // Nothing left: silence, not old samples.
        fill(&mut out, 2, &shared, &mut level);
        assert!(out.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_busy_ring_never_makes_the_device_wait() {
        let (shared, mut ring) = shared_and_ring();
        ring.push(&[0.5; 16]);
        let held = shared.consumer.lock().unwrap();
        let mut out = [1f32; 4];
        let mut level = 1.0;
        fill(&mut out, 2, &shared, &mut level);
        assert!(out.iter().all(|&s| s == 0.0));
        drop(held);
        fill(&mut out, 2, &shared, &mut level);
        assert!(out.iter().all(|&s| s == 0.5));
    }
}
