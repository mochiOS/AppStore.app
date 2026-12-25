//! App Store-specific composition of standard ViewKit controls.
use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ToolbarAction {
    Back,
}

pub(super) fn status_content(
    symbol: SymbolName,
    title: impl Into<String>,
    description: impl Into<String>,
) -> VStack {
    status(Icon::new(symbol), Text::styled(title, TextRole::TitleSmall), description)
}

pub(super) fn loading_status(title: &str, description: &str) -> VStack {
    status(
        ProgressBar::indeterminate().circular().wavy().accessibility_label(title),
        Text::styled(title, TextRole::TitleSmall).accessibility_hidden(true),
        description,
    )
}

fn status(marker: impl View + 'static, title: Text, description: impl Into<String>) -> VStack {
    let content = VStack::new()
        .distribution(StackDistribution::Center)
        .child(marker)
        .child(title.alignment(TextAlignment::Center));
    let description = description.into();
    if description.is_empty() {
        return content;
    }
    content.child(Text::body(description).tone(TextTone::Secondary).alignment(TextAlignment::Center))
}

pub(super) struct CachedPicker {
    options: Vec<(String, String)>,
    selection: String,
    picker: Rc<Picker>,
}

pub(super) fn page_title(language: Language, selection: &str, query: &str) -> String {
    if !query.trim().is_empty() {
        return language.text("Search Results", "検索結果").into();
    }
    match selection {
        SELECTION_UPDATES => language.text("Updates", "アップデート").into(),
        SELECTION_INSTALLED => language.text("Installed", "インストール済み").into(),
        _ => selection
            .strip_prefix("category:")
            .unwrap_or(language.text("Discover", "見つける"))
            .into(),
    }
}

fn navigate(
    target: &str,
    search: &State<String>,
    selection: &State<String>,
    selected_app: &State<Option<String>>,
    ui: &StoreUi,
) {
    search.set(String::new());
    ui.search.set_value(String::new());
    ui.browse_scroll.reset();
    selection.set(target.into());
    selected_app.set(None);
}

fn navigation_picker(
    storefront: Option<&Storefront>,
    search: State<String>,
    selection: State<String>,
    selected_app: State<Option<String>>,
    ui: &Rc<StoreUi>,
) -> Rc<Picker> {
    let mut options = vec![(page_title(ui.language, SELECTION_ALL, ""), SELECTION_ALL.into())];
    if let Some(storefront) = storefront {
        options.extend(
            storefront
                .categories
                .iter()
                .map(|category| (category.name.clone(), category_selection(&category.name))),
        );
    }
    options.extend([
        (page_title(ui.language, SELECTION_UPDATES, ""), SELECTION_UPDATES.into()),
        (page_title(ui.language, SELECTION_INSTALLED, ""), SELECTION_INSTALLED.into()),
    ]);
    let current = selection.get();
    if let Some(cached) = ui.compact_picker.borrow().as_ref()
        && cached.options == options
        && cached.selection == current
    {
        return cached.picker.clone();
    }
    let mut picker = Picker::new(page_title(ui.language, &current, ""));
    for (label, target) in &options {
        let (search, selection, selected_app, target) = (
            search.clone(),
            selection.clone(),
            selected_app.clone(),
            target.clone(),
        );
        // Avoid retaining StoreUi through a picker cached inside StoreUi itself.
        let weak = Rc::downgrade(ui);
        picker = picker.option(label, move || {
            if let Some(ui) = weak.upgrade() {
                navigate(&target, &search, &selection, &selected_app, &ui);
            }
        });
    }
    let picker = Rc::new(picker);
    *ui.compact_picker.borrow_mut() = Some(CachedPicker {
        options,
        selection: current,
        picker: picker.clone(),
    });
    picker
}

pub(super) struct Channel {
    id: String,
    enabled: bool,
    beta: Rc<std::cell::Cell<bool>>,
    picker: Rc<Picker>,
}

