# Third-party attribution

Moodify is derived from the MIT-licensed Rust Spotify client
in `github.com/Davidonchik/rustify` (crates since renamed to
`moodify-proto`, `moodify-spotify`, `moodify-audio-engine`,
`moodify-playback`, and the `moodify-app` UI). Its MIT license notice
is preserved in `LICENSE`.

Embedded PlayPlay resources (clean-room P-code runtime semantics,
ported to Rust) originate from SpotiRip-Lossless, licensed under
CC BY-NC-SA 4.0 — see `crates/moodify-spotify/src/playplay/data/NOTICE.md`.
They are **not** covered by the MIT license and may not be used commercially.

The UI framework in `vendor/rust-glass` is rust-glass 0.4.0
(MIT OR Apache-2.0; see the licenses in that directory).

Moodify crates (`moodify-core`, `moodify-audio`, `moodify-storage`,
`moodify-clients`) are this project's own Rust port of the Moodify
desktop app (MIT).

The pitch shifter (`crates/moodify-audio-engine/src/pitch.rs`) is written
for Moodify and follows the method of Signalsmith Stretch,
<https://github.com/Signalsmith-Audio/signalsmith-stretch>
(MIT, Copyright (c) 2022 Geraint Luff / Signalsmith Audio Ltd.).

The four-block loading wave in the fullscreen player (`cinema.rs`) is
adapted from <https://uiverse.io/JkHuger/light-monkey-24>
(MIT, Copyright (c) JkHuger).

## Bundled with the release downloads

These are separate programs that Moodify runs; they are not linked into it.

- **FFmpeg** (GPL-3.0 builds from gyan.dev for Windows and
  johnvansickle.com for Linux). Its license text ships in `licenses/`;
  source is available from <https://ffmpeg.org/download.html> and the
  build providers.
- **yt-dlp** (Unlicense; its standalone builds include GPL-3.0+
  components), <https://github.com/yt-dlp/yt-dlp>.
