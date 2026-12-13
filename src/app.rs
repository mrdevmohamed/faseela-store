//! Faseela Store user interface.
//!
//! The layout follows the Microsoft Store design language, adapted to
//! Faseela: a navigation rail (mirrored in RTL), a prominent search box in
//! the top bar, a featured hero banner, horizontal category rows of app
//! cards on the home page, and an app detail page with a large icon,
//! primary action, and an info table. Colors and fonts come from
//! `faseela-ui` (macOS neutrals, IBM Plex); no ratings or screenshots are
//! invented — where the catalog has no data yet, the UI says so.
//!
//! Arabic RTL is the default interface; English LTR is one toggle away
//! (see `i18n`). Every `nawa` call runs on a
//! background thread and reports back over an `mpsc` channel that `ui()`
//! drains each frame; workers clone the egui context and request a repaint
//! after sending, so the interface never blocks on package work and never
//! shows invented data — loading, empty, and error states are all honest.

use std::{
    collections::HashSet,
    fmt::Display,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

use faseela_ui::{
    direction,
    egui::{self, Align, Color32, Layout, Rect, RichText, Sense, Stroke, Ui, pos2, vec2},
    prelude::*,
    text::display_text,
    theme,
    widgets::LoadingIndicator,
};

use crate::{
    flatpak::{self, FlatpakAction, FlatpakApp, FlatpakError, FlatpakInfo},
    i18n::{self, Lang},
    mark,
    nawa::{
        Action, Client, Group, InstalledPackage, NawaError, PackageInfo, Plan, Progress,
        SearchResult, Update,
    },
};

const SETTINGS_KEY: &str = "faseela-store-settings";
const LANGUAGE_KEY: &str = "faseela-store-language";
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(500);
const MAX_ROWS: usize = 200;
const MAX_GROUP_PACKAGES: usize = 300;

/// Which navigation-rail section to open first (from `--page`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Home,
    Apps,
    Installed,
    Updates,
    Flathub,
}

impl Page {
    fn section_index(self) -> usize {
        match self {
            Page::Home => 0,
            Page::Apps => 1,
            Page::Installed => 2,
            Page::Updates => 3,
            Page::Flathub => 4,
        }
    }
}

/// Command-line options, parsed in `main` for screenshots and testing.
#[derive(Clone, Debug, Default)]
pub struct CliArgs {
    pub page: Page,
    pub theme: Option<ThemePreset>,
    pub package: Option<String>,
    pub flatpak_package: Option<String>,
    pub search: Option<String>,
    pub lang: Option<Lang>,
    /// Initial window size (`--size WIDTHxHEIGHT`), for screenshots.
    pub size: Option<(f32, f32)>,
}

/// The store's own copy of the nawa action, so a confirmed plan can be run
/// without assuming `nawa::Action` is `Copy`/`Clone`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnAction {
    Install,
    Remove,
    Upgrade,
}

impl OwnAction {
    fn to_nawa(self) -> Action {
        match self {
            OwnAction::Install => Action::Install,
            OwnAction::Remove => Action::Remove,
            OwnAction::Upgrade => Action::Upgrade,
        }
    }

    /// Imperative label for buttons, in the active language.
    fn verb(self) -> &'static str {
        let strings = i18n::strings();
        match self {
            OwnAction::Install => strings.install,
            OwnAction::Remove => strings.remove,
            OwnAction::Upgrade => strings.upgrade,
        }
    }

    /// Noun form for "preparing the … plan".
    fn noun(self) -> &'static str {
        let strings = i18n::strings();
        match self {
            OwnAction::Install => strings.install_noun,
            OwnAction::Remove => strings.remove_noun,
            OwnAction::Upgrade => strings.upgrade_noun,
        }
    }

    /// Verb form inside the plan-confirmation sentence.
    fn plan_verb(self) -> &'static str {
        let strings = i18n::strings();
        match self {
            OwnAction::Install => strings.install_plan_verb,
            OwnAction::Remove => strings.remove_plan_verb,
            OwnAction::Upgrade => strings.upgrade_plan_verb,
        }
    }

    fn confirm_title(self) -> &'static str {
        let strings = i18n::strings();
        match self {
            OwnAction::Install => strings.confirm_install,
            OwnAction::Remove => strings.confirm_remove,
            OwnAction::Upgrade => strings.confirm_upgrade,
        }
    }

    fn running_title(self) -> &'static str {
        let strings = i18n::strings();
        match self {
            OwnAction::Install => strings.installing,
            OwnAction::Remove => strings.removing,
            OwnAction::Upgrade => strings.upgrading,
        }
    }

    fn success_title(self) -> &'static str {
        let strings = i18n::strings();
        match self {
            OwnAction::Install => strings.install_success,
            OwnAction::Remove => strings.remove_success,
            OwnAction::Upgrade => strings.upgrade_success,
        }
    }

    fn failure_title(self) -> &'static str {
        let strings = i18n::strings();
        match self {
            OwnAction::Install => strings.install_failure,
            OwnAction::Remove => strings.remove_failure,
            OwnAction::Upgrade => strings.upgrade_failure,
        }
    }
}

/// One asynchronously loaded value: last good data, plus loading/error.
struct Resource<T, E = NawaError> {
    data: Option<T>,
    loading: bool,
    error: Option<E>,
}

impl<T, E> Default for Resource<T, E> {
    fn default() -> Self {
        Self {
            data: None,
            loading: false,
            error: None,
        }
    }
}

impl<T, E> Resource<T, E> {
    fn begin(&mut self) {
        self.loading = true;
        self.error = None;
    }

    fn finish(&mut self, result: Result<T, E>) {
        self.loading = false;
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }
}

/// Messages from worker threads to the UI thread.
enum Msg {
    Groups(Result<Vec<Group>, NawaError>),
    Search {
        term: String,
        result: Result<Vec<SearchResult>, NawaError>,
    },
    Info {
        name: String,
        result: Result<PackageInfo, NawaError>,
    },
    Installed(Result<Vec<InstalledPackage>, NawaError>),
    Outdated(Result<Vec<Update>, NawaError>),
    Plan {
        action: OwnAction,
        names: Vec<String>,
        result: Result<Plan, NawaError>,
    },
    Progress(Progress),
    RunDone {
        action: OwnAction,
        names: Vec<String>,
        result: Result<(), NawaError>,
    },
    FlatpakCatalog {
        term: String,
        result: Result<Vec<FlatpakApp>, FlatpakError>,
    },
    FlatpakInfo {
        id: String,
        result: Result<FlatpakInfo, FlatpakError>,
    },
    FlatpakInstalled(Result<Vec<FlatpakApp>, FlatpakError>),
    FlatpakUpdates(Result<Vec<FlatpakApp>, FlatpakError>),
    FlatpakRunDone {
        action: OwnAction,
        ids: Vec<String>,
        result: Result<(), FlatpakError>,
    },
}

/// What the home section is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HomeView {
    /// Groups grid plus a hint (the default home).
    Overview,
    /// Packages of the group at this index in the loaded groups list.
    Group(usize),
    /// Search results (including the broad empty-term browse).
    Results,
}

/// The open package detail page, replacing the current section's content.
struct Detail {
    name: String,
    section: usize,
    info: Option<PackageInfo>,
    loading: bool,
    error: Option<NawaError>,
}

/// The open Flathub detail page.
struct FlatpakDetail {
    id: String,
    section: usize,
    info: Option<FlatpakInfo>,
    loading: bool,
    error: Option<FlatpakError>,
}

/// A Flathub mutation waiting for confirmation.
struct PendingFlatpak {
    action: OwnAction,
    ids: Vec<String>,
    names: Vec<String>,
}

/// Which backend a running mutation belongs to (for refresh routing).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Nawa,
    Flatpak,
}

/// A plan waiting for the user's confirmation in a dialog.
struct PendingPlan {
    action: OwnAction,
    names: Vec<String>,
    plan: Plan,
}

/// A confirmed plan currently executing, shown in a progress dialog.
struct Running {
    #[allow(dead_code)] // refresh routing is by message type today
    source: Source,
    action: OwnAction,
    names: Vec<String>,
    step_label: Option<String>,
    fraction: Option<f32>,
    log: Vec<String>,
}

/// Deferred UI actions, collected while rendering borrowed data and applied
/// afterwards so rendering never fights the borrow checker.
enum UiAction {
    OpenDetail(String),
    Back,
    RetryDetail,
    Plan(OwnAction, Vec<String>),
    SelectGroup(Option<usize>),
    /// Open a group's full package grid in the Apps section ("see all").
    OpenGroup(usize),
    SelectSection(usize),
    ToggleTheme,
    ToggleLanguage,
    SearchNow,
    RetryGroups,
    RetrySearch,
    RetryInstalled,
    RefreshInstalled,
    RetryOutdated,
    RefreshOutdated,
    OpenFlatpakDetail(String),
    RetryFlatpakDetail,
    FlatpakConfirm(OwnAction, Vec<String>, Vec<String>),
    RetryFlatpakCatalog,
    RefreshFlatpak,
}

pub struct StoreApp {
    /// Theme + direction, persisted through eframe storage. The store
    /// draws its own Microsoft-Store-style navigation rail instead of
    /// `faseela_ui::Shell`, whose sidebar footer is hardcoded English
    /// ("Theme / Right to left") with no localization hook.
    settings: AppSettings,
    /// Interface language; drives `settings.rtl` (Arabic RTL, English LTR).
    lang: Lang,
    /// Selected navigation-rail section: 0 home, 1 apps, 2 installed,
    /// 3 updates.
    selected: usize,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    toasts: Toasts,

    home_view: HomeView,
    groups: Resource<Vec<Group>>,
    search_query: String,
    search_requested: Option<String>,
    search: Resource<Vec<SearchResult>>,
    search_debounce: Option<Instant>,

    installed: Resource<Vec<InstalledPackage>>,
    installed_filter: String,
    outdated: Resource<Vec<Update>>,
    selected_updates: HashSet<String>,

    detail: Option<Detail>,
    flatpak_catalog: Resource<Vec<FlatpakApp>, FlatpakError>,
    flatpak_term: Option<String>,
    flatpak_installed: Resource<Vec<FlatpakApp>, FlatpakError>,
    flatpak_updates: Resource<Vec<FlatpakApp>, FlatpakError>,
    flatpak_detail: Option<FlatpakDetail>,
    pending_flatpak: Option<PendingFlatpak>,
    plan_loading: Option<(OwnAction, Vec<String>)>,
    pending_plan: Option<PendingPlan>,
    running: Option<Running>,
    error_dialog: Option<String>,
}

impl StoreApp {
    pub fn new(cc: &eframe::CreationContext<'_>, args: CliArgs) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut settings = cc
            .storage
            .and_then(|storage| storage.get_string(SETTINGS_KEY))
            .map(|encoded| AppSettings::decode(&encoded))
            .unwrap_or(AppSettings {
                theme: ThemePreset::FaseelaDark,
                rtl: true,
            });
        if let Some(theme) = args.theme {
            settings.theme = theme;
        }
        // Language: CLI override, else the persisted choice, else Arabic.
        // It drives the layout direction, so the persisted direction in
        // the appearance settings is overridden to match.
        let lang = args
            .lang
            .or_else(|| {
                cc.storage
                    .and_then(|storage| storage.get_string(LANGUAGE_KEY))
                    .and_then(|code| Lang::from_code(&code))
            })
            .unwrap_or_default();
        settings.rtl = lang.is_rtl();
        i18n::set_current(lang);

        let mut app = Self {
            settings,
            lang,
            selected: args.page.section_index(),
            tx,
            rx,
            toasts: Toasts::new(),
            home_view: HomeView::Overview,
            groups: Resource::default(),
            search_query: args.search.clone().unwrap_or_default(),
            search_requested: None,
            search: Resource::default(),
            search_debounce: None,
            installed: Resource::default(),
            installed_filter: String::new(),
            outdated: Resource::default(),
            selected_updates: HashSet::new(),
            detail: None,
            flatpak_catalog: Resource::default(),
            flatpak_term: None,
            flatpak_installed: Resource::default(),
            flatpak_updates: Resource::default(),
            flatpak_detail: None,
            pending_flatpak: None,
            plan_loading: None,
            pending_plan: None,
            running: None,
            error_dialog: None,
        };

        let ctx = cc.egui_ctx.clone();
        app.load_groups(&ctx);
        app.load_installed(&ctx);
        app.load_outdated(&ctx);
        app.load_flatpak_installed(&ctx);
        app.load_flatpak_updates(&ctx);
        if app.selected == Page::Flathub.section_index() {
            app.load_flatpak_catalog(&ctx, String::new());
        }
        if let Some(term) = args.search {
            app.do_search(&ctx, term);
        }
        if let Some(package) = args.package {
            app.open_detail(&ctx, package);
        }
        if let Some(id) = args.flatpak_package {
            app.open_flatpak_detail(&ctx, id);
        }
        app
    }

    // -- background work ----------------------------------------------------

