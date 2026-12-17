//! The controller: connects the UI to the API client, the downloader, the
//! audio engine and the plugins.

use crate::plugins::{self, discord::Discord, lyrics, scrobble, sponsorblock};
use crate::queue::{PlayQueue, Repeat};
use crate::settings::{Paths, Settings, PLUGINS};
use crate::sync::Mutex;
use crate::thumbs::{self, Pixels, Thumbs};
use crate::update;
use crate::views::{self, model, CARD_PX, LARGE_PX, ROW_PX};
use crate::{account, login, Actions, AppWindow, Card, Choice, LyricLine, PluginRow, Shelf, Store, Theme, TrackRow};
use serde::{Deserialize, Serialize};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, Weak};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use ytm_audio::{Event, Player, PlayerState, Source, TrackRequest};
use ytm_core::{BrowseLink, Client, Cookies, Item, SearchFilter, Section, Track};
use ytm_stream::{Cache, Streams};

#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Home,
    Explore,
    Search { query: String, filter: String },
    Album(String),
    Playlist(String),
    Artist(String),
    Shelf { id: String, params: Option<String>, title: String },
    Library(String),
    Settings,
    NowPlaying,
}

impl Route {
    fn page(&self) -> &'static str {
        match self {
            Route::Home => "home",
            Route::Explore => "explore",
            Route::Search { .. } => "search",
            Route::Album(_) | Route::Playlist(_) => "collection",
            Route::Artist(_) => "artist",
            Route::Shelf { .. } => "shelf",
            Route::Library(_) => "library",
            Route::Settings => "settings",
            Route::NowPlaying => "now-playing",
        }
    }
}

/// Songs shown on a page, so a click can play them.
#[derive(Clone, Default)]
struct List {
    tracks: Vec<Track>,
    playlist_id: Option<String>,
    source: String,
}

struct Nav {
    route: Route,
    back: Vec<Route>,
    forward: Vec<Route>,
    generation: u64,
    home: Option<(Instant, String, Vec<Section>)>,
    search_continuation: Option<String>,
    search_items: Vec<Item>,
    collection_continuation: Option<String>,
}

#[derive(Default)]
struct Now {
    uid: Option<u64>,
    track: Option<Track>,
    generation: u64,
    preloaded: Option<u64>,
    playing: bool,
    position: f64,
    duration: f64,
    lyrics: Vec<lyrics::Line>,
    lyrics_line: Option<usize>,
    segments: Vec<(f64, f64)>,
    scrobble: Option<(scrobble::Song, bool)>,
    errors: u32,
    cover_url: String,
    sleep_until: Option<Instant>,
    sleep_end_of_song: bool,
    last_saved: Option<Instant>,
}

#[derive(Serialize, Deserialize, Default)]
struct Session {
    tracks: Vec<Track>,
    index: usize,
    position: f64,
    source: String,
    playlist_id: Option<String>,
}

thread_local! {
    static MEDIA: std::cell::RefCell<Option<plugins::media::Media>> = const { std::cell::RefCell::new(None) };
}

pub struct App {
    pub ui: Weak<AppWindow>,
    pub rt: tokio::runtime::Handle,
    http: reqwest::Client,
    client: RwLock<Arc<Client>>,
    streams: Arc<Streams>,
    player: Player,
    thumbs: Arc<Thumbs>,
    pub paths: Paths,
    settings: Mutex<Settings>,
    nav: Mutex<Nav>,
    lists: Mutex<HashMap<String, List>>,
    queue: Mutex<PlayQueue>,
    now: Mutex<Now>,
    discord: Mutex<Option<Discord>>,
    api: Mutex<Option<tokio::task::JoinHandle<()>>>,
    cookies: Mutex<Option<String>>,
    liked: Mutex<HashSet<String>>,
}

fn color(hex: u32) -> Color {
    Color::from_argb_encoded(if hex > 0xFFFFFF { hex } else { 0xFF00_0000 | hex })
}

fn filter_from(name: &str) -> Option<SearchFilter> {
    Some(match name {
        "songs" => SearchFilter::Songs,
        "videos" => SearchFilter::Videos,
        "albums" => SearchFilter::Albums,
        "artists" => SearchFilter::Artists,
        "playlists" => SearchFilter::CommunityPlaylists,
        _ => return None,
    })
}

fn random_index(len: usize) -> usize {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    (nanos as usize).wrapping_mul(2_654_435_761) % len.max(1)
}

const DEFAULT_DEVICE: &str = "System default";

/// A download in progress, played while it arrives.
#[derive(Debug)]
struct Download(Arc<ytm_stream::Buffer>);

impl ytm_audio::StreamSource for Download {
    fn reader(&self) -> Box<dyn ytm_audio::ReadSeek> {
        Box::new(self.0.reader())
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.0.len())
    }

    fn is_complete(&self) -> bool {
        self.0.is_complete()
    }

    fn has(&self, from: u64, len: u64) -> bool {
        self.0.has(from, len)
    }
}

fn safe_file_name(name: &str) -> String {
    let cleaned: String = name.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) || c.is_control() { '_' } else { c }).collect();
    cleaned.trim().trim_end_matches('.').chars().take(150).collect()
}

