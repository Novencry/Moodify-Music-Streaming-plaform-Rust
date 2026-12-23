//! Port of the play-history parts of tests/tst_fuzz.cpp: seeded random
//! bytes/JSON and bit-level mutations of a valid payload must never crash
//! the parser and must only ever yield tracks with non-empty titles.
//! (The yt-dlp search-JSON and lyrics-matcher fuzz cases land with their
//! Phase 3/4 parsers; cache-cycle helpers too.)

use moodify_core::parse_play_history_json;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(if seed != 0 {
            seed
        } else {
            0x9E37_79B9_7F4A_7C15
        })
    }
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as u32
    }
    fn bounded(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u32) as usize
        }
    }
    fn coin(&mut self) -> bool {
        self.next() & 1 != 0
    }
}

fn random_bytes(rng: &mut Rng, max_size: usize) -> Vec<u8> {
    let size = rng.bounded(max_size + 1);
    (0..size).map(|_| (rng.next() & 0xFF) as u8).collect()
}

fn random_string(rng: &mut Rng) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 ()[]{}<>\"'\\/:;,.!?-_+=*&^%$#@~\t\n\r";
    let size = rng.bounded(60);
    let mut bytes = Vec::with_capacity(size);
    for _ in 0..size {
        if rng.bounded(10) == 0 {
            bytes.push(0x80 | (rng.next() & 0x7F) as u8);
        } else {
            bytes.push(ALPHABET[rng.bounded(ALPHABET.len())]);
        }
    }
    // C++ feeds this through QString::fromUtf8 (lossy); the Rust parser
    // takes bytes and serde_json rejects invalid UTF-8 — same tolerance.
    String::from_utf8_lossy(&bytes).into_owned()
}

fn random_value(rng: &mut Rng, depth: i32) -> serde_json::Value {
    use serde_json::{Map, Value};
    let kinds = if depth > 0 { 7 } else { 5 };
    match rng.bounded(kinds) {
        0 => Value::Null,
        1 => Value::Bool(rng.coin()),
        2 => Value::from(rng.bounded(1_000_000) as i64),
        3 => Value::String(random_string(rng)),
        4 => Value::from(rng.next() as f64 / 1000.0),
        5 => {
            const KEYS: &[&str] = &[
                "id",
                "title",
                "url",
                "duration",
                "entries",
                "thumbnails",
                "uploader",
                "name",
                "artist",
                "source",
                "localFile",
            ];
            let mut obj = Map::new();
            for _ in 0..rng.bounded(4) {
                let key = KEYS[rng.bounded(KEYS.len())].to_string();
                obj.insert(key, random_value(rng, depth - 1));
            }
            Value::Object(obj)
        }
        _ => {
            let items: Vec<Value> = (0..rng.bounded(4))
                .map(|_| random_value(rng, depth - 1))
                .collect();
            Value::Array(items)
        }
    }
}

fn random_json(rng: &mut Rng) -> Vec<u8> {
    let value = random_value(rng, 3);
    match &value {
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            serde_json::to_vec(&value).unwrap_or_default()
        }
        _ => random_bytes(rng, 64),
    }
}

fn mutated(mut payload: Vec<u8>, rng: &mut Rng) -> Vec<u8> {
    const STRUCTURAL: &[u8] = b"{}[]\",:0123456789 ";
    let operations = 1 + rng.bounded(8);
    for _ in 0..operations {
        if payload.is_empty() {
            break;
        }
        match rng.bounded(4) {
            0 => {
                let cut = rng.bounded(payload.len());
                payload.truncate(cut);
            }
            1 => {
                let idx = rng.bounded(payload.len());
                payload[idx] ^= 1u8 << rng.bounded(8);
            }
            2 => {
                let idx = rng.bounded(payload.len() + 1);
                payload.insert(idx, (rng.next() & 0xFF) as u8);
            }
            _ => {
                let idx = rng.bounded(payload.len());
                payload[idx] = STRUCTURAL[rng.bounded(STRUCTURAL.len())];
            }
        }
    }
    payload
}

#[test]
fn play_history_json_never_crashes() {
    let mut rng = Rng::new(0x5EED);
    for _ in 0..1500 {
        let history = parse_play_history_json(&random_bytes(&mut rng, 4096), 60);
        for track in &history {
            assert!(
                !track.title.trim().is_empty(),
                "parser surfaced an empty-title track"
            );
        }
        let _ = parse_play_history_json(&random_json(&mut rng), 60);
    }
}

#[test]
fn valid_payload_mutations_never_crash() {
    let valid_history: &[u8] = br#"[{"title":"One","artist":"A","duration":183},{"title":"Two","artist":"B","duration":97}]"#;
    let mut rng = Rng::new(0x0B17_C0DE);
    for _ in 0..2000 {
        let history = parse_play_history_json(&mutated(valid_history.to_vec(), &mut rng), 60);
        for track in &history {
            assert!(!track.title.trim().is_empty());
        }
    }
}
