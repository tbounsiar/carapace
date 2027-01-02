//! "Open in external editor": the notice, the large-file and secrets confirmations, and the
//! refusals, around the core's open.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use carapace_core::error::CommandError;
use carapace_core::external::OpenRequest;
use futures::channel::oneshot;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{WindowExt as _, v_flex};
use gpui_kit::{App, ParentElement as _, SharedString, Styled as _, Window, div};

use super::view::{MAX_EXTERNAL_BYTES, blocked_type_text};
use super::{EditedFiles, confirm, editor_setting, save_setting};
use crate::backend::BackendExt;
use crate::editor::FileRef;
use crate::files::listing::format_size;
use crate::i18n::{error_text, t, tf};
use crate::shell::workspace::Workspace;
use crate::ui::{DialogButtons, OnEnter as _, notice, notify};

fn fail(message: SharedString, cx: &mut App) {
    notify(
        notice::error(message).title(t("externalEditor.opener.notOpened", "File not opened")),
        cx,
    );
}

/// A refusal the Settings page can fix.
fn fail_with_settings(message: SharedString, cx: &mut App) {
    let note = notice::error(message)
        .title(t("externalEditor.opener.notOpened", "File not opened"))
        .action(|_, _, _| {
            Button::new("edited-open-settings")
                .label(t("externalEditor.opener.settings", "Settings"))
                .on_click(|_, _, cx| Workspace::global(cx).update(cx, |w, cx| w.open_settings(cx)))
        });
    notify(note, cx);
}

