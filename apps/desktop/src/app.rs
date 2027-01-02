//! The Rune interface: a top bar over one page at a time (Home, Library,
//! Search, Settings), a title's details in a sheet over the page,
//! the player over all of it, and toasts.
//!
//! One [`App`] holds everything. Views read it and build elements;
//! handlers change it, and the view runs again. Pages ask for navigation and
//! playback with an [`Action`], which is plain data, so a card or button
//! carries what it does instead of a closure.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use rune::{AppSpec, Cx, El, Env, Key, KeyEvent, Live, PointerButton, Runtime, Tx, Waker, el};

pub use crate::detail::{self, Detail, cast, ratings, sources};
pub use crate::pages::settings::{cache, computers, downloads};
pub use crate::pages::{home, library, search, settings};
pub use crate::player::{self, play};
pub use crate::shell::bg::Bg;
pub use crate::shell::images::Images;
pub use crate::shell::strip::Strips;
pub use crate::shell::toast::Toasts;
pub use crate::shell::{
    dev, format, grid, icons, images, poster, scroll, strip, theme, toast, topbar, widgets,
};
pub use rlex_core::addons::Meta;

use crate::awake::Awake;
use crate::instance::Instance;
use rlex_core::library::LibraryTitle;
use rlex_core::services::{
    CatalogService, LibraryService, P2pService, PreferencesService, SharingService, WatchService,
};
use rlex_core::store::Store;
use rlex_core::watch::{PlayItem, WatchEntry};

const WINDOW_SIZE: (f32, f32) = (1280.0, 800.0);

pub fn run(instance: Option<Instance>) {
    let store = Store::new(rlex_core::store::data_dir());
    // Scroll bars show whenever a page overflows, as a desktop app's do with a
    // mouse, rather than only while scrolling; `--scroll-bars` still chooses.
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--scroll-bars") {
        args.extend(["--scroll-bars".into(), "always".into()]);
    }
    let present = rlex_player::present::PresentTracker::default();
    let encoded_present = present.clone();
    let presented_present = present.clone();
    let app = on_profile(if rune::is_headless() {
        store.read_only()
    } else {
        store
    })
    .args(args)
    .compositor(rlex_player::picture::Screen::with_present(present))
    .on_frame_encoded(move |frame| encoded_present.record_encoded(frame))
    .on_frame_presented(move |frame| presented_present.record_presented(frame));
    #[cfg(windows)]
    let app = app.on_window(crate::native_window::opened);
    if let Some(instance) = &instance {
        let window = app.handle();
        if let Err(err) = instance.on_open(move |activation| window.activate(activation)) {
            log::warn!("{err:#}");
        }
    }
    app.run();
    rlex_player::finish();
}

/// Rlex as [`run`] opens it, launch work included, with no window: what the
/// end-to-end tests click, type into and read. It saves to `data_dir`.
pub fn without_window(data_dir: PathBuf) -> Runtime<App> {
    on_profile(Store::new(data_dir))
        .headless_runtime_with_on_ready(WINDOW_SIZE, Env::new(true, 1.0))
}

fn on_profile(store: Store) -> rune::App<App> {
    let spec = AppSpec {
        min_size: Some((960.0, 600.0)),
        scenes: dev::SCENES,
        setup: Some(|s: &mut App, waker: Waker| s.search.set_waker(waker)),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::without_init("Rlex", WINDOW_SIZE, view)
    };
    let app = rune::App::new(spec);
    let (handle, ready) = (app.handle(), app.handle());
    app.init(move || {
        let mut app = App::with(store, Bg::new(handle));
        // A headless render starts loading straight away and waits for it in
        // `poll`; a window waits for its first frame.
        if rune::is_headless() {
            app.start(false);
        }
        app
    })
    .on_window_geometry(App::window_geometry)
    .on_ready(move |_| ready.update(|s, _| s.start(true)))
    .on_close(|s, tx| s.close_player(tx))
}

