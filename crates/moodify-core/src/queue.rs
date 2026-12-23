//! Queue order, current position, shuffle bag and transport history.
//!
//! Port of `src/player/PlaybackQueue.*`. Pure index logic: no settings, no
//! I/O. Shuffle/repeat *settings* are passed in per call by the caller, as
//! in the C++.

use crate::track::Track;

/// Repeat modes. The integer values are persisted (`moodify/repeat`) and
/// are part of the on-disk format — do not renumber. The button cycles
/// Off -> One -> All -> Off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum RepeatMode {
    #[default]
    Off = 0,
    All = 1,
    One = 2,
}

impl RepeatMode {
    pub fn as_i32(self) -> i32 {
        self as i32
    }
    pub fn from_i32(value: i32) -> Self {
        match value {
            1 => RepeatMode::All,
            2 => RepeatMode::One,
            _ => RepeatMode::Off,
        }
    }
    pub fn cycle(self) -> Self {
        match self {
            RepeatMode::Off => RepeatMode::One,
            RepeatMode::One => RepeatMode::All,
            RepeatMode::All => RepeatMode::Off,
        }
    }
}

pub fn cycle_repeat_mode(mode: RepeatMode) -> RepeatMode {
    mode.cycle()
}

/// Small self-contained PRNG for the shuffle bag (xorshift64*). The C++
/// uses `QRandomGenerator::global()`; shuffle *order* is not persisted, so
/// only the permutation properties need to match.
struct Rng(u64);

impl Rng {
    fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Rng(seed ^ 0x2545_F491_4F6C_DD1D)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in [0, bound) like `QRandomGenerator::bounded`.
    fn bounded(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() % bound as u64) as usize
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlaybackQueue {
    queue: Vec<Track>,
    current_index: i32,
    shuffle_bag: Vec<i32>,
    navigation_history: Vec<i32>,
}

impl PlaybackQueue {
    pub fn new() -> Self {
        PlaybackQueue {
            queue: Vec::new(),
            current_index: -1,
            shuffle_bag: Vec::new(),
            navigation_history: Vec::new(),
        }
    }

    pub fn queue(&self) -> &[Track] {
        &self.queue
    }
    pub fn queue_mut(&mut self) -> &mut Vec<Track> {
        &mut self.queue
    }
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
    pub fn size(&self) -> i32 {
        self.queue.len() as i32
    }
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn has_current(&self) -> bool {
        self.current_index >= 0
    }
    pub fn current_index(&self) -> i32 {
        self.current_index
    }
    pub fn set_current_index(&mut self, index: i32) {
        self.current_index = index;
    }
    pub fn current_track(&self) -> Option<&Track> {
        if self.current_index >= 0 && (self.current_index as usize) < self.queue.len() {
            self.queue.get(self.current_index as usize)
        } else {
            None
        }
    }

    pub fn shuffle_bag(&self) -> &[i32] {
        &self.shuffle_bag
    }
    pub fn navigation_history(&self) -> &[i32] {
        &self.navigation_history
    }
    pub fn clear_navigation_history(&mut self) {
        self.navigation_history.clear();
    }
    pub fn clear_shuffle_bag(&mut self) {
        self.shuffle_bag.clear();
    }

    pub fn index_of_track(&self, track: &Track) -> i32 {
        for (i, t) in self.queue.iter().enumerate() {
            if t == track {
                return i as i32;
            }
        }
        -1
    }

    /// Adopts `context` as the queue when non-empty, then locates `track`
    /// in it (appending when absent). Returns the track's index.
    pub fn locate_track(&mut self, track: &Track, context: &[Track]) -> i32 {
        if !context.is_empty() {
            self.queue = context.to_vec();
        }
        let mut index = self.index_of_track(track);
        if index < 0 {
            self.queue.push(track.clone());
            index = self.queue.len() as i32 - 1;
        }
        index
    }

