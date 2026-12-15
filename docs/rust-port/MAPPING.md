# Moodify C++ → Rust PORT MAPPING (Phase 0)

> Branch: `rust-port` · Workspace: `./rust/` · Spec source: this repo at
> `main` (read-only; no C++ files are modified by the port).
> Method: mechanical extraction from `src/` (232 files, 59,110 lines of
> C++/headers counted 2026-12-15), `docs/ARCHITECTURE.md`, `CMakeLists.txt`,
> a **copy** of the user's real `moodify.db` / `listening-stats.db`
> (schema + row counts only), registry key *names* under
> `HKCU\Software\MusicPlayer\MusicPlayer` (values never inventoried here),
> and the 34 `tests/tst_*.cpp` suites.

Locked stack (see task brief): `rust-glass` pinned in Cargo.lock, tokio,
reqwest+rustls, rusqlite (bundled SQLite), symphonia + cpal, lofty, zip,
feed-rs, tokio-tungstenite, windows crate, rquickjs/boa deferred behind
provider traits. Target crates:

```
rust/
├─ Cargo.toml            workspace (release profile, lto = thin like C++)
├─ crates/
│  ├─ moodify-core       Track/PlaybackQueue/PlayHistory + pure logic (no UI, no I/O servers)
│  ├─ moodify-storage    rusqlite LocalLibrary, JSON stores, DPAPI SecureTokenStore,
│  │                     settings (registry), backup/zip, share links
│  ├─ moodify-audio      cpal engine, symphonia decode, DSP, resolver, YtDlp subprocess
│  ├─ moodify-clients    reqwest clients (YouTube/Spotify/Jamendo/Deezer/Radio/iTunes/
│  │                     MusicBrainz/charts/lyrics/podcasts/Discord/Together/Groq/…)
│  └─ moodify-ui         rust-glass App (AppContext replacement), tokio→UI waker bridge
└─ src/main.rs           composition root (replaces main()/AppContext wiring)
```

Note: an earlier big-bang prototype exists outside the repo at
`D:\MoodifyRustGlass`. Per the locked plan it is **not** the port — Phase 0
starts clean in `./rust/` and nothing from the prototype is carried over
without re-deriving it from the C++ spec here.

---

## 1. C++ file → Rust module map

### `src/app/` (10 files) → `moodify-ui` shell + `src/main.rs`

| C++ | Contents | Rust |
|---|---|---|
| `main.cpp` | single-instance, arg sanitising, crash handler, `AppContext` build, `QSettings` language/fontScale | `src/main.rs` composition root; `moodify-ui` boot |
| `MainWindow.*` (+`_navigation`, `_window`) | shell: splitter (sidebar 280 / center / right 340), stack of pages, tray, snap, mini-player hooks | `moodify-ui::shell` (frameless winit work, Phase 6) |
| `Backend.*` | service facade holding every client | `moodify-ui::app::Backend` struct fields (owned, no singletons) |
| `AppContext.h` | bundle: Backend, PlayerController, Navigation, ArtworkCache, TrackRegistry, SampleData, SavedLibrary, LocalLibrary, UserProfile | the single owned `App` struct in `moodify-ui` |
| `IntroSplash.*` | first-run splash (`moodify/introSeen`) | `moodify-ui::shell::intro` (Phase 5 polish) |

### `src/data/` (10 files) → `moodify-core` (+ `moodify-storage` for persistence)

| C++ | Contents | Rust |
|---|---|---|
| `Track.h/.cpp` | `Track`, `enum TrackSource`, `enum TrackVariant` (classification) | `moodify-core::track` |
| `Navigation.*` | navigation signals (page routing) | `moodify-core::navigation` (typed messages) |
| `SavedLibrary.*` | `SavedAlbum/SavedPlaylist` JSON store | `moodify-storage::saved_library` |
| `SampleData.*` | demo catalogues when signed out | `moodify-core::sample_data` |
| `TrackRegistry.*` | id→Track registry | `moodify-core::registry` |

### `src/player/` (28 files) → `moodify-core` (pure) + `moodify-audio`

