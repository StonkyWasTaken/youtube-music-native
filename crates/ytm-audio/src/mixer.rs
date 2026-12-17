//! Sample-accurate track sequencing: gapless transitions, crossfades,
//! per-track loudness gain and the equalizer. Pure and deterministic, so it
//! is tested without an audio device.

use crate::decoder::Decoder;
use crate::eq::Equalizer;
use crate::{Event, Settings, TrackRequest};
use std::f32::consts::FRAC_PI_2;

struct Playing {
    id: u64,
    decoder: Decoder,
    gain_db: f32,
    duration: Option<f64>,
}

impl Playing {
    fn open(request: TrackRequest, rate: u32) -> Result<Self, (u64, String)> {
        let id = request.id;
        let mut decoder = Decoder::open(request.source, rate).map_err(|e| (id, e.to_string()))?;
        if request.start_at > 0.0 {
            decoder.seek(request.start_at).map_err(|e| (id, e.to_string()))?;
        }
        let duration = request.duration.or(decoder.duration());
        Ok(Self { id, decoder, gain_db: request.gain_db, duration })
    }

    fn remaining(&self) -> Option<f64> {
        self.duration.map(|d| (d - self.decoder.position()).max(0.0))
    }
}

struct Crossfade {
    position: usize,
    length: usize,
}

pub struct Mixer {
    rate: u32,
    settings: Settings,
    current: Option<Playing>,
    next: Option<Playing>,
    fade: Option<Crossfade>,
    eq: Equalizer,
    events: Vec<Event>,
    a: Vec<f32>,
    b: Vec<f32>,
}

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

