//! Platform transport controls: Windows SMTC, Linux MPRIS2 D-Bus and macOS
//! Now Playing / remote commands.
#[cfg(windows)]
use super::*;
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
use super::*;

#[cfg(windows)]
use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(windows)]
use std::sync::atomic::{AtomicI8, Ordering};
#[cfg(windows)]
use std::path::{Path, PathBuf};
#[cfg(windows)]
use windows::{
    core::{factory, Result, HSTRING},
    Foundation::{TimeSpan, TypedEventHandler},
    Media::{
        MediaPlaybackStatus as Status, MediaPlaybackType,
        PlaybackPositionChangeRequestedEventArgs as Seek, SystemMediaTransportControls as Controls,
        SystemMediaTransportControlsButton as Button,
        SystemMediaTransportControlsButtonPressedEventArgs as Press,
        SystemMediaTransportControlsDisplayUpdater as DisplayUpdater,
        SystemMediaTransportControlsTimelineProperties as Timeline,
    },
    Storage::{StorageFile, Streams::RandomAccessStreamReference},
    Win32::{Foundation::HWND, System::WinRT::ISystemMediaTransportControlsInterop},
};

#[cfg(target_os = "linux")]
mod linux {
    use rust_glass::winit::window::Window;
    use moodify_playback::{Player, PlayerState, RepeatMode};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicI8, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use zbus::blocking::Connection;
    use zbus::interface;
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Str, Value};

    const BUS_NAME: &str = "org.mpris.MediaPlayer2.moodify";
    const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
    const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";

    struct MprisRoot;

    #[interface(name = "org.mpris.MediaPlayer2")]
    impl MprisRoot {
        #[zbus(property)]
        fn can_quit(&self) -> bool {
            false
        }
        #[zbus(property)]
        fn can_raise(&self) -> bool {
            false
        }
        #[zbus(property)]
        fn has_track_list(&self) -> bool {
            false
        }
        #[zbus(property)]
        fn identity(&self) -> String {
            "Moodify".into()
        }
        #[zbus(property)]
        fn desktop_entry(&self) -> String {
            "moodify".into()
        }
        #[zbus(property)]
        fn supported_uri_schemes(&self) -> Vec<String> {
            Vec::new()
        }
        #[zbus(property)]
        fn supported_mime_types(&self) -> Vec<String> {
            Vec::new()
        }
    }

    struct MprisState {
        status: &'static str,
        track_id: String,
        title: String,
        artists: Vec<String>,
        album: Option<String>,
        art_url: Option<String>,
        duration_ms: u64,
        shuffle: bool,
        loop_status: &'static str,
        pending_seek: Option<i64>,
    }

    impl Default for MprisState {
        fn default() -> Self {
            Self {
                status: "Stopped",
                track_id: String::new(),
                title: String::new(),
                artists: Vec::new(),
                album: None,
                art_url: None,
                duration_ms: 0,
                shuffle: false,
                loop_status: "None",
                pending_seek: None,
            }
        }
    }

    fn text_value(s: &str) -> OwnedValue {
        OwnedValue::from(Str::from(s.to_string()))
    }

    impl MprisState {
        fn metadata(&self) -> HashMap<String, OwnedValue> {
            let mut map = HashMap::new();
            if self.track_id.is_empty() {
                return map;
            }
            if let Ok(path) = OwnedObjectPath::try_from(self.track_id.clone()) {
                map.insert("mpris:trackid".into(), OwnedValue::from(path.into_inner()));
            }
            map.insert(
                "mpris:length".into(),
                OwnedValue::from(self.duration_ms.saturating_mul(1000) as i64),
            );
            map.insert("xesam:title".into(), text_value(&self.title));
            if !self.artists.is_empty() {
                if let Ok(v) = OwnedValue::try_from(Value::from(self.artists.clone())) {
                    map.insert("xesam:artist".into(), v);
                }
            }
            if let Some(album) = &self.album {
                if !album.is_empty() {
                    map.insert("xesam:album".into(), text_value(album));
                }
            }
            if let Some(art_url) = &self.art_url {
                if !art_url.is_empty() {
                    map.insert("mpris:artUrl".into(), text_value(art_url));
                }
            }
            map
        }
    }

    fn track_id(uri: &str) -> String {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in uri.bytes() {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("/org/moodify/track/{hash:016x}")
    }

    struct MprisPlayer {
        state: Arc<Mutex<MprisState>>,
        player: Player,
        direction: Arc<AtomicI8>,
    }

    impl MprisPlayer {
        fn with_state<R>(&self, f: impl FnOnce(&MprisState) -> R) -> R {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            f(&guard)
        }
        fn lock_state(&self) -> std::sync::MutexGuard<'_, MprisState> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    #[interface(name = "org.mpris.MediaPlayer2.Player")]
    impl MprisPlayer {
        #[zbus(property)]
        fn playback_status(&self) -> String {
            self.with_state(|s| s.status.to_string())
        }
        #[zbus(property)]
        fn loop_status(&self) -> String {
            self.with_state(|s| s.loop_status.to_string())
        }
        #[zbus(property)]
        fn set_loop_status(&self, value: String) {
            let (mode, name) = match value.as_str() {
                "Playlist" => (RepeatMode::Context, "Playlist"),
                "Track" => (RepeatMode::Track, "Track"),
                _ => (RepeatMode::Off, "None"),
            };
            self.lock_state().loop_status = name;
            self.player.set_repeat(mode);
        }
        #[zbus(property)]
        fn rate(&self) -> f64 {
            1.0
        }
        #[zbus(property)]
        fn shuffle(&self) -> bool {
            self.with_state(|s| s.shuffle)
        }
        #[zbus(property)]
        fn set_shuffle(&self, value: bool) {
            self.lock_state().shuffle = value;
            self.player.set_shuffle(value);
        }
        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, OwnedValue> {
            self.with_state(|s| s.metadata())
        }
        #[zbus(property)]
        fn volume(&self) -> f64 {
            f64::from(self.player.snapshot().volume.clamp(0.0, 1.0))
        }
        #[zbus(property)]
        fn position(&self) -> i64 {
            self.player.snapshot().position_ms.saturating_mul(1000) as i64
        }
        #[zbus(property)]
        fn can_play(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn can_pause(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn can_seek(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn can_go_next(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn can_go_previous(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn can_control(&self) -> bool {
            true
        }

        fn next(&self) {
            self.direction.store(1, Ordering::Relaxed);
            self.player.next();
        }
        fn previous(&self) {
            self.direction.store(-1, Ordering::Relaxed);
            self.player.previous();
        }
        fn pause(&self) {
            let a = self.player.snapshot();
            if a.is_playing() {
                self.player.toggle_pause();
            }
        }
        fn play(&self) {
            let a = self.player.snapshot();
            if a.paused && a.now_playing.is_some() {
                self.player.toggle_pause();
            }
        }
        fn play_pause(&self) {
            let a = self.player.snapshot();
            if a.now_playing.is_some() {
                self.player.toggle_pause();
            }
        }
        fn stop(&self) {
            self.player.stop();
        }
        fn seek(&self, offset: i64) {
            let a = self.player.snapshot();
            let current = a.position_ms as i64;
            let maximum = a.duration_ms as i64;
            let target = current
                .saturating_add(offset / 1000)
                .clamp(0, maximum.max(0));
            self.player.seek_ms(target as u64);
            self.lock_state().pending_seek = Some(target.saturating_mul(1000));
        }
        fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
            let duration_ms = {
                let state = self.lock_state();
                if state.track_id != track_id.as_str() {
                    return;
                }
                state.duration_ms
            };
            let maximum = duration_ms.saturating_mul(1000) as i64;
            let target = position.clamp(0, maximum.max(0));
            self.player.seek_ms((target / 1000) as u64);
            self.lock_state().pending_seek = Some(target);
        }
    }

    pub struct Media {
        conn: Connection,
        state: Arc<Mutex<MprisState>>,
        last_uri: Option<String>,
        last_pos_ms: u64,
        last_at: Instant,
        pub direction: Arc<AtomicI8>,
    }

    impl Media {
        pub fn start(_w: &Window, player: &Player) -> Option<Self> {
            Self::attach(player)
        }

        fn attach(player: &Player) -> Option<Self> {
            let direction = Arc::new(AtomicI8::new(0));
            let state = Arc::new(Mutex::new(MprisState::default()));
            let iface = MprisPlayer {
                state: state.clone(),
                player: player.clone(),
                direction: direction.clone(),
            };
            let conn = zbus::blocking::connection::Builder::session()
                .ok()?
                .name(BUS_NAME)
                .ok()?
                .serve_at(OBJECT_PATH, MprisRoot)
                .ok()?
                .serve_at(OBJECT_PATH, iface)
                .ok()?
                .build()
                .ok()?;
            Some(Self {
                conn,
                state,
                last_uri: None,
                last_pos_ms: 0,
                last_at: Instant::now(),
                direction,
            })
        }

        fn notify(&self, props: &[&'static str]) -> Result<(), ()> {
            let iface_ref = self
                .conn
                .object_server()
                .interface::<_, MprisPlayer>(OBJECT_PATH)
                .map_err(|_| ())?;
            let iface = iface_ref.get();
            for name in props {
                let result = match *name {
                    "PlaybackStatus" => {
                        zbus::block_on(iface.playback_status_changed(iface_ref.signal_emitter()))
                    }
                    "Metadata" => {
                        zbus::block_on(iface.metadata_changed(iface_ref.signal_emitter()))
                    }
                    "LoopStatus" => {
                        zbus::block_on(iface.loop_status_changed(iface_ref.signal_emitter()))
                    }
                    "Shuffle" => zbus::block_on(iface.shuffle_changed(iface_ref.signal_emitter())),
                    _ => Ok(()),
                };
                result.map_err(|_| ())?;
            }
            Ok(())
        }

        pub fn sync(&mut self, a: &PlayerState) -> Result<(), ()> {
            let now = Instant::now();
            let elapsed_ms = now.duration_since(self.last_at).as_millis() as i64;
            let mut changed: Vec<&'static str> = Vec::new();
            let mut seek_signal: Option<i64> = None;
            let uri = a.now_playing.as_ref().map(|s| s.uri.clone());
            let track_changed = uri != self.last_uri;
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let status = if a.now_playing.is_none() {
                    "Stopped"
                } else if a.is_playing() || a.audio_loading {
                    "Playing"
                } else if a.paused {
                    "Paused"
                } else {
                    "Stopped"
                };
                if state.status != status {
                    state.status = status;
                    changed.push("PlaybackStatus");
                }
                let loop_status = match a.repeat {
                    RepeatMode::Off => "None",
                    RepeatMode::Context => "Playlist",
                    RepeatMode::Track => "Track",
                };
                if state.loop_status != loop_status {
                    state.loop_status = loop_status;
                    changed.push("LoopStatus");
                }
                if state.shuffle != a.shuffle {
                    state.shuffle = a.shuffle;
                    changed.push("Shuffle");
                }
                if track_changed {
                    state.track_id = uri.as_deref().map(track_id).unwrap_or_default();
                    if let Some(song) = &a.now_playing {
                        state.title = song.title.clone();
                        state.artists = if !song.artists.is_empty() {
                            song.artists.iter().map(|x| x.name.clone()).collect()
                        } else if !song.artist_names.is_empty() {
                            vec![song.artist_names.clone()]
                        } else {
                            Vec::new()
                        };
                        state.album = song.album.as_ref().map(|x| x.name.clone());
                        state.art_url = song.art.pick_remote(640).filter(|u| !u.is_empty());
                        state.duration_ms = song.duration_ms;
                    } else {
                        state.title.clear();
                        state.artists.clear();
                        state.album = None;
                        state.art_url = None;
                        state.duration_ms = 0;
                    }
                    changed.push("Metadata");
                } else if let Some(song) = &a.now_playing {
                    let art_url = song.art.pick_remote(640).filter(|u| !u.is_empty());
                    if state.duration_ms != song.duration_ms || state.art_url != art_url {
                        state.duration_ms = song.duration_ms;
                        state.art_url = art_url;
                        changed.push("Metadata");
                    }
                }
                if let Some(pos) = state.pending_seek.take() {
                    seek_signal = Some(pos);
                }
            }
            if seek_signal.is_none() && !track_changed {
                let actual = a.position_ms as i64 - self.last_pos_ms as i64;
                let expected = if a.is_playing() { elapsed_ms } else { 0 };
                if (actual - expected).abs() > 1500 {
                    seek_signal = Some(a.position_ms.saturating_mul(1000) as i64);
                }
            }
            self.last_uri = uri;
            self.last_pos_ms = a.position_ms;
            self.last_at = now;
            if !changed.is_empty() {
                self.notify(&changed)?;
            }
            if let Some(pos) = seek_signal {
                self.conn
                    .emit_signal(None::<&str>, OBJECT_PATH, PLAYER_IFACE, "Seeked", &(pos,))
                    .map_err(|_| ())?;
            }
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn metadata_has_mpris_fields() {
            let state = MprisState {
                track_id: track_id("spotify:track:abc"),
                title: "Title".into(),
                artists: vec!["A".into(), "B".into()],
                album: Some("Album".into()),
                art_url: Some("https://i.scdn.co/image/abc".into()),
                duration_ms: 61_000,
                ..Default::default()
            };
            let m = state.metadata();
            assert!(m.contains_key("mpris:trackid"));
            assert!(m.contains_key("xesam:title"));
            assert!(m.contains_key("xesam:artist"));
            assert!(m.contains_key("xesam:album"));
            assert_eq!(
                String::try_from(m["mpris:artUrl"].try_clone().unwrap()).unwrap(),
                "https://i.scdn.co/image/abc"
            );
            assert!(m.contains_key("mpris:length"));

            let without_art = MprisState {
                art_url: None,
                ..state
            };
            assert!(!without_art.metadata().contains_key("mpris:artUrl"));
        }

        #[test]
        fn track_ids_are_object_paths_and_unique() {
            let a = track_id("spotify:track:abc");
            let b = track_id("spotify:track:def");
            assert!(a.starts_with("/org/moodify/track/"));
            assert_ne!(a, b);
            assert!(OwnedObjectPath::try_from(a).is_ok());
        }

        #[test]
        #[ignore = "requires a D-Bus session bus and a dummy token"]
        fn live_mpris_service() {
            use moodify_spotify::catalog::{AlbumRef, ArtistRef, ImageSource, Track};
            let data = std::env::temp_dir().join(format!("moodify-mpris-{}", std::process::id()));
            std::env::set_var("XDG_DATA_HOME", &data);
            std::env::set_var("SPOTIFY_ACCESS_TOKEN", "test-token");
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let session = rt
                .block_on(moodify_spotify::AuthSession::from_default())
                .expect("test session");
            let player = Player::spawn(session);
            let mut media = Media::attach(&player).expect("session bus");
            let mut state = PlayerState::default();
            let mut song = Track::default();
            song.uri = "spotify:track:moodifytest".into();
            song.title = "Test Title".into();
            song.artist_names = "Test Artist".into();
            song.artists = vec![ArtistRef {
                uri: "spotify:artist:1".into(),
                name: "Test Artist".into(),
            }];
            song.album = Some(AlbumRef {
                uri: "spotify:album:1".into(),
                name: "Test Album".into(),
            });
            song.art.sources.push(ImageSource {
                url: "https://i.scdn.co/image/testcover".into(),
                width: Some(640),
                height: Some(640),
            });
            song.duration_ms = 123_000;
            state.now_playing = Some(song);
            state.playing = true;
            state.duration_ms = 123_000;
            state.position_ms = 5_000;
            state.repeat = RepeatMode::Context;
            state.shuffle = true;
            media.sync(&state).unwrap();

            let conn = Connection::session().unwrap();
            let reply = conn
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "GetNameOwner",
                    &(BUS_NAME,),
                )
                .unwrap();
            let owner: String = reply.body().deserialize().unwrap();
            assert!(owner.starts_with(':'));

            let reply = conn
                .call_method(
                    Some(BUS_NAME),
                    OBJECT_PATH,
                    Some("org.freedesktop.DBus.Properties"),
                    "GetAll",
                    &(PLAYER_IFACE,),
                )
                .unwrap();
            let props: HashMap<String, OwnedValue> = reply.body().deserialize().unwrap();
            let text = |v: &OwnedValue| String::try_from(v.try_clone().unwrap()).unwrap();
            assert_eq!(text(&props["PlaybackStatus"]), "Playing");
            assert!(bool::try_from(&props["Shuffle"]).unwrap());
            assert_eq!(text(&props["LoopStatus"]), "Playlist");
            let metadata: HashMap<String, OwnedValue> =
                HashMap::try_from(props["Metadata"].try_clone().unwrap()).unwrap();
            assert_eq!(text(&metadata["xesam:title"]), "Test Title");
            assert_eq!(
                text(&metadata["mpris:artUrl"]),
                "https://i.scdn.co/image/testcover"
            );
            assert_eq!(
                i64::try_from(&metadata["mpris:length"]).unwrap(),
                123_000_000
            );
            assert!(metadata.contains_key("mpris:trackid"));

            let reply = conn
                .call_method(
                    Some(BUS_NAME),
                    OBJECT_PATH,
                    Some("org.freedesktop.DBus.Properties"),
                    "Get",
                    &("org.mpris.MediaPlayer2", "Identity"),
                )
                .unwrap();
            let identity: OwnedValue = reply.body().deserialize().unwrap();
            assert_eq!(String::try_from(identity).unwrap(), "Moodify");

            conn.call_method(
                Some(BUS_NAME),
                OBJECT_PATH,
                Some(PLAYER_IFACE),
                "PlayPause",
                &(),
            )
            .unwrap();
            state.playing = false;
            state.paused = true;
            media.sync(&state).unwrap();
            let reply = conn
                .call_method(
                    Some(BUS_NAME),
                    OBJECT_PATH,
                    Some("org.freedesktop.DBus.Properties"),
                    "Get",
                    &(PLAYER_IFACE, "PlaybackStatus"),
                )
                .unwrap();
            let status: OwnedValue = reply.body().deserialize().unwrap();
            assert_eq!(String::try_from(status).unwrap(), "Paused");
            let _ = std::fs::remove_dir_all(&data);
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::Media;

#[cfg(target_os = "macos")]
mod macos {
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSDictionary, NSNumber, NSString};
    use objc2_media_player::{
        MPChangePlaybackPositionCommandEvent, MPMediaItemPropertyAlbumTitle,
        MPMediaItemPropertyArtist, MPMediaItemPropertyPlaybackDuration, MPMediaItemPropertyTitle,
        MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime,
        MPNowPlayingInfoPropertyPlaybackRate, MPNowPlayingPlaybackState, MPRemoteCommand,
        MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
    };
    use rust_glass::winit::window::Window;
    use moodify_playback::{Player, PlayerState};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicI8, Ordering};
    use std::sync::Arc;

    type Event = NonNull<MPRemoteCommandEvent>;
    type Status = MPRemoteCommandHandlerStatus;

    struct CommandTarget {
        command: Retained<MPRemoteCommand>,
        target: Retained<AnyObject>,
    }

    pub struct Media {
        center: Retained<MPNowPlayingInfoCenter>,
        targets: Vec<CommandTarget>,
        last_uri: Option<String>,
        last_status: u8,
        last_duration_ms: u64,
        at: u64,
        pub direction: Arc<AtomicI8>,
    }

    impl Drop for Media {
        fn drop(&mut self) {
            for t in &self.targets {
                unsafe {
                    t.command.removeTarget(Some(&t.target));
                    t.command.setEnabled(false);
                }
            }
            unsafe {
                self.center.setNowPlayingInfo(None);
                self.center
                    .setPlaybackState(MPNowPlayingPlaybackState::Stopped);
            }
        }
    }

    impl Media {
        fn attach<F>(&mut self, command: Retained<MPRemoteCommand>, handler: F)
        where
            F: Fn(Event) -> Status + 'static,
        {
            let block: RcBlock<dyn Fn(Event) -> Status> = RcBlock::new(handler);
            unsafe {
                let target = command.addTargetWithHandler(&block);
                command.setEnabled(true);
                self.targets.push(CommandTarget { command, target });
            }
        }

        pub fn start(_w: &Window, player: &Player) -> Option<Self> {
            let center = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };
            let info = unsafe { MPNowPlayingInfoCenter::defaultCenter() };
            let mut media = Self {
                center: info,
                targets: Vec::new(),
                last_uri: None,
                last_status: 0,
                last_duration_ms: 0,
                at: 0,
                direction: Arc::new(AtomicI8::new(0)),
            };

            let p = player.clone();
            media.attach(unsafe { center.playCommand() }, move |_| {
                let a = p.snapshot();
                if a.paused && a.now_playing.is_some() {
                    p.toggle_pause();
                }
                Status::Success
            });

            let p = player.clone();
            media.attach(unsafe { center.pauseCommand() }, move |_| {
                let a = p.snapshot();
                if a.is_playing() {
                    p.toggle_pause();
                }
                Status::Success
            });

            let p = player.clone();
            media.attach(unsafe { center.togglePlayPauseCommand() }, move |_| {
                let a = p.snapshot();
                if a.now_playing.is_some() {
                    p.toggle_pause();
                }
                Status::Success
            });

            let p = player.clone();
            let dir = media.direction.clone();
            media.attach(unsafe { center.nextTrackCommand() }, move |_| {
                dir.store(1, Ordering::Relaxed);
                p.next();
                Status::Success
            });

            let p = player.clone();
            let dir = media.direction.clone();
            media.attach(unsafe { center.previousTrackCommand() }, move |_| {
                dir.store(-1, Ordering::Relaxed);
                p.previous();
                Status::Success
            });

            let p = player.clone();
            media.attach(
                unsafe { center.changePlaybackPositionCommand().into_super() },
                move |event| {
                    let event = unsafe { event.as_ref() };
                    let Some(event) = event.downcast_ref::<MPChangePlaybackPositionCommandEvent>()
                    else {
                        return Status::CommandFailed;
                    };
                    let duration = p.snapshot().duration_ms;
                    let target = (unsafe { event.positionTime() }.max(0.0) * 1000.0).round();
                    p.seek_ms(target.min(duration as f64) as u64);
                    Status::Success
                },
            );

            Some(media)
        }

        pub fn sync(&mut self, a: &PlayerState) -> Result<(), ()> {
            let Some(song) = &a.now_playing else {
                if self.last_status != 0 {
                    unsafe {
                        self.center.setNowPlayingInfo(None);
                        self.center
                            .setPlaybackState(MPNowPlayingPlaybackState::Stopped);
                    }
                    self.last_uri = None;
                    self.last_status = 0;
                    self.last_duration_ms = 0;
                    self.at = 0;
                }
                return Ok(());
            };
            let status = if a.is_playing() || a.audio_loading {
                1u8
            } else if a.paused {
                2u8
            } else {
                0u8
            };
            if status == 0 {
                if self.last_status != 0 {
                    unsafe {
                        self.center.setNowPlayingInfo(None);
                        self.center
                            .setPlaybackState(MPNowPlayingPlaybackState::Stopped);
                    }
                    self.last_uri = None;
                    self.last_status = 0;
                    self.last_duration_ms = 0;
                    self.at = 0;
                }
                return Ok(());
            }
            let changed_track = self.last_uri.as_deref() != Some(song.uri.as_str())
                || self.last_duration_ms != song.duration_ms;
            let changed_status = self.last_status != status;
            let position_drift = self.at.abs_diff(a.position_ms) >= 1000;
            if changed_track || changed_status || position_drift {
                let playing = status == 1;
                let title = NSString::from_str(&song.title);
                let artist = NSString::from_str(&song.artist_names);
                let duration = NSNumber::numberWithDouble(a.duration_ms as f64 / 1000.0);
                let elapsed =
                    NSNumber::numberWithDouble(a.position_ms.min(a.duration_ms) as f64 / 1000.0);
                let rate = NSNumber::numberWithDouble(if playing { 1.0 } else { 0.0 });
                let mut keys: Vec<&NSString> = unsafe {
                    vec![
                        &*MPMediaItemPropertyTitle,
                        &*MPMediaItemPropertyArtist,
                        &*MPMediaItemPropertyPlaybackDuration,
                        &*MPNowPlayingInfoPropertyElapsedPlaybackTime,
                        &*MPNowPlayingInfoPropertyPlaybackRate,
                    ]
                };
                let mut values: Vec<Retained<AnyObject>> = vec![
                    title.into(),
                    artist.into(),
                    duration.into(),
                    elapsed.into(),
                    rate.into(),
                ];
                if let Some(album) = &song.album {
                    if !album.name.is_empty() {
                        keys.push(unsafe { &*MPMediaItemPropertyAlbumTitle });
                        values.push(NSString::from_str(&album.name).into());
                    }
                }
                let info: Retained<NSDictionary<NSString, AnyObject>> =
                    NSDictionary::from_retained_objects(&keys, &values);
                unsafe {
                    self.center.setNowPlayingInfo(Some(&info));
                    self.center.setPlaybackState(if playing {
                        MPNowPlayingPlaybackState::Playing
                    } else {
                        MPNowPlayingPlaybackState::Paused
                    });
                }
                self.last_uri = Some(song.uri.clone());
                self.last_status = status;
                self.last_duration_ms = song.duration_ms;
                self.at = a.position_ms;
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::Media;

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
pub struct Media {
    pub direction: Arc<std::sync::atomic::AtomicI8>,
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
impl Media {
    pub fn start(_w: &Window, _player: &Player) -> Option<Self> {
        None
    }
    pub fn sync(&mut self, _a: &PlayerState) -> Result<(), ()> {
        Ok(())
    }
}

/// AppUserModelID shared with the Moodify Qt/Rust apps: the Start Menu
/// shortcut stamped with it is how Windows names this app in SMTC,
/// Quick Settings and toasts (instead of "Unknown app").
#[cfg(windows)]
pub const APP_USER_MODEL_ID: &str = "Novencry.Moodify";

/// Best-effort diagnostics for SMTC identity/art, appended to
/// `smtc.log` in the data dir (helps diagnose "Unknown app" cases).
#[cfg(windows)]
fn smtc_log(msg: &str) {
    use std::io::Write;
    let path = moodify_spotify::user_data::data_dir().join("smtc.log");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{msg}");
    }
}

/// Process identity, set before any window exists: explicit AUMID for
/// shell integration, plus a per-app high-performance GPU preference.
#[cfg(windows)]
pub fn init_windows_identity() {
    let wide: Vec<u16> = APP_USER_MODEL_ID
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hr = unsafe {
        windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
            windows::core::PCWSTR(wide.as_ptr()),
        )
    };
    smtc_log(&format!("SetCurrentProcessExplicitAppUserModelID({APP_USER_MODEL_ID}) -> {hr:?}"));
    if let Ok(exe) = std::env::current_exe() {
        if let Ok(key) = windows_registry::CURRENT_USER
            .options()
            .read()
            .write()
            .create()
            .open(r"Software\Microsoft\DirectX\UserGpuPreferences")
        {
            let _ = key.set_string(&exe.to_string_lossy(), "GpuPreference=2;");
        }
    }
}

#[cfg(windows)]
fn init_apartment_once() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Either apartment can call the out-of-process WinRT objects;
        // RPC_E_CHANGED_MODE (already initialized by the host) is fine.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
    });
}

#[cfg(windows)]
fn shortcut_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        candidates.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Moodify.lnk"),
        );
    }
    if let Some(program_data) = std::env::var_os("ProgramData") {
        let common = PathBuf::from(program_data)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        candidates.push(common.join("Moodify").join("Moodify.lnk"));
        candidates.push(common.join("Moodify.lnk"));
    }
    candidates
}

#[cfg(windows)]
fn make_shell_link() -> Option<windows::Win32::UI::Shell::IShellLinkW> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::IShellLinkW;
    let clsid = windows::core::GUID::from_u128(0x0002_1401_0000_0000_c000_0000_0000_0046);
    let link: Result<IShellLinkW> = unsafe {
        CoCreateInstance(&clsid, None::<&windows::core::IUnknown>, CLSCTX_INPROC_SERVER)
    };
    link.ok()
}

#[cfg(windows)]
fn apply_app_user_model_id(link: &windows::Win32::UI::Shell::IShellLinkW) -> bool {
    use windows::core::Interface;
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

    let Ok(store) = link.cast::<IPropertyStore>() else {
        return false;
    };
    unsafe {
        if let Ok(mut current) = store.GetValue(&PKEY_AppUserModel_ID) {
            let same = current.Anonymous.Anonymous.vt == VT_LPWSTR
                && !current.Anonymous.Anonymous.Anonymous.pwszVal.0.is_null()
                && current
                    .Anonymous
                    .Anonymous
                    .Anonymous
                    .pwszVal
                    .to_string()
                    .unwrap_or_default()
                    == APP_USER_MODEL_ID;
            let _ = PropVariantClear(&mut current);
            if same {
                return true;
            }
        }
        let wide: Vec<u16> = APP_USER_MODEL_ID
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let size = wide.len() * std::mem::size_of::<u16>();
        let ptr = CoTaskMemAlloc(size);
        if ptr.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, size);
        let mut value = PROPVARIANT::default();
        (*value.Anonymous.Anonymous).vt = VT_LPWSTR;
        (*value.Anonymous.Anonymous).Anonymous.pwszVal = windows::core::PWSTR(ptr as *mut u16);
        let set_result = store.SetValue(&PKEY_AppUserModel_ID, &value);
        let commit_result = if set_result.is_ok() {
            store.Commit()
        } else {
            set_result
        };
        let _ = PropVariantClear(&mut value);
        commit_result.is_ok()
    }
}