| C++ | Contents | Rust |
|---|---|---|
| `PlaybackQueue.*` | queue/shuffle/repeat/history index logic, `RepeatMode` | `moodify-core::queue` (Phase 1; port `tst_playbackqueue`) |
| `PlayHistoryStore.*` | `play-history.json` | `moodify-core::history` + storage IO |
| `PlaybackSessionStore.*` | session restore (`playback-session.json`) | `moodify-storage::session` |
| `PlayerController.*` (+`_autoplay`,`_persistence`,`_prefetch`,`_radio`,`_control`,`_audio`,`_dsp`,`_ffmpeg`) | orchestration: play/pause/next/prev/seek/volume, skip-on-failure (stop after 5), prefetch ×3, autoplay, radio hookup | `moodify-audio::controller` + core queue; UI never touches transport |
| `Player.*` | Qt Multimedia ⇄ FFmpeg DSP pipeline; settings `audio/*`, `eq/*` | `moodify-audio::engine` (cpal) |
| `DspEngine.*` | decode thread: ffmpeg subprocess → 10-band peaking EQ → sink; generation-tagged signals | `moodify-audio::dsp` (Phase 3; port `tst_dspengine`) |
| `YtDlp.*` | discovery, `-g` stream, download/cache, quality tiers, cache cycle | `moodify-audio::ytdlp` (subprocess, args verbatim §5) |
| `SpotifyTrackResolver.*` | Spotify page metadata → YouTube search match, length check, `spotify-matches.json` | `moodify-audio::resolver` + `moodify-clients::spotify_match` |
| `RadioBuilder.*` | radio queue building from preferences | `moodify-core::radio` |

### `src/services/` (95 files) → `moodify-clients` (+ storage pieces)

| C++ group | Files (representative) | Rust |
|---|---|---|
| Library DB | `LocalLibrary.*` | `moodify-storage::library` (rusqlite, §3) |
| Secrets | `SecureTokenStore.*` | `moodify-storage::secrets` (DPAPI, §7) |
| Spotify | `SpotifyClient.*` (+`_browse`,`_library`,`_search`), `SpotifyClient_p.h` | `moodify-clients::spotify` (PKCE §8) |
| YouTube | `YouTubeClient.*` | `moodify-clients::youtube` (OAuth §8) |
| Search/catalog | `AlbumClient`, `DeezerAlbumClient`, `MetadataClient`, `MusicBrainzClient`, `CountryChartClient`, `CountryChartsManager`, `JamendoClient`, `RadioBrowserClient`, `RecommendationClient` | `moodify-clients::{albums,metadata,jamendo,radio_browser,charts,recommend}` |
| Lyrics | `LyricsClient.*` (+providers a/b), `LyricaClient` | `moodify-clients::lyrics` race (§9) |
| Podcasts | `PodcastClient`, `PodcastRss` | `moodify-clients::podcasts` (feed-rs) |
| Playback-adjacent | `DownloadManager`, `LocalFileImporter`, `AudioFeatures`, `ListeningStats`, `PlayHistoryStore` (in player/) | `moodify-audio::downloads`, `moodify-storage::import/stats`, `moodify-core::features` |
| DJ/AI | `AiClient`, `DjNarration`, `DjSession`, `PersonalMixes`, `ReleaseRadar`, `WrappedStats` | `moodify-clients::groq`, `moodify-core::{dj,mixes,wrapped}` |
| Social/remote | `DiscordRichPresence`, `TogetherClient`, `TogetherSession`, `ScrobbleClient` | `moodify-clients::{discord,together,scrobble}` (Phase 4/6) |
| System | `BackupService`, `DiagnosticsReporter`, `NotificationService`, `WindowsToastNotifier`, `MediaControls` (SMTC), `UpdateChecker`, `ZipArchive`, `PlaylistShare`, `TagEditor`, `YtDlp` (player/), `ArchModuleManager` | `moodify-storage::backup`, `moodify-clients::diagnostics/updates`, `moodify-ui` OS integration (Phase 6) |
| Artwork | `ArtworkCache`, `DeezerAlbumClient` covers | `moodify-clients::artwork` + UI texture upload |

### `src/pages/` (26) + `src/panels/` (11) + `src/widgets/` (46) + `src/theme/` (6) → `moodify-ui`

