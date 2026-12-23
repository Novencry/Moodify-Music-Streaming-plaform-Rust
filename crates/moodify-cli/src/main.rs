use moodify_audio_engine::{decode_audio, DecodedAudio};
use moodify_spotify::playplay::PlayPlayEngine;
use moodify_spotify::{ApiClient, AuthSession, Pathfinder, SpClient};
use moodify_proto::graphql;

fn usage() -> ! {
    eprintln!(
        "usage:\n  moodify-cli login-device [scope]\n  moodify-cli login-status\n  moodify-cli logout\n  moodify-cli whoami\n  moodify-cli profile\n  moodify-cli lyrics <track-uri>\n  moodify-cli canvas <track-uri> [out.mp4]\n  moodify-cli recents [limit]\n  moodify-cli playlist <id|spotify:playlist:...>\n  moodify-cli playlist-full <playlist-uri>\n  moodify-cli liked\n  moodify-cli track <spotify:track:...>\n  moodify-cli episode <spotify:episode:...>\n  moodify-cli show <spotify:show:...> [limit]\n  moodify-cli search <query>\n  moodify-cli home [facet]\n  moodify-cli browse\n  moodify-cli album <spotify:album:...>\n  moodify-cli artist <spotify:artist:...>\n  moodify-cli library\n  moodify-cli like <uri>...\n  moodify-cli unlike <uri>...\n  moodify-cli in-library <uri>...\n  moodify-cli follow <username>...\n  moodify-cli unfollow <username>...\n  moodify-cli following <user-uri>...\n  moodify-cli library-full\n  moodify-cli playlist-create <name>\n  moodify-cli playlist-delete <playlist-uri>\n  moodify-cli playlist-rename <playlist-uri> <name>\n  moodify-cli playlist-add <playlist-uri> <item-uri>... [--top]\n  moodify-cli playlist-remove <playlist-uri> <track-uri>\n  moodify-cli playlist-move <playlist-uri> <uid> <top|bottom>\n  moodify-cli playlist-public <playlist-uri> <true|false>\n  moodify-cli folder-create <name>\n  moodify-cli folder-rename <folder-uri> <name>\n  moodify-cli folder-delete <folder-uri>\n  moodify-cli discord-test <details> <state> [seconds]\n  moodify-cli stream-test <track-or-episode-uri> [seconds] [seek_ms]\n  moodify-cli local-scan <folder>...\n  moodify-cli local-list\n  moodify-cli decode-any <audio-file>\n  moodify-cli player-test <track-or-playlist-uri> [seconds] [seek_ms]\n  moodify-cli query <operationName> [variables-json]\n  moodify-cli queries [filter]\n  moodify-cli audio <track-uri> [out.ogg]\n  moodify-cli play <track-uri> [seconds]\n  moodify-cli play-file <in.ogg> [seconds]\n  moodify-cli decrypt-file <encrypted> <license-response> <out>\n  moodify-cli decode-ogg <in.ogg> [out.wav]"
    );
    std::process::exit(2);
}

fn write_wav(path: &str, audio: &DecodedAudio) -> std::io::Result<()> {
    use std::io::Write;
    let channels = audio.channels.max(1);
    let sample_rate = audio.sample_rate;
    let data_len = (audio.samples.len() * 2) as u32;
    let mut out = std::fs::File::create(path)?;
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + data_len).to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    out.write_all(&16u32.to_le_bytes())?;
    out.write_all(&1u16.to_le_bytes())?;
    out.write_all(&channels.to_le_bytes())?;
    out.write_all(&sample_rate.to_le_bytes())?;
    let byte_rate = sample_rate * channels as u32 * 2;
    out.write_all(&byte_rate.to_le_bytes())?;
    out.write_all(&(channels * 2).to_le_bytes())?;
    out.write_all(&16u16.to_le_bytes())?;
    out.write_all(b"data")?;
    out.write_all(&data_len.to_le_bytes())?;
    for &s in &audio.samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        out.write_all(&v.to_le_bytes())?;
    }
    Ok(())
}

async fn fetch_decrypted_ogg(
    sp: &SpClient,
    uri: &str,
) -> Result<(u32, Vec<u8>), moodify_spotify::SpotifyError> {
    sp.fetch_decrypted_ogg(uri).await
}

