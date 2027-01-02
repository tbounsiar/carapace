//! HTTP requests: a saved request opens in a workspace tab (key `request:{id}`) where it is
//! edited, sent and its response read. Sends and edits run in `carapace_core::http`; secret
//! variables are read from the keychain there and never reach this module.
//!
//! Entry points: [`open`], [`new_request`], [`request_items`] and [`delete_item`] (row menus of a request),
//! [`init`] for the key bindings.

mod format;
pub mod history;
mod kv;
mod render;
mod response;
mod view;

#[cfg(test)]
mod tests;

use std::rc::Rc;

use carapace_core::config::Node;
use carapace_core::config::model::Request;
use carapace_core::http::requests;
use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AppContext as _, KeyBinding, SharedString, Window, actions};

use crate::backend::BackendExt as _;
use crate::i18n::{t, tf};
use crate::manage::{call, name_dialog, notify_error};
use crate::model::AppModel;
use crate::shell::workspace::Workspace;
use crate::ui::Answers as _;
pub use view::RequestView;

actions!(
    request,
    [
        /// Sends the request of the active tab, or cancels its send.
        SendRequest,
        /// Saves the request of the active tab.
        SaveRequest,
    ]
);

const CONTEXT: &str = "Request";

pub fn init(cx: &mut App) {
    let (send, save) = if cfg!(target_os = "macos") {
        ("cmd-enter", "cmd-s")
    } else {
        ("ctrl-enter", "ctrl-s")
    };
    cx.bind_keys([
        KeyBinding::new(send, SendRequest, Some(CONTEXT)),
        KeyBinding::new(save, SaveRequest, Some(CONTEXT)),
    ]);
    history::init(cx);
}

pub(crate) fn tab_key(request_id: &str) -> SharedString {
    format!("request:{request_id}").into()
}

/// Opens (or focuses) the tab of a saved request.
pub fn open(request_id: String, window: &mut Window, cx: &mut App) {
    let Some(request) = AppModel::global(cx)
        .read(cx)
        .node(&request_id)
        .and_then(Node::as_request)
        .cloned()
    else {
        return;
    };
    open_request(request, window, cx);
}

/// [`open`] for a request just created or copied, which the model may not hold yet.
fn open_request(request: Request, window: &mut Window, cx: &mut App) {
    let request_id = request.id.clone();
    Workspace::global(cx).update(cx, |w, cx| {
        w.open(
            tab_key(&request_id),
            |cx| cx.new(|cx| RequestView::new(request, window, cx)),
            cx,
        )
    });
    // After the frame: a dialog that just closed hands focus back to where it was first.
    window.defer(cx, move |window, cx| {
        if let Some(view) = open_view(&request_id, cx) {
            view.update(cx, |v, cx| v.focus_url(window, cx));
        }
    });
}

fn close_tab(request_id: &str, cx: &mut App) {
    let key = tab_key(request_id);
    Workspace::global(cx).update(cx, |w, cx| {
        if let Some(i) = w.tabs.iter().position(|t| t.key == key) {
            w.close(i, cx);
        }
    });
}

/// The open tab of a request, if any.
fn open_view(request_id: &str, cx: &App) -> Option<gpui_kit::Entity<RequestView>> {
    let key = tab_key(request_id);
    Workspace::global(cx)
        .read(cx)
        .tabs
        .iter()
        .find(|t| t.key == key)
        .and_then(|t| t.view.clone().downcast::<RequestView>().ok())
}

/// Asks for a name and a location (preset on `parent_id`), creates a GET request with an empty URL and opens it. `project_id` and
/// `parent_id` `None`: the top level of Home.
pub fn new_request(
    project_id: Option<String>,
    parent_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let handle = window.window_handle();
    let scope = project_id.clone();
    name_dialog::open_placed(
        name_dialog::Spec {
            title: t("requests.dialog.newTitle", "New request"),
            submit: t("common.create", "Create"),
            initial: String::new(),
            placeholder: Some(t("requests.dialog.placeholder", "Get user")),
            noun: "request",
        },
        scope.as_deref(),
        parent_id.as_deref(),
        move |name, parent, cx, done| {
            let store = cx.backend().store.clone();
            let project = project_id.clone();
            call(
                async move {
                    requests::create(&store, project.as_deref(), parent.as_deref(), &name, None)
                },
                move |result, cx| {
                    let created = result.as_ref().ok().cloned();
                    done(result.map(|_| ()), cx);
                    if let Some(request) = created {
                        let _ =
                            handle.update(cx, |_, window, cx| open_request(request, window, cx));
                    }
                },
                cx,
            );
        },
        window,
        cx,
    );
}

pub fn rename_request(request_id: String, window: &mut Window, cx: &mut App) {
    let Some(current) = AppModel::global(cx)
        .read(cx)
        .node(&request_id)
        .map(|n| n.name().to_owned())
    else {
        return;
    };
    name_dialog::open(
        name_dialog::Spec {
            title: t("requests.dialog.renameTitle", "Rename request"),
            submit: t("common.rename", "Rename"),
            initial: current,
            placeholder: None,
            noun: "request",
        },
        move |name, cx, done| {
            let store = cx.backend().store.clone();
            let id = request_id.clone();
            call(
                async move { requests::rename(&store, &id, &name).map(|_| ()) },
                done,
                cx,
            );
        },
        window,
        cx,
    );
}