| C++ | Rust (`moodify-ui::`) |
|---|---|
| pages: Home, Search (+SearchArtists), Playlist, Artist, Podcasts, Profile, Settings, Lyrics (+paint/sync), Equalizer, FullscreenPlayer, Wrapped | `pages::{home,search,playlist,artist,podcasts,profile,settings,lyrics,eq,fullscreen,wrapped}` |
| panels: TitleBar, LibrarySidebar (+actions/library), NowPlayingPanel, PlayerBar | `panels::{titlebar,sidebar,now_playing,player_bar}` |
| widgets: CoverWidget, MediaCard/BrowseTile/QuickPickCard, TrackRow/TableView/Delegate, SegmentButton/SegmentedTrack, ToggleSwitch, Avatar, MiniPlayer, ModalDialog, TogetherDialog, LocalTagDialog, UpdateDialog, loaders (Bars/Candle/Wave) | `widgets::{cover,cards,track_table,segmented,toggle,avatar,loaders,…}`; loaders + karaoke painter are **custom** (locked), the rest map to rust-glass built-ins (§10) |
| theme: `Theme.*` (+artwork, icons, style) | `theme::{tokens,icons,artwork_blur}` — Poppins embedded, icon SVG paths reused, motion timings locked in §10 |

### Tests (34 suites) → acceptance mapping

`tst_playbackqueue`→core queue · `tst_playhistory`→history+session ·
`tst_fuzz`→lyrics/history/ytdlp parsers · `tst_locallibrary`,
`tst_securetokenstore`, `tst_backup`, `tst_userprofile`→storage ·
`tst_dspengine`, `tst_streamfirst`, `tst_ytdlpquality`, `tst_cachecycle`,
`tst_downloads`, `tst_bundledtools`→audio · `tst_lyrics`, `tst_radio`,
`tst_radiobrowser`, `tst_releaseradar`, `tst_personalization`, `tst_ai`,
`tst_aiclient`, `tst_djsession`, `tst_podcasts`, `tst_notifications`,
`tst_spotifymatches`, `tst_searchartists`, `tst_searchparse`,
`tst_localimport`, `tst_tags`, `tst_listeningstats`→clients/core ·
`tst_appcontext`, `tst_accessibility`, `tst_toggletab`, `tst_dropdown`→UI.

Record status per suite in `docs/rust-port/PARITY.md` as phases land.

---

## 2. Track model (from `src/data/Track.h`, verified by JSON stores)

Fields seen across stores: `id` (Spotify base62 / YouTube video id / local
path), `title`, `artist`, `album`, `albumId`, `durationSec`, `artworkUrl`,
`coverKey`, `color1`, `color2`, `explicit`, `genre`, `year`, `source`
(int enum `TrackSource`), plus variant classification (`TrackVariant`).
Rust core type mirrors these 1:1 (serde rename where JSON keys differ).

## 3. SQLite schema (copied DB, verified 2026-12-15)

`moodify.db` (user_version 0, WAL). Row counts on the dev machine:
podcast_episodes 2798, smart_tracks 205, liked_tracks 5, smart_playlists 8,
audio_features 3, taste_feedback 2, playlists/playlist_tracks/downloads/
folders 0, podcast_subscriptions 1.

