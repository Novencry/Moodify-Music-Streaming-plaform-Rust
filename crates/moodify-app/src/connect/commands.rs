use super::*;
use state::{item, valid_id};

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn from_gid(bytes: &[u8]) -> Option<String> {
    let mut id = u128::from_be_bytes(bytes.try_into().ok()?);
    let mut digits = [0u8; 22];
    for digit in digits.iter_mut().rev() {
        *digit =
            b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"[(id % 62) as usize];
        id /= 62;
    }
    Some(format!(
        "spotify:track:{}",
        std::str::from_utf8(&digits).ok()?
    ))
}

fn route(uri: &str) -> Option<Route> {
    if uri == LIKED || (uri.starts_with("spotify:user:") && uri.ends_with(":collection")) {
        return Some(Route::item(LIKED));
    }
    let (kind, id) = uri.rsplit_once(':')?;
    (valid_id(id)
        && (item(uri)
            || matches!(
                kind,
                "spotify:album" | "spotify:artist" | "spotify:playlist" | "spotify:show"
            )))
    .then(|| Route::item(uri))
}

#[derive(Default)]
struct Selection {
    context: String,
    uri: String,
    uid: String,
    index: Option<usize>,
    position: u64,
    paused: bool,
    options: Value,
    queue: Vec<String>,
}

impl Selection {
    fn play(c: &Value) -> Self {
        let opts = &c["options"];
        let skip = &opts["skip_to"];
        let index = skip["track_index"].as_u64().map(|n| n as usize);
        let mut uri = text(&skip["track_uri"]);
        let uid = text(&skip["track_uid"]);
        let context = text(&c["context"]["uri"]);
        if uri.is_empty() && route(context).is_none() {
            let tracks = &c["context"]["pages"][0]["tracks"];
            let target = tracks
                .as_array()
                .and_then(|ts| ts.iter().find(|t| !uid.is_empty() && t["uid"] == uid))
                .unwrap_or(&tracks[index.unwrap_or_default()]);
            uri = text(&target["uri"]);
        }
        Self {
            context: context.into(),
            uri: uri.into(),
            uid: uid.into(),
            index,
            position: opts["seek_to"].as_u64().unwrap_or_default(),
            paused: opts["initially_paused"].as_bool().unwrap_or(false),
            options: opts["player_options_override"].clone(),
            ..Default::default()
        }
    }

    fn transfer(c: &Value, now: u64) -> Option<Self> {
        let data = TransferState::parse_from_bytes(&payload(&c["data"])?).ok()?;
        let p = data.playback.as_ref()?;
        let t = &p.current_track;
        let mut uri = t.uri.clone();
        if uri.is_empty() {
            uri = from_gid(&t.gid)?;
        }
        if !item(&uri) {
            return None;
        }
        let paused = match text(&c["options"]["restore_paused"])
            .to_ascii_lowercase()
            .as_str()
        {
            "pause" => true,
            "resume" => false,
            _ => p.is_paused,
        };
        let elapsed = now.saturating_sub(p.timestamp.max(0) as u64);
        let mut position = p.position_as_of_timestamp.max(0) as u64;
        let speed = if p.playback_speed > 0. { p.playback_speed } else { 1. };
        if !p.is_paused
            && elapsed < 300_000
            && !text(&c["options"]["restore_position"]).eq_ignore_ascii_case("last_known")
        {
            position = position.saturating_add((elapsed as f64 * speed) as u64);
        }
        let opts = &data.options;
        Some(Self {
            context: data.current_session.context.uri.clone(),
            uri,
            uid: t.uid.clone(),
            position,
            paused,
            options: json!({"shuffling_context":opts.shuffling_context,
                "repeating_track":opts.repeating_track, "repeating_context":opts.repeating_context}),
            queue: data
                .queue
                .tracks
                .iter()
                .filter(|t| t.uri.starts_with("spotify:track:") && item(&t.uri))
                .take(20)
                .map(|t| t.uri.clone())
                .collect(),
            ..Default::default()
        })
    }

