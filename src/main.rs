use viewkit::theme::component_metrics::gallery as ui_size;
#[cfg(target_os = "mochios")]
mod api;
#[cfg(not(target_os = "mochios"))]
#[path = "preview_api.rs"]
mod api;
mod catalog;
mod media;
mod ui;
mod standard_apps;
mod setup_progress;

use api::{ApiError, DataRequest};
use appcore::localization::Language;
use viewkit::dispatch::UiSubscription;
use catalog::{CatalogApp, CatalogRelease, ReleaseResponse, Storefront};
use mochios_package_protocol as package_protocol;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use viewkit::event::{EventContext, EventResult, ViewEvent};
use viewkit::prelude::*;
use viewkit::view::{Constraints, MeasureContext, PaintContext};

const MAX_ICON_DIMENSION: u32 = 2_048;
const SELECTION_ALL: &str = "all";
const SELECTION_UPDATES: &str = "library:updates";
const SELECTION_INSTALLED: &str = "library:installed";
const STOREFRONT_REQUEST_PREFIX: u64 = 0x5354_4f52_0000_0000;
const RELEASE_REQUEST_PREFIX: u64 = 0x5245_4c53_0000_0000;
const PACKAGE_REQUEST_PREFIX: u64 = 0x504b_4744_0000_0000;
const REQUEST_KIND_MASK: u64 = 0xffff_ffff_0000_0000;
const REQUEST_SEQUENCE_MASK: u64 = 0x0000_0000_ffff_ffff;

static REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

struct StoreUi {
    language: Language,
    search: TextFieldInteractionState,
    categories: RefCell<Option<ui::CachedPicker>>,
    channel: RefCell<Option<ui::Channel>>,
    featured: State<usize>,
    slide: State<(String, usize)>,
    icons: State<Vec<LoadedIcon>>,
    browse_scroll: ScrollState,
    detail_scroll: ScrollState,
    buttons: RefCell<BTreeMap<String, ButtonInteractionState>>,
    toolbar: ActionToolbarState<ui::ToolbarAction>,
    compact_picker: RefCell<Option<ui::CachedPicker>>,
}
impl StoreUi {
    fn new(language: Language) -> Self {
        Self {
            language,
            search: TextFieldInteractionState::new(),
            categories: RefCell::default(),
            channel: RefCell::default(),
            featured: State::new(0),
            slide: State::new((String::new(), 0)),
            icons: State::new(Vec::new()),
            browse_scroll: ScrollState::new(),
            detail_scroll: ScrollState::new(),
            buttons: RefCell::default(),
            toolbar: ActionToolbarState::default(),
            compact_picker: RefCell::default(),
        }
    }

    fn text<'a>(&self, english: &'a str, japanese: &'a str) -> &'a str {
        self.language.text(english, japanese)
    }

    fn interaction(&self, key: impl Into<String>) -> ButtonInteractionState {
        self.buttons
            .borrow_mut()
            .entry(key.into())
            .or_default()
            .clone()
    }
    fn button(&self, key: impl Into<String>, label: impl Into<String>) -> Button {
        Button::with_interaction_and_label(self.interaction(key), label)
    }
}

struct StoreSearch {
    field: TextField,
    query: State<String>,
    selected_app: State<Option<String>>,
    scroll: ScrollState,
    input: TextFieldInteractionState,
}
impl View for StoreSearch {
    fn measure(&self, constraints: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.field.measure(constraints, context)
    }
    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        self.field.paint(bounds, context);
    }
    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        let result = self.field.handle_event(bounds, event, context);
        let value = self.input.value();
        if value != self.query.get() {
            self.query.set(value);
            self.selected_app.set(None);
            self.scroll.reset();
        }
        result
    }
}

#[derive(Clone)]
struct PendingRelease {
    beta: bool,
    request_id: u64,
    bundle_id: String,
}

#[derive(Clone)]
struct PendingInstall {
    request_id: u64,
    release: CatalogRelease,
    path: String,
    offset: usize,
    hasher: Sha256,
    mutation: PackageMutation,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PackageMutation {
    Install,
    Update,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InstalledPackage {
    package_id: String,
    name: String,
    version: String,
    kind: String,
    built_in: bool,
    removable: bool,
    store: bool,
    auto_update: bool,
}

impl InstalledPackage {
    // The service additionally verifies the receipt and the complete manifest.
    fn can_enable_updates(&self) -> bool {
        let parts = self.version.split('.');
        self.store && self.removable && !self.built_in && self.kind == "application"
            && parts.clone().count() == 3
            && parts.into_iter().all(|n| n.parse::<u64>().is_ok_and(|v| v.to_string() == n))
    }
}

#[derive(Clone)]
enum ReleaseStatus {
    Idle,
    Loading { bundle_id: String },
    Ready(CatalogRelease, Vec<catalog::Withdrawal>),
    Unavailable { bundle_id: String, stops: Vec<catalog::Withdrawal> },
    Failed { bundle_id: String, message: String },
}

#[derive(Clone)]
enum InstallStatus {
    Idle,
    Downloading { bundle_id: String },
    Installing { bundle_id: String, _worker: Rc<UiSubscription> },
    Removing { bundle_id: String },
    Installed { bundle_id: String, updated: bool },
    Removed { bundle_id: String },
    Failed { bundle_id: String, message: String },
}

enum CatalogStatus {
    Loading,
    Ready(Storefront),
    Failed,
}

fn next_request_id(prefix: u64) -> u64 {
    prefix | (REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed) & REQUEST_SEQUENCE_MASK)
}

fn category_selection(name: &str) -> String {
    format!("category:{name}")
}

fn automatic_release(response: ReleaseResponse, id: &str, installed: &str) -> Result<Option<CatalogRelease>, String> {
    if installed.contains('-') || response.withdrawals.iter().any(|w| w.bundle_id == id && w.version == installed) {
        return Ok(None);
    }
    Ok(compatible_release(response, id)?.filter(|r| version_is_newer(&r.version, installed)))
}

fn compatible_release(
    response: ReleaseResponse,
    expected_bundle_id: &str,
) -> Result<Option<CatalogRelease>, String> {
    select_channel(response, expected_bundle_id, false)
}

fn select_channel(response: ReleaseResponse, expected_bundle_id: &str, beta: bool) -> Result<Option<CatalogRelease>, String> {
    if response.bundle_id != expected_bundle_id {
        return Err(String::from(
            "The release response did not match this application.",
        ));
    }
    let Some(release) = response.releases.into_iter().next() else {
        return Ok(None);
    };
    let valid_sha256 = release.sha256.len() == 64
        && release
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'));
    if release.bundle_id != expected_bundle_id
        || release.release_id.trim().is_empty()
        || release.version.trim().is_empty()
        || release.version.contains("-beta.") != beta
        || response.withdrawals.iter().any(|w| w.bundle_id == expected_bundle_id && w.version == release.version)
        || release.architecture.as_deref() != Some("x86_64")
        || release.abi.as_deref() != Some("mochios-1")
        || !(32..=api::MAX_PACKAGE_BYTES as i64).contains(&release.size)
        || !valid_sha256
    {
        return Err(String::from(
            "The App Store returned an invalid or incompatible release.",
        ));
    }
    Ok(Some(release))
}

fn beta_sequence(label: &str) -> Option<&str> {
    label.strip_prefix("beta.").filter(|s| !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
}

fn version_is_newer(candidate: &str, installed: &str) -> bool {
    fn components(version: &str) -> Option<(Vec<u64>, Option<&str>)> {
        let version = version.strip_prefix('v').unwrap_or(version);
        let (core, suffix) = version
            .split_once('-')
            .map_or((version, None), |(core, suffix)| (core, Some(suffix)));
        let numbers = core
            .split('.')
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        (!numbers.is_empty()).then_some((numbers, suffix))
    }
    let (
        Some((mut candidate_numbers, candidate_suffix)),
        Some((mut installed_numbers, installed_suffix)),
    ) = (components(candidate), components(installed))
    else {
        return false;
    };
    let length = candidate_numbers.len().max(installed_numbers.len());
    candidate_numbers.resize(length, 0);
    installed_numbers.resize(length, 0);
    match candidate_numbers.cmp(&installed_numbers) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => match (candidate_suffix, installed_suffix) {
            (None, Some(_)) => true,
            (Some(candidate), Some(installed)) => match (beta_sequence(candidate), beta_sequence(installed)) {
                (Some(a), Some(b)) => (a.len(), a) > (b.len(), b),
                _ => candidate > installed,
            },
            _ => false,
        },
    }
}

fn installed_package<'a>(
    packages: &'a [InstalledPackage],
    package_id: &str,
) -> Option<&'a InstalledPackage> {
    packages
        .iter()
        .find(|package| package.package_id == package_id)
}

fn set_release_result(
    beta: bool,
    bundle_id: &str,
    result: Result<ReleaseResponse, ApiError>,
    release_status: &State<ReleaseStatus>,
) {
    let withdrawals = result.as_ref().map(|r| r.withdrawals.clone()).unwrap_or_default();
    let status = match result {
        Ok(response) => match select_channel(response, bundle_id, beta) {
            Ok(Some(release)) => ReleaseStatus::Ready(release, withdrawals),
            Ok(None) => ReleaseStatus::Unavailable {
                stops: withdrawals,
                bundle_id: bundle_id.to_string(),
            },
            Err(message) => ReleaseStatus::Failed {
                bundle_id: bundle_id.to_string(),
                message,
            },
        },
        Err(error) => ReleaseStatus::Failed {
            bundle_id: bundle_id.to_string(),
            message: error.to_string(),
        },
    };
    release_status.set(status);
}