pub(super) fn channel_picker(
    ui: &StoreUi, id: &str, status: State<ReleaseStatus>,
    pending: State<Option<PendingRelease>>, busy: bool,
) -> Rc<Picker> {
    let enabled = !busy && pending.get().is_none();
    let mut slot = ui.channel.borrow_mut();
    let current = slot.as_ref().filter(|c| c.id == id);
    let beta = current.map(|c| c.beta.clone()).unwrap_or_default();
    if let ReleaseStatus::Ready(release, _) = status.get() {
        beta.set(release.version.contains("-beta."));
    }
    let label = if beta.get() { "Beta" } else { "Stable" };
    if let Some(c) = current.filter(|c| c.enabled == enabled) {
        c.picker.set_label(label);
        return c.picker.clone();
    }
    let mut menu = Picker::new(label).enabled(enabled).radius(CornerRadius::Full)
        .accessibility_label(ui.text("Release channel", "配布チャンネル"));
    for (flag, name) in [(false, "Stable"), (true, "Beta")] {
        let (id, beta, status, pending) = (id.to_owned(), beta.clone(), status.clone(), pending.clone());
        let images = ui.icons.clone();
        menu = menu.option(name, move || {
            beta.set(flag);
            request_channel(&id, flag, &status, &pending, &images);
        });
    }
    let picker = Rc::new(menu);
    *slot = Some(Channel { id: id.to_owned(), enabled, beta, picker: picker.clone() });
    picker
}

pub(super) fn top_bar(
    storefront: Option<&Storefront>, search: State<String>, selection: State<String>,
    selected_app: State<Option<String>>, ui: &Rc<StoreUi>,
) -> HStack {
    let current = selection.get();
    let link = |target: &'static str| {
        let (search, selection, selected_app, ui) =
            (search.clone(), selection.clone(), selected_app.clone(), ui.clone());
        ui.button(target, page_title(ui.language, target, ""))
            .style(if current == target && search.get().is_empty() && selected_app.get().is_none() {
                ButtonStyle::Standard
            } else { ButtonStyle::Ghost })
            .radius(CornerRadius::Full)
            .on_click(move || navigate(target, &search, &selection, &selected_app, &ui))
    };
    let mut bar = HStack::new().alignment(StackAlignment::Center).gap(StackGap::Small)
        .child(Text::styled("mochiOS AppStore", TextRole::TitleSmall));
    let field = StoreSearch {
        field: TextField::with_interaction(ui.search.clone())
            .placeholder(ui.text("Search Apps", "アプリを検索")).leading_symbol(SymbolName::Search),
        query: search.clone(), selected_app: selected_app.clone(),
        scroll: ui.browse_scroll.clone(), input: ui.search.clone(),
    }.layout().flex_grow(1.0).flex_shrink(1.0);
    if local_preview() {
        return bar.child(field);
    }
    bar = bar.child(link(SELECTION_ALL));
    if let Some(store) = storefront.filter(|s| !s.categories.is_empty()) {
        let options: Vec<_> = store.categories.iter()
            .map(|c| (c.name.clone(), category_selection(&c.name))).collect();
        let mut slot = ui.categories.borrow_mut();
        if slot.as_ref().is_none_or(|c| c.options != options) {
            let mut menu = Picker::new(ui.text("Categories", "カテゴリー")).toolbar();
            for (label, target) in &options {
                let (search, selection, app, weak, target) = (search.clone(), selection.clone(),
                    selected_app.clone(), Rc::downgrade(ui), target.clone());
                menu = menu.option(label, move || {
                    if let Some(ui) = weak.upgrade() {
                        navigate(&target, &search, &selection, &app, &ui);
                    }
                });
            }
            *slot = Some(CachedPicker { options, selection: String::new(), picker: Rc::new(menu) });
        }
        if let Some(c) = slot.as_ref() { bar = bar.child(c.picker.clone()); }
    }
    bar.child(field)
    .child(link(SELECTION_UPDATES))
    .child(link(SELECTION_INSTALLED))
}

