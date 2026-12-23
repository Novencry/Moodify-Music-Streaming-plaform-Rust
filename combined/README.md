# Moodify (combined)

A native desktop music player (Rust, GPU-rendered Liquid Glass UI) that
combines a full Spotify engine with Moodify's multi-source backend:
YouTube, Radio Browser, Deezer, local files and Moodify's own library —
no account required for most features.

> Windows · Linux · macOS. Built with Rust 2021 on a vendored
> immediate-mode wgpu UI framework (`vendor/rust-glass` 0.4.0).

## Features

### Playback sources

| Source | How it plays | Account needed? |
|---|---|---|
| Spotify tracks/episodes | Original Spotify audio files (FLAC / Ogg Vorbis, best licensed quality) fetched and decrypted locally | Yes — free or Premium (Premium gets higher quality) |
| Local files (MP3, FLAC, Ogg, WAV, M4A/AAC) | Decoded on-device from your folders (drag-and-drop folders onto the app) | No |
| YouTube songs | Resolved and downloaded with **yt-dlp** into the local cache, then decoded by the built-in player (stream URL resolution first, cache-fill download fallback) | No |
| Live radio (Radio Browser) | Stream URLs played directly through ffmpeg | No |
| Deezer search results | 30-second preview streams via ffmpeg; full tracks fall back to yt-dlp search | No |
| `.arch` JS modules | Provider plugins installed in Moodify's modules folder plug into the resolver chain (local → cache → `.arch` → yt-dlp) | No |