impl App {
    pub fn new(ui: &AppWindow, rt: tokio::runtime::Handle) -> Arc<Self> {
        let paths = Paths::new();
        let settings = Settings::load(&paths.settings);
        let http = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36")
            .timeout(Duration::from_secs(20))
            .build()
            .expect("http client");
        let cookies = account::load(&paths.cookies).filter(|c| Cookies::parse(c).is_ok());
        let client = Self::build_client(&settings, cookies.as_deref());
        let streams = Streams::new(&paths.tools, Cache::new(&paths.cache, settings.cache_mb * 1024 * 1024)).expect("stream downloader");
        let (player, events) = Player::start(settings.audio());
        player.set_volume(if settings.muted { 0.0 } else { settings.volume });
        if !settings.output_device.is_empty() {
            player.set_device(Some(settings.output_device.clone()));
        }
        let mut queue = PlayQueue::new();
        queue.shuffle = settings.shuffle;
        queue.repeat = Repeat::from_u8(settings.repeat);
        queue.reseed(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7));
        let app = Arc::new(Self {
            ui: ui.as_weak(),
            rt,
            thumbs: Arc::new(Thumbs::new(http.clone())),
            http,
            client: RwLock::new(Arc::new(client)),
            streams: Arc::new(streams),
            player,
            paths,
            settings: Mutex::new(settings),
            nav: Mutex::new(Nav {
                route: Route::Home,
                back: Vec::new(),
                forward: Vec::new(),
                generation: 0,
                home: None,
                search_continuation: None,
                search_items: Vec::new(),
                collection_continuation: None,
            }),
            lists: Mutex::new(HashMap::new()),
            queue: Mutex::new(queue),
            now: Mutex::new(Now::default()),
            discord: Mutex::new(None),
            api: Mutex::new(None),
            cookies: Mutex::new(cookies),
            liked: Mutex::new(HashSet::new()),
        });
        let cookies = app.cookies.lock().unwrap().clone();
        if let Some(c) = cookies.as_deref() {
            app.write_cookie_file(c);
        }
        let weak = Arc::downgrade(&app);
        std::thread::Builder::new()
            .name("player-events".into())
            .spawn(move || {
                for event in events {
                    let Some(app) = weak.upgrade() else { break };
                    app.on_player_event(event);
                }
            })
            .expect("spawn event thread");
        app
    }

    fn build_client(settings: &Settings, cookies: Option<&str>) -> Client {
        let mut builder = Client::builder().language(&settings.language).region(&settings.region);
        if let Some(c) = cookies.and_then(|c| Cookies::parse(c).ok()) {
            builder = builder.cookies(c);
        }
        builder.build().expect("API client")
    }

    fn client(&self) -> Arc<Client> {
        self.client.read().unwrap().clone()
    }

    fn ui(&self, f: impl FnOnce(&AppWindow) + Send + 'static) {
        let _ = self.ui.upgrade_in_event_loop(move |ui| f(&ui));
    }

    fn toast(self: &Arc<Self>, text: impl Into<String>) {
        let text: SharedString = text.into().into();
        let shown = text.clone();
        self.ui(move |ui| ui.global::<Store>().set_toast(shown));
        let app = self.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            app.ui(move |ui| {
                if ui.global::<Store>().get_toast() == text {
                    ui.global::<Store>().set_toast("".into());
                }
            });
        });
    }

    fn save_settings(&self) {
        self.settings.lock().unwrap().save(&self.paths.settings);
    }

    fn write_cookie_file(&self, header: &str) {
        let path = self.paths.data.join("cookies.txt");
        let _ = std::fs::create_dir_all(&self.paths.data);
        if std::fs::write(&path, account::netscape(header)).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            self.streams.set_cookies_file(Some(path));
        }
    }

    /* ---------- start-up ---------- */

    pub fn start(self: &Arc<Self>, ui: &AppWindow) {
        self.bind(ui);
        self.init_settings_ui(ui);
        self.apply_theme(ui, None);
        let store = ui.global::<Store>();
        store.set_version(match update::build() {
            Some(build) => format!("{} · build {build}", env!("CARGO_PKG_VERSION")).into(),
            None => env!("CARGO_PKG_VERSION").into(),
        });
        store.set_signed_in(self.cookies.lock().unwrap().is_some());
        self.navigate(Route::Home, false);
        self.refresh_account();
        self.start_plugins();
        self.restore_session();
        self.start_ticker();
        self.start_updates();
    }

    /* ---------- updates ---------- */

    fn start_updates(self: &Arc<Self>) {
        let available = update::build().is_some();
        self.ui(move |ui| {
            let store = ui.global::<Store>();
            store.set_updates_available(available);
            store.set_update_status(
                if available {
                    "New builds are downloaded in the background and used from the next start."
                } else {
                    "This copy was built locally, so it does not update itself."
                }
                .into(),
            );
        });
        if !available {
            return;
        }
        let app = self.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            loop {
                if app.settings.lock().unwrap().auto_update {
                    app.check_updates(false).await;
                }
                tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
            }
        });
    }

    async fn check_updates(self: &Arc<Self>, manual: bool) {
        if manual {
            self.ui(|ui| {
                let store = ui.global::<Store>();
                store.set_update_checking(true);
                store.set_update_status("Checking for updates…".into());
            });
        }
        let Some(result) = update::check(&self.http).await else { return };
        let status = match &result {
            Ok(update::Outcome::UpToDate(build)) => format!("Up to date (build {build})."),
            Ok(update::Outcome::Installed(build)) => {
                crate::log!("installed build {build}");
                format!("Build {build} is ready. Restart the app to use it.")
            }
            Err(e) => {
                crate::log!("update check failed: {e}");
                format!("Could not update: {e}")
            }
        };
        let ready = matches!(result, Ok(update::Outcome::Installed(_)));
        if ready {
            self.toast("An update is ready · restart to use it");
        }
        // Quiet background checks leave the line alone when nothing happened.
        let show = manual || result.is_err() || ready;
        self.ui(move |ui| {
            let store = ui.global::<Store>();
            store.set_update_checking(false);
            if ready {
                store.set_update_ready(true);
            }
            if show {
                store.set_update_status(status.into());
            }
        });
    }

    fn start_ticker(self: &Arc<Self>) {
        let app = self.clone();
        self.rt.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let clock = if app.settings.lock().unwrap().plugin("clock") {
                    chrono::Local::now().format("%H:%M").to_string()
                } else {
                    String::new()
                };
                let sleep_label = {
                    let mut now = app.now.lock().unwrap();
                    match now.sleep_until {
                        Some(t) if Instant::now() >= t => {
                            now.sleep_until = None;
                            drop(now);
                            app.player.pause();
                            app.ui(|ui| ui.global::<Store>().set_sleep_minutes(0));
                            String::new()
                        }
                        Some(t) => {
                            let left = t.saturating_duration_since(Instant::now()).as_secs();
                            format!("Pausing in {}:{:02}", left / 60, left % 60)
                        }
                        None if now.sleep_end_of_song => "Pausing at the end of this song.".into(),
                        None => String::new(),
                    }
                };
                app.ui(move |ui| {
                    let store = ui.global::<Store>();
                    if store.get_clock() != clock.as_str() {
                        store.set_clock(clock.into());
                    }
                    store.set_sleep_label(sleep_label.into());
                });
            }
        });
    }

    /* ---------- UI callbacks ---------- */

    fn bind(self: &Arc<Self>, ui: &AppWindow) {
        let actions = ui.global::<Actions>();
        macro_rules! on {
            ($method:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                let $app = self.clone();
                actions.$method(move |$($arg),*| $body);
            }};
        }
        on!(on_go, |app, page| {
            let route = match page.as_str() {
                "explore" => Route::Explore,
                "library" => {
                    Route::Library(app.ui.upgrade().map(|u| u.global::<Store>().get_library_tab().to_string()).unwrap_or_default())
                }
                "settings" => Route::Settings,
                "now-playing" => Route::NowPlaying,
                _ => Route::Home,
            };
            app.navigate(route, true)
        });
        on!(on_back, |app| app.go_back());
        on!(on_forward, |app| app.go_forward());
        on!(on_retry, |app| {
            let route = app.nav.lock().unwrap().route.clone();
            if route == Route::Home {
                app.nav.lock().unwrap().home = None;
            }
            app.navigate(route, false)
        });
        on!(on_open_card, |app, card| app.open_card(&card));
        on!(on_play_card, |app, card| app.play_card(&card));
        on!(on_open_album, |app, id| app.navigate(Route::Album(id.to_string()), true));
        on!(on_open_artist, |app, id| app.navigate(Route::Artist(id.to_string()), true));
        on!(on_open_more, |app, id, params, title| {
            let params = (!params.is_empty()).then(|| params.to_string());
            app.navigate(Route::Shelf { id: id.to_string(), params, title: title.to_string() }, true)
        });
        on!(on_open_now_playing, |app| app.navigate(Route::NowPlaying, true));
        on!(on_search, |app, query| {
            let query = query.trim().to_string();
            if !query.is_empty() {
                let filter = app.ui.upgrade().map(|u| u.global::<Store>().get_search_filter().to_string()).unwrap_or_default();
                app.navigate(Route::Search { query, filter }, true)
            }
        });
        on!(on_search_edited, |app, text| app.suggest(text.to_string()));
        on!(on_search_filter, |app, filter| {
            if let Some(ui) = app.ui.upgrade() {
                ui.global::<Store>().set_search_filter(filter.clone());
                let query = ui.global::<Store>().get_query().to_string();
                if !query.trim().is_empty() {
                    app.navigate(Route::Search { query, filter: filter.to_string() }, false);
                }
            }
        });
        on!(on_search_more, |app| app.search_more());
        on!(on_play_track, |app, context, index| app.play_from_list(&context, index as usize));
        on!(on_play_next, |app, context, index| app.enqueue(&context, index as usize, true));
        on!(on_add_to_queue, |app, context, index| app.enqueue(&context, index as usize, false));
        on!(on_start_radio, |app, context, index| app.radio_from_list(&context, index as usize));
        on!(on_download_track, |app, context, index| app.download_from_list(&context, index as usize));
        on!(on_play_all, |app, shuffle| app.play_all(shuffle));
        on!(on_load_more, |app| app.collection_more());
        on!(on_toggle_play, |app| app.toggle_play());
        on!(on_next, |app| app.next(true));
        on!(on_previous, |app| app.previous());
        on!(on_seek, |app, seconds| app.seek(seconds as f64));
        on!(on_set_volume, |app, volume| app.set_volume(volume));
        on!(on_toggle_mute, |app| app.toggle_mute());
        on!(on_toggle_shuffle, |app| app.toggle_shuffle());
        on!(on_cycle_repeat, |app| app.cycle_repeat());
        on!(on_rate, |app, rating| app.rate(rating));
        on!(on_queue_play, |app, index| app.play_index(index as usize, 0.0, false));
        on!(on_queue_remove, |app, index| app.queue_remove(index as usize));
        on!(on_queue_clear, |app| {
            app.queue.lock().unwrap().clear_upcoming();
            app.refresh_queue_ui();
            app.refresh_preload();
        });
        on!(on_lyrics_seek, |app, line| {
            let time = app.now.lock().unwrap().lyrics.get(line as usize).map(|l| l.time as f64);
            if let Some(t) = time {
                app.seek(t);
            }
        });
        on!(on_sign_in, |app| app.sign_in());
        on!(on_sign_out, |app| app.sign_out());
        on!(on_paste_cookies, |app, text| app.use_cookies(text.trim().to_string()));
        on!(on_library_tab, |app, tab| {
            if let Some(ui) = app.ui.upgrade() {
                ui.global::<Store>().set_library_tab(tab.clone());
            }
            app.navigate(Route::Library(tab.to_string()), false)
        });
        on!(on_set_theme, |app, theme| {
            app.settings.lock().unwrap().theme = theme.to_string();
            app.save_settings();
            if let Some(ui) = app.ui.upgrade() {
                ui.global::<Store>().set_theme(theme);
                app.apply_theme(&ui, None);
                app.refresh_accent();
            }
        });
        on!(on_set_layout, |app, layout| {
            app.settings.lock().unwrap().layout = layout.to_string();
            app.save_settings();
            if let Some(ui) = app.ui.upgrade() {
                ui.global::<Store>().set_layout(layout);
                app.apply_theme(&ui, None);
                app.refresh_accent();
            }
        });
        on!(on_set_album_color, |app, on| {
            app.settings.lock().unwrap().album_color = on;
            app.save_settings();
            if let Some(ui) = app.ui.upgrade() {
                ui.global::<Store>().set_album_color(on);
                app.apply_theme(&ui, None);
            }
            app.refresh_accent();
        });
        on!(on_set_crossfade, |app, v| app.update_audio(|s| s.crossfade = v.clamp(0.0, 12.0)));
        on!(on_set_output_device, |app, name| {
            let name = if name == DEFAULT_DEVICE { String::new() } else { name.to_string() };
            app.player.set_device(if name.is_empty() { None } else { Some(name.clone()) });
            app.settings.lock().unwrap().output_device = name;
            app.save_settings();
            app.refresh_devices();
        });
        on!(on_refresh_devices, |app| app.refresh_devices());
        on!(on_set_normalize, |app, v| app.update_audio(|s| s.normalize = v));
        on!(on_set_mono, |app, v| app.update_audio(|s| s.mono = v));
        on!(on_set_eq_enabled, |app, v| app.update_audio(|s| s.eq_enabled = v));
        on!(on_set_eq_band, |app, band, gain| app.update_audio(|s| {
            if let Some(g) = s.eq_gains.get_mut(band as usize) {
                *g = gain.clamp(-12.0, 12.0);
            }
            s.eq_preset = "Custom".into();
            s.eq_enabled = true;
        }));
        on!(on_set_eq_preset, |app, name| {
            if let Some((_, gains)) = ytm_audio::eq::PRESETS.iter().find(|(n, _)| *n == name.as_str()) {
                let gains = *gains;
                app.update_audio(|s| {
                    s.eq_gains = gains;
                    s.eq_preset = name.to_string();
                    s.eq_enabled = true;
                });
            }
        });
        on!(on_set_plugin, |app, id, on| app.set_plugin(&id, on));
        on!(on_set_language, |app, language, region| {
            {
                let mut s = app.settings.lock().unwrap();
                s.language = language.to_string();
                s.region = region.to_string();
            }
            app.save_settings();
            app.rebuild_client();
            app.init_settings_values();
        });
        on!(on_set_listenbrainz, |app, token| {
            app.settings.lock().unwrap().listenbrainz_token = token.trim().to_string();
            app.save_settings();
        });
        on!(on_set_sleep, |app, minutes| app.set_sleep(minutes));
        on!(on_clear_cache, |app| {
            app.streams.cache().clear();
            app.init_settings_values();
            app.toast("Song cache cleared");
        });
        on!(on_check_updates, |app| {
            let inner = app.clone();
            app.rt.spawn(async move { inner.check_updates(true).await });
        });
        on!(on_restart_to_update, |app| {
            crate::log!("restarting into the new build");
            update::request_restart();
            app.ui(|ui| ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested));
        });
        on!(on_set_auto_update, |app, v| {
            app.settings.lock().unwrap().auto_update = v;
            app.save_settings();
            if v {
                let inner = app.clone();
                app.rt.spawn(async move { inner.check_updates(false).await });
            }
        });
        on!(on_open_folder, |app, which| {
            let path = if which.as_str() == "cache" { app.paths.cache.clone() } else { app.paths.data.clone() };
            let _ = std::fs::create_dir_all(&path);
            let _ = open::that_detached(path);
        });
        let app = self.clone();
        ui.on_key_pressed(move |text, ctrl| app.key(&text, ctrl));
    }

    fn key(self: &Arc<Self>, text: &str, ctrl: bool) -> bool {
        use slint::platform::Key;
        let is = |k: Key| text == SharedString::from(k).as_str();
        let position = self.now.lock().unwrap().position;
        if text == " " {
            self.toggle_play();
        } else if is(Key::LeftArrow) && ctrl {
            self.previous();
        } else if is(Key::RightArrow) && ctrl {
            self.next(true);
        } else if is(Key::LeftArrow) {
            self.seek((position - 10.0).max(0.0));
        } else if is(Key::RightArrow) {
            self.seek(position + 10.0);
        } else if is(Key::UpArrow) {
            let v = self.settings.lock().unwrap().volume;
            self.set_volume((v + 0.05).min(1.0));
        } else if is(Key::DownArrow) {
            let v = self.settings.lock().unwrap().volume;
            self.set_volume((v - 0.05).max(0.0));
        } else if is(Key::Escape) {
            self.go_back();
        } else if ctrl && (text == "f" || text == "k") {
            if let Some(ui) = self.ui.upgrade() {
                ui.invoke_focus_search();
            }
        } else if ctrl && text == "l" {
            let liked = self.ui.upgrade().map(|u| u.global::<Store>().get_rating() == 1).unwrap_or(false);
            self.rate(if liked { 0 } else { 1 });
        } else if text == "m" {
            self.toggle_mute();
        } else if text == "s" {
            self.toggle_shuffle();
        } else if text == "r" {
            self.cycle_repeat();
        } else {
            return false;
        }
        true
    }

    /* ---------- navigation ---------- */

    pub fn navigate(self: &Arc<Self>, route: Route, push: bool) {
        let generation = {
            let mut nav = self.nav.lock().unwrap();
            if push && nav.route != route {
                let old = nav.route.clone();
                nav.back.push(old);
                if nav.back.len() > 50 {
                    nav.back.remove(0);
                }
                nav.forward.clear();
            }
            nav.route = route.clone();
            nav.generation += 1;
            nav.generation
        };
        let (can_back, can_forward) = {
            let nav = self.nav.lock().unwrap();
            (!nav.back.is_empty(), !nav.forward.is_empty())
        };
        let page = route.page();
        let loading = !matches!(route, Route::Settings | Route::NowPlaying);
        let search_query = if let Route::Search { query, filter } = &route { Some((query.clone(), filter.clone())) } else { None };
        self.ui(move |ui| {
            let store = ui.global::<Store>();
            store.set_page(page.into());
            store.set_can_back(can_back);
            store.set_can_forward(can_forward);
            store.set_loading(loading);
            store.set_error("".into());
            store.set_suggestions(model(vec![]));
            if let Some((query, filter)) = search_query {
                store.set_query(query.into());
                store.set_search_filter(if filter.is_empty() { "all".into() } else { filter.into() });
            }
        });
        let app = self.clone();
        self.rt.spawn(async move {
            let result = app.load_route(&route, generation).await;
            if app.nav.lock().unwrap().generation != generation {
                return;
            }
            let error = match result {
                Ok(()) => String::new(),
                Err(e) => e,
            };
            app.ui(move |ui| {
                let store = ui.global::<Store>();
                store.set_loading(false);
                store.set_error(error.into());
            });
        });
    }

    fn go_back(self: &Arc<Self>) {
        let route = {
            let mut nav = self.nav.lock().unwrap();
            let Some(route) = nav.back.pop() else { return };
            let current = nav.route.clone();
            nav.forward.push(current);
            route
        };
        self.navigate(route, false);
    }

    fn go_forward(self: &Arc<Self>) {
        let route = {
            let mut nav = self.nav.lock().unwrap();
            let Some(route) = nav.forward.pop() else { return };
            let current = nav.route.clone();
            nav.back.push(current);
            route
        };
        self.navigate(route, false);
    }

    fn current(&self, generation: u64) -> bool {
        self.nav.lock().unwrap().generation == generation
    }

    fn playing_id(&self) -> String {
        self.now.lock().unwrap().track.as_ref().map(|t| t.video_id.clone()).unwrap_or_default()
    }

    fn set_list(&self, name: &str, list: List) {
        self.lists.lock().unwrap().insert(name.to_owned(), list);
    }

    /// Stores the playable songs of shelves under `prefix:<n>` and shows them.
    fn shelves_to_ui(self: &Arc<Self>, sections: Vec<Section>, prefix: &'static str, apply: fn(&AppWindow, ModelRc<Shelf>)) {
        let app = self.clone();
        let playing = self.playing_id();
        self.ui(move |ui| {
            let mut shelves = Vec::new();
            for (i, section) in sections.iter().enumerate() {
                let (shelf, rows) = views::shelf(&app.thumbs, section, &playing);
                app.set_list(&format!("{prefix}:{i}"), List { tracks: rows, playlist_id: None, source: section.title.clone() });
                shelves.push(shelf);
            }
            let urls = views::shelf_urls(&shelves);
            apply(ui, model(shelves));
            app.load_thumbs(urls);
        });
    }

    async fn load_route(self: &Arc<Self>, route: &Route, generation: u64) -> Result<(), String> {
        let client = self.client();
        match route {
            Route::Home => {
                let lang = self.settings.lock().unwrap().language.clone();
                let cached = self
                    .nav
                    .lock()
                    .unwrap()
                    .home
                    .as_ref()
                    .and_then(|(t, l, s)| (t.elapsed() < Duration::from_secs(15 * 60) && *l == lang).then(|| s.clone()));
                let sections = match cached {
                    Some(s) => s,
                    None => {
                        let mut page = client.home().await.map_err(|e| e.to_string())?;
                        // The first page is short; fetch one more batch of shelves.
                        if let Some(token) = page.continuation.take() {
                            if let Ok(more) = client.home_more(&token).await {
                                page.sections.extend(more.sections);
                            }
                        }
                        self.nav.lock().unwrap().home = Some((Instant::now(), lang, page.sections.clone()));
                        page.sections
                    }
                };
                if !self.current(generation) {
                    return Ok(());
                }
                self.ui(|ui| ui.global::<Store>().set_moods(model(vec![])));
                self.shelves_to_ui(sections, "home", |ui, m| ui.global::<Store>().set_home(m));
            }
            Route::Explore => {
                let explore =
                    client.sections(&BrowseLink { browse_id: "FEmusic_explore".into(), params: None }).await.map_err(|e| e.to_string())?;
                let moods = client
                    .sections(&BrowseLink { browse_id: "FEmusic_moods_and_genres".into(), params: None })
                    .await
                    .map(|p| p.sections)
                    .unwrap_or_default();
                if !self.current(generation) {
                    return Ok(());
                }
                let chips: Vec<(String, String)> = moods
                    .iter()
                    .flat_map(|s| s.items.iter())
                    .filter_map(|i| match i {
                        Item::Other(o) => Some((o.id.clone() + "|" + o.params.as_deref().unwrap_or(""), o.title.clone())),
                        _ => None,
                    })
                    .take(14)
                    .collect();
                self.ui(move |ui| {
                    ui.global::<Store>()
                        .set_moods(model(chips.into_iter().map(|(id, label)| Choice { id: id.into(), label: label.into() }).collect()))
                });
                self.shelves_to_ui(explore.sections, "home", |ui, m| ui.global::<Store>().set_home(m));
            }
            Route::Search { query, filter } => {
                let results = client.search(query, filter_from(filter)).await.map_err(|e| e.to_string())?;
                if !self.current(generation) {
                    return Ok(());
                }
                {
                    let mut nav = self.nav.lock().unwrap();
                    nav.search_continuation = results.continuation.clone();
                    nav.search_items = results.items.clone();
                }
                self.show_search(results.top_result, results.items, filter.clone(), false);
            }
            Route::Album(id) => {
                let album = client.album(id).await.map_err(|e| e.to_string())?;
                if !self.current(generation) {
                    return Ok(());
                }
                let artists = album.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
                let subtitle = [album.kind.clone().unwrap_or_default(), artists, album.year.clone().unwrap_or_default()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" • ");
                let total: u32 = album.tracks.iter().filter_map(|t| t.duration).sum();
                let detail = format!("{} songs • {} min", album.tracks.len(), total / 60);
                self.show_collection(
                    "album",
                    id.clone(),
                    album.title.clone(),
                    subtitle,
                    album.summary.clone().unwrap_or(detail),
                    album.description.clone().unwrap_or_default(),
                    thumbs::url_for(&album.thumbnails, LARGE_PX / 2),
                    List { tracks: album.tracks, playlist_id: album.audio_playlist_id, source: album.title },
                    None,
                );
            }
            Route::Playlist(id) => {
                let playlist = client.playlist(id).await.map_err(|e| e.to_string())?;
                if !self.current(generation) {
                    return Ok(());
                }
                let subtitle = [playlist.kind.clone().unwrap_or_default(), playlist.author.clone().unwrap_or_default()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" • ");
                let playlist_id = playlist.id.strip_prefix("VL").unwrap_or(&playlist.id).to_owned();
                self.show_collection(
                    "playlist",
                    id.clone(),
                    playlist.title.clone(),
                    subtitle,
                    playlist.summary.clone().unwrap_or_default(),
                    playlist.description.clone().unwrap_or_default(),
                    thumbs::url_for(&playlist.thumbnails, LARGE_PX / 2),
                    List { tracks: playlist.tracks, playlist_id: Some(playlist_id), source: playlist.title },
                    playlist.continuation,
                );
            }
            Route::Artist(id) => {
                let artist = client.artist(id).await.map_err(|e| e.to_string())?;
                if !self.current(generation) {
                    return Ok(());
                }
                let detail = [artist.monthly_audience.clone(), artist.subscribers.clone().map(|s| s + " subscribers")]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" • ");
                let songs = artist.top_songs.clone();
                self.set_list("artist", List { tracks: songs.clone(), playlist_id: None, source: artist.name.clone() });
                let image_url = thumbs::url_for(&artist.thumbnails, 1200);
                let app = self.clone();
                let (name, description, artist_id) = (artist.name.clone(), artist.description.clone().unwrap_or_default(), id.clone());
                let playing = self.playing_id();
                self.ui(move |ui| {
                    let store = ui.global::<Store>();
                    store.set_artist_id(artist_id.into());
                    store.set_artist_name(name.into());
                    store.set_artist_detail(detail.into());
                    store.set_artist_description(description.into());
                    store.set_artist_thumb(views::image(&app.thumbs, &image_url));
                    let rows = views::track_rows(&app.thumbs, &songs, &playing);
                    let urls: Vec<_> = rows.iter().map(|r| (r.thumb_url.clone(), ROW_PX)).collect();
                    store.set_artist_songs(model(rows));
                    app.load_thumbs(urls);
                    app.load_special(image_url, 1200, |ui, img, _| ui.global::<Store>().set_artist_thumb(img));
                });
                self.shelves_to_ui(artist.sections, "artist-shelf", |ui, m| ui.global::<Store>().set_artist_shelves(m));
            }
            Route::Shelf { id, params, title } => {
                // Mood chips carry "id|params".
                let (id, params) = match id.split_once('|') {
                    Some((i, p)) => (i.to_owned(), (!p.is_empty()).then(|| p.to_owned())),
                    None => (id.clone(), params.clone()),
                };
                let page = client.sections(&BrowseLink { browse_id: id, params }).await.map_err(|e| e.to_string())?;
                if !self.current(generation) {
                    return Ok(());
                }
                let title = title.clone();
                self.ui(move |ui| ui.global::<Store>().set_shelf_page_title(title.into()));
                self.shelves_to_ui(page.sections, "shelf", |ui, m| ui.global::<Store>().set_shelf_page(m));
            }
            Route::Library(tab) => {
                if !client.is_signed_in() {
                    return Ok(());
                }
                let sections = match tab.as_str() {
                    "liked" => {
                        let page = client.liked_songs().await.map_err(|e| e.to_string())?;
                        self.liked.lock().unwrap().extend(page.tracks.iter().map(|t| t.video_id.clone()));
                        vec![Section {
                            title: "Liked songs".into(),
                            subtitle: None,
                            items: page
                                .tracks
                                .into_iter()
                                .map(|mut t| {
                                    // Keep them as rows even with large artwork.
                                    t.thumbnails.retain(|th| th.width <= 130);
                                    Item::Track(t)
                                })
                                .collect(),
                            more: None,
                        }]
                    }
                    "albums" => client.library_albums().await.map_err(|e| e.to_string())?.sections,
                    "artists" => client.library_artists().await.map_err(|e| e.to_string())?.sections,
                    "history" => client.history().await.map_err(|e| e.to_string())?.sections,
                    _ => client.library_playlists().await.map_err(|e| e.to_string())?.sections,
                };
                if !self.current(generation) {
                    return Ok(());
                }
                if tab == "liked" {
                    let tracks: Vec<Track> = sections
                        .first()
                        .map(|s| s.items.iter().filter_map(|i| if let Item::Track(t) = i { Some(t.clone()) } else { None }).collect())
                        .unwrap_or_default();
                    self.set_list("library:0", List { tracks, playlist_id: Some("LM".into()), source: "Liked songs".into() });
                }
                let liked_tab = tab == "liked";
                let app = self.clone();
                let playing = self.playing_id();
                self.ui(move |ui| {
                    let mut shelves = Vec::new();
                    for (i, section) in sections.iter().enumerate() {
                        let (shelf, rows) = views::shelf(&app.thumbs, section, &playing);
                        if !liked_tab {
                            app.set_list(&format!("library:{i}"), List { tracks: rows, playlist_id: None, source: section.title.clone() });
                        }
                        shelves.push(shelf);
                    }
                    let urls = views::shelf_urls(&shelves);
                    ui.global::<Store>().set_library(model(shelves));
                    app.load_thumbs(urls);
                });
            }
            Route::Settings => self.init_settings_values(),
            Route::NowPlaying => {}
        }
        Ok(())
    }

    fn show_search(self: &Arc<Self>, top: Option<Item>, items: Vec<Item>, filter: String, append: bool) {
        let app = self.clone();
        let playing = self.playing_id();
        let continuation = self.nav.lock().unwrap().search_continuation.is_some();
        self.ui(move |ui| {
            let store = ui.global::<Store>();
            let mut urls = Vec::new();
            if !append {
                let top_cards: Vec<Card> = top.iter().map(|i| views::card(&app.thumbs, i)).collect();
                urls.extend(top_cards.iter().map(|c| (c.thumb_url.clone(), CARD_PX)));
                // The top result plays like any other song.
                if let Some(Item::Track(t)) = &top {
                    app.set_list("search-top", List { tracks: vec![t.clone()], playlist_id: None, source: "Search".into() });
                }
                store.set_search_top(model(top_cards));
            }
            let all = filter.is_empty() || filter == "all";
            if all {
                // Group mixed results by kind.
                let mut groups: Vec<(&str, Vec<Item>)> = vec![
                    ("Songs", vec![]),
                    ("Videos", vec![]),
                    ("Albums", vec![]),
                    ("Artists", vec![]),
                    ("Playlists", vec![]),
                    ("More", vec![]),
                ];
                for item in &items {
                    let slot = match item {
                        Item::Track(t) if matches!(t.kind, Some(ytm_core::VideoKind::Song) | None) => 0,
                        Item::Track(_) => 1,
                        Item::Album(_) => 2,
                        Item::Artist(_) => 3,
                        Item::Playlist(_) => 4,
                        Item::Other(_) => 5,
                    };
                    groups[slot].1.push(item.clone());
                }
                let mut shelves = Vec::new();
                let mut index = 0;
                for (title, group) in groups {
                    if group.is_empty() {
                        continue;
                    }
                    let section = Section { title: title.into(), subtitle: None, items: group, more: None };
                    let (shelf, rows) = views::shelf(&app.thumbs, &section, &playing);
                    app.set_list(
                        &format!("search-shelf:{index}"),
                        List { tracks: rows, playlist_id: None, source: format!("Search: {title}") },
                    );
                    shelves.push(shelf);
                    index += 1;
                }
                urls.extend(views::shelf_urls(&shelves));
                store.set_search_shelves(model(shelves));
                store.set_search_tracks(model(vec![]));
                store.set_search_cards(model(vec![]));
            } else {
                store.set_search_shelves(model(vec![]));
                let tracks: Vec<Track> = items
                    .iter()
                    .filter_map(|i| match i {
                        Item::Track(t) if filter == "songs" => Some(t.clone()),
                        _ => None,
                    })
                    .collect();
                let cards: Vec<&Item> = items.iter().filter(|i| !(filter == "songs" && matches!(i, Item::Track(_)))).collect();
                let mut list_tracks =
                    if append { app.lists.lock().unwrap().get("search").map(|l| l.tracks.clone()).unwrap_or_default() } else { vec![] };
                list_tracks.extend(tracks);
                let rows = views::track_rows(&app.thumbs, &list_tracks, &playing);
                urls.extend(rows.iter().map(|r| (r.thumb_url.clone(), ROW_PX)));
                app.set_list("search", List { tracks: list_tracks, playlist_id: None, source: "Search".into() });
                store.set_search_tracks(model(rows));
                let mut card_models: Vec<Card> = if append { store.get_search_cards().iter().collect() } else { vec![] };
                card_models.extend(cards.iter().map(|i| views::card(&app.thumbs, i)));
                urls.extend(card_models.iter().map(|c| (c.thumb_url.clone(), CARD_PX)));
                store.set_search_cards(model(card_models));
            }
            store.set_search_has_more(continuation && !all);
            app.load_thumbs(urls);
        });
    }

    fn search_more(self: &Arc<Self>) {
        let Some(token) = self.nav.lock().unwrap().search_continuation.clone() else { return };
        let filter = match &self.nav.lock().unwrap().route {
            Route::Search { filter, .. } => filter.clone(),
            _ => return,
        };
        let app = self.clone();
        self.ui(|ui| ui.global::<Store>().set_loading(true));
        self.rt.spawn(async move {
            let result = app.client().search_more(&token).await;
            app.ui(|ui| ui.global::<Store>().set_loading(false));
            match result {
                Ok(more) => {
                    app.nav.lock().unwrap().search_continuation = more.continuation.clone();
                    app.show_search(None, more.items, filter, true);
                }
                Err(e) => app.toast(e.to_string()),
            }
        });
    }

    fn suggest(self: &Arc<Self>, text: String) {
        let app = self.clone();
        self.rt.spawn(async move {
            // Wait for typing to pause.
            tokio::time::sleep(Duration::from_millis(180)).await;
            let still = app.ui.upgrade().is_none() || {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let t = text.clone();
                app.ui(move |ui| {
                    let _ = tx.send(ui.global::<Store>().get_query() == t.as_str());
                });
                rx.await.unwrap_or(false)
            };
            if !still || text.trim().is_empty() {
                if text.trim().is_empty() {
                    app.ui(|ui| ui.global::<Store>().set_suggestions(model(vec![])));
                }
                return;
            }
            if let Ok(s) = app.client().suggestions(&text).await {
                let list: Vec<SharedString> = s.queries.into_iter().take(8).map(Into::into).collect();
                let searched = matches!(&app.nav.lock().unwrap().route, Route::Search { query, .. } if *query == text.trim());
                if searched {
                    return;
                }
                app.ui(move |ui| {
                    if ui.global::<Store>().get_query() == text.as_str() {
                        ui.global::<Store>().set_suggestions(model(list));
                    }
                });
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_collection(
        self: &Arc<Self>,
        kind: &'static str,
        id: String,
        title: String,
        subtitle: String,
        detail: String,
        description: String,
        image_url: String,
        list: List,
        continuation: Option<String>,
    ) {
        self.nav.lock().unwrap().collection_continuation = continuation.clone();
        let tracks = list.tracks.clone();
        self.set_list("collection", list);
        let app = self.clone();
        let playing = self.playing_id();
        self.ui(move |ui| {
            let store = ui.global::<Store>();
            store.set_collection_kind(kind.into());
            store.set_collection_id(id.into());
            store.set_collection_title(title.into());
            store.set_collection_subtitle(subtitle.into());
            store.set_collection_detail(detail.into());
            store.set_collection_description(short_description(&description).into());
            store.set_collection_thumb(views::image(&app.thumbs, &image_url));
            store.set_collection_has_more(continuation.is_some());
            let rows = views::track_rows(&app.thumbs, &tracks, &playing);
            let urls: Vec<_> = rows.iter().map(|r| (r.thumb_url.clone(), ROW_PX)).collect();
            store.set_collection_tracks(model(rows));
            app.load_thumbs(urls);
            app.load_special(image_url, LARGE_PX / 2, |ui, img, _| ui.global::<Store>().set_collection_thumb(img));
        });
    }

    fn collection_more(self: &Arc<Self>) {
        let Some(token) = self.nav.lock().unwrap().collection_continuation.clone() else { return };
        let app = self.clone();
        self.rt.spawn(async move {
            match app.client().playlist_more(&token).await {
                Ok((tracks, next)) => {
                    app.nav.lock().unwrap().collection_continuation = next.clone();
                    let all = {
                        let mut lists = app.lists.lock().unwrap();
                        let list = lists.entry("collection".into()).or_default();
                        list.tracks.extend(tracks);
                        list.tracks.clone()
                    };
                    let playing = app.playing_id();
                    let app2 = app.clone();
                    app.ui(move |ui| {
                        let rows = views::track_rows(&app2.thumbs, &all, &playing);
                        let urls: Vec<_> = rows.iter().map(|r| (r.thumb_url.clone(), ROW_PX)).collect();
                        ui.global::<Store>().set_collection_tracks(model(rows));
                        ui.global::<Store>().set_collection_has_more(next.is_some());
                        app2.load_thumbs(urls);
                    });
                }
                Err(e) => app.toast(e.to_string()),
            }
        });
    }

    /* ---------- thumbnails ---------- */

    fn load_thumbs(self: &Arc<Self>, urls: Vec<(SharedString, u32)>) {
        let mut seen = HashSet::new();
        for (url, size) in urls {
            if url.is_empty() || !seen.insert(url.clone()) || self.thumbs.cached(&url).is_some() {
                continue;
            }
            let app = self.clone();
            self.rt.spawn(async move {
                if let Some(pixels) = app.thumbs.load(&url, size).await {
                    app.ui(move |ui| apply_thumb(ui, &url, &Image::from_rgba8(pixels)));
                }
            });
        }
    }

    /// Loads one image and hands it to `apply` on the UI thread.
    fn load_special(self: &Arc<Self>, url: String, size: u32, apply: fn(&AppWindow, Image, Pixels)) {
        if url.is_empty() {
            return;
        }
        let app = self.clone();
        self.rt.spawn(async move {
            if let Some(pixels) = app.thumbs.load(&url, size).await {
                app.ui(move |ui| apply(ui, Image::from_rgba8(pixels.clone()), pixels));
            }
        });
    }

    /* ---------- cards and lists ---------- */

    fn open_card(self: &Arc<Self>, card: &Card) {
        let id = card.id.to_string();
        match card.kind.as_str() {
            "album" => self.navigate(Route::Album(id), true),
            "playlist" => self.navigate(Route::Playlist(id), true),
            "artist" => self.navigate(Route::Artist(id), true),
            "page" => {
                let params = (!card.params.is_empty()).then(|| card.params.to_string());
                self.navigate(Route::Shelf { id, params, title: card.title.to_string() }, true)
            }
            _ => self.play_card(card),
        }
    }

    fn play_card(self: &Arc<Self>, card: &Card) {
        let id = card.id.to_string();
        let app = self.clone();
        match card.kind.as_str() {
            "song" | "video" => {
                let track = Track {
                    video_id: id,
                    title: card.title.to_string(),
                    artists: vec![ytm_core::ArtistRef { name: card.subtitle.to_string(), id: None }],
                    album: None,
                    duration: None,
                    thumbnails: vec![ytm_core::Thumbnail { url: card.thumb_url.to_string(), width: CARD_PX, height: CARD_PX }],
                    kind: None,
                    set_video_id: None,
                    playable: true,
                    detail: None,
                };
                self.play_radio(track);
            }
            "album" => {
                self.rt.spawn(async move {
                    match app.client().album(&id).await {
                        Ok(album) => app.play_tracks(album.tracks, 0, album.title, album.audio_playlist_id, false),
                        Err(e) => app.toast(e.to_string()),
                    }
                });
            }
            "playlist" => {
                self.rt.spawn(async move {
                    match app.client().playlist(&id).await {
                        Ok(p) => {
                            let pid = p.id.strip_prefix("VL").unwrap_or(&p.id).to_owned();
                            app.play_tracks(p.tracks, 0, p.title, Some(pid), false);
                            app.queue.lock().unwrap().continuation = p.continuation;
                        }
                        Err(e) => app.toast(e.to_string()),
                    }
                });
            }
            _ => self.open_card(card),
        }
    }

    fn list(&self, context: &str) -> Option<List> {
        self.lists.lock().unwrap().get(context).cloned()
    }

    fn play_from_list(self: &Arc<Self>, context: &str, index: usize) {
        let Some(list) = self.list(context) else { return };
        let Some(track) = list.tracks.get(index).cloned() else { return };
        if list.playlist_id.is_some() || context == "collection" {
            let continuation = if context == "collection" { self.nav.lock().unwrap().collection_continuation.clone() } else { None };
            self.play_tracks(list.tracks, index, list.source, list.playlist_id, false);
            self.queue.lock().unwrap().continuation = continuation;
        } else {
            self.play_radio(track);
        }
    }

    fn play_all(self: &Arc<Self>, shuffle: bool) {
        let page = self.nav.lock().unwrap().route.clone();
        match page {
            Route::Artist(id) => {
                // An artist's shuffle is their radio of songs.
                let songs = self.list("artist").map(|l| l.tracks).unwrap_or_default();
                if songs.is_empty() {
                    return;
                }
                let start = if shuffle { random_index(songs.len()) } else { 0 };
                let _ = id;
                self.play_tracks(songs, start, "Artist".into(), None, shuffle);
            }
            _ => {
                let Some(list) = self.list("collection") else { return };
                if list.tracks.is_empty() {
                    return;
                }
                let start = if shuffle { random_index(list.tracks.len()) } else { 0 };
                let continuation = self.nav.lock().unwrap().collection_continuation.clone();
                self.play_tracks(list.tracks, start, list.source, list.playlist_id, shuffle);
                self.queue.lock().unwrap().continuation = continuation;
            }
        }
    }

    fn enqueue(self: &Arc<Self>, context: &str, index: usize, next: bool) {
        let Some(track) = self.list(context).and_then(|l| l.tracks.get(index).cloned()) else { return };
        let title = track.title.clone();
        let was_empty = self.queue.lock().unwrap().is_empty();
        {
            let mut q = self.queue.lock().unwrap();
            if next {
                q.insert_next(vec![track]);
            } else {
                q.append(vec![track]);
            }
        }
        if was_empty {
            self.play_index(0, 0.0, false);
        } else {
            self.refresh_queue_ui();
            self.refresh_preload();
        }
        self.toast(if next { format!("Playing next: {title}") } else { format!("Added to queue: {title}") });
    }

    fn radio_from_list(self: &Arc<Self>, context: &str, index: usize) {
        if context == "artist" {
            if let Some(track) = self.list("artist").and_then(|l| l.tracks.first().cloned()) {
                self.play_radio(track);
            }
            return;
        }
        if let Some(track) = self.list(context).and_then(|l| l.tracks.get(index).cloned()) {
            self.play_radio(track);
        }
    }

    fn download_from_list(self: &Arc<Self>, context: &str, index: usize) {
        let Some(track) = self.list(context).and_then(|l| l.tracks.get(index).cloned()) else { return };
        self.download(track);
    }

    fn download(self: &Arc<Self>, track: Track) {
        let app = self.clone();
        self.toast(format!("Downloading {}…", track.title));
        self.rt.spawn(async move {
            match app.streams.fetch(&track.video_id, |_, _| {}).await {
                Ok(fetched) => {
                    let name = safe_file_name(&format!("{} - {}", track.artist_names(), track.title));
                    let target = app.paths.downloads.join(format!("{name}.m4a"));
                    let copied = tokio::fs::create_dir_all(&app.paths.downloads).await.and(tokio::fs::copy(&fetched.path, &target).await);
                    match copied {
                        Ok(_) => app.toast(format!("Saved to {}", target.display())),
                        Err(e) => app.toast(format!("Download failed: {e}")),
                    }
                }
                Err(e) => app.toast(format!("Download failed: {e}")),
            }
        });
    }

    /* ---------- playback ---------- */

    fn play_tracks(self: &Arc<Self>, tracks: Vec<Track>, start: usize, source: String, playlist_id: Option<String>, shuffle: bool) {
        if tracks.is_empty() {
            return;
        }
        {
            let mut q = self.queue.lock().unwrap();
            if shuffle && !q.shuffle {
                q.shuffle = true;
                self.settings.lock().unwrap().shuffle = true;
            }
            q.set(tracks, start, source, playlist_id);
        }
        if shuffle {
            self.ui(|ui| ui.global::<Store>().set_shuffle(true));
        }
        // Measure first: a lock taken inside the arguments would still be
        // held while play_index locks the queue again, freezing the window.
        let last = self.queue.lock().unwrap().len() - 1;
        self.play_index(start.min(last), 0.0, false);
        // A shuffled start keeps index `start`; jump uses the current one.
    }

    /// Plays a song and fills the queue with its radio.
    fn play_radio(self: &Arc<Self>, track: Track) {
        let video_id = track.video_id.clone();
        {
            let mut q = self.queue.lock().unwrap();
            q.set(vec![track], 0, "Radio", None);
        }
        self.play_index(0, 0.0, false);
        let app = self.clone();
        self.rt.spawn(async move {
            match app.client().queue(&video_id, None).await {
                Ok(radio) => {
                    {
                        let mut q = app.queue.lock().unwrap();
                        if q.current().map(|e| e.track.video_id.as_str()) != Some(video_id.as_str()) {
                            return;
                        }
                        // The radio's own copy of the song has full details.
                        if let Some(full) = radio.tracks.iter().find(|t| t.video_id == video_id) {
                            q.update_current(full.clone());
                            let full = full.clone();
                            app.now.lock().unwrap().track = Some(full.clone());
                            app.show_now(&full, false);
                        }
                        q.replace_upcoming(radio.tracks);
                        q.playlist_id = radio.playlist_id;
                        q.continuation = radio.continuation;
                    }
                    app.refresh_queue_ui();
                    app.refresh_preload();
                }
                Err(e) => app.toast(format!("Could not load the radio: {e}")),
            }
        });
    }

    /// Starts the queue entry at `index`, downloading it first if needed.
    fn play_index(self: &Arc<Self>, index: usize, start_at: f64, paused: bool) {
        let entry = {
            let mut q = self.queue.lock().unwrap();
            if !q.jump(index) {
                return;
            }
            q.current().cloned()
        };
        let Some(entry) = entry else { return };
        let generation = {
            let mut now = self.now.lock().unwrap();
            now.generation += 1;
            now.preloaded = None;
            now.generation
        };
        crate::log!("play {} \"{}\"", entry.track.video_id, entry.track.title);
        self.show_now(&entry.track, true);
        self.refresh_queue_ui();
        let app = self.clone();
        self.rt.spawn(async move {
            let started = Instant::now();
            let ui_app = Arc::downgrade(&app);
            let last = Mutex::new(Instant::now() - Duration::from_secs(1));
            // Download progress shows under the seek bar while the song is current.
            let progress: ytm_stream::Progress = Arc::new(move |done: u64, total: u64| {
                let Some(app) = ui_app.upgrade() else { return };
                let complete = total > 0 && done >= total;
                {
                    let mut last = last.lock().unwrap();
                    if !complete && last.elapsed() < Duration::from_millis(150) {
                        return;
                    }
                    *last = Instant::now();
                }
                if app.now.lock().unwrap().generation != generation {
                    return;
                }
                let p = if complete || total == 0 { 0.0 } else { done as f32 / total as f32 };
                app.ui(move |ui| ui.global::<Store>().set_download_progress(p));
            });
            let opened = app.streams.open(&entry.track.video_id, progress).await;
            if app.now.lock().unwrap().generation != generation {
                return;
            }
            match opened {
                Ok(o) => {
                    let (source, detail) = match o.audio {
                        ytm_stream::Audio::File(path) => {
                            app.ui(|ui| ui.global::<Store>().set_download_progress(0.0));
                            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                            (Source::File(path), format!("{} KB", size / 1024))
                        }
                        ytm_stream::Audio::Stream(buffer) => {
                            let detail = format!("streaming, {} of {} KB", buffer.done() / 1024, buffer.len() / 1024);
                            (Source::Stream(Arc::new(Download(buffer))), detail)
                        }
                    };
                    let steps = if o.steps.is_empty() { String::new() } else { format!("; {}", o.steps) };
                    crate::log!(
                        "ready {} from {} in {} ms ({detail}{steps})",
                        entry.track.video_id,
                        o.source,
                        started.elapsed().as_millis()
                    );
                    let mut request = TrackRequest::new(entry.uid, source);
                    request.gain_db = o.gain_db;
                    request.duration = o.duration.or(entry.track.duration.map(f64::from));
                    request.start_at = start_at;
                    app.player.load(request, paused);
                    app.prepare_next();
                }
                Err(e) => {
                    app.ui(|ui| ui.global::<Store>().set_download_progress(0.0));
                    app.playback_failed(&entry.track.title, &e.to_string());
                }
            }
        });
    }

    /// Looks up the next song's stream now, so skipping to it starts sooner.
    fn prepare_next(self: &Arc<Self>) {
        let Some(index) = self.next_playable(false) else { return };
        let Some(id) = self.queue.lock().unwrap().get(index).map(|e| e.track.video_id.clone()) else { return };
        let streams = self.streams.clone();
        self.rt.spawn(async move { streams.prepare(&id).await });
    }

    fn playback_failed(self: &Arc<Self>, title: &str, error: &str) {
        crate::log!("cannot play \"{title}\": {error}");
        let errors = {
            let mut now = self.now.lock().unwrap();
            now.errors += 1;
            now.errors
        };
        self.toast(format!("Cannot play {title}: {error}"));
        // The previous song would otherwise keep playing under the new title.
        self.player.stop();
        self.ui(|ui| ui.global::<Store>().set_buffering(false));
        if errors < 5 {
            let app = self.clone();
            self.rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                app.next(false);
            });
        }
    }

    /// Fetches the song after the current one and hands it to the engine,
    /// so it starts without a gap.
    fn refresh_preload(self: &Arc<Self>) {
        self.player.clear_next();
        self.now.lock().unwrap().preloaded = None;
        self.preload_next();
    }

    fn next_playable(&self, user: bool) -> Option<usize> {
        let q = self.queue.lock().unwrap();
        let skip_disliked = self.settings.lock().unwrap().plugin("skip-disliked");
        let disliked: HashSet<String> =
            if skip_disliked { self.settings.lock().unwrap().disliked.iter().cloned().collect() } else { HashSet::new() };
        let mut index = q.next_index(user)?;
        for _ in 0..q.len() {
            let entry = q.get(index)?;
            if entry.track.playable && !disliked.contains(&entry.track.video_id) {
                return Some(index);
            }
            if index + 1 < q.len() {
                index += 1;
            } else if q.repeat != Repeat::Off {
                index = 0;
            } else {
                return None;
            }
        }
        None
    }

    fn preload_next(self: &Arc<Self>) {
        let Some(index) = self.next_playable(false) else { return };
        let Some(entry) = self.queue.lock().unwrap().get(index).cloned() else { return };
        let current_uid = self.now.lock().unwrap().uid;
        let app = self.clone();
        self.rt.spawn(async move {
            // Let the current song download first: YouTube limits how fast
            // one address gets audio, so two downloads would slow both.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            for _ in 0..240 {
                if !app.streams.is_downloading() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if let Ok(f) = app.streams.fetch(&entry.track.video_id, |_, _| {}).await {
                // Lock order everywhere: `queue` before `now`. Taking `now` first
                // here deadlocked with the radio task and froze the window.
                let next_uid = app.next_playable(false).and_then(|i| app.queue.lock().unwrap().get(i).map(|e| e.uid));
                if next_uid != Some(entry.uid) {
                    return;
                }
                let mut now = app.now.lock().unwrap();
                if now.uid != current_uid || now.preloaded.is_some() {
                    return;
                }
                let mut request = TrackRequest::new(entry.uid, Source::File(f.path));
                request.gain_db = f.gain_db;
                request.duration = f.duration.or(entry.track.duration.map(f64::from));
                app.player.preload(request);
                now.preloaded = Some(entry.uid);
            }
        });
    }

    fn toggle_play(self: &Arc<Self>) {
        let (playing, has) = {
            let now = self.now.lock().unwrap();
            (now.playing, now.uid.is_some())
        };
        if playing {
            self.player.pause();
        } else if has {
            self.player.play();
        } else {
            let index = self.queue.lock().unwrap().current_index();
            if let Some(index) = index {
                let position = self.now.lock().unwrap().position;
                self.play_index(index, position, false);
            }
        }
    }

    fn next(self: &Arc<Self>, user: bool) {
        match self.next_playable(user) {
            Some(index) => self.play_index(index, 0.0, false),
            None => self.continue_autoplay(),
        }
    }

    fn previous(self: &Arc<Self>) {
        let position = self.now.lock().unwrap().position;
        if position > 4.0 {
            self.seek(0.0);
            return;
        }
        let index = self.queue.lock().unwrap().previous_index();
        if let Some(i) = index {
            self.play_index(i, 0.0, false);
        }
    }

    fn seek(self: &Arc<Self>, seconds: f64) {
        let seconds = seconds.max(0.0);
        self.player.seek(seconds);
        {
            let mut now = self.now.lock().unwrap();
            now.position = seconds;
            now.lyrics_line = None;
        }
        self.ui(move |ui| ui.global::<Store>().set_position(seconds as f32));
        self.update_media_state();
        self.update_discord();
    }

    fn set_volume(self: &Arc<Self>, volume: f32) {
        {
            let mut s = self.settings.lock().unwrap();
            s.volume = volume.clamp(0.0, 1.0);
            s.muted = false;
        }
        self.player.set_volume(volume);
        self.ui(move |ui| {
            ui.global::<Store>().set_volume(volume);
            ui.global::<Store>().set_muted(false);
        });
        self.save_settings_later();
    }

    fn toggle_mute(self: &Arc<Self>) {
        let (muted, volume) = {
            let mut s = self.settings.lock().unwrap();
            s.muted = !s.muted;
            (s.muted, s.volume)
        };
        self.player.set_volume(if muted { 0.0 } else { volume });
        self.ui(move |ui| ui.global::<Store>().set_muted(muted));
        self.save_settings();
    }

    fn save_settings_later(self: &Arc<Self>) {
        let app = self.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            app.save_settings();
        });
    }

    fn toggle_shuffle(self: &Arc<Self>) {
        let on = {
            let mut q = self.queue.lock().unwrap();
            let on = !q.shuffle;
            q.set_shuffle(on);
            on
        };
        self.settings.lock().unwrap().shuffle = on;
        self.save_settings();
        self.ui(move |ui| ui.global::<Store>().set_shuffle(on));
        self.refresh_queue_ui();
        self.refresh_preload();
    }

    fn cycle_repeat(self: &Arc<Self>) {
        let mode = self.queue.lock().unwrap().cycle_repeat();
        self.settings.lock().unwrap().repeat = mode.as_u8();
        self.save_settings();
        self.ui(move |ui| ui.global::<Store>().set_repeat(mode.as_u8() as i32));
        self.refresh_preload();
    }

    fn queue_remove(self: &Arc<Self>, index: usize) {
        let was_current = self.queue.lock().unwrap().current_index() == Some(index);
        self.queue.lock().unwrap().remove(index);
        if was_current {
            let current = self.queue.lock().unwrap().current_index();
            match current {
                Some(i) => self.play_index(i, 0.0, false),
                None => self.player.stop(),
            }
        }
        self.refresh_queue_ui();
        self.refresh_preload();
    }

    /// The queue ran out: keep going with a radio of the last song.
    fn continue_autoplay(self: &Arc<Self>) {
        if !self.settings.lock().unwrap().plugin("autoplay") {
            return;
        }
        let Some(last) = self.queue.lock().unwrap().current().map(|e| e.track.clone()) else { return };
        let app = self.clone();
        self.rt.spawn(async move {
            if let Ok(radio) = app.client().queue(&last.video_id, None).await {
                let start = {
                    let mut q = app.queue.lock().unwrap();
                    let start = q.len();
                    q.append(radio.tracks.into_iter().filter(|t| t.video_id != last.video_id).collect());
                    q.continuation = radio.continuation;
                    q.playlist_id = radio.playlist_id;
                    start
                };
                app.play_index(start, 0.0, false);
            }
        });
    }

    /// Loads more of the playlist or radio when the queue is nearly done.
    fn top_up_queue(self: &Arc<Self>) {
        let (token, playlist) = {
            let q = self.queue.lock().unwrap();
            if !q.running_low() || q.shuffle {
                return;
            }
            (q.continuation.clone(), q.playlist_id.clone())
        };
        let (Some(token), Some(playlist)) = (token, playlist) else { return };
        let app = self.clone();
        self.rt.spawn(async move {
            let client = app.client();
            let result =
                if playlist.starts_with("RD") { client.queue_more(&token, &playlist).await } else { client.playlist_more(&token).await };
            if let Ok((tracks, next)) = result {
                {
                    let mut q = app.queue.lock().unwrap();
                    if q.continuation.as_deref() != Some(token.as_str()) {
                        return;
                    }
                    q.append(tracks);
                    q.continuation = next;
                }
                app.refresh_queue_ui();
                app.refresh_preload();
            }
        });
    }

    /* ---------- player events ---------- */

    fn on_player_event(self: &Arc<Self>, event: Event) {
        match event {
            Event::TrackChanged { to, duration, .. } => {
                let entry = {
                    let mut q = self.queue.lock().unwrap();
                    if let Some(i) = q.index_of(to) {
                        q.jump(i);
                    }
                    q.current().cloned()
                };
                let Some(entry) = entry.filter(|e| e.uid == to) else { return };
                let end_of_song_sleep = {
                    let mut now = self.now.lock().unwrap();
                    let was_playing_other = now.uid.is_some() && now.uid != Some(to);
                    now.uid = Some(to);
                    now.track = Some(entry.track.clone());
                    now.preloaded = None;
                    now.position = 0.0;
                    now.duration = duration.unwrap_or(entry.track.duration.unwrap_or(0) as f64);
                    now.errors = 0;
                    now.lyrics.clear();
                    now.lyrics_line = None;
                    now.segments.clear();
                    let sleep = now.sleep_end_of_song && was_playing_other;
                    if sleep {
                        now.sleep_end_of_song = false;
                    }
                    sleep
                };
                if end_of_song_sleep {
                    self.player.pause();
                    self.ui(|ui| ui.global::<Store>().set_sleep_minutes(0));
                }
                self.track_started(entry.track);
            }
            Event::Ended { .. } => {
                let sleep = {
                    let mut now = self.now.lock().unwrap();
                    std::mem::take(&mut now.sleep_end_of_song)
                };
                if sleep {
                    self.ui(|ui| ui.global::<Store>().set_sleep_minutes(0));
                    return;
                }
                self.next(false);
            }
            Event::Position { position, duration, .. } => self.on_position(position, duration),
            Event::State(state) => {
                let playing = state == PlayerState::Playing;
                self.now.lock().unwrap().playing = playing;
                self.ui(move |ui| {
                    let store = ui.global::<Store>();
                    store.set_playing(playing);
                    if state != PlayerState::Stopped {
                        store.set_buffering(false);
                    }
                });
                self.update_media_state();
                self.update_discord();
            }
            Event::Buffering(waiting) => {
                if waiting {
                    crate::log!("waiting for the download to catch up");
                }
                self.ui(move |ui| ui.global::<Store>().set_buffering(waiting));
            }
            Event::Output { device, error } => match (device, error) {
                (Some(device), _) => crate::log!("audio output: {device}"),
                (None, error) => {
                    let error = error.unwrap_or_default();
                    crate::log!("no audio output: {error}");
                    self.toast(format!("No sound output: {error}"));
                }
            },
            Event::Error { message, .. } => {
                let title = self.now.lock().unwrap().track.as_ref().map(|t| t.title.clone()).unwrap_or_default();
                self.playback_failed(&title, &message);
            }
        }
    }

    fn on_position(self: &Arc<Self>, position: f64, duration: Option<f64>) {
        let (skip, line_changed, scrobble, save) = {
            let mut now = self.now.lock().unwrap();
            now.position = position;
            if let Some(d) = duration {
                now.duration = d;
            }
            let skip = sponsorblock::skip_to(&now.segments, position);
            let line = lyrics::current_line(&now.lyrics, position as f32);
            let line_changed = (line != now.lyrics_line).then_some(line);
            now.lyrics_line = line;
            let scrobble = match &mut now.scrobble {
                Some((song, done)) if !*done && position >= scrobble::threshold(song.duration) => {
                    *done = true;
                    Some(song.clone())
                }
                _ => None,
            };
            let save = now.last_saved.is_none_or(|t| t.elapsed() > Duration::from_secs(15));
            if save {
                now.last_saved = Some(Instant::now());
            }
            (skip, line_changed, scrobble, save)
        };
        let shown_duration = self.now.lock().unwrap().duration;
        self.ui(move |ui| {
            let store = ui.global::<Store>();
            store.set_position(position as f32);
            store.set_duration(shown_duration as f32);
            if let Some(line) = line_changed {
                store.set_lyrics_line(line.map(|l| l as i32).unwrap_or(-1));
            }
        });
        if let Some(to) = skip {
            self.seek(to);
            self.toast("Skipped a non-music part (SponsorBlock)");
        }
        if let Some(song) = scrobble {
            self.scrobble(song, false);
        }
        if save {
            self.save_session();
        }
    }

    /// Updates everything that follows the current song.
    fn track_started(self: &Arc<Self>, track: Track) {
        self.show_now(&track, false);
        self.refresh_queue_ui();
        self.preload_next();
        self.top_up_queue();
        self.load_lyrics(&track);
        self.load_segments(&track);
        let settings = self.settings.lock().unwrap().clone();
        if settings.plugin("notifications") {
            plugins::notify_song(&track.title, &track.artist_names());
        }
        let song = scrobble::Song {
            title: track.title.clone(),
            artist: track.artist_names(),
            album: track.album.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
            video_id: track.video_id.clone(),
            duration: track.duration.unwrap_or(0),
        };
        self.now.lock().unwrap().scrobble = Some((song.clone(), false));
        self.scrobble(song, true);
        let cover = thumbs::url_for(&track.thumbnails, 544);
        self.now.lock().unwrap().cover_url = cover.clone();
        let (title, artists, album, duration) = (
            track.title.clone(),
            track.artist_names(),
            track.album.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
            self.now.lock().unwrap().duration,
        );
        self.ui(move |_| {
            MEDIA.with(|m| {
                if let Some(media) = m.borrow_mut().as_mut() {
                    media.set_song(&title, &artists, &album, &cover, duration);
                }
            })
        });
        self.update_media_state();
        self.update_discord();
        self.save_session();
    }

    fn show_now(self: &Arc<Self>, track: &Track, buffering: bool) {
        let track = track.clone();
        let app = self.clone();
        let liked = self.liked.lock().unwrap().contains(&track.video_id);
        let disliked = self.settings.lock().unwrap().disliked.contains(&track.video_id);
        self.ui(move |ui| {
            let store = ui.global::<Store>();
            store.set_has_track(true);
            if buffering {
                store.set_buffering(true);
                store.set_position(0.0);
                store.set_duration(track.duration.unwrap_or(0) as f32);
            }
            if store.get_now_video_id() == track.video_id.as_str() && !buffering && store.get_now_artists() == track.artist_names().as_str()
            {
                return;
            }
            store.set_now_video_id(track.video_id.clone().into());
            store.set_now_title(track.title.clone().into());
            store.set_now_artists(track.artist_names().into());
            store.set_now_artist_id(track.artists.iter().find_map(|a| a.id.clone()).unwrap_or_default().into());
            store.set_now_album(track.album.as_ref().map(|a| a.name.clone()).unwrap_or_default().into());
            store.set_now_album_id(track.album.as_ref().and_then(|a| a.id.clone()).unwrap_or_default().into());
            store.set_rating(if liked {
                1
            } else if disliked {
                -1
            } else {
                0
            });
            let small = thumbs::url_for(&track.thumbnails, ROW_PX);
            let large = thumbs::url_for(&track.thumbnails, LARGE_PX);
            store.set_now_thumb(views::image(&app.thumbs, &small));
            store.set_now_thumb_large(views::image(&app.thumbs, &large));
            app.load_special(small, ROW_PX, |ui, img, _| ui.global::<Store>().set_now_thumb(img));
            let app2 = app.clone();
            let large2 = large.clone();
            app.rt.spawn(async move {
                if let Some(pixels) = app2.thumbs.load(&large2, LARGE_PX).await {
                    let ambient = thumbs::ambient(&pixels);
                    let accent = thumbs::accent(&pixels);
                    let app3 = app2.clone();
                    app2.ui(move |ui| {
                        let store = ui.global::<Store>();
                        // A later song may have started meanwhile.
                        if store.get_now_video_id() != track.video_id.as_str() {
                            return;
                        }
                        store.set_now_thumb_large(Image::from_rgba8(pixels));
                        store.set_ambient(if app3.settings.lock().unwrap().plugin("ambient") {
                            Image::from_rgba8(ambient)
                        } else {
                            Image::default()
                        });
                        app3.apply_theme(ui, accent);
                    });
                }
            });
        });
    }

    fn refresh_queue_ui(self: &Arc<Self>) {
        let (tracks, current, source) = {
            let q = self.queue.lock().unwrap();
            (q.entries().iter().map(|e| e.track.clone()).collect::<Vec<_>>(), q.current_index(), q.source.clone())
        };
        let app = self.clone();
        self.ui(move |ui| {
            let mut rows = views::track_rows(&app.thumbs, &tracks, "");
            if let Some(c) = current {
                if let Some(row) = rows.get_mut(c) {
                    row.playing = true;
                }
            }
            let urls: Vec<_> = rows.iter().map(|r| (r.thumb_url.clone(), ROW_PX)).collect();
            let store = ui.global::<Store>();
            store.set_queue(model(rows));
            store.set_queue_index(current.map(|c| c as i32).unwrap_or(-1));
            store.set_queue_source(source.into());
            let playing = tracks.get(current.unwrap_or(usize::MAX)).map(|t| t.video_id.clone()).unwrap_or_default();
            mark_playing(ui, &playing);
            app.load_thumbs(urls);
        });
        self.save_session();
    }

    /* ---------- lyrics, segments, scrobbling ---------- */

    fn load_lyrics(self: &Arc<Self>, track: &Track) {
        let track = track.clone();
        let app = self.clone();
        let synced_on = self.settings.lock().unwrap().plugin("synced-lyrics");
        self.ui(|ui| {
            let store = ui.global::<Store>();
            store.set_lyrics(model(vec![]));
            store.set_lyrics_plain("".into());
            store.set_lyrics_source("".into());
            store.set_lyrics_synced(false);
            store.set_lyrics_line(-1);
            store.set_lyrics_loading(true);
        });
        let playlist = self.queue.lock().unwrap().playlist_id.clone();
        self.rt.spawn(async move {
            let mut found: Option<(Vec<lyrics::Line>, String, String)> = None;
            if synced_on {
                let album = track.album.as_ref().map(|a| a.name.clone()).unwrap_or_default();
                if let Some(f) = lyrics::search(&app.http, &track.title, &track.artist_names(), &album, track.duration).await {
                    found = Some((f.synced, f.plain, "Lyrics from LRCLIB".into()));
                }
            }
            let need_youtube = found.as_ref().is_none_or(|(s, p, _)| s.is_empty() && p.trim().is_empty());
            if need_youtube {
                if let Ok(q) = app.client().queue(&track.video_id, playlist.as_deref()).await {
                    if let Some(id) = q.lyrics_id {
                        if let Ok(Some(l)) = app.client().lyrics(&id).await {
                            found = Some((vec![], l.text, l.source.unwrap_or_default()));
                        }
                    }
                }
            }
            if app.now.lock().unwrap().track.as_ref().map(|t| t.video_id.as_str()) != Some(track.video_id.as_str()) {
                return;
            }
            let (synced, plain, source) = found.unwrap_or_default();
            app.now.lock().unwrap().lyrics = synced.clone();
            app.ui(move |ui| {
                let store = ui.global::<Store>();
                store.set_lyrics_loading(false);
                store.set_lyrics_synced(!synced.is_empty());
                store.set_lyrics(model(synced.iter().map(|l| LyricLine { text: l.text.clone().into(), time: l.time }).collect()));
                store.set_lyrics_plain(plain.into());
                store.set_lyrics_source(source.into());
            });
        });
    }

    fn load_segments(self: &Arc<Self>, track: &Track) {
        let settings = self.settings.lock().unwrap().clone();
        if !settings.plugin("sponsorblock") {
            return;
        }
        let video_id = track.video_id.clone();
        let app = self.clone();
        self.rt.spawn(async move {
            let segments = sponsorblock::segments(&app.http, &video_id, &settings.sponsor_categories).await;
            let mut now = app.now.lock().unwrap();
            if now.track.as_ref().map(|t| t.video_id.as_str()) == Some(video_id.as_str()) {
                now.segments = segments;
            }
        });
    }

    fn scrobble(self: &Arc<Self>, song: scrobble::Song, playing_now: bool) {
        let (on, token) = {
            let s = self.settings.lock().unwrap();
            (s.plugin("scrobbler"), s.listenbrainz_token.clone())
        };
        if !on || token.is_empty() {
            return;
        }
        let app = self.clone();
        self.rt.spawn(async move {
            if let Err(e) = scrobble::submit(&app.http, &token, &song, playing_now).await {
                if !playing_now {
                    app.toast(format!("Scrobble failed: {e}"));
                }
            }
        });
    }

    /* ---------- plugins ---------- */

    fn start_plugins(self: &Arc<Self>) {
        let settings = self.settings.lock().unwrap().clone();
        if settings.plugin("discord") {
            *self.discord.lock().unwrap() = Some(Discord::start());
        }
        if settings.plugin("api-server") {
            self.start_api();
        }
        if settings.plugin("media-controls") {
            self.start_media();
        }
    }

    fn start_media(self: &Arc<Self>) {
        self.start_media_attempt(0);
    }

    fn start_media_attempt(self: &Arc<Self>, attempt: u32) {
        // The window must exist first: its handle is needed on Windows.
        let app = self.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = app.ui.upgrade() else { return };
            let hwnd = window_handle(&ui);
            if cfg!(windows) && hwnd.is_none() {
                if attempt < 20 {
                    let app = app.clone();
                    slint::Timer::single_shot(Duration::from_millis(300), move || app.start_media_attempt(attempt + 1));
                }
                return;
            }
            let weak = Arc::downgrade(&app);
            let media = plugins::media::Media::start(hwnd, move |command| {
                let Some(app) = weak.upgrade() else { return };
                use plugins::media::Command;
                match command {
                    Command::Play => app.player.play(),
                    Command::Pause | Command::Stop => app.player.pause(),
                    Command::Toggle => app.toggle_play(),
                    Command::Next => app.next(true),
                    Command::Previous => app.previous(),
                    Command::SeekBy(d) => {
                        let p = app.now.lock().unwrap().position;
                        app.seek(p + d);
                    }
                    Command::SeekTo(p) => app.seek(p),
                }
            });
            MEDIA.with(|m| *m.borrow_mut() = media);
            app.update_media_state();
        });
    }

    fn update_media_state(self: &Arc<Self>) {
        let (playing, position, has) = {
            let now = self.now.lock().unwrap();
            (now.playing, now.position, now.uid.is_some())
        };
        self.ui(move |_| {
            MEDIA.with(|m| {
                if let Some(media) = m.borrow_mut().as_mut() {
                    if has {
                        media.set_state(playing, position);
                    } else {
                        media.clear();
                    }
                }
            })
        });
    }

    fn update_discord(self: &Arc<Self>) {
        let discord = self.discord.lock().unwrap();
        let Some(discord) = discord.as_ref() else { return };
        let now = self.now.lock().unwrap();
        let presence = now.track.as_ref().map(|t| plugins::discord::Presence {
            title: t.title.clone(),
            artists: t.artist_names(),
            album: t.album.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
            video_id: t.video_id.clone(),
            image: now.cover_url.clone(),
            position: now.position,
            at: Instant::now(),
            duration: now.duration,
            playing: now.playing,
        });
        // Clear the status while paused, like the original plugin.
        discord.update(presence.filter(|p| p.playing));
    }

    fn start_api(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let handler: plugins::api::Handler = Arc::new(move |request| {
            use plugins::api::Request;
            let Some(app) = weak.upgrade() else { return serde_json::Value::Null };
            match request {
                Request::Song => {
                    let now = app.now.lock().unwrap();
                    match &now.track {
                        Some(t) => serde_json::json!({
                            "title": t.title,
                            "artist": t.artist_names(),
                            "album": t.album.as_ref().map(|a| a.name.clone()),
                            "videoId": t.video_id,
                            "imageSrc": now.cover_url,
                            "isPaused": !now.playing,
                            "elapsedSeconds": now.position as u64,
                            "songDuration": now.duration as u64,
                            "url": format!("https://music.youtube.com/watch?v={}", t.video_id),
                        }),
                        None => serde_json::Value::Null,
                    }
                }
                Request::Play => {
                    app.player.play();
                    serde_json::json!({})
                }
                Request::Pause => {
                    app.player.pause();
                    serde_json::json!({})
                }
                Request::Toggle => {
                    app.toggle_play();
                    serde_json::json!({})
                }
                Request::Next => {
                    app.next(true);
                    serde_json::json!({})
                }
                Request::Previous => {
                    app.previous();
                    serde_json::json!({})
                }
                Request::SeekTo(s) => {
                    app.seek(s);
                    serde_json::json!({})
                }
                Request::Volume(v) => {
                    app.set_volume(v);
                    serde_json::json!({})
                }
            }
        });
        let _guard = self.rt.enter();
        *self.api.lock().unwrap() = Some(plugins::api::start(handler));
        self.ui(|ui| {
            ui.global::<Store>().set_api_info(format!("Control API listening on http://127.0.0.1:{}/api/v1", plugins::api::PORT).into())
        });
    }

    fn set_plugin(self: &Arc<Self>, id: &str, on: bool) {
        self.settings.lock().unwrap().plugins.insert(id.to_owned(), on);
        self.save_settings();
        match id {
            "discord" => {
                let mut d = self.discord.lock().unwrap();
                if on && d.is_none() {
                    *d = Some(Discord::start());
                } else if !on {
                    if let Some(old) = d.take() {
                        old.update(None);
                    }
                }
                drop(d);
                self.update_discord();
            }
            "api-server" => {
                if on {
                    self.start_api();
                } else {
                    if let Some(handle) = self.api.lock().unwrap().take() {
                        handle.abort();
                    }
                    self.ui(|ui| ui.global::<Store>().set_api_info("".into()));
                }
            }
            "media-controls" => {
                if on {
                    self.start_media();
                } else {
                    self.ui(|_| MEDIA.with(|m| *m.borrow_mut() = None));
                }
            }
            "ambient" if !on => self.ui(|ui| ui.global::<Store>().set_ambient(Image::default())),
            "synced-lyrics" => {
                let track = self.now.lock().unwrap().track.clone();
                if let Some(t) = track {
                    self.load_lyrics(&t);
                }
            }
            _ => {}
        }
        self.init_settings_values();
    }

    fn set_sleep(self: &Arc<Self>, minutes: i32) {
        {
            let mut now = self.now.lock().unwrap();
            now.sleep_until = (minutes > 0).then(|| Instant::now() + Duration::from_secs(minutes as u64 * 60));
            now.sleep_end_of_song = minutes == -1;
        }
        self.ui(move |ui| ui.global::<Store>().set_sleep_minutes(minutes));
    }

    fn rate(self: &Arc<Self>, rating: i32) {
        let Some(track) = self.now.lock().unwrap().track.clone() else { return };
        let id = track.video_id.clone();
        {
            let mut liked = self.liked.lock().unwrap();
            let mut s = self.settings.lock().unwrap();
            liked.remove(&id);
            s.disliked.retain(|d| d != &id);
            match rating {
                1 => {
                    liked.insert(id.clone());
                }
                -1 => s.disliked.push(id.clone()),
                _ => {}
            }
        }
        self.save_settings();
        self.ui(move |ui| ui.global::<Store>().set_rating(rating));
        let client = self.client();
        if client.is_signed_in() {
            let app = self.clone();
            let id2 = id.clone();
            let client = client.clone();
            self.rt.spawn(async move {
                let r = match rating {
                    1 => ytm_core::Rating::Like,
                    -1 => ytm_core::Rating::Dislike,
                    _ => ytm_core::Rating::None,
                };
                if let Err(e) = client.rate(&id2, r).await {
                    app.toast(format!("Could not save the rating: {e}"));
                }
            });
        }
        if rating == -1 && self.settings.lock().unwrap().plugin("skip-disliked") {
            self.next(true);
        } else if rating == 1 && !client.is_signed_in() {
            self.toast("Liked on this computer. Sign in to save likes to your account.");
        }
    }

    fn refresh_devices(self: &Arc<Self>) {
        let app = self.clone();
        std::thread::spawn(move || {
            let mut names = vec![DEFAULT_DEVICE.to_string()];
            names.extend(Player::output_devices());
            let chosen = app.settings.lock().unwrap().output_device.clone();
            if !chosen.is_empty() && !names.contains(&chosen) {
                names.push(chosen.clone());
            }
            let current = if chosen.is_empty() { DEFAULT_DEVICE.to_string() } else { chosen };
            app.ui(move |ui| {
                let store = ui.global::<Store>();
                store.set_output_devices(model(names.into_iter().map(SharedString::from).collect()));
                store.set_output_device(current.into());
            });
        });
    }

    fn update_audio(self: &Arc<Self>, change: impl FnOnce(&mut Settings)) {
        let audio = {
            let mut s = self.settings.lock().unwrap();
            change(&mut s);
            s.audio()
        };
        self.player.set_settings(audio);
        self.save_settings_later();
        self.init_settings_values();
    }

    /* ---------- account ---------- */

    fn rebuild_client(self: &Arc<Self>) {
        let cookies = self.cookies.lock().unwrap().clone();
        let client = Self::build_client(&self.settings.lock().unwrap(), cookies.as_deref());
        *self.client.write().unwrap() = Arc::new(client);
        self.nav.lock().unwrap().home = None;
        let signed_in = cookies.is_some();
        self.ui(move |ui| ui.global::<Store>().set_signed_in(signed_in));
        self.refresh_account();
        let route = self.nav.lock().unwrap().route.clone();
        self.navigate(route, false);
    }

    fn refresh_account(self: &Arc<Self>) {
        let client = self.client();
        if !client.is_signed_in() {
            self.ui(|ui| {
                ui.global::<Store>().set_account_name("".into());
                ui.global::<Store>().set_account_photo(Image::default());
            });
            return;
        }
        let app = self.clone();
        self.rt.spawn(async move {
            match client.account().await {
                Ok(info) => {
                    let url = thumbs::url_for(&info.thumbnails, 96);
                    let name = info.name.clone();
                    app.ui(move |ui| ui.global::<Store>().set_account_name(name.into()));
                    app.load_special(url, 96, |ui, img, _| ui.global::<Store>().set_account_photo(img));
                }
                Err(ytm_core::Error::Auth(_)) => {
                    app.toast("Your sign-in expired. Please sign in again.");
                }
                Err(_) => {}
            }
            // Learn which songs are liked, for the heart button.
            if let Ok(liked) = client.liked_songs().await {
                app.liked.lock().unwrap().extend(liked.tracks.into_iter().map(|t| t.video_id));
            }
        });
    }

    fn sign_in(self: &Arc<Self>) {
        let app = self.clone();
        self.toast("Opening the Google sign-in window…");
        self.rt.spawn(async move {
            let profile = app.paths.data.join("login-profile");
            match login::sign_in(&profile).await {
                Ok(Some(header)) => {
                    crate::log!("signed in through the Google window");
                    app.use_cookies(header)
                }
                Ok(None) => app.toast("Sign-in cancelled"),
                Err(e) => app.toast(format!("Sign-in window failed: {e}. Use Settings → Account → Sign in with cookies.")),
            }
        });
    }

    fn use_cookies(self: &Arc<Self>, header: String) {
        if let Err(e) = Cookies::parse(&header) {
            self.toast(format!("Those cookies do not work: {e}"));
            return;
        }
        if let Err(e) = account::save(&self.paths.cookies, &header) {
            self.toast(format!("Could not store the sign-in: {e}"));
        }
        self.write_cookie_file(&header);
        *self.cookies.lock().unwrap() = Some(header);
        self.rebuild_client();
        self.toast("Signed in");
    }

    fn sign_out(self: &Arc<Self>) {
        account::forget(&self.paths.cookies);
        let _ = std::fs::remove_file(self.paths.data.join("cookies.txt"));
        let _ = std::fs::remove_dir_all(self.paths.data.join("login-profile"));
        self.streams.set_cookies_file(None);
        *self.cookies.lock().unwrap() = None;
        self.liked.lock().unwrap().clear();
        self.rebuild_client();
        self.toast("Signed out");
    }

    /* ---------- session ---------- */

    pub fn window_state(&self) -> (f32, f32, bool) {
        let s = self.settings.lock().unwrap();
        (s.window_width, s.window_height, s.maximized)
    }

    pub fn remember_window(&self, width: f32, height: f32, maximized: bool) {
        {
            let mut s = self.settings.lock().unwrap();
            s.maximized = maximized;
            // Keep the normal size when the window was closed maximized.
            if !maximized {
                s.window_width = width;
                s.window_height = height;
            }
        }
        self.save_settings();
    }

    pub fn save_session(&self) {
        let session = {
            let q = self.queue.lock().unwrap();
            let now = self.now.lock().unwrap();
            Session {
                tracks: q.entries().iter().map(|e| e.track.clone()).collect(),
                index: q.current_index().unwrap_or(0),
                position: now.position,
                source: q.source.clone(),
                playlist_id: q.playlist_id.clone(),
            }
        };
        if let Ok(json) = serde_json::to_vec(&session) {
            let _ = std::fs::create_dir_all(&self.paths.data);
            let _ = std::fs::write(&self.paths.session, json);
        }
    }

    fn restore_session(self: &Arc<Self>) {
        if !self.settings.lock().unwrap().plugin("resume") {
            return;
        }
        let Some(session) = std::fs::read(&self.paths.session).ok().and_then(|b| serde_json::from_slice::<Session>(&b).ok()) else {
            return;
        };
        if session.tracks.is_empty() {
            return;
        }
        {
            let mut q = self.queue.lock().unwrap();
            let shuffle = q.shuffle;
            q.shuffle = false;
            q.set(session.tracks, session.index, session.source, session.playlist_id);
            q.shuffle = shuffle;
        }
        self.now.lock().unwrap().position = session.position;
        self.play_index(session.index, session.position, true);
    }

    /* ---------- settings and theme ---------- */

    fn init_settings_ui(self: &Arc<Self>, ui: &AppWindow) {
        let store = ui.global::<Store>();
        let choices =
            |list: &[(&str, &str)]| model(list.iter().map(|(id, label)| Choice { id: (*id).into(), label: (*label).into() }).collect());
        store.set_themes(choices(&[
            ("midnight", "Midnight"),
            ("oled", "OLED black"),
            ("ocean", "Ocean"),
            ("forest", "Forest"),
            ("light", "Light"),
        ]));
        store.set_layouts(choices(&[("classic", "Classic"), ("compact", "Compact"), ("focus", "Focus")]));
        store.set_eq_presets(model(ytm_audio::eq::PRESETS.iter().map(|(n, _)| Choice { id: (*n).into(), label: (*n).into() }).collect()));
        self.init_settings_values();
    }

    fn init_settings_values(self: &Arc<Self>) {
        let s = self.settings.lock().unwrap().clone();
        let cache_size = self.streams.cache().size();
        let app = self.clone();
        self.ui(move |ui| {
            let store = ui.global::<Store>();
            store.set_theme(s.theme.clone().into());
            store.set_layout(s.layout.clone().into());
            store.set_album_color(s.album_color);
            store.set_crossfade(s.crossfade);
            store.set_normalize(s.normalize);
            store.set_mono(s.mono);
            store.set_auto_update(s.auto_update);
            store.set_eq_enabled(s.eq_enabled);
            store.set_eq_gains(model(s.eq_gains.to_vec()));
            store.set_eq_preset(s.eq_preset.clone().into());
            store.set_volume(s.volume);
            store.set_muted(s.muted);
            store.set_shuffle(app.queue.lock().unwrap().shuffle);
            store.set_repeat(s.repeat as i32);
            store.set_language(s.language.clone().into());
            store.set_region(s.region.clone().into());
            store.set_listenbrainz_token(s.listenbrainz_token.clone().into());
            store.set_plugins(model(
                PLUGINS
                    .iter()
                    .map(|p| PluginRow {
                        id: p.id.into(),
                        name: p.name.into(),
                        description: p.description.into(),
                        enabled: s.plugin(p.id),
                        category: "".into(),
                    })
                    .collect(),
            ));
            store.set_cache_info(
                format!(
                    "{:.0} MB used of {} MB. Songs you played recently start instantly and work offline.",
                    cache_size as f64 / 1_048_576.0,
                    s.cache_mb
                )
                .into(),
            );
        });
    }

    fn refresh_accent(self: &Arc<Self>) {
        let url = {
            let now = self.now.lock().unwrap();
            now.track.as_ref().map(|t| thumbs::url_for(&t.thumbnails, LARGE_PX))
        };
        let accent = url.and_then(|u| self.thumbs.cached(&u)).and_then(|p| thumbs::accent(&p));
        self.ui(move |ui| {
            if let Some(app) = APP.with(|a| a.borrow().clone()) {
                app.apply_theme(ui, accent);
            }
        });
    }

    pub fn apply_theme(&self, ui: &AppWindow, artwork_accent: Option<(u8, u8, u8)>) {
        let s = self.settings.lock().unwrap().clone();
        let theme = ui.global::<Theme>();
        // background, sidebar, surface, hover, raised, player, text, dim, faint, accent
        let palette: [u32; 10] = match s.theme.as_str() {
            "oled" => [0x000000, 0x000000, 0x141414, 0x222222, 0x1a1a1a, 0x0a0a0a, 0xffffff, 0xa0a0a0, 0x666666, 0xff4e45],
            "ocean" => [0x0b1220, 0x070d18, 0x152036, 0x1f2d4a, 0x1a2740, 0x0e1626, 0xeef3ff, 0x9fb0cf, 0x637392, 0x3ea6ff],
            "forest" => [0x0d1410, 0x08100b, 0x16221a, 0x213226, 0x1b2a20, 0x101a13, 0xeef7f0, 0xa2b8a8, 0x68806f, 0x3ddc84],
            "light" => [0xf7f7f9, 0xececf1, 0xffffff, 0xe6e6ec, 0xffffff, 0xffffff, 0x16161a, 0x55555f, 0x8a8a95, 0xe0322b],
            _ => [0x0f0f12, 0x09090b, 0x1c1c21, 0x2a2a31, 0x24242b, 0x141418, 0xf4f4f6, 0xa5a5b0, 0x6c6c78, 0xff4e45],
        };
        let light = s.theme == "light";
        theme.set_background(color(palette[0]));
        theme.set_sidebar(color(palette[1]));
        theme.set_surface(color(palette[2]));
        theme.set_surface_hover(color(palette[3]));
        theme.set_raised(color(palette[4]));
        theme.set_player(color(palette[5]));
        theme.set_text(color(palette[6]));
        theme.set_text_dim(color(palette[7]));
        theme.set_text_faint(color(palette[8]));
        theme.set_border(if light { Color::from_argb_u8(30, 0, 0, 0) } else { Color::from_argb_u8(20, 255, 255, 255) });
        theme.set_dark(!light);
        let accent = match artwork_accent {
            Some((r, g, b)) if s.album_color => Color::from_rgb_u8(r, g, b),
            _ => color(palette[9]),
        };
        theme.set_accent(accent);
        // Dark text on bright accents.
        let lum = 0.299 * accent.red() as f32 + 0.587 * accent.green() as f32 + 0.114 * accent.blue() as f32;
        theme.set_accent_text(if lum > 170.0 { color(0x111111) } else { color(0xffffff) });
        theme.set_compact(s.layout == "compact");
        theme.set_card_size(match s.layout.as_str() {
            "compact" => 140.0,
            "focus" => 196.0,
            _ => 172.0,
        });
    }
}