const FULLSCREEN_TIMEOUT_SECS: f64 = 1.5;

/// The window's native full-screen state and any request still waiting for the OS.
#[derive(Default)]
pub struct FullScreen {
    /// The OS-confirmed state.
    pub on: bool,
    /// A state Rlex asked for, until the OS agrees or the request times out.
    pub want: Option<bool>,
    pub want_at: Option<f64>,
    /// Whether Rlex's player put the window here, or is about to, rather than
    /// the window manager.
    pub ours: bool,
}

impl FullScreen {
    pub fn effective(&self) -> bool {
        self.want.unwrap_or(self.on)
    }

    fn ask(&mut self, on: bool, clock: f64, tx: &mut Tx) {
        self.want = Some(on);
        self.want_at = Some(clock);
        tx.set_full_screen(on);
        tx.wake_after(Duration::from_secs_f64(FULLSCREEN_TIMEOUT_SECS));
    }

    /// The OS says whether the window is full screen. On the way in it can say
    /// "no" first, for a resize that was already under way.
    fn heard(&mut self, on: bool) {
        self.on = on;
        if !on && self.want != Some(true) {
            self.ours = false;
        }
        if self.want == Some(on) {
            self.answered();
        }
    }

    /// Stops waiting for an answer that's too long in coming.
    fn expire(&mut self, clock: f64, tx: &mut Tx) -> bool {
        if self.want.is_none() {
            return false;
        }
        let left = FULLSCREEN_TIMEOUT_SECS - (clock - self.want_at.unwrap_or(clock));
        if left > 0.0 {
            tx.wake_after(Duration::from_secs_f64(left));
            return false;
        }
        self.answered();
        self.ours &= self.on;
        true
    }

    fn answered(&mut self) {
        self.want = None;
        self.want_at = None;
    }
}

/// The pages the top bar switches between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Library,
    Search,
    Settings,
}

impl Page {
    /// The pages named in the bar; Search and Settings have their own
    /// controls.
    pub const NAV: [Page; 2] = [Page::Home, Page::Library];

    pub fn label(self) -> &'static str {
        match self {
            Page::Home => "Home",
            Page::Library => "My Library",
            Page::Search => "Search",
            Page::Settings => "Settings",
        }
    }

    /// The key of the page's scroll viewport.
    pub fn key(self) -> &'static str {
        match self {
            Page::Home => "page-home",
            Page::Library => "page-library",
            Page::Search => "page-search",
            Page::Settings => "page-settings",
        }
    }
}

pub struct Nav {
    pub page: Page,
    /// Where emptying the search box returns to.
    pub before_search: Page,
    /// Title details over the page, the last one showing.
    pub details: Vec<Detail>,
    /// Details set aside while Settings shows on their behalf ("Add a source
    /// to play"); Back brings them back.
    pub parked: Vec<Detail>,
    /// The page the parked details were over.
    pub parked_page: Page,
}

/// What a card or button does when pressed.
#[derive(Clone, Debug)]
pub enum Action {
    Go(Page),
    Back,
    Open(DetailTarget),
    /// A movie, or a series' next-up episode, with the best source there is.
    PlayTitle(DetailTarget),
    PlayVideo(PlayItem),
    /// What else someone is in, with the details set aside to come back to.
    SearchPerson(String),
    /// There's nothing to play from: Settings, to add a source, with the
    /// details set aside to come back to.
    AddSource,
}

/// What a details sheet is about: enough to draw its header before the
/// metadata arrives, and to know whether there is metadata to fetch at all.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailTarget {
    pub kind: String,
    pub id: String,
    pub name: String,
    pub poster: Option<String>,
}

impl DetailTarget {
    /// Titles that matched nothing online have no metadata to load.
    pub fn is_local(&self) -> bool {
        self.id.starts_with("local:")
    }

    pub fn from_meta(meta: &Meta) -> Self {
        Self {
            kind: meta.kind.clone(),
            id: meta.id.clone(),
            name: meta.name.clone(),
            poster: meta.poster.clone(),
        }
    }

