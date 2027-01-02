//! Editing what the configuration holds: projects, collections, hosts, variables and
//! environments. The edits run in `carapace_core::edit` off the UI thread; after each one the
//! [`AppModel`] reloads so the sidebar and the pages show the result.
//!
//! Entry points for the sidebar and the title bar: [`new_project`], [`node_menu`],
//! [`new_host`], [`edit_host`], [`new_collection`], [`rename_collection`], [`delete_node`],
//! [`move_node`] (no question asked, for drag and drop) and [`move_node_asking`], and the pages
//! [`GlobalVariablesPage`] and [`ProjectPage`].

mod confirm;
pub mod environments;
pub mod form_dialog;
pub mod host_editor;
pub(crate) mod host_test;
mod jump_field;
pub(crate) mod location;
mod move_dialog;
pub(crate) mod name_dialog;
mod project_page;
pub mod validate;
pub mod variables;

use std::future::Future;

use carapace_core::config::{Node, jump};
use carapace_core::edit;
use carapace_core::error::CommandError;
use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, Context, SharedString, Window};

pub use project_page::{Lists, ProjectPage};
pub use variables::GlobalVariablesPage;

use crate::backend::BackendExt;
use crate::i18n::{error_text, t, tf};
use crate::model::{AppModel, Scope};
use crate::shell::workspace::{Route, Workspace};
use crate::ui::{Answers as _, notice};
pub use confirm::Counts;

type Res<T> = Result<T, CommandError>;

/// Runs `op` on the core runtime; on success the model reloads before `then` runs.
pub fn call<T: Send + 'static>(
    op: impl Future<Output = Res<T>> + Send + 'static,
    then: impl FnOnce(Res<T>, &mut App) + 'static,
    cx: &mut App,
) {
    let running = cx.backend().spawn(op);
    cx.spawn(async move |cx| {
        let result = running.await.unwrap_or_else(|| {
            Err(CommandError::new(
                "unknown",
                "the operation stopped before it finished",
            ))
        });
        cx.update(|cx| {
            if result.is_ok() {
                AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
            }
            then(result, cx);
        });
    })
    .detach();
}

/// [`call`] that reports a failure in a notification titled `failed`.
pub fn apply<T: Send + 'static>(
    failed: SharedString,
    op: impl Future<Output = Res<T>> + Send + 'static,
    cx: &mut App,
) {
    call(
        op,
        move |result, cx| {
            if let Err(e) = result {
                notify_error(failed, &e, cx);
            }
        },
        cx,
    );
}

pub fn notify_error(title: SharedString, error: &CommandError, cx: &mut App) {
    crate::ui::notify(notice::error(error_text(error)).title(title), cx);
}

fn not_saved(noun: &str) -> SharedString {
    tf(
        "common.error.notSaved",
        "{noun, select, host {Host not saved} project {Project not saved} collection {Collection not saved} other {Not saved}}",
        &[("noun", noun)],
    )
}

pub(crate) fn name_taken(noun: &str) -> SharedString {
    tf(
        "common.error.nameTaken",
        "{noun, select, host {A host with this name already exists} project {A project with this name already exists} collection {A collection with this name already exists} other {This name is already used}}",
        &[("noun", noun)],
    )
}

/// Shows a scope's page: Home or the project's.
pub fn go_to(scope: Scope, cx: &mut App) {
    let route = match &scope {
        Scope::Home => Route::Home,
        Scope::Project(id) => Route::Project(id.clone()),
    };
    AppModel::global(cx).update(cx, |m, cx| m.set_scope(scope, cx));
    Workspace::global(cx).update(cx, |w, cx| w.navigate(route, cx));
}

