//! Delete confirmations of projects, collections and hosts, with what the delete takes along.

use std::collections::HashSet;
use std::rc::Rc;

use carapace_core::config::{Node, jump};
use carapace_core::edit;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::{App, SharedString, Window};

use super::{call, go_to, notify_error};
use crate::backend::BackendExt;
use crate::i18n::{t, tf};
use crate::model::{AppModel, Scope};
use crate::shell::workspace::Workspace;
use crate::ui::Answers as _;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub collections: usize,
    pub hosts: usize,
    pub requests: usize,
    pub commands: usize,
}

impl Counts {
    pub fn of<'a>(nodes: impl IntoIterator<Item = &'a Node>) -> Self {
        let mut counts = Self::default();
        for node in nodes {
            match node {
                Node::Collection(_) => counts.collections += 1,
                Node::Host(_) => counts.hosts += 1,
                Node::Request(_) => counts.requests += 1,
                Node::Command(_) => counts.commands += 1,
            }
        }
        counts
    }

    /// "2 collections, 12 hosts and 5 requests"; a part with 0 is left out.
    pub fn text(&self) -> String {
        let count = |key, english, n: usize| tf(key, english, &[("count", &n.to_string())]);
        let parts: Vec<SharedString> = [
            (self.collections > 0).then(|| {
                count(
                    "projectTree.counts.collections",
                    "{count, plural, one {# collection} other {# collections}}",
                    self.collections,
                )
            }),
            (self.hosts > 0).then(|| {
                count(
                    "projectTree.counts.hosts",
                    "{count, plural, one {# host} other {# hosts}}",
                    self.hosts,
                )
            }),
            (self.requests > 0).then(|| {
                count(
                    "projectTree.counts.requests",
                    "{count, plural, one {# request} other {# requests}}",
                    self.requests,
                )
            }),
            (self.commands > 0).then(|| {
                count(
                    "projectTree.counts.commands",
                    "{count, plural, one {# command} other {# commands}}",
                    self.commands,
                )
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        match parts.as_slice() {
            [] => String::new(),
            [one] => one.to_string(),
            [head @ .., last] => {
                let head = head
                    .iter()
                    .map(SharedString::as_ref)
                    .collect::<Vec<&str>>()
                    .join(", ");
                tf(
                    "projectTree.counts.list",
                    "{head} and {last}",
                    &[("head", &head), ("last", last)],
                )
                .to_string()
            }
        }
    }
}

/// Every node under `id`, at any depth.
pub fn descendants<'a>(nodes: &'a [Node], id: &str) -> Vec<&'a Node> {
    let mut out: Vec<&Node> = Vec::new();
    let mut parents = vec![id.to_owned()];
    while let Some(parent) = parents.pop() {
        for n in nodes
            .iter()
            .filter(|n| n.parent_id() == Some(parent.as_str()))
        {
            parents.push(n.id().to_owned());
            out.push(n);
        }
    }
    out
}

/// What deleting these hosts also stops or closes: running tunnels, open tabs, files open in an
/// external editor. Empty when nothing.
fn taken_along(ids: &HashSet<String>, cx: &App) -> String {
    let mut lines = crate::tunnels::delete_line(ids, cx);
    lines.push_str(&tab_line(ids, cx));
    lines.push_str(&edited_line(ids, cx));
    lines.push_str(&jump_line(ids, cx));
    lines
}

/// The hosts that stay and use one of these as jump host.
fn jump_line(ids: &HashSet<String>, cx: &App) -> String {
    let removed: Vec<String> = ids.iter().cloned().collect();
    let model = AppModel::global(cx).read(cx);
    let users = match &model.config {
        Some(config) => jump::users_of(config, &removed),
        None => return String::new(),
    };
    if users.is_empty() {
        return String::new();
    }
    let names: Vec<String> = users.iter().map(|h| h.name.clone()).collect();
    format!(
        " {}",
        tf(
            "jumpHost.deleteUsed",
            "{count, plural, one {# host uses it as jump host and will not connect until you edit it: {names}.} other {# hosts use it as jump host and will not connect until you edit them: {names}.}}",
            &[
                ("count", &names.len().to_string()),
                ("names", &crate::connect::name_list(&names)),
            ],
        )
    )
}

/// The workspace tabs of these hosts: closed with them.
fn tab_line(ids: &HashSet<String>, cx: &App) -> String {
    let count = Workspace::global(cx)
        .read(cx)
        .tabs
        .iter()
        .filter(|tab| tab.info(cx).host_id.is_some_and(|h| ids.contains(&h)))
        .count();
    if count == 0 {
        return String::new();
    }
    format!(
        " {}",
        tf(
            "projectTree.actions.tabs",
            "{count, plural, one {# open tab} other {# open tabs}} will be closed.",
            &[("count", &count.to_string())],
        )
    )
}

