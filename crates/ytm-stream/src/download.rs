//! A song download that can be played while it is still arriving.
//!
//! The file is fetched as small ranged requests over a few connections at
//! once: YouTube slows each connection down, so parallel parts arrive much
//! faster than one long request. [`Reader`] reads the parts in order and,
//! when the part it needs has not arrived, waits for it and asks the
//! downloaders to fetch that part next (after a seek, for example).

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Size of one ranged request.
pub const PART: u64 = 256 * 1024;
/// Connections per song.
pub const CONNECTIONS: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Downloading {
        done: u64,
        total: u64,
    },
    /// Every byte arrived and the file was written to the cache.
    Saved,
    Failed(String),
}

struct State {
    data: Vec<u8>,
    arrived: Vec<bool>,
    taken: Vec<bool>,
    /// Where a waiting reader needs data, so that part is fetched first.
    wanted: u64,
    done: u64,
    error: Option<String>,
}

/// The bytes of one song as they arrive. Shared by the downloaders and any
/// number of readers.
pub struct Buffer {
    total: u64,
    state: Mutex<State>,
    changed: Condvar,
    status: tokio::sync::watch::Sender<Status>,
}

impl std::fmt::Debug for Buffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Buffer").field("total", &self.total).finish_non_exhaustive()
    }
}

impl Buffer {
    pub fn new(total: u64) -> Arc<Self> {
        let parts = total.div_ceil(PART) as usize;
        Arc::new(Self {
            total,
            state: Mutex::new(State {
                data: vec![0; total as usize],
                arrived: vec![false; parts],
                taken: vec![false; parts],
                wanted: 0,
                done: 0,
                error: None,
            }),
            changed: Condvar::new(),
            status: tokio::sync::watch::Sender::new(Status::Downloading { done: 0, total }),
        })
    }