    /// Run `job` on a worker thread; it reports through the channel and the
    /// context is repainted afterwards. Each worker builds its own client,
    /// so no `Clone`/`Send` assumption is made about `nawa::Client`.
    fn spawn(&self, ctx: &egui::Context, job: impl FnOnce(&Sender<Msg>) + Send + 'static) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            job(&tx);
            ctx.request_repaint();
        });
    }

    fn load_groups(&mut self, ctx: &egui::Context) {
        if self.groups.loading {
            return;
        }
        self.groups.begin();
        self.spawn(ctx, |tx| {
            let client = Client::from_env();
            let _ = tx.send(Msg::Groups(client.groups()));
        });
    }

    fn load_installed(&mut self, ctx: &egui::Context) {
        if self.installed.loading {
            return;
        }
        self.installed.begin();
        self.spawn(ctx, |tx| {
            let client = Client::from_env();
            let _ = tx.send(Msg::Installed(client.installed()));
        });
    }

    fn load_outdated(&mut self, ctx: &egui::Context) {
        if self.outdated.loading {
            return;
        }
        self.outdated.begin();
        self.spawn(ctx, |tx| {
            let client = Client::from_env();
            let _ = tx.send(Msg::Outdated(client.outdated()));
        });
    }

    fn load_flatpak_catalog(&mut self, ctx: &egui::Context, term: String) {
        self.flatpak_catalog.begin();
        self.flatpak_term = Some(term.clone());
        self.spawn(ctx, move |tx| {
            let client = flatpak::Client::from_env();
            let result = if term.trim().is_empty() {
                client.catalog()
            } else {
                client.search(term.trim())
            };
            let _ = tx.send(Msg::FlatpakCatalog { term, result });
        });
    }

    fn load_flatpak_installed(&mut self, ctx: &egui::Context) {
        if self.flatpak_installed.loading {
            return;
        }
        self.flatpak_installed.begin();
        self.spawn(ctx, |tx| {
            let client = flatpak::Client::from_env();
            let _ = tx.send(Msg::FlatpakInstalled(client.installed()));
        });
    }

    fn load_flatpak_updates(&mut self, ctx: &egui::Context) {
        if self.flatpak_updates.loading {
            return;
        }
        self.flatpak_updates.begin();
        self.spawn(ctx, |tx| {
            let client = flatpak::Client::from_env();
            let _ = tx.send(Msg::FlatpakUpdates(client.updates()));
        });
    }

    fn open_flatpak_detail(&mut self, ctx: &egui::Context, id: String) {
        self.flatpak_detail = Some(FlatpakDetail {
            id: id.clone(),
            section: self.selected,
            info: None,
            loading: true,
            error: None,
        });
        self.load_flatpak_info(ctx, id);
    }

    fn load_flatpak_info(&mut self, ctx: &egui::Context, id: String) {
        self.spawn(ctx, move |tx| {
            let client = flatpak::Client::from_env();
            let result = client.info(&id);
            let _ = tx.send(Msg::FlatpakInfo { id, result });
        });
    }

    fn start_flatpak_run(
        &mut self,
        ctx: &egui::Context,
        action: OwnAction,
        ids: Vec<String>,
        names: Vec<String>,
    ) {
        self.running = Some(Running {
            source: Source::Flatpak,
            action,
            names: names.clone(),
            step_label: None,
            fraction: None,
            log: Vec::new(),
        });
        let tx = self.tx.clone();
        let progress_tx = self.tx.clone();
        let progress_ctx = ctx.clone();
        let repaint_ctx = ctx.clone();
        thread::spawn(move || {
            let client = flatpak::Client::from_env();
            let flatpak_action = match action {
                OwnAction::Install => FlatpakAction::Install,
                OwnAction::Remove => FlatpakAction::Remove,
                OwnAction::Upgrade => FlatpakAction::Update,
            };
            let mut on_line = |line: String| {
                let _ = progress_tx.send(Msg::Progress(Progress::Line(line)));
                progress_ctx.request_repaint();
            };
            let result = client.run(flatpak_action, &ids, &mut on_line);
            let _ = tx.send(Msg::FlatpakRunDone {
                action,
                ids,
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn do_search(&mut self, ctx: &egui::Context, term: String) {
        self.home_view = HomeView::Results;
        self.selected = Page::Home.section_index();
        self.detail = None;
        self.search.begin();
        self.search_requested = Some(term.clone());
        self.spawn(ctx, move |tx| {
            let client = Client::from_env();
            let result = client.search(&term);
            let _ = tx.send(Msg::Search { term, result });
        });
    }

    fn open_detail(&mut self, ctx: &egui::Context, name: String) {
        self.detail = Some(Detail {
            name: name.clone(),
            section: self.selected,
            info: None,
            loading: true,
            error: None,
        });
        self.load_info(ctx, name);
    }

    fn load_info(&mut self, ctx: &egui::Context, name: String) {
        self.spawn(ctx, move |tx| {
            let client = Client::from_env();
            let result = client.info(&name);
            let _ = tx.send(Msg::Info { name, result });
        });
    }

    /// Ask nawa for a plan; the confirmation dialog appears when it arrives.
    fn request_plan(&mut self, ctx: &egui::Context, action: OwnAction, names: Vec<String>) {
        if names.is_empty() || self.plan_loading.is_some() || self.running.is_some() {
            return;
        }
        self.plan_loading = Some((action, names.clone()));
        self.spawn(ctx, move |tx| {
            let client = Client::from_env();
            let result = client.plan(action.to_nawa(), &names);
            let _ = tx.send(Msg::Plan {
                action,
                names,
                result,
            });
        });
    }

    /// Execute a confirmed plan, streaming progress into the dialog.
    fn start_run(&mut self, ctx: &egui::Context, action: OwnAction, names: Vec<String>) {
        self.running = Some(Running {
            source: Source::Nawa,
            action,
            names: names.clone(),
            step_label: None,
            fraction: None,
            log: Vec::new(),
        });
        let tx = self.tx.clone();
        let progress_tx = self.tx.clone();
        let progress_ctx = ctx.clone();
        let repaint_ctx = ctx.clone();
        thread::spawn(move || {
            let client = Client::from_env();
            let mut on_progress = |progress: Progress| {
                let _ = progress_tx.send(Msg::Progress(progress));
                progress_ctx.request_repaint();
            };
            let result = client.run(action.to_nawa(), &names, &mut on_progress);
            let _ = tx.send(Msg::RunDone {
                action,
                names,
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    /// Apply every worker message that has arrived since the last frame.
    fn drain(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Groups(result) => self.groups.finish(result),
                Msg::Search { term, result } => {
                    // Ignore answers to searches the user has moved past.
                    if self.search_requested.as_deref() == Some(term.as_str()) {
                        self.search.finish(result);
                    }
                }
                Msg::Info { name, result } => {
                    if let Some(detail) = &mut self.detail
                        && detail.name == name
                    {
                        detail.loading = false;
                        match result {
                            Ok(info) => {
                                detail.info = Some(info);
                                detail.error = None;
                            }
                            Err(error) => detail.error = Some(error),
                        }
                    }
                }
                Msg::Installed(result) => self.installed.finish(result),
                Msg::Outdated(result) => {
                    self.outdated.finish(result);
                    if let Some(updates) = &self.outdated.data {
                        let known: HashSet<&str> =
                            updates.iter().map(|update| update.name.as_str()).collect();
                        self.selected_updates
                            .retain(|name| known.contains(name.as_str()));
                    }
                }
                Msg::Plan {
                    action,
                    names,
                    result,
                } => {
                    self.plan_loading = None;
                    match result {
                        Ok(plan) => {
                            self.pending_plan = Some(PendingPlan {
                                action,
                                names,
                                plan,
                            });
                        }
                        Err(error) => {
                            // Stored in logical order; the error dialog
                            // applies display_text when rendering.
                            self.error_dialog = Some(user_error(
                                i18n::strings().plan_failed_wrapper,
                                &error,
                                self.lang,
                            ));
                        }
                    }
                }
                Msg::Progress(progress) => {
                    if let Some(running) = &mut self.running {
                        match progress {
                            Progress::Step {
                                current,
                                total,
                                label,
                            } => {
                                running.fraction = if total > 0 {
                                    Some((current as f32 / total as f32).clamp(0.0, 1.0))
                                } else {
                                    None
                                };
                                running.step_label = Some(format!("{label} ({current}/{total})"));
                            }
                            Progress::Line(line) => {
                                running.log.push(line);
                                if running.log.len() > 200 {
                                    running.log.drain(..100);
                                }
                            }
                        }
                    }
                }
                Msg::RunDone {
                    action,
                    names,
                    result,
                } => {
                    self.running = None;
                    match result {
                        Ok(()) => {
                            self.toasts.push(
                                Toast::new(ToastTone::Success, tx(action.success_title()))
                                    .message(tx(&names.join(i18n::strings().list_separator))),
                            );
                            // Refresh everything the action may have changed.
                            self.load_installed(ctx);
                            self.load_outdated(ctx);
                            if let Some(detail) = &mut self.detail {
                                detail.loading = true;
                                let name = detail.name.clone();
                                self.load_info(ctx, name);
                            }
                            if self.home_view == HomeView::Results
                                && let Some(term) = self.search_requested.clone()
                            {
                                self.do_search(ctx, term);
                            }
                        }
                        Err(error) => {
                            self.toasts
                                .push(Toast::new(ToastTone::Error, tx(action.failure_title())));
                            let wrapper = format!("{}.", action.failure_title());
                            self.error_dialog = Some(user_error(&wrapper, &error, self.lang));
                            self.load_installed(ctx);
                            self.load_outdated(ctx);
                        }
                    }
                }
                Msg::FlatpakCatalog { term, result } => {
                    if self.flatpak_term.as_deref() == Some(term.as_str()) {
                        self.flatpak_catalog.finish(result);
                    }
                }
                Msg::FlatpakInfo { id, result } => {
                    if let Some(detail) = &mut self.flatpak_detail
                        && detail.id == id
                    {
                        detail.loading = false;
                        match result {
                            Ok(info) => {
                                detail.info = Some(info);
                                detail.error = None;
                            }
                            Err(error) => detail.error = Some(error),
                        }
                    }
                }
                Msg::FlatpakInstalled(result) => self.flatpak_installed.finish(result),
                Msg::FlatpakUpdates(result) => self.flatpak_updates.finish(result),
                Msg::FlatpakRunDone {
                    action,
                    ids,
                    result,
                } => {
                    let names = self
                        .running
                        .take()
                        .map(|running| running.names)
                        .unwrap_or_else(|| ids.clone());
                    match result {
                        Ok(()) => {
                            self.toasts.push(
                                Toast::new(ToastTone::Success, tx(action.success_title()))
                                    .message(tx(&names.join(i18n::strings().list_separator))),
                            );
                        }
                        Err(error) => {
                            self.toasts
                                .push(Toast::new(ToastTone::Error, tx(action.failure_title())));
                            let wrapper = format!("{}.", action.failure_title());
                            self.error_dialog =
                                Some(user_error_flatpak(&wrapper, &error, self.lang));
                        }
                    }
                    self.load_flatpak_installed(ctx);
                    self.load_flatpak_updates(ctx);
                    if let Some(detail) = &mut self.flatpak_detail {
                        detail.loading = true;
                        let id = detail.id.clone();
                        self.load_flatpak_info(ctx, id);
                    }
                    if self.selected == Page::Flathub.section_index()
                        && let Some(term) = self.flatpak_term.clone()
                    {
                        self.load_flatpak_catalog(ctx, term);
                    }
                }
            }
        }
    }

    fn apply(&mut self, ctx: &egui::Context, action: UiAction) {
        match action {
            UiAction::OpenDetail(name) => self.open_detail(ctx, name),
            UiAction::Back => {
                self.detail = None;
                self.flatpak_detail = None;
            }
            UiAction::RetryDetail => {
                if let Some(detail) = &mut self.detail {
                    detail.loading = true;
                    detail.error = None;
                    let name = detail.name.clone();
                    self.load_info(ctx, name);
                }
            }
            UiAction::Plan(action, names) => self.request_plan(ctx, action, names),
            UiAction::SelectGroup(index) => {
                self.home_view = match index {
                    Some(index) => HomeView::Group(index),
                    None => HomeView::Overview,
                };
            }
            UiAction::OpenGroup(index) => {
                self.home_view = HomeView::Group(index);
                self.selected = Page::Apps.section_index();
                self.detail = None;
            }
            UiAction::SelectSection(index) => {
                self.selected = index;
                self.detail = None;
                self.flatpak_detail = None;
                if index == Page::Flathub.section_index()
                    && self.flatpak_catalog.data.is_none()
                    && !self.flatpak_catalog.loading
                {
                    let term = self.search_query.trim().to_owned();
                    self.load_flatpak_catalog(ctx, term);
                }
                if index == Page::Home.section_index() && self.home_view != HomeView::Results {
                    self.home_view = HomeView::Overview;
                }
            }
            UiAction::ToggleTheme => {
                self.settings.theme = if self.settings.theme == ThemePreset::Light {
                    ThemePreset::FaseelaDark
                } else {
                    ThemePreset::Light
                };
            }
            UiAction::ToggleLanguage => {
                self.lang = self.lang.other();
                self.settings.rtl = self.lang.is_rtl();
                i18n::set_current(self.lang);
            }
            UiAction::SearchNow => {
                self.search_debounce = None;
                let term = self.search_query.trim().to_owned();
                if self.selected == Page::Flathub.section_index() {
                    self.flatpak_detail = None;
                    self.load_flatpak_catalog(ctx, term);
                } else {
                    self.do_search(ctx, term);
                }
            }
            UiAction::RetryGroups => self.load_groups(ctx),
            UiAction::RetrySearch => {
                let term = self
                    .search_requested
                    .clone()
                    .unwrap_or_else(|| self.search_query.trim().to_owned());
                self.do_search(ctx, term);
            }
            UiAction::RetryInstalled | UiAction::RefreshInstalled => self.load_installed(ctx),
            UiAction::RetryOutdated | UiAction::RefreshOutdated => self.load_outdated(ctx),
            UiAction::OpenFlatpakDetail(id) => self.open_flatpak_detail(ctx, id),
            UiAction::RetryFlatpakDetail => {
                if let Some(detail) = &mut self.flatpak_detail {
                    detail.loading = true;
                    detail.error = None;
                    let id = detail.id.clone();
                    self.load_flatpak_info(ctx, id);
                }
            }
            UiAction::FlatpakConfirm(action, ids, names) => {
                if self.running.is_none() {
                    self.pending_flatpak = Some(PendingFlatpak { action, ids, names });
                }
            }
            UiAction::RetryFlatpakCatalog => {
                let term = self.flatpak_term.clone().unwrap_or_default();
                self.load_flatpak_catalog(ctx, term);
            }
            UiAction::RefreshFlatpak => {
                self.load_flatpak_installed(ctx);
                self.load_flatpak_updates(ctx);
                let term = self.flatpak_term.clone().unwrap_or_default();
                self.load_flatpak_catalog(ctx, term);
            }
        }
    }

    fn busy(&self) -> bool {
        self.plan_loading.is_some() || self.running.is_some()
    }
}

// ---------------------------------------------------------------------------
// Rendering. Each page takes its data out of the app while drawing, collects
// at most one deferred `UiAction`, restores the data, then applies the action.
// ---------------------------------------------------------------------------

impl StoreApp {
    fn content(&mut self, ui: &mut Ui, selected: usize) {
        // Switching sections closes an open detail page.
        if self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.section != selected)
        {
            self.detail = None;
        }
        if self
            .flatpak_detail
            .as_ref()
            .is_some_and(|detail| detail.section != selected)
        {
            self.flatpak_detail = None;
        }
        if self.flatpak_detail.is_some() {
            self.flatpak_detail_page(ui);
            return;
        }
        if self.detail.is_some() {
            self.detail_page(ui);
            return;
        }
        match selected {
            1 => self.apps_page(ui),
            2 => self.installed_page(ui),
            3 => self.updates_page(ui),
            4 => self.flathub_page(ui),
            _ => self.home_page(ui),
        }
    }

    /// Microsoft-Store-style home: featured hero banner, then one
    /// horizontal scrolling row of app cards per category. Search results
    /// replace the whole page, like the real store.
    fn home_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut action: Option<UiAction> = None;

        let groups = self.groups.data.take();
        let installed = self.installed.data.take();
        let results = self.search.data.take();
        let installed_names: HashSet<&str> = installed
            .as_ref()
            .map(|packages| {
                packages
                    .iter()
                    .map(|package| package.name.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let busy = self.busy();

        match self.home_view {
            HomeView::Results => {
                let term = self.search_requested.clone().unwrap_or_default();
                let heading = if term.is_empty() {
                    tx(s().all_packages)
                } else {
                    tx(&fill(s().search_results_for, &[("term", &term)]))
                };
                page_title(ui, &heading, tokens);
                if self.search.loading && results.is_none() {
                    loading_row(ui, s().searching);
                } else if let Some(error) = &self.search.error {
                    if error_state(ui, s().search_failed, error) {
                        action = Some(UiAction::RetrySearch);
                    }
                } else if let Some(results) = &results {
                    if results.is_empty() {
                        empty_state(ui, s().no_results, s().no_results_desc, None);
                    } else {
                        let total = results.len();
                        // Grid rows stretched to the full page width.
                        let page_width = ui.available_width();
                        let columns = grid_columns(page_width, 196.0, 6);
                        let shown: Vec<&SearchResult> = results.iter().take(MAX_ROWS).collect();
                        for chunk in shown.chunks(columns) {
                            let card_width = row_card_width(page_width, chunk.len(), 196.0, 6);
                            direction::horizontal(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                for (position, result) in chunk.iter().enumerate() {
                                    if position > 0 {
                                        ui.add_space(CARD_GAP);
                                    }
                                    match search_card(ui, card_width, result, busy, tokens, palette)
                                    {
                                        CardAction::Open => {
                                            action =
                                                Some(UiAction::OpenDetail(result.name.clone()));
                                        }
                                        CardAction::Install => {
                                            action = Some(UiAction::Plan(
                                                OwnAction::Install,
                                                vec![result.name.clone()],
                                            ));
                                        }
                                        CardAction::None => {}
                                    }
                                }
                            });
                            ui.add_space(CARD_GAP);
                        }
                        if total > MAX_ROWS {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(tx(&fill(
                                    s().showing_first_results,
                                    &[
                                        ("shown", &MAX_ROWS.to_string()),
                                        ("total", &total.to_string()),
                                    ],
                                )))
                                .small()
                                .color(tokens.muted_text),
                            );
                        }
                    }
                }
            }
            _ => {
                if self.groups.loading && groups.is_none() {
                    hero_placeholder(ui, tokens, palette);
                    ui.add_space(18.0);
                    loading_row(ui, s().loading_groups);
                } else if let Some(error) = &self.groups.error {
                    if error_state(ui, s().groups_failed, error) {
                        action = Some(UiAction::RetryGroups);
                    }
                } else if let Some(groups) = &groups {
                    if groups.is_empty() {
                        empty_state(ui, s().no_groups, s().no_groups_desc, None);
                    } else {
                        // Featured hero: the first group, Microsoft Store
                        // style — gradient artwork, big title, one action.
                        if hero_banner(ui, &groups[0], tokens) {
                            action = Some(UiAction::OpenGroup(0));
                        }
                        ui.add_space(26.0);
                        for (index, group) in groups.iter().enumerate() {
                            let packages = group_packages(group);
                            if packages.is_empty() {
                                continue;
                            }
                            if row_header(ui, group, tokens) {
                                action = Some(UiAction::OpenGroup(index));
                            }
                            ui.add_space(10.0);
                            // Cards sized from the page width so a full
                            // row spans it exactly (~5-6 across), and a
                            // short row stretches instead of leaving
                            // dead space at the end.
                            let page_width = ui.available_width();
                            let shown = packages.len().min(14);
                            let card_width = row_card_width(page_width, shown, 188.0, 6);
                            egui::ScrollArea::horizontal()
                                .id_salt(("faseela-store-row", &group.id))
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    direction::horizontal(ui, |ui| {
                                        ui.spacing_mut().item_spacing.x = 0.0;
                                        for (position, (name, kind)) in
                                            packages.iter().take(14).enumerate()
                                        {
                                            if position > 0 {
                                                ui.add_space(CARD_GAP);
                                            }
                                            let is_installed =
                                                installed_names.contains(name.as_str());
                                            match group_package_card(
                                                ui,
                                                card_width,
                                                name,
                                                kind,
                                                is_installed,
                                                busy,
                                                tokens,
                                                palette,
                                            ) {
                                                CardAction::Open => {
                                                    action =
                                                        Some(UiAction::OpenDetail(name.clone()));
                                                }
                                                CardAction::Install => {
                                                    action = Some(UiAction::Plan(
                                                        OwnAction::Install,
                                                        vec![name.clone()],
                                                    ));
                                                }
                                                CardAction::None => {}
                                            }
                                        }
                                    });
                                });
                            ui.add_space(24.0);
                        }
                    }
                }
            }
        }

        self.groups.data = groups;
        self.installed.data = installed;
        self.search.data = results;
        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }

    /// Apps section: category chips and a grid of category cards, or the
    /// selected category's full package grid.
    fn apps_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut action: Option<UiAction> = None;

        let groups = self.groups.data.take();
        let installed = self.installed.data.take();
        let installed_names: HashSet<&str> = installed
            .as_ref()
            .map(|packages| {
                packages
                    .iter()
                    .map(|package| package.name.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let busy = self.busy();

        if let Some(groups) = &groups {
            ui.with_layout(wrap_layout(ui), |ui| {
                if chip(
                    ui,
                    &tx(s().all),
                    self.home_view == HomeView::Overview,
                    tokens,
                ) {
                    action = Some(UiAction::SelectGroup(None));
                }
                for (index, group) in groups.iter().enumerate() {
                    if chip(
                        ui,
                        &group_name(group),
                        self.home_view == HomeView::Group(index),
                        tokens,
                    ) {
                        action = Some(UiAction::SelectGroup(Some(index)));
                    }
                }
            });
            ui.add_space(18.0);
        }

        if self.groups.loading && groups.is_none() {
            loading_row(ui, s().loading_groups);
        } else if let Some(error) = &self.groups.error {
            if error_state(ui, s().groups_failed, error) {
                action = Some(UiAction::RetryGroups);
            }
        } else if let Some(groups) = &groups {
            match self.home_view {
                HomeView::Group(index) => {
                    if let Some(group) = groups.get(index) {
                        let title = group_name(group);
                        let caption = group_description(group);
                        let caption = (!caption.trim().is_empty()).then_some(caption.as_str());
                        section_header(ui, &title, caption, tokens);
                        ui.add_space(12.0);
                        let packages = group_packages(group);
                        if packages.is_empty() {
                            empty_state(ui, s().empty_group, s().empty_group_desc, None);
                        } else {
                            let total = packages.len();
                            let page_width = ui.available_width();
                            let columns = grid_columns(page_width, 188.0, 6);
                            let shown: Vec<&(String, &'static str)> =
                                packages.iter().take(MAX_GROUP_PACKAGES).collect();
                            for chunk in shown.chunks(columns) {
                                let card_width = row_card_width(page_width, chunk.len(), 188.0, 6);
                                direction::horizontal(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    for (position, (name, kind)) in chunk.iter().enumerate() {
                                        if position > 0 {
                                            ui.add_space(CARD_GAP);
                                        }
                                        let is_installed = installed_names.contains(name.as_str());
                                        match group_package_card(
                                            ui,
                                            card_width,
                                            name,
                                            kind,
                                            is_installed,
                                            busy,
                                            tokens,
                                            palette,
                                        ) {
                                            CardAction::Open => {
                                                action = Some(UiAction::OpenDetail(name.clone()));
                                            }
                                            CardAction::Install => {
                                                action = Some(UiAction::Plan(
                                                    OwnAction::Install,
                                                    vec![name.clone()],
                                                ));
                                            }
                                            CardAction::None => {}
                                        }
                                    }
                                });
                                ui.add_space(CARD_GAP);
                            }
                            if total > MAX_GROUP_PACKAGES {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(tx(&fill(
                                        s().showing_first_group,
                                        &[
                                            ("shown", &MAX_GROUP_PACKAGES.to_string()),
                                            ("total", &total.to_string()),
                                        ],
                                    )))
                                    .small()
                                    .color(tokens.muted_text),
                                );
                            }
                        }
                    } else {
                        empty_state(ui, s().group_unavailable, s().group_unavailable_desc, None);
                    }
                }
                _ => {
                    if groups.is_empty() {
                        empty_state(ui, s().no_groups, s().no_groups_desc, None);
                    } else {
                        let page_width = ui.available_width();
                        let columns = grid_columns(page_width, 238.0, 4);
                        let indexed: Vec<(usize, &Group)> = groups.iter().enumerate().collect();
                        for chunk in indexed.chunks(columns) {
                            let card_width = row_card_width(page_width, chunk.len(), 238.0, 4);
                            direction::horizontal(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                for (position, (index, group)) in chunk.iter().enumerate() {
                                    if position > 0 {
                                        ui.add_space(CARD_GAP);
                                    }
                                    if group_card(ui, card_width, group, tokens, palette) {
                                        action = Some(UiAction::SelectGroup(Some(*index)));
                                    }
                                }
                            });
                            ui.add_space(CARD_GAP);
                        }
                    }
                }
            }
        }

        self.groups.data = groups;
        self.installed.data = installed;
        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }

    /// Microsoft-Store-style app page: header band with a large icon,
    /// name, publisher/category line and the primary action; a
    /// screenshots strip (honest placeholder until the catalog lands);
    /// description; and an info table.
    fn detail_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut action: Option<UiAction> = None;
        let busy = self.busy();
        let rtl = self.settings.rtl;

        let detail = self.detail.take().expect("detail_page without detail");
        let outdated = self.outdated.data.take();
        let update = outdated
            .as_ref()
            .and_then(|updates| updates.iter().find(|update| update.name == detail.name));

        direction::horizontal(ui, |ui| {
            if Button::new(tx(s().back))
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Small)
                .icon_vector(if rtl {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronLeft
                })
                .show(ui)
                .clicked()
            {
                action = Some(UiAction::Back);
            }
        });
        ui.add_space(10.0);

        if detail.loading && detail.info.is_none() {
            loading_row(ui, s().loading_package);
        } else if let Some(error) = &detail.error {
            if error_state(ui, s().package_failed, error) {
                action = Some(UiAction::RetryDetail);
            }
        } else if let Some(info) = &detail.info {
            // Header band.
            panel(ui, palette, |ui| {
                direction::horizontal(ui, |ui| {
                    package_icon(ui, 112.0, &info.name, tokens);
                    ui.add_space(10.0);
                    let column_width = (ui.available_width() - 230.0).max(200.0);
                    start_column(ui, column_width, |ui| {
                        ui.label(
                            RichText::new(&info.name)
                                .size(30.0)
                                .family(theme::semibold_family())
                                .color(tokens.text),
                        );
                        // Publisher/category line, Microsoft Store style.
                        let mut line_parts: Vec<String> = Vec::new();
                        if let Some(category) = &info.category {
                            line_parts.push(category_label(category).to_owned());
                        }
                        line_parts.extend(info.license.iter().cloned());
                        if !line_parts.is_empty() {
                            ui.label(
                                RichText::new(display_text(&line_parts.join(" · ")))
                                    .color(tokens.secondary),
                            );
                        }
                        ui.add_space(6.0);
                        ui.with_layout(wrap_layout(ui), |ui| {
                            let label = tx(s().faseela_source);
                            Badge::new(&label, BadgeTone::Neutral).show(ui);
                            if info.installed {
                                let label = tx(s().installed_badge);
                                Badge::new(&label, BadgeTone::Success).show(ui);
                            } else {
                                let label = tx(s().free);
                                Badge::new(&label, BadgeTone::Neutral).show(ui);
                            }
                            if update.is_some() {
                                let label = tx(s().update_available_badge);
                                Badge::new(&label, BadgeTone::Warning).show(ui);
                            }
                            ui.label(
                                RichText::new(version_rel(&info.version, &info.rel))
                                    .small()
                                    .color(tokens.muted_text),
                            );
                        });
                    });
                    // Primary action, trailing like the real store,
                    // vertically centred against the header block.
                    ui.with_layout(direction::trailing(ui), |ui| {
                        start_column(ui, 190.0, |ui| {
                            ui.add_space(18.0);
                            if !info.installed {
                                if Button::new(tx(s().install))
                                    .variant(ButtonVariant::Primary)
                                    .size(ControlSize::Large)
                                    .icon_vector(Icon::Download)
                                    .enabled(!busy)
                                    .full_width()
                                    .show(ui)
                                    .clicked()
                                {
                                    action = Some(UiAction::Plan(
                                        OwnAction::Install,
                                        vec![info.name.clone()],
                                    ));
                                }
                            } else {
                                if update.is_some()
                                    && Button::new(tx(s().upgrade))
                                        .variant(ButtonVariant::Primary)
                                        .size(ControlSize::Large)
                                        .icon_vector(Icon::Refresh)
                                        .enabled(!busy)
                                        .full_width()
                                        .show(ui)
                                        .clicked()
                                {
                                    action = Some(UiAction::Plan(
                                        OwnAction::Upgrade,
                                        vec![info.name.clone()],
                                    ));
                                }
                                ui.add_space(8.0);
                                if Button::new(tx(s().remove))
                                    .variant(ButtonVariant::Destructive)
                                    .size(ControlSize::Large)
                                    .icon_vector(Icon::Trash)
                                    .enabled(!busy)
                                    .full_width()
                                    .show(ui)
                                    .clicked()
                                {
                                    action = Some(UiAction::Plan(
                                        OwnAction::Remove,
                                        vec![info.name.clone()],
                                    ));
                                }
                            }
                            if let Some((plan_action, _)) = &self.plan_loading {
                                ui.add_space(8.0);
                                let label = tx(&fill(
                                    s().preparing_plan,
                                    &[("action", plan_action.noun())],
                                ));
                                LoadingIndicator::new().label(&label).show(ui);
                            }
                        });
                    });
                });
            });
            ui.add_space(22.0);

            // Screenshots strip: tasteful placeholders, clearly labeled —
            // real screenshots arrive with the catalog stage.
            section_header(ui, &tx(s().screenshots), None, tokens);
            ui.add_space(10.0);
            // Three tiles stretched across the full page width.
            let page_width = ui.available_width();
            let tile_width = ((page_width - CARD_GAP * 2.0) / 3.0).max(220.0);
            let tile_height = (tile_width * 0.5625).clamp(150.0, 230.0);
            egui::ScrollArea::horizontal()
                .id_salt("faseela-store-screenshots")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    direction::horizontal(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for index in 0..3 {
                            if index > 0 {
                                ui.add_space(CARD_GAP);
                            }
                            screenshot_placeholder(
                                ui,
                                tile_width,
                                tile_height,
                                &info.name,
                                index,
                                tokens,
                                palette,
                            );
                        }
                    });
                });
            ui.add_space(6.0);
            ui.label(
                RichText::new(tx(s().screenshots_note))
                    .small()
                    .color(tokens.muted_text),
            );
            ui.add_space(22.0);

            // Description.
            if !info.summary.trim().is_empty() {
                section_header(ui, &tx(s().description), None, tokens);
                ui.add_space(8.0);
                panel(ui, palette, |ui| {
                    ui.label(
                        RichText::new(display_text(&info.summary))
                            .size(15.0)
                            .color(tokens.text),
                    );
                });
                ui.add_space(22.0);
            }

            // Info table.
            section_header(ui, &tx(s().additional_info), None, tokens);
            ui.add_space(10.0);
            let mut facts: Vec<(&str, String)> =
                vec![(s().version, version_rel(&info.version, &info.rel))];
            if let Some(installed_version) = &info.installed_version {
                facts.push((s().installed_version, installed_version.clone()));
            }
            if let Some(update) = update {
                facts.push((
                    s().available_update,
                    version_rel(&update.available_version, &update.available_rel),
                ));
            }
            facts.push((s().architecture, info.arch.clone()));
            if let Some(category) = &info.category {
                facts.push((s().category, category_label(category).to_owned()));
            }
            if !info.license.is_empty() {
                facts.push((s().license, info.license.join(s().list_separator)));
            }
            if let Some(size) = info.installed_size {
                facts.push((s().installed_size, format_bytes_raw(size)));
            }
            if let Some(reason) = info.reason.reason_text() {
                facts.push((s().install_reason, reason_label(reason).to_owned()));
            }
            panel(ui, palette, |ui| {
                // Two fact columns spread across the panel width.
                let inner_width = ui.available_width();
                let columns = if inner_width > 640.0 { 2 } else { 1 };
                let cell_width = (inner_width - CARD_GAP * (columns - 1) as f32) / columns as f32;
                for chunk in facts.chunks(columns) {
                    direction::horizontal(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for (position, (label, value)) in chunk.iter().enumerate() {
                            if position > 0 {
                                ui.add_space(CARD_GAP);
                            }
                            start_column(ui, cell_width, |ui| {
                                info_row(ui, label, value, tokens);
                            });
                        }
                    });
                    ui.add_space(6.0);
                }
            });
            ui.add_space(22.0);

            // Dependencies, clickable through to their own detail pages.
            if !info.depends_run.is_empty() {
                let title = tx(s().depends_on);
                section_header(ui, &title, None, tokens);
                ui.add_space(8.0);
                ui.with_layout(wrap_layout(ui), |ui| {
                    for dependency in &info.depends_run {
                        if chip(ui, dependency, false, tokens) {
                            action = Some(UiAction::OpenDetail(dependency.clone()));
                        }
                    }
                });
                ui.add_space(16.0);
            }
            if !info.depends_build.is_empty() {
                let title = tx(s().build_dependencies);
                section_header(ui, &title, None, tokens);
                ui.add_space(8.0);
                ui.with_layout(wrap_layout(ui), |ui| {
                    for dependency in &info.depends_build {
                        if chip(ui, dependency, false, tokens) {
                            action = Some(UiAction::OpenDetail(dependency.clone()));
                        }
                    }
                });
            }
        }

        self.outdated.data = outdated;
        self.detail = Some(detail);
        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }

    /// Flathub catalog page: browse the whole remote, or search results
    /// when the top search box holds a term. Source is labeled on the
    /// page and on every card; Faseela-repo apps stay on Home/Apps.
    fn flathub_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut action: Option<UiAction> = None;
        let busy = self.busy();

        page_title(ui, s().flathub, tokens);
        ui.label(
            RichText::new(tx(s().flathub_desc))
                .small()
                .color(tokens.muted_text),
        );
        ui.add_space(6.0);
        direction::horizontal(ui, |ui| {
            let label = tx(s().flathub_source);
            Badge::new(&label, BadgeTone::Neutral).show(ui);
            if Button::new(tx(s().refresh_list))
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Small)
                .icon_vector(Icon::Refresh)
                .enabled(!self.flatpak_catalog.loading)
                .show(ui)
                .clicked()
            {
                action = Some(UiAction::RefreshFlatpak);
            }
            if self.flatpak_catalog.loading {
                let label = tx(s().loading_flathub);
                LoadingIndicator::new().label(&label).show(ui);
            }
        });
        ui.add_space(12.0);

        let apps = self.flatpak_catalog.data.take();
        if self.flatpak_catalog.loading && apps.is_none() {
            loading_row(ui, s().loading_flathub);
        } else if let Some(error) = &self.flatpak_catalog.error {
            if error_state_text(
                ui,
                s().flathub_failed,
                &format!(
                    "{}\n\n{}",
                    tx(s().flathub_offline_desc),
                    error_detail_flatpak(error, i18n::current())
                ),
            ) {
                action = Some(UiAction::RetryFlatpakCatalog);
            }
        } else if let Some(apps) = &apps {
            if apps.is_empty() {
                empty_state(ui, s().no_flathub_results, s().no_results_desc, None);
            } else {
                ui.label(
                    RichText::new(tx(&counted(
                        s().flathub_count_one,
                        s().flathub_count,
                        apps.len(),
                    )))
                    .small()
                    .color(tokens.muted_text),
                );
                ui.add_space(8.0);
                let page_width = ui.available_width();
                let columns = grid_columns(page_width, 196.0, 6);
                let shown: Vec<&FlatpakApp> = apps.iter().take(MAX_ROWS).collect();
                for chunk in shown.chunks(columns) {
                    let card_width = row_card_width(page_width, chunk.len(), 196.0, 6);
                    direction::horizontal(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for (position, app) in chunk.iter().enumerate() {
                            if position > 0 {
                                ui.add_space(CARD_GAP);
                            }
                            match flatpak_card(ui, card_width, app, busy, tokens, palette) {
                                CardAction::Open => {
                                    action = Some(UiAction::OpenFlatpakDetail(app.id.clone()));
                                }
                                CardAction::Install => {
                                    action = Some(UiAction::FlatpakConfirm(
                                        OwnAction::Install,
                                        vec![app.id.clone()],
                                        vec![app.name.clone()],
                                    ));
                                }
                                CardAction::None => {}
                            }
                        }
                    });
                    ui.add_space(CARD_GAP);
                }
                if apps.len() > MAX_ROWS {
                    ui.label(
                        RichText::new(tx(&fill(
                            s().showing_first_flathub,
                            &[
                                ("shown", &MAX_ROWS.to_string()),
                                ("total", &apps.len().to_string()),
                            ],
                        )))
                        .small()
                        .color(tokens.muted_text),
                    );
                }
            }
        }
        self.flatpak_catalog.data = apps;
        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }

    /// Flathub app detail: header, source badge, primary action,
    /// description/summary, and the facts flatpak reports.
    fn flatpak_detail_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut action: Option<UiAction> = None;
        let busy = self.busy();
        let rtl = self.settings.rtl;
        let detail = self
            .flatpak_detail
            .take()
            .expect("flatpak_detail_page without detail");

        direction::horizontal(ui, |ui| {
            if Button::new(tx(s().back))
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Small)
                .icon_vector(if rtl {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronLeft
                })
                .show(ui)
                .clicked()
            {
                action = Some(UiAction::Back);
            }
        });
        ui.add_space(10.0);

        if detail.loading && detail.info.is_none() {
            loading_row(ui, s().loading_package);
        } else if let Some(error) = &detail.error {
            if error_state_text(
                ui,
                s().package_failed,
                &error_detail_flatpak(error, i18n::current()),
            ) {
                action = Some(UiAction::RetryFlatpakDetail);
            }
        } else if let Some(info) = &detail.info {
            let app = &info.app;
            panel(ui, palette, |ui| {
                direction::horizontal(ui, |ui| {
                    package_icon(ui, 88.0, &app.name, tokens);
                    ui.add_space(8.0);
                    let column_width = (ui.available_width() - 220.0).max(200.0);
                    start_column(ui, column_width, |ui| {
                        ui.label(
                            RichText::new(display_text(&app.name))
                                .size(26.0)
                                .family(theme::semibold_family())
                                .color(tokens.text),
                        );
                        if !app.summary.trim().is_empty() {
                            ui.label(
                                RichText::new(display_text(&app.summary)).color(tokens.muted_text),
                            );
                        }
                        ui.add_space(6.0);
                        direction::horizontal(ui, |ui| {
                            let label = tx(s().flathub_source);
                            Badge::new(&label, BadgeTone::Neutral).show(ui);
                            if app.installed {
                                let label = tx(s().installed_state);
                                Badge::new(&label, BadgeTone::Success).show(ui);
                            }
                        });
                    });
                    ui.with_layout(direction::trailing(ui), |ui| {
                        start_column(ui, 180.0, |ui| {
                            if app.installed {
                                if Button::new(tx(s().remove))
                                    .variant(ButtonVariant::Destructive)
                                    .enabled(!busy)
                                    .full_width()
                                    .show(ui)
                                    .clicked()
                                {
                                    action = Some(UiAction::FlatpakConfirm(
                                        OwnAction::Remove,
                                        vec![app.id.clone()],
                                        vec![app.name.clone()],
                                    ));
                                }
                            } else if Button::new(tx(s().install))
                                .variant(ButtonVariant::Primary)
                                .icon_vector(Icon::Download)
                                .enabled(!busy)
                                .full_width()
                                .show(ui)
                                .clicked()
                            {
                                action = Some(UiAction::FlatpakConfirm(
                                    OwnAction::Install,
                                    vec![app.id.clone()],
                                    vec![app.name.clone()],
                                ));
                            }
                        });
                    });
                });
            });
            ui.add_space(16.0);
            let description = if info.description.trim().is_empty() {
                &app.summary
            } else {
                &info.description
            };
            if !description.trim().is_empty() {
                section_header(ui, &tx(s().description), None, tokens);
                ui.add_space(6.0);
                ui.label(RichText::new(display_text(description)).color(tokens.text));
                ui.add_space(16.0);
            }
            section_header(ui, &tx(s().additional_info), None, tokens);
            ui.add_space(6.0);
            info_row(ui, s().app_id, &app.id, tokens);
            info_row(ui, s().flathub_source, "Flathub", tokens);
            if !app.version.is_empty() {
                info_row(ui, s().version, &app.version, tokens);
            }
            if let Some(version) = &app.installed_version {
                info_row(ui, s().installed_version, version, tokens);
            }
            if !info.license.is_empty() {
                info_row(ui, s().license, &info.license, tokens);
            }
            if let Some(size) = &info.download_size {
                info_row(ui, s().download_size_label, size, tokens);
            }
            if let Some(size) = &info.installed_size {
                info_row(ui, s().installed_size, size, tokens);
            }
            if !info.runtime.is_empty() {
                info_row(ui, s().runtime, &info.runtime, tokens);
            }
        }

        self.flatpak_detail = Some(detail);
        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }

    fn installed_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut action: Option<UiAction> = None;
        let busy = self.busy();

        let field_width = (ui.available_width() - 190.0).clamp(200.0, 640.0);
        direction::horizontal(ui, |ui| {
            search_field(
                ui,
                "faseela-store-installed-filter",
                &mut self.installed_filter,
                s().installed_filter_hint,
                field_width,
                tokens,
                palette,
            );
            if Button::new(tx(s().refresh_list))
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Small)
                .icon_vector(Icon::Refresh)
                .enabled(!self.installed.loading)
                .show(ui)
                .clicked()
            {
                action = Some(UiAction::RefreshInstalled);
            }
            if self.installed.loading {
                let label = tx(s().loading);
                LoadingIndicator::new().label(&label).show(ui);
            }
        });
        ui.add_space(12.0);

        let installed = self.installed.data.take();
        if self.installed.loading && installed.is_none() {
            loading_row(ui, s().loading_installed);
        } else if let Some(error) = &self.installed.error {
            if error_state(ui, s().installed_failed, error) {
                action = Some(UiAction::RetryInstalled);
            }
        } else if let Some(packages) = &installed {
            let filter = self.installed_filter.trim().to_lowercase();
            let matching: Vec<&InstalledPackage> = packages
                .iter()
                .filter(|package| {
                    filter.is_empty() || package.name.to_lowercase().contains(&filter)
                })
                .collect();
            ui.label(
                RichText::new(tx(&format!(
                    "{}{}",
                    counted(s().installed_count_one, s().installed_count, packages.len()),
                    if filter.is_empty() {
                        String::new()
                    } else {
                        fill(
                            s().matching_suffix,
                            &[("count", &matching.len().to_string())],
                        )
                    }
                )))
                .small()
                .color(tokens.muted_text),
            );
            ui.add_space(8.0);
            if packages.is_empty() {
                empty_state(ui, s().no_installed, s().no_installed_desc, None);
            } else if matching.is_empty() {
                empty_state(ui, s().no_matching, s().no_matching_desc, None);
            } else {
                for package in matching.iter().take(MAX_ROWS) {
                    match installed_row(ui, package, busy, tokens, palette) {
                        CardAction::Open => {
                            action = Some(UiAction::OpenDetail(package.name.clone()));
                        }
                        CardAction::Install => {
                            action = Some(UiAction::Plan(
                                OwnAction::Remove,
                                vec![package.name.clone()],
                            ));
                        }
                        CardAction::None => {}
                    }
                    ui.add_space(8.0);
                }
                if matching.len() > MAX_ROWS {
                    ui.label(
                        RichText::new(tx(&fill(
                            s().showing_first_installed,
                            &[
                                ("shown", &MAX_ROWS.to_string()),
                                ("total", &matching.len().to_string()),
                            ],
                        )))
                        .small()
                        .color(tokens.muted_text),
                    );
                }
            }
        }

        self.installed.data = installed;

        ui.add_space(24.0);
        section_header(ui, &tx(s().flathub_installed), None, tokens);
        ui.add_space(8.0);
        let flatpak_installed = self.flatpak_installed.data.take();
        if self.flatpak_installed.loading && flatpak_installed.is_none() {
            loading_row(ui, s().loading_installed);
        } else if let Some(error) = &self.flatpak_installed.error {
            if error_state_text(
                ui,
                s().installed_failed,
                &error_detail_flatpak(error, i18n::current()),
            ) {
                action = Some(UiAction::RefreshFlatpak);
            }
        } else if let Some(apps) = &flatpak_installed {
            if apps.is_empty() {
                empty_state(ui, s().no_installed, s().flathub_desc, None);
            } else {
                for app in apps.iter().take(MAX_ROWS) {
                    match flatpak_row(ui, app, busy, tokens, palette) {
                        CardAction::Open => {
                            action = Some(UiAction::OpenFlatpakDetail(app.id.clone()));
                        }
                        CardAction::Install => {
                            action = Some(UiAction::FlatpakConfirm(
                                OwnAction::Remove,
                                vec![app.id.clone()],
                                vec![app.name.clone()],
                            ));
                        }
                        CardAction::None => {}
                    }
                    ui.add_space(8.0);
                }
            }
        }
        self.flatpak_installed.data = flatpak_installed;
        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }

    fn updates_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut action: Option<UiAction> = None;
        let busy = self.busy();

        let outdated = self.outdated.data.take();
        let update_count = outdated.as_ref().map_or(0, |updates| updates.len());
        let selected_count = self.selected_updates.len();

        direction::horizontal(ui, |ui| {
            if Button::new(tx(&fill(
                s().update_selected,
                &[("count", &selected_count.to_string())],
            )))
            .variant(ButtonVariant::Primary)
            .icon_vector(Icon::Download)
            .enabled(!busy && selected_count > 0)
            .show(ui)
            .clicked()
            {
                let names: Vec<String> = outdated
                    .as_ref()
                    .map(|updates| {
                        updates
                            .iter()
                            .filter(|update| self.selected_updates.contains(&update.name))
                            .map(|update| update.name.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                action = Some(UiAction::Plan(OwnAction::Upgrade, names));
            }
            if Button::new(tx(s().update_all))
                .variant(ButtonVariant::Outline)
                .enabled(!busy && update_count > 0)
                .show(ui)
                .clicked()
            {
                let names: Vec<String> = outdated
                    .as_ref()
                    .map(|updates| updates.iter().map(|update| update.name.clone()).collect())
                    .unwrap_or_default();
                action = Some(UiAction::Plan(OwnAction::Upgrade, names));
            }
            if Button::new(tx(s().recheck))
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Small)
                .icon_vector(Icon::Refresh)
                .enabled(!self.outdated.loading)
                .show(ui)
                .clicked()
            {
                action = Some(UiAction::RefreshOutdated);
            }
            if self.outdated.loading {
                let label = tx(s().checking);
                LoadingIndicator::new().label(&label).show(ui);
            }
        });
        ui.add_space(12.0);

        if self.outdated.loading && outdated.is_none() {
            loading_row(ui, s().checking_updates);
        } else if let Some(error) = &self.outdated.error {
            if error_state(ui, s().updates_failed, error) {
                action = Some(UiAction::RetryOutdated);
            }
        } else if let Some(updates) = &outdated {
            if updates.is_empty() {
                let title = tx(s().all_updated);
                let description = tx(s().all_updated_desc);
                let retry = tx(s().recheck);
                let width = ui.available_width();
                if start_column(ui, width, |ui| {
                    EmptyState::new(&title)
                        .description(&description)
                        .action(&retry)
                        .show(ui)
                        .inner
                        .action_clicked
                }) {
                    action = Some(UiAction::RefreshOutdated);
                }
            } else {
                direction::horizontal(ui, |ui| {
                    ui.label(
                        RichText::new(tx(&counted(
                            s().updates_available_one,
                            s().updates_available,
                            update_count,
                        )))
                        .small()
                        .color(tokens.muted_text),
                    );
                    if Button::new(tx(s().select_all))
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Small)
                        .show(ui)
                        .clicked()
                    {
                        for update in updates {
                            self.selected_updates.insert(update.name.clone());
                        }
                    }
                    if Button::new(tx(s().clear_selection))
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Small)
                        .show(ui)
                        .clicked()
                    {
                        self.selected_updates.clear();
                    }
                });
                ui.add_space(8.0);
                for update in updates.iter().take(MAX_ROWS) {
                    let mut checked = self.selected_updates.contains(&update.name);
                    panel(ui, palette, |ui| {
                        direction::horizontal(ui, |ui| {
                            package_icon(ui, 44.0, &update.name, tokens);
                            ui.add_space(4.0);
                            // Boxed to a name-sized width, reserving room
                            // for the version label: Checkbox allocates
                            // the full available width internally, which
                            // in RTL pushed the version text off the
                            // left edge and stretched the card with it.
                            let checkbox_width = (update.name.chars().count() as f32 * 9.0 + 56.0)
                                .clamp(150.0, 340.0)
                                .min((ui.available_width() - 230.0).max(130.0));
                            let changed = start_column(ui, checkbox_width, |ui| {
                                Checkbox::new(&update.name, &mut checked)
                                    .enabled(!busy)
                                    .show(ui)
                                    .changed()
                            });
                            if changed {
                                if checked {
                                    self.selected_updates.insert(update.name.clone());
                                } else {
                                    self.selected_updates.remove(&update.name);
                                }
                            }
                            ui.with_layout(direction::trailing(ui), |ui| {
                                ui.label(
                                    RichText::new(tx(&fill(
                                        s().from_to,
                                        &[
                                            (
                                                "from",
                                                &version_rel(
                                                    &update.installed_version,
                                                    &update.installed_rel,
                                                ),
                                            ),
                                            (
                                                "to",
                                                &version_rel(
                                                    &update.available_version,
                                                    &update.available_rel,
                                                ),
                                            ),
                                        ],
                                    )))
                                    .small()
                                    .color(tokens.muted_text),
                                );
                            });
                        });
                    });
                    ui.add_space(8.0);
                }
                if updates.len() > MAX_ROWS {
                    ui.label(
                        RichText::new(tx(&fill(
                            s().showing_first_updates,
                            &[
                                ("shown", &MAX_ROWS.to_string()),
                                ("total", &updates.len().to_string()),
                            ],
                        )))
                        .small()
                        .color(tokens.muted_text),
                    );
                }
            }
        }

        self.outdated.data = outdated;

        ui.add_space(24.0);
        section_header(ui, &tx(s().flathub_updates), None, tokens);
        ui.add_space(8.0);
        let flatpak_updates = self.flatpak_updates.data.take();
        if self.flatpak_updates.loading && flatpak_updates.is_none() {
            loading_row(ui, s().checking_updates);
        } else if let Some(error) = &self.flatpak_updates.error {
            if error_state_text(
                ui,
                s().updates_failed,
                &error_detail_flatpak(error, i18n::current()),
            ) {
                action = Some(UiAction::RefreshFlatpak);
            }
        } else if let Some(apps) = &flatpak_updates {
            if apps.is_empty() {
                empty_state(ui, s().all_updated, s().all_updated_desc, None);
            } else {
                if Button::new(tx(s().update_flathub_all))
                    .variant(ButtonVariant::Primary)
                    .icon_vector(Icon::Download)
                    .enabled(!busy)
                    .show(ui)
                    .clicked()
                {
                    action = Some(UiAction::FlatpakConfirm(
                        OwnAction::Upgrade,
                        apps.iter().map(|app| app.id.clone()).collect(),
                        apps.iter().map(|app| app.name.clone()).collect(),
                    ));
                }
                ui.add_space(8.0);
                for app in apps.iter().take(MAX_ROWS) {
                    panel(ui, palette, |ui| {
                        direction::horizontal(ui, |ui| {
                            package_icon(ui, 44.0, &app.name, tokens);
                            ui.add_space(4.0);
                            let column_width = (ui.available_width() - 260.0).max(160.0);
                            start_column(ui, column_width, |ui| {
                                ui.label(
                                    RichText::new(display_text(&app.name))
                                        .size(15.0)
                                        .family(theme::semibold_family())
                                        .color(tokens.text),
                                );
                                let label = tx(s().flathub_source);
                                Badge::new(&label, BadgeTone::Neutral).show(ui);
                            });
                            ui.with_layout(direction::trailing(ui), |ui| {
                                let from = app.installed_version.as_deref().unwrap_or("");
                                ui.label(
                                    RichText::new(tx(&fill(
                                        s().from_to,
                                        &[("from", from), ("to", &app.version)],
                                    )))
                                    .small()
                                    .color(tokens.muted_text),
                                );
                            });
                        });
                    });
                    ui.add_space(8.0);
                }
            }
        }
        self.flatpak_updates.data = flatpak_updates;
        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }
}

