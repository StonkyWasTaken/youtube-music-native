//! Turns an encoded file into stereo `f32` frames at the output sample rate.

use crate::{Error, ReadSeek, Result, Source, StreamSource};
use rubato::{FftFixedIn, Resampler};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use symphonia::core::audio::{AudioBufferRef, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{Decoder as CodecDecoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, Packet, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

const RESAMPLE_CHUNK: usize = 1024;

struct StreamMedia {
    inner: Box<dyn ReadSeek>,
    len: Option<u64>,
    seekable: bool,
    /// Where the next read starts, shared with the decoder.
    position: Arc<AtomicU64>,
}

impl std::io::Read for StreamMedia {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.position.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl std::io::Seek for StreamMedia {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        let at = self.inner.seek(pos)?;
        self.position.store(at, Ordering::Relaxed);
        Ok(at)
    }
}

impl symphonia::core::io::MediaSource for StreamMedia {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

pub struct Decoder {
    format: Box<dyn FormatReader>,
    codec: Box<dyn CodecDecoder>,
    track_id: u32,
    source_rate: u32,
    output_rate: u32,
    duration: Option<f64>,
    resampler: Option<Resampling>,
    /// Decoded stereo samples at the output rate, interleaved, not yet handed out.
    pending: VecDeque<f32>,
    /// Frames handed out since the last seek, at the output rate.
    emitted: u64,
    /// Track position at the last seek, in seconds.
    base: f64,
    finished: bool,
    sample_buf: Option<(SampleBuffer<f32>, SignalSpec)>,
    /// The source of a download that was still arriving at open, read front
    /// to back: kept to start over when seeking.
    reopen: Option<Source>,
    /// A packet read ahead while skipping, decoded next.
    held: Option<Packet>,
    /// For a download still arriving: the source and where reading is.
    watch: Option<(Arc<dyn StreamSource>, Arc<AtomicU64>)>,
}

struct Resampling {
    resampler: FftFixedIn<f32>,
    input: [Vec<f32>; 2],
    output: Vec<Vec<f32>>,
    /// Output frames still to drop to compensate for the resampler's delay.
    skip: usize,
}

impl Resampling {
    fn new(from: u32, to: u32) -> Result<Self> {
        let resampler = FftFixedIn::<f32>::new(from as usize, to as usize, RESAMPLE_CHUNK, 2, 2)
            .map_err(|e| Error::Decode(format!("resampler: {e}")))?;
        let output = resampler.output_buffer_allocate(true);
        let skip = resampler.output_delay();
        Ok(Self { resampler, input: [Vec::new(), Vec::new()], output, skip })
    }

    fn reset(&mut self) {
        self.resampler.reset();
        self.input[0].clear();
        self.input[1].clear();
        self.skip = self.resampler.output_delay();
    }

    /// Resamples whole chunks of the buffered input; with `flush`, pads the tail with silence.
    fn run(&mut self, pending: &mut VecDeque<f32>, flush: bool) {
        loop {
            let needed = self.resampler.input_frames_next();
            if self.input[0].len() < needed {
                if !flush || self.input[0].is_empty() {
                    return;
                }
                self.input[0].resize(needed, 0.0);
                self.input[1].resize(needed, 0.0);
            }
            let chunk = [&self.input[0][..needed], &self.input[1][..needed]];
            let Ok((_, produced)) = self.resampler.process_into_buffer(&chunk, &mut self.output, None) else {
                self.input[0].clear();
                self.input[1].clear();
                return;
            };
            self.input[0].drain(..needed);
            self.input[1].drain(..needed);
            for i in 0..produced {
                if self.skip > 0 {
                    self.skip -= 1;
                    continue;
                }
                pending.push_back(self.output[0][i]);
                pending.push_back(self.output[1][i]);
            }
        }
    }
}

impl Decoder {
    pub fn open(source: Source, output_rate: u32) -> Result<Self> {
        let reopen = match &source {
            Source::Stream(stream) if !stream.is_complete() => Some(source.clone()),
            _ => None,
        };
        let mut watch = None;
        let mut hint = Hint::new();
        let media: Box<dyn symphonia::core::io::MediaSource> = match source {
            Source::File(path) => {
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    hint.with_extension(ext);
                }
                Box::new(std::fs::File::open(&path).map_err(|e| Error::Open(format!("{}: {e}", path.display())))?)
            }
            Source::Memory(bytes) => Box::new(std::io::Cursor::new(bytes)),
            Source::Stream(stream) => {
                hint.with_extension("m4a");
                // A seekable MP4 source gets scanned to its end on open, which
                // would wait for the whole download.
                let seekable = stream.is_complete();
                let position = Arc::new(AtomicU64::new(0));
                if !seekable {
                    watch = Some((stream.clone(), position.clone()));
                }
                Box::new(StreamMedia { len: stream.byte_len(), inner: stream.reader(), seekable, position })
            }
        };
        let stream = MediaSourceStream::new(media, Default::default());
        let probed = symphonia::default::get_probe()
            .format(&hint, stream, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
            .map_err(|e| Error::Open(e.to_string()))?;
        let format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL && t.codec_params.sample_rate.is_some())
            .ok_or_else(|| Error::Open("no audio track".into()))?;
        let params = track.codec_params.clone();
        let track_id = track.id;
        let source_rate = params.sample_rate.unwrap_or(output_rate);
        let duration = match (params.n_frames, params.time_base) {
            (Some(frames), Some(tb)) if frames > 0 => {
                let time = tb.calc_time(frames);
                Some(time.seconds as f64 + time.frac)
            }
            (Some(frames), None) if frames > 0 => Some(frames as f64 / source_rate as f64),
            _ => None,
        };
        let codec = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| Error::Open(format!("unsupported codec: {e}")))?;
        let resampler = if source_rate != output_rate { Some(Resampling::new(source_rate, output_rate)?) } else { None };
        Ok(Self {
            format,
            codec,
            track_id,
            source_rate,
            output_rate,
            duration,
            resampler,
            pending: VecDeque::new(),
            emitted: 0,
            base: 0.0,
            finished: false,
            sample_buf: None,
            reopen,
            held: None,
            watch,
        })
    }

    /// Whether the next `ahead` bytes can be read without waiting for a
    /// download. Always true for files.
    pub fn ready(&self, ahead: u64) -> bool {
        match &self.watch {
            Some((stream, position)) if !self.finished => stream.has(position.load(Ordering::Relaxed), ahead),
            _ => true,
        }
    }

    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    pub fn source_rate(&self) -> u32 {
        self.source_rate
    }

    /// Position of the next frame [`read`](Self::read) returns, in seconds.
    pub fn position(&self) -> f64 {
        self.base + self.emitted as f64 / self.output_rate as f64
    }

    pub fn is_finished(&self) -> bool {
        self.finished && self.pending.is_empty()
    }

    pub fn seek(&mut self, seconds: f64) -> Result<f64> {
        let seconds = seconds.max(0.0);
        self.finished = false;
        self.held = None;
        let time = Time::new(seconds.trunc() as u64, seconds.fract());
        // A reader that is not seekable may claim success without moving.
        let seeked = match self.reopen {
            None => self.format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track_id) }),
            Some(_) => Err(SymphoniaError::SeekError(symphonia::core::errors::SeekErrorKind::Unseekable)),
        };
        let actual = match seeked {
            Ok(seeked) => self.seconds_at(seeked.actual_ts),
            Err(e) => {
                let Some(source) = self.reopen.clone() else { return Err(Error::Decode(format!("seek: {e}"))) };
                // Start over: if the download finished meanwhile this copy can
                // seek; otherwise skip packets up to the target.
                let mut fresh = Decoder::open(source, self.output_rate)?;
                fresh.duration = fresh.duration.or(self.duration);
                *self = fresh;
                let seeked = match self.reopen {
                    None => self.format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track_id) }).ok(),
                    Some(_) => None,
                };
                match seeked {
                    Some(seeked) => self.seconds_at(seeked.actual_ts),
                    None => self.skip_packets(seconds),
                }
            }
        };
        self.finish_seek(seconds, actual);
        Ok(seconds)
    }

    fn seconds_at(&self, ts: u64) -> f64 {
        let tb = self.format.tracks().iter().find(|t| t.id == self.track_id).and_then(|t| t.codec_params.time_base);
        match tb {
            Some(tb) => {
                let t = tb.calc_time(ts);
                t.seconds as f64 + t.frac
            }
            None => ts as f64 / self.source_rate as f64,
        }
    }

    /// Reads packets until the one that holds `seconds`, keeps it for
    /// decoding and returns where it starts.
    fn skip_packets(&mut self, seconds: f64) -> f64 {
        loop {
            match self.format.next_packet() {
                Ok(packet) if packet.track_id() == self.track_id => {
                    let start = self.seconds_at(packet.ts());
                    let end = self.seconds_at(packet.ts() + packet.dur());
                    if end > seconds {
                        self.held = Some(packet);
                        return start;
                    }
                }
                Ok(_) => continue,
                Err(_) => {
                    self.finished = true;
                    return seconds;
                }
            }
        }
    }

    fn finish_seek(&mut self, seconds: f64, actual: f64) {
        self.codec.reset();
        self.pending.clear();
        if let Some(r) = &mut self.resampler {
            r.reset();
        }
        self.emitted = 0;
        // Seeks land on a packet boundary; trim to the exact frame.
        self.base = actual;
        let skip_frames = ((seconds - actual).max(0.0) * self.output_rate as f64) as usize;
        if skip_frames > 0 {
            let mut sink = vec![0.0; skip_frames * 2];
            self.read(&mut sink);
        }
        self.emitted = 0;
        self.base = seconds;
    }

    /// Fills `out` with interleaved stereo frames and returns how many samples
    /// were written. Fewer than `out.len()` means the track ended.
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        while self.pending.len() < out.len() && !self.finished {
            self.decode_packet();
        }
        let n = out.len().min(self.pending.len()) & !1;
        for (slot, sample) in out.iter_mut().zip(self.pending.drain(..n)) {
            *slot = sample;
        }
        self.emitted += (n / 2) as u64;
        n
    }

    fn decode_packet(&mut self) {
        let packet = if let Some(packet) = self.held.take() {
            packet
        } else {
            loop {
                match self.format.next_packet() {
                    Ok(packet) if packet.track_id() == self.track_id => break packet,
                    Ok(_) => continue,
                    Err(_) => {
                        // End of stream, or a broken file: either way nothing more to play.
                        self.finished = true;
                        if let Some(r) = &mut self.resampler {
                            r.run(&mut self.pending, true);
                        }
                        return;
                    }
                }
            }
        };
        let decoded = match self.codec.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::IoError(_)) => return,
            Err(_) => {
                self.finished = true;
                return;
            }
        };
        push_stereo(decoded, &mut self.sample_buf, &mut self.resampler, &mut self.pending);
    }
}

