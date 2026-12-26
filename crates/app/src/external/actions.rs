//! Row and page actions of the Edited files page, also used by the alerts' Review.

use carapace_core::error::CommandError;
use carapace_core::external::{Choice as CoreChoice, ConflictKind, EditedFile};
use carapace_core::ssh::connection_id;
use gpui_kit::{App, AsyncWindowContext, SharedString, Task, Window};

use super::{confirm, host_name, notify_error, view};
use crate::backend::BackendExt;
use crate::connect::{ConnState, Connections};
use crate::editor::choice::{self, Choice, ChoiceKind};
use crate::i18n::{t, tf};
use crate::model::AppModel;

fn host_exists(file: &EditedFile, cx: &App) -> bool {
    AppModel::global(cx).read(cx).host(&file.host_id).is_some()
}

fn connected(file: &EditedFile, cx: &App) -> bool {
    let id = connection_id(&file.host_id, file.environment_id.as_deref());
    Connections::global(cx)
        .is_none_or(|c| c.read(cx).registry.get(&id).map(|e| e.state) == Some(ConnState::Connected))
}

/// Connects the file's host when needed; `true` once connected.
fn ensure_connected(file: &EditedFile, window: &mut Window, cx: &mut App) -> Task<bool> {
    if connected(file, cx) {
        return Task::ready(true);
    }
    let connect = crate::connect::connect(
        file.host_id.clone(),
        file.environment_id.clone(),
        window,
        cx,
    );
    cx.spawn(async move |_| connect.await.is_ok())
}

async fn run<T: Send + 'static>(
    cx: &mut AsyncWindowContext,
    work: impl FnOnce(
        carapace_core::external::ExternalEdits,
    ) -> futures::future::BoxFuture<
        'static,
        Result<T, carapace_core::external::EditError>,
    >,
) -> Result<T, CommandError> {
    let Ok(task) = cx.update(|_, cx| {
        let edits = cx.backend().edits.clone();
        cx.backend().spawn(work(edits))
    }) else {
        return Err(carapace_core::localfs::interrupted().into());
    };
    match task.await {
        Some(result) => result.map_err(CommandError::from),
        None => Err(carapace_core::localfs::interrupted().into()),
    }
}

fn not_uploaded(file: &EditedFile) -> SharedString {
    tf(
        "externalEditor.actions.notUploaded",
        "{name} not uploaded",
        &[("name", &file.name)],
    )
}

/// Upload, Retry and Upload now: connects first when needed; a conflict opens its dialog.
pub fn upload(file: EditedFile, window: &mut Window, cx: &mut App) {
    if !host_exists(&file, cx) {
        return;
    }
    let ready = ensure_connected(&file, window, cx);
    window
        .spawn(cx, async move |cx| {
            if !ready.await {
                return;
            }
            let id = file.id.clone();
            let result = run(cx, move |edits| {
                Box::pin(async move { edits.upload_now(&id).await })
            })
            .await;
            let _ = cx.update(|window, cx| match result {
                Ok(updated) if updated.conflict.is_some() => resolve(updated, window, cx),
                Ok(_) => {}
                Err(e) => notify_error(not_uploaded(&file), &e, cx),
            });
        })
        .detach();
}

pub fn reconnect(file: EditedFile, window: &mut Window, cx: &mut App) {
    if host_exists(&file, cx) {
        crate::connect::connect(file.host_id, file.environment_id, window, cx).detach();
    }
}

/// The conflict dialog; Keep my copy leaves the file held.
pub fn resolve(file: EditedFile, window: &mut Window, cx: &mut App) {
    let kind = if file.conflict == Some(ConflictKind::Deleted) {
        ChoiceKind::ExternalDeleted
    } else {
        ChoiceKind::ExternalChanged
    };
    let answer = choice::ask(kind, &file.name, &host_name(&file.host_id, cx), window, cx);
    window
        .spawn(cx, async move |cx| {
            let choice = answer.await.unwrap_or_default();
            let _ = cx.update(|window, cx| match choice {
                Choice::Stop => stop(file, window, cx),
                Choice::Overwrite => apply_choice(file, CoreChoice::Overwrite, false, window, cx),
                Choice::UseServer => apply_choice(file, CoreChoice::UseServer, false, window, cx),
                _ => {}
            });
        })
        .detach();
}