// ---------------------------------------------------------------------------
// Dialogs: plan confirmation, execution progress, and errors.
// ---------------------------------------------------------------------------

impl StoreApp {
    fn dialogs(&mut self, ctx: &egui::Context) {
        self.plan_dialog(ctx);
        self.flatpak_confirm_dialog(ctx);
        self.running_dialog(ctx);
        self.error_dialog(ctx);
    }

    fn plan_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_plan.take() else {
            return;
        };
        let tokens = theme::active_tokens(ctx);
        let title = tx(pending.action.confirm_title());
        let cancel = tx(s().cancel);
        let blocked = pending.plan.blocked;
        // A blocked plan cannot be confirmed: the dialog only offers closing.
        let primary = if blocked {
            tx(s().close)
        } else {
            tx(pending.action.verb())
        };
        let mut dialog = Dialog::new(&title).primary_label(&primary).width(560.0);
        if !blocked {
            dialog = dialog.secondary_label(&cancel);
        } else {
            dialog = dialog.no_secondary();
        }
        let response = dialog.show(ctx, |ui| {
            ui.label(
                RichText::new(tx(&fill(
                    if pending.plan.packages.len() == 1 {
                        s().plan_intro_one
                    } else {
                        s().plan_intro
                    },
                    &[
                        ("verb", pending.action.plan_verb()),
                        ("count", &pending.plan.packages.len().to_string()),
                    ],
                )))
                .color(tokens.text),
            );
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .id_salt("faseela-store-plan-packages")
                .max_height(260.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for package in &pending.plan.packages {
                        direction::horizontal(ui, |ui| {
                            ui.label(
                                RichText::new(&package.name)
                                    .family(theme::semibold_family())
                                    .color(tokens.text),
                            );
                            ui.label(
                                RichText::new(&package.version)
                                    .small()
                                    .color(tokens.muted_text),
                            );
                            let action_label = plan_action_label(&package.action);
                            Badge::new(&action_label, BadgeTone::Neutral).show(ui);
                            if let Some(size) = package.download_size {
                                ui.label(
                                    RichText::new(tx(&fill(
                                        s().download_size,
                                        &[("size", &format_bytes_raw(size))],
                                    )))
                                    .small()
                                    .color(tokens.muted_text),
                                );
                            }
                            if let Some(size) = package.installed_size {
                                ui.label(
                                    RichText::new(tx(&fill(
                                        s().size_label,
                                        &[("size", &format_bytes_raw(size))],
                                    )))
                                    .small()
                                    .color(tokens.muted_text),
                                );
                            }
                        });
                        if !package.reason.trim().is_empty() {
                            ui.label(
                                RichText::new(display_text(&package.reason))
                                    .small()
                                    .color(tokens.muted_text),
                            );
                        }
                        ui.add_space(4.0);
                    }
                });
            ui.add_space(8.0);
            if pending.action != OwnAction::Remove || pending.plan.download_total > 0 {
                info_row(
                    ui,
                    s().download_total,
                    &format_bytes_raw(pending.plan.download_total),
                    tokens,
                );
            }
            info_row(
                ui,
                s().installed_total,
                &format_bytes_raw(pending.plan.installed_total),
                tokens,
            );
            if blocked {
                ui.add_space(8.0);
                let label = tx(s().plan_blocked);
                Badge::new(&label, BadgeTone::Error).show(ui);
            }
            for note in &pending.plan.notes {
                ui.add_space(4.0);
                direction::horizontal(ui, |ui| {
                    Icon::Info.show(ui, 14.0, tokens.warning);
                    ui.label(
                        RichText::new(display_text(note))
                            .small()
                            .color(tokens.muted_text),
                    );
                });
            }
        });

        if response.confirmed && !blocked {
            self.start_run(ctx, pending.action, pending.names);
        } else if !response.closed() {
            self.pending_plan = Some(pending);
        }
        // Dismissed (or a blocked plan closed): drop the plan, change nothing.
    }

    fn flatpak_confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_flatpak.take() else {
            return;
        };
        let tokens = theme::active_tokens(ctx);
        let title = tx(pending.action.confirm_title());
        let cancel = tx(s().cancel);
        let primary = tx(pending.action.verb());
        let response = Dialog::new(&title)
            .primary_label(&primary)
            .secondary_label(&cancel)
            .width(560.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(tx(&fill(
                        if pending.ids.len() == 1 {
                            s().confirm_flathub_intro_one
                        } else {
                            s().confirm_flathub_intro
                        },
                        &[
                            ("verb", pending.action.plan_verb()),
                            ("count", &pending.ids.len().to_string()),
                        ],
                    )))
                    .color(tokens.text),
                );
                ui.add_space(8.0);
                for (id, name) in pending.ids.iter().zip(pending.names.iter()) {
                    direction::horizontal(ui, |ui| {
                        ui.label(
                            RichText::new(display_text(name))
                                .family(theme::semibold_family())
                                .color(tokens.text),
                        );
                        ui.label(RichText::new(id).small().color(tokens.muted_text));
                        let label = tx(s().flathub_source);
                        Badge::new(&label, BadgeTone::Neutral).show(ui);
                    });
                    ui.add_space(4.0);
                }
            });
        if response.confirmed {
            self.start_flatpak_run(ctx, pending.action, pending.ids, pending.names);
        } else if !response.closed() {
            self.pending_flatpak = Some(pending);
        }
    }

    fn running_dialog(&mut self, ctx: &egui::Context) {
        let Some(running) = &self.running else {
            return;
        };
        let tokens = theme::active_tokens(ctx);
        let title = tx(running.action.running_title());
        let primary = tx(s().running);
        // The primary button is inert while work runs; closing the dialog
        // would not stop nawa, so it simply stays until RunDone arrives.
        Dialog::new(&title)
            .primary_label(&primary)
            .no_secondary()
            .width(520.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(tx(&running.names.join(s().list_separator))).color(tokens.text),
                );
                ui.add_space(10.0);
                match running.fraction {
                    Some(fraction) => {
                        let label = running
                            .step_label
                            .as_deref()
                            .map(display_text)
                            .unwrap_or_default();
                        ProgressBar::new(fraction)
                            .label(&label)
                            .show_value(true)
                            .show(ui);
                    }
                    None => {
                        let label = running
                            .step_label
                            .as_deref()
                            .map(display_text)
                            .unwrap_or_else(|| tx(s().working));
                        LoadingIndicator::new().label(&label).show(ui);
                    }
                }
                if !running.log.is_empty() {
                    ui.add_space(10.0);
                    egui::ScrollArea::vertical()
                        .id_salt("faseela-store-run-log")
                        .max_height(160.0)
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in running.log.iter().rev().take(50).rev() {
                                ui.label(
                                    RichText::new(line)
                                        .small()
                                        .monospace()
                                        .color(tokens.muted_text),
                                );
                            }
                        });
                }
            });
    }

    fn error_dialog(&mut self, ctx: &egui::Context) {
        let Some(message) = self.error_dialog.take() else {
            return;
        };
        let tokens = theme::active_tokens(ctx);
        let title = tx(s().error_title);
        let ok = tx(s().ok);
        let response = Dialog::new(&title)
            .primary_label(&ok)
            .no_secondary()
            .width(520.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("faseela-store-error")
                    .max_height(300.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.label(RichText::new(display_text(&message)).color(tokens.text));
                    });
            });
        if !response.closed() {
            self.error_dialog = Some(message);
        }
    }
}

