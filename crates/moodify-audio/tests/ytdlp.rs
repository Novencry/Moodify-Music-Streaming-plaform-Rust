//! Ports of tst_ytdlpquality, tst_cachecycle, tst_streamfirst,
//! tst_bundledtools (+ search-JSON parsing from tst_searchparse's subject
//! and the search-JSON half of tst_fuzz).

use moodify_audio::ytdlp::*;
use std::collections::HashSet;
use std::path::PathBuf;

#[test]
fn quality_maps_to_abr_bands() {
    assert_eq!(
        audio_format_for_quality(0),
        "bestaudio[ext=m4a]/bestaudio/best"
    );
    assert!(audio_format_for_quality(1).contains("abr<=64"));
    assert!(audio_format_for_quality(2).contains("abr<=128"));
    assert!(audio_format_for_quality(3).contains("abr<=192"));
    assert!(audio_format_for_quality(4).contains("abr>=192"));
    assert_eq!(audio_format_for_quality(-3), audio_format_for_quality(0));
    assert_eq!(audio_format_for_quality(99), audio_format_for_quality(4));
}

#[test]
fn cached_audio_meets_current_quality() {
    let id = "abc123";
    let pick = |files: &[&str], quality: i32| {
        let names: Vec<String> = files.iter().map(|s| s.to_string()).collect();
        pick_cached_audio(&names, id, quality_tier(quality))
    };
    assert_eq!(
        quality_tier(0),
        adaptive_tier_for_bandwidth(measured_bandwidth_bps())
    );
    assert_eq!(adaptive_tier_for_bandwidth(0.0), 3);
    assert_eq!(adaptive_tier_for_bandwidth((500 * 1024) as f64), 1);
    assert_eq!(adaptive_tier_for_bandwidth(1.5 * 1024.0 * 1024.0), 2);
    assert_eq!(adaptive_tier_for_bandwidth((4 * 1024 * 1024) as f64), 3);
    assert_eq!(adaptive_tier_for_bandwidth((20 * 1024 * 1024) as f64), 4);
    assert_eq!(audio_file_tag(2), "q2");

    assert_eq!(pick(&["abc123.q1.m4a"], 4), None);
    assert_eq!(
        pick(&["abc123.q4.m4a"], 1).as_deref(),
        Some("abc123.q4.m4a")
    );
    assert_eq!(
        pick(&["abc123.q2.m4a", "abc123.q3.webm"], 2).as_deref(),
        Some("abc123.q3.webm")
    );
    assert_eq!(pick(&["abc123.m4a"], 4).as_deref(), Some("abc123.m4a"));
    assert_eq!(
        pick(
            &[
                "abc123.q4.m4a.part",
                "abc123.q4.f251.webm",
                "abc123.video.avc.mp4",
                "abc123.f140.m4a",
                "abc1234.q4.m4a",
                "abc123.q4.m4a.ytdl",
            ],
            1
        ),
        None
    );
    assert_eq!(cache_id_for_file_name("abc123.q3.m4a"), id);
}

#[test]
fn search_match_rejects_different_versions() {
    let hit = |id: &str, seconds: f64| YtSearchCandidate::new(id, seconds);
    let expected = 210; // tolerance max(15s, 10%) = 21s
    assert_eq!(
        pick_search_match(
            &[hit("ext", 420.0), hit("good", 214.0), hit("live", 300.0)],
            expected
        ),
        1
    );
    assert_eq!(
        pick_search_match(&[hit("a", 225.0), hit("b", 210.0)], expected),
        0
    );
    assert_eq!(pick_search_match(&[hit("edge", 231.0)], expected), 0);
    assert_eq!(pick_search_match(&[hit("out", 232.0)], expected), -1);
    assert_eq!(pick_search_match(&[hit("edge", 189.0)], expected), 0);
    assert_eq!(pick_search_match(&[hit("out", 188.0)], expected), -1);
    assert_eq!(pick_search_match(&[hit("s", 75.0)], 60), 0);
    assert_eq!(pick_search_match(&[hit("s", 76.0)], 60), -1);
    assert_eq!(pick_search_match(&[hit("l", 1100.0)], 1000), 0);
    assert_eq!(pick_search_match(&[hit("l", 1101.0)], 1000), -1);
    assert_eq!(
        pick_search_match(&[hit("x", 420.0), hit("y", 90.0)], expected),
        -1
    );
    assert_eq!(
        pick_search_match(&[hit("none", 0.0), hit("good", 205.0)], expected),
        1
    );
    assert_eq!(
        pick_search_match(&[hit("none", 0.0), hit("ext", 420.0)], expected),
        0
    );
    assert_eq!(pick_search_match(&[hit("a", 999.0), hit("b", 10.0)], 0), 0);
    assert_eq!(pick_search_match(&[], 0), -1);
    assert_eq!(pick_search_match(&[], expected), -1);
}

