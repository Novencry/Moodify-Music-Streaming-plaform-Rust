# Moodify

A native desktop music player (Rust, GPU-rendered Liquid Glass UI) that
combines a full Spotify engine with Moodify's multi-source backend:
YouTube, Radio Browser, Deezer, local files and Moodify's own library —
no account required for most features.

> Windows and Linux builds are published on the
> [Releases page](https://github.com/Novencry/Moodify-Music-Streaming-plaform-Rust/releases);
> macOS can be built from source. Written in Rust on a vendored
> immediate-mode wgpu UI framework (`vendor/rust-glass` 0.4.0).

## Install

| System | Download |
|---|---|
| Windows x64 | `Moodify-Setup.exe` (installer) or `Moodify-windows-x64.zip` (portable) |
| Debian / Ubuntu x64 | `moodify_<version>_amd64.deb`, then `sudo apt install ./moodify_*_amd64.deb` |
| Other Linux x64 | `Moodify-linux-x64.tar.gz` |

`yt-dlp` and `ffmpeg` are included. Check a download against
`SHA256SUMS.txt` on the same release. The Windows files are not
code-signed, so SmartScreen may warn on first launch.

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
- Queue with shuffle/repeat, Play Next / Add to Queue and autoplay
  continuations. Songs that are already on this device follow each other
  **without a gap**, or with a **crossfade** (up to 12 s, Settings →
  Equalizer → Crossfade).
- Unplugging headphones or switching the audio output moves the song to
  the new output and carries on where it was.
- **Downloads page**: YouTube songs download one at a time with
  progress, cancel, retry and a plain reason when one fails. Use
  “Download” in a song's menu, or the button below for a whole list.
  Songs are saved with their cover art. YouTube sometimes refuses
  requests for a while ("confirm you're not a bot"); retry later.
- **Downloading lists**: the download button on any album/playlist header
  saves it for offline listening (Spotify tracks via the decrypted
  audio pipeline; Moodify tracks via the resolver). Everything saved
  lands in the **Downloads** and **Offline** pages. Spotify downloads
  are listed once they finish, without live progress.
- **Equalizer & DSP**: 6-band Basic / 12-band Pro EQ with presets,
  automatic preamp headroom, channel-linked limiter, spectrum view
  and effects (Underwater, Lo-Fi, Telephone, Echo, Chorus, Reverb).
- **Pitch** (up to 6 semitones up or down) changes while the song plays
  and keeps its speed. Double-click the slider to reset it.
- **Loudnorm** brings songs to a similar loudness (LUFS target). A change
  applies to the current song after a moment.
- **Fullscreen player** (F11): artwork and controls beside large lyrics
  that fill as they are sung. Space plays or pauses, the arrow keys
  seek and change the volume, Esc closes it.
- Lyrics (synced + karaoke) for songs from any source, Canvas loops (Spotify songs that have one), artist pages, credits.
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

The published downloads already include these. When building from source,
install them yourself:

| Tool | Needed for |
|---|---|
| `yt-dlp` | YouTube search/playback. Discovered via `YTDLP_PATH`, Moodify's managed tools dir, `PATH`, then next to the app. |
| `ffmpeg` | Loudnorm and live-radio/Deezer stream playback. Via `FFMPEG_PATH` / `MOODIFY_FFMPEG`, next to the app, then `PATH`. |

Everything else (decoding, EQ, Spotify decryption) is built in.

## Data & privacy

- App data: `%LOCALAPPDATA%\moodify` (Windows),
  `~/Library/Application Support/moodify` (macOS),
  `~/.local/share/moodify` (Linux). Sessions, preferences, the audio
  cache (512 MB, decrypted audio), downloads and `smtc-art/` live here.
- Moodify's own library database is read from
  `%APPDATA%\MusicPlayer\MusicPlayer\moodify.db` when present
  (override with `$MOODIFY_DB`); it is never created by this app.
- Downloaded songs without embedded cover art are looked up on Deezer by
  artist and title. Other local files are never looked up.
- In guest mode nothing is sent to Spotify. When paired, playback is
  reported to Spotify (including via Connect) so history/Last.fm/
  Wrapped behave like the official client.

Useful environment variables: `MOODIFY_DB`, `FFMPEG_PATH` /
`MOODIFY_FFMPEG`, `MOODIFY_CHART_COUNTRY` (iTunes storefront,
default `US`), `MOODIFY_DISCORD_CLIENT_ID`, `MOODIFY_DISCORD_ASSET`.

## Building from source

You need a Rust toolchain (edition 2021) plus platform libraries:

- **Windows**: MSVC toolchain + Windows SDK. The release workflow
  (`.github/workflows/combined-release.yml`) builds
  `Moodify-windows-x64.zip` on `windows-latest`.
- **Linux**: `libasound2-dev libxkbcommon-dev libwayland-dev libx11-dev
  libvulkan-dev libssl-dev pkg-config`. The workflow builds
  `Moodify-linux-x64.tar.gz` on `ubuntu-latest`.
- **macOS**: Xcode Command Line Tools.

```sh
cargo build --release -p moodify        # -> target/release/Moodify(.exe)
cargo test --workspace
```

To release: set `version` in `Cargo.toml`, update `RELEASE_NOTES.md`
(its first three bullets are shown in the app after an update), then push
a matching `combined-v<version>` tag. The workflow runs the tests, checks
that the versions agree, and publishes the binaries.

## Architecture

See `INTEGRATION.md` for the full graft map. In short: the app is a
Rust workspace — `moodify-app` (UI shell/pages), `moodify-playback`
(queue engine + output), `moodify-audio-engine` (decoders, output, pitch,
EQ, limiter, ffmpeg path), `moodify-spotify` (Spotify transport/catalog/decryption),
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
  matching.
- Pitch, equalizer and effects need Moodify itself to play. They do
  nothing while another device plays through Spotify Connect.
- YouTube playback and downloads depend on `yt-dlp` and can stop working
  when YouTube changes or limits access.
- Together listening rooms are not included in this build.

## Third-party / licenses

Derived from an MIT-licensed Rust Spotify engine (see `THIRD_PARTY.md`
for full attribution). Embedded PlayPlay resources are from
SpotiRip-Lossless (CC BY-NC-SA 4.0). The UI framework is the vendored
`rust-glass` (MIT OR Apache-2.0). Not affiliated with Spotify AB,
YouTube, or Discord.
