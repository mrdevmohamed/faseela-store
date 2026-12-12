//! Faseela Store user interface.
//!
//! Arabic RTL is the primary interface. Every `nawa` call runs on a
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
    egui::{self, Align, Layout, RichText, Sense, Ui, vec2},
    prelude::*,
    text::display_text,
    theme,
    widgets::LoadingIndicator,
};

use crate::nawa::{
    Action, Client, Group, InstalledPackage, PackageInfo, Plan, Progress, SearchResult, Update,
};

const SETTINGS_KEY: &str = "faseela-store-settings";
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(500);
const MAX_ROWS: usize = 200;
const MAX_GROUP_PACKAGES: usize = 300;

/// Which shell section to open first (from `--page`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Home,
    Installed,
    Updates,
}

impl Page {
    fn section_index(self) -> usize {
        match self {
            Page::Home => 0,
            Page::Installed => 1,
            Page::Updates => 2,
        }
    }
}

/// Command-line options, parsed in `main` for screenshots and testing.
#[derive(Clone, Debug, Default)]
pub struct CliArgs {
    pub page: Page,
    pub theme: Option<ThemePreset>,
    pub package: Option<String>,
    pub search: Option<String>,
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

    /// Imperative label for buttons: تثبيت / إزالة / تحديث.
    fn verb(self) -> &'static str {
        match self {
            OwnAction::Install => "تثبيت",
            OwnAction::Remove => "إزالة",
            OwnAction::Upgrade => "تحديث",
        }
    }

    fn confirm_title(self) -> &'static str {
        match self {
            OwnAction::Install => "تأكيد التثبيت",
            OwnAction::Remove => "تأكيد الإزالة",
            OwnAction::Upgrade => "تأكيد التحديث",
        }
    }

    fn running_title(self) -> &'static str {
        match self {
            OwnAction::Install => "جارٍ التثبيت",
            OwnAction::Remove => "جارٍ الإزالة",
            OwnAction::Upgrade => "جارٍ التحديث",
        }
    }

    fn success_title(self) -> &'static str {
        match self {
            OwnAction::Install => "تم التثبيت بنجاح",
            OwnAction::Remove => "تمت الإزالة بنجاح",
            OwnAction::Upgrade => "تم التحديث بنجاح",
        }
    }

    fn failure_title(self) -> &'static str {
        match self {
            OwnAction::Install => "فشل التثبيت",
            OwnAction::Remove => "فشلت الإزالة",
            OwnAction::Upgrade => "فشل التحديث",
        }
    }
}

/// One asynchronously loaded value: last good data, plus loading/error.
struct Resource<T> {
    data: Option<T>,
    loading: bool,
    error: Option<String>,
}

impl<T> Default for Resource<T> {
    fn default() -> Self {
        Self {
            data: None,
            loading: false,
            error: None,
        }
    }
}

impl<T> Resource<T> {
    fn begin(&mut self) {
        self.loading = true;
        self.error = None;
    }

    fn finish(&mut self, result: Result<T, String>) {
        self.loading = false;
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.error = None;
            }
            Err(message) => self.error = Some(message),
        }
    }
}

/// Messages from worker threads to the UI thread.
enum Msg {
    Groups(Result<Vec<Group>, String>),
    Search {
        term: String,
        result: Result<Vec<SearchResult>, String>,
    },
    Info {
        name: String,
        result: Result<PackageInfo, String>,
    },
    Installed(Result<Vec<InstalledPackage>, String>),
    Outdated(Result<Vec<Update>, String>),
    Plan {
        action: OwnAction,
        names: Vec<String>,
        result: Result<Plan, String>,
    },
    Progress(Progress),
    RunDone {
        action: OwnAction,
        names: Vec<String>,
        result: Result<(), String>,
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
    error: Option<String>,
}

/// A plan waiting for the user's confirmation in a dialog.
struct PendingPlan {
    action: OwnAction,
    names: Vec<String>,
    plan: Plan,
}

/// A confirmed plan currently executing, shown in a progress dialog.
struct Running {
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
    SearchNow,
    RetryGroups,
    RetrySearch,
    RetryInstalled,
    RefreshInstalled,
    RetryOutdated,
    RefreshOutdated,
}

pub struct StoreApp {
    shell: ShellState,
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
        let mut shell = ShellState::with_selected(args.page.section_index());
        shell.settings = settings;

        let mut app = Self {
            shell,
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
            plan_loading: None,
            pending_plan: None,
            running: None,
            error_dialog: None,
        };