#[test]
fn cache_cap_is_800_mib() {
    assert_eq!(MAX_CACHE_BYTES, 800 * 1024 * 1024);
}

#[test]
fn cache_id_from_file_name() {
    assert_eq!(cache_id_for_file_name("dQw4w9WgXcQ.m4a"), "dQw4w9WgXcQ");
    assert_eq!(cache_id_for_file_name("dQw4w9WgXcQ.webm"), "dQw4w9WgXcQ");
    assert_eq!(
        cache_id_for_file_name("dQw4w9WgXcQ.video.avc.mp4"),
        "dQw4w9WgXcQ"
    );
    assert_eq!(cache_id_for_file_name("dQw4w9WgXcQ"), "dQw4w9WgXcQ");
}

#[test]
fn all_played_decision() {
    let files: Vec<String> = ["aaa111.m4a", "bbb222.video.avc.mp4", "ccc333.opus"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let set = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
    assert!(!all_cache_files_played(&[], &set(&["aaa111"])));
    assert!(!all_cache_files_played(&files, &set(&[])));
    assert!(!all_cache_files_played(&files, &set(&["aaa111", "ccc333"])));
    assert!(!all_cache_files_played(
        &files,
        &set(&["aaa111", "bbb222", "zzz999"])
    ));
    assert!(all_cache_files_played(
        &files,
        &set(&["aaa111", "bbb222", "ccc333", "zzz999"])
    ));
}

#[test]
fn stream_url_parses_first_http_line() {
    assert_eq!(
        parse_stream_url(b"https://rr1---sn.googlevideo.com/videoplayback?expire=1&sig=x\n"),
        "https://rr1---sn.googlevideo.com/videoplayback?expire=1&sig=x"
    );
    assert_eq!(
        parse_stream_url(b"http://example.test/a.m4a\n"),
        "http://example.test/a.m4a"
    );
    assert_eq!(
        parse_stream_url(b"HTTPS://example.test/a.m4a"),
        "HTTPS://example.test/a.m4a"
    );
    let noisy = b"WARNING: unable to extract \xe2\x80\xa6\n  https://example.test/real.m4a  \nhttps://example.test/second.m4a\n";
    assert_eq!(parse_stream_url(noisy), "https://example.test/real.m4a");
    assert_eq!(
        parse_stream_url(b"noise\r\nhttps://example.test/crlf.m4a\r\n"),
        "https://example.test/crlf.m4a"
    );
    assert_eq!(parse_stream_url(b""), "");
    assert_eq!(parse_stream_url(b"ERROR: Video unavailable\n"), "");
    assert_eq!(parse_stream_url(b"\n\n  \n"), "");
    assert_eq!(parse_stream_url(b"ftp://example.test/a\n"), "");
    assert_eq!(
        parse_stream_url(b"see https://example.test/page for details\n"),
        ""
    );
}

#[test]
fn bundled_tools_prefer_managed_dir_and_env_wins() {
    let root = std::env::temp_dir().join(format!("moodify-tools-test-{}", std::process::id()));
    let local = root.join("LOCALAPPDATA");
    let tools = local.join("Moodify").join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("ffmpeg.exe"), "stub").unwrap();
    std::fs::write(tools.join("yt-dlp.exe"), "stub").unwrap();

    let env_map = |extra: &[(&str, String)]| {
        let mut map: Vec<(String, String)> = vec![
            ("LOCALAPPDATA".into(), local.to_string_lossy().into_owned()),
            ("PATH".into(), String::new()),
        ];
        map.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
        move |key: &str| map.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    };

    let app_dir = root.join("app");
    let found_ffmpeg = find_tool_in(
        env_map(&[]),
        "FFMPEG_PATH",
        "ffmpeg.exe",
        &app_dir,
        &["Gyan.FFmpeg"],
    );
    assert_eq!(found_ffmpeg, Some(tools.join("ffmpeg.exe")));
    let found_ytdlp = find_tool_in(
        env_map(&[]),
        "YTDLP_PATH",
        "yt-dlp.exe",
        &app_dir,
        &["yt-dlp.yt-dlp_"],
    );
    assert_eq!(found_ytdlp, Some(tools.join("yt-dlp.exe")));

    // Env override wins over the managed dir.
    let custom = root.join("custom-ffmpeg.exe");
    std::fs::write(&custom, "stub").unwrap();
    let found = find_tool_in(
        env_map(&[("FFMPEG_PATH", custom.to_string_lossy().into_owned())]),
        "FFMPEG_PATH",
        "ffmpeg.exe",
        &app_dir,
        &["Gyan.FFmpeg"],
    );
    assert_eq!(found, Some(custom));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn search_json_parses_entries_and_artwork() {
    let json = br#"{"entries":[{"id":"abc123","title":"One","duration":183,"uploader":"Artist - Topic","thumbnails":[{"url":"https://example.invalid/low.jpg"},{"url":"https://example.invalid/hqdefault.jpg"}]},{"id":"","title":"skip"},{"id":"def456","title":"Two","duration":97.9,"channel":"Chan","thumbnail":"https://example.invalid/t.jpg"}]}"#;
    let tracks = parse_search_json(json).expect("valid search json");
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].id, "abc123");
    assert_eq!(tracks[0].artist, "Artist");
    assert_eq!(tracks[0].duration_sec, 183);
    assert_eq!(
        tracks[0].artwork_url,
        "https://example.invalid/hqdefault.jpg"
    );
    assert_eq!(tracks[1].duration_sec, 97);
    assert_eq!(tracks[1].artist, "Chan");
    assert_eq!(tracks[1].artwork_url, "https://example.invalid/t.jpg");

    assert!(parse_search_json(b"not json").is_err());
    assert!(parse_search_json(b"[1,2]").is_err());
    assert_eq!(parse_search_json(br#"{"entries":[]}"#).unwrap().len(), 0);
}

// --- fuzz_search_json_never_crashes (from tst_fuzz, seeded) ----------------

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

fn random_bytes(rng: &mut Rng, max: usize) -> Vec<u8> {
    let size = rng.bounded(max + 1);
    (0..size).map(|_| (rng.next() & 0xFF) as u8).collect()
}

fn random_json_value(rng: &mut Rng, depth: i32) -> serde_json::Value {
    use serde_json::{Map, Value};
    let kinds = if depth > 0 { 7 } else { 5 };
    match rng.bounded(kinds) {
        0 => Value::Null,
        1 => Value::Bool(rng.coin()),
        2 => Value::from(rng.bounded(1_000_000) as i64),
        3 => Value::String(format!("s{}", rng.bounded(60))),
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
                obj.insert(
                    KEYS[rng.bounded(KEYS.len())].to_string(),
                    random_json_value(rng, depth - 1),
                );
            }
            Value::Object(obj)
        }
        _ => Value::Array(
            (0..rng.bounded(4))
                .map(|_| random_json_value(rng, depth - 1))
                .collect(),
        ),
    }
}