fn open_app(
    bundle_id: &str,
    selected_app: &State<Option<String>>,
    release_status: &State<ReleaseStatus>,
    pending_release: &State<Option<PendingRelease>>,
    images: &State<Vec<LoadedIcon>>,
) {
    selected_app.set(Some(bundle_id.to_string()));
    request_channel(bundle_id, false, release_status, pending_release, images);
}

fn request_channel(bundle_id: &str, beta: bool, release_status: &State<ReleaseStatus>, pending_release: &State<Option<PendingRelease>>, images: &State<Vec<LoadedIcon>>) {
    release_status.set(ReleaseStatus::Loading {
        bundle_id: bundle_id.to_string(),
    });
    let request_id = next_request_id(RELEASE_REQUEST_PREFIX);
    match api::channel_request(beta, request_id, bundle_id) {
        Ok(DataRequest::Pending) => pending_release.set(Some(PendingRelease {
            beta,
            request_id,
            bundle_id: bundle_id.to_string(),
        })),
        Ok(DataRequest::Ready(response)) => {
            pending_release.set(None);
            set_release_result(beta, bundle_id, Ok(response), release_status);
            if let ReleaseStatus::Ready(release, _) = release_status.get() {
                media::Queue::default().listing(release, images);
            }
        }
        Err(error) => {
            pending_release.set(None);
            set_release_result(beta, bundle_id, Err(error), release_status);
        }
    }
}

fn default_app_icon() -> Option<SvgData> {
    static ICON: OnceLock<Option<SvgData>> = OnceLock::new();
    ICON.get_or_init(|| SvgData::decode(include_bytes!("../../binder/resources/appicon.svg")).ok())
        .clone()
}

fn local_preview() -> bool {
    #[cfg(not(target_os = "mochios"))]
    return api::local_catalog().is_some();
    #[cfg(target_os = "mochios")]
    false
}

fn app_tile(
    app: &CatalogApp,
    icons: &[LoadedIcon],
    selected_app: State<Option<String>>,
    release_status: State<ReleaseStatus>,
    pending_release: State<Option<PendingRelease>>,
    installed_packages: &[InstalledPackage],
    ui: &Rc<StoreUi>,
) -> ListRow {
    let installed = installed_package(installed_packages, &app.bundle_id);
    let bundle_id = app.bundle_id.clone();
    let scroll = ui.detail_scroll.clone();
    let description = app.subtitle.as_deref().filter(|s| !s.trim().is_empty())
        .or_else(|| app.description.lines().next().filter(|line| !line.is_empty()))
        .unwrap_or(&app.developer).to_owned();
    let mut row = ListRow::with_interaction(
        ui.interaction(format!("app:{}", app.bundle_id)),
        app.name.clone(),
    )
    .leading_view(app_icon(app, icons))
    .artwork_size(Theme::current().layout.avatar_size + Theme::current().spacing.medium)
    .subtitle(description)
    .single_line(true);
    if let Some(package) = installed {
        row = row.trailing(if version_is_newer(&app.version, &package.version) {
            ui.text("Update", "アップデート")
        } else {
            ui.text("Installed", "インストール済み")
        });
    }
    let images = ui.icons.clone();
    row.on_select(move || {
        scroll.reset();
        open_app(&bundle_id, &selected_app, &release_status, &pending_release, &images);
    })
}

fn app_matches_search(app: &CatalogApp, query: &str) -> bool {
    let query = query.trim().to_ascii_lowercase();
    query.is_empty()
        || app.name.to_ascii_lowercase().contains(&query)
        || app.developer.to_ascii_lowercase().contains(&query)
        || app.description.to_ascii_lowercase().contains(&query)
        || app
            .subtitle
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains(&query)
        || app.bundle_id.to_ascii_lowercase().contains(&query)
}

fn grouped_apps<'a>(
    storefront: &'a Storefront,
    query: &str,
    category: Option<&str>,
) -> Vec<(String, Vec<&'a CatalogApp>)> {
    let mut groups: Vec<(String, Vec<&CatalogApp>)> = Vec::new();
    let mut seen = HashSet::new();
    for section in &storefront.sections {
        for app in &section.apps {
            if category.is_some_and(|category| app.category != category)
                || !app_matches_search(app, query)
                || !seen.insert(app.bundle_id.as_str())
            {
                continue;
            }
            let title = if app.category.trim().is_empty() {
                section.title.clone()
            } else {
                app.category.clone()
            };
            if let Some((_, apps)) = groups.iter_mut().find(|(name, _)| name == &title) {
                apps.push(app);
            } else {
                groups.push((title, vec![app]));
            }
        }
    }
    groups
}

fn section_view(
    title: String,
    subtitle: Option<&str>,
    apps: Vec<&CatalogApp>,
    icons: &[LoadedIcon],
    selected_app: State<Option<String>>,
    release_status: State<ReleaseStatus>,
    pending_release: State<Option<PendingRelease>>,
    installed_packages: &[InstalledPackage],
    ui: &Rc<StoreUi>,
) -> VStack {
    let mut heading = VStack::new()
        .alignment(StackAlignment::Stretch)
        .gap(StackGap::ExtraSmall)
        .child(Text::styled(title, TextRole::TitleSmall));
    if let Some(subtitle) = subtitle.filter(|s| !s.trim().is_empty()) {
        heading = heading.child(Text::caption(subtitle).tone(TextTone::Secondary));
    }
    VStack::new()
        .alignment(StackAlignment::Stretch)
        .gap(StackGap::Small)
        .child(heading)
        .child(AdaptiveGrid::new(ui_size::TILE_WIDTH, ui_size::TILE_HEIGHT).fill_columns()
            .spacing(Theme::current().spacing.large, Theme::current().spacing.extra_small)
            .children(apps.into_iter().map(|app| {
            app_tile(
                app,
                icons,
                selected_app.clone(),
                release_status.clone(),
                pending_release.clone(),
                installed_packages,
                ui,
            )
        })))
}

fn catalog_content(
    storefront: &Storefront,
    query: &str,
    selection: &str,
    icons: &[LoadedIcon],
    selected_app: State<Option<String>>,
    release_status: State<ReleaseStatus>,
    pending_release: State<Option<PendingRelease>>,
    installed_packages: &[InstalledPackage],
    ui: &Rc<StoreUi>,
) -> VStack {
    let searching = !query.trim().is_empty();
    let category = if searching {
        None
    } else {
        selection.strip_prefix("category:")
    };
    let groups = grouped_apps(storefront, query, category);
    if groups.is_empty() {
        return ui::status_content(
            if searching {
                SymbolName::Search
            } else {
                SymbolName::Grid
            },
            if searching {
                ui.text("No matching applications", "一致するアプリがありません")
            } else {
                ui.text("No applications available", "現在、配布中のアプリはありません")
            },
            if searching {
                ui.text("Try an application name, developer, or a different search.", "アプリ名や開発元、別のキーワードで検索してください。")
            } else {
                ui.text("Applications will appear here when they are available in the catalog.", "カタログに追加されたアプリがここに表示されます。")
            },
        );
    }
    let count: usize = groups.iter().map(|(_, apps)| apps.len()).sum();
    let noun = if count == 1 {
        "application"
    } else {
        "applications"
    };
    let subtitle = match (ui.language, searching, category.is_some()) {
        (Language::Japanese, true, _) => format!("「{}」の検索結果 {count}件", query.trim()),
        (Language::English, true, _) => format!("{count} {noun} for “{}”", query.trim()),
        (Language::Japanese, false, true) => format!("{count}件のアプリ"),
        (Language::English, false, true) => format!("{count} {noun}"),
        (_, false, false) => String::new(),
    };
    let mut content = VStack::new()
        .alignment(StackAlignment::Stretch)
        .gap(StackGap::ExtraLarge);
    if !subtitle.is_empty() {
        content = content.child(Text::caption(subtitle).tone(TextTone::Secondary));
    }
    if !searching && category.is_none() {
        let mut seen = HashSet::new();
        let mut unique = HashSet::new();
        let picks: Vec<_> = storefront.sections.iter().flat_map(|s| &s.apps)
            .filter(|a| unique.insert(&a.bundle_id)).take(3).collect();
        let count = picks.len();
        let index = ui.featured.get() % count.max(1);
        if let Some(featured) = picks.get(index).filter(|_| count > 1 && !local_preview()) {
            seen.insert(featured.bundle_id.as_str());
            let id = featured.bundle_id.clone();
            let selected = selected_app.clone();
            let status = release_status.clone();
            let pending = pending_release.clone();
            let scroll = ui.detail_scroll.clone();
            let images = ui.icons.clone();
            let back = ui.featured.clone();
            let next = back.clone();
            let controls = HStack::new().alignment(StackAlignment::Center).gap(StackGap::Small)
                .child(ui.button("featured",ui.text("View", "詳細を見る")).style(ButtonStyle::Accent)
                    .on_click(move || {
                        scroll.reset();
                        open_app(&id, &selected, &status, &pending, &images);
                    }))
                .child(ui.button("featured-back", "").leading_symbol(SymbolName::ChevronLeft).accessibility_label(ui.text("Previous", "前へ"))
                    .on_click(move || back.set((index + count - 1) % count)))
                .child(ui.button("featured-next", "").leading_symbol(SymbolName::ChevronRight).accessibility_label(ui.text("Next", "次へ"))
                    .on_click(move || next.set((index + 1) % count)));
            content = content.child(HStack::new().alignment(StackAlignment::Center)
                .gap(StackGap::Large)
                .child(app_icon(featured, icons).frame(Theme::current().layout.avatar_size * 2.5, Theme::current().layout.avatar_size * 2.5))
                .child(VStack::new().alignment(StackAlignment::Stretch).gap(StackGap::Small)
                    .child(PageHeader::new(featured.name.clone()).subtitle(featured.subtitle.clone().unwrap_or_else(|| featured.developer.clone())))
                    .child(controls).layout().flex_grow(1.0).flex_shrink(1.0)));
        }
        for section in &storefront.sections {
            let apps: Vec<_> = section
                .apps
                .iter()
                .filter(|app| seen.insert(app.bundle_id.as_str()))
                .collect();
            if apps.is_empty() {
                continue;
            }
            content = content.child(section_view(
                if local_preview() { ui.text("Local apps", "ローカルのアプリ").into() } else { section.title.clone() },
                section.subtitle.as_deref(),
                apps,
                icons,
                selected_app.clone(),
                release_status.clone(),
                pending_release.clone(),
                installed_packages,
                ui,
            ));
        }
    } else {
        for (title, apps) in groups.iter() {
            content = content.child(section_view(
                title.clone(),
                None,
                apps.clone(),
                icons,
                selected_app.clone(),
                release_status.clone(),
                pending_release.clone(),
                installed_packages,
                ui,
            ));
        }
    }
    content
}

