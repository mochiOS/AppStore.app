//! Standard Store UI for the broker's device-wide setup queue. Polling stays
//! off the UI thread; this adapter renders ordinary ViewKit settings rows.
use appcore::localization::Language;
use mochios_package_protocol::provisioning as wire;
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use viewkit::{
    event::{EventContext, EventResult, ViewEvent},
    prelude::*,
    view::{Constraints, MeasureContext, PaintContext},
};

#[derive(Clone, Debug)]
struct Row {
    phase: wire::Phase,
    percent: u8,
    error: String,
}

type Snapshot = Result<Vec<Row>, String>;

pub(super) struct SetupProgress {
    language: Language,
    pending: Arc<Mutex<Option<Snapshot>>>,
    current: RefCell<Option<Snapshot>>,
    stop: Arc<AtomicBool>,
}

impl SetupProgress {
    pub(super) fn new(language: Language) -> Rc<Self> {
        #[cfg(target_os = "mochios")]
        let snapshot = None;
        #[cfg(not(target_os = "mochios"))]
        let snapshot = Some(Ok(Vec::new()));
        Rc::new(Self {
            language,
            pending: Arc::new(Mutex::new(snapshot)),
            current: RefCell::new(None),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    #[cfg(target_os = "mochios")]
    pub(super) fn start_after_first_frame(&self) {
        let stop = self.stop.clone();
        let pending = self.pending.clone();
        let spawned = std::thread::Builder::new()
            .name("store-setup-status".into())
            .spawn(move || {
                let _ = mochi_user_platform::ipc::create();
                while !stop.load(Ordering::Relaxed) {
                    let snapshot =
                        mochios_package_client::standard_applications(wire::Request::Query)
                            .map(|rows| {
                                rows.into_iter()
                                    .map(|row| Row {
                                        phase: row.phase,
                                        percent: row.percent,
                                        error: row.error,
                                    })
                                    .collect()
                            })
                            .map_err(|error| error.to_string());
                    let complete = snapshot.as_ref().is_ok_and(|rows: &Vec<Row>| {
                        rows.iter().all(|row| row.phase == wire::Phase::Complete)
                    });
                    // Keep only the latest snapshot while Installed is hidden.
                    if let Ok(mut slot) = pending.lock() {
                        *slot = Some(snapshot);
                    } else {
                        return;
                    }
                    if complete {
                        break;
                    }
                    for _ in 0..10 {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            });
        if let Err(error) = spawned
            && let Ok(mut slot) = self.pending.lock()
        {
            *slot = Some(Err(error.to_string()));
        }
    }

    fn content(&self) -> VStack {
        // The mutex only protects a move of five small records; no IPC or
        // filesystem operation runs while the UI can hold this lock.
        if let Ok(mut slot) = self.pending.lock() {
            if let Some(snapshot) = slot.take() {
                *self.current.borrow_mut() = Some(snapshot);
            }
        }
        let mut content = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::Small);
        let current = self.current.borrow();
        let language = self.language;
        match current.as_ref() {
            Some(Ok(rows)) if rows.iter().any(|row| row.phase != wire::Phase::Complete) => {
                let items = rows
                    .iter()
                    .zip(wire::APPLICATIONS)
                    .map(|(row, (bundle, name))| {
                        let name = match bundle {
                            "org.mochios.calendar" => language.text(name, "カレンダー"),
                            "org.mochios.mail" => language.text(name, "メール"),
                            "org.mochios.calculator" => language.text(name, "計算機"),
                            _ => name,
                        };
                        let value = match row.phase {
                            wire::Phase::Pending => language.text("Waiting", "待機中").into(),
                            wire::Phase::Downloading => format!("{}%", row.percent),
                            wire::Phase::Installing => {
                                language.text("Installing…", "インストール中…").into()
                            }
                            wire::Phase::Failed => language.text("Will Retry", "再試行待ち").into(),
                            wire::Phase::Complete => {
                                language.text("Installed", "インストール済み").into()
                            }
                        };
                        settings_value(name, &row.error, value)
                    });
                content = content
                    .child(
                        SettingsSection::new(
                            language.text("Setting Up Your Apps", "アプリをセットアップ中"),
                        )
                        .rows(items),
                    )
                    .child(Text::metadata(language.text(
                        "Setup continues in the background. You can keep using mochiOS.",
                        "セットアップ中も mochiOS を使用できます。",
                    )));
            }
            Some(Err(error)) => {
                content = content.child(
                    SettingsSection::new(
                        language.text("Application Setup", "アプリのセットアップ"),
                    )
                    .row(settings_value(
                        language.text(
                            "Setup status is unavailable",
                            "セットアップ状況を取得できません",
                        ),
                        error,
                        "",
                    )),
                );
            }
            None => {
                content = content.child(Text::metadata(language.text(
                    "Checking application setup…",
                    "アプリのセットアップ状況を確認中…",
                )));
            }
            _ => {}
        }
        content
    }
}

impl Drop for SetupProgress {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl View for SetupProgress {
    fn measure(&self, constraints: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.content().measure(constraints, context)
    }

    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        self.content().paint(bounds, context);
        if self.current.borrow().as_ref().is_none_or(|snapshot| {
            snapshot.as_ref().map_or(true, |rows| {
                rows.iter().any(|row| row.phase != wire::Phase::Complete)
            })
        }) {
            context.request_redraw_at(Instant::now() + Duration::from_millis(500));
        }
    }

    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        self.content().handle_event(bounds, event, context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use viewkit::{
        draw_command::{DisplayList, DrawCommand},
        typography::TextMeasurer,
    };

    fn panel(language: Language, snapshot: Option<Snapshot>) -> SetupProgress {
        SetupProgress {
            language,
            pending: Arc::new(Mutex::new(snapshot)),
            current: RefCell::new(None),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    fn text(panel: &SetupProgress, theme: &Theme) -> Vec<String> {
        let mut list = DisplayList::new();
        let mut text = TextMeasurer::new();
        panel.paint(
            Rect::new(0., 0., 700., 500.),
            &mut PaintContext::new(&mut list, theme, &theme.typography, &mut text),
        );
        list.commands()
            .iter()
            .filter_map(|command| match command {
                DrawCommand::DrawText { command } => Some(command.text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn progress_and_failure_reasons_use_localized_rows_in_both_themes() {
        for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
            for (language, expected) in [
                (
                    Language::English,
                    [
                        "Setting Up Your Apps",
                        "Terra",
                        "Edit",
                        "Calendar",
                        "Will Retry",
                        "45%",
                        "Waiting",
                        "Installing…",
                        "Installed",
                    ],
                ),
                (
                    Language::Japanese,
                    [
                        "アプリをセットアップ中",
                        "Terra",
                        "Edit",
                        "カレンダー",
                        "再試行待ち",
                        "45%",
                        "待機中",
                        "インストール中…",
                        "インストール済み",
                    ],
                ),
            ] {
                let rows = [
                    (
                        wire::Phase::Failed,
                        0,
                        "No compatible release is available.",
                    ),
                    (wire::Phase::Downloading, 45, ""),
                    (wire::Phase::Pending, 0, ""),
                    (wire::Phase::Installing, 80, ""),
                    (wire::Phase::Complete, 100, ""),
                ]
                .map(|(phase, percent, error)| Row {
                    phase,
                    percent,
                    error: error.into(),
                });
                let labels = text(&panel(language, Some(Ok(rows.into()))), &theme);
                for expected in expected
                    .into_iter()
                    .chain(["No compatible release is available."])
                {
                    assert!(
                        labels.iter().any(|label| label == expected),
                        "Missing {expected}"
                    );
                }
                if language == Language::Japanese {
                    assert!(!labels.iter().any(|label| matches!(
                        label.as_str(),
                        "Will Retry" | "Installing…" | "Calendar"
                    )));
                }
            }
        }
    }

    #[test]
    fn setup_waiting_and_unavailable_states_stay_localized_until_complete() {
        let rows = vec![
            Row {
                phase: wire::Phase::Complete,
                percent: 100,
                error: String::new(),
            };
            wire::APPLICATIONS.len()
        ];
        for (language, checking, unavailable) in [
            (
                Language::English,
                "Checking application setup…",
                "Setup status is unavailable",
            ),
            (
                Language::Japanese,
                "アプリのセットアップ状況を確認中…",
                "セットアップ状況を取得できません",
            ),
        ] {
            for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                assert!(
                    text(&panel(language, None), &theme)
                        .iter()
                        .any(|label| label == checking)
                );
                let failure = "The device ledger could not be read.";
                let failed = panel(language, Some(Err(failure.into())));
                let labels = text(&failed, &theme);
                assert!(labels.iter().any(|label| label == unavailable));
                assert!(labels.iter().any(|label| label == failure));
                assert!(text(&panel(language, Some(Ok(rows.clone()))), &theme).is_empty());
            }
        }
    }
}
