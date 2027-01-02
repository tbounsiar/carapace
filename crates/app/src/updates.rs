//! In-app updates: the notice of a found version, the update dialog (download with progress,
//! restart) and the Updates group of the Settings page.

use std::sync::Arc;

use carapace_core::error::CommandError;
use carapace_core::updates::ops::{self as update_ops};
use carapace_core::updates::{InstallKind, OpenWork, Prefs, Progress, UpdateEvent, UpdateInfo};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress as ProgressBar;
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::{App, Global, ParentElement as _, SharedString, Styled as _, Window, div, px};

use crate::backend::BackendExt;
use crate::files::listing::format_size;
use crate::i18n::{error_text, t, tf};
use crate::ui::{DialogButtons, OnEnter as _, notice, notify};

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Idle,
    Checking,
    /// The last check found nothing newer.
    UpToDate,
    Downloading(Option<Progress>),
    Ready,
    Installing,
}

struct UpdateUi {
    phase: Phase,
    /// What happens on restart, read when the download finished.
    impact: Vec<SharedString>,
    /// Bumped by each download and each cancel: a cancelled download that ends late must not
    /// overwrite the phase of the next one.
    download: u64,
}

impl Global for UpdateUi {}

fn ui(cx: &App) -> &UpdateUi {
    cx.global::<UpdateUi>()
}

fn set_phase(phase: Phase, cx: &mut App) {
    cx.global_mut::<UpdateUi>().phase = phase;
    cx.refresh_windows();
}

/// Subscribes to the automatic check: a found version not skipped shows a notice.
pub fn init(cx: &mut App) {
    cx.set_global(UpdateUi {
        phase: Phase::Idle,
        impact: Vec::new(),
        download: 0,
    });
    let (tx, mut rx) = mpsc::unbounded::<UpdateEvent>();
    let backend = cx.backend();
    let skipped = update_ops::prefs(&backend.store).skipped;
    backend.updates.subscribe(
        Arc::new(move |event| tx.unbounded_send(event).is_ok()),
        skipped.as_deref(),
    );
    cx.spawn(async move |cx| {
        while let Some(UpdateEvent::Available { info }) = rx.next().await {
            cx.update(|cx| tell_available(info, cx));
        }
    })
    .detach();
}

/// From the settings already in memory (kept current by `settings::reload`): render paths must
/// not read `settings.toml`.
fn prefs(cx: &App) -> Prefs {
    Prefs::of(crate::settings::try_get(cx))
}

/// The notice of a found version: each check replaces it.
struct Available;

const AVAILABLE: &str = "available";

fn tell_available(info: UpdateInfo, cx: &mut App) {
    let version = info.version.clone();
    let note = Notification::info(tf(
        "updates.notice.current",
        "You have {version}.",
        &[("version", cx.backend().updates.current())],
    ))
    .title(tf(
        "updates.notice.availableTitle",
        "Carapace\u{a0}{version} is available",
        &[("version", &version)],
    ))
    .id1::<Available>(AVAILABLE)
    .action(move |_, _, _| {
        let info = info.clone();
        Button::new("update-notice-open")
            .primary()
            .small()
            .label(t("updates.notice.update", "Update"))
            .on_click(move |_, window, cx| open_dialog(info.clone(), window, cx))
    });
    notify(note, cx);
}

fn failure_title(stage: &str, e: &CommandError) -> SharedString {
    if e.code == "signature_invalid" {
        return t("updates.error.signatureTitle", "Update refused");
    }
    match stage {
        "download" => t("updates.error.downloadTitle", "Update not downloaded"),
        "install" => t("updates.error.installTitle", "Update not installed"),
        _ => t("updates.error.checkTitle", "Could not check for updates"),
    }
}

/// "What happened. What to do." for an update error.
fn failure_text(stage: &str, e: &CommandError) -> String {
    if e.code == "signature_invalid" {
        return t(
            "updates.error.signature",
            "The downloaded update is not signed with Carapace's key, so it was not installed. Nothing on this computer changed.",
        )
        .to_string();
    }
    let next = if e.key == Some("errors.updates.browserFailed") {
        Some(t(
            "updates.error.next.browser",
            "Check that a default browser is set, then try again.",
        ))
    } else {
        match e.code {
            "network" => Some(t(
                "updates.error.next.network",
                "Check your internet connection and try again.",
            )),
            "unsupported" => Some(t(
                "updates.error.next.unsupported",
                "Download the new version from the release page.",
            )),
            "not_found" => Some(t(
                "updates.error.next.not_found",
                "Check for updates again later.",
            )),
            _ => None,
        }
    };
    let mut text = error_text(e).to_string();
    if !text.ends_with('.') {
        text.push('.');
    }
    if let Some(next) = next {
        text = format!("{text} {next}");
    }
    if stage == "install" && e.code != "restart_required" {
        text = format!(
            "{text} {}",
            t(
                "updates.error.keepsWorking",
                "Your current version keeps working."
            )
        );
    }
    text
}

