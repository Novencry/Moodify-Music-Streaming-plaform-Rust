# Combined app: Rustify UI/engine + Moodify sources & DSP

Goal: stop porting Moodify's UI. Keep **Rustify's finished shell, player
engine and Spotify backend** (`crates/rustify`, `rustify-player`,
`rustify-core`, `rustify-audio`, vendored `rust-glass`), and graft
**Moodify's multi-source backend** (yt-dlp resolver/search, local files)
and **Moodify DSP features** (crossfade, loudnorm, pitch) onto it.

```
./
  Cargo.toml            workspace (Rustify's, + 3 grafted members)
  assets/               moodify.ico (exe icon) + Rustify UI assets
  vendor/rust-glass     Rustify's vendored UI framework (0.4.0)
  crates/
    rustify-proto/      ┐
    rustify-core/       │ copied from upstream Rustify
    rustify-audio/      │ (+ DSP graft, see below)
    rustify-player/     │ (+ moodify: source + crossfade, see below)
    rustify-cli/        │
    rustify/            │ UI binary (worker.rs: Moodify search merge)
    moodify-core/       ┐ copied from Moodify's Rust port
    moodify-audio/      ┘ trimmed (see "Deliberately dropped")
    moodify-bridge/     NEW: Moodify <-> Rustify Track/resolver adapter
```

The original trees (upstream Rustify, the Moodify Rust port and the Qt app)
are untouched; this is a fork-and-graft experimental tree.

## How playback sources route

In `rustify-player`'s `Engine::start_pending`, by track URI:

| URI | Path |
|---|---|
| `spotify:track:…` / `spotify:episode:…` | Unmodified Rustify path: spclient extended-metadata → client token → PlayPlay license → CDN download → PlayPlay decrypt → disk cache → Symphonia decode |
| `spotify:local:…` | Rustify local registry → Symphonia `StreamDecoder::file` |
| `moodify:yt:{id}` / `moodify:search:…` / `moodify:spotify:{id}` / `moodify:local:{path}` | `moodify-bridge::resolve_to_path` (Moodify resolver: local/cached file → .arch → yt-dlp stream → yt-dlp download-to-cache) → file path → same decoder/EQ chain |