    pub fn from_title(title: &LibraryTitle) -> Self {
        Self {
            kind: title.kind.clone(),
            id: title.meta_id.clone(),
            name: title.name.clone(),
            poster: title.poster.clone(),
        }
    }

    pub fn from_entry(entry: &WatchEntry) -> Self {
        Self {
            kind: entry.kind.clone(),
            id: entry.meta_id.clone(),
            name: entry.name.clone(),
            poster: entry.poster.clone(),
        }
    }
}

impl App {
    pub fn quick_play_enabled(&self, kind: &str) -> bool {
        match kind {
            "series" => self.prefs.settings().quick_play_shows,
            _ => self.prefs.settings().quick_play_movies,
        }
    }
}

/// A slow value a page is waiting on.
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    pub fn from_result(result: anyhow::Result<T>) -> Self {
        match result {
            Ok(value) => Self::Ready(value),
            Err(err) => Self::Failed(format!("{err:#}")),
        }
    }
}

pub struct App {
    pub prefs: PreferencesService,
    pub collection: LibraryService,
    pub history: WatchService,
    pub catalog: CatalogService,
    pub p2p: P2pService,
    pub sharing: SharingService,
    pub bg: Bg,
    pub images: Images,
    pub strips: Strips,
    pub nav: Nav,
    pub home: home::Home,
    pub search: search::Search,
    pub settings: settings::Form,
    pub computers: computers::Computers,
    pub downloads: downloads::Downloads,
    pub toasts: Toasts,
    /// The video whose player is starting.
    pub starting: Option<player::start::Start>,
    pub player: Option<player::Screen>,
    pub full: FullScreen,
    pub awake: Option<Awake>,
    pub sound: (f64, bool),
    /// How solid the top bar is: clear over the top of a page, solid once it
    /// scrolls. Pages set it as they scroll, without running the view.
    pub bar: Live<f32>,
    /// Each page's scrolling, by `Page as usize`, to come back to where
    /// it was left.
    scrolled: Rc<[Cell<f32>; 4]>,
    next_id: u64,
    pub(crate) started: bool,
}

impl App {
    pub(crate) fn with(store: Store, bg: Bg) -> Self {
        Self {
            prefs: PreferencesService::load(&store),
            collection: LibraryService::load(&store),
            history: WatchService::load(&store),
            catalog: CatalogService::load(&store),
            p2p: P2pService::new(&store),
            sharing: SharingService::load(&store),
            images: Images::new(bg.clone()),
            strips: Strips::new(bg.clone()),
            bg,
            nav: Nav {
                page: Page::Home,
                before_search: Page::Home,
                details: Vec::new(),
                parked: Vec::new(),
                parked_page: Page::Home,
            },
            home: home::Home::default(),
            search: search::Search::default(),
            settings: settings::Form::default(),
            computers: computers::Computers::default(),
            downloads: downloads::Downloads::default(),
            toasts: Toasts::default(),
            starting: None,
            player: None,
            full: FullScreen::default(),
            awake: None,
            sound: (100.0, false),
            bar: Live::new(0.0),
            scrolled: Rc::default(),
            next_id: 0,
            started: false,
        }
    }

    /// The slow work of launch: home rows, then (in a window) the library
    /// rescan, P2P transfers to resume and sharing.
    fn start(&mut self, in_window: bool) {
        if std::mem::replace(&mut self.started, true) {
            return;
        }
        log::debug!(
            "starting: home rows{}",
            if in_window {
                ", library and P2P transfers"
            } else {
                ""
            }
        );
        self.settings.load_keys(&self.prefs);
        self.sync_home();
        if in_window {
            self.start_cache();
            // P2P transfers left from last time resume downloading.
            if self.p2p.has_saved_transfers() {
                drop(self.start_engine());
            }
            if !self.prefs.settings().library_folders.is_empty() {
                self.rescan(false);
            }
            if self.sharing.config().on {
                self.start_sharing();
            }
        }
    }