fn report(stage: &'static str, e: &CommandError, cx: &mut App) {
    notify(
        notice::error(failure_text(stage, e)).title(failure_title(stage, e)),
        cx,
    );
}

pub fn check_now(cx: &mut App) {
    if !matches!(ui(cx).phase, Phase::Idle | Phase::UpToDate) {
        return;
    }
    set_phase(Phase::Checking, cx);
    let updates = cx.backend().updates.clone();
    let run = cx.backend().blocking(move || update_ops::check(&updates));
    cx.spawn(async move |cx| {
        let result = run.await;
        cx.update(|cx| match result {
            Some(Ok(Some(info))) => {
                set_phase(Phase::Idle, cx);
                if let Some(window) = crate::ui::any_window(cx) {
                    let _ = window.update(cx, |_, window, cx| open_dialog(info, window, cx));
                }
            }
            Some(Ok(None)) => set_phase(Phase::UpToDate, cx),
            Some(Err(e)) => {
                set_phase(Phase::Idle, cx);
                report("check", &e, cx);
            }
            None => set_phase(Phase::Idle, cx),
        });
    })
    .detach();
}

fn open_release_notes(version: String, cx: &mut App) {
    let run = cx
        .backend()
        .blocking(move || update_ops::open_release_notes(&version));
    cx.spawn(async move |cx| {
        if let Some(Err(e)) = run.await {
            cx.update(|cx| {
                notify(
                    notice::error(failure_text("browser", &e))
                        .title(t("updates.error.pageNotOpened", "Release page not opened")),
                    cx,
                )
            });
        }
    })
    .detach();
}

fn skip(version: String, cx: &mut App) {
    let backend = cx.backend();
    let (store, updates) = (backend.store.clone(), backend.updates.clone());
    let run = backend.blocking(move || update_ops::skip(&store, &updates, &version));
    cx.spawn(async move |cx| {
        let result = run.await;
        cx.update(|cx| {
            match result {
                Some(Ok(_)) => notice::close::<Available>(AVAILABLE, cx),
                Some(Err(e)) => notify(
                    notice::error(error_text(&e))
                        .title(t("settings.notSaved", "Setting not saved")),
                    cx,
                ),
                None => {}
            }
            crate::settings::reload(cx);
        });
    })
    .detach();
}