    pub fn len(&self) -> u64 {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    pub fn parts(&self) -> usize {
        self.total.div_ceil(PART) as usize
    }

    /// Byte range of a part, end exclusive.
    pub fn range(&self, part: usize) -> (u64, u64) {
        let start = part as u64 * PART;
        (start, (start + PART).min(self.total))
    }

    /// A part nobody is fetching yet: first the ones a reader waits for,
    /// then the earliest.
    pub fn take_part(&self) -> Option<usize> {
        let mut state = self.state.lock().unwrap();
        if state.error.is_some() {
            return None;
        }
        let from = ((state.wanted / PART) as usize).min(state.taken.len());
        let part = (from..state.taken.len()).chain(0..from).find(|&i| !state.taken[i])?;
        state.taken[part] = true;
        Some(part)
    }

    /// Stores a part. Returns false when it has the wrong size.
    pub fn put(&self, part: usize, bytes: &[u8]) -> bool {
        let (start, end) = self.range(part);
        if bytes.len() as u64 != end - start {
            return false;
        }
        let done = {
            let mut state = self.state.lock().unwrap();
            if state.arrived[part] {
                return true;
            }
            state.data[start as usize..end as usize].copy_from_slice(bytes);
            state.arrived[part] = true;
            state.done += bytes.len() as u64;
            state.done
        };
        self.changed.notify_all();
        self.status.send_replace(Status::Downloading { done, total: self.total });
        true
    }

    pub fn fail(&self, error: String) {
        self.state.lock().unwrap().error.get_or_insert(error.clone());
        self.changed.notify_all();
        self.status.send_replace(Status::Failed(error));
    }

    pub fn is_complete(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.done == self.total
    }

    /// A copy of the whole file, once complete.
    pub fn contents(&self) -> Option<Vec<u8>> {
        let state = self.state.lock().unwrap();
        (state.done == self.total).then(|| state.data.clone())
    }

    /// Bytes arrived so far.
    pub fn done(&self) -> u64 {
        self.state.lock().unwrap().done
    }

    pub(crate) fn set_saved(&self) {
        self.status.send_replace(Status::Saved);
    }

    /// Waits until the file is saved or the download failed.
    pub async fn finished(&self) -> Status {
        let mut rx = self.status.subscribe();
        let result = rx.wait_for(|s| matches!(s, Status::Saved | Status::Failed(_))).await.map(|s| s.clone());
        result.unwrap_or_else(|_| Status::Failed("download stopped".into()))
    }

    pub fn reader(self: &Arc<Self>) -> Reader {
        Reader { buffer: self.clone(), position: 0 }
    }
}

/// Reads a [`Buffer`] from the start, waiting for parts that have not
/// arrived. Meant for a decoder thread.
pub struct Reader {
    buffer: Arc<Buffer>,
    position: u64,
}

impl Reader {
    pub fn len(&self) -> u64 {
        self.buffer.total
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.total == 0
    }
}

impl Read for Reader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let total = self.buffer.total;
        if self.position >= total || out.is_empty() {
            return Ok(0);
        }
        let part = (self.position / PART) as usize;
        let (_, end) = self.buffer.range(part);
        let mut state = self.buffer.state.lock().unwrap();
        loop {
            if state.arrived[part] {
                let n = out.len().min((end - self.position) as usize);
                let at = self.position as usize;
                out[..n].copy_from_slice(&state.data[at..at + n]);
                self.position += n as u64;
                return Ok(n);
            }
            if let Some(error) = &state.error {
                return Err(io::Error::other(error.clone()));
            }
            state.wanted = self.position;
            state = self.buffer.changed.wait_timeout(state, Duration::from_millis(500)).unwrap().0;
        }
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let total = self.buffer.total as i128;
        let target = match to {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(n) => total + n as i128,
            SeekFrom::Current(n) => self.position as i128 + n as i128,
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"));
        }
        self.position = target as u64;
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_waits_for_parts_and_steers_the_order() {
        let total = PART * 3 + 10;
        let source: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        let buffer = Buffer::new(total);
        assert_eq!(buffer.parts(), 4);
        let part = |i: usize| {
            let (s, e) = buffer.range(i);
            source[s as usize..e as usize].to_vec()
        };
        assert_eq!(buffer.take_part(), Some(0));
        assert!(buffer.put(0, &part(0)));
        assert!(!buffer.put(1, &[1, 2, 3]), "wrong size is refused");

        // A reader that jumps to the third part makes it the next one fetched.
        let mut reader = buffer.reader();
        reader.seek(SeekFrom::Start(PART * 2 + 5)).unwrap();
        let waiting = std::thread::spawn(move || {
            let mut got = vec![0u8; 4];
            reader.read_exact(&mut got).unwrap();
            got
        });
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(buffer.take_part(), Some(2));
        assert!(buffer.put(2, &part(2)));
        let at = (PART * 2 + 5) as usize;
        assert_eq!(waiting.join().unwrap(), source[at..at + 4]);

        assert_eq!(buffer.take_part(), Some(3));
        assert_eq!(buffer.take_part(), Some(1));
        assert_eq!(buffer.take_part(), None);
        assert!(buffer.put(1, &part(1)));
        assert!(!buffer.is_complete());
        assert!(buffer.put(3, &part(3)));
        assert!(buffer.is_complete());
        let mut all = Vec::new();
        buffer.reader().read_to_end(&mut all).unwrap();
        assert_eq!(all, source);
    }

    #[test]
    fn a_failed_download_ends_waiting_readers() {
        let buffer = Buffer::new(PART * 2);
        let mut reader = buffer.reader();
        let waiting = std::thread::spawn(move || reader.read(&mut [0u8; 8]).map_err(|e| e.to_string()));
        std::thread::sleep(Duration::from_millis(50));
        buffer.fail("refused".into());
        assert_eq!(waiting.join().unwrap(), Err("refused".into()));
        assert_eq!(buffer.take_part(), None);
    }
}