fn catalog_app<'a>(storefront: &'a Storefront, bundle_id: &str) -> Option<&'a CatalogApp> {
    storefront
        .sections
        .iter()
        .flat_map(|section| section.apps.iter())
        .find(|app| app.bundle_id == bundle_id)
}

fn app_icon(app: &CatalogApp, icons: &[LoadedIcon]) -> Rc<dyn View> {
    if let Some(icon) = icons
        .iter()
        .find(|icon| icon.bundle_id == app.bundle_id)
        .map(|icon| icon.image.clone())
    {
        Rc::new(
            Image::new(icon)
                .content_mode(ImageContentMode::Fit)
                .accessibility_label(format!("{} icon", app.name)),
        )
    } else if let Some(icon) = default_app_icon() {
        Rc::new(
            Svg::new(icon)
                .content_mode(SvgContentMode::Fit)
                .accessibility_label(format!("{} icon", app.name)),
        )
    } else {
        Rc::new(ZStack::new())
    }
}

fn package_digest_matches(bytes: &[u8], expected: &str) -> bool {
    if expected.len() != 64 {
        return false;
    }
    let digest = Sha256::digest(bytes);
    digest_matches(&digest, expected)
}

fn digest_matches(digest: &[u8], expected: &str) -> bool {
    if digest.len() != 32 || expected.len() != 64 {
        return false;
    }
    let mut difference = 0u8;
    for (index, byte) in digest.iter().enumerate() {
        let high = hex_value(expected.as_bytes()[index * 2]);
        let low = hex_value(expected.as_bytes()[index * 2 + 1]);
        let Some(expected_byte) = high.zip(low).map(|(high, low)| (high << 4) | low) else {
            return false;
        };
        difference |= byte ^ expected_byte;
    }
    difference == 0
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn fail_install(
    pending: &PendingInstall,
    message: String,
    pending_install: &State<Option<PendingInstall>>,
    install_status: &State<InstallStatus>,
) {
    pending_install.set(None);
    let _ = fs::remove_file(&pending.path);
    install_status.set(InstallStatus::Failed {
        bundle_id: pending.release.bundle_id.clone(),
        message,
    });
}

fn finish_install(
    pending: PendingInstall,
    pending_install: &State<Option<PendingInstall>>,
    install_status: &State<InstallStatus>,
    installed_packages: &State<Vec<InstalledPackage>>,
) {
    pending_install.set(None);
    let digest = pending.hasher.finalize();
    if !digest_matches(&digest, &pending.release.sha256) {
        let _ = fs::remove_file(&pending.path);
        install_status.set(InstallStatus::Failed {
            bundle_id: pending.release.bundle_id,
            message: String::from("The downloaded package failed SHA-256 verification."),
        });
        return;
    }

    // Keep the event loop painting while the broker waits for user consent.
    let bundle_id = pending.release.bundle_id.clone();
    let id = bundle_id.clone();
    let updated = pending.mutation == PackageMutation::Update;
    let packages = installed_packages.clone();
    let status = install_status.clone();
    let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let worker = UiSubscription::new(move || {
        if let Ok(result) = receiver.try_recv() {
            status.set(match result.and_then(|()| refresh_installed_packages(&packages)) {
                Ok(()) => {
                    InstallStatus::Installed { bundle_id: id.clone(), updated }
                }
                Err(message) => InstallStatus::Failed { bundle_id: id.clone(), message },
            });
        }
    });
    let path = pending.path.clone();
    let started = worker.map_err(|e| e.to_string()).and_then(|worker| {
        let notify = worker.notifier();
        std::thread::Builder::new().name("store-install".into()).spawn(move || {
            let result = mutate_package(&pending.path, pending.mutation, &pending.release, digest.into());
            let _ = fs::remove_file(&pending.path);
            let _ = sender.send(result);
            notify.notify();
        }).map_err(|e| e.to_string())?;
        Ok(worker)
    });
    install_status.set(match started {
        Ok(worker) => InstallStatus::Installing { bundle_id, _worker: Rc::new(worker) },
        Err(message) => {
            let _ = fs::remove_file(path);
            InstallStatus::Failed { bundle_id, message }
        }
    });
}

fn consume_package_chunk(
    mut pending: PendingInstall,
    bytes: Vec<u8>,
    pending_install: &State<Option<PendingInstall>>,
    install_status: &State<InstallStatus>,
    installed_packages: &State<Vec<InstalledPackage>>,
) {
    let package_size = pending.release.size as usize;
    let expected = (package_size - pending.offset).min(api::MAX_PACKAGE_CHUNK_BYTES);
    if bytes.len() != expected {
        fail_install(
            &pending,
            String::from("The App Store returned an incomplete package range."),
            pending_install,
            install_status,
        );
        return;
    }
    let write_result = (|| {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&pending.path)
            .map_err(|error| format!("Unable to reopen the package file: {error}"))?;
        file.write_all(&bytes)
            .map_err(|error| format!("Unable to save the package: {error}"))?;
        if pending.offset + bytes.len() == package_size {
            file.sync_all()
                .map_err(|error| format!("Unable to finish saving the package: {error}"))?;
        }
        Ok::<(), String>(())
    })();
    if let Err(message) = write_result {
        fail_install(&pending, message, pending_install, install_status);
        return;
    }
    pending.hasher.update(&bytes);
    pending.offset += bytes.len();
    if pending.offset == package_size {
        finish_install(pending, pending_install, install_status, installed_packages);
    } else {
        request_package_chunk(pending, pending_install, install_status, installed_packages);
    }
}

fn request_package_chunk(
    mut pending: PendingInstall,
    pending_install: &State<Option<PendingInstall>>,
    install_status: &State<InstallStatus>,
    installed_packages: &State<Vec<InstalledPackage>>,
) {
    let remaining = pending.release.size as usize - pending.offset;
    let length = remaining.min(api::MAX_PACKAGE_CHUNK_BYTES);
    pending.request_id = next_request_id(PACKAGE_REQUEST_PREFIX);
    match api::start_package_request(
        pending.request_id,
        &pending.release.bundle_id,
        &pending.release.version,
        pending.offset,
        length,
    ) {
        Ok(DataRequest::Pending) => pending_install.set(Some(pending)),
        Ok(DataRequest::Ready(bytes)) => {
            pending_install.set(None);
            consume_package_chunk(
                pending,
                bytes,
                pending_install,
                install_status,
                installed_packages,
            );
        }
        Err(error) => fail_install(&pending, error.to_string(), pending_install, install_status),
    }
}

#[cfg(target_os = "mochios")]
fn package_service_call(
    request: package_protocol::Request<'_>,
    expected: Option<(&CatalogRelease, [u8; 32])>,
) -> Result<(), String> {
    let expected = expected.map(
        |(release, source_digest)| mochios_package_client::Expected {
            package_id: &release.bundle_id,
            version: &release.version,
            source_digest,
        },
    );
    mochios_package_client::mutate(request, expected)
        .map_err(|error| format!("Package operation failed: {error}"))
}

