//! The play queue: order, shuffle, repeat. Pure data, no I/O.

use serde::{Deserialize, Serialize};
use ytm_core::Track;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Repeat::All,
            2 => Repeat::One,
            _ => Repeat::Off,
        }
    }
    pub fn as_u8(self) -> u8 {
        match self {
            Repeat::Off => 0,
            Repeat::All => 1,
            Repeat::One => 2,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    /// Unique per queue entry, so the same song twice is still two entries.
    pub uid: u64,
    pub track: Track,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PlayQueue {
    entries: Vec<Entry>,
    current: Option<usize>,
    next_uid: u64,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// Order before shuffling, to restore it.
    original: Option<Vec<u64>>,
    /// The playlist the queue came from, for loading more songs.
    pub playlist_id: Option<String>,
    pub continuation: Option<String>,
    /// Shown above the queue: "Album name", "Radio", …
    pub source: String,
    seed: u64,
}

impl PlayQueue {
    pub fn new() -> Self {
        Self { next_uid: 1, seed: 0x9E37_79B9_7F4A_7C15, ..Default::default() }
    }

    fn entry(&mut self, track: Track) -> Entry {
        let uid = self.next_uid;
        self.next_uid += 1;
        Entry { uid, track }
    }

    fn random(&mut self) -> u64 {
        // xorshift64*: plenty for shuffling a queue.
        self.seed ^= self.seed >> 12;
        self.seed ^= self.seed << 25;
        self.seed ^= self.seed >> 27;
        self.seed.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn reseed(&mut self, seed: u64) {
        self.seed = seed | 1;
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    pub fn current(&self) -> Option<&Entry> {
        self.current.and_then(|i| self.entries.get(i))
    }

    pub fn get(&self, index: usize) -> Option<&Entry> {
        self.entries.get(index)
    }

    pub fn index_of(&self, uid: u64) -> Option<usize> {
        self.entries.iter().position(|e| e.uid == uid)
    }

    /// Replaces the queue and makes `start` current.
    pub fn set(&mut self, tracks: Vec<Track>, start: usize, source: impl Into<String>, playlist_id: Option<String>) {
        self.entries = tracks.into_iter().map(|t| self.entry(t)).collect::<Vec<_>>();
        self.current = if self.entries.is_empty() { None } else { Some(start.min(self.entries.len() - 1)) };
        self.source = source.into();
        self.playlist_id = playlist_id;
        self.continuation = None;
        self.original = None;
        if self.shuffle {
            self.shuffle_rest();
        }
    }

    /// Replaces everything after the current song, e.g. with a radio.
    pub fn replace_upcoming(&mut self, tracks: Vec<Track>) {
        let keep = self.current.map(|i| i + 1).unwrap_or(0);
        self.entries.truncate(keep);
        let current_id = self.current().map(|e| e.track.video_id.clone());
        for track in tracks {
            if Some(&track.video_id) == current_id.as_ref() && self.entries.len() == keep {
                continue;
            }
            let entry = self.entry(track);
            self.entries.push(entry);
        }
        self.original = None;
        if self.shuffle {
            self.shuffle_rest();
        }
    }

    /// Replaces the current song's details (e.g. with a fuller copy) without changing its place.
    pub fn update_current(&mut self, track: Track) {
        if let Some(c) = self.current {
            if self.entries[c].track.video_id == track.video_id {
                self.entries[c].track = track;
            }
        }
    }

    pub fn append(&mut self, tracks: Vec<Track>) {
        for track in tracks {
            let entry = self.entry(track);
            self.entries.push(entry);
        }
        if self.current.is_none() && !self.entries.is_empty() {
            self.current = Some(0);
        }
    }

    pub fn insert_next(&mut self, tracks: Vec<Track>) {
        let at = self.current.map(|i| i + 1).unwrap_or(0);
        let new: Vec<Entry> = tracks.into_iter().map(|t| self.entry(t)).collect();
        self.entries.splice(at..at, new);
        if self.current.is_none() && !self.entries.is_empty() {
            self.current = Some(0);
        }
    }

    pub fn remove(&mut self, index: usize) -> Option<Entry> {
        if index >= self.entries.len() {
            return None;
        }
        let removed = self.entries.remove(index);
        self.current = match self.current {
            Some(c) if index < c => Some(c - 1),
            Some(c) if index == c => {
                if self.entries.is_empty() {
                    None
                } else {
                    Some(c.min(self.entries.len() - 1))
                }
            }
            other => other,
        };
        Some(removed)
    }

    /// Removes everything except the current song.
    pub fn clear_upcoming(&mut self) {
        match self.current {
            Some(c) => {
                let current = self.entries.remove(c);
                self.entries = vec![current];
                self.current = Some(0);
            }
            None => self.entries.clear(),
        }
        self.continuation = None;
    }

    pub fn jump(&mut self, index: usize) -> bool {
        if index < self.entries.len() {
            self.current = Some(index);
            true
        } else {
            false
        }
    }

    /// Index that plays after the current one. `user` is true for the Next
    /// button, which moves on even when one song repeats.
    pub fn next_index(&self, user: bool) -> Option<usize> {
        let current = self.current?;
        if self.repeat == Repeat::One && !user {
            return Some(current);
        }
        if current + 1 < self.entries.len() {
            Some(current + 1)
        } else if self.repeat != Repeat::Off && !self.entries.is_empty() {
            Some(0)
        } else {
            None
        }
    }

    pub fn previous_index(&self) -> Option<usize> {
        let current = self.current?;
        if current > 0 {
            Some(current - 1)
        } else if self.repeat == Repeat::All && !self.entries.is_empty() {
            Some(self.entries.len() - 1)
        } else {
            Some(0)
        }
    }

    /// Whether the queue is nearly over, so more songs should be loaded.
    pub fn running_low(&self) -> bool {
        self.current.is_some_and(|c| c + 3 >= self.entries.len())
    }

    fn shuffle_rest(&mut self) {
        if self.original.is_none() {
            self.original = Some(self.entries.iter().map(|e| e.uid).collect());
        }
        let start = self.current.map(|c| c + 1).unwrap_or(0);
        let n = self.entries.len();
        if n < start + 2 {
            return;
        }
        for i in (start + 1..n).rev() {
            let j = start + (self.random() as usize) % (i - start + 1);
            self.entries.swap(i, j);
        }
    }

    pub fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
        if on {
            self.shuffle_rest();
        } else if let Some(order) = self.original.take() {
            let current_uid = self.current().map(|e| e.uid);
            let mut entries = std::mem::take(&mut self.entries);
            let mut sorted: Vec<Entry> = Vec::with_capacity(entries.len());
            for uid in order {
                if let Some(pos) = entries.iter().position(|e| e.uid == uid) {
                    sorted.push(entries.remove(pos));
                }
            }
            // Songs added while shuffled keep their place at the end.
            sorted.extend(entries);
            self.entries = sorted;
            self.current = current_uid.and_then(|uid| self.index_of(uid));
        }
    }

    pub fn cycle_repeat(&mut self) -> Repeat {
        self.repeat = match self.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
        self.repeat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> Track {
        Track {
            video_id: id.into(),
            title: id.into(),
            artists: vec![],
            album: None,
            duration: Some(100),
            thumbnails: vec![],
            kind: None,
            set_video_id: None,
            playable: true,
            detail: None,
        }
    }

    fn ids(q: &PlayQueue) -> Vec<String> {
        q.entries().iter().map(|e| e.track.video_id.clone()).collect()
    }

    #[test]
    fn next_and_previous_follow_repeat() {
        let mut q = PlayQueue::new();
        q.set(vec![track("a"), track("b")], 1, "test", None);
        assert_eq!(q.next_index(false), None);
        q.repeat = Repeat::All;
        assert_eq!(q.next_index(false), Some(0));
        q.repeat = Repeat::One;
        assert_eq!(q.next_index(false), Some(1));
        assert_eq!(q.next_index(true), Some(0));
        assert_eq!(q.previous_index(), Some(0));
    }

    #[test]
    fn shuffle_keeps_the_current_song_and_restores_order() {
        let mut q = PlayQueue::new();
        let tracks: Vec<Track> = (0..20).map(|i| track(&i.to_string())).collect();
        q.set(tracks, 5, "test", None);
        let before = ids(&q);
        q.set_shuffle(true);
        assert_eq!(q.current().unwrap().track.video_id, "5");
        assert_eq!(&ids(&q)[..6], &before[..6]);
        assert_ne!(ids(&q), before);
        let mut sorted = ids(&q);
        sorted.sort();
        let mut expected = before.clone();
        expected.sort();
        assert_eq!(sorted, expected);
        q.jump(10);
        let now = q.current().unwrap().uid;
        q.set_shuffle(false);
        assert_eq!(ids(&q), before);
        assert_eq!(q.current().unwrap().uid, now);
    }

    #[test]
    fn insert_next_and_remove_keep_current() {
        let mut q = PlayQueue::new();
        q.set(vec![track("a"), track("b"), track("c")], 1, "test", None);
        q.insert_next(vec![track("x")]);
        assert_eq!(ids(&q), ["a", "b", "x", "c"]);
        q.remove(0);
        assert_eq!(q.current().unwrap().track.video_id, "b");
        q.remove(0);
        assert_eq!(q.current().unwrap().track.video_id, "x");
        q.clear_upcoming();
        assert_eq!(ids(&q), ["x"]);
    }

    #[test]
    fn radio_replaces_upcoming_without_repeating_the_current_song() {
        let mut q = PlayQueue::new();
        q.set(vec![track("a")], 0, "radio", None);
        q.replace_upcoming(vec![track("a"), track("b"), track("c")]);
        assert_eq!(ids(&q), ["a", "b", "c"]);
        assert!(q.running_low());
    }
}
