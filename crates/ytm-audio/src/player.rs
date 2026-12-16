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
}

fn open_output(shared: &Arc<Shared>) -> Result<Output, String> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("no output device")?;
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
    Ok(Output { _stream: stream, rate })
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

fn run(commands: Receiver<Command>, events: Sender<Event>, shared: Arc<Shared>, settings: Settings) {
    let mut output = open_output(&shared).ok();
    let rate = output.as_ref().map(|o| o.rate).unwrap_or(48000);
    let mut mixer = Mixer::new(rate, settings);
    let mut state = PlayerState::Stopped;
    let mut block = vec![0.0f32; BLOCK_FRAMES * 2];
    let ahead = (AHEAD_SECONDS * rate as f64) as usize * 2;
    let mut last_position = Instant::now();
    let mut last_drain = Instant::now();
    let mut last_reopen = Instant::now();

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
                    mixer.load(track);
                    let new = if mixer.is_idle() {
                        PlayerState::Stopped
                    } else if paused {
                        PlayerState::Paused
                    } else {
                        PlayerState::Playing
                    };
                    set_state(&mut state, new, &shared);
                }
                Command::Preload(track) => mixer.preload(track),
                Command::ClearNext => mixer.clear_next(),
                Command::Play if !mixer.is_idle() => set_state(&mut state, PlayerState::Playing, &shared),
                Command::Play => {}
                Command::Pause if state == PlayerState::Playing => set_state(&mut state, PlayerState::Paused, &shared),
                Command::Pause => {}
                Command::Stop => {
                    clear(&shared);
                    mixer.stop();
                    set_state(&mut state, PlayerState::Stopped, &shared);
                }
                Command::Seek(seconds) => {
                    clear(&shared);
                    mixer.seek(seconds);
                    last_position = Instant::now() - POSITION_EVERY;
                }
                Command::Settings(settings) => {
                    // Effects apply to audio not yet queued, which is at most AHEAD_SECONDS.
                    mixer.set_settings(settings);
                }
                Command::Quit => return,
            }
        }

        if shared.device_lost.swap(false, Ordering::Relaxed) {
            output = None;
        }
        if output.is_none() && last_reopen.elapsed() > Duration::from_secs(2) {
            last_reopen = Instant::now();
            // A device with a different rate would need a new mixer; keep the old rate's device or stay silent.
            if let Ok(o) = open_output(&shared) {
                if o.rate == rate {
                    output = Some(o);
                }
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
