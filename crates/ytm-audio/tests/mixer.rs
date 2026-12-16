use std::path::PathBuf;
use ytm_audio::{Decoder, Event, Mixer, Settings, Source, TrackRequest};

const RATE: u32 = 48000;

fn media(name: &str) -> Source {
    Source::File(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name))
}

fn track(id: u64, name: &str) -> TrackRequest {
    TrackRequest::new(id, media(name))
}

/// Renders until the mixer goes idle; returns the audio and every event.
fn render_all(mixer: &mut Mixer, limit_seconds: f64) -> (Vec<f32>, Vec<Event>) {
    let mut audio = Vec::new();
    let mut events = Vec::new();
    let mut block = vec![0.0; 1024];
    while !mixer.is_idle() && (audio.len() as f64) < limit_seconds * RATE as f64 * 2.0 {
        mixer.render(&mut block);
        audio.extend_from_slice(&block);
        events.extend(mixer.take_events());
    }
    events.extend(mixer.take_events());
    (audio, events)
}

fn seconds(samples: usize) -> f64 {
    samples as f64 / 2.0 / RATE as f64
}

/// Index of the last sample louder than `threshold`.
fn last_loud(audio: &[f32], threshold: f32) -> usize {
    audio.iter().rposition(|s| s.abs() > threshold).unwrap_or(0)
}

#[test]
fn decodes_youtube_style_fragmented_m4a_with_resampling() {
    let mut decoder = Decoder::open(media("tone440-dash.m4a"), RATE).unwrap();
    assert_eq!(decoder.source_rate(), 44100);
    let mut out = vec![0.0; 4096];
    let mut total = 0;
    loop {
        let n = decoder.read(&mut out);
        total += n;
        if n < out.len() {
            break;
        }
    }
    let length = seconds(total);
    assert!((length - 2.0).abs() < 0.06, "decoded {length} s");
}

#[test]
fn mono_wav_is_played_on_both_channels() {
    let mut decoder = Decoder::open(media("tone660-mono.wav"), RATE).unwrap();
    let mut out = vec![0.0; 2000];
    decoder.read(&mut out);
    assert!(out.chunks(2).all(|f| f[0] == f[1]));
    assert!(out.iter().any(|s| s.abs() > 0.1));
}

#[test]
fn gapless_sequence_has_no_silence_between_tracks() {
    let mut mixer = Mixer::new(RATE, Settings { normalize: false, ..Default::default() });
    mixer.load(track(1, "tone440-dash.m4a"));
    mixer.preload(track(2, "tone880.m4a"));
    let (audio, events) = render_all(&mut mixer, 10.0);
    assert!(events.contains(&Event::TrackChanged { from: None, to: 1, duration: mixer_duration(&events, 1) }));
    assert!(events.iter().any(|e| matches!(e, Event::TrackChanged { from: Some(1), to: 2, .. })));
    assert!(events.iter().any(|e| matches!(e, Event::Ended { id: 2 })));
    let total = seconds(audio.len());
    assert!((total - 5.0).abs() < 0.1, "total {total} s");
    // No run of silence longer than 20 ms before the final sample.
    let end = last_loud(&audio, 0.01);
    let mut quiet = 0usize;
    let mut longest = 0usize;
    for frame in audio[..end].chunks(2) {
        if frame[0].abs() < 0.001 {
            quiet += 1;
            longest = longest.max(quiet);
        } else {
            quiet = 0;
        }
    }
    assert!(longest < (RATE / 50) as usize, "gap of {longest} frames");
}

fn mixer_duration(events: &[Event], id: u64) -> Option<f64> {
    events.iter().find_map(|e| match e {
        Event::TrackChanged { to, duration, .. } if *to == id => *duration,
        _ => None,
    })
}

#[test]
fn crossfade_overlaps_the_tracks() {
    let mut mixer = Mixer::new(RATE, Settings { crossfade: 1.0, normalize: false, ..Default::default() });
    // Fragmented files do not state their length; the app passes it from the track metadata.
    let mut first = track(1, "tone440-dash.m4a");
    first.duration = Some(2.0);
    mixer.load(first);
    mixer.preload(track(2, "tone880.m4a"));
    let (audio, events) = render_all(&mut mixer, 10.0);
    let total = seconds(audio.len());
    // 2 s + 3 s with 1 s overlap.
    assert!((total - 4.0).abs() < 0.15, "total {total} s");
    let changes: Vec<_> = events.iter().filter(|e| matches!(e, Event::TrackChanged { .. })).collect();
    assert_eq!(changes.len(), 2, "{events:?}");
    // The middle of the fade is not quieter than the tracks themselves (equal power).
    let mid = (1.5 * RATE as f64) as usize * 2;
    let window = &audio[mid..mid + 4800];
    let peak = window.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    // ffmpeg tones peak at 0.125; each side is at -3 dB mid-fade.
    assert!(peak > 0.1, "peak in fade {peak}");
}

#[test]
fn seeking_moves_the_position() {
    let mut mixer = Mixer::new(RATE, Settings::default());
    mixer.load(track(7, "tone880.m4a"));
    mixer.seek(2.0);
    let (_, position, duration) = mixer.position().unwrap();
    assert!((position - 2.0).abs() < 0.01);
    assert!((duration.unwrap() - 3.0).abs() < 0.1);
    let (audio, _) = render_all(&mut mixer, 5.0);
    let rest = seconds(audio.len());
    assert!((rest - 1.0).abs() < 0.1, "played {rest} s after seeking to 2 s");
}

#[test]
fn normalization_applies_track_gain() {
    let mut loud = Mixer::new(RATE, Settings { normalize: true, ..Default::default() });
    let mut request = track(1, "tone880.m4a");
    request.gain_db = -6.0;
    loud.load(request);
    let mut a = vec![0.0; 9600];
    loud.render(&mut a);
    let mut plain = Mixer::new(RATE, Settings { normalize: false, ..Default::default() });
    let mut request = track(1, "tone880.m4a");
    request.gain_db = -6.0;
    plain.load(request);
    let mut b = vec![0.0; 9600];
    plain.render(&mut b);
    let peak = |v: &[f32]| v[4800..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let ratio = peak(&a) / peak(&b);
    assert!((ratio - 0.5).abs() < 0.03, "ratio {ratio}");
}

#[test]
fn a_missing_file_reports_an_error() {
    let mut mixer = Mixer::new(RATE, Settings::default());
    mixer.load(track(3, "missing.m4a"));
    assert!(mixer.is_idle());
    assert!(matches!(mixer.take_events().as_slice(), [Event::Error { id: 3, .. }]));
}

#[test]
fn player_runs_without_an_output_device() {
    let (player, events) = ytm_audio::Player::start(Settings::default());
    player.load(track(9, "tone660-mono.wav"), false);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut ended = false;
    while std::time::Instant::now() < deadline {
        if let Ok(Event::Ended { id: 9 }) = events.recv_timeout(std::time::Duration::from_millis(100)) {
            ended = true;
            break;
        }
    }
    assert!(ended, "track did not finish");
}