impl StoreApp {
    /// Microsoft-Store-style navigation rail: icon + label items with a
    /// selected pill, mirrored to the reading-start side in RTL. Drawn by
    /// the store itself because `faseela_ui::Shell`'s sidebar footer is
    /// hardcoded English with no localization hook.
    fn nav_rail(&mut self, ui: &mut Ui, height: f32) {
        let tokens = theme::active_tokens(ui.ctx());
        let palette = Palette::from_tokens(tokens);
        let update_count = self
            .outdated
            .data
            .as_ref()
            .map_or(0, |updates| updates.len())
            + self
                .flatpak_updates
                .data
                .as_ref()
                .map_or(0, |updates| updates.len());
        let sections: [(Icon, &str, usize); 5] = [
            (Icon::App, s().home, 0),
            (Icon::Folder, s().categories, 0),
            (Icon::List, s().library, 0),
            (Icon::Download, s().updates, update_count),
            (Icon::Star, s().flathub, 0),
        ];
        let mut action: Option<UiAction> = None;

        // Rail background, separated from the page like the real store.
        let rail_rect = Rect::from_min_size(ui.cursor().min, vec2(RAIL_WIDTH, height));
        ui.painter().rect_filled(rail_rect, 0.0, palette.rail);
        let edge_x = if direction::is_rtl(ui) {
            rail_rect.min.x + 1.0
        } else {
            rail_rect.max.x - 1.0
        };
        ui.painter().line_segment(
            [pos2(edge_x, 0.0), pos2(edge_x, height)],
            Stroke::new(1.5, tokens.border),
        );

        ui.allocate_ui_with_layout(
            vec2(RAIL_WIDTH, height),
            Layout::top_down(Align::Center),
            |ui| {
                ui.add_space(14.0);
                // Faseela lockup: the approved gold-palm mark over the
                // store name, prominent at the top of the rail.
                let (rect, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
                mark::paint_mark(ui.painter(), rect);
                ui.add_space(7.0);
                ui.label(
                    RichText::new(tx(s().store_name))
                        .size(13.0)
                        .family(theme::semibold_family())
                        .color(tokens.text),
                );
                ui.add_space(18.0);
                for (index, (icon, label, badge)) in sections.into_iter().enumerate() {
                    if nav_item(
                        ui,
                        icon,
                        label,
                        badge,
                        self.selected == index
                            && self.detail.is_none()
                            && self.flatpak_detail.is_none(),
                        tokens,
                        palette,
                    ) {
                        action = Some(UiAction::SelectSection(index));
                    }
                    ui.add_space(4.0);
                }
                // Language and appearance toggles pinned near the bottom
                // (replacing the library shell's English footer). The
                // language item is labeled with the language it switches
                // to; switching also flips the layout direction.
                let used = ui.cursor().min.y - rail_rect.min.y;
                let spacer = (height - used - 162.0).max(8.0);
                ui.add_space(spacer);
                if nav_item(
                    ui,
                    Icon::Document,
                    s().other_language,
                    0,
                    false,
                    tokens,
                    palette,
                ) {
                    action = Some(UiAction::ToggleLanguage);
                }
                ui.add_space(4.0);
                if nav_item(
                    ui,
                    Icon::Settings,
                    s().appearance,
                    0,
                    false,
                    tokens,
                    palette,
                ) {
                    action = Some(UiAction::ToggleTheme);
                }
            },
        );

        if let Some(action) = action {
            let ctx = ui.ctx().clone();
            self.apply(&ctx, action);
        }
    }

    /// Top bar: section title at the reading start, a prominent centered
    /// search box like Microsoft Store, and a loading hint while searching.
    fn top_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut action: Option<UiAction> = None;

        let title = match self.selected {
            1 => s().categories,
            2 => s().library,
            3 => s().updates,
            4 => s().flathub,
            _ => s().home,
        };
        direction::horizontal(ui, |ui| {
            // Title at the reading start, search centred in the whole
            // bar, equal breathing room on both sides of the search box.
            let bar_width = ui.available_width();
            let title_width = 150.0;
            let search_width = (bar_width - title_width - 180.0).clamp(220.0, 560.0);
            start_column(ui, title_width, |ui| {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(tx(title))
                        .size(20.0)
                        .family(theme::semibold_family())
                        .color(tokens.text),
                );
            });
            let offset = ((bar_width - search_width) / 2.0 - title_width).max(12.0);
            ui.add_space(offset);
            let response = search_field(
                ui,
                "faseela-store-search",
                &mut self.search_query,
                s().search_hint,
                search_width,
                tokens,
                palette,
            );
            if response.changed() {
                if self.search_query.trim().chars().count() >= 2 {
                    self.search_debounce = Some(Instant::now());
                } else {
                    self.search_debounce = None;
                    if self.search_query.trim().is_empty() && self.home_view == HomeView::Results {
                        self.home_view = HomeView::Overview;
                    }
                }
            }
            if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                action = Some(UiAction::SearchNow);
            }
            if self.search.loading {
                let label = tx(s().searching);
                LoadingIndicator::new().label(&label).show(ui);
            }
        });

        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }
}