fn start_download(cx: &mut App) {
    if !matches!(ui(cx).phase, Phase::Idle | Phase::UpToDate) {
        return;
    }
    let generation = next_download(cx);
    set_phase(Phase::Downloading(None), cx);
    let (tx, mut rx) = mpsc::unbounded::<Progress>();
    let backend = cx.backend();
    let (updates, ssh, transfers) = (
        backend.updates.clone(),
        backend.ssh.clone(),
        backend.transfers.clone(),
    );
    let run = backend.blocking(move || {
        let result = update_ops::download(&updates, &mut |p| {
            let _ = tx.unbounded_send(p);
        });
        // What a restart would close, read once the package is here.
        let connections = tokio::runtime::Handle::current().block_on(ssh.list()).len();
        (result, connections, transfers.active_count())
    });
    cx.spawn(async move |cx| {
        while let Some(p) = rx.next().await {
            cx.update(|cx| {
                if ui(cx).download == generation && matches!(ui(cx).phase, Phase::Downloading(_)) {
                    set_phase(Phase::Downloading(Some(p)), cx);
                }
            });
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        let result = run.await;
        cx.update(|cx| match result {
            _ if ui(cx).download != generation => {}
            Some((Ok(()), connections, transfers)) => {
                cx.global_mut::<UpdateUi>().impact = restart_impact(connections, transfers);
                set_phase(Phase::Ready, cx);
            }
            Some((Err(e), _, _)) => {
                set_phase(Phase::Idle, cx);
                if e.code != "cancelled" {
                    report("download", &e, cx);
                }
            }
            None => set_phase(Phase::Idle, cx),
        });
    })
    .detach();
}

/// The lines saying what a restart closes.
fn restart_impact(connections: usize, transfers: usize) -> Vec<SharedString> {
    let mut lines = Vec::new();
    if connections > 0 {
        lines.push(tf(
            "updates.notice.impactConnections",
            "{count, plural, one {# open connection and its terminals will be closed.} other {# open connections and their terminals will be closed.}}",
            &[("count", &connections.to_string())],
        ));
    }
    if transfers > 0 {
        lines.push(tf(
            "updates.notice.impactTransfers",
            "{count, plural, one {# transfer in progress will stop.} other {# transfers in progress will stop.}}",
            &[("count", &transfers.to_string())],
        ));
    }
    if lines.is_empty() {
        lines.push(t("updates.notice.impactNone", "Nothing will be closed."));
    }
    lines
}

fn next_download(cx: &mut App) -> u64 {
    let ui = cx.global_mut::<UpdateUi>();
    ui.download += 1;
    ui.download
}

fn cancel_download(cx: &mut App) {
    next_download(cx);
    cx.backend().updates.cancel_download();
    set_phase(Phase::Idle, cx);
}

/// Installs over the running executable, starts it and quits.
fn restart(cx: &mut App) {
    set_phase(Phase::Installing, cx);
    let backend = cx.backend();
    let (updates, transfers) = (backend.updates.clone(), backend.transfers.clone());
    let unsaved_editors = !crate::editor::modified(cx).is_empty();
    let unsynced_edits = crate::external::EditedFiles::global(cx)
        .is_some_and(|e| e.read(cx).files.iter().any(|f| f.not_uploaded));
    let run = backend.blocking(move || {
        let open = OpenWork {
            transfers: transfers.has_active(),
            unsaved_editors,
            unsynced_edits,
        };
        // The dialog listed what the restart closes: clicking Restart confirmed it.
        update_ops::install(&updates, true, open).and_then(|exe| {
            carapace_core::updates::native::relaunch(&exe).map_err(CommandError::from)
        })
    });
    cx.spawn(async move |cx| {
        let result = run.await;
        cx.update(|cx| match result {
            Some(Ok(())) => cx.quit(),
            Some(Err(e)) => {
                let downloaded = cx.backend().updates.state(&prefs(cx)).downloaded;
                set_phase(
                    if downloaded {
                        Phase::Ready
                    } else {
                        Phase::Idle
                    },
                    cx,
                );
                report("install", &e, cx);
            }
            None => set_phase(Phase::Ready, cx),
        });
    })
    .detach();
}

fn progress_text(p: Option<Progress>) -> SharedString {
    let done = format_size(p.map_or(0, |p| p.downloaded));
    match p.and_then(|p| p.total) {
        Some(total) => tf(
            "updates.notice.progress",
            "{done} of {total}",
            &[("done", &done), ("total", &format_size(total))],
        ),
        None => tf(
            "updates.notice.progressUnknown",
            "{done} downloaded",
            &[("done", &done)],
        ),
    }
}

pub fn open_dialog(info: UpdateInfo, window: &mut Window, cx: &mut App) {
    notice::close::<Available>(AVAILABLE, cx);
    window.open_dialog(cx, move |dialog, _, cx| {
        let version = info.version.clone();
        let backend = cx.backend();
        let current = backend.updates.current().to_owned();
        let kind = backend.updates.state(&prefs(cx)).install_kind;
        let phase = ui(cx).phase.clone();
        let muted = cx.theme().muted_foreground;
        let title = match phase {
            Phase::Downloading(_) => tf(
                "updates.notice.downloadingTitle",
                "Downloading Carapace\u{a0}{version}",
                &[("version", &version)],
            ),
            Phase::Ready => tf(
                "updates.notice.readyTitle",
                "Carapace\u{a0}{version} is ready to install",
                &[("version", &version)],
            ),
            Phase::Installing => tf(
                "updates.notice.installingTitle",
                "Installing Carapace\u{a0}{version}…",
                &[("version", &version)],
            ),
            _ => tf(
                "updates.notice.availableTitle",
                "Carapace\u{a0}{version} is available",
                &[("version", &version)],
            ),
        };
        let mut body = v_flex().gap_3().child(div().text_color(muted).child(tf(
            "updates.notice.current",
            "You have {version}.",
            &[("version", &current)],
        )));
        let notes_version = version.clone();
        let notes = Button::new("update-notes")
            .link()
            .small()
            .label(t("updates.notice.notes", "Release notes"))
            .on_click(move |_, _, cx| open_release_notes(notes_version.clone(), cx));
        let mut footer = DialogButtons::new();
        match phase {
            Phase::Downloading(p) => {
                let percent = p
                    .and_then(|p| p.total.map(|t| (p.downloaded, t)))
                    .map_or(0.0, |(d, t)| d as f32 * 100.0 / t.max(1) as f32);
                body = body
                    .child(ProgressBar::new("update-progress").value(percent))
                    .child(div().text_sm().child(progress_text(p)));
                footer = footer.child(
                    Button::new("update-cancel")
                        .label(t("common.cancel", "Cancel"))
                        .on_click(|_, _, cx| cancel_download(cx)),
                );
            }
            Phase::Ready => {
                body = body.children(
                    ui(cx)
                        .impact
                        .iter()
                        .map(|line| div().child(line.clone())),
                );
                let note = t(
                    "updates.notice.installingOther",
                    "Carapace restarts when the update is installed.",
                );
                body = body.child(div().text_sm().text_color(muted).child(note));
                footer = footer
                    .child(
                        Button::new("update-later")
                            .label(t("updates.notice.later", "Later"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("update-restart")
                            .primary()
                            .label(t("updates.notice.restart", "Restart now"))
                            .on_click(|_, _, cx| restart(cx)),
                    );
            }
            Phase::Installing => {
                body = body.child(div().child(t(
                    "updates.notice.installingOther",
                    "Carapace restarts when the update is installed.",
                )));
            }
            _ => {
                if kind == InstallKind::DownloadOnly {
                    body = body.child(Alert::info(
                        "update-download-only",
                        t(
                            "updates.notice.downloadOnly",
                            "This installation cannot update itself. Install the new package from the release page.",
                        ),
                    ));
                }
                let skip_version = version.clone();
                footer = footer
                    .child(
                        Button::new("update-skip")
                            .label(t("updates.notice.skip", "Skip this version"))
                            .on_click(move |_, window, cx| {
                                skip(skip_version.clone(), cx);
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("update-later")
                            .label(t("updates.notice.later", "Later"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    );
                footer = if kind == InstallKind::DownloadOnly {
                    let page = version.clone();
                    footer.child(
                        Button::new("update-download")
                            .primary()
                            .label(t("updates.notice.download", "Download"))
                            .on_click(move |_, _, cx| open_release_notes(page.clone(), cx)),
                    )
                } else {
                    footer.child(
                        Button::new("update-start")
                            .primary()
                            .label(t("updates.notice.update", "Update"))
                            .on_click(|_, _, cx| start_download(cx)),
                    )
                };
            }
        }
        dialog
            .title(title)
            .w(px(520.))
            .on_enter(|_, _| true)
            .child(body.child(notes))
            .footer(footer)
    });
}

/// The Updates group of the Settings page.
pub fn settings_group() -> SettingGroup {
    SettingGroup::new()
        .title(t("settings.updates.title", "Updates"))
        .item(
            SettingItem::new(
                t("settings.updates.auto", "Check for updates automatically"),
                SettingField::switch(
                    |cx| prefs(cx).auto_check,
                    |on, cx| {
                        let backend = cx.backend();
                        let (store, updates) = (backend.store.clone(), backend.updates.clone());
                        let run =
                            backend.blocking(move || update_ops::set_auto_check(&store, &updates, on));
                        cx.spawn(async move |cx| {
                            let result = run.await;
                            cx.update(|cx| {
                                if let Some(Err(e)) = result {
                                    notify(
                                        notice::error(error_text(&e))
                                            .title(t("settings.notSaved", "Setting not saved")),
                                        cx,
                                    );
                                }
                                crate::settings::reload(cx);
                            });
                        })
                        .detach();
                    },
                ),
            )
            .id("updates-auto")
            .description(t(
                "settings.updates.autoNote",
                "At launch and every 24 hours. GitHub sees your IP address, nothing about you or your hosts.",
            )),
        )
        .item(SettingItem::render(|_, _, cx| {
            let backend = cx.backend();
            let state = backend.updates.state(&prefs(cx));
            let phase = ui(cx).phase.clone();
            let muted = cx.theme().muted_foreground;
            let mut status: Vec<SharedString> = Vec::new();
            match &phase {
                Phase::UpToDate => {
                    status.push(t("settings.updates.upToDate", "Carapace is up to date."))
                }
                Phase::Downloading(_) | Phase::Ready | Phase::Installing => {
                    status.push(t("settings.updates.busy", "An update is in progress."))
                }
                _ => {}
            }
            if let Some(found) = &state.available
                && state.skipped_version.as_deref() == Some(found.version.as_str())
            {
                status.push(t(
                    "settings.updates.skipped",
                    "You skipped this version. It is not announced again.",
                ));
            }
            if let Some(when) = &state.last_check {
                status.push(tf(
                    "settings.updates.lastChecked",
                    "Last checked: {when}",
                    &[("when", &local_time(when))],
                ));
            }
            if cfg!(debug_assertions) {
                status.push(t(
                    "settings.updates.unavailable",
                    "This build does not check for updates.",
                ));
            }
            let checking = phase == Phase::Checking;
            let mut actions = h_flex().gap_2().child(
                Button::new("updates-check")
                    .small()
                    .loading(checking)
                    .disabled(!matches!(phase, Phase::Idle | Phase::UpToDate))
                    .label(if checking {
                        t("settings.updates.checking", "Checking…")
                    } else {
                        t("settings.updates.checkNow", "Check now")
                    })
                    .on_click(|_, _, cx| check_now(cx)),
            );
            if let Some(found) = state.available.clone() {
                actions = actions.child(
                    Button::new("updates-open")
                        .small()
                        .primary()
                        .label(tf(
                            "updates.notice.availableTitle",
                            "Carapace\u{a0}{version} is available",
                            &[("version", &found.version)],
                        ))
                        .on_click(move |_, window, cx| open_dialog(found.clone(), window, cx)),
                );
            }
            v_flex()
                .gap_2()
                .w_full()
                .child(div().font_semibold().child(tf(
                    "settings.updates.version",
                    "Carapace {version}",
                    &[("version", &state.current)],
                )))
                .child(actions)
                .children(
                    status
                        .into_iter()
                        .map(|line| div().text_sm().text_color(muted).child(line)),
                )
        }))
}

/// The saved UTC time of a check as local date and time, minutes precision.
fn local_time(when: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(when)
        .map(|t| crate::files::listing::format_modified(t.timestamp()))
        .unwrap_or_else(|_| when.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_check_shows_as_a_short_local_time() {
        let shown = local_time("2026-12-26T09:49:12.939Z");
        assert_eq!(shown.len(), "2026-12-26 10:49".len(), "{shown}");
        assert!(shown.starts_with("2026-12-2"), "{shown}");
        assert_eq!(local_time("soon"), "soon");
    }

    #[test]
    fn failure_texts_say_what_to_do() {
        let e = CommandError::from(carapace_core::updates::UpdateError::Network);
        assert_eq!(
            failure_text("check", &e),
            "Could not reach the update server. Check your internet connection and try again."
        );
        let e = CommandError::from(carapace_core::updates::UpdateError::Signature);
        assert_eq!(failure_title("install", &e), "Update refused");
        assert!(failure_text("install", &e).starts_with("The downloaded update is not signed"));
        let e = CommandError::from(carapace_core::updates::UpdateError::InstallFailed);
        assert!(failure_text("install", &e).ends_with("Your current version keeps working."));
    }

    #[gpui_kit::test]
    fn a_found_version_has_one_notice_until_it_is_opened(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;

        let home = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(crate::backend::Backend::for_tests(home.path().into()).0);
            cx.set_global(UpdateUi {
                phase: Phase::Idle,
                impact: Vec::new(),
                download: 0,
            });
        });
        let window = cx.open_window(gpui_kit::size(px(900.), px(600.)), |window, cx| {
            let view = cx.new(|_| gpui_kit::Empty);
            gpui_kit::base::Root::new(view, window, cx)
        });
        let wait = |cx: &mut gpui_kit::TestAppContext| {
            for _ in 0..5 {
                cx.run_until_parked();
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(200));
            }
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.notifications(cx).len()
            })
            .unwrap()
        };
        for version in ["9.0.0", "9.0.0", "9.1.0"] {
            let info = UpdateInfo {
                version: version.into(),
                date: None,
            };
            cx.update(|cx| tell_available(info, cx));
            assert_eq!(wait(cx), 1);
        }
        cx.update_window(window.into(), |_, window, cx| {
            window.click("update-notice-open", cx)
        })
        .unwrap();
        assert_eq!(wait(cx), 0);
        cx.update_window(window.into(), |_, window, _| {
            assert!(window.try_find("dialog").is_some());
        })
        .unwrap();
    }

    #[test]
    fn progress_reads_with_and_without_a_total() {
        assert_eq!(
            progress_text(Some(Progress {
                downloaded: 2048,
                total: Some(4096)
            })),
            "2.0 KiB of 4.0 KiB"
        );
        assert_eq!(progress_text(None), "0 B downloaded");
    }
}
