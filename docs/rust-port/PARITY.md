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
| tst_fuzz (yt-dlp search JSON, lyrics matcher, cache-cycle helpers) | moodify-audio / moodify-clients | **done (Phases 3–4)** — yt-dlp/cache in Phase 3, lyrics matcher in Phase 4 |
| tst_locallibrary, tst_securetokenstore, tst_backup, tst_userprofile | moodify-storage | **done (Phase 2, automated)** — see below |

## Phase 2 — storage (2026-12-15)

| Item | Evidence | Label |
|---|---|---|
| LocalLibrary rusqlite (playlists/folders/tracks dedupe+positions, liked, downloads upsert, taste feedback, audio features, podcasts, smart playlists, metadata rewrite) | `moodify-storage::library`; all `tst_locallibrary` cases ported incl. legacy migrations (missing columns), cover keys, dateAdded | automated |
| Damaged-DB self-repair: stray-WAL fallback to main file; corrupt main rebuilt + row salvage with notice | both C++ damage fixtures ported and passing (grafted WAL, 0xFF-corrupted index page) | automated |
| SecureTokenStore DPAPI (`dpapi1:` CryptProtectData desc "Moodify", `plain1:` fallback, legacy plaintext migration, undecodable reads empty) | `moodify-storage::secrets` over registry `SettingsStore` at the real QSettings root; live round-trips under a dedicated test root (real tree untouched) | automated (checked against Windows DPAPI) |
| Settings registry compat (Qt types: REG_SZ strings/bools/doubles, DWORD ints, QWORD int64, MULTI_SZ lists) | `moodify-storage::settings`; typed accessors + recursive enumeration for backup export | automated |
| Backup: VACUUM snapshot ZIP (stored, CRC-checked, traversal-safe), manifest SHA-256 verify, staged restore + apply (WAL sidecar cleanup, settings re-import) | `backup` + hand-ported `zip_archive` (format-identical stored ZIP; deviation from the suggested `zip` crate logged here — output is byte-format compatible) | automated |
| Playlist share codec (`moodify://playlist/…` v2 zlib+base64url, legacy v1 JSON decode) | `share`; round-trip + rejection cases from tst_backup | automated |
| UserProfile JSON (display-name precedence, persistence, avatar PNG bytes) | `profile`; tst_userprofile ported (avatar as PNG bytes instead of QPixmap) | automated |
| Gate | fmt/clippy `-D warnings`/workspace tests (90 total) green | automated |

Deviations: backup ZIP timestamps are UTC (C++ local time — not asserted
anywhere); `dateAdded` uses English month abbreviations in UTC (C++
QLocale local date; only midnight-boundary differed). |
| tst_dspengine, tst_streamfirst, tst_ytdlpquality, tst_cachecycle, tst_downloads, tst_bundledtools | moodify-audio | **done (Phase 3, automated)** — see below |

## Phase 3 — audio engine + resolver (2026-12-15)

| Item | Evidence | Label |
|---|---|---|
| DSP: 10-band peaking EQ (exact RBJ coefficients from `DspEngine.cpp`), preamp/gain smoothing (×0.5/chunk), crossfade fades, mix gating (EQ-off/system-EQ/bit-perfect) | `moodify-audio::dsp`; unit tests incl. measured boost/cut RMS | automated |
| Engine: symphonia decode thread → ring buffer → cpal callback (try-lock only, atomics), generation-tagged events/`framesPlayed(-1)` semantics | `moodify-audio::engine`; `tst_dspengine` stall scenario ported and passing on the real output device (≥900 ms fed during a 1500 ms caller block, drained finish ≥2.9 s of a 3 s tone) | automated (checked against hardware) |
| ffmpeg pipe route for pitch/spatial/loudnorm with verbatim `Player_dsp.cpp` argv/filter strings | `build_ffmpeg_args` asserted in tests; stream URLs take this route (local files symphonia) | automated (args) / code only (live pitch path) |
| yt-dlp: discovery order (env → managed tools → PATH → WinGet/Scoop/Choco/app-dir → WinGet Packages), `-g` stream (30 s), download args + sponsor-block, search (`--flat-playlist --dump-single-json`) | `moodify-audio::ytdlp`; `tst_bundledtools`, `tst_streamfirst`, search-JSON + fuzz cases ported | automated |
| Quality tiers + adaptive bandwidth EMA, cache naming `<id>.q<tier>.<ext>`, tier-aware pick, 800 MiB/all-played cycle | pure helpers; `tst_ytdlpquality` + `tst_cachecycle` ported | automated |
| Resolver chain: local → cache → `.arch` trait → yt-dlp stream → download; offline gate | `moodify-audio::resolver::Resolver` (live yt-dlp paths compile; covered indirectly by download-manager tests with local files) | code only (live stream/download) |
| Spotify matching: page parse, `artist - title audio` search, length tolerance max(15 s, 10%), `spotify-matches.json` remember/purge/reject (cap 5) | pure store logic + page parser tests; live page fetch compiles via reqwest | automated (pure) / code only (live fetch) |
| Failure policy: skip while playing (<5), stop at 5 / repeat-one / end-of-queue, retry-load while paused | `FailurePolicy`; sequenced unit tests | automated |
| Prefetch next 3 (upcoming indices), DownloadManager semantics (sync local record, dedupe, cache-only file deletion, upsert) | `PrefetchHandle`, `downloads` vs `DownloadStore` trait (rusqlite impl lands Phase 2); `tst_downloads` ported against in-memory store | automated |
| Gate | fmt/clippy `-D warnings`/workspace tests (62 total) green | automated |