impl eframe::App for StoreApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.settings.apply(&ctx);
        self.drain(&ctx);
        // eframe autosaves on a frame after the interval; an idle store
        // would otherwise never save a language/theme toggle until the
        // next interaction or a clean exit.
        ctx.request_repaint_after(Duration::from_secs(6));

        // Debounced search while typing (Enter searches immediately).
        if let Some(since) = self.search_debounce {
            let elapsed = since.elapsed();
            if elapsed >= SEARCH_DEBOUNCE {
                self.search_debounce = None;
                let term = self.search_query.trim().to_owned();
                if term.chars().count() >= 2 {
                    if self.selected == Page::Flathub.section_index() {
                        if self.flatpak_term.as_deref() != Some(term.as_str()) {
                            self.flatpak_detail = None;
                            self.load_flatpak_catalog(&ctx, term);
                        }
                    } else if self.search_requested.as_deref() != Some(term.as_str()) {
                        self.do_search(&ctx, term);
                    }
                }
            } else {
                ctx.request_repaint_after(SEARCH_DEBOUNCE - elapsed);
            }
        }

        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let available = ui.available_size();
        ui.painter().rect_filled(ui.max_rect(), 0.0, palette.page);
        ui.set_min_size(available);

        direction::horizontal(ui, |ui| {
            self.nav_rail(ui, available.y);
            let content_width = ui.available_width().max(0.0);
            ui.allocate_ui_with_layout(
                vec2(content_width, available.y),
                Layout::top_down(direction::start_align(ui)),
                |ui| {
                    ui.add_space(14.0);
                    // Horizontal page padding, Microsoft Store style.
                    direction::horizontal(ui, |ui| {
                        ui.add_space(24.0);
                        let inner_width = (ui.available_width() - 24.0).max(0.0);
                        start_column(ui, inner_width, |ui| {
                            self.top_bar(ui);
                        });
                    });
                    ui.add_space(16.0);
                    let remaining = ui.available_height().max(0.0);
                    ui.allocate_ui_with_layout(
                        vec2(content_width, remaining),
                        Layout::top_down(direction::start_align(ui)),
                        |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("faseela-store-content")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    direction::horizontal(ui, |ui| {
                                        ui.add_space(24.0);
                                        let inner_width = (ui.available_width() - 24.0).max(0.0);
                                        start_column(ui, inner_width, |ui| {
                                            let selected = self.selected;
                                            self.content(ui, selected);
                                            ui.add_space(32.0);
                                        });
                                    });
                                });
                        },
                    );
                },
            );
        });

        self.dialogs(&ctx);
        self.toasts.show(&ctx);
    }

    /// Save settings/language promptly after a toggle, not just on a
    /// clean exit (eframe's default interval is 30s).
    fn auto_save_interval(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(SETTINGS_KEY, self.settings.encode());
        storage.set_string(LANGUAGE_KEY, self.lang.code().to_string());
    }
}