/// The files of these hosts open in an external editor: they stop syncing.
fn edited_line(ids: &HashSet<String>, cx: &App) -> String {
    let affected: Vec<_> = crate::external::EditedFiles::global(cx)
        .map(|e| {
            e.read(cx)
                .files
                .iter()
                .filter(|f| ids.contains(&f.host_id))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    crate::external::view::delete_lines(&affected)
}

fn request_ids(nodes: &[&Node]) -> Vec<String> {
    nodes
        .iter()
        .filter_map(|n| n.as_request())
        .map(|r| r.id.clone())
        .collect()
}

fn close_tabs(ids: &HashSet<String>, cx: &mut App) {
    Workspace::global(cx).update(cx, |w, cx| {
        while let Some(i) = w
            .tabs
            .iter()
            .position(|tab| tab.info(cx).host_id.is_some_and(|h| ids.contains(&h)))
        {
            w.close(i, cx);
        }
    });
}

/// Asks with a Delete button; `delete` runs once confirmed. The history entries of `requests`
/// are named in the question.
fn confirm_then(
    title: SharedString,
    content: String,
    requests: Vec<String>,
    delete: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let delete = Rc::new(delete);
    let with_history = crate::http::history::deleted_with(requests, window, cx);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let delete = delete.clone();
        alert
            .title(title.clone())
            .description(format!("{content}{}", with_history.borrow()))
            .answers(
                t("common.cancel", "Cancel"),
                t("common.delete", "Delete"),
                ButtonVariant::Danger,
                move |_, cx| {
                    delete(cx);
                    true
                },
            )
    });
}

pub fn delete_project(project_id: String, window: &mut Window, cx: &mut App) {
    let model = AppModel::global(cx).read(cx);
    let Some(project) = model.project(&project_id) else {
        return;
    };
    let nodes: Vec<&Node> = model
        .config
        .iter()
        .flat_map(|c| c.nodes.iter())
        .filter(|n| n.project_id() == Some(project_id.as_str()))
        .collect();
    let name = project.name.clone();
    let ids: HashSet<String> = nodes.iter().map(|n| n.id().to_owned()).collect();
    let requests = request_ids(&nodes);
    let mut content = if nodes.is_empty() {
        tf(
            "projectTree.actions.deleteProject.empty",
            "“{name}” is empty. It will be deleted with its variables. This cannot be undone.",
            &[("name", &name)],
        )
        .to_string()
    } else {
        tf(
            "projectTree.actions.deleteProject.full",
            "“{name}” contains {content}. Everything in it will be deleted, with its variables and saved passwords. Open connections are closed. This cannot be undone.",
            &[("name", &name), ("content", &Counts::of(nodes).text())],
        )
        .to_string()
    };
    content.push_str(&taken_along(&ids, cx));
    confirm_then(
        t("projectTree.actions.deleteProject.label", "Delete project?"),
        content,
        requests.clone(),
        move |cx| {
            let backend = cx.backend();
            let (store, secrets, ssh, edits) = (
                backend.store.clone(),
                backend.secrets.clone(),
                backend.ssh.clone(),
                backend.edits.clone(),
            );
            let (id, ids, requests) = (project_id.clone(), ids.clone(), requests.clone());
            let inside = AppModel::global(cx).read(cx).scope.project_id() == Some(id.as_str());
            call(
                async move { edit::delete_project(&store, &secrets, &ssh, Some(&edits), &id).await },
                move |result, cx| match result {
                    Ok(()) => {
                        close_tabs(&ids, cx);
                        crate::http::history::forget(requests, cx);
                        if inside {
                            go_to(Scope::Home, cx);
                        }
                    }
                    Err(e) => notify_error(
                        t(
                            "projectTree.actions.deleteProject.failed",
                            "Project not deleted",
                        ),
                        &e,
                        cx,
                    ),
                },
                cx,
            );
        },
        window,
        cx,
    );
}