#[cfg(windows)]
fn save_shell_link(link: &windows::Win32::UI::Shell::IShellLinkW, path: &Path) -> bool {
    use windows::core::Interface;
    use windows::Win32::System::Com::IPersistFile;
    let Ok(file) = link.cast::<IPersistFile>() else {
        return false;
    };
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe { file.Save(windows::core::PCWSTR(wide.as_ptr()), true).is_ok() }
}

#[cfg(windows)]
fn load_shell_link(link: &windows::Win32::UI::Shell::IShellLinkW, path: &Path) -> bool {
    use windows::core::Interface;
    use windows::Win32::System::Com::{IPersistFile, STGM_READ};
    let Ok(file) = link.cast::<IPersistFile>() else {
        return false;
    };
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe { file.Load(windows::core::PCWSTR(wide.as_ptr()), STGM_READ).is_ok() }
}

#[cfg(windows)]
fn stamp_shortcut(path: &Path) -> bool {
    let Some(link) = make_shell_link() else {
        return false;
    };
    load_shell_link(&link, path) && apply_app_user_model_id(&link) && save_shell_link(&link, path)
}

#[cfg(windows)]
fn create_shortcut(path: &Path, exe_path: &Path) -> bool {
    let Some(link) = make_shell_link() else {
        return false;
    };
    let exe_h = HSTRING::from(exe_path.to_string_lossy().into_owned());
    let dir_h = HSTRING::from(
        exe_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let desc_h = HSTRING::from("Moodify");
    unsafe {
        if link.SetPath(&exe_h).is_err()
            || link.SetWorkingDirectory(&dir_h).is_err()
            || link.SetDescription(&desc_h).is_err()
            || link.SetIconLocation(&exe_h, 0).is_err()
        {
            return false;
        }
    }
    apply_app_user_model_id(&link) && save_shell_link(&link, path)
}

/// Sets the AUMID on this specific HWND's property store — the
/// per-window binding SMTC actually reads for its app identity,
/// independent of process/shortcut associations.
#[cfg(windows)]
fn stamp_window_aumid(hwnd: HWND) -> bool {
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IPropertyStore, SHGetPropertyStoreForWindow,
    };
    let result = (|| -> Result<()> {
        let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd)? };
        let wide: Vec<u16> = APP_USER_MODEL_ID
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let size = wide.len() * std::mem::size_of::<u16>();
        let ptr = unsafe { CoTaskMemAlloc(size) };
        if ptr.is_null() {
            return Err(windows::core::Error::from_hresult(
                windows::core::HRESULT::from_win32(14),
            ));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, size)
        };
        let mut value = PROPVARIANT::default();
        unsafe {
            (*value.Anonymous.Anonymous).vt = VT_LPWSTR;
            (*value.Anonymous.Anonymous).Anonymous.pwszVal =
                windows::core::PWSTR(ptr as *mut u16);
            let commit = store
                .SetValue(&PKEY_AppUserModel_ID, &value)
                .and_then(|()| store.Commit());
            let _ = PropVariantClear(&mut value);
            commit
        }
    })();
    if let Err(e) = &result {
        smtc_log(&format!("stamp_window_aumid FAILED: {e}"));
    }
    result.is_ok()
}