// ---------------------------------------------------------------------------
// Small shared pieces: cards, rows, states, and formatting helpers.
// ---------------------------------------------------------------------------

/// What a card/row asked for. `Install` is the card's primary action:
/// install on home cards, remove on installed rows.
enum CardAction {
    None,
    Open,
    Install,
}

/// The active language's string table.
fn s() -> &'static i18n::Strings {
    i18n::strings()
}

/// Display text in either language: word order fixed for egui's shaper,
/// letters logical (a no-op reordering for plain English).
fn tx(logical: &str) -> String {
    display_text(logical)
}

/// Group name in the active UI language (`name_en`/`name_ar` from
/// nawa, falling back to the canonical `name`), display-ordered.
fn group_name(group: &Group) -> String {
    display_text(group.display_name(i18n::current()))
}

/// Group description in the active UI language, display-ordered.
fn group_description(group: &Group) -> String {
    display_text(group.display_description(i18n::current()))
}

/// Presentation label for a nawa category slug (the recipe tree's
/// directory name, e.g. `browser`), in the active language. Unknown
/// slugs pass through verbatim — they are catalog data, and showing
/// the slug beats inventing a translation. Logical order; callers
/// apply `display_text`/`tx` when rendering.
fn category_label(slug: &str) -> &str {
    let strings = s();
    match slug {
        "base" => strings.cat_base,
        "boot" => strings.cat_boot,
        "browser" => strings.cat_browser,
        "cinnamon" => strings.cat_cinnamon,
        "containers" => strings.cat_containers,
        "creative" => strings.cat_creative,
        "desktop" => strings.cat_desktop,
        "development" => strings.cat_development,
        "devtools" => strings.cat_devtools,
        "flatpak" => strings.cat_flatpak,
        "games" => strings.cat_games,
        "graphics" => strings.cat_graphics,
        "greeter" => strings.cat_greeter,
        "internet" => strings.cat_internet,
        "libs" => strings.cat_libs,
        "mate" => strings.cat_mate,
        "media" => strings.cat_media,
        "messaging" => strings.cat_messaging,
        "multimedia" => strings.cat_multimedia,
        "net" => strings.cat_net,
        "networking" => strings.cat_networking,
        "office" => strings.cat_office,
        "peripherals" => strings.cat_peripherals,
        "security" => strings.cat_security,
        "system" => strings.cat_system,
        "toolchain" => strings.cat_toolchain,
        "tools" => strings.cat_tools,
        "xfce" => strings.cat_xfce,
        "xorg" => strings.cat_xorg,
        other => other,
    }
}

/// Substitute `{placeholder}` markers in a string-table template.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut filled = template.to_string();
    for (name, value) in values {
        filled = filled.replace(&format!("{{{name}}}"), value);
    }
    filled
}

/// A `{count}` template with its singular form for a count of one
/// (Arabic uses the same form, as before; English inflects).
fn counted(one: &str, many: &str, count: usize) -> String {
    let template = if count == 1 { one } else { many };
    fill(template, &[("count", &count.to_string())])
}

/// Navigation rail width, Microsoft Store style (icon over label).
const RAIL_WIDTH: f32 = 100.0;

/// Gap between cards in every row/grid, so all pages share one rhythm.
const CARD_GAP: f32 = 14.0;

/// How many card columns fit `width` at a minimum card width, capped so
/// desktop rows keep Microsoft Store density (~5–6 across).
fn grid_columns(width: f32, min_card: f32, max_columns: usize) -> usize {
    let fit = ((width + CARD_GAP) / (min_card + CARD_GAP)).floor() as usize;
    fit.clamp(1, max_columns.max(1))
}

/// Card width that makes `count` cards (or one full row of them, when
/// there are more than fit) span `width` exactly — no dead space at the
/// row end, whatever the window width or group size.
fn row_card_width(width: f32, count: usize, min_card: f32, max_columns: usize) -> f32 {
    let columns = grid_columns(width, min_card, max_columns);
    let visible = count.clamp(1, columns) as f32;
    ((width - CARD_GAP * (visible - 1.0)) / visible).max(120.0)
}

/// Microsoft-Store surface palette derived from the faseela-ui tokens:
/// light themes get a light-grey page with white cards, dark themes a
/// near-black page with raised grey cards — exactly how the real store
/// separates page and card in each mode.
#[derive(Clone, Copy)]
struct Palette {
    page: Color32,
    rail: Color32,
    card: Color32,
    card_hover: Color32,
    input: Color32,
}

impl Palette {
    fn from_tokens(tokens: ThemeTokens) -> Self {
        if luminance(tokens.background) > 0.5 {
            Self {
                page: tokens.surface,
                rail: tokens.background,
                card: tokens.elevated_surface,
                card_hover: tokens.background,
                input: tokens.elevated_surface,
            }
        } else {
            Self {
                page: tokens.background,
                rail: tokens.surface,
                card: tokens.surface,
                card_hover: tokens.elevated_surface,
                input: tokens.elevated_surface,
            }
        }
    }
}

fn luminance(color: Color32) -> f32 {
    (0.299 * f32::from(color.r()) + 0.587 * f32::from(color.g()) + 0.114 * f32::from(color.b()))
        / 255.0
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let channel = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t) as u8;
    Color32::from_rgb(
        channel(a.r(), b.r()),
        channel(a.g(), b.g()),
        channel(a.b(), b.b()),
    )
}

fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// Two-stop horizontal gradient with rounded corners (reading direction
/// aware: `start` paints at the reading-start edge). Built as a triangle
/// fan around the rounded perimeter, colored by x position.
fn paint_gradient(ui: &Ui, rect: Rect, radius: f32, start: Color32, end: Color32) {
    let rtl = direction::is_rtl(ui);
    let color_at = |x: f32| {
        let t = if rect.width() > 0.0 {
            ((x - rect.min.x) / rect.width()).clamp(0.0, 1.0)
        } else {
            0.0
        };
        if rtl {
            mix(end, start, t)
        } else {
            mix(start, end, t)
        }
    };
    let r = radius.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let corners = [
        (pos2(rect.max.x - r, rect.min.y + r), -90.0_f32),
        (pos2(rect.max.x - r, rect.max.y - r), 0.0),
        (pos2(rect.min.x + r, rect.max.y - r), 90.0),
        (pos2(rect.min.x + r, rect.min.y + r), 180.0),
    ];
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.center(), color_at(rect.center().x));
    let mut perimeter = Vec::new();
    for (center, start_deg) in corners {
        for step in 0..=6 {
            let angle = (start_deg + step as f32 * 15.0).to_radians();
            perimeter.push(pos2(center.x + r * angle.cos(), center.y + r * angle.sin()));
        }
    }
    for point in &perimeter {
        mesh.colored_vertex(*point, color_at(point.x));
    }
    for i in 0..perimeter.len() {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % perimeter.len()) as u32;
        mesh.add_triangle(0, a, b);
    }
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// One navigation-rail item: icon over label, selected pill, optional
/// count badge. Returns true when clicked.
fn nav_item(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    badge: usize,
    selected: bool,
    tokens: ThemeTokens,
    palette: Palette,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(RAIL_WIDTH - 16.0, 62.0), Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fill = if selected {
        mix(palette.rail, tokens.primary, 0.16)
    } else if response.hovered() {
        palette.card_hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 10.0, fill);
    if selected {
        // Accent bar on the reading-start edge, like Microsoft Store.
        let bar = if direction::is_rtl(ui) {
            Rect::from_min_size(
                pos2(rect.max.x - 3.0, rect.center().y - 12.0),
                vec2(3.0, 24.0),
            )
        } else {
            Rect::from_min_size(pos2(rect.min.x, rect.center().y - 12.0), vec2(3.0, 24.0))
        };
        ui.painter().rect_filled(bar, 1.5, tokens.primary);
    }
    let foreground = if selected {
        tokens.text
    } else {
        tokens.muted_text
    };
    let icon_rect =
        Rect::from_center_size(pos2(rect.center().x, rect.min.y + 22.0), vec2(22.0, 22.0));
    icon.paint(ui.painter(), icon_rect, foreground);
    if badge > 0 {
        let center = pos2(rect.center().x + 16.0, rect.min.y + 13.0);
        ui.painter().circle_filled(center, 9.0, tokens.primary);
        ui.painter().text(
            center,
            egui::Align2::CENTER_CENTER,
            badge.to_string(),
            egui::FontId::proportional(10.0),
            tokens.on_primary,
        );
    }
    ui.painter().text(
        pos2(rect.center().x, rect.min.y + 46.0),
        egui::Align2::CENTER_CENTER,
        tx(label),
        egui::FontId::new(11.5, theme::semibold_family()),
        foreground,
    );
    response.clicked()
}

/// Prominent rounded search box with a painted magnifier icon.
///
/// Replaces faseela-ui's `SearchField`, whose leading "⌕" glyph is missing
/// from IBM Plex and rendered as a tofu box.
fn search_field(
    ui: &mut Ui,
    id_salt: &str,
    text: &mut String,
    hint: &str,
    width: f32,
    tokens: ThemeTokens,
    palette: Palette,
) -> egui::Response {
    let height = 40.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let focused = ui.memory(|memory| memory.has_focus(egui::Id::unique(id_salt)));
    ui.painter().rect(
        rect,
        8.0,
        palette.input,
        Stroke::new(
            if focused { 1.5 } else { 1.0 },
            if focused {
                tokens.primary
            } else {
                tokens.control_border
            },
        ),
        egui::StrokeKind::Inside,
    );
    let rtl = direction::is_rtl(ui);
    let icon_center = if rtl {
        pos2(rect.max.x - 20.0, rect.center().y)
    } else {
        pos2(rect.min.x + 20.0, rect.center().y)
    };
    Icon::Search.paint(
        ui.painter(),
        Rect::from_center_size(icon_center, vec2(17.0, 17.0)),
        tokens.muted_text,
    );
    let edit_rect = if rtl {
        Rect::from_min_max(
            pos2(rect.min.x + 10.0, rect.min.y + 4.0),
            pos2(rect.max.x - 36.0, rect.max.y - 4.0),
        )
    } else {
        Rect::from_min_max(
            pos2(rect.min.x + 36.0, rect.min.y + 4.0),
            pos2(rect.max.x - 10.0, rect.max.y - 4.0),
        )
    };
    let hint_text = tx(hint);
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(edit_rect)
            .layout(direction::row(ui)),
        |ui| {
            ui.add(
                egui::TextEdit::singleline(text)
                    .id(egui::Id::unique(id_salt))
                    .frame(egui::Frame::NONE)
                    .align(if rtl {
                        egui::Align2::RIGHT_CENTER
                    } else {
                        egui::Align2::LEFT_CENTER
                    })
                    .hint_text(RichText::new(hint_text).color(tokens.muted_text))
                    .desired_width(edit_rect.width()),
            )
        },
    )
    .inner
}

/// Large page title, Microsoft Store style.
fn page_title(ui: &mut Ui, title: &str, tokens: ThemeTokens) {
    let width = ui.available_width();
    start_column(ui, width, |ui| {
        ui.label(
            RichText::new(title)
                .size(26.0)
                .family(theme::semibold_family())
                .color(tokens.text),
        );
    });
    ui.add_space(14.0);
}

/// Pill chip (category filter / dependency), selected = filled accent.
fn chip(ui: &mut Ui, label: &str, selected: bool, _tokens: ThemeTokens) -> bool {
    Button::new(label.to_owned())
        .variant(if selected {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Outline
        })
        .size(ControlSize::Small)
        .show(ui)
        .clicked()
}

/// Full-width white/raised panel with rounded corners and a soft border —
/// the Microsoft Store card surface for rows and detail sections.
fn panel<R>(ui: &mut Ui, palette: Palette, add: impl FnOnce(&mut Ui) -> R) -> R {
    let tokens = theme::active_tokens(ui.ctx());
    egui::Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0, tokens.border))
        .corner_radius(12.0)
        .inner_margin(egui::Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Featured hero banner, distributed across its full width: text block
/// on the reading side, the Faseela palm as large artwork on the other,
/// balanced padding, Microsoft Store proportions. Returns true when the
/// action is clicked.
fn hero_banner(ui: &mut Ui, group: &Group, tokens: ThemeTokens) -> bool {
    let width = ui.available_width();
    let height = 216.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    // Deep lapis into the theme primary: Faseela brand over macOS neutrals.
    let scoped = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    paint_gradient(
        &scoped,
        rect,
        16.0,
        mark::LAPIS,
        mix(tokens.primary, mark::LAPIS, 0.25),
    );
    let rtl = direction::is_rtl(ui);
    // Artwork side (trailing): soft gold discs behind a large palm, so
    // the banner reads as Faseela at a glance instead of empty gradient.
    let art_width = (width * 0.34).clamp(190.0, 380.0);
    let art_rect = if rtl {
        Rect::from_min_size(rect.min, vec2(art_width, height))
    } else {
        Rect::from_min_size(
            pos2(rect.max.x - art_width, rect.min.y),
            vec2(art_width, height),
        )
    };
    for (scale, alpha) in [(0.92, 30), (0.66, 44)] {
        painter.circle_filled(
            art_rect.center(),
            height * scale / 2.0,
            with_alpha(mark::GOLD, alpha),
        );
    }
    let palm_side = height * 0.86;
    mark::paint_palm(
        &painter,
        Rect::from_center_size(art_rect.center(), vec2(palm_side, palm_side)),
        mark::GOLD,
    );
    painter.rect_stroke(
        rect,
        16.0,
        Stroke::new(1.0, tokens.border),
        egui::StrokeKind::Inside,
    );

    // Text side (reading start), vertically distributed: eyebrow and
    // title up top, description in the middle, action pinned to the
    // bottom padding line.
    let count = group.mandatory.len() + group.r#default.len() + group.optional.len();
    let text_width = (width - art_width - 64.0).max(220.0);
    let text_rect = if rtl {
        Rect::from_min_size(
            pos2(rect.max.x - 32.0 - text_width, rect.min.y + 26.0),
            vec2(text_width, height - 52.0),
        )
    } else {
        Rect::from_min_size(
            pos2(rect.min.x + 32.0, rect.min.y + 26.0),
            vec2(text_width, height - 52.0),
        )
    };
    let mut clicked = false;
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::top_down(direction::start_align(ui))),
        |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(
                RichText::new(tx(s().featured_group))
                    .size(12.0)
                    .family(theme::semibold_family())
                    .color(mark::GOLD),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(group_name(group))
                    .size(34.0)
                    .family(theme::semibold_family())
                    .color(Color32::WHITE),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(group_description(group))
                    .size(15.0)
                    .color(with_alpha(Color32::WHITE, 220)),
            );
            ui.label(
                RichText::new(tx(&counted(
                    s().group_package_count_one,
                    s().group_package_count,
                    count,
                )))
                .small()
                .color(with_alpha(Color32::WHITE, 180)),
            );
            // Pin the action to the bottom of the text block.
            let spacer = (ui.available_height() - 42.0).max(14.0);
            ui.add_space(spacer);
            if Button::new(tx(s().view_group))
                .variant(ButtonVariant::Primary)
                .size(ControlSize::Large)
                .show(ui)
                .clicked()
            {
                clicked = true;
            }
        },
    );
    clicked
}

/// Hero-shaped placeholder while groups load (no invented featured app).
fn hero_placeholder(ui: &mut Ui, tokens: ThemeTokens, palette: Palette) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 216.0), Sense::hover());
    ui.painter().rect(
        rect,
        16.0,
        palette.card,
        Stroke::new(1.0, tokens.border),
        egui::StrokeKind::Inside,
    );
}