/// A collection with everything under it, or a host.
pub fn delete_node(node_id: String, window: &mut Window, cx: &mut App) {
    let model = AppModel::global(cx).read(cx);
    let Some(node) = model.node(&node_id) else {
        return;
    };
    let all: &[Node] = model.config.as_ref().map_or(&[], |c| &c.nodes);
    let name = node.name().to_owned();
    let mut ids: HashSet<String> = HashSet::from([node_id.clone()]);
    let mut requests = Vec::new();
    let (title, mut content, failed) = match node {
        Node::Collection(_) => {
            let inside = descendants(all, &node_id);
            ids.extend(inside.iter().map(|n| n.id().to_owned()));
            requests = request_ids(&inside);
            let counts = Counts::of(inside.iter().copied());
            let content = if inside.is_empty() {
                tf(
                    "projectTree.actions.deleteCollection.empty",
                    "“{name}” is empty.",
                    &[("name", &name)],
                )
            } else if counts.hosts == 0 {
                tf(
                    "projectTree.actions.deleteCollection.noHosts",
                    "“{name}” contains {content}. They will all be deleted. This cannot be undone.",
                    &[("name", &name), ("content", &counts.text())],
                )
            } else {
                tf(
                    "projectTree.actions.deleteCollection.full",
                    "“{name}” contains {content}. They will all be deleted, with their saved passwords. Open connections to these hosts are closed. This cannot be undone. To keep the hosts, move them out first.",
                    &[("name", &name), ("content", &counts.text())],
                )
            };
            (
                t("projectTree.actions.deleteCollection.label", "Delete collection?"),
                content.to_string(),
                t(
                    "projectTree.actions.deleteCollection.failed",
                    "Collection not deleted",
                ),
            )
        }
        Node::Host(_) => (
            t("projectTree.actions.deleteHost.label", "Delete host?"),
            tf(
                "projectTree.actions.deleteHost.content",
                "“{name}” and its saved passwords will be deleted. Open connections to it are closed.",
                &[("name", &name)],
            )
            .to_string(),
            t("projectTree.actions.deleteHost.failed", "Host not deleted"),
        ),
        // They have their own questions.
        Node::Request(_) | Node::Command(_) => return,
    };
    let is_host = matches!(node, Node::Host(_));
    content.push_str(&taken_along(&ids, cx));
    confirm_then(
        title,
        content,
        requests.clone(),
        move |cx| {
            let backend = cx.backend();
            let (store, secrets, ssh, edits) = (
                backend.store.clone(),
                backend.secrets.clone(),
                backend.ssh.clone(),
                backend.edits.clone(),
            );
            let (id, ids, failed) = (node_id.clone(), ids.clone(), failed.clone());
            let requests = requests.clone();
            call(
                async move {
                    if is_host {
                        edit::delete_host(&store, &secrets, &ssh, Some(&edits), &id).await
                    } else {
                        edit::delete_collection(&store, &secrets, &ssh, Some(&edits), &id)
                            .await
                            .map(|_| ())
                    }
                },
                move |result, cx| match result {
                    Ok(()) => {
                        close_tabs(&ids, cx);
                        crate::http::history::forget(requests, cx);
                    }
                    Err(e) => notify_error(failed, &e, cx),
                },
                cx,
            );
        },
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_leave_out_zero_parts_and_join_the_last_with_and() {
        let c = |collections, hosts, requests, commands| Counts {
            collections,
            hosts,
            requests,
            commands,
        };
        assert_eq!(c(0, 0, 0, 0).text(), "");
        assert_eq!(c(0, 1, 0, 0).text(), "1 host");
        assert_eq!(c(2, 1, 0, 0).text(), "2 collections and 1 host");
        assert_eq!(
            c(1, 12, 5, 0).text(),
            "1 collection, 12 hosts and 5 requests"
        );
        assert_eq!(c(0, 0, 0, 1).text(), "1 command");
        assert_eq!(
            c(1, 0, 2, 3).text(),
            "1 collection, 2 requests and 3 commands"
        );
    }

    #[gpui_kit::test]
    fn deleting_hosts_names_their_running_tunnels(cx: &mut gpui_kit::TestAppContext) {
        use carapace_core::tunnel::{State, Status};
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = crate::backend::Backend::for_tests(dir.path().to_path_buf());
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
            crate::shell::workspace::init(cx);
            let running = crate::tunnels::init_for_tests(cx);
            let listening = |tunnel: &str| Status {
                connection_id: "h1".into(),
                host_id: "h1".into(),
                tunnel_id: tunnel.into(),
                local_port: 5432,
                target: "db:5432".into(),
                state: State::Listening,
                open: 0,
                bytes_in: 0,
                bytes_out: 0,
                fault: None,
            };
            running.update(cx, |r, _| {
                r.set_statuses_for_tests(vec![listening("t1"), listening("t2")]);
            });
        });
        cx.read(|cx| {
            let ids = HashSet::from(["h1".to_owned(), "c1".to_owned()]);
            assert_eq!(taken_along(&ids, cx), " 2 running tunnels will stop.");
            assert_eq!(taken_along(&HashSet::from(["h2".to_owned()]), cx), "");
        });
    }

    #[gpui_kit::test]
    fn deleting_a_jump_host_names_the_hosts_that_stay(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = crate::backend::Backend::for_tests(dir.path().to_path_buf());
        let host = |name: &str, jump: Option<&str>| {
            let input = carapace_core::config::HostInput {
                name: name.into(),
                hostname: "h".into(),
                port: "22".into(),
                username: "u".into(),
                auth: carapace_core::config::model::AuthMethod::Agent,
                jump_host_id: jump.map(Into::into),
            };
            backend.store.create_host(None, None, &input).unwrap().id
        };
        let bastion = host("bastion", None);
        let gw = host("gw", Some(&bastion));
        host("db", Some(&gw));
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
        });
        for _ in 0..200 {
            cx.run_until_parked();
            if cx.read(|cx| AppModel::global(cx).read(cx).config.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        cx.read(|cx| {
            let line = |ids: &[&String]| jump_line(&ids.iter().map(|i| (*i).clone()).collect(), cx);
            assert!(line(&[&bastion]).ends_with("until you edit it: gw."));
            assert!(line(&[&bastion, &gw]).ends_with("until you edit it: db."));
        });
    }
}