    /// Replaces the queue while keeping the currently loaded track current.
    /// When nothing is loaded the queue is simply replaced; when the current
    /// track is missing from the new queue it is prepended. Transport
    /// history is dropped and the shuffle bag rebuilt (shuffle) or cleared.
    pub fn set_queue(&mut self, tracks: &[Track], current_track: &Track, shuffle: bool) {
        let had_current = self.has_current();
        self.queue = tracks.to_vec();
        self.navigation_history.clear();
        if had_current {
            let mut index = self.index_of_track(current_track);
            if index < 0 {
                self.queue.insert(0, current_track.clone());
                index = 0;
            }
            self.current_index = index;
        }
        if shuffle {
            self.rebuild_shuffle_bag();
        } else {
            self.shuffle_bag.clear();
        }
    }

    /// Appends tracks; returns the first appended index or -1.
    pub fn append_tracks(&mut self, tracks: &[Track]) -> i32 {
        if tracks.is_empty() {
            return -1;
        }
        let first = self.queue.len() as i32;
        self.queue.extend(tracks.iter().cloned());
        first
    }

    /// Inserts immediately after the current track ("Play next"), remapping
    /// bag/history. Duplicates allowed. Returns the inserted index.
    pub fn insert_next(&mut self, track: &Track) -> i32 {
        let position = if self.current_index >= 0 {
            self.current_index + 1
        } else {
            self.queue.len() as i32
        };
        self.queue.insert(position as usize, track.clone());
        let remap = |indices: &mut [i32]| {
            for index in indices.iter_mut() {
                if *index >= position {
                    *index += 1;
                }
            }
        };
        let (bag, hist) = (&mut self.shuffle_bag, &mut self.navigation_history);
        remap(bag);
        remap(hist);
        position
    }

    /// Removes the track at `index`. Refuses invalid indices and the
    /// currently playing track. Returns the removed track on success.
    pub fn remove_at(&mut self, index: i32) -> Option<Track> {
        if index < 0 || index as usize >= self.queue.len() || index == self.current_index {
            return None;
        }
        let removed = self.queue.remove(index as usize);
        if index < self.current_index {
            self.current_index -= 1;
        }
        let remap = |indices: &mut Vec<i32>| {
            indices.retain(|e| *e != index);
            for entry in indices.iter_mut() {
                if *entry > index {
                    *entry -= 1;
                }
            }
        };
        remap(&mut self.shuffle_bag);
        remap(&mut self.navigation_history);
        Some(removed)
    }

    /// Moves the track at `from` to `to` (QVector::move semantics),
    /// remapping current/bag/history so they keep pointing at the same
    /// tracks. This is the drag-reorder operation: history and shuffle
    /// survive it.
    pub fn move_item(&mut self, from: i32, to: i32) -> bool {
        let len = self.queue.len() as i32;
        if from < 0 || from >= len || to < 0 || to >= len || from == to {
            return false;
        }
        let track = self.queue.remove(from as usize);
        self.queue.insert(to as usize, track);
        let remap = |index: i32| -> i32 {
            if index == from {
                to
            } else if from < to && index > from && index <= to {
                index - 1
            } else if from > to && index >= to && index < from {
                index + 1
            } else {
                index
            }
        };
        self.current_index = remap(self.current_index);
        for entry in self.shuffle_bag.iter_mut() {
            *entry = remap(*entry);
        }
        for entry in self.navigation_history.iter_mut() {
            *entry = remap(*entry);
        }
        true
    }

    pub fn record_current_in_navigation_history(&mut self) {
        if self.current_index < 0 {
            return;
        }
        self.navigation_history.push(self.current_index);
        while self.navigation_history.len() > 200 {
            self.navigation_history.remove(0);
        }
    }

    pub fn advance_to(&mut self, index: i32) -> bool {
        if index < 0 || index as usize >= self.queue.len() {
            return false;
        }
        if index != self.current_index {
            self.record_current_in_navigation_history();
        }
        self.current_index = index;
        true
    }