```sql
CREATE TABLE folders (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL);
CREATE TABLE playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, folder_id INTEGER NOT NULL DEFAULT 0, cover_url TEXT NOT NULL DEFAULT '');
CREATE TABLE playlist_tracks (playlist_id INTEGER NOT NULL, position INTEGER NOT NULL, external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, added_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (playlist_id, position));
CREATE TABLE liked_tracks (external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, liked_at INTEGER NOT NULL);
CREATE INDEX idx_liked_title_artist ON liked_tracks(title COLLATE NOCASE, artist COLLATE NOCASE);
CREATE TABLE downloads (track_key TEXT PRIMARY KEY, external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, playlist_id INTEGER NOT NULL DEFAULT 0, downloaded_at INTEGER NOT NULL);
CREATE TABLE taste_feedback (kind TEXT NOT NULL, key TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (kind, key));
CREATE TABLE audio_features (track_key TEXT PRIMARY KEY, energy REAL NOT NULL DEFAULT 0, tempo_bpm REAL NOT NULL DEFAULT 0, centroid_hz REAL NOT NULL DEFAULT 0, zero_crossing_rate REAL NOT NULL DEFAULT 0, analyzed_at INTEGER NOT NULL DEFAULT 0);
CREATE TABLE podcast_subscriptions (feed_url TEXT PRIMARY KEY, title TEXT, artwork_url TEXT, auto_download INTEGER NOT NULL DEFAULT 0, last_checked INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL);
CREATE TABLE podcast_episodes (feed_url TEXT NOT NULL, guid TEXT NOT NULL, title TEXT, audio_url TEXT, duration_sec INTEGER NOT NULL DEFAULT 0, published_at INTEGER NOT NULL DEFAULT 0, local_file TEXT, resume_ms INTEGER NOT NULL DEFAULT 0, finished INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (feed_url, guid));
CREATE TABLE smart_playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, kind TEXT NOT NULL, params TEXT, generated_at INTEGER NOT NULL, UNIQUE (name, kind));
CREATE TABLE smart_tracks (smart_id INTEGER NOT NULL, position INTEGER NOT NULL, external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, PRIMARY KEY (smart_id, position));
CREATE INDEX idx_playlists_folder ON playlists(folder_id);
-- migrations in code: ALTER playlists ADD folder_id / cover_url,
-- ALTER playlist_tracks ADD added_at (idempotent, column-checked)
```

`listening-stats.db` (separate file, WAL; 1540 plays on dev machine):

```sql
CREATE TABLE plays (id INTEGER PRIMARY KEY AUTOINCREMENT, track_key TEXT NOT NULL, title TEXT, artist TEXT, album TEXT, started_at INTEGER NOT NULL, duration_sec INTEGER NOT NULL DEFAULT 0, completed INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0, listened_sec INTEGER NOT NULL DEFAULT 0, artwork_url TEXT, cover_key TEXT);
CREATE INDEX idx_plays_artist ON plays(artist);
CREATE INDEX idx_plays_artist_lower ON plays(lower(artist));
CREATE INDEX idx_plays_track_key ON plays(track_key);
```

## 4. JSON stores (shapes verified from real files; values not inventoried)

| File (in AppData dir) | Shape | Store |
|---|---|---|
| `play-history.json` | array of Track objects (60 on dev machine) | PlayHistoryStore |
| `playback-session.json` | `{version, queue[], currentIndex, positionMs}` | PlaybackSessionStore |
| `spotify-matches.json` | map spotifyId → `{v: videoId, t: title, d: durationSec}` (327) | SpotifyTrackResolver |
| `lyrics-cache.json` | map `"artist|title"` → `{format:int, provider, text}` (193) | LyricsClient |
| `metadata-cache.json` | map `"artist|title"` → `{title, artist, album, year, genre, artworkUrl}` (442) | MetadataClient |
| `profile.json` | `{displayName, spotifyName, avatarPath, bio, createdAt}` | UserProfile |
| `favorites.json`, `feed_cache.json`, `stats.json` | library/podcast/stats caches | SavedLibrary / PodcastClient / ListeningStats |
| `.moodify-playlist.json` | playlist-share payload next to files | PlaylistShare |

## 5. yt-dlp contract (verbatim from `src/player/YtDlp.cpp`)

**Discovery order** (`findExecutable`): `$YTDLP_PATH` → updater-managed
`%LOCALAPPDATA%\Moodify\tools\yt-dlp.exe` → PATH → WinGet Links → Scoop
shims → Chocolatey → app dir → WinGet Packages `yt-dlp.yt-dlp_*\yt-dlp.exe`.

**Stream (progressive, first):**
```
yt-dlp -g -f <audioFormatForQuality> --no-warnings --no-playlist \
       https://www.youtube.com/watch?v=<id>        (30 s timeout, then kill+fallback)
```

**Download (cache-fill / explicit):**
```
yt-dlp -f <fmt> --no-playlist --no-warnings --newline --continue \
       [--sponsorblock-remove sponsor,intro,outro,selfpromo,interaction]  (if youtube/sponsorBlockRemove)
       -o <template> https://www.youtube.com/watch?v=<id>
```
Video selector (music video): `bv*[height<=720][ext=mp4][vcodec^=avc]+ba[ext=m4a]/b[height<=720][ext=mp4][vcodec^=avc]/bv*[height<=480]…/best[height<=720][vcodec^=avc]`, `--merge-output-format mp4`.