#[cfg(target_os = "mochios")]
fn query_installed_packages() -> Result<Vec<InstalledPackage>, String> {
    let records = mochios_package_client::installed()
        .map_err(|error| format!("Unable to read installed packages: {error}"))?;
    let mut packages = records
        .into_iter()
        .map(|record| InstalledPackage {
            package_id: record.package_id,
            name: record.name,
            version: record.version,
            kind: record.kind,
            built_in: record.flags & package_protocol::PACKAGE_FLAG_BUILT_IN != 0,
            store: record.flags & package_protocol::PACKAGE_FLAG_STORE != 0,
            auto_update: record.flags & package_protocol::PACKAGE_FLAG_AUTO_UPDATE != 0,
            removable: record.flags & package_protocol::PACKAGE_FLAG_REMOVABLE != 0,
        })
        .collect::<Vec<_>>();
    packages.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.package_id.cmp(&right.package_id))
    });
    Ok(packages)
}

#[cfg(not(target_os = "mochios"))]
fn query_installed_packages() -> Result<Vec<InstalledPackage>, String> {
    Ok(Vec::new())
}

#[cfg(not(target_os = "mochios"))]
fn package_service_call(
    _request: package_protocol::Request<'_>,
    _expected: Option<(&CatalogRelease, [u8; 32])>,
) -> Result<(), String> {
    Err(String::from(
        "Package management is available only when App Store is running on mochiOS.",
    ))
}

#[derive(Clone, PartialEq, Eq)]
enum PackageInventory {
    Loading,
    Ready,
    Failed(String),
}

fn load_installed_packages(
    packages: State<Vec<InstalledPackage>>,
    inventory: State<PackageInventory>,
) -> std::io::Result<UiSubscription> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let subscription = UiSubscription::new(move || {
        while let Ok(result) = receiver.try_recv() {
            match result {
                Ok(snapshot) => {
                    packages.set(snapshot);
                    inventory.set(PackageInventory::Ready);
                }
                Err(error) => inventory.set(PackageInventory::Failed(error)),
            }
        }
    })
    .map_err(std::io::Error::other)?;
    let notifier = subscription.notifier();
    std::thread::Builder::new()
        .name("app-store-inventory".into())
        .spawn(move || {
            // Keep the inventory busy until the transaction finishes. A focus
            // event must not issue a synchronous list call during an update.
            let snapshot = query_installed_packages();
            #[cfg(target_os = "mochios")]
            let snapshot = {
                let updates: Vec<_> = snapshot.iter().flatten()
                    .filter(|p| p.auto_update && p.can_enable_updates())
                    .cloned().collect();
                if !updates.is_empty() && standard_apps::update(&updates) {
                    query_installed_packages()
                } else {
                    snapshot
                }
            };
            if sender.send(snapshot).is_ok() {
                notifier.notify();
            }
        })?;
    Ok(subscription)
}

fn refresh_installed_packages(packages: &State<Vec<InstalledPackage>>) -> Result<(), String> {
    let refreshed = query_installed_packages()?;
    packages.set(refreshed);
    Ok(())
}

/// Refreshes the installed package list when the window regains focus, so
/// packages installed or removed by the `pkg` CLI appear without reopening
/// App Store. The view is zero-sized and never consumes the event.
struct RefreshOnActivate {
    operation: State<InstallStatus>,
    installed_packages: State<Vec<InstalledPackage>>,
    inventory: State<PackageInventory>,
}

impl View for RefreshOnActivate {
    fn measure(&self, _constraints: Constraints, _context: &mut MeasureContext<'_>) -> Size {
        Size::ZERO
    }

    fn paint(&self, _bounds: Rect, _context: &mut PaintContext<'_>) {}

    fn handle_event(
        &self,
        _bounds: Rect,
        event: &ViewEvent,
        _context: &mut EventContext<'_>,
    ) -> EventResult {
        if matches!(event, ViewEvent::FocusChanged { focused: true })
            && !matches!(self.operation.get(), InstallStatus::Installing { .. })
            && !matches!(self.inventory.get(), PackageInventory::Loading)
        {
            match query_installed_packages() {
                Ok(packages) => {
                    self.installed_packages.set(packages);
                    self.inventory.set(PackageInventory::Ready);
                }
                Err(message) => self.inventory.set(PackageInventory::Failed(message)),
            }
        }
        EventResult::Ignored
    }
}

fn mutate_package(
    path: &str,
    mutation: PackageMutation,
    release: &CatalogRelease,
    digest: [u8; 32],
) -> Result<(), String> {
    package_service_call(
        match mutation {
            PackageMutation::Install => package_protocol::Request::Install(path),
            PackageMutation::Update => package_protocol::Request::Update(path),
        },
        Some((release, digest)),
    )
}

fn remove_package(package_id: &str) -> Result<(), String> {
    package_service_call(package_protocol::Request::Remove(package_id), None)
}

fn start_install(
    app: &CatalogApp,
    release: &CatalogRelease,
    pending_install: &State<Option<PendingInstall>>,
    install_status: &State<InstallStatus>,
    installed_packages: &State<Vec<InstalledPackage>>,
    mutation: PackageMutation,
) {
    let safe_bundle_id: String = app
        .bundle_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let file_id = next_request_id(PACKAGE_REQUEST_PREFIX);
    let path = format!("/tmp/appstore-{safe_bundle_id}-{file_id}.mpkg");
    if let Err(error) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        install_status.set(InstallStatus::Failed {
            bundle_id: app.bundle_id.clone(),
            message: format!("Unable to create the package file: {error}"),
        });
        return;
    }
    let pending = PendingInstall {
        request_id: 0,
        release: release.clone(),
        path,
        offset: 0,
        hasher: Sha256::new(),
        mutation,
    };
    install_status.set(InstallStatus::Downloading {
        bundle_id: app.bundle_id.clone(),
    });
    request_package_chunk(pending, pending_install, install_status, installed_packages);
}