thread_local! {
    /// The app, reachable from code that only has the UI thread.
    pub static APP: std::cell::RefCell<Option<Arc<App>>> = const { std::cell::RefCell::new(None) };
}

fn window_handle(ui: &AppWindow) -> Option<*mut std::ffi::c_void> {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = ui.window().window_handle();
        if let Ok(h) = handle.window_handle() {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                return Some(w.hwnd.get() as *mut std::ffi::c_void);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = ui;
        None
    }
}

fn patch_cards(model: &ModelRc<Card>, url: &str, image: &Image) {
    for i in 0..model.row_count() {
        if let Some(mut card) = model.row_data(i) {
            if card.thumb_url == url {
                card.thumb = image.clone();
                model.set_row_data(i, card);
            }
        }
    }
}

fn patch_rows(model: &ModelRc<TrackRow>, url: &str, image: &Image) {
    for i in 0..model.row_count() {
        if let Some(mut row) = model.row_data(i) {
            if row.thumb_url == url {
                row.thumb = image.clone();
                model.set_row_data(i, row);
            }
        }
    }
}

fn patch_shelves(model: &ModelRc<Shelf>, url: &str, image: &Image) {
    for shelf in model.iter() {
        patch_cards(&shelf.cards, url, image);
        patch_rows(&shelf.tracks, url, image);
    }
}