/// Ensures a Start Menu shortcut carrying our AUMID exists (stamping an
/// existing one in place, or creating the per-user one once — a user
/// deletion is respected via a marker file, like Moodify's setting).
#[cfg(windows)]
fn ensure_start_menu_shortcut() {
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let exe_string = exe_path.to_string_lossy().into_owned();
    let candidates = shortcut_candidates();
    for candidate in &candidates {
        if candidate.exists() {
            if stamp_shortcut(candidate) {
                smtc_log(&format!("shortcut stamped: {}", candidate.display()));
                return;
            }
            smtc_log(&format!("shortcut stamp FAILED: {}", candidate.display()));
            break;
        }
    }
    let marker = moodify_spotify::user_data::data_dir().join("shell-shortcut-target.txt");
    let created_target = std::fs::read_to_string(&marker)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if created_target == exe_string {
        smtc_log("shortcut: user deletion respected (marker matches exe)");
        return;
    }
    let Some(user_lnk) = candidates.first() else {
        return;
    };
    if create_shortcut(user_lnk, &exe_path) {
        smtc_log(&format!("shortcut created: {}", user_lnk.display()));
        let _ = std::fs::write(&marker, &exe_string);
    } else {
        smtc_log(&format!("shortcut create FAILED: {}", user_lnk.display()));
    }
}