fn app_detail(
    pending_release: State<Option<PendingRelease>>,
    app: &CatalogApp,
    icons: &[LoadedIcon],
    release_status: State<ReleaseStatus>,
    pending_install: State<Option<PendingInstall>>,
    install_status: State<InstallStatus>,
    installed_packages: State<Vec<InstalledPackage>>,
    inventory: &PackageInventory,
    ui: &Rc<StoreUi>,
) -> VStack {
    let release = match release_status.get() {
        ReleaseStatus::Ready(release, _) if release.bundle_id == app.bundle_id => Some(release),
        _ => None,
    };
    let installed = installed_package(&installed_packages.get(), &app.bundle_id).cloned();
    let mutation = if installed.is_some() {
        PackageMutation::Update
    } else {
        PackageMutation::Install
    };
    let has_update = installed
        .as_ref()
        .zip(release.as_ref())
        .is_some_and(|(installed, release)| version_is_newer(&release.version, &installed.version));
    let (button_label, button_enabled) = match install_status.get() {
        InstallStatus::Downloading { ref bundle_id } if bundle_id == &app.bundle_id => {
            (ui.text("Downloading", "ダウンロード中"), false)
        }
        InstallStatus::Installing { ref bundle_id, .. } if bundle_id == &app.bundle_id => {
            (ui.text("Installing", "インストール中"), false)
        }
        InstallStatus::Removing { ref bundle_id } if bundle_id == &app.bundle_id => {
            (ui.text("Removing", "削除中"), false)
        }
        InstallStatus::Downloading { .. }
        | InstallStatus::Installing { .. }
        | InstallStatus::Removing { .. } => (ui.text("Busy", "処理中"), false),
        InstallStatus::Installed { ref bundle_id, .. } if bundle_id == &app.bundle_id && !has_update => {
            (ui.text("Installed", "インストール済み"), false)
        }
        _ if matches!(inventory, PackageInventory::Loading) => {
            (ui.text("Checking…", "確認中…"), false)
        }
        _ if matches!(inventory, PackageInventory::Failed(_)) => {
            (ui.text("Unavailable", "利用できません"), false)
        }
        _ if has_update => (ui.text("Update", "アップデート"), true),
        _ if installed.is_some() => (ui.text("Installed", "インストール済み"), false),
        _ if release.is_some() => (ui.text("Get", "入手"), true),
        _ => (ui.text("Get", "入手"), false),
    };
    let size = release
        .as_ref()
        .map(|r| match r.size {
            0..=1023 => format!("{} B", r.size),
            1024..=1_048_575 => format!("{:.1} KiB", r.size as f64 / 1024.0),
            _ => format!("{:.1} MiB", r.size as f64 / 1_048_576.0),
        });
    let mut get_button = ui
        .button(format!("install:{}", app.bundle_id), button_label)
        .style(ButtonStyle::Accent)
        .enabled(button_enabled);
    if button_enabled && let Some(release) = release.clone() {
        let install_app = app.clone();
        let install_pending = pending_install.clone();
        let install_status = install_status.clone();
        let install_packages = installed_packages.clone();
        get_button = get_button.on_click(move || {
            start_install(
                &install_app,
                &release,
                &install_pending,
                &install_status,
                &install_packages,
                mutation,
            )
        });
    }
    let status_message = match install_status.get() {
        InstallStatus::Failed {
            ref bundle_id,
            ref message,
        } if bundle_id == &app.bundle_id => Some(message.clone()),
        InstallStatus::Downloading { ref bundle_id } if bundle_id == &app.bundle_id => {
            Some(String::from(ui.text("Downloading and verifying the package…", "パッケージをダウンロードして検証しています…")))
        }
        InstallStatus::Installing { ref bundle_id, .. } if bundle_id == &app.bundle_id => {
            Some(String::from(ui.text("Download complete. Installation requires administrator confirmation.", "ダウンロード完了。管理者の確認後にインストールします。")))
        }
        InstallStatus::Installed { ref bundle_id, updated: true } if bundle_id == &app.bundle_id => {
            Some(String::from(ui.text("The application was updated.", "アプリをアップデートしました。")))
        }
        InstallStatus::Installed { ref bundle_id, .. } if bundle_id == &app.bundle_id => {
            Some(String::from(ui.text("The application was installed.", "アプリをインストールしました。")))
        }
        InstallStatus::Removed { ref bundle_id } if bundle_id == &app.bundle_id => {
            Some(String::from(ui.text("The application was removed.", "アプリを削除しました。")))
        }
        _ if matches!(inventory, PackageInventory::Loading) => Some(ui.text(
            "Checking installed applications…", "インストール済みのアプリを確認しています…",
        ).into()),
        _ if let PackageInventory::Failed(error) = inventory => Some(error.clone()),
        _ => match release_status.get() {
            ReleaseStatus::Loading { ref bundle_id } if bundle_id == &app.bundle_id => {
                Some(String::from(ui.text("Checking compatibility…", "互換性を確認しています…")))
            }
            ReleaseStatus::Unavailable { ref bundle_id, .. } if bundle_id == &app.bundle_id => {
                Some(String::from(
                    ui.text("No x86_64 release compatible with this version of mochiOS is available.", "このバージョンのmochiOSに対応するx86_64向けリリースがありません。"),
                ))
            }
            ReleaseStatus::Failed {
                ref bundle_id,
                ref message,
            } if bundle_id == &app.bundle_id => Some(message.clone()),
            _ => None,
        },
    };
    let mut actions = HStack::new()
        .alignment(StackAlignment::Center)
        .gap(StackGap::Small)
        .child(ui::channel_picker(ui, &app.bundle_id, release_status.clone(),
            pending_release.clone(), pending_install.get().is_some()))
        .child(get_button.size(ButtonSize::Medium).radius(CornerRadius::Full));
    if let Some(installed) = installed.clone().filter(|package| package.removable) {
        let remove_status = install_status.clone();
        let remove_packages = installed_packages.clone();
        let bundle_id = app.bundle_id.clone();
        actions = actions.child(
            ui.button(format!("remove:{}", app.bundle_id), ui.text("Remove", "削除"))
                .style(ButtonStyle::Standard)
                .enabled(matches!(inventory, PackageInventory::Ready) && pending_install.get().is_none() && !matches!(install_status.get(), InstallStatus::Installing { .. }))
                .on_click(move || {
                    remove_status.set(InstallStatus::Removing {
                        bundle_id: bundle_id.clone(),
                    });
                    match remove_package(&installed.package_id)
                        .and_then(|()| refresh_installed_packages(&remove_packages))
                    {
                        Ok(()) => remove_status.set(InstallStatus::Removed {
                            bundle_id: bundle_id.clone(),
                        }),
                        Err(message) => remove_status.set(InstallStatus::Failed {
                            bundle_id: bundle_id.clone(),
                            message,
                        }),
                    }
                }),
        );
    }
    let mut facts = Vec::new();
    if app.subtitle.as_ref().is_some_and(|s| !s.trim().is_empty() && s != &app.developer) {
        facts.push(app.developer.clone());
    }
    if !app.category.trim().is_empty() {
        facts.push(app.category.clone());
    }
    if let Some(release) = &release {
        facts.push(format!("v{}", release.version));
    }
    if let Some(size) = size {
        facts.push(size);
    }
    let mut content = VStack::new()
        .alignment(StackAlignment::Stretch)
        .gap(StackGap::Large)
        .child(
            HStack::new()
                .alignment(StackAlignment::Center)
                .gap(StackGap::Large)
                .child(app_icon(app, icons).frame(
                    Theme::current().layout.avatar_size * 2.0,
                    Theme::current().layout.avatar_size * 2.0,
                ))
                .child(
                    VStack::new()
                        .alignment(StackAlignment::Stretch)
                        .gap(StackGap::Small)
                        .child(
                            PageHeader::new(app.name.clone()).subtitle(
                                app.subtitle
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or(&app.developer),
                            ),
                        )
                        .layout()
                        .flex_grow(1.0)
                        .flex_shrink(1.0),
                ),
        );

    if local_preview() {
        return content
            .child(Text::body(app.description.clone()))
            .child(Text::caption(format!("v{}  ·  {}", app.version,
                ui.text("Local preview only", "ローカルプレビュー専用"))).tone(TextTone::Secondary));
    }
    let mut controls = VStack::new().alignment(StackAlignment::Stretch)
        .gap(StackGap::Small).child(actions);
    if !facts.is_empty() {
        controls = controls.child(Text::body(facts.join("  ·  ")).tone(TextTone::Secondary));
    }
    if release.as_ref().is_some_and(|r| r.version.contains("-beta.")) {
        controls = controls.child(Text::body(ui.text(
            "Beta releases may contain bugs or cause data loss.",
            "Beta は試験版です。不具合やデータの損失が発生する場合があります。",
        )));
    }
    content = content.child(controls);
    #[cfg(target_os = "mochios")]
    if let Some(current) = installed.as_ref().filter(|p| p.can_enable_updates() || (p.store && p.removable && p.auto_update)) {
        let id = current.package_id.clone();
        let enable = !current.auto_update;
        let packages = installed_packages.clone();
        let status = install_status.clone();
        let title = if enable { ui.text("Enable Stable auto-updates", "Stable の自動更新を有効にする") }
            else { ui.text("Disable auto-updates", "自動更新を停止する") };
        content = content.child(ui.button(format!("updates:{id}"), title)
            .style(ButtonStyle::Standard)
            .enabled(matches!(inventory, PackageInventory::Ready) && pending_install.get().is_none() && !matches!(install_status.get(), InstallStatus::Installing { .. }))
            .on_click(move || {
                if let Err(message) = mochios_package_client::set_store_updates(&id, enable)
                    .map_err(|e| e.to_string()).and_then(|_| refresh_installed_packages(&packages)) {
                    status.set(InstallStatus::Failed { bundle_id: id.clone(), message });
                }
            }));
    }
    if let (Some(current), ReleaseStatus::Ready(_, stops) | ReleaseStatus::Unavailable { stops, .. }) = (&installed, release_status.get())
        && let Some(stop) = stops.iter().find(|w| w.bundle_id == app.bundle_id && w.version == current.version)
    {
        let mut notice = String::from(ui.text("Installed version withdrawn.", "インストール済みの版は配布停止中です。"));
        if let Some(fixed) = &stop.fixed_version {
            notice.push_str(&format!(" {} {fixed}", ui.text("Fixed in", "修正版")));
        }
        content = content.child(Text::metadata(notice));
    }
    if let Some(message) = status_message {
        let failed = matches!(install_status.get(), InstallStatus::Failed { ref bundle_id, .. } if bundle_id == &app.bundle_id)
            || matches!(release_status.get(), ReleaseStatus::Failed { ref bundle_id, .. } if bundle_id == &app.bundle_id);
        content = content.child(Text::caption(message).tone(if failed {
            TextTone::Destructive
        } else {
            TextTone::Secondary
        }));
    }
    if let Some(pending) = pending_install
        .get()
        .filter(|p| p.release.bundle_id == app.bundle_id)
    {
        let percent = if pending.release.size > 0 {
            pending.offset as f64 * 100.0 / pending.release.size as f64
        } else {
            0.0
        };
        content = content
            .child(
                ProgressBar::new((percent / 100.0) as f32).accessibility_label(ui.text("Package download", "パッケージのダウンロード")),
            )
            .child(Text::metadata(match ui.language {
                Language::Japanese => format!("ダウンロード済み {percent:.0}%"),
                Language::English => format!("Downloaded {percent:.0}%"),
            }));
    }
    if let Some(r) = &release {
        let key = media::prefix(r);
        let shots: Vec<_> = icons.iter().filter(|i| i.bundle_id.starts_with(&key)).collect();
        let count = shots.len();
        if count > 0 {
            let (current, index) = ui.slide.get();
            let index = if current == key { index % count } else { 0 };
            let mut caption = HStack::new().gap(StackGap::Small).alignment(StackAlignment::Center)
                .child(Text::caption(ui.text("Screenshots", "スクリーンショット")).tone(TextTone::Secondary)
                    .layout().flex_grow(1.0).flex_shrink(1.0));
            if count > 1 {
                let back = ui.slide.clone();
                let next = back.clone();
                let previous_key = key.clone();
                caption = caption
                    .child(ui.button("image-back", "").leading_symbol(SymbolName::ChevronLeft).accessibility_label(ui.text("Previous image", "前の画像"))
                        .on_click(move || back.set((previous_key.clone(), (index + count - 1) % count))))
                    .child(Text::metadata(format!("{} / {}", index+1, count)))
                    .child(ui.button("image-next", "").leading_symbol(SymbolName::ChevronRight).accessibility_label(ui.text("Next image", "次の画像"))
                        .on_click(move || next.set((key.clone(), (index + 1) % count))));
            }
            let gallery_width = Theme::current().layout.content_max_width / 2.0;
            let gallery = Rc::new(VStack::new().alignment(StackAlignment::Stretch)
                .gap(StackGap::Small)
                .child(Image::new(shots[index].image.clone()).content_mode(ImageContentMode::Fit)
                    .radius(viewkit::theme::CornerRadius::Large)
                    .accessibility_label(format!("{} {}", app.name, index+1)).layout().height(gallery_width * ui_size::PREVIEW_HEIGHT / ui_size::PREVIEW_WIDTH))
                .child(caption));
            let summary = Rc::new(content);
            let columns = HStack::new().alignment(StackAlignment::Center).gap(StackGap::ExtraLarge)
                .child(summary.clone().layout().flex_grow(1.0).flex_shrink(1.0))
                .child(gallery.clone().layout().width(gallery_width));
            content = VStack::new().alignment(StackAlignment::Stretch).gap(StackGap::ExtraLarge)
                .child(ui::StoreLayout {
                    breakpoint: Some(Theme::current().layout.content_max_width),
                    wide: VStack::new().alignment(StackAlignment::Stretch).child(columns),
                    compact: VStack::new().alignment(StackAlignment::Stretch).gap(StackGap::Large)
                        .child(summary).child(gallery),
                });
        }
    }
    content
        .child(
            VStack::new()
                .alignment(StackAlignment::Stretch)
                .gap(StackGap::Small)
                .child(Text::styled(ui.text("About", "アプリについて"), TextRole::TitleSmall))
                .child(Text::body(if app.description.trim().is_empty() {
                    ui.text("No description is available.", "アプリの説明はありません。")
                } else {
                    &app.description
                })),
        )
}