Deviations: loudnorm/pitch/spatial stay on the ffmpeg graph exactly as in
C++ (pure-Rust replacements would not be bit-comparable); the in-process
DSP covers EQ/gain/crossfade like `DspEngine::pump`. The Phase 0 spike's
preload `play_file` API remains in `moodify-audio` for the spike binary.

## Phase 4 — service clients (2026-12-15)

| Item | Evidence | Label |
|---|---|---|
| Lyrics matcher (`titleStrong && !artistContradicted && total >= 55`), cleaning/noise/featuring rules, split titles, format detection | `moodify-clients::lyrics`; `tst_lyrics` matcher cases ported (17 integration tests incl. diacritics/featuring/live-drift) | automated |
| Lyrics race: parallel providers, synced beats plain, plain fallback after all settle, disabled providers skipped, lyrics.ovh last in provider order | stub-provider async tests (deterministic delays mirror C++ fake replies); LRCLIB/SimpMusic/YouLyPlus/VTT parsers unit-tested | automated (race/parsers) / code only (live providers) |
| Radio builders (track/artist/album), taste eligibility, duration window 45–900 s, greedy penalties (−30 previous artist, −20 at ≥2 repeats) | `radio`; `tst_radio` cases ported | automated |
| Radio Browser station parse + search order | `radiobrowser` parser tests; live fetch is a thin reqwest wrapper | automated (parse) / code only (live) |
| Podcast RSS: enclosure required, guid→enclosure fallback, `itunes:duration` plain/MM:SS/HH:MM:SS | `podcasts`; `tst_podcasts` cases ported. Deviation: feed-rs NPT parsing collapses `MM:SS` to seconds, so durations/guids are also extracted from raw XML in document order (C++ outcomes preserved) | automated |
| Tag editor: lofty MP3/FLAC read/write, cover replace/remove, atomic temp+rename, tagless-file frame creation | `tags`; MP3 round-trip preserves audio bytes (ffmpeg-generated fixture when available) | automated |
| Metadata (iTunes→MusicBrainz fill-in, `metadata-cache.json`) + Deezer search parse | `metadata` parsers + cache round-trip logic; live fetch compiled | automated (parsers) / code only (live fetch) |
| Charts: iTunes RSS by country (US fallback) + Deezer global | `charts` parsers | automated (parsers) / code only (live fetch) |
| Spotify playlist import: embed `__NEXT_DATA__` parser, id-from-url (web/intl/URI) | `spotify_import`; fixture-page test (cover widest source, ms→s, empty-title skip) | automated (parser) / code only (live fetch) |
| ListeningStats store: qualified plays (completed / ≥30 s / legacy non-skip), scoring bonuses & penalties, top tracks/artists, since-window | `moodify-storage::listening_stats`; `tst_listeningstats` semantics ported (4 tests) | automated |
| Diagnostics: snapshot (counts only), scrub (home→`~`, appdata→`<appdata>`, strip query strings), outbox queue, install-id/clean-exit lifecycle | `diagnostics`; scrub/snapshot/outbox tests | automated |
| Updates: version compare, release-asset preference | `updates` | automated |
| Groq BYOK shapes (chat/TTS bodies, defaults `openai/gpt-oss-120b`, `canopylabs/orpheus-v1-english`/`autumn`) | `groq` builders; live calls compile, unconfigured ⇒ local fallbacks in callers | automated (bodies) / code only (live) |
| Discord presence: IPC framing codec, activity builder (`kMaxImageUrlChars=256`, fitField 128/2), OAuth builders (scheme `discord-<id>:/authorize/callback`, scope `openid identify sdk.social_layer_presence`) | `discord`; framing/activity/OAuth tests. Default app id `1471077862894207160` | automated (protocol) / code only (live pipe loop, Phase 5/6) |
| Together protocol: room-state build/parse (track shape, settings defaults, queue hash), control/add/join message builders | `together`; round-trip test (empty-id tracks skipped). Live socket loop lands with UI (Phase 5) | automated (protocol) / code only (live session) |
| YouTube account API: OAuth builders (127.0.0.1:8889, PKCE S256, `youtube.readonly`), search parse | `youtube`; parser/URL tests | automated (parse) / code only (live) |
| Gate | fmt/clippy `-D warnings`/`cargo test --workspace` (136 tests) green | automated |
| tst_lyrics, tst_radio, tst_radiobrowser, tst_podcasts, tst_tags, tst_listeningstats | moodify-clients / storage | **done (Phase 4, automated)** — see below |
| tst_archmodules | moodify-clients::arch | **done (Phase 7, automated)** — equivalent coverage (load/promises/sha/zip/disabled/example module) |
| tst_aiclient, tst_searchartists, tst_localimport, tst_releaseradar | moodify-clients | **done (Phase 7, automated)** — parser/store tests mirroring the C++ data rows |
| tst_notifications | moodify-clients::notifications | **partial (Phase 7)** — item store/dedupe/persist/launch-arg done; network refresh (chart/release fetches + seen logic) not ported |
| tst_personalization | storage + clients | **partial** — taste-feedback storage (Phase 2) + smart-playlist storage done; discover-weekly/daylist/wrapped-genre builders in DjSession not ported |
| tst_ai, tst_djsession | moodify-clients::groq | **partial** — AiClient parsers/builders done (Phase 7); DjSession set-building/narration session logic not ported |
| tst_appcontext, tst_accessibility, tst_toggletab, tst_dropdown | moodify-ui | **done (Phase 5, automated/check-in-app)** — see below |