fn apply_choice(
    file: EditedFile,
    choice: CoreChoice,
    confirm_large: bool,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            let id = file.id.clone();
            let result = run(cx, move |edits| {
                Box::pin(async move { edits.resolve(&id, choice, confirm_large).await })
            })
            .await;
            let Err(e) = result else {
                return;
            };
            let title = tf(
                "externalEditor.actions.notUpdated",
                "{name} not updated",
                &[("name", &file.name)],
            );
            if e.code == "large_file" && !confirm_large {
                let Ok(answer) = cx
                    .update(|window, cx| super::opener::confirm_large(Some(file.size), window, cx))
                else {
                    return;
                };
                if answer.await.unwrap_or(false) {
                    let _ = cx.update(|window, cx| apply_choice(file, choice, true, window, cx));
                }
                return;
            }
            let _ = cx.update(|_, cx| {
                if e.code == "blocked_type" {
                    let text = view::blocked_type_text(&file.name);
                    crate::ui::notify(
                        gpui_kit::component::notification::Notification::error(text).title(title),
                        cx,
                    );
                } else {
                    notify_error(title, &e, cx);
                }
            });
        })
        .detach();
}

fn confirm_stop(
    file: &EditedFile,
    window: &mut Window,
    cx: &mut App,
) -> futures::channel::oneshot::Receiver<bool> {
    confirm(
        tf(
            "externalEditor.actions.stopTitle",
            "Stop editing {name}?",
            &[("name", &file.name)],
        ),
        tf(
            "externalEditor.actions.stopContent",
            "Your changes were not uploaded to {host} and will be deleted.",
            &[("host", &host_name(&file.host_id, cx))],
        ),
        t(
            "externalEditor.actions.stopAndDelete",
            "Stop and delete changes",
        ),
        true,
        window,
        cx,
    )
}

/// Stops editing; asks first when the file has changes that are not uploaded.
pub fn stop(file: EditedFile, window: &mut Window, cx: &mut App) {
    let asked = file.not_uploaded.then(|| confirm_stop(&file, window, cx));
    window
        .spawn(cx, async move |cx| {
            if let Some(asked) = asked
                && !asked.await.unwrap_or(false)
            {
                return;
            }
            let (id, force) = (file.id.clone(), file.not_uploaded);
            let result = run(cx, move |edits| {
                Box::pin(async move { edits.stop(&id, force).await })
            })
            .await;
            let title = t("externalEditor.actions.notStopped", "Editing not stopped");
            match result {
                Ok(()) => {}
                // A save landed after the list was drawn: ask, then force.
                Err(e) if e.code == "not_uploaded" => {
                    let Ok(answer) = cx.update(|window, cx| confirm_stop(&file, window, cx)) else {
                        return;
                    };
                    if !answer.await.unwrap_or(false) {
                        return;
                    }
                    let id = file.id.clone();
                    let forced = run(cx, move |edits| {
                        Box::pin(async move { edits.stop(&id, true).await })
                    })
                    .await;
                    if let Err(e) = forced {
                        let _ = cx.update(|_, cx| notify_error(title, &e, cx));
                    }
                }
                Err(e) => {
                    let _ = cx.update(|_, cx| notify_error(title, &e, cx));
                }
            }
        })
        .detach();
}