    pub(crate) fn window_geometry(&mut self, geometry: rune::WindowGeometry, tx: &mut Tx) -> bool {
        self.fullscreen_geometry(geometry.full_screen, tx)
    }

    pub(crate) fn fullscreen_geometry(&mut self, on: bool, _: &mut Tx) -> bool {
        let before = (self.full.on, self.full.want, self.full.ours);
        #[cfg(windows)]
        if on && !self.full.on {
            crate::native_window::cover_taskbar();
        }
        self.full.heard(on);
        before != (self.full.on, self.full.want, self.full.ours)
    }

    pub(crate) fn tick_fullscreen(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.full.expire(clock, tx)
    }

    pub(crate) fn player_fullscreen(&mut self, on: bool, tx: &mut Tx) {
        self.full.ours |= on;
        self.full.ask(on, tx.clock(), tx);
    }

    pub(crate) fn leave_player_fullscreen(&mut self, tx: &mut Tx) {
        if self.full.ours {
            self.full.ask(false, tx.clock(), tx);
        }
    }

    /// A number no other sheet or toast has had, for keys and for routing
    /// late results.
    pub fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn act(&mut self, action: Action, tx: &mut Tx) {
        match action {
            Action::Go(page) => self.go(page, tx),
            Action::Back => self.back(tx),
            Action::Open(target) => self.open_detail(target),
            Action::PlayTitle(target) => self.play_title(target),
            Action::PlayVideo(item) => self.play_video(item, None, None),
            Action::SearchPerson(name) => self.search_person(&name, tx),
            Action::AddSource => {
                let details = std::mem::take(&mut self.nav.details);
                let page = self.nav.page;
                self.go(Page::Settings, tx);
                self.select_settings_tab(settings::SettingsTab::Sources, tx);
                self.nav.parked = details;
                self.nav.parked_page = page;
            }
        }
    }

    fn go(&mut self, page: Page, tx: &mut Tx) {
        // Choosing the page you're on scrolls it back to the top.
        if self.nav.page == page && self.nav.details.is_empty() {
            tx.scroll_to_with(page.key(), 0.0, 0.0, theme::motion::GLIDE);
        }
        if page != Page::Search && self.nav.page == Page::Search {
            self.nav.before_search = page;
        }
        self.show(page, tx);
        self.nav.details.clear();
        self.nav.parked.clear();
    }

    /// Shows `page` where it was left scrolled.
    pub fn show(&mut self, page: Page, tx: &mut Tx) {
        self.home.filters.close();
        self.settings.close_list();
        if self.nav.page != page {
            self.nav.page = page;
            tx.scroll_to_instant(page.key(), 0.0, self.scrolled[page as usize].get());
        }
    }

    pub(crate) fn restore_scroll(&self, tx: &mut Tx) {
        let page = self.nav.page;
        tx.scroll_to_instant(page.key(), 0.0, self.scrolled[page as usize].get());
        if let Some(detail) = self.nav.details.last() {
            tx.scroll_to_instant(detail.scroll_key(), 0.0, detail.scrolled.get());
        }
    }

    pub fn can_go_back(&self) -> bool {
        !self.nav.details.is_empty() || !self.nav.parked.is_empty()
    }

    fn back(&mut self, tx: &mut Tx) {
        if self.nav.details.pop().is_none() && !self.nav.parked.is_empty() {
            self.nav.details = std::mem::take(&mut self.nav.parked);
            self.show(self.nav.parked_page, tx);
            self.restore_scroll(tx);
        }
    }
}

/// A handler that does `action`.
pub fn on(action: Action) -> impl Fn(&mut App, &mut Tx) + 'static {
    move |s: &mut App, tx: &mut Tx| s.act(action.clone(), tx)
}