impl Mixer {
    pub fn new(rate: u32, settings: Settings) -> Self {
        let mut mixer = Self {
            rate,
            settings: Settings::default(),
            current: None,
            next: None,
            fade: None,
            eq: Equalizer::new(rate),
            events: Vec::new(),
            a: Vec::new(),
            b: Vec::new(),
        };
        mixer.set_settings(settings);
        mixer
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn set_settings(&mut self, settings: Settings) {
        self.eq.set_gains(if settings.eq_enabled { settings.eq_gains } else { [0.0; 10] });
        self.settings = settings;
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// The track the listener hears: during a crossfade, the incoming one.
    fn audible(&self) -> Option<&Playing> {
        if self.fade.is_some() {
            self.next.as_ref()
        } else {
            self.current.as_ref()
        }
    }

    /// Id, position and duration (when known) of the audible track.
    pub fn position(&self) -> Option<(u64, f64, Option<f64>)> {
        self.audible().map(|p| (p.id, p.decoder.position(), p.duration))
    }

    /// Whether rendering can go on without waiting for a download.
    pub fn ready(&self, ahead: u64) -> bool {
        let current = self.current.as_ref().is_none_or(|p| p.decoder.ready(ahead));
        let next = self.fade.is_none() || self.next.as_ref().is_none_or(|p| p.decoder.ready(ahead));
        current && next
    }

    pub fn is_idle(&self) -> bool {
        self.current.is_none()
    }

    pub fn has_next(&self) -> bool {
        self.next.is_some() && self.fade.is_none()
    }

    /// Starts a track at once, dropping whatever was playing or queued.
    pub fn load(&mut self, request: TrackRequest) {
        let from = self.audible().map(|p| p.id);
        self.current = None;
        self.next = None;
        self.fade = None;
        match Playing::open(request, self.rate) {
            Ok(playing) => {
                self.events.push(Event::TrackChanged { from, to: playing.id, duration: playing.duration });
                self.current = Some(playing);
            }
            Err((id, message)) => self.events.push(Event::Error { id, message }),
        }
    }

    /// Queues the track that follows the current one without a gap.
    pub fn preload(&mut self, request: TrackRequest) {
        if self.fade.is_some() {
            // The queued track is already fading in; it cannot be swapped any more.
            return;
        }
        match Playing::open(request, self.rate) {
            Ok(playing) => self.next = Some(playing),
            Err((id, message)) => self.events.push(Event::Error { id, message }),
        }
    }

    pub fn clear_next(&mut self) {
        if self.fade.is_none() {
            self.next = None;
        }
    }

    pub fn stop(&mut self) {
        self.current = None;
        self.next = None;
        self.fade = None;
    }

    pub fn seek(&mut self, seconds: f64) {
        if self.fade.take().is_some() {
            // Seeking during a fade jumps inside the incoming track.
            self.current = self.next.take();
        }
        if let Some(current) = &mut self.current {
            let target = match current.duration {
                Some(d) => seconds.min((d - 0.05).max(0.0)),
                None => seconds,
            };
            if let Err(e) = current.decoder.seek(target) {
                self.events.push(Event::Error { id: current.id, message: e.to_string() });
            }
        }
    }

    fn gain(&self, playing: &Playing) -> f32 {
        if self.settings.normalize {
            db_to_gain(playing.gain_db)
        } else {
            1.0
        }
    }

    fn maybe_start_fade(&mut self) {
        let seconds = self.settings.crossfade;
        if seconds <= 0.0 || self.fade.is_some() {
            return;
        }
        let (Some(current), Some(next)) = (&self.current, &self.next) else { return };
        let (Some(duration), Some(remaining)) = (current.duration, current.remaining()) else { return };
        // Short tracks keep at least half of their length unfaded.
        let seconds = (seconds as f64).min(duration / 2.0);
        if remaining <= seconds {
            self.fade = Some(Crossfade { position: 0, length: ((remaining * self.rate as f64) as usize).max(1) });
            self.events.push(Event::TrackChanged { from: Some(current.id), to: next.id, duration: next.duration });
        }
    }

    /// Fills `out` (interleaved stereo) with the next block of audio.
    pub fn render(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        let mut filled = 0;
        while filled < out.len() {
            self.maybe_start_fade();
            if self.fade.is_some() {
                filled += self.render_fade(&mut out[filled..]);
                continue;
            }
            let Some(current) = &mut self.current else { break };
            let want = out.len() - filled;
            let n = current.decoder.read(&mut out[filled..]);
            let gain = if self.settings.normalize { db_to_gain(current.gain_db) } else { 1.0 };
            if gain != 1.0 {
                out[filled..filled + n].iter_mut().for_each(|s| *s *= gain);
            }
            filled += n;
            if n < want {
                let ended = current.id;
                match self.next.take() {
                    Some(next) => {
                        self.events.push(Event::TrackChanged { from: Some(ended), to: next.id, duration: next.duration });
                        self.current = Some(next);
                    }
                    None => {
                        self.current = None;
                        self.events.push(Event::Ended { id: ended });
                        break;
                    }
                }
            }
        }
        if self.settings.mono {
            for frame in out.as_chunks_mut::<2>().0 {
                let m = (frame[0] + frame[1]) * 0.5;
                frame[0] = m;
                frame[1] = m;
            }
        }
        self.eq.process(out);
        for s in out.iter_mut() {
            *s = soft_clip(*s);
        }
    }

    /// Mixes the outgoing and incoming tracks; returns samples written.
    fn render_fade(&mut self, out: &mut [f32]) -> usize {
        let len = out.len();
        self.a.resize(len, 0.0);
        self.b.resize(len, 0.0);
        self.a.fill(0.0);
        self.b.fill(0.0);
        let (ga, gb) = (self.gain(self.current.as_ref().unwrap()), self.gain(self.next.as_ref().unwrap()));
        let na = self.current.as_mut().unwrap().decoder.read(&mut self.a);
        let nb = self.next.as_mut().unwrap().decoder.read(&mut self.b);
        let fade = self.fade.as_mut().unwrap();
        let frames = len / 2;
        let mut done = false;
        for i in 0..frames {
            if fade.position >= fade.length {
                done = true;
            }
            let t = (fade.position as f32 / fade.length as f32).min(1.0);
            // Equal-power curves keep the loudness steady through the fade.
            let (out_gain, in_gain) = ((t * FRAC_PI_2).cos() * ga, (t * FRAC_PI_2).sin() * gb);
            for ch in 0..2 {
                let k = i * 2 + ch;
                let a = if k < na && !done { self.a[k] * out_gain } else { 0.0 };
                let b = if k < nb { self.b[k] * if done { gb } else { in_gain } } else { 0.0 };
                out[k] = a + b;
            }
            fade.position += 1;
        }
        let outgoing_over = done || fade.position >= fade.length || na < len;
        if outgoing_over {
            self.fade = None;
            self.current = self.next.take();
        }
        if nb < len {
            // The incoming track is shorter than the fade; it has finished too.
            if let Some(current) = self.current.take() {
                self.events.push(Event::Ended { id: current.id });
            }
            self.fade = None;
            self.next = None;
            return len;
        }
        len
    }
}

#[inline]
fn soft_clip(x: f32) -> f32 {
    // Transparent below -1 dBFS, then a smooth knee instead of hard clipping.
    const KNEE: f32 = 0.89;
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        let over = (a - KNEE) / (1.0 - KNEE);
        x.signum() * (KNEE + (1.0 - KNEE) * over.tanh())
    }
}