fn library_content(
    storefront: &Storefront,
    selection: &str,
    icons: &[LoadedIcon],
    installed_packages: &[InstalledPackage],
    selected_app: State<Option<String>>,
    release_status: State<ReleaseStatus>,
    pending_release: State<Option<PendingRelease>>,
    inventory: &PackageInventory,
    setup: Rc<setup_progress::SetupProgress>,
    ui: &Rc<StoreUi>,
) -> VStack {
    let updates_only = selection == SELECTION_UPDATES;
    let mut seen = HashSet::new();
    let apps: Vec<&CatalogApp> = storefront
        .sections
        .iter()
        .flat_map(|section| section.apps.iter())
        .filter(|app| {
            seen.insert(app.bundle_id.as_str())
                && installed_package(installed_packages, &app.bundle_id).is_some_and(|installed| {
                    !updates_only || version_is_newer(&app.version, &installed.version)
                })
        })
        .collect();
    let catalog_ids: HashSet<&str> = storefront
        .sections
        .iter()
        .flat_map(|section| section.apps.iter())
        .map(|app| app.bundle_id.as_str())
        .collect();
    let other_packages: Vec<_> = installed_packages
        .iter()
        .filter(|package| {
            !updates_only
                && package.kind == "application"
                && !catalog_ids.contains(package.package_id.as_str())
        })
        .collect();
    let mut content = VStack::new()
        .alignment(StackAlignment::Stretch)
        .gap(StackGap::ExtraLarge);
    if !updates_only { content = content.child(setup); }
    if matches!(inventory, PackageInventory::Loading) {
        return content.child(ui::status_content(
            SymbolName::Internaldrive,
            ui.text("Checking installed applications…", "インストール済みのアプリを確認しています…"),
            "",
        ));
    }
    if let PackageInventory::Failed(error) = inventory {
        return content.child(ui::status_content(
            SymbolName::Warning,
            ui.text("Installed applications could not be loaded.", "インストール済みのアプリを読み込めませんでした。"),
            error,
        ));
    }
    let mut withdrawn = false;
    for stop in &storefront.withdrawals {
        if let Some(package) = installed_package(installed_packages, &stop.bundle_id)
            && package.version == stop.version
        {
            withdrawn = true;
            let mut notice = format!("{} {} · {}", package.name, stop.version, ui.text("Distribution stopped", "配布停止中"));
            if let Some(fixed) = &stop.fixed_version {
                notice.push_str(&format!(" · {} {fixed}", ui.text("Fixed in", "修正版")));
            }
            content = content.child(Text::body(notice));
        }
    }
    if withdrawn && apps.is_empty() && other_packages.is_empty() {
        return content;
    }
    if apps.is_empty() && other_packages.is_empty() {
        return content.child(ui::status_content(
            if updates_only {
                SymbolName::Checkmark
            } else {
                SymbolName::Internaldrive
            },
            if updates_only {
                ui.text("All applications are up to date.", "すべてのアプリが最新です。")
            } else {
                ui.text("No applications are installed.", "インストール済みのアプリがありません。")
            },
            if updates_only {
                ui.text("Updates for your installed applications will appear here.", "利用可能なアップデートがここに表示されます。")
            } else {
                ui.text("Applications you install will appear here.", "インストールしたアプリがここに表示されます。")
            },
        ));
    }
    let has_catalogued_apps = !apps.is_empty();
    if has_catalogued_apps {
        content = content.child(List::new().rows(apps.into_iter().map(|app| {
            app_tile(
                app,
                icons,
                selected_app.clone(),
                release_status.clone(),
                pending_release.clone(),
                installed_packages,
                ui,
            )
        })));
    }
    if !other_packages.is_empty() {
        let heading = if has_catalogued_apps {
            ui.text("Other Installed Applications", "その他のインストール済みアプリ")
        } else {
            ui.text("Installed Applications", "インストール済みのアプリ")
        };
        content = content.child(SettingsSection::new(heading).rows(
            other_packages.into_iter().map(|package| {
                settings_value(
                    package.name.clone(),
                    if package.built_in {
                        ui.text("Included with mochiOS", "mochiOSに付属")
                    } else {
                        ui.text("Not listed in this catalog", "このカタログへの掲載なし")
                    },
                    package.version.clone(),
                )
            }),
        ));
    }
    content
}

fn loading_content(ui: &StoreUi) -> VStack {
    ui::loading_status(
        ui.text("Loading applications…", "アプリを読み込んでいます…"),
        ui.text("Connecting to App Store.", "App Storeに接続しています。"),
    )
}

fn error_content(ui: &StoreUi) -> VStack {
    ui::status_content(
        SymbolName::Warning,
        ui.text("App Store is unavailable", "App Storeに接続できません"),
        ui.text(
            "The catalog could not be loaded. Check the network connection and reopen App Store.",
            "カタログを読み込めませんでした。ネットワーク接続を確認し、App Storeを開き直してください。",
        ),
    )
}

fn detail(
    catalog: &CatalogStatus,
    search: State<String>,
    selection: State<String>,
    icons: State<Vec<LoadedIcon>>,
    selected_app: State<Option<String>>,
    release_status: State<ReleaseStatus>,
    pending_release: State<Option<PendingRelease>>,
    pending_install: State<Option<PendingInstall>>,
    install_status: State<InstallStatus>,
    installed_packages: State<Vec<InstalledPackage>>,
    inventory: State<PackageInventory>,
    setup: Rc<setup_progress::SetupProgress>,
    ui: &Rc<StoreUi>,
) -> VStack {
    let is_detail = selected_app.get().is_some();
    if !is_detail { ui.channel.borrow_mut().take(); }
    let back_selection = selected_app.clone();
    let selected_page = selection.get();
    let query = search.get();
    let browsing_library = query.trim().is_empty()
        && matches!(selected_page.as_str(), SELECTION_INSTALLED | SELECTION_UPDATES);
    let page_title = ui::page_title(ui.language, &selected_page, &query);
    let refresh_packages = installed_packages.clone();
    let refresh_inventory = inventory.clone();
    let content = match catalog {
        CatalogStatus::Ready(storefront) if selected_app.get().is_some() => {
            let selected = selected_app.get().unwrap_or_default();
            match catalog_app(storefront, &selected) {
                Some(app) => app_detail(
                    pending_release.clone(),
                    app,
                    &icons.get(),
                    release_status.clone(),
                    pending_install.clone(),
                    install_status.clone(),
                    installed_packages.clone(),
                    &inventory.get(),
                    ui,
                ),
                None => catalog_content(
                    storefront,
                    &search.get(),
                    &selection.get(),
                    &icons.get(),
                    selected_app.clone(),
                    release_status.clone(),
                    pending_release.clone(),
                    &installed_packages.get(),
                    ui,
                ),
            }
        }
        CatalogStatus::Ready(storefront) if browsing_library => {
            library_content(
                storefront,
                &selection.get(),
                &icons.get(),
                &installed_packages.get(),
                selected_app.clone(),
                release_status.clone(),
                pending_release.clone(),
                &inventory.get(),
                setup.clone(),
                ui,
            )
        }
        CatalogStatus::Ready(storefront) => catalog_content(
            storefront,
            &search.get(),
            &selection.get(),
            &icons.get(),
            selected_app,
            release_status,
            pending_release,
            &installed_packages.get(),
            ui,
        ),
        CatalogStatus::Loading | CatalogStatus::Failed
            if browsing_library && selected_page == SELECTION_INSTALLED =>
        {
            library_content(
                &Storefront { sections: Vec::new(), categories: Vec::new(), withdrawals: Vec::new() },
                &selected_page,
                &icons.get(),
                &installed_packages.get(),
                selected_app, release_status, pending_release,
                &inventory.get(), setup, ui,
            )
        }
        CatalogStatus::Loading if browsing_library => ui::loading_status(
            ui.text("Checking for updates…", "アップデートを確認しています…"),
            "",
        ),
        CatalogStatus::Failed if browsing_library => ui::status_content(
            SymbolName::Warning,
            ui.text("Updates could not be checked.", "アップデートを確認できませんでした。"),
            ui.text(
                "Check the network connection and reopen App Store.",
                "ネットワーク接続を確認し、App Storeを開き直してください。",
            ),
        ),
        CatalogStatus::Loading => loading_content(ui),
        CatalogStatus::Failed => error_content(ui),
    };

    let surface = ContentArea::pane(content);
    let mut toolbar = ActionToolbar::new(ui.toolbar.clone()).title(if is_detail {
        ""
    } else {
        &page_title
    });
    if is_detail {
        toolbar = toolbar.leading(
            ui::ToolbarAction::Back,
            ui.button("back", ui.text("Back", "戻る"))
                .leading_symbol(SymbolName::ChevronLeft)
                .on_click(move || back_selection.set(None)),
        );
    }
    let mut page = VStack::new()
        .alignment(StackAlignment::Stretch)
        .gap(StackGap::None);
    if is_detail || selected_page != SELECTION_ALL || !query.trim().is_empty() {
        page = page.child(Toolbar::new(toolbar));
    }
    let page = page.child(RefreshOnActivate {
            operation: install_status.clone(),
            installed_packages: refresh_packages,
            inventory: refresh_inventory,
        });
    let scroll = if is_detail {
        ui.detail_scroll.clone()
    } else {
        ui.browse_scroll.clone()
    };
    page.child(
        Surface::pane()
            .content(
                Scroll::new(scroll)
                    .axis(ScrollAxis::Vertical)
                    .content(surface),
            )
            .layout()
            .flex_grow(1.0)
            .flex_shrink(1.0),
    )
}

