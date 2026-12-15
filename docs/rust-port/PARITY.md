# Rust port — PARITY ledger

One row per C++ test suite and per README feature. A row is ticked only with
evidence, labelled as the C++ changelog does:

- **automated** — `cargo test` (named test) green
- **checked in app** — exercised in the running Rust binary (headless
  snapshot counts as the spike surface only, not the real pages)
- **code only** — implemented and compiling, not yet exercised end-to-end

## Phase 0 — inventory + spike (2026-12-15)

| Item | Evidence | Label |
|---|---|---|
| C++→Rust file/module mapping, schema, JSON, QSettings, yt-dlp/ffmpeg contracts, endpoints | `docs/rust-port/MAPPING.md` (mechanical extraction; schema dumped from a copy of the real DB) | automated (extraction) |
| rust-glass spike builds + window launches | `cargo build` in `./rust` (rust-glass pinned `=0.4.0` in Cargo.lock); windowed launch alive 6 s, title verified | checked in app |
| Glass panel + player-bar mock over blurred artwork | headless snapshot `spike-snapshot.png`: capsule glass bar over blurred cover backdrop | checked in app |
| Virtualized 10,000-row track table | same snapshot (rows 1–8 rendered of 10,000 in a 300 pt `show_rows` viewport) | checked in app |
| Search text field (typing path) | rendered in snapshot; hint + clear-button search field widget | code only (no synthetic typing in spike) |
| Context menu | compiled against `context_menu` API and rendered trigger button; right-click interaction not driven headlessly | code only |
| Drag-reorder queue (move semantics) | `ui.reorder` compiled + items rendered; drag itself needs a manual windowed check | code only |
| Seek / volume / EQ sliders | rendered in player bar + EQ section; AccessKit labels asserted (below) | checked in app |
| Karaoke lyric custom painter | masked fill-sweep painter implemented; lines below the fold in the snapshot viewport | code only |
| Artwork textures | generated 512² texture uploaded via `ctx.add_image`, drawn + blurred | checked in app |
| Embedded Poppins | `assets/fonts/poppins.ttf (repo)` via `ctx.text.add_font` + `sans = "Poppins"` | checked in app |
| AccessKit smoke test | `--accesskit-check`: 33 nodes, all labelled; Volume + Search present → PASS | automated |
| Snapshot render test | `--snapshot` headless render at 1440×900, GPU quality Full | automated |
| Audio thread vs blocked UI (tst_dspengine scenario) | `--audio-test` on a generated 20 s MP3 via symphonia→cpal: main thread blocked 800 ms mid-play, max inter-callback gap **19.9 ms**, 2004 callbacks → PASS | automated |
| rusqlite opens a copy of the real `moodify.db` | `--db-check`: 11 tables, counts match inventory, full scan of 2,798-row table in 8.6 ms | automated |
| GPU degradation behaviour | spike reads `FrameInfo.gpu.quality` (Auto default) and skips backdrop blur below Full/Auto; snapshot ran at Full on the dev GPU (RX 7600). Integrated-GPU behaviour still to confirm on such a machine in Phase 5 | code only |

### Widget coverage (needed → rust-glass)

| Needed widget | Source | Verdict |
|---|---|---|
| Glass panels / player bar / cards | panels, PlayerBar | built-in `Panel` — spike-verified |
| Nav list / sidebar rows | LibrarySidebar | built-in `nav_list` available; spike used custom rows |
| Settings rows | SettingsPage | built-in `SettingsRow` |
| Track table (virtualized) | TrackTableView | built-in `ScrollArea::show_rows` — spike-verified (10k rows) |
| Reorderable queue | NowPlayingPanel queue | built-in `ui.reorder` — compiled, manual drag check pending |
| Menus / context menu | TrackMenu, popovers | built-in `MenuButton`/`context_menu` — compiled, manual right-click pending |
| Modal / sheet / toast | ModalDialog, toasts | built-in `modal`/`sheet`/`alert`/`toast` |
| Segmented control | SegmentedTrack | built-in `Segmented` / `TabBar` |
| Switch / slider / text field / scroll / image | ToggleSwitch, sliders, search | built-ins — spike-verified |
| Episode/loader animations (Bars/Candle/Wave) | widgets/loaders | **custom** (locked) |
| Karaoke word-sweep lyric painter | LyricsPage_paint | **custom** (locked) — masked-sweep proof in spike |
| EQ graph/bars | EqualizerPage | **custom** painting over built-in sliders |
| Cover art tiles | CoverWidget | custom composition over built-in `Image` |
| Blurred-artwork backdrop crossfade (1000 ms) | Theme_artwork | **custom** (crossfade timer + pre-blurred thumbnails, Phase 5) |

No BLOCKER found in Phase 0: every load-bearing widget is either built-in
or in the locked custom list.

## Phase 1 — pure core (2026-12-15)

| Item | Evidence | Label |
|---|---|---|
| Track model + variant classification (`src/data/Track`) | `moodify-core::track` incl. manual regex-free port of `computeVariant`/`originalTrackTitle`/`isOfficialLabelTrack`/`defaultCoverKey`; 5 unit tests (incl. the C++ `\bremaster\b` non-match quirk) | automated |
| PlaybackQueue (shuffle bag, history, move/remove remapping, RepeatMode persisted ints) | `moodify-core::queue`; all 16 `tst_playbackqueue` cases ported + move/insertNext/200-cap extras — 18 tests | automated |
| PlayHistoryStore JSON (60-cap, stream-URL-only localFile) | `moodify-core::history`; round-trip/skip/cap/malformed/file cases from `tst_playhistory` | automated |
| PlaybackSessionStore JSON (index remap, clamps, 1000-cap) | `moodify-core::session`; session cases from `tst_playhistory` | automated |
| Fuzz tolerance (history parser) | seeded random-bytes/JSON + bit-mutation suites from `tst_fuzz` (play-history parts); yt-dlp/lyrics/cache-cycle parts deferred to Phases 3–4 with their parsers | automated |
| Gate | `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test --workspace` (35 core tests), build — all exit 0 | automated |

Deviations logged: colour placeholders use FNV-1a instead of Qt `qHash`
(display-only, never persisted); unknown `TrackSource` ints collapse to
YouTube (C++ enum could hold them, writes only ever produce 0/1).

## Test-suite port tracking (Phase 1+)

| C++ suite | Rust home | Status |
|---|---|---|
| tst_playbackqueue, tst_playhistory, tst_fuzz (history parts) | moodify-core | **done (Phase 1, automated)** |
| tst_fuzz (yt-dlp search JSON, lyrics matcher, cache-cycle helpers) | moodify-audio / moodify-clients | deferred to Phases 3–4 with their parsers |
| tst_locallibrary, tst_securetokenstore, tst_backup, tst_userprofile | moodify-storage | not started (Phase 2) |
| tst_dspengine, tst_streamfirst, tst_ytdlpquality, tst_cachecycle, tst_downloads, tst_bundledtools | moodify-audio | not started (Phase 3; spike proves the threading scenario only) |
| tst_lyrics, tst_radio, tst_radiobrowser, tst_releaseradar, tst_personalization, tst_ai, tst_aiclient, tst_djsession, tst_podcasts, tst_notifications, tst_spotifymatches, tst_searchartists, tst_searchparse, tst_localimport, tst_tags, tst_listeningstats | moodify-clients / core | not started (Phase 4) |
| tst_appcontext, tst_accessibility, tst_toggletab, tst_dropdown | moodify-ui | not started (Phase 5; AccessKit smoke in spike only) |
