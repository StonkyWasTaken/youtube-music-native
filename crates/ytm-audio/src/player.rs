//! The player thread: runs the [`Mixer`] ahead of the output device and
//! answers commands from the app.

use crate::mixer::Mixer;
use crate::{Event, Settings, TrackRequest};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Audio queued ahead of the device. Small enough that pausing, seeking and
/// effect changes feel immediate.
const AHEAD_SECONDS: f64 = 0.15;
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
    queue: Mutex<VecDeque<f32>>,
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
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            volume: AtomicU32::new(1.0f32.to_bits()),
            paused: AtomicBool::new(true),
            device_lost: AtomicBool::new(false),
            preferred: Mutex::new(None),
            device_changed: AtomicBool::new(false),
        });
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || run(command_rx, event_tx, thread_shared, settings))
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
/// ramp so pausing and volume changes never click.
fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(data: &mut [T], channels: usize, shared: &Shared, level: &mut f32) {
    let target = if shared.paused.load(Ordering::Relaxed) { 0.0 } else { shared.volume() };
    let step = 1.0 / 480.0;
    let mut queue = shared.queue.try_lock().ok();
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
            match queue.as_mut().and_then(|q| if q.len() >= 2 { Some((q.pop_front().unwrap(), q.pop_front().unwrap())) } else { None }) {
                Some((l, r)) => (l * *level, r * *level),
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
}

fn run(commands: Receiver<Command>, events: Sender<Event>, shared: Arc<Shared>, mut settings: Settings) {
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
    let clear = |shared: &Shared| shared.queue.lock().unwrap().clear();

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
                    clear(&shared);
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
                    clear(&shared);
                    current = None;
                    next = None;
                    mixer.stop();
                    set_state(&mut state, PlayerState::Stopped, &shared);
                }
                Command::Seek(seconds) => {
                    clear(&shared);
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
                    clear(&shared);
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
                let mut q = shared.queue.lock().unwrap();
                let n = (frames * 2).min(q.len());
                q.drain(..n);
            }
            last_drain = Instant::now();
            loop {
                let queued = shared.queue.lock().unwrap().len();
                if queued >= ahead || mixer.is_idle() {
                    break;
                }
                mixer.render(&mut block);
                shared.queue.lock().unwrap().extend(block.iter().copied());
                for event in mixer.take_events() {
                    follow(&event, &mut current, &mut next);
                    let _ = events.send(event);
                }
            }
            if mixer.is_idle() && shared.queue.lock().unwrap().is_empty() {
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
                let buffered = shared.queue.lock().unwrap().len() as f64 / 2.0 / rate as f64;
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