    fn cached_transfer(&self, jobs: &Jobs, cluster: Option<&ClusterView>) -> Option<PlayerCommand> {
        let current = {
            let cache = jobs.tracks.lock().ok()?;
            cache.get(&self.uri).cloned()?
        };
        let mut tracks = vec![current.clone()];
        let mut seen = std::collections::HashSet::from([self.uri.clone()]);
        let upcoming = cluster
            .into_iter()
            .flat_map(|c| c.player.next.iter().map(|t| t.uri.as_str()))
            .chain(self.queue.iter().map(String::as_str));
        let cache = jobs.tracks.lock().ok()?;
        for uri in upcoming {
            if item(uri) && seen.insert(uri.to_string()) {
                if let Some(track) = cache.get(uri) {
                    tracks.push(track.clone());
                }
            }
        }
        let label = cluster
            .and_then(|c| {
                ["context_description", "context_title"]
                    .into_iter()
                    .find_map(|k| {
                        c.player
                            .context_metadata
                            .get(k)
                            .or_else(|| c.player.page_metadata.get(k))
                            .filter(|s| !s.is_empty())
                    })
                    .cloned()
            })
            .unwrap_or_else(|| {
                if self.context == self.uri {
                    current.title.clone()
                } else {
                    "Connect".into()
                }
            });
        let context = if self.context.starts_with("spotify:")
            && !self.context.starts_with("spotify:local")
        {
            self.context.clone()
        } else {
            self.uri.clone()
        };
        let position = if current.duration_ms > 0 {
            self.position.min(current.duration_ms.saturating_sub(1))
        } else {
            self.position
        };
        Some(PlayerCommand::Transfer {
            label,
            uri: context,
            tracks,
            index: 0,
            position_ms: position,
            paused: self.paused,
        })
    }

    fn select(&self, page: &Page) -> Option<PlayerCommand> {
        let ep;
        let (label, context, tracks) = if let Page::Episode(e) = page {
            ep = e.as_track();
            (
                ep.title.as_str(),
                ep.uri.as_str(),
                std::slice::from_ref(&ep),
            )
        } else {
            page.playback()?
        };
        let uid_index = match page {
            Page::List(p) if !self.uid.is_empty() => p.uids.iter().position(|u| u == &self.uid),
            _ => None,
        };
        let requested = uid_index.or(self.index).unwrap_or_default();
        let index =
            if !self.uri.is_empty() && tracks.get(requested).is_none_or(|t| t.uri != self.uri) {
                tracks.iter().position(|t| t.uri == self.uri)?
            } else {
                requested
            };
        let track = tracks.get(index)?;
        if !item(&track.uri) || !track.playable {
            return None;
        }
        Some(PlayerCommand::Transfer {
            label: label.into(),
            uri: context.into(),
            tracks: tracks.to_vec(),
            index,
            position_ms: self.position.min(track.duration_ms.saturating_sub(1)),
            paused: self.paused,
        })
    }

    async fn resolve(&self, jobs: &Jobs) -> Option<PlayerCommand> {
        if let Some(r) = route(&self.context) {
            if let Ok(page) = jobs.fetch(&r).await {
                if let Some(cmd) = self.select(&page) {
                    return Some(cmd);
                }
            }
        }
        if self.context == self.uri || !item(&self.uri) {
            return None;
        }
        self.select(&jobs.fetch(&Route::item(&self.uri)).await.ok()?)
    }
}

fn options(c: &Value, player: &Player) -> bool {
    let shuffle = c["shuffling_context"].as_bool();
    let context = c["repeating_context"].as_bool();
    let track = c["repeating_track"].as_bool();
    if let Some(on) = shuffle {
        player.set_shuffle(on);
    }
    if track.is_some() || context.is_some() {
        player.set_repeat(if track == Some(true) {
            RepeatMode::Track
        } else if context == Some(true) {
            RepeatMode::Context
        } else {
            RepeatMode::Off
        });
    }
    shuffle.is_some() || context.is_some() || track.is_some()
}