#[derive(Clone)]
struct LoadedIcon {
    bundle_id: String,
    image: ImageData,
}

fn decode_icon(bytes: &[u8]) -> Option<ImageData> {
    let image = ImageData::decode(bytes).ok()?;
    (image.width() <= MAX_ICON_DIMENSION && image.height() <= MAX_ICON_DIMENSION).then_some(image)
}

struct AppStoreApp {
    ui: Rc<StoreUi>,
    setup: Rc<setup_progress::SetupProgress>,
    catalog: CatalogStatus,
    catalog_revision: State<u64>,
    pending_catalog: Option<u64>,
    search: State<String>,
    selection: State<String>,
    selected_app: State<Option<String>>,
    release_status: State<ReleaseStatus>,
    install_status: State<InstallStatus>,
    pending_release: State<Option<PendingRelease>>,
    pending_install: State<Option<PendingInstall>>,
    media: media::Queue,
    installed_packages: State<Vec<InstalledPackage>>,
    inventory: State<PackageInventory>,
    inventory_subscription: Option<UiSubscription>,
}

impl App for AppStoreApp {
    type Body = ui::StoreLayout;

    fn new() -> Self {
        let language = Language::current();
        Self {
            ui: Rc::new(StoreUi::new(language)),
            setup: setup_progress::SetupProgress::new(language),
            catalog: CatalogStatus::Loading,
            catalog_revision: State::new(0),
            pending_catalog: None,
            search: State::new(String::new()),
            selection: State::new(String::from(SELECTION_ALL)),
            selected_app: State::new(None),
            release_status: State::new(ReleaseStatus::Idle),
            install_status: State::new(InstallStatus::Idle),
            pending_release: State::new(None),
            pending_install: State::new(None),
            media: media::Queue::default(),
            installed_packages: State::new(Vec::new()),
            inventory: State::new(PackageInventory::Loading),
            inventory_subscription: None,
        }
    }

    fn window(&self) -> WindowOptions {
        WindowOptions::new("App Store").compact()
    }

    fn body(&self, _context: &ViewContext) -> Self::Body {
        self.store_view()
    }

    fn first_frame_presented(&mut self) {
        #[cfg(target_os = "mochios")]
        self.setup.start_after_first_frame();

        self.reload_store();
    }

    fn reopened(&mut self) {
        if self.pending_catalog.is_some() || self.pending_release.get().is_some()
            || self.pending_install.get().is_some()
            || matches!(self.inventory.get(), PackageInventory::Loading)
            || matches!(self.install_status.get(), InstallStatus::Installing { .. } | InstallStatus::Removing { .. })
        {
            return;
        }
        self.selected_app.set(None);
        self.release_status.set(ReleaseStatus::Idle);
        self.install_status.set(InstallStatus::Idle);
        self.reload_store();
    }

    fn handle_platform_message(&mut self, message: &[u8]) -> bool {
        let Some(request_id) = api::response_request_id(message) else {
            return false;
        };
        if self.pending_catalog == Some(request_id) {
            let Some((_, result)) = api::finish_storefront_request(message) else {
                return false;
            };
            self.pending_catalog = None;
            match result {
                Ok(storefront) => {
                    self.media.catalog(&storefront, &self.ui.icons);
                    self.catalog = CatalogStatus::Ready(storefront);
                }
                Err(error) => {
                    let _ = writeln!(std::io::stderr(), "App Store catalog: {error}");
                    self.catalog = CatalogStatus::Failed;
                }
            }
            self.catalog_revision.update(|revision| {
                *revision = revision.wrapping_add(1);
            });
            return true;
        }
        if self.media.handle(request_id, message, &self.ui.icons) {
            return true;
        }
        if let Some(pending) = self.pending_release.get()
            && pending.request_id == request_id
        {
            let Some((_, result)) = api::finish_release_request(message) else {
                return false;
            };
            self.pending_release.set(None);
            set_release_result(pending.beta, &pending.bundle_id, result, &self.release_status);
            if let ReleaseStatus::Ready(release, _) = self.release_status.get() {
                self.media.listing(release, &self.ui.icons);
            }
            return true;
        }
        if request_id & REQUEST_KIND_MASK == RELEASE_REQUEST_PREFIX {
            let _ = api::finish_release_request(message);
            return true;
        }
        if let Some(pending) = self.pending_install.get()
            && pending.request_id == request_id
        {
            let Some((_, result)) = api::finish_package_request(message) else {
                return false;
            };
            self.pending_install.set(None);
            match result {
                Ok(bytes) => consume_package_chunk(
                    pending,
                    bytes,
                    &self.pending_install,
                    &self.install_status,
                    &self.installed_packages,
                ),
                Err(error) => fail_install(
                    &pending,
                    error.to_string(),
                    &self.pending_install,
                    &self.install_status,
                ),
            }
            return true;
        }
        false
    }
}

impl AppStoreApp {
    fn reload_store(&mut self) {
        self.inventory.set(PackageInventory::Loading);
        match load_installed_packages(self.installed_packages.clone(), self.inventory.clone()) {
            Ok(subscription) => self.inventory_subscription = Some(subscription),
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "App Store inventory worker: {error}");
                self.inventory.set(PackageInventory::Failed(self.ui.text(
                    "Reading installed applications could not start.",
                    "インストール済みのアプリを読み込めませんでした。",
                ).into()));
            }
        }

        let request_id = next_request_id(STOREFRONT_REQUEST_PREFIX);
        match api::start_storefront_request(request_id) {
            Ok(DataRequest::Pending) => self.pending_catalog = Some(request_id),
            Ok(DataRequest::Ready(storefront)) => {
                self.media.catalog(&storefront, &self.ui.icons);
                self.catalog = CatalogStatus::Ready(storefront);
                self.catalog_revision.update(|revision| *revision = revision.wrapping_add(1));
            }
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "App Store catalog: {error}");
                self.catalog = CatalogStatus::Failed;
                self.catalog_revision.update(|revision| *revision = revision.wrapping_add(1));
            }
        }
    }

    fn store_view(&self) -> ui::StoreLayout {
        let _ = self.catalog_revision.get();
        let storefront = match &self.catalog {
            CatalogStatus::Ready(storefront) => Some(storefront),
            CatalogStatus::Loading | CatalogStatus::Failed => None,
        };
        let detail = detail(
            &self.catalog,
            self.search.clone(),
            self.selection.clone(),
            self.ui.icons.clone(),
            self.selected_app.clone(),
            self.release_status.clone(),
            self.pending_release.clone(),
            self.pending_install.clone(),
            self.install_status.clone(),
            self.installed_packages.clone(),
            self.inventory.clone(),
            self.setup.clone(),
            &self.ui,
        );
        let page = Rc::new(detail);
        let wide = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::None)
            .child(Toolbar::new(ui::top_bar(storefront, self.search.clone(),
                self.selection.clone(), self.selected_app.clone(), &self.ui)))
            .child(page.clone().layout().flex_grow(1.0).flex_shrink(1.0));
        let compact = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::None)
            .child(Toolbar::new(ui::compact_navigation(
                storefront,
                self.search.clone(),
                self.selection.clone(),
                self.selected_app.clone(),
                &self.ui,
            )))
            .child(page.layout().flex_grow(1.0));
        ui::StoreLayout { breakpoint: None, wide, compact }
    }
}

