//! Playing a song while its download is still arriving.

use std::sync::Arc;
use std::time::{Duration, Instant};
use ytm_audio::{Decoder, ReadSeek, Source, StreamSource};
use ytm_stream::Buffer;

const RATE: u32 = 48_000;

#[derive(Debug)]
struct Download(Arc<Buffer>);

impl StreamSource for Download {
    fn reader(&self) -> Box<dyn ReadSeek> {
        Box::new(self.0.reader())
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.0.len())
    }
    fn is_complete(&self) -> bool {
        self.0.is_complete()
    }
    fn has(&self, from: u64, len: u64) -> bool {
        self.0.has(from, len)
    }
}

/// A fragmented MP4 laid out like YouTube's audio (ftyp, moov, sidx, then
/// moof/mdat pairs), 40 s long and three download parts in size.
fn song() -> Vec<u8> {
    std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fragmented.m4a")).unwrap()
}

/// A download with only its first part, and a thread that delivers the rest
/// after `delay`.
fn arriving(bytes: &[u8], delay: Duration) -> (Arc<Buffer>, std::thread::JoinHandle<()>) {
    let buffer = Buffer::new(bytes.len() as u64);
    assert!(buffer.parts() >= 2);
    let part = |b: &Buffer, i: usize| {
        let (s, e) = b.range(i);
        bytes[s as usize..e as usize].to_vec()
    };
    assert_eq!(buffer.take_part(), Some(0));
    assert!(buffer.put(0, &part(&buffer, 0)));
    let feeder = buffer.clone();
    let rest: Vec<(usize, Vec<u8>)> = (1..buffer.parts()).map(|i| (i, part(&buffer, i))).collect();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(delay);
        while let Some(i) = feeder.take_part() {
            std::thread::sleep(Duration::from_millis(20));
            let bytes = &rest.iter().find(|(n, _)| *n == i).unwrap().1;
            assert!(feeder.put(i, bytes));
        }
    });
    (buffer, thread)
}

fn decode_all(decoder: &mut Decoder) -> f64 {
    let mut block = vec![0f32; 4096];
    let mut frames = 0usize;
    loop {
        let n = decoder.read(&mut block);
        frames += n / 2;
        if n < block.len() {
            return frames as f64 / RATE as f64;
        }
    }
}

#[test]
fn starts_before_the_download_finishes() {
    let bytes = song();
    let (buffer, feeder) = arriving(&bytes, Duration::from_millis(400));
    let started = Instant::now();
    let mut decoder = Decoder::open(Source::Stream(Arc::new(Download(buffer.clone()))), RATE).unwrap();
    assert!(started.elapsed() < Duration::from_millis(300), "opening waited for the download: {:?}", started.elapsed());
    assert!(!buffer.is_complete());
    let seconds = decode_all(&mut decoder);
    assert!((39.5..40.5).contains(&seconds), "{seconds}");
    feeder.join().unwrap();
}

#[test]
fn seeks_forward_and_back_while_downloading() {
    let bytes = song();
    let (buffer, feeder) = arriving(&bytes, Duration::from_millis(200));
    let source = Source::Stream(Arc::new(Download(buffer)));
    let mut decoder = Decoder::open(source, RATE).unwrap();
    decoder.seek(30.0).unwrap();
    assert!((decoder.position() - 30.0).abs() < 0.01);
    let rest = decode_all(&mut decoder);
    assert!((9.5..10.5).contains(&rest), "{rest}");
    feeder.join().unwrap();
    // Back to the start; by now the download is complete and seekable.
    decoder.seek(5.0).unwrap();
    let rest = decode_all(&mut decoder);
    assert!((34.5..35.5).contains(&rest), "{rest}");
}

#[test]
fn resumes_at_a_saved_position() {
    let bytes = song();
    let (buffer, feeder) = arriving(&bytes, Duration::from_millis(100));
    let mut decoder = Decoder::open(Source::Stream(Arc::new(Download(buffer))), RATE).unwrap();
    decoder.seek(12.5).unwrap();
    let rest = decode_all(&mut decoder);
    assert!((27.0..28.0).contains(&rest), "{rest}");
    feeder.join().unwrap();
}

#[test]
fn the_player_waits_for_a_slow_download_without_blocking() {
    use ytm_audio::{Event, Player, Settings, TrackRequest};
    let bytes = song();
    let buffer = Buffer::new(bytes.len() as u64);
    let part = |i: usize| {
        let (s, e) = buffer.range(i);
        bytes[s as usize..e as usize].to_vec()
    };
    assert_eq!(buffer.take_part(), Some(0));
    assert!(buffer.put(0, &part(0)));

    let (player, events) = Player::start(Settings::default());
    player.load(TrackRequest::new(1, Source::Stream(Arc::new(Download(buffer.clone())))), false);
    let wait_for = |what: &dyn Fn(&Event) -> bool, within: Duration| {
        let deadline = Instant::now() + within;
        while let Ok(event) = events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            if what(&event) {
                return true;
            }
        }
        false
    };
    assert!(wait_for(&|e| *e == Event::Buffering(true), Duration::from_secs(3)), "no buffering with only the first part");
    // The audio thread still answers while it waits.
    player.pause();
    assert!(wait_for(&|e| matches!(e, Event::State(ytm_audio::PlayerState::Paused)), Duration::from_secs(1)));
    player.play();
    while let Some(i) = buffer.take_part() {
        assert!(buffer.put(i, &part(i)));
    }
    assert!(wait_for(&|e| *e == Event::Buffering(false), Duration::from_secs(3)), "did not resume");
    assert!(wait_for(&|e| matches!(e, Event::Position { position, .. } if *position > 0.3), Duration::from_secs(3)), "no progress");
}