pub fn new_project(window: &mut Window, cx: &mut App) {
    name_dialog::open(
        name_dialog::Spec {
            title: t("projectTree.actions.newProject", "New project"),
            submit: t("common.create", "Create"),
            initial: String::new(),
            placeholder: None,
            noun: "project",
        },
        |name, cx, done| {
            let backend = cx.backend();
            let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
            call(
                async move { edit::create_project(&store, &secrets, &name) },
                move |result, cx| {
                    let id = result.as_ref().ok().map(|p| p.id.clone());
                    done(result.map(|_| ()), cx);
                    if let Some(id) = id {
                        go_to(Scope::Project(id), cx);
                    }
                },
                cx,
            );
        },
        window,
        cx,
    );
}

pub fn rename_project(project_id: String, window: &mut Window, cx: &mut App) {
    let Some(current) = AppModel::global(cx)
        .read(cx)
        .project(&project_id)
        .map(|p| p.name.clone())
    else {
        return;
    };
    name_dialog::open(
        name_dialog::Spec {
            title: t("projectTree.actions.renameProject", "Rename project"),
            submit: t("common.rename", "Rename"),
            initial: current,
            placeholder: None,
            noun: "project",
        },
        move |name, cx, done| {
            let backend = cx.backend();
            let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
            let id = project_id.clone();
            call(
                async move { edit::rename_project(&store, &secrets, &id, &name).map(|_| ()) },
                done,
                cx,
            );
        },
        window,
        cx,
    );
}

/// `project_id` and `parent_id` `None` create it at the top level of Home.
pub fn new_collection(
    project_id: Option<String>,
    parent_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    name_dialog::open(
        name_dialog::Spec {
            title: t("projectTree.actions.newCollection", "New collection"),
            submit: t("common.create", "Create"),
            initial: String::new(),
            placeholder: Some(t("projectTree.actions.collectionPlaceholder", "Backend")),
            noun: "collection",
        },
        move |name, cx, done| {
            let store = cx.backend().store.clone();
            let (project, parent) = (project_id.clone(), parent_id.clone());
            call(
                async move {
                    edit::create_collection(&store, project.as_deref(), parent.as_deref(), &name)
                        .map(|_| ())
                },
                done,
                cx,
            );
        },
        window,
        cx,
    );
}

pub fn rename_collection(collection_id: String, window: &mut Window, cx: &mut App) {
    let Some(current) = AppModel::global(cx)
        .read(cx)
        .node(&collection_id)
        .map(|n| n.name().to_owned())
    else {
        return;
    };
    name_dialog::open(
        name_dialog::Spec {
            title: t("projectTree.actions.renameCollection", "Rename collection"),
            submit: t("common.rename", "Rename"),
            initial: current,
            placeholder: None,
            noun: "collection",
        },
        move |name, cx, done| {
            let store = cx.backend().store.clone();
            let id = collection_id.clone();
            call(
                async move { edit::rename_collection(&store, &id, &name).map(|_| ()) },
                done,
                cx,
            );
        },
        window,
        cx,
    );
}

/// Opens the editor of a new host in a workspace tab.
pub fn new_host(
    project_id: Option<String>,
    parent_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    host_editor::open_new(project_id, parent_id, window, cx);
}

pub fn edit_host(host_id: String, window: &mut Window, cx: &mut App) {
    host_editor::open_edit(host_id, window, cx);
}

/// Asks, then deletes a project, collection or host with what it owns.
pub fn delete_node(node_id: String, window: &mut Window, cx: &mut App) {
    confirm::delete_node(node_id, window, cx);
}

pub fn delete_project(project_id: String, window: &mut Window, cx: &mut App) {
    confirm::delete_project(project_id, window, cx);
}