/// Category row header: big title at the reading start, "see all" at the
/// trailing edge. Returns true when "see all" is clicked.
fn row_header(ui: &mut Ui, group: &Group, tokens: ThemeTokens) -> bool {
    let mut clicked = false;
    direction::horizontal(ui, |ui| {
        let column_width = (ui.available_width() - 130.0).max(160.0);
        start_column(ui, column_width, |ui| {
            ui.label(
                RichText::new(group_name(group))
                    .size(20.0)
                    .family(theme::semibold_family())
                    .color(tokens.text),
            );
            if !group.display_description(i18n::current()).trim().is_empty() {
                ui.label(
                    RichText::new(group_description(group))
                        .small()
                        .color(tokens.muted_text),
                );
            }
        });
        ui.with_layout(direction::trailing(ui), |ui| {
            let chevron = if direction::is_rtl(ui) {
                Icon::ChevronLeft
            } else {
                Icon::ChevronRight
            };
            if Button::new(tx(s().view_all))
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Small)
                .icon_vector(chevron)
                .show(ui)
                .clicked()
            {
                clicked = true;
            }
        });
    });
    clicked
}

/// One screenshot-strip placeholder tile: gradient artwork with the app
/// tile centered. Clearly a placeholder, never a fake screenshot.
fn screenshot_placeholder(
    ui: &mut Ui,
    width: f32,
    height: f32,
    name: &str,
    index: usize,
    tokens: ThemeTokens,
    palette: Palette,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let (fill, _) = icon_colors(name, tokens);
    let scoped = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    paint_gradient(
        &scoped,
        rect,
        12.0,
        mix(palette.card, fill, 0.16 + 0.08 * index as f32),
        mix(palette.card, fill, 0.34 + 0.08 * index as f32),
    );
    ui.painter().rect_stroke(
        rect,
        12.0,
        Stroke::new(1.0, tokens.border),
        egui::StrokeKind::Inside,
    );
    let center = rect.center();
    let tile = Rect::from_center_size(center, vec2(64.0, 64.0));
    ui.painter().rect_filled(tile, 15.0, fill);
    Icon::Image.paint(ui.painter(), tile.shrink(16.0), Color32::WHITE);
}

/// A bounded, direction-aware column allocated at the current cursor.
///
/// This is the RTL-safe replacement for `ui.vertical(...)` inside a
/// `direction::horizontal` row (and for widgets such as `SearchField`,
/// `Checkbox`, and `EmptyState` that use `ui.vertical` internally).
/// `ui.vertical` creates a child whose rect is the whole *remaining*
/// available rect with `Align::Min`, so in an RTL row its contents are
/// placed at the left edge of the row instead of next to the cursor, and
/// the parent cursor then advances past that left edge — pushing every
/// following widget (buttons, version labels, badges) off the left side
/// of the window and stretching the enclosing card with them. Allocating
/// an explicit width here anchors the column at the reading-start cursor,
/// clamps it to the space actually left in the row, and aligns its
/// contents to the reading start (right in RTL, left in LTR), so nothing
/// can extend past the content bounds in either direction.
fn start_column<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let width = width.clamp(0.0, ui.available_width().max(0.0));
    let height = ui.available_height().clamp(0.0, 480.0);
    ui.allocate_ui_with_layout(
        vec2(width, height),
        Layout::top_down(direction::start_align(ui)),
        add,
    )
    .inner
}

/// Section title (plus optional caption) aligned to the reading start.
///
/// `SectionHeader` renders through `ui.vertical` (`Align::Min`), which
/// pins the title to the physical left edge in RTL; rendering the same
/// two labels in a [`start_column`] keeps them at the reading start.
fn section_header(ui: &mut Ui, title: &str, caption: Option<&str>, tokens: ThemeTokens) {
    let width = ui.available_width();
    start_column(ui, width, |ui| {
        ui.label(
            RichText::new(title)
                .size(19.0)
                .family(theme::semibold_family())
                .color(tokens.text),
        );
        if let Some(caption) = caption {
            ui.label(RichText::new(caption).small().color(tokens.muted_text));
        }
    });
}

/// Wrapped row layout that follows the interface direction.
fn wrap_layout(ui: &Ui) -> Layout {
    if direction::is_rtl(ui) {
        Layout::right_to_left(Align::Min).with_main_wrap(true)
    } else {
        Layout::left_to_right(Align::Min).with_main_wrap(true)
    }
}

fn loading_row(ui: &mut Ui, label: &str) {
    let label = tx(label);
    LoadingIndicator::new().label(&label).show(ui);
}

/// Honest error state with a retry button. Returns true when retry is hit.
fn error_state(ui: &mut Ui, title: &str, error: &NawaError) -> bool {
    error_state_text(ui, title, &error_detail(error, i18n::current()))
}

/// Error state from already-human detail text (flatpak failures).
fn error_state_text(ui: &mut Ui, title: &str, detail: &str) -> bool {
    let title = tx(title);
    let description = display_text(detail);
    let retry = tx(s().retry);
    // Boxed to the content width so EmptyState centers within it in RTL
    // instead of within the remaining-rect its vertical layout inherits.
    let width = ui.available_width();
    start_column(ui, width, |ui| {
        EmptyState::new(&title)
            .description(&description)
            .action(&retry)
            .show(ui)
            .inner
            .action_clicked
    })
}

/// User-facing error text: a localized wrapper saying what failed, then
/// nawa's own message, with its causes demoted to a secondary detail
/// section. `error` is already human text (see `nawa::NawaError`) — the
/// raw JSON error document never reaches this string.
fn user_error(wrapper: &str, error: &NawaError, lang: Lang) -> String {
    format!("{wrapper}\n\n{}", error_detail(error, lang))
}

/// nawa's message plus its causes as a secondary details section, for
/// surfaces whose localized wrapper is a separate title (error states).
/// The message and causes stay as nawa wrote them; only the heading is
/// localized.
fn error_detail(error: &NawaError, lang: Lang) -> String {
    let mut text = error.message().to_string();
    if !error.causes().is_empty() {
        text.push_str(&format!("\n\n{}:", lang.strings().details));
        for cause in error.causes() {
            text.push_str(&format!("\n• {cause}"));
        }
    }
    text
}

fn user_error_flatpak(wrapper: &str, error: &FlatpakError, lang: Lang) -> String {
    format!("{wrapper}\n\n{}", error_detail_flatpak(error, lang))
}

fn error_detail_flatpak(error: &FlatpakError, lang: Lang) -> String {
    let mut text = error.message().to_string();
    if !error.causes().is_empty() {
        text.push_str(&format!("\n\n{}:", lang.strings().details));
        for cause in error.causes() {
            text.push_str(&format!("\n• {cause}"));
        }
    }
    text
}

fn empty_state(ui: &mut Ui, title: &str, description: &str, action: Option<&str>) {
    let title = tx(title);
    let description = tx(description);
    let mut state = EmptyState::new(&title).description(&description);
    let action_label;
    if let Some(action) = action {
        action_label = tx(action);
        state = state.action(&action_label);
    }
    let width = ui.available_width();
    start_column(ui, width, |ui| {
        state.show(ui);
    });
}

/// Label/value fact row, e.g. "Version: 1.2-3".
fn info_row(ui: &mut Ui, label: &str, value: &str, tokens: ThemeTokens) {
    direction::horizontal(ui, |ui| {
        ui.label(
            RichText::new(tx(&format!("{label}:")))
                .family(theme::semibold_family())
                .color(tokens.muted_text),
        );
        ui.label(RichText::new(display_text(value)).color(tokens.text));
    });
}

fn version_rel(version: &impl Display, rel: &impl Display) -> String {
    format!("{version}-{rel}")
}

/// Human-readable size with localized units, logical order (for embedding
/// in a sentence that is then passed through `display_text` as a whole).
fn format_bytes_raw(bytes: u64) -> String {
    let units = i18n::current().units();
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", units[unit])
    } else if (value.fract()).abs() < 0.05 {
        format!("{value:.0} {}", units[unit])
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

/// Standalone display-ready size label.
#[allow(dead_code)]
fn format_bytes(bytes: u64) -> String {
    display_text(&format_bytes_raw(bytes))
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        truncated.push('…');
        truncated
    }
}

/// Reason text whether nawa reports it as `String` or `Option<String>`.
trait ReasonText {
    fn reason_text(&self) -> Option<&str>;
}

impl ReasonText for String {
    fn reason_text(&self) -> Option<&str> {
        if self.trim().is_empty() {
            None
        } else {
            Some(self)
        }
    }
}

impl ReasonText for Option<String> {
    fn reason_text(&self) -> Option<&str> {
        self.as_deref().filter(|reason| !reason.trim().is_empty())
    }
}

/// Localized label (logical order) for a nawa install reason; unknown
/// values pass through. Callers apply `display_text`/`ar` when rendering.
fn reason_label(reason: &str) -> &str {
    match reason {
        "explicit" => s().reason_explicit,
        "dependency" => s().reason_dependency,
        "group" => s().reason_group,
        other => other,
    }
}

/// Localized label for a plan row's action; unknown values pass through.
fn plan_action_label(action: &str) -> String {
    match action {
        "install" => tx(s().install),
        "upgrade" => tx(s().upgrade),
        "remove" => tx(s().remove),
        other => display_text(other),
    }
}

/// Mandatory + default + optional group packages, de-duplicated in order,
/// each tagged with its localized kind label.
fn group_packages(group: &Group) -> Vec<(String, &'static str)> {
    let mut seen = HashSet::new();
    let mut packages = Vec::new();
    for (names, kind) in [
        (&group.mandatory, s().kind_mandatory),
        (&group.r#default, s().kind_default),
        (&group.optional, s().kind_optional),
    ] {
        for name in names {
            if seen.insert(name.clone()) {
                packages.push((name.clone(), kind));
            }
        }
    }
    packages
}

/// Deterministic tile colors for a package name.
fn icon_colors(name: &str, tokens: ThemeTokens) -> (Color32, Color32) {
    let palette = [
        (tokens.primary, tokens.on_primary),
        (tokens.secondary, tokens.on_secondary),
        (tokens.accent, tokens.on_accent),
        (tokens.success, tokens.on_success),
        (tokens.warning, tokens.on_warning),
    ];
    let hash = name
        .bytes()
        .fold(0usize, |acc, byte| acc.wrapping_mul(31) + byte as usize);
    palette[hash % palette.len()]
}

/// Colored rounded-square app tile with the package's initial, the way
/// store cards show an app icon before real catalog icons exist.
fn package_icon(ui: &mut Ui, size: f32, name: &str, tokens: ThemeTokens) {
    let (fill, foreground) = icon_colors(name, tokens);
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    // Soft gradient tile instead of a flat square.
    let scoped = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    paint_gradient(
        &scoped,
        rect,
        size * 0.24,
        mix(fill, Color32::WHITE, 0.18),
        fill,
    );
    ui.painter().rect_stroke(
        rect,
        size * 0.24,
        Stroke::new(1.0, with_alpha(Color32::BLACK, 18)),
        egui::StrokeKind::Inside,
    );
    let initial = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_owned());
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initial,
        egui::FontId::new(size * 0.44, theme::semibold_family()),
        foreground,
    );
}

/// Fixed-size clickable Microsoft-Store card: white/raised surface,
/// rounded corners, soft border, and hover elevation (shadow + lighter
/// fill). The surface is allocated first so buttons drawn inside it win
/// their own clicks, while clicks elsewhere open the package.
fn fixed_card<R>(
    ui: &mut Ui,
    width: f32,
    height: f32,
    tokens: ThemeTokens,
    palette: Palette,
    add: impl FnOnce(&mut Ui) -> R,
) -> (bool, R) {
    let align = direction::start_align(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        // Hover elevation shadow.
        let shadow = rect.translate(vec2(0.0, 4.0));
        ui.painter()
            .rect_filled(shadow, 12.0, with_alpha(Color32::BLACK, 36));
    }
    let fill = if response.hovered() {
        palette.card_hover
    } else {
        palette.card
    };
    ui.painter().rect(
        rect,
        12.0,
        fill,
        Stroke::new(1.0, tokens.border),
        egui::StrokeKind::Inside,
    );
    // A detached child Ui: scope_builder would advance the parent
    // layout cursor a second time and stagger wrapped grid rows.
    let mut child = egui::Ui::new(
        ui.ctx().clone(),
        ui.scope_id()
            .with(("faseela-store-card", rect.min.x as i32, rect.min.y as i32)),
        egui::UiBuilder::new()
            .max_rect(rect.shrink(16.0))
            .layout(Layout::top_down(align)),
    );
    child.set_clip_rect(rect);
    // Card text is not selectable: selectable labels sense
    // click-and-drag and swallow the card's own click, so clicking
    // a card title did nothing (GUI 48990939900).
    child.style_mut().interaction.selectable_labels = false;
    child.set_width(width - 32.0);
    // Explicit add_space calls provide the rhythm; default item spacing
    // would push content past the fixed height.
    child.spacing_mut().item_spacing.y = 0.0;
    let inner = add(&mut child);
    (response.clicked(), inner)
}

/// Bottom line of an app card: "Free" (or installed state) at the
/// reading start, like Microsoft Store's price row — real state only,
/// never an invented rating.
fn card_price_line(ui: &mut Ui, installed: bool, tokens: ThemeTokens) {
    direction::horizontal(ui, |ui| {
        if installed {
            let label = tx(s().installed_state);
            Badge::new(&label, BadgeTone::Success).show(ui);
        } else {
            ui.label(
                RichText::new(tx(s().free))
                    .size(13.0)
                    .family(theme::semibold_family())
                    .color(tokens.text),
            );
        }
    });
}

/// Category card for the Apps grid. Returns true when clicked.
fn group_card(
    ui: &mut Ui,
    width: f32,
    group: &Group,
    tokens: ThemeTokens,
    palette: Palette,
) -> bool {
    let count = group.mandatory.len() + group.r#default.len() + group.optional.len();
    let (clicked, button_clicked) = fixed_card(ui, width, 196.0, tokens, palette, |ui| {
        direction::horizontal(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
            let scoped = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            paint_gradient(
                &scoped,
                rect,
                13.0,
                mix(tokens.primary, Color32::WHITE, 0.22),
                tokens.primary,
            );
            Icon::Folder.paint(ui.painter(), rect.shrink(13.0), tokens.on_primary);
            ui.add_space(4.0);
            ui.label(
                RichText::new(display_text(&truncate(
                    group.display_name(i18n::current()),
                    26,
                )))
                .size(16.0)
                .family(theme::semibold_family())
                .color(tokens.text),
            );
        });
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 30.0),
            Layout::top_down(direction::start_align(ui)),
            |ui| {
                ui.label(
                    RichText::new(display_text(&truncate(
                        group.display_description(i18n::current()),
                        90,
                    )))
                    .small()
                    .color(tokens.muted_text),
                );
            },
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(tx(&counted(
                s().package_count_one,
                s().package_count,
                count,
            )))
            .small()
            .color(tokens.muted_text),
        );
        let spacer = (ui.available_height() - 34.0).max(8.0);
        ui.add_space(spacer);
        Button::new(tx(s().view_packages))
            .variant(ButtonVariant::Outline)
            .size(ControlSize::Small)
            .full_width()
            .show(ui)
            .clicked()
    });
    clicked || button_clicked
}

/// Card primary action: "Open" when installed, "Install" otherwise.
fn card_action_button(ui: &mut Ui, installed: bool, busy: bool) -> CardAction {
    if installed {
        if Button::new(tx(s().open))
            .variant(ButtonVariant::Outline)
            .size(ControlSize::Small)
            .full_width()
            .show(ui)
            .clicked()
        {
            CardAction::Open
        } else {
            CardAction::None
        }
    } else if Button::new(tx(s().install))
        .variant(ButtonVariant::Primary)
        .size(ControlSize::Small)
        .icon_vector(Icon::Download)
        .enabled(!busy)
        .full_width()
        .show(ui)
        .clicked()
    {
        CardAction::Install
    } else {
        CardAction::None
    }
}