fn push_stereo(
    decoded: AudioBufferRef<'_>,
    sample_buf: &mut Option<(SampleBuffer<f32>, SignalSpec)>,
    resampler: &mut Option<Resampling>,
    pending: &mut VecDeque<f32>,
) {
    let spec = *decoded.spec();
    let frames = decoded.frames();
    if frames == 0 {
        return;
    }
    let reuse = matches!(sample_buf, Some((buf, s)) if *s == spec && buf.capacity() >= frames * spec.channels.count());
    if !reuse {
        *sample_buf = Some((SampleBuffer::new(frames as u64, spec), spec));
    }
    let (buf, _) = sample_buf.as_mut().expect("sample buffer");
    buf.copy_interleaved_ref(decoded);
    let channels = spec.channels.count().max(1);
    let samples = &buf.samples()[..frames * channels];
    let mut push = |l: f32, r: f32| match resampler {
        Some(res) => {
            res.input[0].push(l);
            res.input[1].push(r);
        }
        None => {
            pending.push_back(l);
            pending.push_back(r);
        }
    };
    match channels {
        1 => samples.iter().for_each(|&s| push(s, s)),
        2 => samples.as_chunks::<2>().0.iter().for_each(|&[l, r]| push(l, r)),
        _ => samples.chunks_exact(channels).for_each(|f| {
            // Keep front left/right and fold the centre in at -3 dB.
            let centre = if channels > 2 { f[2] * 0.707 } else { 0.0 };
            push(f[0] + centre, f[1] + centre)
        }),
    }
    if let Some(res) = resampler {
        res.run(pending, false);
    }
}