Using the app **without a Spotify account** ("Continue without
Spotify" on the login screen) keeps everything except Spotify-catalog
playback working: local files, YouTube, radio, Deezer, downloads, the
Moodify library, Recents and Liked Songs from your local Moodify data.

### Catalog & discovery
- **Home** — Moodify chart sections from the same public APIs the
  desktop Moodify app uses (iTunes Top Songs RSS + derived Albums,
  Deezer global chart), plus your Spotify home sections when paired.
- **Search** — Spotify results in parallel with YouTube and Deezer;
  searching works in guest mode too (Moodify sources only).
- **Suggestions while typing** — one fast YouTube Music InnerTube
  request (the same endpoint the C++ Moodify app uses) returns query
  completions plus song/artist/album rows; up to three matching
  history entries come first. Rows are keyboard-navigable (↑/↓/Enter);
  picking a song plays it immediately.
- **Your Library** — Spotify playlists/albums/artists when paired,
  plus Moodify's local SQLite library merged in: playlists, smart
  playlists and liked tracks from `moodify.db`.
- **Recents & Liked Songs** — from Spotify when paired; from Moodify's
  local play history / library when not.

### Listening features
- Queue with shuffle/repeat, Play Next / Add to Queue, autoplay
  continuations, gapless-style 120 ms fades — or real **crossfades**
  (0–12 s, Settings → Equalizer → Crossfade).
- **Downloads**: the download button on any album/playlist header
  saves it for offline listening (Spotify tracks via the decrypted
  audio pipeline; Moodify tracks via the resolver). Everything saved
  lands in the **Offline** tab (the renamed Local Files page).
- **Equalizer & DSP**: 6-band Basic / 12-band Pro EQ with presets,
  automatic preamp headroom, channel-linked limiter, spectrum view
  and effects (Underwater, Lo-Fi, Telephone, Echo, Chorus, Reverb) —
  plus Moodify's grafted extras around it: **loudnorm** (LUFS target)
  and **pitch shift** decoded through ffmpeg, and the crossfade above.
  Loudnorm/pitch take effect from the next track.
- Lyrics (synced + karaoke), Canvas loops, artist pages, credits.
- 120 fps UI when open (Eco mode: 30 fps), GPU-rendered with a
  high-performance adapter preference on Windows.

### Integrations
- **Spotify Connect** — appear as a device in Spotify's picker,
  control playback from your phone and transfer to other devices
  (Moodify-sourced tracks are never reported as Spotify sessions).
- **Discord Rich Presence** — using Moodify's registered Discord
  application; shows title/artist/progress.
- **System media controls** — Windows SMTC (with cover art and the
  Moodify app name), Linux MPRIS2, macOS Now Playing; media keys and
  headphone controls included.
- **Spotify DJ** introductions for eligible Premium accounts
  (paired mode), with skip-speech options.

## Requirements

| Tool | Needed for |
|---|---|
| `yt-dlp` | YouTube search/playback. Discovered via `YTDLP_PATH`, Moodify's managed tools dir, then `PATH`. |
| `ffmpeg` | Loudnorm/pitch DSP and live-radio/Deezer stream playback. Via `FFMPEG_PATH` / `MOODIFY_FFMPEG`, then `PATH`. |

Everything else (decoding, EQ, Spotify decryption) is built in.

## Data & privacy

- App data: `%LOCALAPPDATA%\moodify` (Windows),
  `~/Library/Application Support/moodify` (macOS),
  `~/.local/share/moodify` (Linux). Sessions, preferences, the audio
  cache (512 MB, decrypted audio), downloads and `smtc-art/` live here.
- Moodify's own library database is read from
  `%APPDATA%\MusicPlayer\MusicPlayer\moodify.db` when present
  (override with `$MOODIFY_DB`); it is never created by this app.
- In guest mode nothing is sent to Spotify. When paired, playback is
  reported to Spotify (including via Connect) so history/Last.fm/
  Wrapped behave like the official client.

Useful environment variables: `MOODIFY_DB`, `FFMPEG_PATH` /
`MOODIFY_FFMPEG`, `MOODIFY_CHART_COUNTRY` (iTunes storefront,
default `US`), `MOODIFY_DISCORD_CLIENT_ID`, `MOODIFY_DISCORD_ASSET`.

## Building from source

You need a Rust toolchain (edition 2021) plus platform libraries:

- **Windows**: MSVC toolchain + Windows SDK. The release workflow
  (`.github/workflows/combined-release.yml` in the parent repo) builds
  `Moodify-windows-x64.zip` on `windows-latest`.
- **Linux**: `libasound2-dev libxkbcommon-dev libwayland-dev libx11-dev
  libvulkan-dev pkg-config`. The workflow builds
  `Moodify-linux-x64.tar.gz` on `ubuntu-latest`.
- **macOS**: Xcode Command Line Tools.

```sh
cargo build --release -p moodify        # -> target/release/Moodify(.exe)
cargo test -p moodify-bridge -p moodify-spotify -p moodify-playback -p moodify-audio-engine
```

Releases are produced by pushing a `combined-v*` tag (or running the
workflow manually); binaries land on the GitHub Release page.

## Architecture

See `INTEGRATION.md` for the full graft map. In short: the app is a
Rust workspace — `moodify-app` (UI shell/pages), `moodify-playback`
(queue engine + output), `moodify-audio-engine` (decoders, EQ/DSP,
ffmpeg path), `moodify-spotify` (Spotify transport/catalog/decryption),
`moodify-proto` (protocol constants), `moodify-bridge` (adapter to
Moodify's `moodify-core` / `moodify-audio` resolver / `moodify-storage`
SQLite library / `moodify-clients`), on the vendored `rust-glass` UI
framework. Playback, catalog and rendering run on separate threads;
the UI only sends commands and reads snapshots.

## Limitations

- Widevine/MP4 video tracks (music videos, video podcasts) are not
  supported; Deezer results are 30-second previews.
- Spotify Connect is experimental (no Jam, no LAN pairing, no remote
  queue reordering); Moodify-source tracks are excluded from it.
- Loudnorm is single-pass dynamic normalization, not measured LUFS
  matching; pitch/loudnorm changes apply from the next track.
- Together listening rooms are not included in this build.

## Third-party / licenses

Derived from an MIT-licensed Rust Spotify engine (see `THIRD_PARTY.md`
for full attribution). Embedded PlayPlay resources are from
SpotiRip-Lossless (CC BY-NC-SA 4.0). The UI framework is the vendored
`rust-glass` (MIT OR Apache-2.0). Not affiliated with Spotify AB,
YouTube, or Discord.