/// Cover-art cache path for the SMTC thumbnail (one PNG per track URI).
#[cfg(windows)]
fn art_cache_path(uri: &str, url: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut hasher);
    url.hash(&mut hasher);
    moodify_spotify::user_data::data_dir()
        .join("smtc-art")
        .join(format!("{:016x}.png", hasher.finish()))
}

#[cfg(windows)]
fn save_png_atomic(img: &image::DynamicImage, dest: &Path) -> bool {
    let Some(parent) = dest.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    let tmp = dest.with_extension("tmp");
    // NOTE: save() infers format from extension — `.tmp` would fail;
    // always write PNG explicitly.
    if img.save_with_format(&tmp, image::ImageFormat::Png).is_ok() {
        std::fs::rename(&tmp, dest).is_ok()
    } else {
        false
    }
}

#[cfg(windows)]
fn spawn_art_download(url: String, dest: PathBuf) {
    std::thread::spawn(move || {
        let fetched = (|| -> Option<()> {
            let client = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .ok()?;
            let resp = client
                .get(&url)
                .header("User-Agent", "Moodify/1.0")
                .send()
                .ok()?;
            let status = resp.status();
            let bytes = resp.bytes().ok()?;
            let img = image::load_from_memory(&bytes).ok()?;
            let img = img.thumbnail(480, 480);
            if save_png_atomic(&img, &dest) {
                smtc_log(&format!("art saved ({status}) -> {}", dest.display()));
                Some(())
            } else {
                smtc_log(&format!("art save FAILED ({status}) -> {}", dest.display()));
                None
            }
        })();
        if fetched.is_none() {
            smtc_log(&format!("art fetch/decode FAILED for {url}"));
        }
    });
}