/// A page's scroll viewport over `content`. Scrolling it makes the top bar
/// solid, and where it's left is where it comes back to.
pub fn scroller(s: &App, page: Page, content: El) -> El {
    let (bar, scrolled) = (s.bar.clone(), s.scrolled.clone());
    scroll::scroll_area(page.key(), topbar::BAR_H, content, move |at| {
        bar.set((at.offset[1] / 96.0).clamp(0.0, 1.0));
        scrolled[page as usize].set(at.offset[1]);
    })
}

pub(crate) fn view(s: &App, cx: &mut Cx<App>) -> El {
    if let Some(screen) = &s.player {
        return el()
            .key("app")
            .w_full()
            .h_full()
            .role("application")
            .child(player::view(screen, s.full.effective(), cx))
            .children(computers::ask_dialog(s))
            .child(toast::stack(s));
    }
    // What floats over the page and the top bar.
    let mut layer = Vec::new();
    let page = match s.nav.page {
        Page::Home => home::page(s, cx),
        Page::Library => library::page(s, cx),
        Page::Search => search::page(s, cx),
        Page::Settings => settings::page(s, cx, &mut layer),
    };
    let mut root = el()
        .key("app")
        .w_full()
        .h_full()
        .fill(theme::t().bg)
        .role("application")
        // The mouse's back button goes back anywhere in the window.
        .pointer_buttons([PointerButton::Back])
        .on_press(|s: &mut App, tx: &mut Tx| {
            if tx.button() == PointerButton::Back {
                s.act(Action::Back, tx);
            }
        })
        .child(page)
        .child(topbar::bar(s, cx, &mut layer))
        .children(layer);
    let sheet = s.nav.details.last();
    if let Some(detail) = sheet {
        root = root.child(detail::sheet(s, detail, cx));
    }
    if let Some(dialog) = downloads::confirm_dialog(s) {
        root = root.child(dialog);
    }
    let in_sheet = sheet.is_some_and(Detail::holds_toasts);
    root.children(computers::ask_dialog(s))
        .children((!in_sheet).then(|| toast::stack(s)))
}

pub(crate) fn poll(s: &mut App, clock: f64, tx: &mut Tx) -> bool {
    if rune::is_headless() {
        s.bg.settle(Duration::from_secs(8));
        s.search.settle(Duration::from_secs(8));
        s.settle_player(Duration::from_secs(8));
    }
    let mut changed = s.strips.take_dirty();
    changed |= s.search.land();
    changed |= s.toasts.tick(clock, tx);
    changed |= s.refresh_downloads(clock, tx);
    changed |= s.tick_fullscreen(clock, tx);
    s.poll_cache(clock, tx);
    s.refresh_computers(clock, tx);
    s.look_for_computers(clock, tx);
    changed |= s.tick_player(clock, tx);
    s.images.trim();
    changed
}

pub(crate) fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.player.is_some() {
        return player::on_key(s, ev, tx);
    }
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    match &ev.key {
        Key::Escape if s.can_go_back() => {
            s.act(Action::Back, tx);
            true
        }
        Key::Command('f' | 'k') => {
            s.home.filters.close();
            s.search.focus();
            true
        }
        Key::Command('1') => go(s, Page::Home, tx),
        Key::Command('2') => go(s, Page::Library, tx),
        Key::Command('3') => {
            s.go(Page::Settings, tx);
            s.select_settings_tab(settings::SettingsTab::Downloads, tx);
            true
        }
        Key::Command(',') => go(s, Page::Settings, tx),
        // A focused field takes what's typed before this sees it, so a key
        // here was typed over the page (or a button): it starts a search.
        Key::Text(typed) if plain && typed == "/" => {
            s.home.filters.close();
            s.search.focus();
            true
        }
        Key::Text(typed) if plain && typed.chars().count() == 1 && !typed.trim().is_empty() => {
            s.search.type_first(typed);
            s.search_changed(tx);
            true
        }
        _ => false,
    }
}

fn go(s: &mut App, page: Page, tx: &mut Tx) -> bool {
    s.act(Action::Go(page), tx);
    true
}