**Quality tiers** (`audioFormatForQuality`, settings index 0 Auto · 1 Low ·
2 Normal · 3 High · 4 Very High):

| idx | selector |
|---|---|
| 0 | `bestaudio[ext=m4a]/bestaudio/best` |
| 1 | `bestaudio[abr<=64][ext=m4a]/bestaudio[abr<=64]/bestaudio[abr<=96]/bestaudio/best` |
| 2 | `bestaudio[abr<=128][ext=m4a]/bestaudio[abr<=128]/bestaudio/best` |
| 3 | `bestaudio[abr<=192][ext=m4a]/bestaudio[abr<=192]/bestaudio[ext=m4a]/bestaudio/best` |
| 4 | `bestaudio[ext=m4a][abr>=192]/bestaudio[ext=m4a]/bestaudio/best` |

Cached file naming: `<id>.q<tier>.<ext>` (tier 1–4; reused when cached tier
≥ setting; untagged legacy files always reused). Auto tier from measured
bandwidth EMA (`adaptiveTierForBandwidth`). Cache dir =
`CacheLocation/audio` (`%LOCALAPPDATA%\MusicPlayer\MusicPlayer\cache\audio`),
**800 MiB hard cap → whole cache cleared and refilled** (locked files
survive); same restart when every cached song has been played
(`notePlayed` cycle). Power-throttling disabled for yt-dlp children.

## 6. FFmpeg / DSP contract (verbatim)

Pipeline trigger (`Player::shouldUseDspPipeline`): not video mode, not
bit-perfect, ffmpeg present, and (EBU R128 on) ∨ (pitch ≠ 0) ∨ (spatial on)
∨ (EQ on ∧ ¬systemEq ∧ (|preamp| ≥ 0.05 ∨ any |band gain| ≥ 0.05)).

FFmpeg argv builder:
```
ffmpeg -nostdin -hide_banner -loglevel info [-ss <startSec.f3>] -i <path> -vn
       [-af <filters>] -f f32le -ac 2 -ar 48000 pipe:1
```
Filters (only these ever enter `-af`):
- pitch: `asetrate=<48000·2^(semi/12)>,aresample=48000,atempo=<2^(−semi/12)>`
- spatial: `extrastereo=m=1.5`
- loudness: `loudnorm=I=<target LUFS, 1dp>:TP=-1.5:LRA=11`

In-process EQ (`DspEngine`, decode thread): 10 peaking biquads, Q = 1.41,
freqs `31 62 125 250 500 1000 2000 4000 8000 16000` Hz @ 48 kHz stereo f32;
`DspMix { gain (volume%), preampGain = 10^(dB/20) gated by eqEnabled/!systemEq,
applyEq, crossfade (default 3000 ms), eq[10] }`. Generation-tagged sink;
progress metrics ≤512 frames every 20 ms for the visualizer. Settings keys:
`eq/enabled`, `eq/preamp`, `eq/band0..9`, `audio/ebuR128`, `audio/bitPerfect`,
`audio/systemEq`, `audio/spatialAudio`, `audio/pitchSemitones`,
`audio/loudnessTarget`, `audio/outputDevice`.

Rust Phase 3 keeps an ffmpeg-subprocess pipeline with these exact args
first (parity), then swaps EQ/crossfade to pure-Rust cpal DSP once
`tst_dspengine` passes.

## 7. Settings, secrets, data locations (verified on this machine)

- Org/app: `MusicPlayer`/`MusicPlayer` (profile variants `MusicPlayer-<profile>`).
  QSettings on Windows = registry `HKCU\Software\MusicPlayer\MusicPlayer\…`.