pub fn stop_all(files: Vec<EditedFile>, window: &mut Window, cx: &mut App) {
    if files.is_empty() {
        return;
    }
    let pending: Vec<String> = files
        .iter()
        .filter(|f| f.not_uploaded)
        .map(|f| f.name.clone())
        .collect();
    let content = if pending.is_empty() {
        t(
            "externalEditor.actions.stopAllContent",
            "Their local copies are deleted.",
        )
    } else {
        tf(
            "externalEditor.actions.stopAllPending",
            "Their local copies are deleted. Not uploaded: {names}.",
            &[("names", &view::name_list(&pending, 5))],
        )
    };
    let answer = confirm(
        tf(
            "externalEditor.actions.stopAllTitle",
            "{count, plural, one {Stop editing 1 file?} other {Stop editing # files?}}",
            &[("count", &files.len().to_string())],
        ),
        content,
        t("externalEditor.actions.stopAll", "Stop all"),
        true,
        window,
        cx,
    );
    window
        .spawn(cx, async move |cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let result = run(cx, |edits| {
                Box::pin(async move { edits.stop_all(true).await })
            })
            .await;
            if let Err(e) = result {
                let _ = cx.update(|_, cx| {
                    notify_error(
                        t("externalEditor.actions.notStopped", "Editing not stopped"),
                        &e,
                        cx,
                    )
                });
            }
        })
        .detach();
}

pub fn discard(file: EditedFile, window: &mut Window, cx: &mut App) {
    let answer = confirm(
        tf(
            "externalEditor.actions.discardTitle",
            "Discard your changes to {name}?",
            &[("name", &file.name)],
        ),
        tf(
            "externalEditor.actions.discardContent",
            "They were never uploaded to {host}.",
            &[("host", &host_name(&file.host_id, cx))],
        ),
        t("externalEditor.actions.discard", "Discard"),
        true,
        window,
        cx,
    );
    window
        .spawn(cx, async move |cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let id = file.id.clone();
            let result = run(cx, move |edits| {
                Box::pin(async move { edits.discard(&id).await })
            })
            .await;
            if let Err(e) = result {
                let _ = cx.update(|_, cx| {
                    notify_error(
                        t(
                            "externalEditor.actions.notDiscarded",
                            "Changes not discarded",
                        ),
                        &e,
                        cx,
                    )
                });
            }
        })
        .detach();
}

pub fn reveal(file: EditedFile, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let id = file.id.clone();
            let result = run(cx, move |edits| {
                Box::pin(async move { edits.reveal(&id).await })
            })
            .await;
            if let Err(e) = result {
                let _ = cx.update(|_, cx| {
                    notify_error(
                        t(
                            "externalEditor.actions.folderNotOpened",
                            "Folder not opened",
                        ),
                        &e,
                        cx,
                    )
                });
            }
        })
        .detach();
}

/// Connects, then runs `then` with the connection id.
fn with_connection(
    file: EditedFile,
    then: impl FnOnce(EditedFile, String, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    if !host_exists(&file, cx) {
        return;
    }
    let connect = crate::connect::connect(
        file.host_id.clone(),
        file.environment_id.clone(),
        window,
        cx,
    );
    window
        .spawn(cx, async move |cx| {
            if let Ok(info) = connect.await {
                let _ = cx.update(|window, cx| then(file, info.connection_id, window, cx));
            }
        })
        .detach();
}

pub fn open_builtin(file: EditedFile, window: &mut Window, cx: &mut App) {
    if view::builtin_blocker(&file).is_some() {
        return;
    }
    with_connection(
        file,
        |file, connection, window, cx| {
            crate::editor::open_remote(
                file.host_id,
                file.environment_id,
                connection,
                file.remote_path,
                Some(file.size),
                window,
                cx,
            )
        },
        window,
        cx,
    );
}

pub fn reopen(file: EditedFile, window: &mut Window, cx: &mut App) {
    with_connection(
        file,
        |file, connection, window, cx| {
            super::open(
                file.host_id,
                file.environment_id,
                connection,
                file.remote_path,
                Some(file.size),
                window,
                cx,
            )
        },
        window,
        cx,
    );
}