pub(super) fn compact_navigation(
    storefront: Option<&Storefront>,
    search: State<String>,
    selection: State<String>,
    selected_app: State<Option<String>>,
    ui: &Rc<StoreUi>,
) -> VStack {
    let picker = navigation_picker(
        storefront,
        search.clone(),
        selection,
        selected_app.clone(),
        ui,
    );
    VStack::new()
        .alignment(StackAlignment::Stretch)
        .gap(StackGap::Small)
        .child(picker)
        .child(StoreSearch {
            field: TextField::with_interaction(ui.search.clone())
                .placeholder(ui.text("Search Apps", "アプリを検索"))
                .leading_symbol(SymbolName::Search),
            query: search,
            selected_app,
            scroll: ui.browse_scroll.clone(),
            input: ui.search.clone(),
        })
}

pub(super) struct StoreLayout {
    pub(super) breakpoint: Option<f32>,
    pub(super) wide: VStack,
    pub(super) compact: VStack,
}
impl StoreLayout {

    fn centered(mut bounds: Rect, theme: &Theme) -> Rect {
        let width = bounds.size.width.min(theme.layout.standard_window_width);
        bounds.origin.x += (bounds.size.width - width) * 0.5;
        bounds.size.width = width;
        bounds
    }

    fn content(&self, width: f32, theme: &Theme) -> &dyn View {
        if width >= self.breakpoint.unwrap_or(theme.layout.compact_window_width) {
            &self.wide
        } else {
            &self.compact
        }
    }
}
impl View for StoreLayout {
    fn measure(&self, c: Constraints, context: &mut MeasureContext<'_>) -> Size {
        let mut inner = c;
        inner.maximum.width = c.maximum.width.min(context.theme.layout.standard_window_width);
        inner.minimum.width = c.minimum.width.min(inner.maximum.width);
        let mut size = self.content(inner.maximum.width, context.theme).measure(inner, context);
        size.width = size.width.max(c.minimum.width);
        size
    }
    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        let bounds = Self::centered(bounds, context.theme);
        self.content(bounds.size.width, context.theme)
            .paint(bounds, context);
    }
    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        let bounds = Self::centered(bounds, context.theme());
        self.content(bounds.size.width, context.theme())
            .handle_event(bounds, event, context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use viewkit::{
        accessibility::{AccessibilityNode, AccessibilityRole},
        draw_command::{DisplayList, DrawCommand},
        platform::PointerButton,
        typography::TextMeasurer,
    };

    fn store() -> AppStoreApp {
        let catalog = serde_json::from_str(r#"{"categories":[{"name":"Productivity"}],"sections":[{"title":"Featured","apps":[
            {"bundle_id":"org.example.notes","name":"Notes","version":"1.0.0","developer":"Example","description":"Capture ideas and organize your notes.","subtitle":"Your ideas, together","category":"Productivity"}
        ]}]}"#).unwrap();
        AppStoreApp {
            ui: Rc::new(StoreUi::new(Language::English)),
            setup: crate::setup_progress::SetupProgress::new(Language::English),
            catalog: CatalogStatus::Ready(catalog),
            catalog_revision: State::new(0),
            pending_catalog: None,
            search: State::new(String::new()),
            selection: State::new(SELECTION_ALL.into()),
            selected_app: State::new(None),
            release_status: State::new(ReleaseStatus::Idle),
            install_status: State::new(InstallStatus::Idle),
            pending_release: State::new(None),
            pending_install: State::new(None),
            media: media::Queue::default(),
            installed_packages: State::new(Vec::new()),
            inventory: State::new(PackageInventory::Ready),
            inventory_subscription: None,
        }
    }

    #[test]
    fn offline_catalog_and_navigation_follow_the_system_language_at_both_widths() {
        for (language, title, call_to_recover, search, installed) in [
            (
                Language::English,
                "App Store is unavailable",
                "The catalog could not be loaded. Check the network connection and reopen App Store.",
                "Search Apps",
                "Installed",
            ),
            (
                Language::Japanese,
                "App Storeに接続できません",
                "カタログを読み込めませんでした。ネットワーク接続を確認し、App Storeを開き直してください。",
                "アプリを検索",
                "インストール済み",
            ),
        ] {
            let mut app = store();
            app.ui = Rc::new(StoreUi::new(language));
            app.catalog = CatalogStatus::Failed;
            for appearance in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                for width in [540.0, 1080.0] {
                    let (list, _) = paint(&app, width, &appearance);
                    let shown = |label| list.commands().iter().any(|draw| matches!(draw,
                        DrawCommand::DrawText { command } if command.text == label));
                    assert!(shown(title));
                    assert!(shown(call_to_recover));
                    assert!(shown(search));
                }
                app.selection.set(SELECTION_INSTALLED.into());
                let (list, _) = paint(&app, 1080.0, &appearance);
                assert!(list.commands().iter().any(|draw| matches!(draw,
                    DrawCommand::DrawText { command } if command.text == installed)));
                app.selection.set(SELECTION_ALL.into());
            }
        }
    }

    #[test]
    fn the_initial_frame_and_pending_library_render_before_services_respond() {
        let mut app = AppStoreApp::new();
        app.ui = Rc::new(StoreUi::new(Language::English));
        assert!(matches!(app.catalog, CatalogStatus::Loading));
        assert!(app.pending_catalog.is_none());
        assert!(app.inventory_subscription.is_none());

        for theme in [&Theme::MATERIAL_LIGHT, &Theme::MATERIAL_DARK] {
            for width in [540.0, 1080.0] {
                let (list, _) = paint(&app, width, theme);
                assert!(list.commands().iter().any(|command| matches!(command,
                    DrawCommand::DrawText { command } if command.text == "Loading applications…")));

                app.selection.set(SELECTION_INSTALLED.into());
                let (list, _) = paint(&app, width, theme);
                assert!(list.commands().iter().any(|command| matches!(command,
                    DrawCommand::DrawText { command } if command.text == "Checking installed applications…")));
                assert!(!list.commands().iter().any(|command| matches!(command,
                    DrawCommand::DrawText { command } if command.text == "No applications are installed.")));
                app.selection.set(SELECTION_ALL.into());
            }
        }
    }

    #[test]
    fn package_actions_stay_disabled_until_the_inventory_is_available() {
        let app = store();
        app.selected_app.set(Some("org.example.notes".into()));
        app.release_status.set(ReleaseStatus::Ready(release(), vec![]));
        app.inventory.set(PackageInventory::Loading);
        let (_, nodes) = paint(&app, 1080.0, &Theme::MATERIAL_LIGHT);
        assert!(nodes.iter().any(|node| node.label.as_deref() == Some("Checking…") && !node.enabled));
        assert!(!nodes.iter().any(|node| node.label.as_deref() == Some("Get") && node.enabled));

        app.inventory.set(PackageInventory::Ready);
        let (_, nodes) = paint(&app, 1080.0, &Theme::MATERIAL_LIGHT);
        assert!(nodes.iter().any(|node| node.label.as_deref() == Some("Get") && node.enabled));
    }

    #[test]
    fn local_library_remains_available_when_the_remote_catalog_fails() {
        let mut app = store();
        app.catalog = CatalogStatus::Failed;
        app.selection.set(crate::SELECTION_INSTALLED.into());
        app.installed_packages.set(vec![crate::InstalledPackage {
            package_id: "org.example.notes".into(), name: "Notes".into(),
            version: "1.0".into(), kind: "application".into(), built_in: false, removable: true, store: false, auto_update: false,
        }]);
        let (list, _) = paint(&app, 1000., &Theme::LIGHT);
        let labels: Vec<_> = list.commands().iter().filter_map(|command| match command {
            DrawCommand::DrawText { command } => Some(command.text.as_str()), _ => None,
        }).collect();
        assert!(labels.contains(&"Notes"));
        assert!(!labels.contains(&"App Store is unavailable"));
    }
    #[test]
    fn unavailable_updates_never_look_current_and_installed_apps_remain_visible() {
        for (language, checking, unavailable, current, local_heading, updates, installed) in [
            (Language::English, "Checking for updates…", "Updates could not be checked.",
                "All applications are up to date.", "Installed Applications", "Updates", "Installed"),
            (Language::Japanese, "アップデートを確認しています…", "アップデートを確認できませんでした。",
                "すべてのアプリが最新です。", "インストール済みのアプリ", "アップデート", "インストール済み"),
        ] {
            for theme in [&Theme::MATERIAL_LIGHT, &Theme::MATERIAL_DARK] {
                let mut app = store();
                app.ui = Rc::new(StoreUi::new(language));
                app.installed_packages.set(vec![InstalledPackage {
                    package_id: "org.example.notes".into(), name: "Notes".into(),
                    version: "1.0.0".into(), kind: "application".into(),
                    built_in: true, removable: false, store: false, auto_update: false,
                }]);
                let view_bounds = Rect::new(0.0, 0.0, 1080.0, 700.0);
                let click_navigation = |label| {
                    let (_, nodes) = paint(&app, 1080.0, theme);
                    let row = nodes.iter().find(|node| {
                        node.label.as_deref() == Some(label) && node.enabled
                    }).unwrap().bounds;
                    let position = Point::new(
                        row.origin.x + row.size.width / 2.0,
                        row.origin.y + row.size.height / 2.0,
                    );
                    let mut text = TextMeasurer::new();
                    let mut context = EventContext::new(theme, &theme.typography, &mut text);
                    app.store_view().handle_event(view_bounds,
                        &ViewEvent::PointerPressed { position, button: PointerButton::Primary }, &mut context);
                    app.store_view().handle_event(view_bounds,
                        &ViewEvent::PointerReleased { position, button: PointerButton::Primary }, &mut context);
                };
                let has_text = |app: &AppStoreApp, text: &str| {
                    [540.0, 1080.0].into_iter().all(|width| paint(app, width, theme).0.commands()
                        .iter().any(|draw| matches!(draw,
                            DrawCommand::DrawText { command } if command.text == text)))
                };
                click_navigation(updates);
                assert_eq!(app.selection.get(), crate::SELECTION_UPDATES);
                assert!(has_text(&app, current));
                click_navigation(installed);
                assert_eq!(app.selection.get(), SELECTION_INSTALLED);

                app.selection.set(crate::SELECTION_UPDATES.into());
                app.catalog = CatalogStatus::Loading;
                assert!(has_text(&app, checking));
                assert!(!has_text(&app, current));
                app.catalog = CatalogStatus::Failed;
                assert!(has_text(&app, unavailable));
                assert!(!has_text(&app, current));

                app.selection.set(SELECTION_INSTALLED.into());
                assert!(has_text(&app, local_heading));
                assert!(has_text(&app, "Notes"));
                assert!(!has_text(&app, unavailable));
            }
        }
    }

    #[test]
    fn loading_catalog_reports_indeterminate_progress() {
        for (language, discover, updates) in [
            (Language::English, "Loading applications…", "Checking for updates…"),
            (Language::Japanese, "アプリを読み込んでいます…", "アップデートを確認しています…"),
        ] {
            for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                let mut app = store();
                app.ui = Rc::new(StoreUi::new(language));
                app.catalog = CatalogStatus::Loading;
                for (selection, label) in [(SELECTION_ALL, discover), (SELECTION_UPDATES, updates)] {
                    app.selection.set(selection.into());
                    for width in [540.0, 1080.0] {
                        for motion in [theme.motion, theme.motion.reduced()] {
                            let mut current_theme = theme;
                            current_theme.motion = motion;
                            let (list, nodes, redraw) = paint_with_redraw(&app, width, &current_theme);
                            assert!(list.commands().iter().any(|draw| matches!(
                                draw, DrawCommand::DrawText { command } if command.text == label
                            )));
                            let mut progress = nodes.iter().filter(|node| node.role == AccessibilityRole::ProgressIndicator);
                            let indicator = progress.next().expect("a loading catalog must expose indeterminate progress");
                            assert!(progress.next().is_none());
                            assert_eq!(indicator.label.as_deref(), Some(label));
                            assert_eq!(indicator.numeric_value, None);
                            assert_eq!(indicator.numeric_minimum, None);
                            assert_eq!(indicator.numeric_maximum, None);
                            assert_eq!(indicator.bounds.size.width, indicator.bounds.size.height);
                            assert!(indicator.bounds.size.width > 0.0);
                            assert_eq!(nodes.iter().filter(|node| node.label.as_deref() == Some(label)).count(), 1);
                            assert_eq!(redraw.deadline().is_some(), !motion.fast.duration.is_zero());
                        }
                    }
                }
                app.selection.set(SELECTION_INSTALLED.into());
                assert!(paint(&app, 1080.0, &theme).1.iter().all(|node| node.role != AccessibilityRole::ProgressIndicator));
                app.selection.set(SELECTION_ALL.into());
                app.catalog = CatalogStatus::Failed;
                assert!(paint(&app, 1080.0, &theme).1.iter().all(|node| node.role != AccessibilityRole::ProgressIndicator));
            }
        }
    }

    fn paint(
        app: &AppStoreApp,
        width: f32,
        theme: &Theme,
    ) -> (DisplayList, Vec<AccessibilityNode>) {
        let (list, nodes, _) = paint_with_redraw(app, width, theme);
        (list, nodes)
    }

    fn paint_with_redraw(
        app: &AppStoreApp,
        width: f32,
        theme: &Theme,
    ) -> (DisplayList, Vec<AccessibilityNode>, viewkit::view::RedrawSchedule) {
        let mut redraw = viewkit::view::RedrawSchedule::new();
        let mut list = DisplayList::new();
        let mut nodes = Vec::new();
        let mut text = TextMeasurer::new();
        let bounds = Rect::new(0.0, 0.0, width, 700.0);
        Surface::app().content(app.store_view()).paint(
            bounds,
            &mut PaintContext::new(&mut list, theme, &theme.typography, &mut text)
                .with_viewport_bounds(bounds)
                .with_accessibility_nodes(&mut nodes)
                .with_redraw_schedule(&mut redraw),
        );
        (list, nodes, redraw)
    }
    fn release() -> CatalogRelease {
        CatalogRelease {
            release_id: "release-1".into(),
            bundle_id: "org.example.notes".into(),
            version: "1.0.0".into(),
            size: 4096,
            sha256: "0".repeat(64),
            architecture: Some("x86_64".into()),
            abi: Some("mochios-1".into()),
        }
    }

    #[test]
    fn wide_navigation_places_search_above_the_catalog() {
        for theme in [Theme::LIGHT, Theme::DARK] {
            for width in [800.0, 1040.0] {
                let (_, nodes) = paint(&store(), width, &theme);
                let search = nodes.iter().find(|n| n.role == AccessibilityRole::TextField).unwrap();
                let row = nodes.iter().find(|n| n.label.as_deref() == Some("Notes")).unwrap();
                assert!(search.bounds.origin.y + search.bounds.size.height <= row.bounds.origin.y);
                assert!(search.bounds.size.width >= 80.0);
            }
        }
    }

    #[test]
    fn catalog_uses_native_rows_and_switches_to_reachable_compact_navigation() {
        let app = store();
        for theme in [Theme::LIGHT, Theme::DARK] {
            for width in [360.0, 480.0, 620.0, 1040.0] {
                let (_, nodes) = paint(&app, width, &theme);
                assert_eq!(
                    nodes
                        .iter()
                        .filter(|n| n.role == AccessibilityRole::TextField)
                        .count(),
                    1
                );
                assert!(nodes.iter().any(|n| n.role == AccessibilityRole::ComboBox));
                let row = nodes
                    .iter()
                    .find(|n| {
                        n.role == AccessibilityRole::ListItem
                            && n.label.as_deref() == Some("Notes")
                    })
                    .unwrap();
                assert!(row.bounds.size.width > theme.layout.list_leading_size);
                assert!(
                    row.bounds.origin.x >= 0.0
                        && row.bounds.origin.x + row.bounds.size.width <= width + 0.01
                );
            }
        }
    }

    #[test]
    fn compact_menu_survives_reconstruction_and_applies_the_same_library_navigation() {
        let app = store();
        let CatalogStatus::Ready(ref storefront) = app.catalog else {
            unreachable!()
        };
        let picker = navigation_picker(
            Some(storefront),
            app.search.clone(),
            app.selection.clone(),
            app.selected_app.clone(),
            &app.ui,
        );
        app.search.set("notes".into());
        app.ui.search.set_value("notes");
        app.selected_app.set(Some("org.example.notes".into()));
        app.ui.browse_scroll.set_offset(0.0, 300.0);
        let theme = Theme::LIGHT;
        let mut text = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        let bounds = Rect::new(0.0, 0.0, 300.0, 32.0);
        let position = Point::new(150.0, 16.0);
        for event in [
            ViewEvent::PointerPressed {
                position,
                button: PointerButton::Primary,
            },
            ViewEvent::PointerReleased {
                position,
                button: PointerButton::Primary,
            },
        ] {
            picker.handle_event(bounds, &event, &mut context);
        }
        let request = context
            .take_context_menu_request()
            .expect("native picker menu");
        let rebuilt = navigation_picker(
            Some(storefront),
            app.search.clone(),
            app.selection.clone(),
            app.selected_app.clone(),
            &app.ui,
        );
        assert!(Rc::ptr_eq(&picker, &rebuilt));
        let item = request
            .items
            .iter()
            .find(|item| item.label == "Installed")
            .unwrap();
        rebuilt.handle_event(
            bounds,
            &ViewEvent::ContextMenuResult {
                request_id: request.request_id,
                command_id: Some(item.command_id),
            },
            &mut context,
        );
        assert_eq!(app.selection.get(), SELECTION_INSTALLED);
        assert!(
            app.search.get().is_empty()
                && app.ui.search.value().is_empty()
                && app.selected_app.get().is_none()
        );
        assert_eq!(app.ui.browse_scroll.offset_y(), 0.0);
    }

    #[test]
    fn channel_precedes_get_and_beta_discloses_risk() {
        let app = store();
        let mut beta = release();
        beta.version = "1.1.0-beta.1".into();
        app.selected_app.set(Some(beta.bundle_id.clone()));
        app.release_status.set(ReleaseStatus::Ready(beta, vec![]));
        for theme in [Theme::LIGHT, Theme::DARK] {
            for width in [360.0, 800.0, 1040.0] {
                let (list, nodes) = paint(&app, width, &theme);
                let get = nodes.iter().find(|n| n.label.as_deref() == Some("Get")).unwrap();
                assert!(nodes.iter().any(|n| n.role == AccessibilityRole::ComboBox
                    && n.bounds.origin.y < get.bounds.origin.y + get.bounds.size.height
                    && n.bounds.origin.y + n.bounds.size.height > get.bounds.origin.y
                    && n.bounds.origin.x + n.bounds.size.width <= get.bounds.origin.x));
                assert!(list.commands().iter().any(|cmd| matches!(cmd,
                    DrawCommand::DrawText { command } if command.text.contains("Beta releases"))));
            }
        }
    }

    #[test]
    fn detail_uses_real_byte_progress_and_native_action_states() {
        let app = store();
        let release = release();
        app.selected_app.set(Some(release.bundle_id.clone()));
        app.release_status
            .set(ReleaseStatus::Ready(release.clone(), vec![]));
        app.install_status.set(InstallStatus::Downloading {
            bundle_id: release.bundle_id.clone(),
        });
        app.pending_install.set(Some(PendingInstall {
            request_id: 1,
            release,
            path: "unused-test-path".into(),
            offset: 2048,
            hasher: Sha256::new(),
            mutation: PackageMutation::Install,
        }));
        let (list, nodes) = paint(&app, 480.0, &Theme::LIGHT);
        let progress = nodes
            .iter()
            .find(|n| n.role == AccessibilityRole::ProgressIndicator)
            .unwrap();
        assert_eq!(progress.numeric_value, Some(0.5));
        assert!(
            nodes
                .iter()
                .any(|n| n.label.as_deref() == Some("Downloading") && !n.enabled)
        );
        assert!(list.commands().iter().any(|cmd| matches!(cmd, DrawCommand::DrawText { command } if command.text == "Downloaded 50%")));
        app.pending_install.set(None);
        app.install_status.set(InstallStatus::Failed {
            bundle_id: "org.example.notes".into(),
            message: "Signature verification failed".into(),
        });
        let (list, nodes) = paint(&app, 1040.0, &Theme::DARK);
        assert!(
            !nodes
                .iter()
                .any(|n| n.role == AccessibilityRole::ProgressIndicator)
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.label.as_deref() == Some("Get") && n.enabled)
        );
        assert!(list.commands().iter().any(|cmd| matches!(cmd, DrawCommand::DrawText { command } if command.text == "Signature verification failed")));
    }

    #[test]
    fn standard_back_button_restores_the_existing_browse_position() {
        let app = store();
        app.selected_app.set(Some("org.example.notes".into()));
        app.ui.browse_scroll.set_offset(0.0, 100.0);
        let (_, nodes) = paint(&app, 1040.0, &Theme::LIGHT);
        let back = nodes
            .iter()
            .find(|n| n.label.as_deref() == Some("Back"))
            .unwrap()
            .bounds;
        let position = Point::new(
            back.origin.x + back.size.width * 0.5,
            back.origin.y + back.size.height * 0.5,
        );
        let mut text = TextMeasurer::new();
        let theme = Theme::LIGHT;
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        let bounds = Rect::new(0.0, 0.0, 1040.0, 700.0);
        for event in [
            ViewEvent::PointerPressed {
                position,
                button: PointerButton::Primary,
            },
            ViewEvent::PointerReleased {
                position,
                button: PointerButton::Primary,
            },
        ] {
            app.store_view().handle_event(bounds, &event, &mut context);
        }
        assert!(app.selected_app.get().is_none());
        assert_eq!(app.ui.browse_scroll.offset_y(), 100.0);
    }

    #[test]
    fn protected_packages_and_unavailable_releases_do_not_gain_mutation_actions() {
        let app = store();
        app.selected_app.set(Some("org.example.notes".into()));
        app.installed_packages.set(vec![InstalledPackage {
            package_id: "org.example.notes".into(),
            name: "Notes".into(),
            version: "1.0.0".into(),
            kind: "application".into(),
            built_in: true,
            removable: false, store: false, auto_update: false,
        }]);
        app.release_status.set(ReleaseStatus::Ready(release(), vec![]));
        let (_, nodes) = paint(&app, 480.0, &Theme::LIGHT);
        assert!(!nodes.iter().any(|n| n.label.as_deref() == Some("Remove")));
        assert!(
            nodes
                .iter()
                .any(|n| n.label.as_deref() == Some("Installed") && !n.enabled)
        );
        app.installed_packages.set(Vec::new());
        app.release_status.set(ReleaseStatus::Unavailable {
            stops: vec![],
            bundle_id: "org.example.notes".into(),
        });
        let (_, nodes) = paint(&app, 480.0, &Theme::LIGHT);
        assert!(
            nodes
                .iter()
                .any(|n| n.label.as_deref() == Some("Get") && !n.enabled)
        );
    }
}