/// Moves a node under `parent_id` in the scope `project_id` (`None`: Home). A move to another
/// scope closes the open connections of the moved hosts and forgets their saved passwords.
pub fn move_node(
    node_id: String,
    project_id: Option<String>,
    parent_id: Option<String>,
    cx: &mut App,
) {
    let failed = match AppModel::global(cx).read(cx).node(&node_id) {
        Some(Node::Host(_)) => t("projectTree.move.hostFailed", "Host not moved"),
        Some(Node::Request(_)) => t("projectTree.move.requestFailed", "Request not moved"),
        Some(Node::Command(_)) => t("projectTree.move.commandFailed", "Command not moved"),
        _ => t("projectTree.move.collectionFailed", "Collection not moved"),
    };
    let backend = cx.backend();
    let (store, secrets, ssh) = (
        backend.store.clone(),
        backend.secrets.clone(),
        backend.ssh.clone(),
    );
    apply(
        failed,
        async move {
            edit::move_node(
                &store,
                &secrets,
                &ssh,
                &node_id,
                project_id.as_deref(),
                parent_id.as_deref(),
            )
            .await
            .map(|_| ())
        },
        cx,
    );
}

/// Where a node can be moved: the top level or a collection of a scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub project_id: Option<String>,
    pub parent_id: Option<String>,
    pub label: String,
}

/// Every place `node_id` can move to: Home, then each project, each with its collections; not
/// the node itself, what is under it, nor where it is now.
pub fn destinations(model: &AppModel, node_id: &str) -> Vec<Destination> {
    let Some(node) = model.node(node_id) else {
        return Vec::new();
    };
    let nodes: &[Node] = model.config.as_ref().map_or(&[], |c| &c.nodes);
    let inside = confirm::descendants(nodes, node_id);
    let excluded = |id: &str| id == node_id || inside.iter().any(|n| n.id() == id);
    let mut out = Vec::new();
    let home = t("common.home", "Home").to_string();
    let scopes = std::iter::once((None, home)).chain(
        model
            .projects()
            .iter()
            .map(|p| (Some(p.id.clone()), p.name.clone())),
    );
    for (project, scope) in scopes {
        out.push(Destination {
            project_id: project.clone(),
            parent_id: None,
            label: tf(
                "projectTree.topLevel",
                "{scope} (top level)",
                &[("scope", &scope)],
            )
            .to_string(),
        });
        fn walk(
            model: &AppModel,
            project: &Option<String>,
            parent: Option<&str>,
            prefix: &str,
            excluded: &dyn Fn(&str) -> bool,
            out: &mut Vec<Destination>,
        ) {
            for n in model.children(project.as_deref(), parent) {
                if let Node::Collection(c) = n
                    && !excluded(&c.id)
                {
                    let label = format!("{prefix} / {}", c.name);
                    out.push(Destination {
                        project_id: project.clone(),
                        parent_id: Some(c.id.clone()),
                        label: label.clone(),
                    });
                    walk(model, project, Some(&c.id), &label, excluded, out);
                }
            }
        }
        walk(model, &project, None, &scope, &excluded, &mut out);
    }
    out.retain(|d| {
        d.project_id.as_deref() != node.project_id() || d.parent_id.as_deref() != node.parent_id()
    });
    out
}

