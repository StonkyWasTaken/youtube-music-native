//! Ten-band graphic equalizer built from peaking biquad filters.

use std::f32::consts::PI;

pub const BANDS: [f32; 10] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
pub const MAX_GAIN_DB: f32 = 12.0;

/// Named starting points shown in the settings.
pub const PRESETS: &[(&str, [f32; 10])] = &[
    ("Flat", [0.0; 10]),
    ("Bass boost", [6.0, 5.0, 4.0, 2.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Bass reducer", [-6.0, -5.0, -4.0, -2.0, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Treble boost", [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 2.0, 4.0, 5.0, 6.0]),
    ("Vocal", [-2.0, -2.0, -1.0, 1.0, 3.0, 3.5, 3.0, 1.5, 0.0, -1.0]),
    ("Rock", [4.5, 3.5, 2.0, 0.5, -1.0, -0.5, 1.0, 2.5, 3.5, 4.0]),
    ("Electronic", [4.0, 3.5, 1.0, 0.0, -2.0, 2.0, 0.5, 1.0, 4.0, 4.5]),
    ("Acoustic", [4.0, 4.0, 3.0, 1.0, 2.0, 1.5, 3.0, 3.5, 3.0, 2.0]),
    ("Late night", [3.0, 2.0, 1.0, 0.0, -1.0, -1.0, 0.0, 1.0, 2.0, 1.0]),
];

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    // Per-channel state (left, right).
    x1: [f32; 2],
    x2: [f32; 2],
    y1: [f32; 2],
    y2: [f32; 2],
}

impl Biquad {
    fn peaking(rate: f32, freq: f32, q: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq.min(rate * 0.45) / rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha / a) / a0,
            ..Default::default()
        }
    }

    /// Changes the coefficients but keeps the filter state, so there is no click.
    fn retune(&mut self, other: &Biquad) {
        self.b0 = other.b0;
        self.b1 = other.b1;
        self.b2 = other.b2;
        self.a1 = other.a1;
        self.a2 = other.a2;
    }

    #[inline]
    fn process(&mut self, ch: usize, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1[ch] + self.b2 * self.x2[ch] - self.a1 * self.y1[ch] - self.a2 * self.y2[ch];
        self.x2[ch] = self.x1[ch];
        self.x1[ch] = x;
        self.y2[ch] = self.y1[ch];
        self.y1[ch] = y;
        y
    }
}

pub struct Equalizer {
    rate: f32,
    gains: [f32; 10],
    filters: Vec<(usize, Biquad)>,
    preamp: f32,
}

impl Equalizer {
    pub fn new(rate: u32) -> Self {
        Self { rate: rate as f32, gains: [0.0; 10], filters: Vec::new(), preamp: 1.0 }
    }

    pub fn set_gains(&mut self, gains: [f32; 10]) {
        let gains = gains.map(|g| g.clamp(-MAX_GAIN_DB, MAX_GAIN_DB));
        if gains == self.gains {
            return;
        }
        self.gains = gains;
        let mut filters = Vec::new();
        for (band, &gain) in gains.iter().enumerate() {
            if gain.abs() < 0.05 {
                continue;
            }
            let fresh = Biquad::peaking(self.rate, BANDS[band], 1.41, gain);
            match self.filters.iter().find(|(b, _)| *b == band) {
                Some((_, old)) => {
                    let mut kept = *old;
                    kept.retune(&fresh);
                    filters.push((band, kept));
                }
                None => filters.push((band, fresh)),
            }
        }
        self.filters = filters;
        // Lower the level by the largest boost so the curve cannot clip on its own.
        let boost = gains.iter().cloned().fold(0.0f32, f32::max);
        self.preamp = 10f32.powf(-boost * 0.5 / 20.0);
    }

    pub fn is_flat(&self) -> bool {
        self.filters.is_empty()
    }

    pub fn process(&mut self, interleaved: &mut [f32]) {
        if self.filters.is_empty() {
            return;
        }
        for frame in interleaved.as_chunks_mut::<2>().0 {
            for (ch, sample) in frame.iter_mut().enumerate() {
                let mut x = *sample * self.preamp;
                for (_, f) in &mut self.filters {
                    x = f.process(ch, x);
                }
                *sample = x;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone_gain(eq: &mut Equalizer, freq: f32) -> f32 {
        let rate = 48000.0;
        let mut buf: Vec<f32> = (0..48000)
            .flat_map(|i| {
                let s = (2.0 * PI * freq * i as f32 / rate).sin() * 0.25;
                [s, s]
            })
            .collect();
        eq.process(&mut buf);
        let tail = &buf[48000..];
        let peak = tail.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        20.0 * (peak / 0.25).log10()
    }

    #[test]
    fn flat_eq_is_bypassed() {
        let mut eq = Equalizer::new(48000);
        eq.set_gains([0.0; 10]);
        assert!(eq.is_flat());
        assert!(tone_gain(&mut eq, 1000.0).abs() < 0.01);
    }

    #[test]
    fn a_band_boosts_its_frequency_more_than_others() {
        let mut eq = Equalizer::new(48000);
        let mut gains = [0.0; 10];
        gains[5] = 9.0;
        eq.set_gains(gains);
        let at_band = tone_gain(&mut eq, 1000.0);
        let mut eq2 = Equalizer::new(48000);
        eq2.set_gains(gains);
        let far = tone_gain(&mut eq2, 62.0);
        assert!(at_band > far + 6.0, "1 kHz {at_band} dB, 62 Hz {far} dB");
    }
}
