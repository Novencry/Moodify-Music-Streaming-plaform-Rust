//! Serialize dependent writes. Keep just the affected page Arcs for rollback.
use super::*;
use actions::{PlaylistPosition as Position, RootlistPosition as Root};
#[derive(Clone)]
pub enum Change {
    Like(Track, bool),
    Save(LibraryItem, bool),
    Follow(String, bool),
    Pin(String, bool),
    Create(String, bool),
    Edit(String, String, String),
    Public(String, bool),
    Delete(String),
    Add(String, Track),
    Remove(String, String),
    Move(String, String, Position),
    Place(String, Root),
}
use Change::*;
pub struct Undo {
    pages: Pages,
    keys: Vec<Route>,
    delete: Option<String>,
    message: &'static str,
    membership: Option<(String, bool)>,
}
impl Change {
    fn message(&self) -> &'static str {
        match self {
            Like(_, true) => "Added to Liked Songs",
            Like(_, false) => "Removed from Liked Songs",
            Save(i, true) if i.kind == LibraryKind::Artist => "Following",
            Save(i, false) if i.kind == LibraryKind::Artist => "Unfollowed",
            Save(_, true) => "Saved to Your Library",
            Save(_, false) => "Removed from Your Library",
            Follow(_, true) => "Following",
            Follow(_, false) => "Unfollowed",
            Pin(_, true) => "Pinned",
            Pin(_, false) => "Unpinned",
            Create(_, true) => "Folder created",
            Create(_, false) => "Playlist created",
            Edit(..) => "Changes saved",
            Public(_, true) => "Made public",
            Public(_, false) => "Made private",
            Delete(_) => "Removed from library",
            Add(..) => "Added to playlist",
            Remove(..) => "Removed from playlist",
            Move(..) => "Track moved",
            Place(..) => "Playlist moved",
        }
    }
    async fn apply(self, j: &Jobs) -> Result<Option<String>, SpotifyError> {
        let a = &j.api;
        let user = &j.user;
        match self {
            Like(t, true) => actions::like_tracks(a, &[t.uri]).await?,
            Like(t, false) => actions::unlike_tracks(a, &[t.uri]).await?,
            Save(i, on) => match (i.kind, on) {
                (LibraryKind::Playlist, true) => {
                    actions::add_to_rootlist(a, user, &[i.uri], Root::Top).await?
                }
                (LibraryKind::Playlist, false) => {
                    actions::remove_from_rootlist(a, user, &[i.uri]).await?
                }
                (_, true) => actions::add_to_library(a, &[i.uri], None).await?,
                (_, false) => actions::remove_from_library(a, &[i.uri]).await?,
            },
            Follow(u, true) => actions::follow_users(a, &[u]).await?,
            Follow(u, false) => actions::unfollow_users(a, &[u]).await?,
            Pin(u, true) => actions::pin_library_item(a, &u).await?,
            Pin(u, false) => actions::unpin_library_item(a, &u).await?,
            Create(name, true) => {
                actions::create_folder(a, user, &name, Root::Top).await?;
            }
            Create(name, false) => {
                return Ok(Some(
                    actions::create_playlist(a, user, &name, Root::Top).await?,
                ))
            }
            Edit(u, n, _) if u.contains(":folder:") => {
                actions::rename_folder(a, user, &u, &n).await?
            }
            Edit(u, n, d) => {
                actions::update_playlist_metadata(
                    a,
                    &u,
                    actions::PlaylistMetadataUpdate {
                        name: Some(&n),
                        description: (!d.is_empty()).then_some(d.as_str()),
                        clear_description: d.is_empty(),
                    },
                )
                .await?
            }
            Public(u, on) => actions::set_playlist_public(a, user, &u, on).await?,
            Delete(u) if u.contains(":folder:") => actions::delete_folder(a, user, &u).await?,
            Delete(u) => actions::delete_playlist(a, user, &u).await?,
            Add(u, t) => actions::add_to_playlist(a, &u, &[t.uri], Position::Bottom, None).await?,
            Remove(u, id) => actions::remove_from_playlist(a, &u, &[id]).await?,
            Move(u, id, pos) => actions::move_playlist_items(a, &u, &[id], pos).await?,
            Place(u, pos) => actions::move_in_rootlist(a, user, &[u], pos).await?,
        }
        Ok(None)
    }
    fn keys(&self) -> Vec<Route> {
        match self {
            Follow(u, _) => vec![Route::User(u.clone())],
            Like(..) => vec![Route::item(LIKED), Route::library()],
            Add(u, _) | Remove(u, _) | Move(u, ..) | Edit(u, ..) | Public(u, _)
                if !u.contains(":folder:") =>
            {
                vec![Route::item(u), Route::library()]
            }
            _ => vec![Route::library()],
        }
    }
    fn preview(&self, p: &mut Page, root: bool) {
        match p {
            Page::User(p) => {
                if let Follow(_, value) = self {
                    p.is_following = *value
                }
            }
            Page::Library(lib) => {
                let items = &mut lib.items;
                match self {
                    Save(i, true) if root => items.insert(0, i.clone()),
                    Save(i, false) => items.retain(|x| x.uri != i.uri),
                    Delete(u) => items.retain(|x| x.uri != *u),
                    Create(n, f) if root => items.insert(
                        0,
                        LibraryItem {
                            name: n.clone(),
                            kind: if *f {
                                LibraryKind::Folder
                            } else {
                                LibraryKind::Playlist
                            },
                            subtitle: "Saving…".into(),
                            ..Default::default()
                        },
                    ),
                    Edit(u, n, _) => {
                        if let Some(i) = items.iter_mut().find(|x| x.uri == *u) {
                            i.name = n.clone()
                        }
                    }
                    Pin(u, val) => {
                        if let Some(i) = items.iter_mut().find(|x| x.uri == *u) {
                            i.pinned = *val
                        }
                        items.sort_by_key(|x| !x.pinned)
                    }
                    Place(u, pos) => {
                        if let Some(i) = items.iter().position(|x| x.uri == *u) {
                            let x = items.remove(i);
                            match pos {
                                Root::Top if root => items.insert(0, x),
                                Root::Bottom if root => items.push(x),
                                _ => (),
                            }
                        }
                    }
                    _ => (),
                }
            }
            Page::List(l) => {
                match self {
                    Like(t, true) => {
                        l.tracks.insert(0, t.clone());
                        l.uids.insert(0, String::new())
                    }
                    Like(t, false) => {
                        if let Some(i) = l.tracks.iter().position(|x| x.uri == t.uri) {
                            l.tracks.remove(i);
                            if i < l.uids.len() {
                                l.uids.remove(i);
                            }
                        }
                    }
                    Edit(_, n, d) => {
                        l.title = n.clone();
                        l.description = d.clone()
                    }
                    Add(_, t) => {
                        l.tracks.push(t.clone());
                        l.uids.push(String::new())
                    }
                    Remove(_, id) | Move(_, id, _)
                        if !id.is_empty() && l.uids.len() == l.tracks.len() =>
                    {
                        if let Some(i) = l.uids.iter().position(|x| x == id) {
                            let t = l.tracks.remove(i);
                            let uid = l.uids.remove(i);
                            if let Move(_, _, pos) = self {
                                let dest = match pos {
                                    Position::Top => 0,
                                    Position::Bottom => l.uids.len(),
                                    Position::BeforeUid(k) => {
                                        l.uids.iter().position(|x| x == k).unwrap_or(i)
                                    }
                                    Position::AfterUid(k) => {
                                        l.uids.iter().position(|x| x == k).map_or(i, |j| j + 1)
                                    }
                                };
                                l.tracks.insert(dest, t);
                                l.uids.insert(dest, uid)
                            }
                        }
                    }
                    _ => (),
                }
                l.total_tracks = l.tracks.len() as u64;
                l.total_ms = l.tracks.iter().map(|t| t.duration_ms).sum()
            }
            _ => (),
        }
    }
}
impl Desk {
    pub fn change(&mut self, ctx: &mut Context, c: Change) {
        if self.pending.is_some() {
            ctx.toast(Some(Icon::Clock), "Wait for the current edit to finish");
            return;
        }
        let mut keys = c.keys();
        if !matches!(c, Like(..) | Follow(..) | Add(..) | Remove(..) | Move(..)) {
            keys.extend(
                self.pages
                    .keys()
                    .filter(|r| matches!(r,Route::Library(u) if !u.is_empty()))
                    .cloned(),
            );
        }
        let mut old = Pages::new();
        for r in &keys {
            self.loading.remove(r);
            if let Some(p) = self.pages.get_mut(r) {
                old.insert(r.clone(), p.clone());
                c.preview(Arc::make_mut(p), r == &Route::library())
            }
        }
        if let Like(t, val) = &c {
            if *val {
                self.likes.insert(t.uri.clone());
            } else {
                self.likes.remove(&t.uri);
            }
        }
        self.v.revision += 1;
        let membership = if let Save(i, value) = &c {
            Some((
                i.uri.clone(),
                self.v
                    .membership
                    .insert(i.uri.clone(), *value)
                    .unwrap_or(!value),
            ))
        } else {
            None
        };
        self.pending = Some(Undo {
            pages: old,
            keys,
            delete: if let Delete(u) = &c {
                Some(u.clone())
            } else {
                None
            },
            message: c.message(),
            membership,
        });
        let j = self.jobs.clone();
        tokio::spawn(async move {
            let result = c
                .apply(&j)
                .await
                .map_err(|_| "Couldn’t save changes. Refreshing from Spotify.");
            j.send(Event::Changed(result));
        });
    }
    pub fn finish_change(&mut self, ctx: &mut Context, res: Result<Option<String>, &'static str>) {
        let Some(undo) = self.pending.take() else {
            return;
        };
        let mut add_after: Option<(String, Track)> = None;
        match res {
            Err(msg) => {
                self.v.create_add_track = None;
                if let Some((u, value)) = undo.membership {
                    self.v.membership.insert(u, value);
                }
                self.pages.extend(undo.pages);
                if let Some(Page::List(l)) = self.pages.get(&Route::item(LIKED)).map(AsRef::as_ref)
                {
                    self.likes = l.tracks.iter().map(|t| t.uri.clone()).collect()
                }
                ctx.toast(Some(Icon::Warning), msg)
            }
            Ok(new) => {
                ctx.toast(Some(Icon::Check), undo.message);
                if let Some(u) = undo.delete {
                    self.pages.remove(&Route::item(&u));
                    self.pages.remove(&Route::Library(u.clone()));
                    if self.route.uri() == u {
                        self.go(Route::library())
                    }
                }
                if let Some(u) = new {
                    if let Some(track) = self.v.create_add_track.take() {
                        add_after = Some((u, track));
                    } else {
                        self.go(Route::item(&u))
                    }
                }
            }
        }
        for k in undo.keys {
            if k == Route::library() || self.pages.contains_key(&k) {
                self.reload(k)
            }
        }
        if let Some((u, track)) = add_after {
            self.change(ctx, Change::Add(u, track));
        }
    }
    pub fn like(&mut self, ctx: &mut Context, t: &Track) {
        if t.uri.starts_with("spotify:episode:") {
            self.change(
                ctx,
                Save(
                    LibraryItem {
                        uri: t.uri.clone(),
                        name: t.title.clone(),
                        art: t.art.clone(),
                        ..Default::default()
                    },
                    !self.saved(&t.uri),
                ),
            )
        } else if t.uri.starts_with("spotify:track:") {
            if !self.pages.contains_key(&Route::item(LIKED)) {
                self.reload(Route::item(LIKED));
                ctx.toast(Some(Icon::Clock), "Refreshing Liked Songs");
                return;
            }
            self.change(ctx, Like(t.clone(), !self.saved(&t.uri)))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn moving_duplicates_uses_row_ids() {
        let t = Track {
            uri: "same".into(),
            ..Default::default()
        };
        let mut p = Page::List(PlaylistPage {
            tracks: vec![t.clone(), t.clone(), t],
            uids: vec!["a".into(), "b".into(), "c".into()],
            ..Default::default()
        });
        Move("p".into(), "a".into(), Position::AfterUid("b".into())).preview(&mut p, false);
        Remove("p".into(), "c".into()).preview(&mut p, false);
        let Page::List(l) = p else { panic!() };
        assert_eq!(l.uids, ["b", "a"]);
        assert_eq!(l.total_tracks, 2);
    }
}