/// Moves a node, asking first when it leaves its scope: its hosts and requests then use other
/// variables, and its hosts lose their open connections and their saved passwords. A command
/// loses nothing: its variables come from the host it runs on.
pub fn move_node_asking(node_id: String, to: Destination, window: &mut Window, cx: &mut App) {
    let model = AppModel::global(cx).read(cx);
    let Some(node) = model.node(&node_id) else {
        return;
    };
    if node.project_id() == to.project_id.as_deref() || matches!(node, Node::Command(_)) {
        move_node(node_id, to.project_id, to.parent_id, cx);
        return;
    }
    let name = node.name().to_owned();
    let project = to
        .project_id
        .as_deref()
        .and_then(|id| model.project(id))
        .map(|p| p.name.clone());
    let nodes: &[Node] = model.config.as_ref().map_or(&[], |c| &c.nodes);
    let inside = confirm::Counts::of(confirm::descendants(nodes, &node_id));
    let content = confirm::Counts {
        collections: 0,
        commands: 0,
        ..inside
    };
    let way = match (node.project_id(), &to.project_id) {
        (Some(_), None) => "out",
        (None, Some(_)) => "into",
        _ => "other",
    };
    let content = match (node, &project) {
        (Node::Host(_), Some(project)) => tf(
            "projectTree.move.warning.hostToProject",
            "{name} will use the variables of {project}. Its open connections are closed and its saved passwords are forgotten.",
            &[("name", &name), ("project", project)],
        ),
        (Node::Host(_), None) => tf(
            "projectTree.move.warning.hostToHome",
            "{name} will use global variables only. Its open connections are closed and its saved passwords are forgotten.",
            &[("name", &name)],
        ),
        (Node::Request(_), Some(project)) => tf(
            "projectTree.move.warning.requestToProject",
            "{name} will use the variables of {project}.",
            &[("name", &name), ("project", project)],
        ),
        (Node::Request(_), None) => tf(
            "projectTree.move.warning.requestToHome",
            "{name} will use global variables only.",
            &[("name", &name)],
        ),
        // Nothing in it changes in a way that needs a warning.
        (Node::Command(_), _) => return,
        (Node::Collection(_), _) if content.hosts + content.requests == 0 => {
            move_node(node_id, to.project_id, to.parent_id, cx);
            return;
        }
        (Node::Collection(_), project) => {
            let text = content.text();
            let uses = match project {
                Some(project) => tf(
                    "projectTree.move.warning.contentToProject",
                    "Everything in {name} ({content}) will use the variables of {project}.",
                    &[("content", &text), ("name", &name), ("project", project)],
                ),
                None => tf(
                    "projectTree.move.warning.contentToHome",
                    "Everything in {name} ({content}) will use global variables only.",
                    &[("content", &text), ("name", &name)],
                ),
            };
            if content.hosts == 0 {
                uses
            } else {
                SharedString::from(format!(
                    "{uses} {}",
                    t(
                        "projectTree.move.warning.hostsClosed",
                        "The open connections of its hosts are closed and their saved passwords are forgotten.",
                    )
                ))
            }
        }
    };
    let broken: Vec<String> = model.config.as_ref().map_or_else(Vec::new, |config| {
        jump::broken_by_move(config, &node_id, to.project_id.as_deref())
            .iter()
            .map(|h| h.name.clone())
            .collect()
    });
    let content = if broken.is_empty() {
        content
    } else {
        let line = tf(
            "jumpHost.moveBreaks",
            "{count, plural, one {# host loses its jump host: {names}.} other {# hosts lose their jump host: {names}.}}",
            &[
                ("count", &broken.len().to_string()),
                ("names", &crate::connect::name_list(&broken)),
            ],
        );
        format!("{content} {line}").into()
    };
    let title = match way {
        "out" => t(
            "projectTree.move.warning.question.out",
            "Move out of the project?",
        ),
        "into" => t(
            "projectTree.move.warning.question.into",
            "Move into a project?",
        ),
        _ => t(
            "projectTree.move.warning.question.other",
            "Move to another project?",
        ),
    };
    let to = std::rc::Rc::new((node_id, to));
    window.open_alert_dialog(cx, move |alert, _, _| {
        let to = to.clone();
        alert
            .title(title.clone())
            .description(content.clone())
            .answers(
                t("common.cancel", "Cancel"),
                t("projectTree.moveDialog.move", "Move"),
                ButtonVariant::Primary,
                move |_, cx| {
                    let (id, d) = (to.0.clone(), to.1.clone());
                    move_node(id, d.project_id, d.parent_id, cx);
                    true
                },
            )
    });
}

