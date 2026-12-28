use super::*;
use actions::{PlaylistPosition as Position, RootlistPosition as Root};
use changes::Change;
use rust_glass::geometry::smoothstep;

pub struct MenuExit {
    at: f64,
    confirmed: bool,
}

#[derive(Clone)]
pub enum Menu {
    Create,
    Edit {
        uri: String,
        name: String,
        desc: String,
        folder: bool,
    },
    Delete(String, String),
    Logout,
    Clear,
    Song(Box<Track>, Option<(String, String)>),
    Artist {
        uri: String,
        name: String,
    },
    Library(LibraryItem),
    Details(String, String, bool),
    Move(String),
}
impl Menu {
    pub fn track(t: Track, src: Option<(String, String)>) -> Self {
        Self::Song(Box::new(t), src)
    }
    pub fn artist(artist: ArtistRef) -> Self {
        Self::Artist {
            uri: artist.uri,
            name: artist.name,
        }
    }
    pub fn library_item(item: &LibraryItem) -> Self {
        if item.kind == LibraryKind::Artist {
            Self::artist(ArtistRef {
                uri: item.uri.clone(),
                name: item.name.clone(),
            })
        } else {
            Self::Library(item.clone())
        }
    }
    fn key(&self) -> String {
        match self {
            Song(t, src) => format!(
                "song:{}|{}",
                t.uri,
                src.as_ref()
                    .map(|(u, id)| format!("{u}:{id}"))
                    .unwrap_or_default()
            ),
            Artist { uri, .. } => format!("artist:{uri}"),
            Library(i) => format!("library:{}", i.uri),
            Details(u, ..) => format!("details:{u}"),
            Create => "create".into(),
            Edit { uri, folder, .. } => format!("edit:{uri}:{folder}"),
            Delete(u, _) => format!("delete:{u}"),
            Move(u) => format!("move:{u}"),
            Logout => "logout".into(),
            Clear => "clear".into(),
        }
    }
    pub fn same_target(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SleepChoice {
    Minutes(u64),
    EndOfTrack,
    Cancel,
}

pub struct PickState {
    pub track: Track,
    pub query: String,
    pub folder: Option<LibraryItem>,
    pub items: Option<Vec<LibraryItem>>,
    pub loading: bool,
    pub request: u64,
    pub focus: bool,
}
impl PickState {
    fn new(track: Track) -> Self {
        Self {
            track,
            query: String::new(),
            folder: None,
            items: None,
            loading: false,
            request: 0,
            focus: true,
        }
    }
}

pub enum Submenu {
    Sleep,
    Artists(Vec<ArtistRef>),
    Pick(PickState),
}

#[derive(Clone)]
enum SubKind {
    Sleep,
    Artists(Vec<ArtistRef>),
    Pick(Box<Track>),
}

struct Entry {
    icon: Icon,
    label: String,
    action: Option<Do>,
    submenu: Option<SubKind>,
    hint: Option<String>,
    divider: bool,
    danger: bool,
}
impl Entry {
    fn new(icon: Icon, label: impl Into<String>, action: Do) -> Self {
        Self {
            icon,
            label: label.into(),
            action: Some(action),
            submenu: None,
            hint: None,
            divider: false,
            danger: false,
        }
    }
    fn submenu(icon: Icon, label: impl Into<String>, kind: SubKind) -> Self {
        Self {
            icon,
            label: label.into(),
            action: None,
            submenu: Some(kind),
            hint: None,
            divider: false,
            danger: false,
        }
    }
    fn divider(mut self) -> Self {
        self.divider = true;
        self
    }
    fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
}

enum Do {
    Open(Route),
    Play(Route),
    Change(Change),
    Copy(String),
    Share(String),
    OpenUrl(String),
    Next(Menu),
    PlayTrack,
    Download,
    Queue(bool),
    Edit(String),
    Pin(String, bool),
    Sleep(SleepChoice),
    Radio {
        label: String,
        context: String,
        seed: String,
    },
    BlockArtist {
        uri: String,
        name: String,
        blocked: bool,
    },
    Credits(Box<Track>),
}
use Menu::*;

fn copy(ctx: &mut Context, uri: &str) {
    let link = uri.strip_prefix("spotify:").map_or_else(
        || uri.to_owned(),
        |s| format!("https://open.spotify.com/{}", s.replace(':', "/")),
    );
    ctx.copy_text(link);
    ctx.toast(Some(Icon::Copy), "Link copied")
}

const ROW_H: f32 = 38.;
const DIVIDER_H: f32 = 9.;
const MENU_PAD: f32 = 10.;
const PICK_W: f32 = 300.;

enum PickAction {
    Back,
    OpenFolder(LibraryItem),
    Add(LibraryItem, Track),
    Create(Track),
}

impl Desk {
    pub fn popup(&mut self, ctx: &mut Context, menu: Menu) {
        if matches!(&menu, Menu::Song(t, _) if t.narration.is_some()) {
            self.open_dj();
            return;
        }
        self.v.menu_focus = matches!(menu, Edit { .. });
        self.v.menu = Some(menu);
        self.v.menu_exit = None;
        self.v.menu_time = ctx.time;
        self.v.menu_pos = ctx.pointer_or(ctx.screen.center());
        self.v.submenu = None;
        self.v.submenu_time = ctx.time;
        ctx.set_focus(None);
        ctx.request_repaint()
    }

    fn options(&self, m: &Menu, ctx: &Context) -> Vec<Entry> {
        let mut list = Vec::new();
        match m {
            Create => {
                for folder in [false, true] {
                    list.push(Entry::new(
                        if folder { Icon::Folder } else { Icon::Music },
                        if folder { "New folder" } else { "New playlist" },
                        Do::Next(Edit {
                            uri: String::new(),
                            name: String::new(),
                            desc: String::new(),
                            folder,
                        }),
                    ))
                }
            }
            Song(t, src) => {
                let track = (**t).clone();
                let local = local_files::is_local_uri(&track.uri);
                list.push(Entry::new(Icon::Play, "Play", Do::PlayTrack));
                list.push(Entry::new(Icon::Forward, "Play next", Do::Queue(true)));
                if !local {
                    list.push(
                        Entry::submenu(
                            Icon::Plus,
                            "Add to playlist",
                            SubKind::Pick(Box::new(track.clone())),
                        )
                        .divider(),
                    );
                    if track.uri.starts_with("spotify:track:") {
                        let saved = self.saved(&track.uri);
                        list.push(Entry::new(
                            Icon::Heart,
                            if saved {
                                "Remove from Liked Songs"
                            } else {
                                "Add to Liked Songs"
                            },
                            Do::Change(Change::Like(track.clone(), !saved)),
                        ));
                    }
                    list.push(Entry::new(
                        Icon::Queue,
                        "Add to queue",
                        Do::Queue(false),
                    ));
                } else {
                    list.push(Entry::new(
                        Icon::Queue,
                        "Add to queue",
                        Do::Queue(false),
                    ));
                }
                if moodify_bridge::downloadable(&track.uri)
                    || (self.jobs.guest && moodify_bridge::youtube_version(&track).is_some())
                {
                    list.push(Entry::new(Icon::Download, "Download", Do::Download));
                }
                let sleep = Entry::submenu(Icon::Clock, "Sleep timer", SubKind::Sleep)
                    .divider();
                list.push(if let Some(hint) = self.sleep_status() {
                    sleep.hint(hint)
                } else {
                    sleep
                });
                if !local {
                    list.push(
                        Entry::new(
                            Icon::Music,
                            "Go to track radio",
                            Do::Radio {
                                label: format!("{} Radio", track.title),
                                context: track.uri.clone(),
                                seed: track.uri.clone(),
                            },
                        )
                        .divider(),
                    );
                    let artists: Vec<ArtistRef> = track
                        .artists
                        .iter()
                        .filter(|a| !a.uri.is_empty() && a.uri.starts_with("spotify:artist:"))
                        .cloned()
                        .collect();
                    if artists.len() == 1 {
                        list.push(Entry::new(
                            Icon::User,
                            "Go to artist",
                            Do::Open(Route::item(&artists[0].uri)),
                        ));
                    } else if artists.len() > 1 {
                        list.push(Entry::submenu(
                            Icon::User,
                            "Go to artist",
                            SubKind::Artists(artists),
                        ));
                    }
                    if let Some(al) = track.album.as_ref().filter(|a| !a.uri.is_empty()) {
                        list.push(Entry::new(
                            Icon::Layers,
                            "Go to album",
                            Do::Open(Route::item(&al.uri)),
                        ));
                    }
                    if track.uri.starts_with("spotify:track:") {
                        list.push(Entry::new(
                            Icon::Info,
                            "View credits",
                            Do::Credits(Box::new(track.clone())),
                        ));
                    }
                    if let Some((u, id)) = src {
                        if let Some(Page::List(p)) =
                            self.pages.get(&Route::item(u)).map(AsRef::as_ref)
                        {
                            if let Some(i) = p.uids.iter().position(|v| v == id) {
                                let mv = |pos| {
                                    Do::Change(Change::Move(u.clone(), id.clone(), pos))
                                };
                                let mut added = false;
                                let mut add = |entry: Entry| {
                                    if !added {
                                        list.push(Entry {
                                            divider: true,
                                            ..entry
                                        });
                                        added = true;
                                    } else {
                                        list.push(entry);
                                    }
                                };
                                if i > 0 {
                                    add(Entry::new(
                                        Icon::ChevronUp,
                                        "Move up",
                                        mv(Position::BeforeUid(p.uids[i - 1].clone())),
                                    ));
                                    add(Entry::new(
                                        Icon::ArrowUp,
                                        "Move to top",
                                        mv(Position::Top),
                                    ))
                                }
                                if i + 1 < p.uids.len() {
                                    add(Entry::new(
                                        Icon::ChevronDown,
                                        "Move down",
                                        mv(Position::AfterUid(p.uids[i + 1].clone())),
                                    ));
                                    add(Entry::new(
                                        Icon::Download,
                                        "Move to bottom",
                                        mv(Position::Bottom),
                                    ))
                                }
                                add(
                                    Entry::new(
                                        Icon::Trash,
                                        "Remove from playlist",
                                        Do::Change(Change::Remove(u.clone(), id.clone())),
                                    )
                                    .danger(),
                                )
                            }
                        }
                    }
                    let shift = ctx.input.modifiers.shift;
                    list.push(
                        if shift {
                            Entry::new(Icon::Copy, "Copy link", Do::Copy(track.uri.clone()))
                        } else {
                            Entry::new(Icon::Share, "Share", Do::Share(track.uri.clone()))
                        }
                        .divider(),
                    );
                }
            }
            Artist { uri, name } => {
                let following = self.saved(uri);
                list.push(Entry::new(
                    if following { Icon::Check } else { Icon::Plus },
                    if following { "Unfollow" } else { "Follow" },
                    Do::Change(Change::Save(
                        LibraryItem {
                            uri: uri.clone(),
                            kind: LibraryKind::Artist,
                            name: name.clone(),
                            ..Default::default()
                        },
                        !following,
                    )),
                ));
                let blocked = self.artist_blocked(uri);
                list.push(Entry::new(
                    Icon::Minus,
                    if blocked {
                        "Allow this artist"
                    } else {
                        "Don't play this artist"
                    },
                    Do::BlockArtist {
                        uri: uri.clone(),
                        name: name.clone(),
                        blocked: !blocked,
                    },
                ));
                list.push(Entry::new(
                    Icon::Music,
                    "Go to artist radio",
                    Do::Radio {
                        label: format!("{name} Radio"),
                        context: uri.clone(),
                        seed: String::new(),
                    },
                ));
                list.push(Entry::new(
                    Icon::Warning,
                    "Report",
                    Do::OpenUrl("https://support.spotify.com/content-policy-reporting/".into()),
                ));
                let shift = ctx.input.modifiers.shift;
                list.push(if shift {
                    Entry::new(Icon::Copy, "Copy link", Do::Copy(uri.clone()))
                } else {
                    Entry::new(Icon::Share, "Share", Do::Share(uri.clone()))
                });
            }
            Library(i) if moodify_bridge::is_library_uri(&i.uri) => {
                // Combined app: Moodify storage items are local — Play/Open
                // only, no Spotify mutations (pin/move/follow) apply.
                list.push(Entry::new(
                    Icon::Play,
                    "Play",
                    Do::Play(Route::item(&i.uri)),
                ));
                list.push(Entry::new(
                    Icon::ChevronRight,
                    "Open",
                    Do::Open(Route::item(&i.uri)),
                ));
            }
            Library(i) if i.kind == LibraryKind::Folder => {
                list.push(Entry::new(
                    Icon::Folder,
                    "Open folder",
                    Do::Open(Route::Library(i.uri.clone())),
                ));
                list.push(Entry::new(
                    Icon::Pencil,
                    "Rename",
                    Do::Next(Edit {
                        uri: i.uri.clone(),
                        name: i.name.clone(),
                        desc: String::new(),
                        folder: true,
                    }),
                ));
                list.push(
                    Entry::new(
                        Icon::Trash,
                        "Delete folder",
                        Do::Next(Delete(i.uri.clone(), i.name.clone())),
                    )
                    .danger(),
                );
            }
            Library(_) | Details(..) => {
                let (u, name, own, item) = match m {
                    Library(i) => (
                        &i.uri,
                        &i.name,
                        i.kind == LibraryKind::Playlist && i.subtitle == "You",
                        Some(i),
                    ),
                    Details(u, n, b) => (u, n, *b, self.library().iter().find(|i| i.uri == *u)),
                    _ => unreachable!(),
                };
                let u = match item.map(|i| i.kind) {
                    Some(LibraryKind::LikedSongs) => LIKED.into(),
                    Some(LibraryKind::YourEpisodes) => {
                        format!("spotify:playlist:{YOUR_EPISODES_PLAYLIST_ID}")
                    }
                    _ => u.clone(),
                };
                list.push(Entry::new(Icon::Play, "Play", Do::Play(Route::item(&u))));
                list.push(Entry::new(
                    Icon::ChevronRight,
                    "Open",
                    Do::Open(Route::item(&u)),
                ));
                if let Some(i) = item {
                    list.push(Entry::new(
                        Icon::Pin,
                        if i.pinned { "Unpin" } else { "Pin to library" },
                        Do::Pin(i.uri.clone(), !i.pinned),
                    ));
                    if i.kind == LibraryKind::Playlist {
                        list.push(Entry::new(
                            Icon::Folder,
                            "Move to:",
                            Do::Next(Move(u.clone())),
                        ))
                    }
                    if !own
                        && !matches!(
                            i.kind,
                            LibraryKind::LikedSongs | LibraryKind::YourEpisodes
                        )
                    {
                        list.push(Entry::new(
                            Icon::Minus,
                            "Remove from library",
                            Do::Change(Change::Save(i.clone(), false)),
                        ))
                    }
                }
                if own {
                    list.push(Entry::new(
                        Icon::Pencil,
                        "Edit details",
                        Do::Edit(u.clone()),
                    ));
                    list.push(Entry::new(
                        Icon::Eye,
                        "Make public",
                        Do::Change(Change::Public(u.clone(), true)),
                    ));
                    list.push(Entry::new(
                        Icon::User,
                        "Make private",
                        Do::Change(Change::Public(u.clone(), false)),
                    ));
                    list.push(
                        Entry::new(
                            Icon::Trash,
                            "Delete playlist",
                            Do::Next(Delete(u.clone(), name.clone())),
                        )
                        .danger(),
                    );
                }
                list.push(Entry::new(
                    Icon::Link,
                    "Copy link",
                    Do::Copy(u),
                ));
            }
            Move(u) => {
                list.push(Entry::new(
                    Icon::ArrowUp,
                    "Top of library",
                    Do::Change(Change::Place(u.clone(), Root::Top)),
                ));
                list.push(Entry::new(
                    Icon::Download,
                    "Bottom of library",
                    Do::Change(Change::Place(u.clone(), Root::Bottom)),
                ));
                for f in self
                    .library()
                    .iter()
                    .filter(|i| i.kind == LibraryKind::Folder)
                {
                    if let Some((_, hash)) = f.uri.rsplit_once(":folder:") {
                        list.push(Entry::new(
                            Icon::Folder,
                            f.name.clone(),
                            Do::Change(Change::Place(
                                u.clone(),
                                Root::BeforeUri(format!("spotify:end-group:{hash}")),
                            )),
                        ))
                    }
                }
            }
            _ => (),
        }
        list
    }

    fn dismiss_menu(&mut self, ctx: &mut Context, menu: Menu, confirmed: bool) {
        if matches!(menu, Edit { .. }) {
            self.v.create_add_track = None;
        }
        ctx.set_focus(None);
        ctx.request_repaint();
        if ctx.theme.reduce_motion {
            self.v.logout = confirmed && matches!(menu, Logout);
        } else {
            self.v.menu_exit = Some(MenuExit {
                at: ctx.time,
                confirmed,
            });
            self.v.menu = Some(menu);
        }
    }

    fn menu_dims(&self, ctx: &Context, m: &Menu, entries: &[Entry]) -> (f32, f32, f32) {
        let dialog = matches!(m, Edit { .. } | Delete(..) | Clear);
        let w = if dialog {
            428.
        } else if matches!(m, Song(..)) || matches!(m, Artist { .. }) {
            286.
        } else {
            278.
        };
        let pad = if dialog { 22. } else { MENU_PAD };
        let content: f32 = entries
            .iter()
            .enumerate()
            .map(|(i, e)| ROW_H + if i > 0 && e.divider { DIVIDER_H } else { 0. })
            .sum();
        let h = match m {
            Edit { uri, folder, .. } if !uri.is_empty() && !*folder => 300.,
            Edit { .. } => 200.,
            Delete(..) | Clear => 206.,
            _ => (content + pad * 2. + 2.).clamp(62., ctx.screen.height() - 24.),
        };
        (w, h, pad)
    }

    fn pick_items(&self, pick: &PickState) -> Vec<LibraryItem> {
        let source: Vec<LibraryItem> = if pick.folder.is_some() {
            pick.items.clone().unwrap_or_default()
        } else {
            self.library()
                .iter()
                .filter(|i| {
                    matches!(
                        i.kind,
                        LibraryKind::LikedSongs | LibraryKind::Playlist | LibraryKind::Folder
                    )
                })
                .cloned()
                .collect()
        };
        let q = pick.query.trim().to_lowercase();
        source
            .into_iter()
            .filter(|i| q.is_empty() || i.name.to_lowercase().contains(&q))
            .collect()
    }

    fn submenu_size(&self, ctx: &Context, sub: &Submenu) -> Vec2 {
        match sub {
            Submenu::Sleep => {
                let rows = 7 + if self.v.sleep.is_some() { 1 } else { 0 };
                let extra = if self.v.sleep.is_some() { DIVIDER_H } else { 0. };
                vec2(226., ROW_H * rows as f32 + extra + MENU_PAD * 2. + 2.)
            }
            Submenu::Artists(artists) => {
                let rows = artists.len().max(1);
                vec2(
                    236.,
                    ROW_H * rows as f32 + MENU_PAD * 2. + 2.,
                )
            }
            Submenu::Pick(pick) => {
                let items = self.pick_items(pick);
                let rows = if pick.loading || items.is_empty() {
                    1
                } else {
                    items.len()
                };
                let list_h = (rows as f32 * ROW_H).min(ROW_H * 9.);
                let back = if pick.folder.is_some() { 34. } else { 0. };
                let h = MENU_PAD * 2. + 42. + back + ROW_H + 10. + list_h + 4.;
                vec2(PICK_W, h.clamp(220., ctx.screen.height() - 24.))
            }
        }
    }

    fn submenu_pos(ctx: &Context, anchor: Rect, size: Vec2) -> Vec2 {
        let screen = ctx.screen.shrink(10.);
        let x = if anchor.right() + 8. + size.x <= screen.right() {
            anchor.right() + 8.
        } else {
            (anchor.left() - 8. - size.x).max(screen.left())
        };
        let y = anchor.top().min(screen.bottom() - size.y).max(screen.top());
        vec2(x, y)
    }

    fn same_submenu(sub: &Submenu, kind: &SubKind) -> bool {
        match (sub, kind) {
            (Submenu::Sleep, SubKind::Sleep) => true,
            (Submenu::Artists(a), SubKind::Artists(b)) => {
                a.len() == b.len()
                    && a.iter().zip(b.iter()).all(|(x, y)| x.uri == y.uri)
            }
            (Submenu::Pick(p), SubKind::Pick(t)) => p.track.uri == t.uri,
            _ => false,
        }
    }

    fn open_pick_folder(&mut self, folder: LibraryItem, request: u64) {
        if let Some(Submenu::Pick(pick)) = self.v.submenu.as_mut() {
            pick.folder = Some(folder);
            pick.items = None;
            pick.loading = true;
            pick.query.clear();
            pick.request = request;
            pick.focus = true;
        }
        if let Some(Submenu::Pick(pick)) = self.v.submenu.as_ref() {
            if let Some(folder) = &pick.folder {
                self.jobs.library_folder(folder.uri.clone(), request);
            }
        }
    }

    pub fn menu(&mut self, ctx: &mut Context) {
        let Some(mut m) = self.v.menu.take() else {
            return;
        };
        let mut entries = self.options(&m, ctx);
        if ctx.input.secondary_clicked
            && ctx.time > self.v.menu_time
            && self.v.menu_exit.is_none()
        {
            let pointer = ctx.input.pointer.unwrap_or(self.v.menu_pos);
            let target = self
                .v
                .right_targets
                .iter()
                .rev()
                .find(|(rect, _)| rect.contains(pointer))
                .map(|(_, menu)| menu.clone());
            let (w, h, _) = self.menu_dims(ctx, &m, &entries);
            let area = if matches!(m, Edit { .. } | Delete(..) | Clear | Logout) {
                Rect::from_center_size(ctx.screen.center(), vec2(w, h))
            } else {
                Rect::from_min_size(self.v.menu_pos, vec2(w, h)).clamp_inside(ctx.screen.shrink(12.))
            };
            let sub_rect = self.v.submenu.as_ref().map(|sub| {
                let size = self.submenu_size(ctx, sub);
                Rect::from_min_size(self.v.submenu_pos, size).clamp_inside(ctx.screen.shrink(8.))
            });
            let inside = area.contains(pointer) || sub_rect.is_some_and(|r| r.contains(pointer));
            if let Some(target_menu) = target {
                if target_menu.same_target(&m) {
                    self.dismiss_menu(ctx, m.clone(), false);
                    if self.v.menu_exit.is_none() {
                        return;
                    }
                } else if !inside {
                    self.v.menu = Some(target_menu.clone());
                    self.v.menu_exit = None;
                    self.v.menu_time = ctx.time;
                    self.v.menu_pos = pointer;
                    self.v.submenu = None;
                    self.v.submenu_time = ctx.time;
                    ctx.set_focus(None);
                    ctx.request_repaint();
                    m = target_menu;
                    entries = self.options(&m, ctx);
                } else {
                    self.dismiss_menu(ctx, m.clone(), false);
                    if self.v.menu_exit.is_none() {
                        return;
                    }
                }
            } else {
                self.dismiss_menu(ctx, m.clone(), false);
                if self.v.menu_exit.is_none() {
                    return;
                }
            }
        }
        let closing = self.v.menu_exit.is_some();
        let entered = |now: f64| ((now - self.v.menu_time) / 0.18).clamp(0., 1.) as f32;
        let appear = |t: f32| 1. - (1. - t).powi(3);
        let (t, presence) = if let Some(exit) = &self.v.menu_exit {
            let progress = ((ctx.time - exit.at) / 0.15) as f32;
            if progress >= 1. || ctx.theme.reduce_motion {
                self.v.logout = exit.confirmed && matches!(m, Logout);
                self.v.menu_exit = None;
                self.v.submenu = None;
                ctx.set_focus(None);
                ctx.request_repaint();
                return;
            }
            let from = entered(exit.at);
            let fade = 1. - smoothstep(0., 1., progress);
            (from * (1. - progress), appear(from) * fade)
        } else if ctx.theme.reduce_motion {
            (1., 1.)
        } else {
            let t = entered(ctx.time);
            (t, appear(t))
        };
        if t < 1. || closing {
            ctx.request_repaint();
        }
        let mut escape = ctx.input.take_key(Key::Escape);
        if matches!(m, Logout) {
            match sign_out_dialog(ctx, self.v.menu_time, t, presence, closing, escape) {
                Some(confirmed) if !closing => self.dismiss_menu(ctx, m, confirmed),
                _ => self.v.menu = Some(m),
            }
            return;
        }
        if !closing && escape && self.v.submenu.is_some() {
            self.v.submenu = None;
            self.v.submenu_time = ctx.time;
            escape = false;
            ctx.set_focus(None);
            ctx.request_repaint();
        }
        let dialog = matches!(m, Edit { .. } | Delete(..) | Clear);
        let (w, h, pad) = self.menu_dims(ctx, &m, &entries);
        let area = if dialog {
            Rect::from_center_size(ctx.screen.center(), vec2(w, h))
        } else {
            Rect::from_min_size(self.v.menu_pos, vec2(w, h)).clamp_inside(ctx.screen.shrink(12.))
        };
        let block = ctx.layer(Id::new("scrim"), Order::Modal);
        ctx.interact(
            Id::new("block"),
            ctx.screen,
            ctx.screen,
            block,
            Sense::Click,
        );
        let s = ctx.screen;
        ctx.painter(block, s).fill(
            s,
            0.,
            Color::black(if dialog { 0.52 * t } else { 0.14 * t }),
        );
        let mut submenu = self.v.submenu.take();
        let sub_rect_now = submenu.as_ref().map(|sub| {
            let size = self.submenu_size(ctx, sub);
            Rect::from_min_size(self.v.submenu_pos, size).clamp_inside(ctx.screen.shrink(8.))
        });
        let mut close = escape;
        if ctx.input.pressed {
            if let Some(p) = ctx.input.pointer {
                if !area.contains(p) && !sub_rect_now.is_some_and(|r| r.contains(p)) {
                    close = true;
                }
            }
        }
        let mut selected: Option<Do> = None;
        let mut pick_action: Option<PickAction> = None;
        let mut open_sub: Option<(SubKind, Rect)> = None;
        let mut plain_hover = false;
        let offset = 1. - presence;
        let panel_rect = area.scale_from_center(1. - 0.08 * offset, 1. - 0.12 * offset);
        Panel::new(("options", self.v.menu_time.to_bits()), panel_rect)
            .presence(1. - offset)
            .order(Order::Popup)
            .padding(pad)
            .corner(if dialog { 24. } else { 22. })
            .show(ctx, |ui| {
                if closing || close {
                    freeze_menu(ui);
                }
                let a = ui.available();
                match &mut m {
                    Edit {
                        uri,
                        name,
                        desc,
                        folder,
                    } => {
                        let create = uri.is_empty();
                        heading(
                            ui,
                            match (create, *folder) {
                                (true, true) => "Create folder",
                                (true, false) => "Create playlist",
                                (false, true) => "Rename folder",
                                _ => "Edit playlist",
                            },
                        );
                        let r = ui.add(TextEdit::new(name).width(a.width()).hint("Name"));
                        if self.v.menu_focus {
                            ui.ctx.set_focus(Some(r.id));
                            self.v.menu_focus = false;
                        }
                        if !*folder && !create {
                            ui.add(
                                TextEdit::new(desc)
                                    .width(a.width())
                                    .rows(3)
                                    .hint("Description"),
                            );
                        }
                        let valid = !name.trim().is_empty();
                        if buttons(ui, a, if create { "Create" } else { "Save" }, &mut close)
                            && valid
                        {
                            selected = Some(Do::Change(if create {
                                Change::Create(name.trim().into(), *folder)
                            } else {
                                Change::Edit(
                                    uri.clone(),
                                    name.trim().into(),
                                    desc.trim().into(),
                                )
                            }))
                        }
                    }
                    Delete(..) | Clear => {
                        let (label, body, ok) = match &m {
                            Delete(u, n) => (
                                "Remove from library?",
                                if u.contains(":folder:") {
                                    format!("Delete “{n}” and all playlists inside this folder?")
                                } else {
                                    format!("Remove “{n}” from your library?")
                                },
                                "Delete",
                            ),
                            _ => (
                                "Clear audio cache?",
                                "Downloaded audio will be fetched again as needed. Local files are kept."
                                    .into(),
                                "Clear",
                            ),
                        };
                        heading(ui, label);
                        para(ui, &ellipsize(&body, 120));
                        if buttons(ui, a, ok, &mut close) {
                            match &m {
                                Delete(u, _) => {
                                    selected = Some(Do::Change(Change::Delete(u.clone())))
                                }
                                _ => self.jobs.cache(true),
                            }
                            close = true
                        }
                    }
                    _ => {
                        if entries.is_empty() {
                            para(ui, "No editable playlists. Create one in Your Library.");
                        }
                        ScrollArea::new().show(ui, |ui| {
                            ui.spacing = 0.;
                            for (n, entry) in entries.into_iter().enumerate() {
                                if n > 0 && entry.divider {
                                    let sp = row(ui, DIVIDER_H);
                                    ui.painter().fill(
                                        rect(sp.left() + 11., sp.center().y, sp.width() - 22., 1.),
                                        0.,
                                        Color::white(0.09),
                                    );
                                }
                                let b = row(ui, ROW_H);
                                if !ui.clip.intersects(&b) {
                                    continue;
                                }
                                let (r, hv) = hit(ui, ("menu-item", n), b, &entry.label);
                                let down = press(ui, &r);
                                let item = b.shrink(down * 1.5);
                                let danger = entry.danger;
                                let icon_color = if danger || entry.icon == Icon::Heart {
                                    PINK
                                } else {
                                    MUTED.lerp(WHITE, hv)
                                };
                                let text_color = if danger {
                                    PINK
                                } else {
                                    WHITE.lerp(MUTED, 0.08 * (1. - hv))
                                };
                                let mut p = ui.painter();
                                p.fill(item, 12., Color::white(0.105 * hv));
                                p.stroke(item, 12., 1., Color::white(0.075 * hv));
                                p.icon(
                                    vec2(item.left() + 20., item.center().y),
                                    18.,
                                    entry.icon,
                                    icon_color,
                                );
                                drop(p);
                                let mut label_right = item.right() - 14.;
                                if entry.submenu.is_some() {
                                    ui.painter().icon(
                                        vec2(item.right() - 17., item.center().y),
                                        15.,
                                        Icon::ChevronRight,
                                        MUTED.lerp(WHITE, hv),
                                    );
                                    label_right -= 22.;
                                }
                                if let Some(hint) = &entry.hint {
                                    let tw = ui.ctx.measure(hint, 12.5, Weight::Medium).x;
                                    text(
                                        ui,
                                        rect(
                                            label_right - tw - 4.,
                                            item.top(),
                                            tw + 4.,
                                            ROW_H,
                                        ),
                                        hint,
                                        12.5,
                                        Weight::Medium,
                                        FAINT.lerp(MUTED, hv),
                                    );
                                    label_right -= tw + 10.;
                                }
                                text(
                                    ui,
                                    rect(
                                        item.left() + 42.,
                                        item.top(),
                                        (label_right - item.left() - 42.).max(20.),
                                        ROW_H,
                                    ),
                                    &entry.label,
                                    14.5,
                                    Weight::Medium,
                                    text_color,
                                );
                                if r.hovered {
                                    if let Some(kind) = entry.submenu.clone() {
                                        open_sub = Some((kind, b));
                                    } else if entry.action.is_some() {
                                        plain_hover = true;
                                    }
                                }
                                if r.clicked() {
                                    if let Some(action) = entry.action {
                                        selected = Some(action);
                                    } else if let Some(kind) = entry.submenu.clone() {
                                        open_sub = Some((kind, b));
                                    }
                                }
                            }
                        });
                    }
                }
            });
        if let Some((kind, anchor)) = open_sub {
            if !submenu
                .as_ref()
                .is_some_and(|sub| Self::same_submenu(sub, &kind))
            {
                let (sub, size) = match kind {
                    SubKind::Sleep => (Submenu::Sleep, Vec2::ZERO),
                    SubKind::Artists(a) => (Submenu::Artists(a), Vec2::ZERO),
                    SubKind::Pick(t) => (Submenu::Pick(PickState::new(*t)), Vec2::ZERO),
                };
                let size = if size.x > 0. {
                    size
                } else {
                    self.submenu_size(ctx, &sub)
                };
                self.v.submenu_pos = Self::submenu_pos(ctx, anchor, size);
                self.v.submenu_time = ctx.time;
                submenu = Some(sub);
                ctx.request_repaint();
            }
        } else if plain_hover {
            submenu = None;
        }
        if let Some(mut sub) = submenu {
            let size = self.submenu_size(ctx, &sub);
            let screen = ctx.screen.shrink(8.);
            let pos = vec2(
                self.v.submenu_pos.x.min(screen.right() - size.x).max(screen.left()),
                self.v.submenu_pos
                    .y
                    .min(screen.bottom() - size.y)
                    .max(screen.top()),
            );
            self.v.submenu_pos = pos;
            let rect = Rect::from_min_size(pos, size);
            let sub_presence = if closing {
                presence
            } else if ctx.theme.reduce_motion {
                1.
            } else {
                appear(((ctx.time - self.v.submenu_time) / 0.14).clamp(0., 1.) as f32)
            };
            if sub_presence < 1. || closing {
                ctx.request_repaint();
            }
            if sub_presence > 0.001 {
                Panel::new(("submenu", self.v.submenu_time.to_bits()), rect)
                    .presence(sub_presence)
                    .order(Order::Popup)
                    .padding(MENU_PAD)
                    .corner(22.)
                    .show(ctx, |ui| {
                        if closing || close {
                            freeze_menu(ui);
                        }
                        ui.opacity *= sub_presence;
                        let action = self.draw_submenu(ui, &mut sub);
                        match action {
                            Some(SubAction::Do(d)) => selected = Some(d),
                            Some(SubAction::Pick(p)) => pick_action = Some(p),
                            None => {}
                        }
                    });
            }
            let consumed = selected.is_some() || pick_action.is_some();
            let keep_pick = pick_action
                .as_ref()
                .is_some_and(|a| matches!(a, PickAction::Back | PickAction::OpenFolder(_)));
            if !closing && selected.is_none() && !close && (!consumed || keep_pick) {
                self.v.submenu = Some(sub);
            }
        }
        if closing {
            self.v.menu = Some(m);
        } else if let Some(action) = pick_action {
            match action {
                PickAction::Back => {
                    if let Some(Submenu::Pick(pick)) = self.v.submenu.as_mut() {
                        pick.folder = None;
                        pick.items = None;
                        pick.loading = false;
                        pick.query.clear();
                        pick.focus = true;
                    }
                    self.v.menu = Some(m);
                }
                PickAction::OpenFolder(folder) => {
                    let request = if let Some(Submenu::Pick(pick)) = self.v.submenu.as_mut() {
                        pick.request += 1;
                        pick.request
                    } else {
                        1
                    };
                    self.open_pick_folder(folder, request);
                    self.v.menu = Some(m);
                }
                PickAction::Add(item, track) => {
                    self.v.submenu = None;
                    ctx.set_focus(None);
                    if item.kind == LibraryKind::LikedSongs {
                        if !self.saved(&track.uri) {
                            self.change(ctx, Change::Like(track, true));
                        } else {
                            ctx.toast(Some(Icon::Info), "Already in Liked Songs");
                        }
                    } else {
                        self.change(ctx, Change::Add(item.uri, track));
                    }
                }
                PickAction::Create(track) => {
                    self.v.create_add_track = Some(track);
                    self.v.submenu = None;
                    self.popup(
                        ctx,
                        Edit {
                            uri: String::new(),
                            name: String::new(),
                            desc: String::new(),
                            folder: false,
                        },
                    );
                }
            }
        } else if let Some(d) = selected {
            self.v.submenu = None;
            ctx.set_focus(None);
            match d {
                Do::Change(c) => self.change(ctx, c),
                Do::Open(r) => self.go(r),
                Do::Copy(u) => copy(ctx, &u),
                Do::Share(u) => copy(ctx, &u),
                Do::OpenUrl(u) => ctx
                    .host_commands
                    .push(rust_glass::context::HostCommand::OpenUrl(u)),
                Do::Play(r) => self.play_route(ctx, r),
                Do::Pin(u, on) => self.change(ctx, Change::Pin(u, on)),
                Do::Next(menu) => self.popup(ctx, menu),
                Do::Edit(u) => {
                    if let Some(Page::List(p)) = self.pages.get(&Route::item(&u)).map(AsRef::as_ref)
                    {
                        self.popup(
                            ctx,
                            Edit {
                                uri: u,
                                name: p.title.clone(),
                                desc: p.description.clone(),
                                folder: false,
                            },
                        )
                    } else {
                        self.go(Route::item(&u));
                        self.v.edit_when_ready = Some(u)
                    }
                }
                Do::PlayTrack => {
                    if let Song(t, _) = m {
                        if self.track_blocked(&t) {
                            ctx.toast(Some(Icon::Warning), "This artist is blocked.");
                        } else {
                            self.single(&t)
                        }
                    }
                }
                Do::Download => {
                    if let Song(t, _) = m {
                        self.download(ctx, "Songs", std::slice::from_ref(&*t))
                    }
                }
                Do::Queue(next) => {
                    if let Song(t, _) = m {
                        if self.track_blocked(&t) {
                            ctx.toast(Some(Icon::Warning), "This artist is blocked.");
                        } else if next {
                            self.queue_track_active(&t, true);
                            ctx.toast(Some(Icon::Queue), "Playing next");
                        } else {
                            self.queue_track_active(&t, false);
                            ctx.toast(Some(Icon::Queue), "Added to queue");
                        }
                    }
                }
                Do::Sleep(choice) => match choice {
                    SleepChoice::Minutes(minutes) => self.set_sleep_minutes(ctx, minutes),
                    SleepChoice::EndOfTrack => self.set_sleep_end_of_track(ctx),
                    SleepChoice::Cancel => self.clear_sleep(Some(ctx)),
                },
                Do::Radio {
                    label,
                    context,
                    seed,
                } => {
                    let seed = if !seed.is_empty() {
                        seed
                    } else {
                        self.audio
                            .now_playing
                            .as_ref()
                            .filter(|t| {
                                t.uri == context
                                    || t.artists.iter().any(|a| a.uri == context)
                            })
                            .map(|t| t.uri.clone())
                            .unwrap_or_default()
                    };
                    self.jobs.radio(label, context, seed);
                    ctx.toast(Some(Icon::Music), "Starting radio…");
                }
                Do::BlockArtist {
                    uri,
                    name,
                    blocked,
                } => {
                    if blocked {
                        if !self.extra.blocked_artists.contains(&uri) {
                            self.extra.blocked_artists.push(uri);
                        }
                        ctx.toast(Some(Icon::Info), &format!("{name} won't be played"));
                    } else {
                        self.extra.blocked_artists.retain(|u| u != &uri);
                        ctx.toast(Some(Icon::Info), &format!("{name} can be played again"));
                    }
                    self.player
                        .set_blocked_artists(self.extra.blocked_artists.clone());
                    if blocked
                        && self
                            .audio
                            .now_playing
                            .as_ref()
                            .is_some_and(|t| self.track_blocked(t))
                    {
                        let has_next = self
                            .audio
                            .upcoming
                            .iter()
                            .any(|u| !self.track_blocked(&u.track));
                        if has_next {
                            self.skip(1);
                        } else if self.audio.is_playing() {
                            self.player.send(PlayerCommand::SetPaused(true));
                        }
                    }
                    self.save();
                }
                Do::Credits(track) => self.open_credits(ctx, *track),
            }
        } else if close {
            self.v.submenu = None;
            self.dismiss_menu(ctx, m, false);
        } else {
            self.v.menu = Some(m);
        }
    }

    fn draw_submenu(&self, ui: &mut Ui, menu_sub: &mut Submenu) -> Option<SubAction> {
        ui.spacing = 0.;
        match menu_sub {
            Submenu::Sleep => {
                for (label, choice) in [
                    ("5 minutes", SleepChoice::Minutes(5)),
                    ("10 minutes", SleepChoice::Minutes(10)),
                    ("15 minutes", SleepChoice::Minutes(15)),
                    ("30 minutes", SleepChoice::Minutes(30)),
                    ("45 minutes", SleepChoice::Minutes(45)),
                    ("1 hour", SleepChoice::Minutes(60)),
                    ("End of track", SleepChoice::EndOfTrack),
                ] {
                    let item = submenu_row(ui, label, None, false);
                    if item.clicked {
                        return Some(SubAction::Do(Do::Sleep(choice)));
                    }
                }
                if self.v.sleep.is_some() && submenu_divider(ui, "Turn off timer", false) {
                    return Some(SubAction::Do(Do::Sleep(SleepChoice::Cancel)));
                }
                None
            }
            Submenu::Artists(artists) => {
                if artists.is_empty() {
                    submenu_label_row(ui, "No artists listed");
                    return None;
                }
                for ar in artists.iter() {
                    let item = submenu_row(ui, &ar.name, Some(Icon::User), false);
                    if item.clicked {
                        return Some(SubAction::Do(Do::Open(Route::item(&ar.uri))));
                    }
                }
                None
            }
            Submenu::Pick(pick) => {
                let sr = row(ui, 42.);
                let hint = if pick.folder.is_some() {
                    "Search this folder"
                } else {
                    "Search playlists"
                };
                let r = ui.in_rect("pick-search", sr, |ui| {
                    ui.add(
                        TextEdit::new(&mut pick.query)
                            .search()
                            .hint(hint)
                            .width(sr.width()),
                    )
                });
                if pick.focus {
                    ui.ctx.set_focus(Some(r.id));
                    pick.focus = false;
                }
                if let Some(folder) = pick.folder.clone() {
                    let b = row(ui, 34.);
                    let (r, h) = hit(ui, "pick-back", b, "Back");
                    ui.painter().fill(b, 11., Color::white(0.06 * h));
                    ui.painter().icon(
                        vec2(b.left() + 14., b.center().y),
                        16.,
                        Icon::ChevronLeft,
                        MUTED.lerp(WHITE, h),
                    );
                    text(
                        ui,
                        sub(b, 32., 0., b.width() - 40., 34.),
                        &format!("Back to playlists  ·  {}", folder.name),
                        13.5,
                        Weight::Medium,
                        MUTED.lerp(WHITE, h),
                    );
                    if r.clicked() {
                        return Some(SubAction::Pick(PickAction::Back));
                    }
                }
                let track = pick.track.clone();
                let create = submenu_row(ui, "Create playlist", Some(Icon::Plus), false);
                if create.clicked {
                    return Some(SubAction::Pick(PickAction::Create(track)));
                }
                let line = row(ui, 10.);
                ui.painter().fill(
                    rect(line.left() + 8., line.center().y, line.width() - 16., 1.),
                    0.,
                    Color::white(0.10),
                );
                let list_h = ui.available_height().max(60.);
                if pick.loading {
                    ScrollArea::new().id("pick-list").height(list_h).show(ui, |ui| {
                        let a = row(ui, 76.);
                        spinner(ui, a.center(), 1.);
                    });
                    return None;
                }
                let items = self.pick_items(pick);
                if items.is_empty() {
                    ScrollArea::new().id("pick-list").height(list_h).show(ui, |ui| {
                        let a = row(ui, 54.);
                        center(
                            ui,
                            a,
                            if pick.query.trim().is_empty() {
                                "No playlists yet"
                            } else {
                                "No matching playlists"
                            },
                            13.5,
                            Weight::Regular,
                            MUTED,
                        );
                    });
                    return None;
                }
                let mut action = None;
                ScrollArea::new().id("pick-list").height(list_h).fade(6., 14.).show(ui, |ui| {
                    ui.spacing = 0.;
                    for (n, item) in items.iter().enumerate() {
                        if action.is_some() {
                            break;
                        }
                        let b = row(ui, ROW_H);
                        if !ui.clip.intersects(&b) {
                            continue;
                        }
                        let (r, h) = hit(ui, ("pick-item", n, &item.uri), b, &item.name);
                        ui.painter().fill(b, 11., Color::white(0.085 * h));
                        let is_folder = item.kind == LibraryKind::Folder;
                        let is_liked = item.kind == LibraryKind::LikedSongs;
                        let icon = if is_folder {
                            Icon::Folder
                        } else if is_liked {
                            Icon::Heart
                        } else {
                            Icon::Music
                        };
                        let ic = if is_liked {
                            PINK
                        } else {
                            MUTED.lerp(WHITE, h)
                        };
                        ui.painter().icon(
                            vec2(b.left() + 19., b.center().y),
                            17.,
                            icon,
                            ic,
                        );
                        let c = MUTED.lerp(WHITE, h);
                        text(
                            ui,
                            sub(b, 40., 0., b.width() - 72., ROW_H),
                            &item.name,
                            14.5,
                            Weight::Medium,
                            c,
                        );
                        if is_folder {
                            ui.painter().icon(
                                vec2(b.right() - 18., b.center().y),
                                15.,
                                Icon::ChevronRight,
                                MUTED,
                            );
                        }
                        if r.clicked() {
                            if is_folder {
                                action = Some(PickAction::OpenFolder(item.clone()));
                            } else {
                                action = Some(PickAction::Add(item.clone(), track.clone()));
                            }
                        }
                    }
                });
                action.map(SubAction::Pick)
            }
        }
    }
}

enum SubAction {
    Do(Do),
    Pick(PickAction),
}

struct SubRow {
    clicked: bool,
}
fn submenu_row(ui: &mut Ui, label: &str, icon: Option<Icon>, danger: bool) -> SubRow {
    let b = row(ui, ROW_H);
    if !ui.clip.intersects(&b) {
        return SubRow { clicked: false };
    }
    let (r, h) = hit(ui, ("submenu-row", label), b, label);
    let down = press(ui, &r);
    let item = b.shrink(down * 1.5);
    let color = if danger { PINK } else { MUTED.lerp(WHITE, h) };
    let mut p = ui.painter();
    p.fill(item, 12., Color::white(0.105 * h));
    p.stroke(item, 12., 1., Color::white(0.075 * h));
    if let Some(icon) = icon {
        p.icon(vec2(item.left() + 20., item.center().y), 18., icon, color);
    }
    drop(p);
    text(
        ui,
        sub(
            item,
            if icon.is_some() { 42. } else { 14. },
            0.,
            item.width() - if icon.is_some() { 48. } else { 20. },
            ROW_H,
        ),
        label,
        14.5,
        Weight::Medium,
        if danger { PINK } else { WHITE },
    );
    SubRow { clicked: r.clicked() }
}
fn submenu_label_row(ui: &mut Ui, label: &str) {
    let a = row(ui, 54.);
    center(ui, a, label, 13.5, Weight::Regular, MUTED);
}
fn submenu_divider(ui: &mut Ui, label: &str, danger: bool) -> bool {
    let sp = row(ui, DIVIDER_H);
    ui.painter().fill(
        rect(sp.left() + 10., sp.center().y, sp.width() - 20., 1.),
        0.,
        Color::white(0.09),
    );
    submenu_row(ui, label, None, danger).clicked
}

fn freeze_menu(ui: &mut Ui) {
    ui.enabled = false;
    // Cancel rust-glass's disabled tint; the panel already fades its contents.
    ui.opacity /= 0.4;
}

fn sign_out_dialog(
    ctx: &mut Context,
    opened: f64,
    t: f32,
    presence: f32,
    closing: bool,
    escape: bool,
) -> Option<bool> {
    let screen = ctx.screen;
    let area = Rect::from_center_size(screen.center(), vec2(506., 200.));
    let layer = ctx.layer(Id::new("sign-out-scrim"), Order::Modal);
    ctx.interact(Id::new("sign-out-block"), screen, screen, layer, Sense::Click);
    let dismiss = escape || ctx.pressed_outside(area);
    if !ctx.theme.reduce_motion && ctx.quality != Quality::Low && t > 0.01 {
        ctx.painter(layer, screen).blur(screen, 0., 8. * t);
    }
    ctx.painter(layer, screen)
        .fill(screen, 0., Color::black(0.42 * t));
    let offset = 1. - presence;
    let panel = area.scale_from_center(1. - 0.08 * offset, 1. - 0.12 * offset);
    Panel::new("sign-out", panel)
        .order(Order::Popup)
        .presence(presence)
        .corner(36.)
        .padding(28.)
        .show(ctx, |ui| {
            if closing || dismiss {
                freeze_menu(ui);
            }
            let a = ui.available();
            center(
                ui,
                sub(a, 0., 0., a.width(), 38.),
                "Sign out of Moodify?",
                30.,
                Weight::Bold,
                WHITE,
            );
            center(
                ui,
                sub(a, 0., 39., a.width(), 24.),
                "Playback will stop and you’ll be signed out on this device.",
                14.,
                Weight::Medium,
                MUTED,
            );
            let w = (a.width() - 12.) * 0.5;
            let cancel = rect(a.left(), a.bottom() - 54., w, 54.);
            let confirm = cancel.translate(vec2(w + 12., 0.));
            let rings = ui.ctx.theme.focus_ring;
            ui.ctx.theme.focus_ring = true;
            if ui.enabled && ui.ctx.time > opened && !ui.ctx.shows_focus(ui.make_id("sign-out")) {
                ui.ctx.set_focus(Some(ui.make_id("update-secondary")));
            }
            let cancelled = updater::update_secondary(ui, cancel, "Cancel");
            let (r, hover) = hit(ui, "sign-out", confirm, "Sign out");
            let body = confirm.shrink(press(ui, &r) * 1.5);
            let red = Color::hex(0xff485c);
            {
                let mut p = ui.painter();
                p.shadow(body, Corner::Capsule, 15., red.fade(0.2 + 0.12 * hover));
                p.gradient(
                    body,
                    Corner::Capsule,
                    Color::hex(0xf74458).lerp(Color::hex(0xff5869), hover),
                    Color::hex(0xcc1d3d).lerp(Color::hex(0xe82948), hover),
                    vec2(0.12, 1.),
                );
                p.stroke(body, Corner::Capsule, 1., Color::white(0.22));
            }
            center(ui, body, "Sign out", 17., Weight::Bold, Color::WHITE);
            ui.ctx.theme.focus_ring = rings;
            if dismiss || cancelled {
                Some(false)
            } else if r.clicked() {
                Some(true)
            } else {
                None
            }
        })
}

fn buttons(ui: &mut Ui, a: Rect, ok: &str, close: &mut bool) -> bool {
    let b = rect(a.right() - 114., a.bottom() - 39., 114., 39.);
    if pill(
        ui,
        "cancel",
        b.translate(vec2(-126., 0.)),
        "Cancel",
        None,
        false,
    ) {
        *close = true
    }
    pill(ui, "confirm", b, ok, None, true)
}