- AppData (`%APPDATA%\MusicPlayer\MusicPlayer\`): `moodify.db`,
  `listening-stats.db`, all JSON stores above, `podcasts/` downloads.
- Cache (`%LOCALAPPDATA%\MusicPlayer\MusicPlayer\`): `cache/audio` (yt-dlp),
  `cache/` artwork, `modules/` (.arch), `diagnostics-outbox/`.
- Secrets: `SecureTokenStore` — value = `"dpapi1:" + base64(CryptProtectData(utf8, desc "Moodify", CRYPTPROTECT_UI_FORBIDDEN))`;
  legacy `"plain1:…"` migrated on first read. Client IDs/URLs stay plain.
  Keys: `spotify/accessToken|refreshToken`, `youtube/accessToken|refreshToken`,
  `discord/accessToken|refreshToken`, `moodify/ai/apiKey`,
  `moodify/lyrica/apiKey`, `moodify/scrobble/listenbrainzToken`, `moodify/together/token`.
- QSettings keys in code (97 slash-keys extracted; full list in the Phase-0
  worknotes). Groups: `spotify/*`, `youtube/*`, `discord/*`, `eq/*`,
  `audio/*`, `moodify/settings/*` (streamFirst, streamingQuality,
  crossfadeSeconds, volumeLevel, autoplay, automix, automix…),
  `moodify/{language,fontScale,themeMode,offlineOnly,muted,volume,shuffle,repeat,…}`,
  `moodify/notifications/*`, `moodify/diagnostics/*`, `moodify/ai/*`,
  `moodify/lyrica/*`, `moodify/together/*`, `moodify/jamendo/clientId`,
  `moodify/scrobble/*`.

**DECISION (docs/rust-port/DECISIONS.md):** read legacy registry keys and
DPAPI blobs in place; write new settings back to the *same* registry
location so C++ and Rust builds interoperate during transition.

## 8. Auth flows (verbatim)

| Service | Flow | Redirect | Scopes / notes |
|---|---|---|---|
| Spotify (`SpotifyClient_p.h`) | PKCE S256, loopback QTcpServer 127.0.0.1:8888, verifier 64 chars, token POST `client_id` in body (no secret) | `http://127.0.0.1:8888/callback` | `user-read-private playlist-read-private playlist-read-collaborative user-library-read user-top-read user-read-recently-played user-follow-read user-read-email user-library-modify playlist-modify-public playlist-modify-private`. Client ID source order: QSettings `spotify/clientId` → env `SPOTIFY_CLIENT_ID`. 32-hex validation, invalid ID cleared. Refresh: `grant_type=refresh_token` + `client_id`; 400/401 clears tokens, network errors keep them. Rust adds playback-state/`streaming` scopes for librespot. |
| YouTube (`YouTubeClient.cpp`) | PKCE loopback | `http://127.0.0.1:8889/callback` | `https://www.googleapis.com/auth/youtube.readonly`; id/secret from settings/env. |
| Discord (`DiscordRichPresence`) | PKCE custom scheme `discord-<applicationId>:/authorize/callback`, protocol handler registered per-app-id; default application id baked in code (`kDefaultApplicationId`), overridable via `discord/applicationId` | custom scheme | Local-socket IPC rich presence + OAuth token endpoints `discord.com/api/oauth2/token`, `/api/v10/users/@me`. |

## 9. Resolver + lyrics (verbatim order)

Resolver (first hit wins): local/downloaded file → audio cache
(resumable `.part`, tier-checked, 800 MiB cycle) → `.arch` providers →
yt-dlp `-g` progressive stream at settings quality → yt-dlp download/
cache-fill. Stream URLs never persisted. Prefetch next 3 silently
(off-thread). Failure policy: while playing skip failed song, stop after
5 consecutive failures; while paused Play retries the load.

Spotify matching (`SpotifyTrackResolver`): read Spotify page
title/artist/length → yt-dlp search `"artist - title audio"` → top 3 →
reject length mismatch (>15 s or >10%) → remember in
`spotify-matches.json` (`{v,t,d}`), forget on “Wrong song? Find another
match”, import caps at 100 songs without login.

Lyrics race (`LyricsClient` + providers): YouLyPlus TTML/word-timed
(`lrc.red/s/<id>.ttml`, `lyricsplus.*`), YouTube subtitles, synced
providers (LRCLIB, Kugou, SimpMusic, BetterLyrics, Paxsenix, Unison,
Megalobiz…), `lyrics.ovh` plain-text last resort; results cached in
`lyrics-cache.json` `{format:int, provider, text}`. Word-level karaoke
sweep is a **custom** rust-glass painter (locked). Unsynced lines never seek.

## 10. Widget coverage (needed → rust-glass) — spike verdicts

| Needed widget | Verdict |
|---|---|
| Glass panels / player bar / cards | built-in `Panel` — **spike-verified** (capsule player bar over blurred backdrop in snapshot) |
| Nav list / sidebar rows | built-in `nav_list` available (Phase 5) |
| Settings rows | built-in `SettingsRow` (Phase 5) |
| Track table (virtualized) | built-in `ScrollArea::show_rows` — **spike-verified** (10,000 rows, only visible range laid out) |
| Reorderable queue (move semantics) | built-in `ui.reorder` — compiled + rendered; drag interaction pending a manual windowed check (code only) |
| Menus / context menu | built-in `MenuButton`/`context_menu` — compiled + trigger rendered; right-click pending manual check (code only) |
| Modal / sheet / toast | built-ins `modal`/`sheet`/`alert`/`toast` (Phase 5/6) |
| Segmented control | built-in `Segmented`/`TabBar` |
| Switch / slider / text field / scroll / image | built-ins — **spike-verified** (search field, seek/volume/EQ sliders, page scroll) |
| Karaoke lyric painter | **custom** (locked) — masked fill-sweep proof implemented in spike (code only, below fold) |
| EQ graph/bars + loaders (Bars/Candle/Wave) | **custom** painting over built-in sliders |
| Cover art tiles | custom composition over built-in `Image` (texture upload verified) |
| Blurred-artwork backdrop crossfade (1000 ms) | **custom** (Phase 5: pre-blurred thumbnails + crossfade timer) |

**No BLOCKER.** Every load-bearing widget is either a rust-glass built-in
or one of the locked custom widgets.

## 11. Spike exit criteria & status — DONE (2026-12-15)

Workspace: `./rust/` on branch `rust-port`; rust-glass pinned `=0.4.0`
(Cargo.lock). Gate at phase end: `cargo fmt --check` clean,
`cargo clippy --workspace --all-targets -- -D warnings` clean,
`cargo test --workspace` green, `cargo build` green.

| Exit criterion | Evidence |
|---|---|
| Glass panel + player-bar mock over blurred artwork | `--snapshot` headless render (1440×900): capsule glass bar with cover/transport/sliders over blurred generated artwork; GPU quality reported **Full** |
| Virtualized 10k-row track table | same snapshot: `show_rows` renders only the visible range of 10,000 rows |
| Search text field (typing, IME, clear) | built-in search field rendered; interactive typing/IME is the widget's own path (code only in spike) |
| Context menu | compiled + rendered trigger; right-click drive pending manual check |
| Drag-reorder list (queue move semantics) | `ui.reorder` compiled + items rendered; drag pending manual check |
| Seek/volume/EQ sliders | rendered in player bar + EQ section |
| Custom karaoke lyric lines | masked-sweep custom painter implemented |
| Artwork textures | generated 512² texture via `ctx.add_image`, drawn + blurred |
| Embedded Poppins | `assets/fonts/poppins.ttf (repo)` (`ctx.text.add_font`, `sans="Poppins"`) |
| AccessKit smoke test | `--accesskit-check`: **PASS** — 33 nodes, all labelled; Volume slider + Search input present |
| Snapshot-render test | `--snapshot <png>` (headless, no window) — used for the screenshot above |
| Resize-while-playing audio (zero stutter) | `--audio-test` on a generated 20 s MP3 (symphonia→cpal): main thread blocked 800 ms mid-play, **max inter-callback gap 19.9 ms**, 2004 callbacks → PASS. Windowed spike also ran with `--audio` (resize manually) |
| rusqlite opens a COPY of the real `moodify.db` | `--db-check <copy>`: 11 tables, counts match §3, full scan of the 2,798-row table in ~2–9 ms |
| Integrated-GPU degraded behaviour | spike sets `Quality::Auto` and skips backdrop blur when quality drops below Full/Auto, announcing quality in the status line. Dev machine GPU is a discrete RX 7600 forced to Full in headless — **still to confirm on a plain integrated-GPU laptop in Phase 5** |

Phase 0 stops here. Phase 1 (pure core) starts only on approval.