/// "Download 120 MiB?", before a copy over 20 MiB is downloaded.
pub fn confirm_large(
    size: Option<u64>,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<bool> {
    let title = match size {
        None => t("externalEditor.opener.downloadFile", "Download this file?"),
        Some(size) => tf(
            "externalEditor.opener.downloadSize",
            "Download {size}?",
            &[("size", &format_size(size))],
        ),
    };
    confirm(
        title,
        t(
            "externalEditor.opener.largeContent",
            "The file is large. Each save in your editor uploads it again.",
        ),
        t("externalEditor.opener.download", "Download"),
        false,
        window,
        cx,
    )
}

fn confirm_sensitive(name: &str, window: &mut Window, cx: &mut App) -> oneshot::Receiver<bool> {
    confirm(
        t(
            "externalEditor.opener.sensitiveTitle",
            "Copy a file that may hold secrets?",
        ),
        tf(
            "externalEditor.opener.sensitiveContent",
            "{name} may hold keys, passwords or tokens. While you edit it, a copy is stored in clear text on this computer (only your account can read it).",
            &[("name", name)],
        ),
        t("externalEditor.opener.openAnyway", "Open anyway"),
        true,
        window,
        cx,
    )
}

/// "Before you edit outside Carapace": `Some(dont_show_again)` on Continue, `None` otherwise.
fn ask_notice(window: &mut Window, cx: &mut App) -> oneshot::Receiver<Option<bool>> {
    let (tx, rx) = oneshot::channel();
    let answer = Rc::new(RefCell::new(Some(tx)));
    let settle = |answer: &Rc<RefCell<Option<oneshot::Sender<Option<bool>>>>>, value| {
        if let Some(tx) = answer.borrow_mut().take() {
            let _ = tx.send(value);
        }
    };
    let dont_show = Rc::new(Cell::new(false));
    window.open_dialog(cx, move |dialog, _, _| {
        let (go, cancel, cancelled, closed) =
            (answer.clone(), answer.clone(), answer.clone(), answer.clone());
        let (toggle, checked) = (dont_show.clone(), dont_show.clone());
        dialog
            .title(t(
                "externalEditor.opener.noticeTitle",
                "Before you edit outside Carapace",
            ))
            .w(gpui_kit::px(520.))
            .child(
                v_flex()
                    .gap_3()
                    .child(div().child(t(
                        "externalEditor.notice.text",
                        "Carapace downloads a copy of the file to this computer (only your account can read it), opens it in your editor and uploads it each time you save. The copy is deleted when you stop editing or quit. Your editor may keep its own copies, such as backups or history.",
                    )))
                    .child(
                        Checkbox::new("edited-notice-dont-show")
                            .self_start()
                            .label(t("externalEditor.notice.dontShow", "Don't show this again"))
                            .checked(dont_show.get())
                            .on_click(move |value: &bool, window, _| {
                                toggle.set(*value);
                                window.refresh();
                            }),
                    ),
            )
            .footer(
                DialogButtons::new()
                    .child(
                        Button::new("edited-notice-cancel")
                            .label(t("common.cancel", "Cancel"))
                            .on_click(move |_, window, cx| {
                                settle(&cancel, None);
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("edited-notice-continue")
                            .primary()
                            .label(t("externalEditor.notice.continue", "Continue"))
                            .on_click(move |_, window, cx| {
                                settle(&go, Some(checked.get()));
                                window.close_dialog(cx);
                            }),
                    ),
            )
            .on_enter(|_, _| true)
            .on_cancel(move |_, _, _| {
                settle(&cancelled, None);
                true
            })
            .on_close(move |_, _, _| settle(&closed, None))
    });
    rx
}

fn refused(err: &CommandError, name: &str, host: &str, size: Option<u64>, cx: &mut App) {
    let app = || {
        err.params
            .get("app")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_owned)
    };
    match err.code {
        "too_large" => fail(
            match size {
                None => tf(
                    "externalEditor.opener.tooLarge",
                    "{name} is too large to edit (max 1 GiB).",
                    &[("name", name)],
                ),
                Some(size) => tf(
                    "externalEditor.opener.tooLargeSize",
                    "{name} is too large to edit ({size}, max 1 GiB).",
                    &[("name", name), ("size", &format_size(size))],
                ),
            },
            cx,
        ),
        "permission_denied" => fail(
            tf(
                "externalEditor.opener.permissionDenied",
                "You don't have permission to read {name} on {host}.",
                &[("name", name), ("host", host)],
            ),
            cx,
        ),
        "blocked_type" => fail_with_settings(blocked_type_text(name), cx),
        "app_not_found" => fail_with_settings(
            match app() {
                Some(app) => tf(
                    "externalEditor.opener.appNotFoundNamed",
                    "The editor app was not found: {app}. Choose it again in Settings.",
                    &[("app", &app)],
                ),
                None => t(
                    "externalEditor.opener.appNotFound",
                    "The editor app was not found. Choose it again in Settings.",
                ),
            },
            cx,
        ),
        "app_not_editor" => fail_with_settings(
            t(
                "externalEditor.opener.appNotEditor",
                "The editor app runs files instead of editing them. Choose an editor in Settings.",
            ),
            cx,
        ),
        "app_failed" => fail(
            t(
                "externalEditor.opener.appFailed",
                "The editor app could not be started.",
            ),
            cx,
        ),
        _ => fail(error_text(err), cx),
    }
}

/// Opens the remote file `path` of `host_id` in the external editor; `size` comes from the
/// listing. Shows the notice the first time, asks before large or sensitive copies.
pub fn open(
    host_id: String,
    environment_id: Option<String>,
    connection_id: String,
    path: String,
    size: Option<u64>,
    window: &mut Window,
    cx: &mut App,
) {
    let name = crate::files::path::file_name(&path).to_owned();
    if let Some(size) = size.filter(|s| *s > MAX_EXTERNAL_BYTES) {
        fail(
            tf(
                "externalEditor.opener.tooLargeSize",
                "{name} is too large to edit ({size}, max 1 GiB).",
                &[("name", &name), ("size", &format_size(size))],
            ),
            cx,
        );
        return;
    }
    let tab = FileRef::Remote {
        host_id: host_id.clone(),
        environment_id: environment_id.clone(),
        connection_id: connection_id.clone(),
        path: path.clone(),
    };
    if crate::editor::find(&tab, cx).is_some_and(|t| t.read(cx).is_dirty()) {
        fail(
            tf(
                "externalEditor.opener.saveFirst",
                "Save or close {name} in Carapace first.",
                &[("name", &name)],
            ),
            cx,
        );
        return;
    }
    let edited = EditedFiles::global(cx).is_some_and(|e| {
        e.read(cx)
            .find_by_path(&host_id, environment_id.as_deref(), &path)
            .is_some()
    });
    let setting = editor_setting(cx);
    let notice = (!edited && !setting.notice_seen).then(|| ask_notice(window, cx));
    let host = super::host_name(&host_id, cx);
    window
        .spawn(cx, async move |cx| {
            if let Some(notice) = notice {
                match notice.await.ok().flatten() {
                    None => return,
                    Some(true) => {
                        let saved = cx.update(|_, cx| {
                            save_setting(setting.mode, setting.app_path.clone(), true, cx)
                        });
                        if let Ok(saved) = saved
                            && let Err(e) = saved.await
                        {
                            let _ = cx.update(|_, cx| {
                                super::notify_error(
                                    t("externalEditor.opener.settingNotSaved", "Setting not saved"),
                                    &e,
                                    cx,
                                )
                            });
                        }
                    }
                    Some(false) => {}
                }
            }
            let (mut confirm_large_ok, mut confirm_sensitive_ok) = (false, false);
            loop {
                let (conn, remote) = (connection_id.clone(), path.clone());
                let (large, sensitive) = (confirm_large_ok, confirm_sensitive_ok);
                let Ok(task) = cx.update(|_, cx| {
                    let edits = cx.backend().edits.clone();
                    cx.backend().spawn(async move {
                        edits
                            .open(OpenRequest {
                                connection_id: &conn,
                                path: &remote,
                                size,
                                confirm_large: large,
                                confirm_sensitive: sensitive,
                            })
                            .await
                            .map_err(CommandError::from)
                    })
                }) else {
                    return;
                };
                let result = task
                    .await
                    .unwrap_or_else(|| Err(carapace_core::localfs::interrupted().into()));
                let err = match result {
                    Ok(_) => return,
                    Err(err) => err,
                };
                let ask = cx.update(|window, cx| match err.code {
                    "sensitive" if !confirm_sensitive_ok => {
                        Some((true, confirm_sensitive(&name, window, cx)))
                    }
                    "large_file" if !confirm_large_ok => {
                        let listed = size.or_else(|| err.params.get("size")?.as_u64());
                        Some((false, confirm_large(listed, window, cx)))
                    }
                    _ => {
                        refused(&err, &name, &host, size, cx);
                        None
                    }
                });
                let Ok(Some((sensitive, answer))) = ask else {
                    return;
                };
                if !answer.await.unwrap_or(false) {
                    return;
                }
                if sensitive {
                    confirm_sensitive_ok = true;
                } else {
                    confirm_large_ok = true;
                }
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt as _;

    use super::*;
    use crate::ui::dialog_buttons::testing::*;

    #[gpui_kit::test]
    fn enter_as_the_question_opens_copies_no_file_with_secrets(cx: &mut TestAppContext) {
        let window = window(cx);
        let mut answer = act(window, cx, |w, cx| confirm_sensitive("id_work", w, cx));
        assert!(focused("cancel", window, cx));
        act(window, cx, |w, cx| w.press("enter", cx));
        assert_eq!(answer.try_recv(), Ok(Some(false)));
    }
}