fn play_ogg_bytes(data: &[u8], seconds: f64) -> Result<(), std::io::Error> {
    let audio = decode_audio(data).map_err(std::io::Error::other)?;
    println!(
        "decoded sample_rate={} channels={} frames={} duration_ms={}",
        audio.sample_rate,
        audio.channels,
        audio.frames(),
        audio.duration_ms()
    );
    let player =
        moodify_audio_engine::Player::play(&audio.samples, audio.sample_rate, audio.channels)
            .map_err(std::io::Error::other)?;
    if seconds > 0.0 {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
        println!(
            "played position_ms={} total_ms={} finished={}",
            player.position_ms(),
            player.total_ms(),
            player.is_finished()
        );
        return Ok(());
    }
    while !player.is_finished() {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    println!("finished position_ms={}", player.position_ms());
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    if args[0] == "discord-test" {
        use moodify_spotify::discord;
        let details = args.get(1).map(String::as_str).unwrap_or("Moodify");
        let state = args.get(2).map(String::as_str).unwrap_or("Test activity");
        let secs = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(2);
        let client_id = discord::configured_client_id().expect("Discord application ID");
        let presence = discord::spawn_with_client_id(&client_id, discord::configured_asset());
        presence.set(discord::DiscordActivity::now(details, state));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !presence.connected() {
            if std::time::Instant::now() >= until {
                presence.clear();
                eprintln!("Discord did not acknowledge the activity for {client_id}");
                std::process::exit(1);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        println!("Discord accepted the activity for {client_id}");
        std::thread::sleep(std::time::Duration::from_secs(secs));
        presence.clear();
        std::thread::sleep(std::time::Duration::from_millis(300));
        return;
    }
    if args[0] == "queries" {
        let filter = args.get(1).map(|s| s.to_lowercase()).unwrap_or_default();
        for d in graphql::DEFS {
            if filter.is_empty() || d.name.to_lowercase().contains(&filter) {
                println!("{}\t{}\t{}", d.name, d.op, d.hash);
            }
        }
        return;
    }

    if args[0] == "decode-ogg" {
        if args.len() < 2 {
            usage();
        }
        let data = match std::fs::read(&args[1]) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("read: {e}");
                std::process::exit(1);
            }
        };
        match decode_audio(&data) {
            Ok(audio) => {
                println!(
                    "sample_rate={} channels={} frames={} duration_ms={}",
                    audio.sample_rate,
                    audio.channels,
                    audio.frames(),
                    audio.duration_ms()
                );
                if let Some(out) = args.get(2) {
                    if let Err(e) = write_wav(out, &audio) {
                        eprintln!("wav: {e}");
                        std::process::exit(1);
                    }
                    println!("wrote wav {out}");
                }
            }
            Err(e) => {
                eprintln!("decode error: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args[0] == "decrypt-file" {
        if args.len() < 4 {
            usage();
        }
        let result: Result<(), Box<dyn std::error::Error>> = (|| {
            let mut data = std::fs::read(&args[1])?;
            let license = std::fs::read(&args[2])?;
            let mut engine = PlayPlayEngine::new()?;
            let key = engine.derive(&license)?;
            engine.init_cipher(&key)?;
            let total = data.len();
            engine.decrypt(0, &mut data)?;
            std::fs::write(&args[3], &data)?;
            println!(
                "decrypted {} bytes -> {} (magic {:02x?})",
                total,
                args[3],
                &data[..data.len().min(16)]
            );
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if args[0] == "logout" {
        match moodify_spotify::login::logout() {
            Ok(()) => {
                println!("Device-login session removed (dbrts untouched).");
                return;
            }
            Err(e) => {
                eprintln!("logout error: {e}");
                std::process::exit(1);
            }
        }
    }

    if args[0] == "login-status" {
        match moodify_spotify::login::load_stored_session() {
            None => {
                println!("stored session: none (device login not approved yet)");
                return;
            }
            Some(s) => {
                println!(
                    "stored session: refresh_len={} scope={} username_present={}",
                    s.refresh_token.len(),
                    s.scope.as_deref().unwrap_or(""),
                    s.username.is_some()
                );
                match moodify_spotify::login::refresh_stored_session().await {
                    Ok(info) => println!(
                        "refresh_stored: ok expires_in={} rotated={} (persisted)",
                        info.expires_in,
                        info.rotated
                    ),
                    Err(e) => println!("refresh_stored: error {e}"),
                }
                return;
            }
        }
    }

    if args[0] == "login-device" {
        let scope = args
            .get(1)
            .map(String::as_str)
            .unwrap_or(moodify_spotify::login::DEFAULT_SCOPES);
        let shown = std::cell::Cell::new(false);
        match moodify_spotify::await_device_login(scope, |code, status| {
            if status == "pending" && !shown.get() {
                shown.set(true);
                eprintln!(
                    "Open {} and enter code {} (or open {}). Waiting for approval...",
                    code.verification_uri, code.user_code, code.verification_uri_complete
                );
            }
        })
        .await
        {
            Ok(_) => {
                println!("Login complete; session stored locally.");
                return;
            }
            Err(e) => {
                eprintln!("login error: {e}");
                std::process::exit(1);
            }
        }
    }

    let session = match AuthSession::from_default().await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("auth: {e}");
            std::process::exit(1);
        }
    };
    let api = ApiClient::from_session(&session);

    let result: Result<(), moodify_spotify::SpotifyError> = match args[0].as_str() {
        "whoami" => {
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let token = session.token().await?;
                let found = moodify_spotify::login::fetch_current_username(&token).await;
                match found {
                    Some(name) => println!("profile: resolved len={}", name.len()),
                    None => println!("profile: not resolved"),
                }
                Ok(())
            }
            .await;
            result
        }
        "profile" => {
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let p = moodify_spotify::actions::load_profile(&api).await?;
                println!(
                    "profile: username_len={} display_len={} uri_len={} account_id={} avatar_sources={} color={:?}",
                    p.username.len(),
                    p.display_name.len(),
                    p.uri.len(),
                    p.account_id.is_some(),
                    p.avatar.sources.len(),
                    p.avatar_color
                );
                Ok(())
            }
            .await;
            result
        }
        "liked" => {
            let sp = SpClient::new(api.clone());
            let viewer = session.username();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let t0 = std::time::Instant::now();
                let page =
                    moodify_spotify::catalog::load_liked_songs_for(&sp, &api, viewer.as_deref())
                        .await?;
                println!(
                    "liked songs: title={:?} uri={} tracks={}/{} owner={:?} art_sources={} total_ms={} time_ms={}",
                    page.title,
                    page.uri,
                    page.tracks.len(),
                    page.total_tracks,
                    page.owner,
                    page.art.sources.len(),
                    page.total_ms,
                    t0.elapsed().as_millis()
                );
                for (i, t) in page.tracks.iter().take(3).enumerate() {
                    println!("  {}. {} — {} ({} ms)", i + 1, t.title, t.artist_names, t.duration_ms);
                }
                Ok(())
            }
            .await;
            result
        }
        "lyrics" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let l = moodify_spotify::lyrics::load_lyrics(&api, uri).await?;
                println!(
                    "lyrics: sync_type={} lines={} provider={:?} language={:?} rtl={}",
                    l.sync_type,
                    l.lines.len(),
                    l.provider,
                    l.language,
                    l.is_rtl
                );
                for line in l.lines.iter().take(2) {
                    println!("  {}ms: {}", line.start_ms, line.words);
                }
                Ok(())
            }
            .await;
            result
        }
        "canvas" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let out = args.get(2).map(String::as_str);
            let pf = Pathfinder::new(api.clone());
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                match moodify_spotify::canvas::load_canvas(&pf, uri).await? {
                    None => println!("canvas: none"),
                    Some(info) => {
                        println!(
                            "canvas: kind={} uri={} file_id={:?} url={:?}",
                            info.kind, info.uri, info.file_id, info.url
                        );
                        if let Some(path) = out {
                            let bytes = moodify_spotify::canvas::download_canvas(&api, &info).await?;
                            std::fs::write(path, &bytes)?;
                            println!("saved canvas {} bytes -> {}", bytes.len(), path);
                        }
                    }
                }
                Ok(())
            }
            .await;
            result
        }
        "recents" => {
            let limit: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10);
            let pf = Pathfinder::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let page = moodify_spotify::catalog::load_recents(&pf, 0, limit).await?;
                println!(
                    "recents: items={} total={} next_offset={:?}",
                    page.items.len(),
                    page.total_count,
                    page.next_offset
                );
                for it in page.items.iter().take(5) {
                    println!(
                        "  {:?} {} — {} [{}] art={}",
                        it.kind,
                        it.title,
                        it.subtitle,
                        it.added_at,
                        it.art.sources.len()
                    );
                }
                Ok(())
            }
            .await;
            result
        }
        "episode" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let pf = Pathfinder::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let ep = moodify_spotify::podcast::load_episode(&pf, uri).await?;
                println!(
                    "episode: name={:?} duration_ms={} show={:?} show_uri={} playable={} media_types={:?} video={} art={}",
                    ep.name,
                    ep.duration_ms,
                    ep.show_name,
                    ep.show_uri,
                    ep.playable,
                    ep.media_types,
                    ep.is_video,
                    ep.art.sources.len()
                );
                Ok(())
            }
            .await;
            result
        }
        "show" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let limit: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
            let pf = Pathfinder::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let page = moodify_spotify::podcast::load_show(&pf, uri, 0, limit).await?;
                println!(
                    "show: name={:?} publisher={:?} type={} media={} audiobook={} episodes={}/{:?} next={:?}",
                    page.show.name,
                    page.show.publisher,
                    if page.show.is_audiobook { "audiobook" } else { "podcast" },
                    page.show.media_type,
                    page.show.is_audiobook,
                    page.episodes.len(),
                    page.total_episodes,
                    page.next_offset
                );
                for ep in page.episodes.iter().take(3) {
                    println!("  {} ({} ms) video={} playable={}", ep.name, ep.duration_ms, ep.is_video, ep.playable);
                }
                Ok(())
            }
            .await;
            result
        }
        "local-scan" => {
            let folders: Vec<std::path::PathBuf> = args[1..].iter().map(std::path::PathBuf::from).collect();
            if folders.is_empty() {
                usage();
            }
            let result: Result<(), moodify_spotify::SpotifyError> = (|| {
                let files = moodify_spotify::local_files::scan_and_register(&folders)?;
                let mut prefs = moodify_spotify::user_data::load_preferences();
                for f in &folders {
                    let s = f.to_string_lossy().to_string();
                    if !prefs.local_folders.contains(&s) {
                        prefs.local_folders.push(s);
                    }
                }
                moodify_spotify::user_data::save_preferences(&prefs);
                println!("local-scan: registered {} file(s) total", files.len());
                for f in files.iter().take(5) {
                    println!(
                        "  {} — {} ({} ms) [{}]",
                        f.artist,
                        f.title,
                        f.duration_ms,
                        f.uri
                    );
                }
                Ok(())
            })();
            result
        }
        "local-list" => {
            let files = moodify_spotify::local_files::load_registry();
            println!("local files: {}", files.len());
            for f in files.iter().take(20) {
                println!(
                    "  {} — {} ({} ms) [{}]",
                    f.artist,
                    f.title,
                    f.duration_ms,
                    f.uri
                );
            }
            return;
        }
        "decode-any" => {
            let path = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let result: Result<(), moodify_spotify::SpotifyError> = (|| {
                let audio = moodify_audio_engine::decode_file(std::path::Path::new(path))
                    .map_err(std::io::Error::other)?;
                println!(
                    "decoded sample_rate={} channels={} frames={} duration_ms={}",
                    audio.sample_rate,
                    audio.channels,
                    audio.frames(),
                    audio.duration_ms()
                );
                Ok(())
            })();
            result
        }
        "stream-test" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(3);
            let seek_ms: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
            let sp = SpClient::new(api.clone());
            let pf = Pathfinder::new(api.clone());
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let duration_hint = if uri.starts_with("spotify:episode:") {
                    moodify_spotify::podcast::load_episode(&pf, uri).await?.duration_ms
                } else if uri.starts_with("spotify:track:") {
                    moodify_spotify::catalog::load_track(&pf, uri).await?.duration_ms
                } else {
                    0
                };
                let (format, data) = sp.fetch_decrypted_ogg_cached(&uri, None).await?;
                println!(
                    "stream-test: format={} bytes={} duration_hint_ms={}",
                    format,
                    data.len(),
                    duration_hint
                );
                let player = moodify_audio_engine::Player::play_stream(data, duration_hint)
                    .map_err(std::io::Error::other)?;
                std::thread::sleep(std::time::Duration::from_millis(700));
                if seek_ms > 0 {
                    player.seek_ms(seek_ms).map_err(std::io::Error::other)?;
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                std::thread::sleep(std::time::Duration::from_secs(secs));
                println!(
                    "stream state: position_ms={} total_ms={} finished={}",
                    player.position_ms(),
                    player.total_ms(),
                    player.is_finished()
                );
                Ok(())
            }
            .await;
            result
        }
        "playlist-full" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let sp = SpClient::new(api.clone());
            let viewer = session.username();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let t0 = std::time::Instant::now();
                let page = moodify_spotify::catalog::load_playlist_for(
                    &sp,
                    &api,
                    uri,
                    viewer.as_deref(),
                )
                .await?;
                println!(
                    "playlist-full: title={:?} uri={} tracks={}/{} uids={} owner={:?} art_sources={} total_ms={} time_ms={}",
                    page.title,
                    page.uri,
                    page.tracks.len(),
                    page.total_tracks,
                    page.uids.len(),
                    page.owner,
                    page.art.sources.len(),
                    page.total_ms,
                    t0.elapsed().as_millis()
                );
                if !page.uids.is_empty() {
                    let sample: Vec<String> = page
                        .uids
                        .iter()
                        .take(3)
                        .enumerate()
                        .map(|(i, u)| format!("{i}:{u}"))
                        .collect();
                    println!("uids[0..3]: {}", sample.join(" "));
                }
                Ok(())
            }
            .await;
            result
        }
        "like" | "unlike" | "in-library" => {
            let uris: Vec<String> = args[1..].to_vec();
            if uris.is_empty() {
                usage();
            }
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                match args[0].as_str() {
                    "like" => {
                        moodify_spotify::actions::like_tracks(&api, &uris).await?;
                        println!("liked {} item(s)", uris.len());
                    }
                    "unlike" => {
                        moodify_spotify::actions::unlike_tracks(&api, &uris).await?;
                        println!("unliked {} item(s)", uris.len());
                    }
                    _ => {
                        let res = moodify_spotify::actions::are_in_library(&api, &uris).await?;
                        for (u, saved) in res {
                            println!("{} saved={}", u, saved);
                        }
                    }
                }
                Ok(())
            }
            .await;
            result
        }
        "follow" | "unfollow" => {
            let users: Vec<String> = args[1..].to_vec();
            if users.is_empty() {
                usage();
            }
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                if args[0] == "follow" {
                    moodify_spotify::actions::follow_users(&api, &users).await?;
                    println!("followed {} user(s)", users.len());
                } else {
                    moodify_spotify::actions::unfollow_users(&api, &users).await?;
                    println!("unfollowed {} user(s)", users.len());
                }
                Ok(())
            }
            .await;
            result
        }
        "playlist-create" => {
            let name = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let username = session.username().unwrap_or_default();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let uri = moodify_spotify::actions::create_playlist(
                    &api,
                    &username,
                    name,
                    moodify_spotify::actions::RootlistPosition::Top,
                )
                .await?;
                println!("created {}", uri);
                Ok(())
            }
            .await;
            result
        }
        "playlist-delete" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let username = session.username().unwrap_or_default();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                moodify_spotify::actions::delete_playlist(&api, &username, uri).await?;
                println!("deleted {}", uri);
                Ok(())
            }
            .await;
            result
        }
        "playlist-rename" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let name = args.get(2).map(String::as_str).unwrap_or_else(|| usage());
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                moodify_spotify::actions::update_playlist_metadata(
                    &api,
                    uri,
                    moodify_spotify::actions::PlaylistMetadataUpdate {
                        name: Some(name),
                        ..Default::default()
                    },
                )
                .await?;
                println!("renamed {}", uri);
                Ok(())
            }
            .await;
            result
        }
        "playlist-add" => {
            let playlist = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let mut items: Vec<String> = args[2..].to_vec();
            let top = items.last().map(|s| s == "--top").unwrap_or(false);
            if top {
                items.pop();
            }
            if items.is_empty() {
                usage();
            }
            let pos = if top {
                moodify_spotify::actions::PlaylistPosition::Top
            } else {
                moodify_spotify::actions::PlaylistPosition::Bottom
            };
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                moodify_spotify::actions::add_to_playlist(&api, playlist, &items, pos, None).await?;
                println!("added {} item(s) to {}", items.len(), playlist);
                Ok(())
            }
            .await;
            result
        }
        "playlist-remove" => {
            let playlist = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let track = args.get(2).map(String::as_str).unwrap_or_else(|| usage());
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let n = moodify_spotify::actions::remove_track_from_playlist(&api, playlist, track)
                    .await?;
                println!("removed {} item(s) from {}", n, playlist);
                Ok(())
            }
            .await;
            result
        }
        "playlist-move" => {
            let playlist = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let uid = args.get(2).map(String::as_str).unwrap_or_else(|| usage());
            let pos = match args.get(3).map(String::as_str).unwrap_or("bottom") {
                "top" => moodify_spotify::actions::PlaylistPosition::Top,
                _ => moodify_spotify::actions::PlaylistPosition::Bottom,
            };
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                moodify_spotify::actions::move_playlist_items(
                    &api,
                    playlist,
                    &[uid.to_string()],
                    pos,
                )
                .await?;
                println!("moved uid in {}", playlist);
                Ok(())
            }
            .await;
            result
        }
        "playlist-public" => {
            let playlist = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let public = args.get(2).map(|s| s == "true").unwrap_or(true);
            let username = session.username().unwrap_or_default();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                moodify_spotify::actions::set_playlist_public(&api, &username, playlist, public)
                    .await?;
                println!("set public={} on {}", public, playlist);
                Ok(())
            }
            .await;
            result
        }
        "folder-create" => {
            let name = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let username = session.username().unwrap_or_default();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let uri = moodify_spotify::actions::create_folder(
                    &api,
                    &username,
                    name,
                    moodify_spotify::actions::RootlistPosition::Top,
                )
                .await?;
                println!("created folder {}", uri);
                Ok(())
            }
            .await;
            result
        }
        "folder-rename" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let name = args.get(2).map(String::as_str).unwrap_or_else(|| usage());
            let username = session.username().unwrap_or_default();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                moodify_spotify::actions::rename_folder(&api, &username, uri, name).await?;
                println!("renamed folder {}", uri);
                Ok(())
            }
            .await;
            result
        }
        "folder-delete" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let username = session.username().unwrap_or_default();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                moodify_spotify::actions::delete_folder(&api, &username, uri).await?;
                println!("deleted folder {}", uri);
                Ok(())
            }
            .await;
            result
        }
        "following" => {
            let uris: Vec<String> = args[1..].to_vec();
            if uris.is_empty() {
                usage();
            }
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                for (u, following) in moodify_spotify::actions::is_following_users(&api, &uris).await? {
                    println!("{} following={}", u, following);
                }
                Ok(())
            }
            .await;
            result
        }
        "library-full" => {
            let pf = Pathfinder::new(api);
            let viewer = session.username();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let t0 = std::time::Instant::now();
                let lib = moodify_spotify::catalog::load_library_v3(&pf, viewer.as_deref()).await?;
                let mut liked = 0;
                let mut playlists = 0;
                let mut artists = 0;
                let mut albums = 0;
                let mut folders = 0;
                let mut other = 0;
                for item in &lib.items {
                    use moodify_spotify::catalog::LibraryKind::*;
                    match item.kind {
                        LikedSongs | YourEpisodes => liked += 1,
                        Playlist => playlists += 1,
                        Artist => artists += 1,
                        Album => albums += 1,
                        Folder => folders += 1,
                        _ => other += 1,
                    }
                }
                println!(
                    "library-full: items={}/{} liked_or_episodes={} playlists={} artists={} albums={} folders={} other={} time_ms={}",
                    lib.items.len(),
                    lib.total_count,
                    liked,
                    playlists,
                    artists,
                    albums,
                    folders,
                    other,
                    t0.elapsed().as_millis()
                );
                for item in lib.items.iter().filter(|i| !matches!(i.kind, moodify_spotify::catalog::LibraryKind::Playlist)).take(6) {
                    println!("  kind={:?} name_len={} subtitle={:?} art_sources={} pinned={} count={:?}", item.kind, item.name.len(), item.subtitle, item.art.sources.len(), item.pinned, item.count);
                }
                Ok(())
            }
            .await;
            result
        }
        "playlist" => {
            let id = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let sp = SpClient::new(api);
            match sp.playlist_v2_json(id).await {
                Ok(v) => {
                    let name = v
                        .get("attributes")
                        .and_then(|a| a.get("name"))
                        .and_then(|n| n.as_str())
                        .unwrap_or("?");
                    let len = v.get("length").and_then(|n| n.as_u64()).unwrap_or(0);
                    println!("playlist: {name} ({len} items)");
                    if let Some(items) = v
                        .get("contents")
                        .and_then(|c| c.get("items"))
                        .and_then(|i| i.as_array())
                    {
                        for (i, item) in items.iter().take(10).enumerate() {
                            let uri = item.get("uri").and_then(|u| u.as_str()).unwrap_or("?");
                            println!("  {:>2}. {}", i + 1, uri);
                        }
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        "track" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let pf = Pathfinder::new(api);
            match pf.get_track(uri).await {
                Ok(v) => {
                    let t = v
                        .get("data")
                        .and_then(|d| d.get("trackUnion"))
                        .cloned()
                        .unwrap_or_default();
                    println!(
                        "track: {} ({}) duration_ms={}",
                        t.get("name").and_then(|n| n.as_str()).unwrap_or("?"),
                        t.get("uri").and_then(|n| n.as_str()).unwrap_or("?"),
                        t.get("duration")
                            .and_then(|d| d.get("totalMilliseconds"))
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0)
                    );
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        "audio" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let out = args.get(2).map(String::as_str).unwrap_or("track.ogg");
            let sp = SpClient::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let (format, data) = fetch_decrypted_ogg(&sp, uri).await?;
                std::fs::write(out, &data)?;
                println!(
                    "decrypted format={} bytes={} -> {} (magic {:02x?})",
                    format,
                    data.len(),
                    out,
                    &data[..data.len().min(16)]
                );
                Ok(())
            }
            .await;
            result
        }
        "play" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let seconds: f64 = args
                .get(2)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
            let sp = SpClient::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let (format, data) = fetch_decrypted_ogg(&sp, uri).await?;
                eprintln!("fetched+decrypted format={} bytes={}", format, data.len());
                if data.len() > 40 * 1024 * 1024 {
                    let player = moodify_audio_engine::Player::play_stream(
                        std::sync::Arc::new(data),
                        0,
                    )
                    .map_err(std::io::Error::other)?;
                    if seconds > 0.0 {
                        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
                        println!(
                            "played position_ms={} total_ms={} finished={}",
                            player.position_ms(),
                            player.total_ms(),
                            player.is_finished()
                        );
                    } else {
                        while !player.is_finished() {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                        println!("finished position_ms={}", player.position_ms());
                    }
                } else {
                    play_ogg_bytes(&data, seconds)?;
                }
                Ok(())
            }
            .await;
            result
        }
        "play-file" => {
            let path = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let seconds: f64 = args
                .get(2)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
            let result: Result<(), moodify_spotify::SpotifyError> = (|| {
                let data = std::fs::read(path)?;
                play_ogg_bytes(&data, seconds)?;
                Ok(())
            })();
            result
        }
        "search" => {
            let query = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let pf = Pathfinder::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let s = moodify_spotify::catalog::load_search(&pf, query).await?;
                let top = match &s.top {
                    Some(moodify_spotify::catalog::TopResult::Card(c)) => format!("{}: {}", "Entity", c.title),
                    Some(moodify_spotify::catalog::TopResult::Track(t)) => format!("Track: {}", t.title),
                    None => "none".into(),
                };
                println!(
                    "search '{query}': top=[{top}] tracks={} artists={} albums={} playlists={}",
                    s.tracks.len(),
                    s.artists.len(),
                    s.albums.len(),
                    s.playlists.len()
                );
                Ok(())
            }
            .await;
            result
        }
        "home" => {
            let facet = args.get(1).map(String::as_str).unwrap_or("");
            let pf = Pathfinder::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let h = moodify_spotify::catalog::load_home(&pf, facet).await?;
                let cards: usize = h.sections.iter().map(|s| s.cards.len()).sum();
                println!(
                    "home(facet='{facet}'): {:?} sections={} cards={}",
                    h.greeting,
                    h.sections.len(),
                    cards
                );
                Ok(())
            }
            .await;
            result
        }
        "browse" => {
            let pf = Pathfinder::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let cards = moodify_spotify::catalog::load_browse(&pf).await?;
                println!("browseAll: {} categories", cards.len());
                Ok(())
            }
            .await;
            result
        }
        "album" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let pf = Pathfinder::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let a = moodify_spotify::catalog::load_album(&pf, uri).await?;
                println!(
                    "album: {} — {} ({}, {} tracks, {})",
                    a.title,
                    a.artist_names,
                    a.album_type,
                    a.tracks.len(),
                    moodify_spotify::catalog::format_duration_long(a.total_ms)
                );
                Ok(())
            }
            .await;
            result
        }
        "artist" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let pf = Pathfinder::new(api);
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let a = moodify_spotify::catalog::load_artist(&pf, uri).await?;
                println!(
                    "artist: {} monthlyListeners={} topTracks={} albums={} singles={}",
                    a.name,
                    a.monthly_listeners,
                    a.top_tracks.len(),
                    a.albums.len(),
                    a.singles.len()
                );
                Ok(())
            }
            .await;
            result
        }
        "library" => {
            let username = session.username().unwrap_or_default();
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let lib = moodify_spotify::catalog::load_account_library(&api, &username).await?;
                println!(
                    "library: liked={:?} ({} tracks, owner={:?}, art_sources={}) playlists={}",
                    lib.liked_songs.title,
                    lib.liked_songs.length,
                    lib.liked_songs.owner,
                    lib.liked_songs.art.sources.len(),
                    lib.playlists.len()
                );
                for (i, p) in lib.playlists.iter().take(20).enumerate() {
                    println!(
                        "  {:>2}. {} — owner={:?} tracks={} art_sources={} uri={}",
                        i + 1,
                        p.title,
                        p.owner,
                        p.length,
                        p.art.sources.len(),
                        p.uri
                    );
                }
                Ok(())
            }
            .await;
            result
        }
        "player-test" => {
            let uri = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let seconds: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(4);
            let seek_ms: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
            let player = moodify_playback::Player::spawn(session.clone());
            let result: Result<(), moodify_spotify::SpotifyError> = async {
                let api2 = ApiClient::from_session(&session);
                let pf = Pathfinder::new(api2.clone());
                if uri.starts_with("spotify:playlist:")
                    || uri == moodify_spotify::catalog::COLLECTION_TRACKS_URI
                {
                    let sp = SpClient::new(api2.clone());
                    let p = moodify_spotify::catalog::load_playlist(&sp, &api2, uri).await?;
                    println!("context {} ({} tracks)", p.title, p.tracks.len());
                    player.play_context(p.title, p.uri, p.tracks, 0);
                } else if uri.starts_with("spotify:episode:") {
                    let ep = moodify_spotify::podcast::load_episode(&pf, uri).await?;
                    println!("episode {} ({} ms)", ep.name, ep.duration_ms);
                    player.play_context(ep.name.clone(), uri.to_string(), vec![ep.as_track()], 0);
                } else if moodify_spotify::local_files::is_local_uri(uri) {
                    let t = moodify_spotify::local_files::track_for_uri(uri).ok_or_else(|| {
                        moodify_spotify::SpotifyError::Status {
                            status: 0,
                            body: "local file uri not registered; run local-scan".into(),
                        }
                    })?;
                    println!("local {} — {} ({} ms)", t.artist_names, t.title, t.duration_ms);
                    player.play_track(t);
                } else {
                    let t = moodify_spotify::catalog::load_track(&pf, uri).await?;
                    player.play_track(t);
                }
                tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
                if seek_ms > 0 {
                    player.seek_ms(seek_ms);
                    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                }
                tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
                let st = player.snapshot();
                println!(
                    "state: loading={} playing={} paused={} pos={}ms dur={}ms err={:?} fmt={:?} now={} upcoming={} ctx={} shuffle={} repeat={:?}",
                    st.audio_loading,
                    st.playing,
                    st.paused,
                    st.position_ms,
                    st.duration_ms,
                    st.error,
                    st.format_label,
                    st.now_playing.as_ref().map(|t| t.title.clone()).unwrap_or_default(),
                    st.upcoming.len(),
                    st.context_label,
                    st.shuffle,
                    st.repeat
                );
                Ok(())
            }
            .await;
            player.stop();
            result
        }
        "query" => {
            let name = args.get(1).map(String::as_str).unwrap_or_else(|| usage());
            let def = match graphql::find(name) {
                Some(d) => d,
                None => {
                    eprintln!("unknown query {name} (use `queries` to list)");
                    std::process::exit(2);
                }
            };
            let vars: serde_json::Value = args
                .get(2)
                .map(|s| serde_json::from_str(s).expect("variables must be JSON"))
                .unwrap_or_else(|| serde_json::json!({}));
            let pf = Pathfinder::new(api);
            match pf.query(def.name, def.hash, vars).await {
                Ok(v) => {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap());
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        _ => usage(),
    };

    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