## Phase 5 — UI shell + vertical slice (2026-12-15)

| Item | Evidence | Label |
|---|---|---|
| Owned `MoodifyApp` (App/AppContext equivalent): queue, engine, library/stats/settings/history/session state, one place — no globals | `moodify-ui::app`; construction test over temp DBs/data dir/settings root | automated |
| Tokio→UI bridge: library snapshots, yt-dlp search, resolver, lyrics race, artwork fetch, prefetch, downloads, diagnostics flush run off the UI thread and report via mpsc drained per frame; repaints requested while pending | `app.rs` spawns + `poll_bridge`; pages render only from cached snapshots | automated (local playback test) / code only (live network paths) |
| Shell: glass sidebar (search field, nav, playlist list), blurred-artwork backdrop with **1000 ms crossfade**, **250 ms page fade**, capsule player bar | headless `--app-snapshot` (1440×900, copy of the real `moodify.db`): sidebar/Home/recent/top-tracks/player bar rendered, all 28 AccessKit nodes labelled | checked in app |
| Home (recently played, top tracks, liked card, playlists), Search (library-as-you-type + online yt-dlp button), Library (create playlist), Playlist + Liked pages (Play/Shuffle play, virtualized rows, right-click menu: Play / Play next / Add to queue / Like / Download / Remove) | rendered in snapshot (Home); other pages compile and share the same `track_list` as Home | checked in app (Home) / code only (other pages' interactions) |
| PlayerBar transport: play/pause (retry-while-paused via FailurePolicy), next/previous (history + 3 s restart rule), seek restart at offset, volume, shuffle/repeat (persisted `moodify/volume|shuffle|repeat` ints), like, Queue/Lyrics toggles | end-to-end test: local WAV through `MoodifyApp` → engine start, pause, seek-restart at 1000 ms — passing on the real output device | automated (checked against hardware) |
| NowPlaying panel: artwork, transport, karaoke lyrics (LRC parse, word-tag strip, masked sweep; untimed lines display-only), queue drag-reorder via `ui.reorder` mapped to a single `PlaybackQueue::move_item` (bag/history remapping preserved) | `single_move` + LRC parser unit tests; panel compiles (windowed launch alive, title "Moodify") | automated (helpers) / code only (drag interaction) |
| Settings page wired to real keys: volume, shuffle, repeat, streaming quality (`moodify/settings/streamingQuality`), offline mode, crossfade + seconds (1–12), EQ enable/preamp/10 bands (`eq/*`) applied live via `set_mix` | `render_settings`; values round-trip through the Phase 2 registry store | code only (slider interaction needs manual windowed check) |
| Persistence: play-history (dedupe by key, stream-URL-only localFile, 60-cap, 1 s debounce), session save every 2 s while playing + on close, restored paused with position | `record_history` mirrors `PlayerController_persistence.cpp`; close saves synchronously | automated (logic in Phase 1 tests) / code only (timers) |
| Diagnostics lifecycle in-app: `begin_session` crash detection toast, snapshot queue + flush when an endpoint is configured, `mark_clean_exit` on close | `app.rs` setup/close; headless snapshot shows the crash-recovery toast after an unclean headless exit (expected) | checked in app |
| AccessKit: `--app-accesskit-check` — Volume + Search + nav labelled (28/28 nodes labelled) | headless run PASS | automated |
| Windowed launch | `moodify.exe --db <copy>` alive 6 s+, window title "Moodify" | checked in app |
| Gate | fmt/clippy `-D warnings`/`cargo test --workspace` (140 tests) green | automated |

Deviations/scope notes for Phase 5: remote artwork pixels upload when the
fetch completes (placeholder gradient meanwhile, keyed by cover key as in
C++); the NowPlaying/queue drag and Settings sliders are compiled and
rendered but not yet driven by synthetic input — manual windowed checks
remain. Remaining pages (Charts, Podcasts, Radio, Release Radar, AI/DJ,
Together, imports) land with Phase 6/7 wiring on top of this shell.

## Phase 6 — platform integration (2026-12-15)

| Item | Evidence | Label |
|---|---|---|
| Single-instance: early probe (250 ms budget) forwards argv lines to the running instance over `\\.\pipe\moodify-musicplayer-<user>[-<profile>]`; server raises the window (`show_window`) and routes `moodify://` / Discord-callback / `--notification-id=` args; profile (`MOODIFY_PROFILE`/`CLAUDECODE`) also isolates data dir + settings root | live windowed test: first instance stayed alive (title "Moodify"), second launch printed "Forwarded launch…" and exited 0 in 31 ms, third launch after kill started normally | checked in app |
| SMTC (Windows.Media.SystemMediaTransportControls via interop `GetForWindow`): display (title/artist/album + PNG thumbnail file), playback status, timeline (1 s publish cadence), shuffle/repeat; button/seek/shuffle/repeat events marshalled to the UI thread as actions; Start Menu shortcut with AppUserModelID `Novencry.Moodify` created/stamped once (deletion respected) | `moodify-ui::platform::SmtcSession`; exercised implicitly by the windowed launch test with a restored session track (no crash/hang); flyout interaction not driven headlessly | code only |
| Toast notifications: XML builder (escape incl. newline→space, silent audio per `moodify/notifications/silent` default on, art image), WinRT `ToastNotificationManager` show after shortcut registration; update-available posts a real toast; `--notification-id=<base64url>` launch-arg codec mirrors `NotificationService` | XML/launch-arg unit tests (4 platform tests); live toast delivery depends on shell registration and was not forced during checks | automated (builders) / code only (delivery) |
| Updater flow: startup check (4 s-equivalent: on setup, gated by `moodify/autoUpdateCheck` default on, repo `moodify/updateRepo` override → `Novencry/Moodify-Music-Streaming-plaform`), Settings check/download/install buttons, `MoodifyUpdater.exe --install-dir <dir> --from-app` detached launch then app close; NSIS setup asset fallback recognised by filename | `updates` client (Phase 4) + App spawns/handlers; version caveat below | code only |
| NSIS installer: `rust/packaging/Moodify.nsi` (adapted from `setup/Moodify.nsi`: running-app guard + helper kill + uninstall hygiene retained, VC++ redist step dropped for static CRT) and `packaging/stage.ps1` (release exe + pinned tools from `assets\tools\` into `rust\dist\stage`) | files written; `makensis` is not installed on this machine, so no installer was compiled here | code only |
| Discord live loop: background thread connects `discord-ipc-0..9`, v1 handshake, SET_ACTIVITY on track change (timestamps from track start epoch), PING→PONG, reconnect backoff; enable toggle `discord/enabled` (default on) | loop compiles and ran during the windowed launch tests (no Discord client present → quiet retry); activity visible only with a Discord client | code only |
| Discord OAuth: PKCE begin-auth (verifier/state in secret store, `discord-<id>` protocol handler registered in HKCU), browser open via host command, callback routed from launch args (state check, code exchange at `discord.com/api/oauth2/token`, tokens persisted, `/users/@me` account labels + avatar URL rules ported), sign-out clears secrets/settings | builders + exchange code paths compile; full browser round-trip needs a manual check | code only |
| TTS: SAPI5 SpVoice background-thread speaker (DJ OS-voice fallback port) + Settings "Test voice" button | compiles; not invoked during automated checks (would emit audio) | code only |
| `moodify://playlist/…` import: launch-arg routing + Library page paste-import (creates playlist, adds tracks, refreshes snapshot) | codec from Phase 2; UI path compiled, snapshot re-verified | code only (import interaction) |
| Gate | fmt/clippy `-D warnings`/`cargo test --workspace` (144 tests) green; headless snapshot + AccessKit re-verified after integration | automated |

Deviations: the Rust binary reports version 0.1.0, so the update check
against C++ releases (3.7.1) will offer an update until the Rust release
train adopts the shared versioning — the machinery is asset-based
(`MoodifyUpdater.exe` payload / NSIS fallback) and installs whatever the
release carries. SMTC thumbnails use fetched artwork pixels when
available (placeholder PNG otherwise, refreshed when art arrives).
Notification inbox UI (bell popover) remains Phase 7; activation clicks
currently toast the notification id.

## Phase 7 — .arch engine, i18n, remaining pages, parity audit (2026-12-15)

| Item | Evidence | Label |
|---|---|---|
| `.arch` JS modules on QuickJS (rquickjs): per-module worker threads (engine is thread-affine), CommonJS bootstrap + synchronous `__archNetRequest` host fetch (15 s, buffered) behind the Android `fetch()`/Promise surface, Android compat wrapper (signature dispatch by arity, result normalization), promise settling by pumping pending jobs (20 s cap) | `moodify-clients::arch`; boot/wrap JS ported verbatim from `ArchModuleManager.cpp` | automated (5 tests) |
| Module lifecycle: folder/.js/.arch-zip loading (stored+deflated entries, traversal-safe), Android + legacy manifest parsing, entry SHA-256 enforcement, settings defaults with QSettings overrides (`archModules/<id>/settings/<key>`), enabled flags (`archModules/<id>/enabled`) | tests: promise-chain module search/lyrics/stream, bad-SHA rejection, zip import, disabled skip, bundled LRCLIB example loads | automated |
| `.arch` in the resolver chain (between cache and yt-dlp, as in C++) + lyrics race adapters; Settings → JS modules section (list, enable toggles, import-by-path, reload) | `ArchProvider` impl on the manager wired into resolve/prefetch/download spawns; arch lyrics providers appended to the race | automated (engine) / code only (Settings interaction) |
| i18n: six locales (`fil`, `ceb`, `es`, `id`, `ja`, `ko`) from the embedded Qt `.ts` files, `moodify/language` setting (empty = system), Settings language selector applying immediately; shell/nav/headings/player/settings strings routed through `tr()` | `moodify-ui::i18n` (TS parser + entity decoding); tests incl. bundled Spanish table lookup | automated |
| Charts page (iTunes country chart with Deezer fallback, country persisted), Podcasts page (subscribe by RSS URL, refresh, episode play via stream/local file), Radio page (seeded build from library taste: feedback keys + listening bonuses, then play), Wrapped page (totals + top tracks/artists), Profile page (display name/bio/avatar via `UserProfile`), Artist page (Go-to-artist from track menus), Equalizer page, Fullscreen lyrics page, Notifications page (store-backed list) | pages render from cached snapshots/async spawns; headless snapshot shows expanded nav + live update notification | checked in app (shell) / code only (page interactions) |
| Local folder import (Library page): recursive scan → playlist, using the `tst_localimport` filename/M3U rules | `localimport` tests incl. C++ import-order case | automated (logic) / code only (UI) |
| Gate | fmt/clippy `-D warnings`/`cargo test --workspace` (185 tests) green; snapshot + AccessKit re-verified | automated |

### Parity audit — remaining gaps (honest list)

- **Not ported:** DjSession set-building/narration session
  (`tst_ai`, `tst_djsession` beyond AiClient parsers), personalization
  builders (Discover Weekly/daylist/smart-rule evaluation/wrapped
  genres — `tst_personalization` partially covered by storage),
  NotificationService network refresh (chart/release fetches and seen
  logic — store is ported), Together session live loop (protocol
  builders only, Phase 4), Spotify/YouTube account flows beyond
  builders/parsers, IntroSplash, tray/mini-player (not in locked scope).
- **Code only (compiled, not exercised end-to-end):** SMTC flyout
  interaction, toast delivery, Discord OAuth browser round-trip and
  presence with a live client, updater install, NSIS compile
  (makensis unavailable here), .arch Settings interactions, Charts/
  Podcasts/Radio page interactions, Groq live calls, Together.
- **Versioning:** Rust binary is 0.1.0 vs C++ 3.7.1 (see Phase 6 note);
  release versioning must be unified before update prompts are meaningful
  for shipped builds.
