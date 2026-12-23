# Third-party attribution

The combined app is derived from the MIT-licensed Rust Spotify client
in `github.com/Davidonchik/rustify` (crates since renamed to
`moodify-proto`, `moodify-spotify`, `moodify-audio-engine`,
`moodify-playback`, and the `moodify-app` UI). Its MIT license notice
is preserved in `LICENSE` in this directory.

Embedded PlayPlay resources (clean-room P-code runtime semantics,
ported to Rust) originate from SpotiRip-Lossless, licensed under
CC BY-NC-SA 4.0 — see `crates/moodify-spotify/src/playplay/data/NOTICE.md`.

The UI framework in `vendor/rust-glass` is rust-glass 0.4.0
(MIT OR Apache-2.0; see the licenses in that directory).

Moodify crates (`moodify-core`, `moodify-audio`, `moodify-storage`,
`moodify-clients`) are this project's own Rust port of the Moodify
desktop app (MIT).