/// Copies the saved request next to it under the first free "{name} copy" name, then opens
/// the copy.
pub fn duplicate_request(request_id: String, window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let model = AppModel::global(cx).read(cx);
    let Some(source) = model.node(&request_id).map(|n| n.name().to_owned()) else {
        return;
    };
    let Some(name) = model.config.as_ref().and_then(|config| {
        requests::free_name(
            config,
            &request_id,
            || {
                tf(
                    "requests.duplicate.name",
                    "{name} copy",
                    &[("name", &source)],
                )
                .to_string()
            },
            |n| {
                tf(
                    "requests.duplicate.nameN",
                    "{name} copy {n}",
                    &[("name", &source), ("n", &n.to_string())],
                )
                .to_string()
            },
        )
    }) else {
        return;
    };
    let store = cx.backend().store.clone();
    call(
        async move { requests::duplicate(&store, &request_id, &name) },
        move |result, cx| match result {
            Ok(copy) => {
                let _ = handle.update(cx, |_, window, cx| {
                    window.push_notification(
                        Notification::success(tf(
                            "requests.duplicate.toast",
                            "Duplicated “{name}”",
                            &[("name", &source)],
                        )),
                        cx,
                    );
                    open_request(copy, window, cx);
                });
            }
            Err(e) => notify_error(
                t("requests.duplicate.failed", "Request not duplicated"),
                &e,
                cx,
            ),
        },
        cx,
    );
}

/// Asks, then deletes the request and closes its tab.
pub fn delete_request(request_id: String, window: &mut Window, cx: &mut App) {
    let Some(name) = AppModel::global(cx)
        .read(cx)
        .node(&request_id)
        .map(|n| n.name().to_owned())
    else {
        return;
    };
    let mut body = tf(
        "requests.delete.body",
        "“{name}” will be deleted.",
        &[("name", &name)],
    )
    .to_string();
    if open_view(&request_id, cx).is_some_and(|v| v.read(cx).dirty(cx)) {
        body.push(' ');
        body.push_str(&tf(
            "requests.delete.unsaved",
            "Unsaved changes in {name} will be lost.",
            &[("name", &name)],
        ));
    }
    let id = Rc::new(request_id);
    let with_history = history::deleted_with(vec![(*id).clone()], window, cx);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let id = id.clone();
        alert
            .title(t("requests.delete.title", "Delete request?"))
            .description(format!("{body}{}", with_history.borrow()))
            .answers(
                t("common.cancel", "Cancel"),
                t("common.delete", "Delete"),
                ButtonVariant::Danger,
                move |_, cx| {
                    let id = (*id).clone();
                    let store = cx.backend().store.clone();
                    let deleted = id.clone();
                    call(
                        async move { requests::delete(&store, &deleted) },
                        move |result, cx| match result {
                            Ok(()) => {
                                close_tab(&id, cx);
                                history::forget(vec![id], cx);
                            }
                            Err(e) => notify_error(
                                t("requests.delete.failed", "Request not deleted"),
                                &e,
                                cx,
                            ),
                        },
                        cx,
                    );
                    true
                },
            )
    });
}

/// The actions on a request row: open, rename, duplicate, delete.
/// The request actions of a row menu, before "Move to…": open, rename and duplicate.
pub fn request_items(menu: PopupMenu, request_id: &str) -> PopupMenu {
    let (open_id, rename_id, dup_id) = (
        request_id.to_owned(),
        request_id.to_owned(),
        request_id.to_owned(),
    );
    menu.item(
        PopupMenuItem::new(t("requests.menu.open", "Open"))
            .icon(IconName::Globe)
            .on_click(move |_, window, cx| open(open_id.clone(), window, cx)),
    )
    .item(
        PopupMenuItem::new(t("requests.menu.rename", "Rename"))
            .icon(IconName::Pencil)
            .on_click(move |_, window, cx| rename_request(rename_id.clone(), window, cx)),
    )
    .item(
        PopupMenuItem::new(t("requests.menu.duplicate", "Duplicate"))
            .icon(IconName::CopyPlus)
            .on_click(move |_, window, cx| duplicate_request(dup_id.clone(), window, cx)),
    )
}

pub fn delete_item(request_id: String) -> PopupMenuItem {
    PopupMenuItem::new(t("requests.menu.delete", "Delete"))
        .icon(IconName::Trash)
        .on_click(move |_, window, cx| delete_request(request_id.clone(), window, cx))
}

/// The "New request" item of a scope menu, "New request here" in a collection's.
pub fn new_request_item(project_id: Option<String>, parent_id: Option<String>) -> PopupMenuItem {
    let label = if parent_id.is_some() {
        t("requests.newHere", "New request here")
    } else {
        t("requests.new", "New request")
    };
    PopupMenuItem::new(label)
        .icon(IconName::FilePlus)
        .on_click(move |_, window, cx| {
            new_request(project_id.clone(), parent_id.clone(), window, cx)
        })
}

/// "Import curl…" of a scope or collection menu.
pub fn import_curl_item(project_id: Option<String>, parent_id: Option<String>) -> PopupMenuItem {
    PopupMenuItem::new(t("httpImport.menu.curl", "Import curl…"))
        .icon(IconName::Globe)
        .on_click(move |_, window, cx| {
            crate::data_transfer::import_curl(project_id.clone(), parent_id.clone(), window, cx)
        })
}

/// "Import Postman collection…" of a scope or collection menu.
pub fn import_postman_item(project_id: Option<String>, parent_id: Option<String>) -> PopupMenuItem {
    PopupMenuItem::new(t("httpImport.menu.postman", "Import Postman collection…"))
        .icon(IconName::FolderPlus)
        .on_click(move |_, _, cx| {
            crate::data_transfer::import_postman(project_id.clone(), parent_id.clone(), cx)
        })
}