/// Search-result app card, Microsoft Store style: icon tile, name,
/// category/summary line, version, price/state line, action button.
fn search_card(
    ui: &mut Ui,
    width: f32,
    result: &SearchResult,
    busy: bool,
    tokens: ThemeTokens,
    palette: Palette,
) -> CardAction {
    let (clicked, button) = fixed_card(ui, width, 252.0, tokens, palette, |ui| {
        if width > 330.0 {
            // Wide card (short row stretched): distribute horizontally —
            // icon, text column, action pinned to the trailing bottom.
            let mut action = CardAction::None;
            direction::horizontal(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                package_icon(ui, 72.0, &result.name, tokens);
                ui.add_space(16.0);
                let column_width = (ui.available_width() - 170.0).max(160.0);
                start_column(ui, column_width, |ui| {
                    ui.label(
                        RichText::new(truncate(&result.name, 40))
                            .size(19.0)
                            .family(theme::semibold_family())
                            .color(tokens.text),
                    );
                    ui.add_space(6.0);
                    let line = if result.summary.trim().is_empty() {
                        result
                            .category
                            .as_deref()
                            .map(category_label)
                            .unwrap_or_default()
                            .to_owned()
                    } else {
                        truncate(&result.summary, 110)
                    };
                    ui.label(RichText::new(display_text(&line)).color(tokens.muted_text));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(version_rel(&result.version, &result.rel))
                            .small()
                            .color(tokens.muted_text),
                    );
                    ui.add_space(10.0);
                    card_price_line(ui, result.installed, tokens);
                });
                ui.with_layout(direction::trailing(ui), |ui| {
                    start_column(ui, 150.0, |ui| {
                        // Card inner height 252-32, button 34.
                        ui.add_space(252.0 - 32.0 - 34.0);
                        action = card_action_button(ui, result.installed, busy);
                    });
                });
            });
            return action;
        }
        package_icon(ui, 58.0, &result.name, tokens);
        ui.add_space(10.0);
        ui.label(
            RichText::new(truncate(&result.name, 24))
                .size(15.5)
                .family(theme::semibold_family())
                .color(tokens.text),
        );
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 30.0),
            Layout::top_down(direction::start_align(ui)),
            |ui| {
                let line = if result.summary.trim().is_empty() {
                    result
                        .category
                        .as_deref()
                        .map(category_label)
                        .unwrap_or_default()
                        .to_owned()
                } else {
                    truncate(&result.summary, 72)
                };
                ui.label(
                    RichText::new(display_text(&line))
                        .small()
                        .color(tokens.muted_text),
                );
            },
        );
        ui.label(
            RichText::new(version_rel(&result.version, &result.rel))
                .small()
                .color(tokens.muted_text),
        );
        ui.add_space(8.0);
        card_price_line(ui, result.installed, tokens);
        let spacer = (ui.available_height() - 34.0).max(10.0);
        ui.add_space(spacer);
        card_action_button(ui, result.installed, busy)
    });
    match button {
        CardAction::None if clicked => CardAction::Open,
        other => other,
    }
}

/// Category-row app card without summary data: icon tile, name, kind,
/// price/state line, action button.
#[allow(clippy::too_many_arguments)]
fn group_package_card(
    ui: &mut Ui,
    width: f32,
    name: &str,
    kind: &str,
    installed: bool,
    busy: bool,
    tokens: ThemeTokens,
    palette: Palette,
) -> CardAction {
    let (clicked, button) = fixed_card(ui, width, 228.0, tokens, palette, |ui| {
        if width > 330.0 {
            // Wide card (short row stretched): distribute horizontally.
            let mut action = CardAction::None;
            direction::horizontal(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                package_icon(ui, 72.0, name, tokens);
                ui.add_space(16.0);
                let column_width = (ui.available_width() - 170.0).max(160.0);
                start_column(ui, column_width, |ui| {
                    ui.label(
                        RichText::new(truncate(name, 40))
                            .size(19.0)
                            .family(theme::semibold_family())
                            .color(tokens.text),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(tx(&fill(s().package_kind, &[("kind", kind)])))
                            .color(tokens.muted_text),
                    );
                    ui.add_space(12.0);
                    card_price_line(ui, installed, tokens);
                });
                ui.with_layout(direction::trailing(ui), |ui| {
                    start_column(ui, 150.0, |ui| {
                        // Card inner height 228-32, button 34.
                        ui.add_space(228.0 - 32.0 - 34.0);
                        action = card_action_button(ui, installed, busy);
                    });
                });
            });
            return action;
        }
        package_icon(ui, 56.0, name, tokens);
        ui.add_space(12.0);
        ui.label(
            RichText::new(truncate(name, 22))
                .size(15.5)
                .family(theme::semibold_family())
                .color(tokens.text),
        );
        ui.label(
            RichText::new(tx(&fill(s().package_kind, &[("kind", kind)])))
                .small()
                .color(tokens.muted_text),
        );
        ui.add_space(10.0);
        card_price_line(ui, installed, tokens);
        let spacer = (ui.available_height() - 34.0).max(12.0);
        ui.add_space(spacer);
        if installed {
            if Button::new(tx(s().open))
                .variant(ButtonVariant::Outline)
                .size(ControlSize::Small)
                .full_width()
                .show(ui)
                .clicked()
            {
                CardAction::Open
            } else {
                CardAction::None
            }
        } else if Button::new(tx(s().install))
            .variant(ButtonVariant::Primary)
            .size(ControlSize::Small)
            .icon_vector(Icon::Download)
            .enabled(!busy)
            .full_width()
            .show(ui)
            .clicked()
        {
            CardAction::Install
        } else {
            CardAction::None
        }
    });
    match button {
        CardAction::None if clicked => CardAction::Open,
        other => other,
    }
}

/// Installed package row (library). `CardAction::Install` means "remove".
fn installed_row(
    ui: &mut Ui,
    package: &InstalledPackage,
    busy: bool,
    tokens: ThemeTokens,
    palette: Palette,
) -> CardAction {
    let mut action = CardAction::None;
    panel(ui, palette, |ui| {
        direction::horizontal(ui, |ui| {
            package_icon(ui, 48.0, &package.name, tokens);
            ui.add_space(4.0);
            // Bounded name/meta column, reserving room for the reason
            // badge and the trailing buttons so they stay on-screen.
            let column_width = (ui.available_width() - 330.0).max(140.0);
            start_column(ui, column_width, |ui| {
                let name_response = ui.add(
                    egui::Label::new(
                        RichText::new(&package.name)
                            .size(15.0)
                            .family(theme::semibold_family())
                            .color(tokens.text),
                    )
                    .selectable(false)
                    .sense(Sense::click()),
                );
                if name_response.clicked() {
                    action = CardAction::Open;
                }
                let mut meta = version_rel(&package.version, &package.rel);
                if let Some(size) = package.size {
                    meta = format!("{meta} · {}", format_bytes_raw(size));
                }
                ui.label(
                    RichText::new(display_text(&meta))
                        .small()
                        .color(tokens.muted_text),
                );
            });
            if let Some(reason) = package.reason.reason_text() {
                let label = tx(reason_label(reason));
                Badge::new(&label, BadgeTone::Neutral).show(ui);
            }
            ui.with_layout(direction::trailing(ui), |ui| {
                if Button::new(tx(s().remove))
                    .variant(ButtonVariant::Destructive)
                    .size(ControlSize::Small)
                    .icon_vector(Icon::Trash)
                    .enabled(!busy)
                    .show(ui)
                    .clicked()
                {
                    action = CardAction::Install;
                }
                if Button::new(tx(s().open))
                    .variant(ButtonVariant::Outline)
                    .size(ControlSize::Small)
                    .show(ui)
                    .clicked()
                {
                    action = CardAction::Open;
                }
            });
        });
    });
    action
}

/// Flathub catalog card: same rhythm as `search_card`, with the source
/// labeled on the card so Flathub apps never masquerade as repo apps.
fn flatpak_card(
    ui: &mut Ui,
    width: f32,
    app: &FlatpakApp,
    busy: bool,
    tokens: ThemeTokens,
    palette: Palette,
) -> CardAction {
    let (clicked, button) = fixed_card(ui, width, 252.0, tokens, palette, |ui| {
        package_icon(ui, 58.0, &app.name, tokens);
        ui.add_space(10.0);
        ui.label(
            RichText::new(display_text(&truncate(&app.name, 24)))
                .size(15.5)
                .family(theme::semibold_family())
                .color(tokens.text),
        );
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 30.0),
            Layout::top_down(direction::start_align(ui)),
            |ui| {
                ui.label(
                    RichText::new(display_text(&truncate(&app.summary, 72)))
                        .small()
                        .color(tokens.muted_text),
                );
            },
        );
        direction::horizontal(ui, |ui| {
            ui.label(RichText::new(&app.version).small().color(tokens.muted_text));
            let label = tx(s().flathub_source);
            Badge::new(&label, BadgeTone::Neutral).show(ui);
        });
        ui.add_space(8.0);
        card_price_line(ui, app.installed, tokens);
        let spacer = (ui.available_height() - 34.0).max(10.0);
        ui.add_space(spacer);
        card_action_button(ui, app.installed, busy)
    });
    match button {
        CardAction::None if clicked => CardAction::Open,
        other => other,
    }
}

/// Installed Flathub row (library). `CardAction::Install` means "remove".
fn flatpak_row(
    ui: &mut Ui,
    app: &FlatpakApp,
    busy: bool,
    tokens: ThemeTokens,
    palette: Palette,
) -> CardAction {
    let mut action = CardAction::None;
    panel(ui, palette, |ui| {
        direction::horizontal(ui, |ui| {
            package_icon(ui, 48.0, &app.name, tokens);
            ui.add_space(4.0);
            let column_width = (ui.available_width() - 330.0).max(140.0);
            start_column(ui, column_width, |ui| {
                let name_response = ui.add(
                    egui::Label::new(
                        RichText::new(display_text(&app.name))
                            .size(15.0)
                            .family(theme::semibold_family())
                            .color(tokens.text),
                    )
                    .selectable(false)
                    .sense(Sense::click()),
                );
                if name_response.clicked() {
                    action = CardAction::Open;
                }
                let mut meta = app.version.clone();
                if let Some(size) = &app.size {
                    meta = format!("{meta} · {size}");
                }
                ui.label(
                    RichText::new(display_text(&meta))
                        .small()
                        .color(tokens.muted_text),
                );
            });
            let label = tx(s().flathub_source);
            Badge::new(&label, BadgeTone::Neutral).show(ui);
            ui.with_layout(direction::trailing(ui), |ui| {
                if Button::new(tx(s().remove))
                    .variant(ButtonVariant::Destructive)
                    .size(ControlSize::Small)
                    .icon_vector(Icon::Trash)
                    .enabled(!busy)
                    .show(ui)
                    .clicked()
                {
                    action = CardAction::Install;
                }
                if Button::new(tx(s().open))
                    .variant(ButtonVariant::Outline)
                    .size(ControlSize::Small)
                    .show(ui)
                    .clicked()
                {
                    action = CardAction::Open;
                }
            });
        });
    });
    action
}

#[cfg(test)]
mod layout_tests {
    use super::{
        CARD_GAP, Lang, category_label, error_detail, grid_columns, row_card_width, user_error,
    };

    #[test]
    fn columns_follow_width_with_store_density() {
        // Desktop content width (~1036 at the default 1180 window):
        // five cards across; narrower window drops to three.
        assert_eq!(grid_columns(1036.0, 188.0, 6), 5);
        assert_eq!(grid_columns(752.0, 188.0, 6), 3);
        assert_eq!(grid_columns(1400.0, 188.0, 6), 6);
        assert_eq!(grid_columns(300.0, 188.0, 6), 1);
    }

    #[test]
    fn rows_span_full_width_without_dead_space() {
        for (width, count) in [
            (1036.0, 2),
            (1036.0, 5),
            (1036.0, 14),
            (752.0, 3),
            (752.0, 1),
        ] {
            let card = row_card_width(width, count, 188.0, 6);
            let visible = count.min(grid_columns(width, 188.0, 6)) as f32;
            let spanned = card * visible + CARD_GAP * (visible - 1.0);
            assert!(
                (spanned - width).abs() < 0.01,
                "width={width} count={count} spanned={spanned}"
            );
        }
    }

    #[test]
    fn category_labels_follow_the_ui_language() {
        // Known slugs localize; the table is process-global, so set
        // each language explicitly and restore Arabic afterwards.
        crate::i18n::set_current(Lang::English);
        assert_eq!(category_label("internet"), "Internet");
        assert_eq!(category_label("browser"), "Browsers");
        assert_eq!(category_label("multimedia"), "Multimedia");
        crate::i18n::set_current(Lang::Arabic);
        assert_eq!(category_label("internet"), "الإنترنت");
        assert_eq!(category_label("browser"), "المتصفحات");
        // Unknown slugs are catalog data and pass through verbatim.
        assert_eq!(category_label("some-new-dir"), "some-new-dir");
    }

    #[test]
    fn user_error_wraps_nawa_message_in_arabic_without_raw_json() {
        // The exact document real nawa emits (sorted keys), which used to
        // reach the user verbatim.
        let error = crate::nawa::parse_error(
            "{\"error\":{\"causes\":[\"disk full\"],\"message\":\"install curl\"},\"schema\":1}",
            None,
            Some(1),
        );
        let shown = user_error("فشل التثبيت.", &error, Lang::Arabic);
        assert!(shown.starts_with("فشل التثبيت."), "{shown}");
        assert!(shown.contains("install curl"), "{shown}");
        assert!(shown.contains("التفاصيل:"), "{shown}");
        assert!(shown.contains("disk full"), "{shown}");
        for raw in [
            "{",
            "}",
            "\"schema\"",
            "\"error\"",
            "\"causes\"",
            "\"message\"",
        ] {
            assert!(!shown.contains(raw), "raw JSON {raw} leaked: {shown}");
        }

        // Error states carry the Arabic wrapper as their title; the
        // detail under it is the same human text without the wrapper.
        let detail = error_detail(&error, Lang::Arabic);
        assert!(detail.starts_with("install curl"), "{detail}");
        assert!(!detail.contains('{'), "{detail}");
    }

    #[test]
    fn user_error_without_causes_has_no_detail_section() {
        let error = crate::nawa::parse_error("pkexec: authorization failed\n", None, Some(126));
        let shown = user_error("فشلت الإزالة.", &error, Lang::Arabic);
        assert_eq!(shown, "فشلت الإزالة.\n\npkexec: authorization failed");
    }

    #[test]
    fn user_error_wraps_nawa_message_in_english_without_raw_json() {
        let error = crate::nawa::parse_error(
            "{\"error\":{\"causes\":[\"disk full\"],\"message\":\"install curl\"},\"schema\":1}",
            None,
            Some(1),
        );
        let wrapper = format!("{}.", Lang::English.strings().install_failure);
        let shown = user_error(&wrapper, &error, Lang::English);
        assert!(shown.starts_with("Installation failed."), "{shown}");
        assert!(shown.contains("install curl"), "{shown}");
        assert!(shown.contains("Details:"), "{shown}");
        assert!(shown.contains("disk full"), "{shown}");
        for raw in [
            "{",
            "}",
            "\"schema\"",
            "\"error\"",
            "\"causes\"",
            "\"message\"",
        ] {
            assert!(!shown.contains(raw), "raw JSON {raw} leaked: {shown}");
        }
    }

    #[test]
    #[allow(deprecated)] // CentralPanel::show_inside in egui 0.37
    fn card_click_on_title_label_opens_card() {
        // GUI 48990939900: the driver clicked the "make" card title
        // and the detail page never opened. Card labels must not
        // swallow the card's click.
        use super::{Palette, fixed_card, theme};
        use faseela_ui::egui::{
            self, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, RichText, pos2, vec2,
        };
        let ctx = egui::Context::default();
        let tokens = theme::active_tokens(&ctx);
        let palette = Palette::from_tokens(tokens);
        let mut clicked = false;
        let mut frame = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show_inside(ui, |ui| {
                    let (card_clicked, ()) = fixed_card(ui, 200.0, 252.0, tokens, palette, |ui| {
                        ui.label(RichText::new("make").size(15.5));
                        ui.label("GNU Make utility to maintain groups of programs");
                    });
                    clicked = card_clicked;
                });
            });
            output.textures_delta.clear();
        };
        // CentralPanel default frame margin is 8; card content starts
        // at 8+16=24, so (40, 32) sits on the "make" title glyphs.
        let at = Pos2::new(40.0, 32.0);
        frame(vec![Event::PointerMoved(at)]);
        frame(vec![Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        }]);
        frame(vec![Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
        assert!(
            clicked,
            "click on card title did not register as card click"
        );
    }
}