pub(super) async fn apply(
    c: &Value,
    jobs: &Jobs,
    player: &Player,
    cluster: Option<&ClusterView>,
) -> Option<()> {
    let s = player.snapshot();
    let endpoint = text(&c["endpoint"]);
    if !matches!(endpoint, "play" | "transfer") && !state::controllable(&s) {
        return None;
    }
    match endpoint {
        "transfer" | "play" => {
            let sel = if endpoint == "transfer" {
                Selection::transfer(c, timestamp())?
            } else {
                Selection::play(c)
            };
            if endpoint == "transfer" {
                if let Some(cmd) = sel.cached_transfer(jobs, cluster) {
                    options(&sel.options, player);
                    player.send(cmd);
                    return Some(());
                }
            }
            let cmd = sel.resolve(jobs).await?;
            let queued = if sel.queue.is_empty() {
                vec![]
            } else {
                load_tracks(&jobs.api, &sel.queue).await
            };
            options(&sel.options, player);
            player.send(cmd);
            for track in queued.into_iter().filter(Track::is_playable) {
                player.add_to_queue(track);
            }
        }
        "pause" | "resume" => player.send(PlayerCommand::SetPaused(endpoint == "pause")),
        "seek_to" => player.seek_ms(
            c["value"]
                .as_u64()
                .or_else(|| c["position"].as_u64())?
                .min(s.duration_ms),
        ),
        "skip_next" | "skip_to_next_track" => {
            let target = text(&c["track"]["uri"]);
            if target.is_empty()
                && s.now_playing
                    .as_ref()
                    .is_some_and(|t| t.narration.is_some())
            {
                player.play_upcoming(
                    s.upcoming
                        .iter()
                        .position(|u| u.track.narration.is_none())?,
                );
            } else if target.is_empty() {
                player.next();
            } else {
                let i = s.upcoming.iter().position(|n| n.track.uri == target)?;
                player.play_upcoming(i);
            }
        }
        "skip_prev" | "skip_to_prev_track" => player.previous(),
        "set_shuffling_context" => player.set_shuffle(c["value"].as_bool()?),
        "set_repeating_track" | "set_repeating_context" => {
            let mode = if endpoint == "set_repeating_track" {
                RepeatMode::Track
            } else {
                RepeatMode::Context
            };
            if c["value"].as_bool()? {
                player.set_repeat(mode);
            } else if s.repeat == mode {
                player.set_repeat(RepeatMode::Off);
            }
        }
        "set_options" => {
            options(c, player).then_some(())?;
        }
        "add_to_queue" | "play_as_next_in_queue" => {
            let uri = text(&c["track"]["uri"]);
            if !item(uri) {
                return None;
            }
            let t = match jobs.fetch(&Route::item(uri)).await.ok()? {
                Page::Track(t) => t,
                Page::Episode(e) => e.as_track(),
                _ => return None,
            };
            if endpoint == "play_as_next_in_queue" {
                player.play_next(t);
            } else {
                player.add_to_queue(t);
            }
        }
        _ => return None,
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const URI: &str = "spotify:track:3zOYmiNOuyDL0ClxJcEJ0T";

    #[test]
    fn select_duplicate_by_uid() {
        let track = Track {
            uri: URI.into(),
            playable: true,
            duration_ms: 90000,
            ..Default::default()
        };
        let page = Page::List(PlaylistPage {
            tracks: vec![track.clone(), track],
            uids: vec!["a".into(), "b".into()],
            ..Default::default()
        });
        let sel = Selection::play(
            &json!({"options":{"skip_to":{"track_uri":URI,"track_uid":"b"},"seek_to":4120}}),
        );
        assert!(matches!(
            sel.select(&page),
            Some(PlayerCommand::Transfer {
                index: 1,
                position_ms: 4120,
                paused: false,
                ..
            })
        ));
    }

    #[test]
    fn restore_position_and_pause() {
        let mut data = TransferState::new();
        let p = data.playback.mut_or_insert_default();
        p.current_track.mut_or_insert_default().uri = URI.into();
        p.position_as_of_timestamp = 345;
        p.timestamp = 11000;
        let mut c = json!({"data":STANDARD.encode(data.write_to_bytes().unwrap()),"options":{"restore_paused":"pause"}});
        let sel = Selection::transfer(&c, 12000).unwrap();
        assert!(sel.paused);
        assert_eq!(sel.position, 1345);
        c["options"]["restore_position"] = json!("last_known");
        assert_eq!(Selection::transfer(&c, 12000).unwrap().position, 345);
    }

    #[test]
    fn reject_local_and_malformed_targets() {
        for uri in [
            "spotify:local:Artist:Album:title",
            "https://example.com",
            "spotify:playlist:../../secret",
        ] {
            assert!(route(uri).is_none());
            assert!(!item(uri));
        }
        assert!(Selection::transfer(&json!({"data":"bad!"}), 1).is_none());
        assert_eq!(
            from_gid(&1u128.to_be_bytes()).unwrap(),
            "spotify:track:0000000000000000000001"
        );
    }
}