#[test]
fn search_json_never_crashes() {
    for seed in 1..=6u64 {
        let mut rng = Rng::new(seed);
        for _ in 0..500 {
            let payload = random_bytes(&mut rng, 4096);
            let _ = parse_search_json(&payload);
            if !payload.is_empty() {
                let cut = rng.bounded(payload.len());
                let _ = parse_search_json(&payload[..cut]);
            }
            let value = random_json_value(&mut rng, 3);
            let bytes = match &value {
                serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                    serde_json::to_vec(&value).unwrap_or_default()
                }
                _ => random_bytes(&mut rng, 64),
            };
            let _ = parse_search_json(&bytes);
        }
    }
}

#[test]
fn ffmpeg_and_download_args_shape() {
    let ff =
        moodify_audio::engine::build_ffmpeg_args("in.m4a", 1500, 2.0, true, Some(-14.0), 48_000);
    assert_eq!(ff[..4], ["-nostdin", "-hide_banner", "-loglevel", "info"]);
    assert!(ff.contains(&"-ss".to_string()) && ff.contains(&"1.500".to_string()));
    let af = ff
        .windows(2)
        .find(|w| w[0] == "-af")
        .map(|w| w[1].clone())
        .unwrap();
    assert!(af.contains("asetrate=") && af.contains("extrastereo=m=1.5"));
    assert!(af.contains("loudnorm=I=-14.0:TP=-1.5:LRA=11"));
    assert_eq!(ff.last().map(|s| s.as_str()), Some("pipe:1"));
    let dl = download_args("abc123", "out.%(ext)s", 2, false, true);
    assert_eq!(dl[0], "-f");
    assert!(dl.contains(&"--continue".to_string()));
    assert!(dl.contains(&"--sponsorblock-remove".to_string()));
    assert_eq!(dl.last().unwrap(), "https://www.youtube.com/watch?v=abc123");
    let video = download_args("abc123", "out.%(ext)s", 0, true, false);
    assert!(video.iter().any(|a| a.contains("vcodec^=avc")));
    assert!(video.contains(&"--merge-output-format".to_string()));
}

#[test]
fn tool_discovery_none_when_nothing_exists() {
    let root = PathBuf::from("definitely-not-here-moodify-test");
    let found = find_tool_in(
        |_| None,
        "YTDLP_PATH",
        "yt-dlp.exe",
        &root,
        &["yt-dlp.yt-dlp_"],
    );
    assert_eq!(found, None);
}
