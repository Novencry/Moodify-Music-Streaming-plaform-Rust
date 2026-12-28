//! Downloads page: songs from YouTube and the other open sources, fetched one
//! at a time by a background queue with progress, cancel and retry.
//! Spotify songs go to `Jobs::download_tracks` while Spotify is connected.
//! Otherwise, and when Spotify refuses one, they are queued here from YouTube.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Queued,
    /// Percent complete.
    Active(f32),
    Saved,
    Failed(&'static str),
    Cancelled,
}
impl Status {
    pub fn pending(&self) -> bool {
        matches!(self, Self::Queued | Self::Active(_))
    }
}

/// One song handed to the background queue.
#[derive(Clone)]
pub struct Request {
    pub id: u64,
    pub label: String,
    pub track: Track,
    pub cancel: Arc<AtomicBool>,
}

pub struct Item {
    pub request: Request,
    pub status: Status,
}

#[derive(Default)]
pub struct Downloads {
    pub items: Vec<Item>,
    serial: u64,
}
impl Downloads {
    /// Queues songs that are not already waiting or downloading.
    pub fn add(&mut self, label: &str, tracks: Vec<Track>) -> Vec<Request> {
        let mut out = Vec::new();
        for track in tracks {
            if self.items.iter().any(|i| {
                i.status.pending() && i.request.track.uri == track.uri && i.request.label == label
            }) {
                continue;
            }
            // A new attempt replaces the old row.
            self.items
                .retain(|i| i.request.track.uri != track.uri || i.request.label != label);
            self.serial += 1;
            let request = Request {
                id: self.serial,
                label: label.to_owned(),
                track,
                cancel: Default::default(),
            };
            self.items.push(Item {
                request: request.clone(),
                status: Status::Queued,
            });
            out.push(request);
        }
        out
    }
    /// Puts failed and cancelled songs back in the queue.
    pub fn retry(&mut self, only: Option<u64>) -> Vec<Request> {
        let mut out = Vec::new();
        for item in &mut self.items {
            if matches!(item.status, Status::Failed(_) | Status::Cancelled)
                && only.is_none_or(|id| id == item.request.id)
            {
                // A fresh id, so a late reply cannot touch the new attempt.
                self.serial += 1;
                item.request.id = self.serial;
                item.request.cancel = Default::default();
                item.status = Status::Queued;
                out.push(item.request.clone());
            }
        }
        out
    }
    pub fn cancel(&mut self, only: Option<u64>) {
        for item in &mut self.items {
            if item.status.pending() && only.is_none_or(|id| id == item.request.id) {
                item.request.cancel.store(true, Ordering::Relaxed);
                item.status = Status::Cancelled;
            }
        }
    }
    pub fn update(&mut self, id: u64, status: Status) {
        // A cancelled row stays cancelled, unless the song finished anyway.
        if let Some(item) = self.items.iter_mut().find(|i| i.request.id == id) {
            if item.status != Status::Cancelled || status == Status::Saved {
                item.status = status;
            }
        }
    }
    pub fn pending(&self) -> usize {
        self.items.iter().filter(|i| i.status.pending()).count()
    }
    fn failed(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.status, Status::Failed(_)))
            .count()
    }
}

/// A plain explanation for a failed download.
pub fn explain(error: &str) -> &'static str {
    let e = error.to_lowercase();
    if e.contains("not a bot") || e.contains("sign in to confirm") {
        "YouTube blocked this request. Try again later or pick another version."
    } else if e.contains("private video") || e.contains("video unavailable") {
        "This song is no longer available on YouTube."
    } else if e.contains("no youtube match") {
        "No matching song was found on YouTube."
    } else if e.contains("not found") && e.contains("yt-dlp") {
        "yt-dlp is missing. Reinstall Moodify to restore it."
    } else if e.contains("ffmpeg") {
        "The audio couldn’t be converted to a playable file."
    } else if e.contains("no space") || e.contains("not enough space") {
        "Not enough disk space."
    } else {
        "Download failed. Check your connection and try again."
    }
}