    /// Previous-track resolution: pops valid history entries first, then
    /// falls back to current-1 (wrapping under Repeat-All). Does not move
    /// the current index itself.
    pub fn take_previous_index(&mut self, repeat_all: bool) -> i32 {
        while let Some(index) = self.navigation_history.pop() {
            if index >= 0 && (index as usize) < self.queue.len() && index != self.current_index {
                return index;
            }
        }
        let mut previous = self.current_index - 1;
        if previous < 0 {
            if repeat_all {
                previous = self.queue.len() as i32 - 1;
            } else {
                return -1;
            }
        }
        previous
    }

    /// Next-track resolution. Under shuffle, draws from the bag (rebuilt
    /// when exhausted under Repeat-All). Otherwise steps forward,
    /// wrapping under Repeat-All. -1 when exhausted.
    pub fn pick_next_index(&mut self, shuffle: bool, repeat_all: bool) -> i32 {
        if self.queue.is_empty() {
            return -1;
        }
        if self.queue.len() == 1 {
            return if repeat_all { self.current_index } else { -1 };
        }
        if shuffle {
            while !self.shuffle_bag.is_empty() {
                let index = self.shuffle_bag.remove(0);
                if index >= 0 && (index as usize) < self.queue.len() && index != self.current_index
                {
                    return index;
                }
            }
            if repeat_all {
                self.rebuild_shuffle_bag();
                if !self.shuffle_bag.is_empty() {
                    return self.shuffle_bag.remove(0);
                }
            }
            return -1;
        }
        let mut index = self.current_index + 1;
        if index >= self.queue.len() as i32 {
            if repeat_all {
                index = 0;
            } else {
                return -1;
            }
        }
        index
    }

    /// Rebuilds the bag: every index except the current one, shuffled,
    /// with a best-effort pass avoiding the same artist twice in a row
    /// (also against the current track for the first pick).
    pub fn rebuild_shuffle_bag(&mut self) {
        self.shuffle_bag.clear();
        if self.queue.len() <= 1 {
            return;
        }
        let mut bag: Vec<i32> = (0..self.queue.len() as i32)
            .filter(|i| *i != self.current_index)
            .collect();
        let mut rng = Rng::new();
        for i in (1..bag.len()).rev() {
            let j = rng.bounded(i + 1);
            bag.swap(i, j);
        }
        let artist_at = |queue: &[Track], index: i32| -> String {
            queue
                .get(index as usize)
                .map(|t| crate::track::simplified(&t.artist).to_lowercase())
                .unwrap_or_default()
        };
        for i in 0..bag.len() {
            let previous = if i > 0 {
                artist_at(&self.queue, bag[i - 1])
            } else if self.current_index >= 0 {
                artist_at(&self.queue, self.current_index)
            } else {
                String::new()
            };
            if previous.is_empty() || artist_at(&self.queue, bag[i]) != previous {
                continue;
            }
            for j in (i + 1)..bag.len() {
                if artist_at(&self.queue, bag[j]) != previous {
                    bag.swap(i, j);
                    break;
                }
            }
        }
        self.shuffle_bag = bag;
    }

    /// The next `count` indices playback would visit (prefetch lookahead).
    pub fn upcoming_indices(&self, shuffle: bool, repeat_all: bool, count: i32) -> Vec<i32> {
        let mut upcoming = Vec::new();
        if count <= 0 || self.queue.is_empty() {
            return upcoming;
        }
        if shuffle && !self.shuffle_bag.is_empty() {
            return self
                .shuffle_bag
                .iter()
                .take(count as usize)
                .copied()
                .collect();
        }
        let len = self.queue.len() as i32;
        let mut offset = 1;
        while offset < len && (upcoming.len() as i32) < count {
            let mut index = self.current_index + offset;
            if index >= len {
                if !repeat_all {
                    break;
                }
                index %= len;
            }
            upcoming.push(index);
            offset += 1;
        }
        upcoming
    }
}