/// Local files have no art URL — extract the embedded cover instead.
#[cfg(windows)]
fn spawn_embedded_art(src: PathBuf, dest: PathBuf) {
    std::thread::spawn(move || {
        let png = moodify_bridge::embedded_cover_png(&src);
        match png {
            Some(bytes) => match image::load_from_memory(&bytes) {
                Ok(img) => {
                    let img = img.thumbnail(480, 480);
                    if save_png_atomic(&img, &dest) {
                        smtc_log(&format!("embedded art saved -> {}", dest.display()));
                    } else {
                        smtc_log("embedded art save FAILED");
                    }
                }
                Err(_) => {
                    // Already PNG bytes from the bridge fallback path.
                    let Some(parent) = dest.parent() else { return };
                    if std::fs::create_dir_all(parent).is_ok() {
                        let tmp = dest.with_extension("tmp");
                        if std::fs::write(&tmp, &bytes).is_ok() {
                            let _ = std::fs::rename(&tmp, &dest);
                        }
                    }
                }
            },
            None => smtc_log(&format!(
                "no embedded art in {}",
                src.display()
            )),
        }
    });
}

#[cfg(windows)]
fn apply_thumbnail(d: &DisplayUpdater, path: &Path) -> Result<()> {
    let result = (|| -> Result<()> {
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(
            path.to_string_lossy().into_owned(),
        ))?
        .join()?;
        let reference = RandomAccessStreamReference::CreateFromFile(&file)?;
        d.SetThumbnail(&reference)
    })();
    if let Err(e) = &result {
        smtc_log(&format!("apply_thumbnail FAILED {}: {e}", path.display()));
    }
    result
}