/// The edit actions of a tree row, appended to `menu`, with a "Move to" submenu: for the row
/// menus of the pages. The submenu needs the menu's own context.
pub fn node_menu(
    menu: PopupMenu,
    node: &Node,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if matches!(node, Node::Request(_) | Node::Command(_)) {
        return node_context_menu(menu, node);
    }
    let id = node.id().to_owned();
    let places = destinations(AppModel::global(cx).read(cx), &id);
    let moving = id.clone();
    edit_items(menu, node)
        .submenu_with_icon(
            Some(IconName::FolderInput.into()),
            t("manage.moveTo", "Move to"),
            window,
            cx,
            move |mut sub, _, _| {
                for place in &places {
                    let (id, place) = (moving.clone(), place.clone());
                    sub = sub.item(PopupMenuItem::new(place.label.clone()).on_click(
                        move |_, window, cx| {
                            move_node_asking(id.clone(), place.clone(), window, cx)
                        },
                    ));
                }
                sub
            },
        )
        .separator()
        .item(delete_item(id))
}

/// [`node_menu`] with "Move to…" opening a dialog instead of a submenu, for menus built outside
/// the popup's context (the sidebar's context menu), for requests and for commands.
pub fn node_context_menu(menu: PopupMenu, node: &Node) -> PopupMenu {
    let id = node.id().to_owned();
    let (menu, delete) = match node {
        Node::Request(_) => (
            crate::http::request_items(menu, &id),
            crate::http::delete_item(id.clone()),
        ),
        Node::Command(_) => (
            crate::commands::row_items(menu, &id),
            crate::commands::delete_item(id.clone()),
        ),
        _ => (edit_items(menu, node), delete_item(id.clone())),
    };
    menu.item(
        PopupMenuItem::new(t("shell.locationBar.moveTo", "Move to…"))
            .icon(IconName::FolderInput)
            .on_click(move |_, window, cx| move_dialog::open(id.clone(), window, cx)),
    )
    .separator()
    .item(delete)
}

fn edit_items(menu: PopupMenu, node: &Node) -> PopupMenu {
    let id = node.id().to_owned();
    let project = node.project_id().map(str::to_owned);
    match node {
        Node::Collection(_) => {
            let (host_project, host_parent) = (project.clone(), Some(id.clone()));
            let (req_project, req_parent) = (project.clone(), Some(id.clone()));
            let (coll_project, coll_parent) = (project, Some(id.clone()));
            menu.item(
                PopupMenuItem::new(t("projectTree.actions.newHost", "New host"))
                    .icon(IconName::Plus)
                    .on_click(move |_, window, cx| {
                        new_host(host_project.clone(), host_parent.clone(), window, cx)
                    }),
            )
            .item(crate::http::new_request_item(
                req_project.clone(),
                req_parent.clone(),
            ))
            .item(crate::commands::new_command_item(
                req_project.clone(),
                req_parent.clone(),
            ))
            .item(crate::data_transfer::import_ssh_config_item(
                req_project.clone(),
                req_parent.clone(),
            ))
            .item(crate::http::import_curl_item(
                req_project.clone(),
                req_parent.clone(),
            ))
            .item(crate::http::import_postman_item(req_project, req_parent))
            .item(
                PopupMenuItem::new(t("projectTree.actions.newCollection", "New collection"))
                    .icon(IconName::FolderPlus)
                    .on_click(move |_, window, cx| {
                        new_collection(coll_project.clone(), coll_parent.clone(), window, cx)
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new(t("common.rename", "Rename"))
                    .icon(IconName::Pencil)
                    .on_click(move |_, window, cx| rename_collection(id.clone(), window, cx)),
            )
        }
        Node::Host(_) => menu.item(
            PopupMenuItem::new(t("projectTree.actions.editHost", "Edit host"))
                .icon(IconName::Pencil)
                .on_click(move |_, window, cx| edit_host(id.clone(), window, cx)),
        ),
        Node::Request(_) | Node::Command(_) => menu,
    }
}

fn delete_item(id: String) -> PopupMenuItem {
    PopupMenuItem::new(t("common.delete", "Delete"))
        .icon(IconName::Trash)
        .on_click(move |_, window, cx| delete_node(id.clone(), window, cx))
}