fn main() -> Result<(), ViewKitError> {
    if std::env::args().any(|argument| argument == "--install-standard-apps") {
        if let Err(error) = standard_apps::run() {
            let _ = writeln!(std::io::stderr(), "App Store setup: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    appcore::run::<AppStoreApp>()
}

#[cfg(test)]
mod tests {
    use super::{
        CatalogApp, ReleaseResponse, Storefront, app_matches_search, compatible_release,
        grouped_apps, package_digest_matches, version_is_newer,
    };

    #[test]
    fn search_from_a_detail_page_updates_results_and_survives_reconstruction() {
        use super::*;
        use viewkit::typography::TextMeasurer;
        let ui = Rc::new(StoreUi::new(Language::English));
        let query = State::new(String::new());
        let selected = State::new(Some(String::from("org.example.app")));
        ui.search.set_focused(true);
        let make_search = || StoreSearch {
            field: TextField::with_interaction(ui.search.clone()),
            input: ui.search.clone(),
            query: query.clone(),
            selected_app: selected.clone(),
            scroll: ui.browse_scroll.clone(),
        };
        let theme = Theme::LIGHT;
        let mut text = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        let bounds = Rect::new(0.0, 0.0, 216.0, 30.0);
        make_search().handle_event(
            bounds,
            &ViewEvent::TextInput {
                text: String::from("note"),
            },
            &mut context,
        );
        assert_eq!(query.get(), "note");
        assert!(selected.get().is_none());
        make_search().handle_event(
            bounds,
            &ViewEvent::TextInput {
                text: String::from("s"),
            },
            &mut context,
        );
        assert_eq!(query.get(), "notes");
        assert!(ui.search.is_focused());
    }

    #[test]
    fn global_search_finds_apps_outside_the_selected_category() {
        use super::*;
        use viewkit::{
            draw_command::{DisplayList, DrawCommand},
            typography::TextMeasurer,
        };
        let storefront: Storefront = serde_json::from_str(r#"{"sections":[{"title":"Apps","apps":[
            {"bundle_id":"org.example.notes","name":"Notes","version":"1.0","developer":"mochiOS","category":"Productivity"},
            {"bundle_id":"org.example.paint","name":"Paint","version":"1.0","developer":"mochiOS","category":"Graphics"}
        ]}]}"#).unwrap();
        let ui = Rc::new(StoreUi::new(Language::English));
        let content = catalog_content(
            &storefront,
            "Paint",
            "category:Productivity",
            &[],
            State::new(None),
            State::new(ReleaseStatus::Idle),
            State::new(None),
            &[],
            &ui,
        );
        let mut list = DisplayList::new();
        let theme = Theme::LIGHT;
        let mut text = TextMeasurer::new();
        content.paint(
            Rect::new(0.0, 0.0, 752.0, 500.0),
            &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text),
        );
        assert!(list.commands().iter().any(|cmd| matches!(cmd,
            DrawCommand::DrawText { command } if command.text == "Paint")));
    }

    #[test]
    fn update_preferences_only_offer_stable_store_applications() {
        let mut package = super::InstalledPackage {
            package_id: "org.example.editor".into(), name: "Editor".into(),
            version: "1.0.0".into(), kind: "binary".into(), built_in: false,
            removable: true, store: true, auto_update: false,
        };
        assert!(!package.can_enable_updates());
        package.kind = "application".into();
        assert!(package.can_enable_updates());
        for v in ["1.2", "1.2.3.4", "1.02.3", "1.2.3-beta.1", "1.2.+3"] {
            package.version = v.into();
            assert!(!package.can_enable_updates());
        }
        package.version = "1.2.3".into();
        package.store = false;
        assert!(!package.can_enable_updates());
    }

    #[test]
    fn update_versions_are_compared_numerically() {
        assert!(version_is_newer("1.0.0-beta.10", "1.0.0-beta.9"));
        assert!(!version_is_newer("1.0.0-beta.9", "1.0.0-beta.10"));
        assert!(version_is_newer("1.10.0", "1.9.9"));
        assert!(version_is_newer("2.0", "1.99.99"));
        assert!(version_is_newer("1.0.0", "1.0.0-beta.1"));
        assert!(!version_is_newer("1.0", "1.0.0"));
        assert!(!version_is_newer("development", "1.0.0"));
    }

    #[test]
    fn catalog_search_matches_visible_app_details() {
        let app = CatalogApp {
            bundle_id: String::from("org.mochios.notes"),
            name: String::from("Notes"),
            version: String::from("1.0"),
            developer: String::from("mochiOS"),
            description: String::from("Write ideas"),
            subtitle: Some(String::from("Quick capture")),
            category: String::from("Productivity"),
            icon: None,
        };
        assert!(app_matches_search(&app, "notes"));
        assert!(app_matches_search(&app, "QUICK"));
        assert!(app_matches_search(&app, "write"));
        assert!(!app_matches_search(&app, "calendar"));
    }

    #[test]
    fn catalog_uses_api_category_and_deduplicates_apps() {
        let storefront: Storefront = serde_json::from_str(
            r#"{
                "categories": [{"name":"Development","slug":"development"}],
                "sections": [
                    {"title":"Apps","apps":[{
                        "bundle_id":"com.example.testapp",
                        "name":"TestApp",
                        "version":"0.1.0",
                        "developer":"tas0dev",
                        "description":"Test Application for mochiOS",
                        "category":"Development",
                        "icon":"https://github.com/mochiOS.png"
                    }]},
                    {"title":"Featured","apps":[{
                        "bundle_id":"com.example.testapp",
                        "name":"TestApp",
                        "version":"0.1.0",
                        "developer":"tas0dev",
                        "description":"Test Application for mochiOS",
                        "category":"Development"
                    }]}
                ]
            }"#,
        )
        .expect("storefront fixture");

        let groups = grouped_apps(&storefront, "", None);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "Development");
        assert_eq!(groups[0].1.len(), 1);
        assert_eq!(groups[0].1[0].name, "TestApp");
        assert_eq!(
            groups[0].1[0].icon.as_deref(),
            Some("https://github.com/mochiOS.png")
        );

        let development = grouped_apps(&storefront, "", Some("Development"));
        assert_eq!(development.len(), 1);
        assert_eq!(development[0].1.len(), 1);
        assert!(grouped_apps(&storefront, "", Some("Productivity")).is_empty());
    }

    #[test]
    fn channels_and_withdrawals_are_separate() {
        let response = |version: &str, stops: &str| -> ReleaseResponse {
            serde_json::from_str(&format!(r#"{{"bundle_id":"a.b","releases":[{{"bundle_id":"a.b","release_id":"r","version":"{version}","architecture":"x86_64","abi":"mochios-1","size":512,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}],"withdrawals":{stops}}}"#)).unwrap()
        };
        assert!(super::select_channel(response("1.0.0-beta.1", "[]"), "a.b", true).is_ok());
        assert!(super::automatic_release(response("2.0.0", "[]"), "a.b", "1.0.0").unwrap().is_some());
        for installed in ["2.0.0", "3.0.0", "1.0.0-beta.1"] {
            assert!(super::automatic_release(response("2.0.0", "[]"), "a.b", installed).unwrap().is_none());
        }
        assert!(super::automatic_release(response("2.0.0", r#"[{"bundle_id":"a.b","version":"1.0.0"}]"#), "a.b", "1.0.0").unwrap().is_none());
        assert!(compatible_release(response("1.0.0-beta.1", "[]"), "a.b").is_err());
        assert!(compatible_release(response("1.0.0", r#"[{"bundle_id":"a.b","version":"1.0.0"}]"#), "a.b").is_err());
    }

    #[test]
    fn release_selection_requires_exact_architecture_and_abi() {
        let valid: ReleaseResponse = serde_json::from_str(
            r#"{
                "bundle_id":"com.example.testapp",
                "releases":[{
                    "release_id":"release-1",
                    "bundle_id":"com.example.testapp",
                    "version":"1.0.0",
                    "size":5152,
                    "sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "architecture":"x86_64",
                    "abi":"mochios-1"
                }]
            }"#,
        )
        .expect("release fixture");
        assert!(
            compatible_release(valid, "com.example.testapp")
                .expect("valid release")
                .is_some()
        );

        let unknown: ReleaseResponse = serde_json::from_str(
            r#"{
                "bundle_id":"com.example.testapp",
                "releases":[{
                    "release_id":"legacy",
                    "bundle_id":"com.example.testapp",
                    "version":"0.1.0",
                    "size":5152,
                    "sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "architecture":null,
                    "abi":null
                }]
            }"#,
        )
        .expect("legacy fixture");
        assert!(compatible_release(unknown, "com.example.testapp").is_err());
    }

    #[test]
    fn downloaded_package_digest_is_checked() {
        assert!(package_digest_matches(
            b"mochiOS",
            "9f6f72aa042fc8677bdb3730c950ec73ae0c9bcbac22d286ba66b53623637a69"
        ));
        assert!(!package_digest_matches(
            b"tampered",
            "9f6f72aa042fc8677bdb3730c950ec73ae0c9bcbac22d286ba66b53623637a69"
        ));
        assert!(!package_digest_matches(b"mochiOS", "not-a-digest"));
    }
}