fn open_folder() -> std::io::Result<()> {
    let dir = moodify_bridge::downloads_dir();
    std::fs::create_dir_all(&dir)?;
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program).arg(dir).spawn().map(drop)
}

impl Desk {
    /// Downloads songs for offline listening. Open sources go to the
    /// Downloads page; Spotify tracks keep their separate path.
    pub fn download(&mut self, ctx: &mut Context, label: &str, tracks: &[Track]) {
        let connected = !self.jobs.guest;
        let (open, other): (Vec<Track>, Vec<Track>) = tracks
            .iter()
            .filter_map(|t| {
                if connected || moodify_bridge::is_moodify_uri(&t.uri) {
                    Some(t.clone())
                } else {
                    moodify_bridge::youtube_version(t)
                }
            })
            .partition(|t| moodify_bridge::is_moodify_uri(&t.uri));
        let open: Vec<Track> = open
            .into_iter()
            .filter(|t| moodify_bridge::downloadable(&t.uri))
            .collect();
        if open.is_empty() && other.is_empty() {
            ctx.toast(Some(Icon::Info), "Nothing here can be downloaded");
            return;
        }
        if !other.is_empty() {
            self.jobs.download_tracks(label.to_owned(), other);
        }
        let queued = self.downloads.add(label, open);
        if !queued.is_empty() {
            self.jobs.download_queue(queued);
        }
        ctx.toast(Some(Icon::Download), &format!("Downloading {label}…"));
    }
    /// Queues songs Spotify couldn't deliver, from YouTube.
    pub fn download_instead(&mut self, label: &str, tracks: &[Track]) {
        let songs = tracks.iter().filter_map(moodify_bridge::youtube_version);
        let queued = self.downloads.add(label, songs.collect());
        self.jobs.download_queue(queued);
    }