Search entry point: `crates/rustify/src/worker.rs` appends
`moodify_bridge::search(query, 5)` results (yt-dlp) after the Spotify
tracks on the Search page (empty when yt-dlp isn't installed).
`moodify:` URIs are excluded from Spotify Connect semantics in Phase 2
(they're not Spotify objects a phone could resolve).

## DSP graft (Moodify features around Rustify's EQ)

`EqRuntime` runs in the `cpal` callback, after pitch and before the
always-on look-ahead limiter (`limit.rs`). Moodify features slot around it:

- **Settings storage** — `DspSettings { loudnorm_target, pitch_semitones,
  crossfade_ms }` on `EqShared` (`rustify-audio/src/eq.rs`), deliberately
  *outside* `EqConfig` so EQ-profile saves can't reset them. Set via
  `Player::set_dsp(loudnorm, pitch, crossfade_ms)`.
- **Pitch** — `pitch.rs`, live in the callback: a change glides in
  within the sound that is playing and leaves speed and position alone.
  At 0 it is switched out and the samples pass through untouched.
- **ffmpeg loudnorm decode** — `ffmpeg.rs`: `FfmpegDecoder` runs
  `loudnorm=I={t}:TP=-1.5:LRA=11` and outputs f32le stereo 48 kHz on
  `pipe:1`. It implements the `PacketDecoder` trait (`local.rs`)
  alongside Symphonia's `StreamDecoder`, so resampler, queue, pitch and
  EQ are shared. Seek respawns ffmpeg with input `-ss`. Spotify's own
  first Ogg page is skipped, because ffmpeg can't read past it.
  Used when a loudness target is set, for local files, Moodify files and
  cached Spotify tracks; without ffmpeg the song plays uncorrected. A
  change reopens the current track in place. DJ speech bypasses it.
  Discovery: `$FFMPEG_PATH` / `$MOODIFY_FFMPEG`, next to the app, `PATH`.
- **Gapless** — `Player::follow_with`: about 8 s before a song ends the
  engine opens the next one if it is on this device, and the output
  carries on with it in the same stream. The callback counts songs and
  frames in one atomic, so a seek or a changed queue in the last moment
  still concerns the song that is heard.
- **Lost output** — `Player::is_lost`: the engine reopens the song at its
  position on the current output.
- **Crossfade** — in the player engine (`run_active`): when auto-advance
  would move to a known next track, the next track starts
  `crossfade_ms` before the current one ends. The outgoing player is
  kept in `ending_player`; the incoming track's loop ramps both
  volumes (incoming 0 → base, outgoing base → 0, dropped at f=1).
  Both are separate `cpal` streams the OS mixes; each keeps its full
  EQ chain. Explicit Next/Previous/Stop/meta track changes cancel the
  crossfade; pause syncs both players; repeat-one never crossfades.

## Deliberately dropped (the "less work" part)

| Dropped | Replaced by |
|---|---|
| `moodify-ui` (entire Qt-parity UI port, ~4.1k lines + remaining pages) | Rustify UI (finished) |
| `moodify-audio` engine/dsp/spike (`engine.rs`, `dsp.rs`, `play_file`) | `rustify-audio` output + `EqRuntime`; Moodify DSP *features* re-grafted above |
| Moodify `cpal 0.16` + `symphonia/all` deps | Removed — also resolves the duplicate-`cpal` (`links=alsa`) Cargo conflict with Rustify's cpal 0.18 |

Delivered in Phase 2 (2026-12-23):

- **DSP UI controls + persistence** — Equalizer page gained Loudnorm /
  Pitch / Crossfade rows (card extended); values live in `Extras`
  (`dsp_loudnorm_target`, `dsp_pitch_semitones`, `dsp_crossfade_ms`,
  serde-defaulted for old prefs), applied via `Player::set_dsp` on
  change and at session start (`session.rs`). Global, not per-output.
- **Parallel search** — Spotify search, yt-dlp search and Radio
  Browser search now run concurrently (`tokio::join!` + two
  `spawn_blocking`s in `worker.rs`).
- **Radio Browser** — parser grafted from `moodify-clients` into
  `moodify-bridge::radiobrowser`; stations become
  `moodify:radio:{percent-encoded stream URL}` tracks played through
  `FfmpegDecoder::url` (ffmpeg follows the stream; loudnorm/pitch
  apply). Live stations have duration 0 — progress bar stays at 0,
  prefetch skips them.
- **Connect exclusion** — `controllable()` in `connect/state.rs`
  explicitly rejects `moodify:` URIs (they were already excluded by
  the `spotify:track/episode` shape check; now guaranteed + tested).
- **Branding** — window/tray/setup icon decodes Moodify's logo
  (`assets/moodify-logo.png` ← `assets/icons/m.png`) in
  `chrome::app_icon()` with the procedural mark as fallback; exe icon
  is `assets/moodify.ico`. In-app wordmark/login art still Rustify's.

Delivered in Phase 3 (2026-12-23):

- **Moodify storage grafted** — `moodify-storage` copied in; the
  bridge opens Moodify's existing `moodify.db` read-through (only if
  it already exists; `$MOODIFY_DB` overrides for tests) and surfaces
  playlists, smart playlists and liked tracks as extra Library-page
  items (`moodify:lib:/smart:/liked` URIs), rendered by the standard
  list page and played through the bridge. Context menus for these
  items are Play/Open only (`menus.rs`).
- **RSS removed (by request)** — podcast subscriptions/episodes are
  no longer surfaced anywhere: bridge library items/pages dropped
  the `moodify:pod:` scheme, and the `podcasts` module + `feed-rs`
  dep were removed from the grafted `moodify-clients`. (Spotify's
  own catalog shows/episodes are untouched — they aren't RSS.)
- **Guest mode (no Spotify pairing)** — login screen gained
  "Continue without Spotify": `AuthSession::guest()` (zero tokens,
  every token request fails fast with `MissingToken`), lands on the
  Library with Spotify loads degrading gracefully (`Jobs.guest`
  fallbacks in Search/Library), Connect + DJ-access checks disabled,
  persisted via a `guest-mode` marker cleared on logout/pairing.
  Local files, yt-dlp, radio, Deezer, `.arch` and the Moodify
  library all work unpaired.
- **Full Moodify rename + logo** — package `moodify`, binary
  `Moodify.exe`, window/tray/MPRIS/setup/installer identities and all
  user-visible strings renamed; `ui_kit::logo()` redrawn as
  headphones + waveform (Moodify's mark) in the app's purple
  gradient, and the procedural icon fallback matches.
- **All code renamed** — crates `rustify-proto/core/audio/player/cli`
  became `moodify-proto`, `moodify-spotify`, `moodify-audio-engine`,
  `moodify-playback`, `moodify-cli` (dirs, package names, identifiers
  `moodify_spotify`/`moodify_playback`/`moodify_audio_engine`/
  `moodify_proto`, env vars `MOODIFY_*`, `moodify:files` local URI),
  the app crate moved to `crates/moodify-app`, and the data
  directory is now `moodify` (fresh folder — combined builds don't
  read the old `rustify` session/prefs). Discord Rich Presence uses
  **Moodify's registered application** (`1471077862894207160`, the
  same id as the Qt/Rust Moodify apps) with the Moodify logo asset
  and repo link; the only remaining upstream URL is the (disabled)
  updater's release endpoint constant.
- **Search suggestions** — typing in the search bar now opens the
  existing glass dropdown in a Suggestions mode (same panel/animation
  as search history): Google query completions + yt-dlp song results
  (staggered press-scale rows, ↑/↓ keyboard selection, Enter activates
  the highlighted row; picking a song plays it immediately). Fetching
  is debounced and stale replies are dropped by query match.
- **SMTC identity + cover art** — the process sets the explicit
  AppUserModelID `Novencry.Moodify` before any window exists, a
  Start Menu shortcut carrying that AUMID is ensured/stamped
  (user deletions respected via a marker file), and the media
  flyout now gets the track's cover art as its thumbnail (downloaded
  once per track to `smtc-art/`, applied via `SetThumbnail`) — no
  more "Unknown app" / blank art in Quick Settings.
- **120 fps + GPU preference** — frame cap raised 60 → 120 fps when
  open (Eco mode stays 30 fps; vsync still caps at display rate;
  minimized windows don't render), and the per-app Windows GPU
  preference (`GpuPreference=2`, high performance) is registered for
  the exe at startup. rust-glass already requests a HighPerformance
  wgpu adapter (DX12/Vulkan hardware path).
- **Less work for the same picture and sound** — a frame that looks like
  the last one is not drawn or shown, and a window that others hide
  completely draws four times a second (`vendor/rust-glass/README.md`).
  Moodify asks for a frame when the player reports a new position
  (`Player::on_change`), not on a timer of its own. Ten seconds after a
  pause the output device rests (`Player::rest`, Windows only) until the
  song goes on, and the engine waits for commands. Equalizer, limiter and
  resampler take a shorter way while nothing moves, with bit-identical
  output. Release builds use link-time optimization.
- **Downloads + Offline tab** — album/playlist headers gained a
  Download button: Spotify tracks are saved via the decrypted-audio
  pipeline to `downloads/<album>/` (Moodify tracks via the bridge
  resolver), registered as local files, with a completion toast.
  The sidebar's new **Offline** entry opens `moodify:offline`, a
  standard list page of everything downloaded.
- **`moodify-clients` grafted** — copied in whole (its suites pass
  in-tree). Used now: `.arch` JS providers wired into the resolver
  (`ArchProvider` seam; manager constructed once, only when Moodify's
  `modules/` dir exists). Podcast episodes come from storage's
  already-synced episode rows (enclosure URL → `moodify:radio:`
  stream, downloaded file → `moodify:local:`).
- **Deezer search** — fourth parallel search source in `worker.rs`;
  `moodify-bridge::deezer` parses the public search API (previews
  play as `moodify:radio:` streams, others fall back to yt-dlp).
- **Updater disabled** — `updater::check()` is a guarded no-op
  ("Combined build — updates disabled"): upstream Rustify releases
  must never overwrite this binary. Original flow kept unreachable.
- **Branding** — window title, login headers, startup-error dialogs,
  Settings → About, and Windows version resource now say Moodify.
  Internal names (data dir `rustify`, session
  format) deliberately unchanged for compatibility.

Still remaining: Together live rooms (protocol builders are in-tree
via `moodify-clients::together`; the live loop was never ported even
in Moodify's own Rust port), Jamendo search, and login-screen
artwork beyond text/icon.

## Build & run

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
cargo test -p moodify-bridge -p rustify-player -p rustify-audio
cargo build -p moodify   # target\debug\Moodify.exe (dev) / --release
```

Optional external tools (feature-gated by presence, app works without):
`yt-dlp` (Moodify search/downloads; Moodify's discovery order applies),
`ffmpeg` (`FFMPEG_PATH`/`MOODIFY_FFMPEG`/`PATH`; required only for
loudnorm and live radio).

## Verification status

- `moodify-bridge`: 4 conversion/resolve tests — pass.
- `rustify-audio`: 21 passed incl. new DSP-sanitize test and ffmpeg
  argv tests; plus a real-ffmpeg decode test (loudnorm+pitch+seek)
  that runs when ffmpeg is found (verified against Moodify's bundled
  `dist\stage\ffmpeg.exe`).
- `rustify-player`: 11 queue tests — pass.
- UI binary (`cargo build -p moodify`, dev profile): builds clean
  with the Moodify icon (`assets/moodify.ico`) embedded — verified
  2026-12-23, `target\debug\Moodify.exe` produced. (Two pre-existing
  warnings only: a deprecated `fetch_update` in `spectrum.rs` and the
  unused `rust_h264` dep on non-Windows code paths.)
- Phase 2 UI tests: `dsp_settings_roundtrip_and_survive_eq_changes`
  (persistence + legacy-prefs defaults) and
  `moodify_tracks_are_never_controllable` (Connect) — pass.
  `rustify-audio` suite now 22 passed (incl. the real-ffmpeg decode
  test, which self-skips when ffmpeg is absent).
- Phase 3: `moodify-bridge` seeded-DB test (real `LocalLibrary`
  create/add → library page tracks with correct `moodify:yt:` URIs,
  and asserts no `moodify:pod:` items after RSS removal) — pass;
  `moodify-storage` + `moodify-clients` suites pass in-tree
  (63 clients tests incl. `.arch` QuickJS engine tests);
  `cargo build -p moodify` succeeds (62.6 MB `Moodify.exe`).
- Guest/rename round: `rustify-core` suite (42 passed, incl. new
  `guest_session_never_yields_a_token`), bridge suite, and the
  Phase-2 UI tests re-pass under the `moodify` package name.
- Suggestions/SMTC/downloads round: bridge suggestion-parser test,
  `media::transport_commands_are_idempotent`, and full
  `cargo build -p moodify` (63.3 MB `Moodify.exe`) — pass.
  SMTC thumbnail/AUMID and download paths are compile-verified;
  live flyout/download behavior needs a manual run to eyeball.
