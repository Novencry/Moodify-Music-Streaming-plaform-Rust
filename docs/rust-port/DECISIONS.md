# Rust port — decisions log

## 2026-12-15 (Phase 0)

### D1. Settings storage: keep the registry, read legacy in place
The C++ app stores settings in QSettings, which on Windows is
`HKCU\Software\MusicPlayer\MusicPlayer\…` (org/app both `MusicPlayer`).
Decision: the Rust build reads legacy values from that registry location
(read-only helpers in `moodify-storage::settings`) and writes back to the
**same** location via the `windows` crate registry APIs. Rationale: the two
builds coexist during transition; a user's C++-era settings (volume, EQ,
quality tier, client IDs, feature toggles) must apply unchanged, and any
later C++ launch still sees Rust-written values. JSON stores and SQLite
files are already shared formats (§3/§4 of MAPPING.md) and are reused as-is.

### D2. Secrets stay DPAPI blobs in the same registry values
`SecureTokenStore` format is `"dpapi1:" + base64(CryptProtectData(...,
description "Moodify", CRYPTPROTECT_UI_FORBIDDEN))`, legacy `"plain1:"`
migrated on read. Rust `moodify-storage::secrets` calls the same Win32 APIs
through the `windows` crate and uses the same prefixes, so tokens written
by either build remain readable by the other. Tokens are never logged.

### D3. Spotify Client ID inheritance mirrors the C++ client
Resolution order (matching `SpotifyClient::loadTokens` semantics):
Rust-saved `spotify/clientId` (validated 32-hex) → legacy registry
`spotify/clientId` → `SPOTIFY_CLIENT_ID` env → Moodify's built-in Client ID
(same Spotify app the C++ build uses; redirect
`http://127.0.0.1:8888/callback` already registered there). Invalid
(non-32-hex) saved values are ignored, like the C++ “clear and re-prompt”
behaviour. Rust requests the C++ scope set verbatim plus
playback-state/`streaming` scopes needed by librespot.

### D4. Workspace location and branch
Cargo workspace in `./rust/` on branch `rust-port`. C++ sources are read as
the spec and never modified. An earlier prototype at `D:\MoodifyRustGlass`
(five-crate big-bang port) predates this plan and is **not** continued;
anything reusable must be re-derived from MAPPING.md.

### D5. Atomic phase commits
Each phase ends with `cargo fmt`, `cargo clippy -- -D warnings`,
`cargo test`, a PARITY.md update, and a commit on `rust-port` containing
only the files that phase touched (plus its docs). Untracked pre-existing
worktree files (`dist/`) are not staged.

### D6. ffmpeg-first DSP parity (Phase 3)
Phase 3 first reproduces the C++ ffmpeg-subprocess pipeline with identical
argv/filter strings (§6 of MAPPING.md); the pure-Rust cpal DSP chain
replaces it only after `tst_dspengine` passes against the Rust engine.