#[cfg(windows)]
pub struct Media {
    controls: Controls,
    keys: i64,
    seek: Option<i64>,
    last: Option<(String, Status)>,
    at: u64,
    art_path: Option<PathBuf>,
    thumb_applied: bool,
    pub direction: Arc<AtomicI8>,
}
#[cfg(windows)]
impl Drop for Media {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.keys);
        if let Some(token) = self.seek {
            let _ = self.controls.RemovePlaybackPositionChangeRequested(token);
        }
        let _ = self.controls.SetIsEnabled(false);
        if let Ok(d) = self.controls.DisplayUpdater() {
            let _ = d.ClearAll();
            let _ = d.Update();
        }
    }
}
#[cfg(windows)]
impl Media {
    pub fn start(w: &Window, player: &Player) -> Option<Self> {
        let RawWindowHandle::Win32(handle) = w.window_handle().ok()?.as_raw() else {
            return None;
        };
        Self::attach(HWND(handle.hwnd.get() as _), player).ok()
    }
    fn attach(hwnd: HWND, player: &Player) -> Result<Self> {
        init_apartment_once();
        ensure_start_menu_shortcut();
        let stamped = stamp_window_aumid(hwnd);
        smtc_log(&format!("stamp_window_aumid -> {stamped}"));
        let api = factory::<Controls, ISystemMediaTransportControlsInterop>()?;
        // The winit host owns this HWND for the entire media session.
        let controls: Controls = unsafe { api.GetForWindow(hwnd)? };
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsStopEnabled(true)?;
        let p = player.clone();
        let direction = Arc::new(AtomicI8::new(0));
        let dir = direction.clone();
        let keys = controls.ButtonPressed(&TypedEventHandler::<Controls, Press>::new(
            move |_, args| {
                if let Some(event) = args.as_ref() {
                    if let Some(cmd) = command(event.Button()?, p.snapshot().is_playing()) {
                        match cmd {
                            PlayerCommand::Next => dir.store(1, Ordering::Relaxed),
                            PlayerCommand::Previous => dir.store(-1, Ordering::Relaxed),
                            _ => (),
                        }
                        p.send(cmd)
                    }
                }
                Ok(())
            },
        ))?;
        let p = player.clone();
        let seek = controls
            .PlaybackPositionChangeRequested(&TypedEventHandler::<Controls, Seek>::new(
                move |_, args| {
                    if let Some(e) = args.as_ref() {
                        p.seek_ms(
                            (e.RequestedPlaybackPosition()?.Duration.max(0) as u64 / 10000)
                                .min(p.snapshot().duration_ms),
                        )
                    }
                    Ok(())
                },
            ))
            .ok();
        Ok(Self {
            controls,
            keys,
            seek,
            last: None,
            at: 0,
            art_path: None,
            thumb_applied: false,
            direction,
        })
    }
    pub fn sync(&mut self, a: &PlayerState) -> Result<()> {
        let Some(song) = &a.now_playing else {
            if self.last.take().is_some() {
                self.controls.SetPlaybackStatus(Status::Stopped)?;
                self.controls.SetIsEnabled(false)?
            }
            return Ok(());
        };
        let status = if a.is_playing() {
            Status::Playing
        } else {
            Status::Paused
        };
        let changed = self.last.as_ref().is_none_or(|(u, _)| u != &song.uri);
        if changed {
            let d = self.controls.DisplayUpdater()?;
            d.ClearAll()?;
            d.SetType(MediaPlaybackType::Music)?;
            let m = d.MusicProperties()?;
            m.SetTitle(&HSTRING::from(&song.title))?;
            m.SetArtist(&HSTRING::from(&song.artist_names))?;
            if let Some(album) = &song.album {
                m.SetAlbumTitle(&HSTRING::from(&album.name))?
            }
            // Cover art: apply the cached PNG now, or download it in the
            // background and apply on a later sync (below).
            self.thumb_applied = false;
            self.art_path = None;
            if let Some(art_url) = song.art.pick_remote(300) {
                let dest = art_cache_path(&song.uri, &art_url);
                if dest.is_file() {
                    if apply_thumbnail(&d, &dest).is_ok() {
                        self.thumb_applied = true;
                    }
                } else {
                    spawn_art_download(art_url, dest.clone());
                }
                self.art_path = Some(dest);
            } else {
                // No art URL (typical for local files, paired or not):
                // extract the embedded cover from the audio file itself.
                let local = {
                    let converted = moodify_bridge::to_moodify_track(song);
                    if !converted.local_file.is_empty() {
                        PathBuf::from(converted.local_file)
                    } else {
                        moodify_spotify::local_files::path_for_uri(&song.uri)
                            .unwrap_or_default()
                    }
                };
                if local.is_file() {
                    let dest = art_cache_path(&song.uri, &local.to_string_lossy());
                    if dest.is_file() {
                        if apply_thumbnail(&d, &dest).is_ok() {
                            self.thumb_applied = true;
                        }
                    } else {
                        spawn_embedded_art(local, dest.clone());
                    }
                    self.art_path = Some(dest);
                }
            }
            d.Update()?;
            self.controls.SetIsEnabled(true)?;
        }
        if !self.thumb_applied {
            if let Some(path) = self.art_path.clone().filter(|p| p.is_file()) {
                if let Ok(d) = self.controls.DisplayUpdater() {
                    if apply_thumbnail(&d, &path).is_ok() {
                        let _ = d.Update();
                        self.thumb_applied = true;
                    }
                }
            }
        }
        if changed || self.last.as_ref().is_none_or(|(_, s)| *s != status) {
            self.controls.SetPlaybackStatus(status)?;
            self.last = Some((song.uri.clone(), status))
        } else if self.at.abs_diff(a.position_ms) < 1000 {
            return Ok(());
        }
        self.at = a.position_ms;
        let t = Timeline::new()?;
        let span = |n: u64| TimeSpan {
            Duration: n as i64 * 10000,
        };
        t.SetStartTime(span(0))?;
        t.SetMinSeekTime(span(0))?;
        t.SetEndTime(span(a.duration_ms))?;
        t.SetMaxSeekTime(span(a.duration_ms))?;
        t.SetPosition(span(a.position_ms.min(a.duration_ms)))?;
        self.controls.UpdateTimelineProperties(&t)
    }
}
#[cfg(windows)]
fn command(button: Button, running: bool) -> Option<PlayerCommand> {
    Some(match button {
        Button::Play if !running => PlayerCommand::TogglePause,
        Button::Pause if running => PlayerCommand::TogglePause,
        Button::Next => PlayerCommand::Next,
        Button::Previous => PlayerCommand::Previous,
        Button::Stop => PlayerCommand::Stop,
        _ => return None,
    })
}
#[cfg(windows)]
#[test]
fn transport_commands_are_idempotent() {
    use PlayerCommand::*;
    assert!(command(Button::Play, true).is_none());
    assert!(command(Button::Pause, false).is_none());
    assert!(matches!(command(Button::Pause, true), Some(TogglePause)));
    assert!(matches!(command(Button::Play, false), Some(TogglePause)));
    assert!(matches!(command(Button::Next, true), Some(Next)));
    assert!(matches!(command(Button::Previous, true), Some(Previous)));
    assert!(matches!(command(Button::Stop, true), Some(Stop)));
}