        let ctx = cc.egui_ctx.clone();
        app.load_groups(&ctx);
        app.load_installed(&ctx);
        app.load_outdated(&ctx);
        if let Some(term) = args.search {
            app.do_search(&ctx, term);
        }
        if let Some(package) = args.package {
            app.open_detail(&ctx, package);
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

    fn do_search(&mut self, ctx: &egui::Context, term: String) {
        self.home_view = HomeView::Results;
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
            section: self.shell.selected,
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
                            Err(message) => detail.error = Some(message),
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
                        Err(message) => {
                            // Stored in logical order; the error dialog
                            // applies display_text when rendering.
                            self.error_dialog = Some(format!(
                                "تعذّر إعداد خطة التنفيذ. لم يتغيّر شيء على الجهاز.\n\n{message}"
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
                                Toast::new(ToastTone::Success, ar(action.success_title()))
                                    .message(ar(&names.join("، "))),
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
                        Err(message) => {
                            self.toasts
                                .push(Toast::new(ToastTone::Error, ar(action.failure_title())));
                            self.error_dialog = Some(message);
                            self.load_installed(ctx);
                            self.load_outdated(ctx);
                        }
                    }
                }
            }
        }
    }

    fn apply(&mut self, ctx: &egui::Context, action: UiAction) {
        match action {
            UiAction::OpenDetail(name) => self.open_detail(ctx, name),
            UiAction::Back => self.detail = None,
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
            UiAction::SearchNow => {
                self.search_debounce = None;
                let term = self.search_query.trim().to_owned();
                self.do_search(ctx, term);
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
        if self.detail.is_some() {
            self.detail_page(ui);
            return;
        }
        match selected {
            1 => self.installed_page(ui),
            2 => self.updates_page(ui),
            _ => self.home_page(ui),
        }
    }

    fn home_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let mut action: Option<UiAction> = None;

        // Search row: field plus an explicit button; Enter also searches.
        let field_width = (ui.available_width() - 150.0).clamp(200.0, 540.0);
        let hint = ar("ابحث عن حزمة…");
        direction::horizontal(ui, |ui| {
            // Boxed to its field width: SearchField's internal vertical
            // layout would otherwise pin it to the row's left edge in RTL
            // and push the search button off-screen.
            let response = start_column(ui, field_width, |ui| {
                SearchField::new(&mut self.search_query)
                    .hint(&hint)
                    .width(field_width)
                    .show(ui)
            });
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
            if Button::new(ar("بحث"))
                .variant(ButtonVariant::Primary)
                .icon_vector(Icon::Search)
                .show(ui)
                .clicked()
            {
                action = Some(UiAction::SearchNow);
            }
            if self.search.loading {
                let label = ar("جارٍ البحث…");
                LoadingIndicator::new().label(&label).show(ui);
            }
        });
        ui.add_space(10.0);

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

        // Category chips: الكل returns to the groups overview; a group chip
        // lists that group's packages.
        if let Some(groups) = &groups {
            ui.with_layout(wrap_layout(ui), |ui| {
                if Button::new(ar("الكل"))
                    .variant(ButtonVariant::Outline)
                    .size(ControlSize::Small)
                    .selected(self.home_view == HomeView::Overview)
                    .show(ui)
                    .clicked()
                {
                    action = Some(UiAction::SelectGroup(None));
                }
                for (index, group) in groups.iter().enumerate() {
                    if Button::new(display_text(&group.name))
                        .variant(ButtonVariant::Outline)
                        .size(ControlSize::Small)
                        .selected(self.home_view == HomeView::Group(index))
                        .show(ui)
                        .clicked()
                    {
                        action = Some(UiAction::SelectGroup(Some(index)));
                    }
                }
            });
            ui.add_space(14.0);
        }

        match self.home_view {
            HomeView::Overview => {
                ui.label(
                    RichText::new(ar(
                        "تصفّح المجموعات أو ابحث بالاسم عن أي حزمة في مستودع فاسيلا.",
                    ))
                    .color(tokens.muted_text),
                );
                ui.add_space(12.0);
                if self.groups.loading && groups.is_none() {
                    loading_row(ui, "جارٍ تحميل المجموعات…");
                } else if let Some(error) = &self.groups.error {
                    if error_state(ui, "تعذّر تحميل المجموعات", error) {
                        action = Some(UiAction::RetryGroups);
                    }
                } else if let Some(groups) = &groups {
                    if groups.is_empty() {
                        empty_state(ui, "لا توجد مجموعات", "لم يُرجع nawa أي مجموعات حزم.", None);
                    } else {
                        ui.with_layout(wrap_layout(ui), |ui| {
                            for (index, group) in groups.iter().enumerate() {
                                if group_card(ui, group, tokens) {
                                    action = Some(UiAction::SelectGroup(Some(index)));
                                }
                            }
                        });
                    }
                }
            }
            HomeView::Group(index) => {
                if self.groups.loading && groups.is_none() {
                    loading_row(ui, "جارٍ تحميل المجموعات…");
                } else if let Some(error) = &self.groups.error {
                    if error_state(ui, "تعذّر تحميل المجموعات", error) {
                        action = Some(UiAction::RetryGroups);
                    }
                } else if let Some(group) = groups.as_ref().and_then(|groups| groups.get(index)) {
                    let title = display_text(&group.name);
                    let caption = display_text(&group.description);
                    section_header(ui, &title, Some(&caption), tokens);
                    ui.add_space(10.0);
                    let packages = group_packages(group);
                    if packages.is_empty() {
                        empty_state(ui, "مجموعة فارغة", "لا تحتوي هذه المجموعة على حزم.", None);
                    } else {
                        let total = packages.len();
                        ui.with_layout(wrap_layout(ui), |ui| {
                            for (name, kind) in packages.iter().take(MAX_GROUP_PACKAGES) {
                                let is_installed = installed_names.contains(name.as_str());
                                match group_package_card(ui, name, kind, is_installed, busy, tokens)
                                {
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
                        if total > MAX_GROUP_PACKAGES {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(ar(&format!(
                                    "يُعرض أول {MAX_GROUP_PACKAGES} حزمة من {total}. استخدم البحث للوصول إلى الباقي."
                                )))
                                .small()
                                .color(tokens.muted_text),
                            );
                        }
                    }
                } else {
                    empty_state(ui, "المجموعة غير متاحة", "اختر مجموعة أخرى من الأعلى.", None);
                }
            }
            HomeView::Results => {
                let term = self.search_requested.clone().unwrap_or_default();
                let heading = if term.is_empty() {
                    ar("كل الحزم")
                } else {
                    ar(&format!("نتائج البحث عن «{term}»"))
                };
                ui.label(
                    RichText::new(heading)
                        .size(16.0)
                        .family(theme::semibold_family())
                        .color(tokens.text),
                );
                ui.add_space(10.0);
                if self.search.loading && results.is_none() {
                    loading_row(ui, "جارٍ البحث…");
                } else if let Some(error) = &self.search.error {
                    if error_state(ui, "فشل البحث", error) {
                        action = Some(UiAction::RetrySearch);
                    }
                } else if let Some(results) = &results {
                    if results.is_empty() {
                        empty_state(ui, "لا نتائج", "لا توجد حزم مطابقة. جرّب كلمة بحث أخرى.", None);
                    } else {
                        let total = results.len();
                        ui.with_layout(wrap_layout(ui), |ui| {
                            for result in results.iter().take(MAX_ROWS) {
                                match search_card(ui, result, busy, tokens) {
                                    CardAction::Open => {
                                        action = Some(UiAction::OpenDetail(result.name.clone()));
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
                        if total > MAX_ROWS {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(ar(&format!(
                                    "يُعرض أول {MAX_ROWS} نتيجة من {total}. ضيّق كلمة البحث."
                                )))
                                .small()
                                .color(tokens.muted_text),
                            );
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

    fn detail_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let mut action: Option<UiAction> = None;
        let busy = self.busy();
        let rtl = self.shell.settings.rtl;

        let detail = self.detail.take().expect("detail_page without detail");
        let outdated = self.outdated.data.take();
        let update = outdated
            .as_ref()
            .and_then(|updates| updates.iter().find(|update| update.name == detail.name));

        direction::horizontal(ui, |ui| {
            if Button::new(ar("رجوع"))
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
        ui.add_space(8.0);

        if detail.loading && detail.info.is_none() {
            loading_row(ui, "جارٍ تحميل معلومات الحزمة…");
        } else if let Some(error) = &detail.error {
            if error_state(ui, "تعذّر تحميل معلومات الحزمة", error) {
                action = Some(UiAction::RetryDetail);
            }
        } else if let Some(info) = &detail.info {
            full_width_card(ui, |ui| {
                direction::horizontal(ui, |ui| {
                    package_icon(ui, 64.0, &info.name, tokens);
                    let column_width = ui.available_width();
                    start_column(ui, column_width, |ui| {
                        ui.label(
                            RichText::new(&info.name)
                                .size(22.0)
                                .family(theme::semibold_family())
                                .color(tokens.text),
                        );
                        if !info.summary.trim().is_empty() {
                            ui.label(
                                RichText::new(display_text(&info.summary)).color(tokens.muted_text),
                            );
                        }
                        ui.add_space(4.0);
                        ui.with_layout(wrap_layout(ui), |ui| {
                            if info.installed {
                                let label = ar("مثبتة");
                                Badge::new(&label, BadgeTone::Success).show(ui);
                            } else {
                                let label = ar("غير مثبتة");
                                Badge::new(&label, BadgeTone::Neutral).show(ui);
                            }
                            if update.is_some() {
                                let label = ar("يوجد تحديث");
                                Badge::new(&label, BadgeTone::Warning).show(ui);
                            }
                            if let Some(category) = &info.category {
                                Badge::new(category, BadgeTone::Neutral).show(ui);
                            }
                            for license in &info.license {
                                Badge::new(license, BadgeTone::Neutral).show(ui);
                            }
                        });
                    });
                });
            });
            ui.add_space(14.0);

            // Facts.
            info_row(ui, "الإصدار", &version_rel(&info.version, &info.rel), tokens);
            if let Some(installed_version) = &info.installed_version {
                info_row(ui, "الإصدار المثبت", installed_version, tokens);
            }
            if let Some(update) = update {
                info_row(
                    ui,
                    "التحديث المتاح",
                    &version_rel(&update.available_version, &update.available_rel),
                    tokens,
                );
            }
            info_row(ui, "المعمارية", &info.arch, tokens);
            if let Some(size) = info.installed_size {
                info_row(ui, "الحجم بعد التثبيت", &format_bytes_raw(size), tokens);
            }
            if let Some(reason) = info.reason.reason_text() {
                info_row(ui, "سبب التثبيت", reason_label(reason), tokens);
            }
            ui.add_space(10.0);

            // Actions.
            direction::horizontal(ui, |ui| {
                if !info.installed {
                    if Button::new(ar("تثبيت"))
                        .variant(ButtonVariant::Primary)
                        .size(ControlSize::Large)
                        .icon_vector(Icon::Download)
                        .enabled(!busy)
                        .show(ui)
                        .clicked()
                    {
                        action = Some(UiAction::Plan(OwnAction::Install, vec![info.name.clone()]));
                    }
                } else {
                    if update.is_some()
                        && Button::new(ar("تحديث"))
                            .variant(ButtonVariant::Primary)
                            .size(ControlSize::Large)
                            .icon_vector(Icon::Refresh)
                            .enabled(!busy)
                            .show(ui)
                            .clicked()
                    {
                        action = Some(UiAction::Plan(OwnAction::Upgrade, vec![info.name.clone()]));
                    }
                    if Button::new(ar("إزالة"))
                        .variant(ButtonVariant::Destructive)
                        .size(ControlSize::Large)
                        .icon_vector(Icon::Trash)
                        .enabled(!busy)
                        .show(ui)
                        .clicked()
                    {
                        action = Some(UiAction::Plan(OwnAction::Remove, vec![info.name.clone()]));
                    }
                }
                if let Some((plan_action, _)) = &self.plan_loading {
                    let label = ar(&format!("جارٍ إعداد خطة {}…", plan_action.verb()));
                    LoadingIndicator::new().label(&label).show(ui);
                }
            });
            ui.add_space(16.0);

            // Dependencies, clickable through to their own detail pages.
            if !info.depends_run.is_empty() {
                let title = ar("يعتمد على");
                section_header(ui, &title, None, tokens);
                ui.add_space(6.0);
                ui.with_layout(wrap_layout(ui), |ui| {
                    for dependency in &info.depends_run {
                        if Button::new(dependency.clone())
                            .variant(ButtonVariant::Outline)
                            .size(ControlSize::Small)
                            .show(ui)
                            .clicked()
                        {
                            action = Some(UiAction::OpenDetail(dependency.clone()));
                        }
                    }
                });
                ui.add_space(12.0);
            }
            if !info.depends_build.is_empty() {
                let title = ar("اعتماديات البناء");
                section_header(ui, &title, None, tokens);
                ui.add_space(6.0);
                ui.with_layout(wrap_layout(ui), |ui| {
                    for dependency in &info.depends_build {
                        if Button::new(dependency.clone())
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .show(ui)
                            .clicked()
                        {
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

    fn installed_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let mut action: Option<UiAction> = None;
        let busy = self.busy();

        let field_width = (ui.available_width() - 190.0).clamp(200.0, 480.0);
        let hint = ar("ابحث في الحزم المثبتة…");
        direction::horizontal(ui, |ui| {
            // Boxed like the home search field, so the refresh button
            // stays inside the content width in RTL.
            start_column(ui, field_width, |ui| {
                SearchField::new(&mut self.installed_filter)
                    .hint(&hint)
                    .width(field_width)
                    .show(ui)
            });
            if Button::new(ar("تحديث القائمة"))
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
                let label = ar("جارٍ التحميل…");
                LoadingIndicator::new().label(&label).show(ui);
            }
        });
        ui.add_space(12.0);

        let installed = self.installed.data.take();
        if self.installed.loading && installed.is_none() {
            loading_row(ui, "جارٍ تحميل الحزم المثبتة…");
        } else if let Some(error) = &self.installed.error {
            if error_state(ui, "تعذّر تحميل الحزم المثبتة", error) {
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
                RichText::new(ar(&format!(
                    "{} حزمة مثبتة{}",
                    packages.len(),
                    if filter.is_empty() {
                        String::new()
                    } else {
                        format!("، {} مطابقة للبحث", matching.len())
                    }
                )))
                .small()
                .color(tokens.muted_text),
            );
            ui.add_space(8.0);
            if packages.is_empty() {
                empty_state(
                    ui,
                    "لا توجد حزم مثبتة",
                    "لم يُرجع nawa أي حزم مثبتة على هذا الجهاز.",
                    None,
                );
            } else if matching.is_empty() {
                empty_state(
                    ui,
                    "لا نتائج مطابقة",
                    "لا توجد حزمة مثبتة بهذا الاسم. جرّب كلمة أخرى.",
                    None,
                );
            } else {
                for package in matching.iter().take(MAX_ROWS) {
                    match installed_row(ui, package, busy, tokens) {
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
                        RichText::new(ar(&format!(
                            "يُعرض أول {MAX_ROWS} حزمة من {}. ضيّق البحث.",
                            matching.len()
                        )))
                        .small()
                        .color(tokens.muted_text),
                    );
                }
            }
        }

        self.installed.data = installed;
        if let Some(action) = action {
            self.apply(&ctx, action);
        }
    }

    fn updates_page(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let tokens = theme::active_tokens(&ctx);
        let mut action: Option<UiAction> = None;
        let busy = self.busy();

        let outdated = self.outdated.data.take();
        let update_count = outdated.as_ref().map_or(0, |updates| updates.len());
        let selected_count = self.selected_updates.len();

        direction::horizontal(ui, |ui| {
            if Button::new(ar(&format!("تحديث المحدد ({selected_count})")))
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
            if Button::new(ar("تحديث الكل"))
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
            if Button::new(ar("إعادة الفحص"))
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
                let label = ar("جارٍ الفحص…");
                LoadingIndicator::new().label(&label).show(ui);
            }
        });
        ui.add_space(12.0);

        if self.outdated.loading && outdated.is_none() {
            loading_row(ui, "جارٍ فحص التحديثات…");
        } else if let Some(error) = &self.outdated.error {
            if error_state(ui, "تعذّر فحص التحديثات", error) {
                action = Some(UiAction::RetryOutdated);
            }
        } else if let Some(updates) = &outdated {
            if updates.is_empty() {
                let title = ar("كل شيء محدّث");
                let description = ar("لا توجد تحديثات متاحة حاليًا.");
                let retry = ar("إعادة الفحص");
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
                        RichText::new(ar(&format!("{update_count} تحديث متاح")))
                            .small()
                            .color(tokens.muted_text),
                    );
                    if Button::new(ar("تحديد الكل"))
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Small)
                        .show(ui)
                        .clicked()
                    {
                        for update in updates {
                            self.selected_updates.insert(update.name.clone());
                        }
                    }
                    if Button::new(ar("إلغاء التحديد"))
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
                    full_width_card(ui, |ui| {
                        direction::horizontal(ui, |ui| {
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
                            ui.label(
                                RichText::new(ar(&format!(
                                    "من {} إلى {}",
                                    version_rel(&update.installed_version, &update.installed_rel),
                                    version_rel(&update.available_version, &update.available_rel)
                                )))
                                .small()
                                .color(tokens.muted_text),
                            );
                        });
                    });
                    ui.add_space(8.0);
                }
                if updates.len() > MAX_ROWS {
                    ui.label(
                        RichText::new(ar(&format!(
                            "يُعرض أول {MAX_ROWS} تحديث من {}. «تحديث الكل» يشمل الجميع.",
                            updates.len()
                        )))
                        .small()
                        .color(tokens.muted_text),
                    );
                }
            }
        }

        self.outdated.data = outdated;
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
        self.running_dialog(ctx);
        self.error_dialog(ctx);
    }

    fn plan_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_plan.take() else {
            return;
        };
        let tokens = theme::active_tokens(ctx);
        let title = ar(pending.action.confirm_title());
        let cancel = ar("إلغاء");
        let blocked = pending.plan.blocked;
        // A blocked plan cannot be confirmed: the dialog only offers closing.
        let primary = if blocked {
            ar("إغلاق")
        } else {
            ar(pending.action.verb())
        };
        let mut dialog = Dialog::new(&title).primary_label(&primary).width(560.0);
        if !blocked {
            dialog = dialog.secondary_label(&cancel);
        } else {
            dialog = dialog.no_secondary();
        }
        let response = dialog.show(ctx, |ui| {
            ui.label(
                RichText::new(ar(&format!(
                    "سيقوم nawa بتنفيذ {} على {} حزمة:",
                    pending.action.verb(),
                    pending.plan.packages.len()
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
                                    RichText::new(ar(&format!("تنزيل {}", format_bytes_raw(size))))
                                        .small()
                                        .color(tokens.muted_text),
                                );
                            }
                            if let Some(size) = package.installed_size {
                                ui.label(
                                    RichText::new(ar(&format!("حجم {}", format_bytes_raw(size))))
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
                    "إجمالي التنزيل",
                    &format_bytes_raw(pending.plan.download_total),
                    tokens,
                );
            }
            info_row(
                ui,
                "الحجم الإجمالي بعد التنفيذ",
                &format_bytes_raw(pending.plan.installed_total),
                tokens,
            );
            if blocked {
                ui.add_space(8.0);
                let label = ar("هذه الخطة محظورة ولا يمكن تنفيذها");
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

    fn running_dialog(&mut self, ctx: &egui::Context) {
        let Some(running) = &self.running else {
            return;
        };
        let tokens = theme::active_tokens(ctx);
        let title = ar(running.action.running_title());
        let primary = ar("جارٍ التنفيذ…");
        // The primary button is inert while work runs; closing the dialog
        // would not stop nawa, so it simply stays until RunDone arrives.
        Dialog::new(&title)
            .primary_label(&primary)
            .no_secondary()
            .width(520.0)
            .show(ctx, |ui| {
                ui.label(RichText::new(ar(&running.names.join("، "))).color(tokens.text));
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
                            .unwrap_or_else(|| ar("جارٍ العمل…"));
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
        let title = ar("حدث خطأ");
        let ok = ar("حسنًا");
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

impl eframe::App for StoreApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain(&ctx);

        // Debounced search while typing (Enter/button search immediately).
        if let Some(since) = self.search_debounce {
            let elapsed = since.elapsed();
            if elapsed >= SEARCH_DEBOUNCE {
                self.search_debounce = None;
                let term = self.search_query.trim().to_owned();
                if term.chars().count() >= 2
                    && self.search_requested.as_deref() != Some(term.as_str())
                {
                    self.do_search(&ctx, term);
                }
            } else {
                ctx.request_repaint_after(SEARCH_DEBOUNCE - elapsed);
            }
        }

        let home_label = ar("الرئيسية");
        let installed_label = ar("المثبتة");
        let updates_label = match &self.outdated.data {
            Some(updates) if !updates.is_empty() => ar(&format!("التحديثات ({})", updates.len())),
            _ => ar("التحديثات"),
        };
        let sections = [
            ShellSection::new(&home_label).id("home").icon(Icon::App),
            ShellSection::new(&installed_label)
                .id("installed")
                .icon(Icon::List),
            ShellSection::new(&updates_label)
                .id("updates")
                .icon(Icon::Refresh),
        ];
        let title = ar("متجر فاسيلا");
        let subtitle = ar("حزم فاسيلا عبر nawa");

        // Take the shell state out so the content closure can borrow the app.
        let mut shell = std::mem::take(&mut self.shell);
        Shell::new(&title, &sections)
            .subtitle(&subtitle)
            .show(ui, &mut shell, |ui, selected| {
                self.content(ui, selected);
            });
        self.shell = shell;

        self.dialogs(&ctx);
        self.toasts.show(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(SETTINGS_KEY, self.shell.settings.encode());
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

/// Arabic display text: word order fixed for egui's shaper, letters logical.
fn ar(logical: &str) -> String {
    display_text(logical)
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

/// A card stretched to the full content width.
///
/// A bare `Card` shrink-wraps its contents, so a row whose contents are
/// now correctly bounded (see [`start_column`]) would collapse to a
/// narrow card at the reading start instead of spanning the content
/// width like the installed rows do.
fn full_width_card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Card::new()
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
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
                .strong()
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
    let label = ar(label);
    LoadingIndicator::new().label(&label).show(ui);
}

/// Honest error state with a retry button. Returns true when retry is hit.
fn error_state(ui: &mut Ui, title: &str, error: &str) -> bool {
    let title = ar(title);
    let description = display_text(error);
    let retry = ar("إعادة المحاولة");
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

fn empty_state(ui: &mut Ui, title: &str, description: &str, action: Option<&str>) {
    let title = ar(title);
    let description = ar(description);
    let mut state = EmptyState::new(&title).description(&description);
    let action_label;
    if let Some(action) = action {
        action_label = ar(action);
        state = state.action(&action_label);
    }
    let width = ui.available_width();
    start_column(ui, width, |ui| {
        state.show(ui);
    });
}

/// Label/value fact row, e.g. «الإصدار: 1.2-3».
fn info_row(ui: &mut Ui, label: &str, value: &str, tokens: ThemeTokens) {
    direction::horizontal(ui, |ui| {
        ui.label(
            RichText::new(ar(&format!("{label}:")))
                .family(theme::semibold_family())
                .color(tokens.muted_text),
        );
        ui.label(RichText::new(display_text(value)).color(tokens.text));
    });
}

fn version_rel(version: &impl Display, rel: &impl Display) -> String {
    format!("{version}-{rel}")
}

/// Human-readable size with Arabic units, logical order (for embedding in a
/// sentence that is then passed through `display_text` as a whole).
fn format_bytes_raw(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["بايت", "ك.ب", "م.ب", "ج.ب", "ت.ب"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else if (value.fract()).abs() < 0.05 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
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

/// Arabic label (logical order) for a nawa install reason; unknown values
/// pass through. Callers apply `display_text`/`ar` when rendering.
fn reason_label(reason: &str) -> &str {
    match reason {
        "explicit" => "مثبتة صراحةً",
        "dependency" => "اعتمادية",
        "group" => "ضمن مجموعة",
        other => other,
    }
}

/// Arabic label for a plan row's action; unknown values pass through.
fn plan_action_label(action: &str) -> String {
    match action {
        "install" => ar("تثبيت"),
        "upgrade" => ar("تحديث"),
        "remove" => ar("إزالة"),
        other => display_text(other),
    }
}

/// Mandatory + default + optional group packages, de-duplicated in order,
/// each tagged with its Arabic kind label.
fn group_packages(group: &Group) -> Vec<(String, &'static str)> {
    let mut seen = HashSet::new();
    let mut packages = Vec::new();
    for (names, kind) in [
        (&group.mandatory, "أساسية"),
        (&group.r#default, "افتراضية"),
        (&group.optional, "اختيارية"),
    ] {
        for name in names {
            if seen.insert(name.clone()) {
                packages.push((name.clone(), kind));
            }
        }
    }
    packages
}

/// Colored rounded-square placeholder icon, tinted deterministically by name.
fn package_icon(ui: &mut Ui, size: f32, name: &str, tokens: ThemeTokens) {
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
    let (fill, foreground) = palette[hash % palette.len()];
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    ui.painter().rect_filled(rect, size * 0.24, fill);
    Icon::App.paint(ui.painter(), rect.shrink(size * 0.22), foreground);
}

/// Fixed-size clickable card frame. The card surface is allocated first so
/// buttons drawn inside it (registered later) win their own clicks, while
/// clicks elsewhere on the card open the package.
fn fixed_card<R>(
    ui: &mut Ui,
    width: f32,
    height: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> (bool, R) {
    let align = direction::start_align(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let inner = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::top_down(align)),
            |ui| {
                ui.set_clip_rect(rect);
                Card::new()
                    .show(ui, |ui| {
                        ui.set_width(width - 28.0);
                        ui.set_min_height(height - 28.0);
                        add(ui)
                    })
                    .inner
            },
        )
        .inner;
    (response.clicked(), inner)
}

/// Group overview card. Returns true when clicked.
fn group_card(ui: &mut Ui, group: &Group, tokens: ThemeTokens) -> bool {
    let count = group.mandatory.len() + group.r#default.len() + group.optional.len();
    let (clicked, button_clicked) = fixed_card(ui, 250.0, 184.0, |ui| {
        direction::horizontal(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
            ui.painter()
                .rect_filled(rect, 10.0, tokens.elevated_surface);
            Icon::Folder.paint(ui.painter(), rect.shrink(10.0), tokens.primary);
            ui.label(
                RichText::new(display_text(&truncate(&group.name, 26)))
                    .size(15.0)
                    .family(theme::semibold_family())
                    .color(tokens.text),
            );
        });
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 36.0),
            Layout::top_down(direction::start_align(ui)),
            |ui| {
                ui.label(
                    RichText::new(display_text(&truncate(&group.description, 90)))
                        .small()
                        .color(tokens.muted_text),
                );
            },
        );
        ui.add_space(6.0);
        ui.label(
            RichText::new(ar(&format!("{count} حزمة")))
                .small()
                .color(tokens.muted_text),
        );
        ui.add_space(8.0);
        Button::new(ar("عرض الحزم"))
            .variant(ButtonVariant::Outline)
            .size(ControlSize::Small)
            .full_width()
            .show(ui)
            .clicked()
    });
    clicked || button_clicked
}

/// Search-result card: icon, name, summary, version, installed badge, and a
/// تثبيت/فتح button. Card click opens the detail page.
fn search_card(ui: &mut Ui, result: &SearchResult, busy: bool, tokens: ThemeTokens) -> CardAction {
    let (clicked, button) = fixed_card(ui, 250.0, 196.0, |ui| {
        direction::horizontal(ui, |ui| {
            package_icon(ui, 44.0, &result.name, tokens);
            let column_width = ui.available_width();
            start_column(ui, column_width, |ui| {
                ui.label(
                    RichText::new(truncate(&result.name, 24))
                        .size(15.0)
                        .family(theme::semibold_family())
                        .color(tokens.text),
                );
                ui.label(
                    RichText::new(version_rel(&result.version, &result.rel))
                        .small()
                        .color(tokens.muted_text),
                );
            });
        });
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 36.0),
            Layout::top_down(direction::start_align(ui)),
            |ui| {
                ui.label(
                    RichText::new(display_text(&truncate(&result.summary, 90)))
                        .small()
                        .color(tokens.muted_text),
                );
            },
        );
        ui.add_space(6.0);
        ui.with_layout(wrap_layout(ui), |ui| {
            if result.installed {
                let label = ar("مثبت");
                Badge::new(&label, BadgeTone::Success).show(ui);
            }
            if let Some(category) = &result.category {
                Badge::new(category, BadgeTone::Neutral).show(ui);
            }
            if let Some(installed_version) = &result.installed_version
                && result.installed
            {
                ui.label(
                    RichText::new(ar(&format!("المثبت {installed_version}")))
                        .small()
                        .color(tokens.muted_text),
                );
            }
        });
        ui.add_space(8.0);
        if result.installed {
            if Button::new(ar("فتح"))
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
        } else if Button::new(ar("تثبيت"))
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

/// Group package card without info: name, kind, installed state, action.
fn group_package_card(
    ui: &mut Ui,
    name: &str,
    kind: &str,
    installed: bool,
    busy: bool,
    tokens: ThemeTokens,
) -> CardAction {
    let (clicked, button) = fixed_card(ui, 250.0, 156.0, |ui| {
        direction::horizontal(ui, |ui| {
            package_icon(ui, 40.0, name, tokens);
            ui.label(
                RichText::new(truncate(name, 24))
                    .size(15.0)
                    .family(theme::semibold_family())
                    .color(tokens.text),
            );
        });
        ui.add_space(8.0);
        ui.with_layout(wrap_layout(ui), |ui| {
            let kind_label = ar(kind);
            Badge::new(&kind_label, BadgeTone::Neutral).show(ui);
            if installed {
                let label = ar("مثبت");
                Badge::new(&label, BadgeTone::Success).show(ui);
            }
        });
        ui.add_space(10.0);
        if installed {
            if Button::new(ar("فتح"))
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
        } else if Button::new(ar("تثبيت"))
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

/// Installed package row. `CardAction::Install` here means "remove".
fn installed_row(
    ui: &mut Ui,
    package: &InstalledPackage,
    busy: bool,
    tokens: ThemeTokens,
) -> CardAction {
    let mut action = CardAction::None;
    full_width_card(ui, |ui| {
        direction::horizontal(ui, |ui| {
            package_icon(ui, 40.0, &package.name, tokens);
            // Bounded name/meta column, reserving room for the reason
            // badge and the trailing buttons so they stay on-screen.
            let column_width = (ui.available_width() - 300.0).clamp(140.0, 520.0);
            start_column(ui, column_width, |ui| {
                let name_response = ui.add(
                    egui::Label::new(
                        RichText::new(&package.name)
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
                let label = ar(reason_label(reason));
                Badge::new(&label, BadgeTone::Neutral).show(ui);
            }
            ui.with_layout(direction::trailing(ui), |ui| {
                if Button::new(ar("إزالة"))
                    .variant(ButtonVariant::Destructive)
                    .size(ControlSize::Small)
                    .icon_vector(Icon::Trash)
                    .enabled(!busy)
                    .show(ui)
                    .clicked()
                {
                    action = CardAction::Install;
                }
                if Button::new(ar("فتح"))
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