/// Puts a loaded thumbnail into every list that shows it.
fn apply_thumb(ui: &AppWindow, url: &str, image: &Image) {
    let store = ui.global::<Store>();
    patch_shelves(&store.get_home(), url, image);
    patch_shelves(&store.get_search_shelves(), url, image);
    patch_shelves(&store.get_artist_shelves(), url, image);
    patch_shelves(&store.get_shelf_page(), url, image);
    patch_shelves(&store.get_library(), url, image);
    patch_cards(&store.get_search_top(), url, image);
    patch_cards(&store.get_search_cards(), url, image);
    patch_rows(&store.get_search_tracks(), url, image);
    patch_rows(&store.get_collection_tracks(), url, image);
    patch_rows(&store.get_artist_songs(), url, image);
    patch_rows(&store.get_queue(), url, image);
}

fn mark_rows(model: &ModelRc<TrackRow>, video_id: &str) {
    for i in 0..model.row_count() {
        if let Some(mut row) = model.row_data(i) {
            let playing = !video_id.is_empty() && row.video_id == video_id;
            if row.playing != playing {
                row.playing = playing;
                model.set_row_data(i, row);
            }
        }
    }
}

/// Highlights the playing song in the visible lists.
fn mark_playing(ui: &AppWindow, video_id: &str) {
    let store = ui.global::<Store>();
    mark_rows(&store.get_search_tracks(), video_id);
    mark_rows(&store.get_collection_tracks(), video_id);
    mark_rows(&store.get_artist_songs(), video_id);
    for shelves in [store.get_home(), store.get_search_shelves(), store.get_artist_shelves(), store.get_shelf_page(), store.get_library()] {
        for shelf in shelves.iter() {
            mark_rows(&shelf.tracks, video_id);
        }
    }
}

/// The first paragraph of a description, cut at a sentence end near 320 characters.
fn short_description(text: &str) -> String {
    const LIMIT: usize = 320;
    let first = text.split("\n").map(str::trim).find(|p| !p.is_empty()).unwrap_or("");
    if first.chars().count() <= LIMIT {
        return first.to_string();
    }
    let cut: String = first.chars().take(LIMIT).collect();
    match cut.rfind(". ") {
        Some(end) if end > LIMIT / 2 => cut[..=end].to_string(),
        _ => format!("{}…", cut.trim_end()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn file_names_are_safe() {
        assert_eq!(super::safe_file_name("AC/DC - Back: In Black?"), "AC_DC - Back_ In Black_");
        assert_eq!(super::safe_file_name("  dots... "), "dots");
    }

    #[test]
    fn descriptions_are_shortened() {
        assert_eq!(super::short_description("\n First part.\nSecond part."), "First part.");
        let long = format!("{} Next sentence goes on and on {}", "Word. ".repeat(40), "x".repeat(300));
        let short = super::short_description(&long);
        assert!(short.ends_with('.') && short.chars().count() <= 320, "{short}");
        let one = "a".repeat(400);
        assert!(super::short_description(&one).ends_with('…'));
    }
}