    pub fn downloads_page(&mut self, ui: &mut Ui, saved: &[Track]) {
        title(ui, "Downloads");
        para(
            ui,
            "Songs from YouTube and other open sources download here one at a time.",
        );
        let pending = self.downloads.pending();
        let failed = self.downloads.failed();
        let finished = self.downloads.items.len() - pending;
        ui.horizontal(|ui| {
            if action(ui, "Open folder", Icon::Folder, false) && open_folder().is_err() {
                ui.ctx
                    .toast(Some(Icon::Warning), "Couldn’t open the downloads folder")
            }
            if pending > 0 && action(ui, "Cancel all", Icon::Close, false) {
                self.downloads.cancel(None)
            }
            if failed > 0 && action(ui, "Retry failed", Icon::Repeat, false) {
                let again = self.downloads.retry(None);
                self.jobs.download_queue(again)
            }
            if finished > 0 && action(ui, "Clear finished", Icon::Check, false) {
                self.downloads.items.retain(|i| i.status.pending())
            }
        });
        if !self.downloads.items.is_empty() {
            heading(
                ui,
                &if pending > 0 {
                    format!("In progress  ·  {pending} left")
                } else {
                    "Recent".to_owned()
                },
            );
        }
        let rows: Vec<(u64, Track, Status)> = self
            .downloads
            .items
            .iter()
            .map(|i| (i.request.id, i.request.track.clone(), i.status.clone()))
            .collect();
        for (id, track, status) in rows {
            let a = row(ui, 60.);
            if !a.intersects(&ui.clip) {
                continue;
            }
            surface(ui, a, 16., 0.);
            self.cover(ui, sub(a, 8., 8., 44., 44.), &track.art, false, Icon::Music);
            let w = (a.width() - 64. - 52.).max(0.);
            text(
                ui,
                sub(a, 64., 8., w, 22.),
                &track.title,
                15.,
                Weight::Semibold,
                WHITE,
            );
            let (note, color) = match &status {
                Status::Queued => ("Waiting".to_owned(), MUTED),
                Status::Active(p) if *p <= 0. => ("Finding song…".to_owned(), ACCENT),
                Status::Active(p) => (format!("Downloading  ·  {p:.0}%"), ACCENT),
                Status::Saved => ("Saved".to_owned(), MUTED),
                Status::Failed(why) => ((*why).to_owned(), WHITE),
                Status::Cancelled => ("Cancelled".to_owned(), MUTED),
            };
            let note = if matches!(status, Status::Failed(_)) || track.artist_names.is_empty() {
                note
            } else {
                format!("{}  ·  {note}", track.artist_names)
            };
            text(ui, sub(a, 64., 29., w, 20.), &note, 13., Weight::Medium, color);
            if let Status::Active(p) = status {
                let bar = sub(a, 64., 52., w, 3.);
                ui.painter().fill(bar, 1.5, Color::white(0.12));
                let done = w * (p / 100.).clamp(0., 1.);
                if done > 0. {
                    ui.painter().fill(sub(bar, 0., 0., done, 3.), 1.5, ACCENT);
                }
            }
            let b = sub(a, a.width() - 46., 12., 36., 36.);
            if status.pending() {
                if icon(ui, ("cancel-download", id), b, Icon::Close, "Cancel", false) {
                    self.downloads.cancel(Some(id))
                }
            } else if status == Status::Saved {
                ui.painter().icon(b.center(), 20., Icon::Check, ACCENT)
            } else if icon(ui, ("retry-download", id), b, Icon::Repeat, "Retry", false) {
                let again = self.downloads.retry(Some(id));
                self.jobs.download_queue(again)
            }
        }
        if !saved.is_empty() {
            heading(ui, &format!("On this device  ·  {}", saved.len()));
            self.tracks(ui, "Downloads", LOCAL, saved, None, None)
        } else if self.downloads.items.is_empty() {
            empty(
                ui,
                Icon::Download,
                "No downloads yet",
                "Open a song’s menu and choose Download.",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(uri: &str) -> Track {
        Track {
            uri: uri.into(),
            ..Default::default()
        }
    }

    #[test]
    fn queue_tracks_progress_cancel_and_retry() {
        let mut d = Downloads::default();
        let first = d.add("Mix", vec![track("moodify:yt:a"), track("moodify:yt:b")]);
        assert_eq!((first.len(), d.pending()), (2, 2));
        // Already queued songs are not added twice.
        assert!(d.add("Mix", vec![track("moodify:yt:a")]).is_empty());

        d.update(first[0].id, Status::Active(40.));
        d.update(first[0].id, Status::Failed("x"));
        d.cancel(Some(first[1].id));
        assert!(first[1].cancel.load(Ordering::Relaxed));
        d.update(first[1].id, Status::Active(10.));
        assert_eq!(d.items[1].status, Status::Cancelled);
        assert_eq!((d.pending(), d.failed()), (0, 1));

        let again = d.retry(None);
        assert_eq!((again.len(), d.pending()), (2, 2));
        assert!(!again[1].cancel.load(Ordering::Relaxed));
        // A late reply for the first attempt is ignored.
        d.update(first[0].id, Status::Saved);
        assert_eq!(d.pending(), 2);
        d.update(again[0].id, Status::Saved);
        assert_eq!(d.pending(), 1);
        // Downloading a finished song again replaces its row.
        assert_eq!(d.add("Mix", vec![track("moodify:yt:a")]).len(), 1);
        assert_eq!(d.items.len(), 2);
    }

    #[test]
    fn failures_are_explained() {
        assert!(explain("ERROR: Sign in to confirm you're not a bot").contains("blocked"));
        assert!(explain("yt-dlp: yt-dlp not found").contains("missing"));
        assert!(explain("not found: no YouTube match for A - B").contains("No matching"));
        assert!(explain("ERROR: [youtube] x: Video unavailable").contains("no longer"));
        assert!(explain("timed out").contains("connection"));
    }
}
