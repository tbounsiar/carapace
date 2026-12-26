//! What a scope or a collection holds, as cards: one group per collection, at any depth and
//! labelled with its path, holding the collection's own hosts and then its requests.

use carapace_core::config::model::{AuthMethod, Request};
use carapace_core::config::{Host, Node};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use super::workspace::{Route, Workspace};
use crate::connect;
use crate::i18n::{t, tf};
use crate::manage;
use crate::model::{Address, AppModel};
use crate::ui::{DotStatus, HostCard, RequestCard};

/// Cards share a row: each is at least this wide and grows to fill it, up to the max, so wide
/// windows show more of an address than a fixed width would.
pub const CARD_MIN_WIDTH: f32 = 280.;
pub const CARD_MAX_WIDTH: f32 = 420.;

/// Which cards show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Show {
    #[default]
    All,
    Hosts,
    Requests,
    /// Connected hosts only.
    Connected,
}

/// What the cards are filtered on: a kind, and a lowercase search matched against names,
/// host addresses and request URLs.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub show: Show,
    pub query: String,
}

impl Filter {
    fn host(&self, host: &Host, cx: &App) -> bool {
        let shown = match self.show {
            Show::All | Show::Hosts => true,
            Show::Requests => false,
            Show::Connected => connect::connection_status(&host.id, cx).dot == DotStatus::Connected,
        };
        shown
            && (self.query.is_empty()
                || host.name.to_lowercase().contains(&self.query)
                || host.hostname.to_lowercase().contains(&self.query))
    }

    fn request(&self, request: &Request) -> bool {
        matches!(self.show, Show::All | Show::Requests)
            && (self.query.is_empty()
                || request.name.to_lowercase().contains(&self.query)
                || request.definition.url.to_lowercase().contains(&self.query))
    }
}

/// The hosts and requests directly under one collection (or the scope's top level).
struct Group {
    /// `None`: the scope's top level.
    collection_id: Option<String>,
    label: SharedString,
    hosts: Vec<Host>,
    requests: Vec<Request>,
}

/// Groups in tree order from `root` (`None`: the scope's top level), labelled `root_label`;
/// a nested collection's label is its path below the root ("Lab / Edge").
fn groups(
    model: &AppModel,
    project: Option<&str>,
    root: Option<&str>,
    root_label: SharedString,
) -> Vec<Group> {
    fn walk(
        model: &AppModel,
        project: Option<&str>,
        parent: Option<&str>,
        label: SharedString,
        nested: bool,
        out: &mut Vec<Group>,
    ) {
        let children: Vec<&Node> = model.children(project, parent).collect();
        let mut requests: Vec<Request> = children
            .iter()
            .filter_map(|n| n.as_request())
            .cloned()
            .collect();
        requests.sort_by_key(|r| r.name.to_lowercase());
        out.push(Group {
            collection_id: parent.map(str::to_owned),
            label: label.clone(),
            hosts: children
                .iter()
                .filter_map(|n| n.as_host())
                .cloned()
                .collect(),
            requests,
        });
        for node in children {
            if let Node::Collection(c) = node {
                let child = if nested {
                    SharedString::from(format!("{label} / {}", c.name))
                } else {
                    SharedString::from(c.name.clone())
                };
                walk(model, project, Some(&c.id), child, true, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(model, project, root, root_label, root.is_some(), &mut out);
    out
}

/// Every host, request and collection under `root` (`None`: the whole scope).
pub fn descendants<'a>(
    model: &'a AppModel,
    project: Option<&str>,
    root: Option<&str>,
) -> Vec<&'a Node> {
    let under_root = |node: &Node| {
        let Some(root) = root else {
            return true;
        };
        let mut parent = node.parent_id().map(str::to_owned);
        while let Some(id) = parent {
            if id == root {
                return true;
            }
            parent = model
                .node(&id)
                .and_then(|n| n.parent_id().map(str::to_owned));
        }
        false
    };
    model
        .config
        .iter()
        .flat_map(|c| c.nodes.iter())
        .filter(|n| n.project_id() == project && under_root(n))
        .collect()
}

/// The resolved address when the variables allow it, else the fields as typed.
fn address(host: &Host, cx: &App) -> String {
    let (user, hostname, port) = match AppModel::global(cx).read(cx).address(host) {
        Address::Resolved {
            user,
            hostname,
            port,
        } => (user, hostname, port.to_string()),
        _ => (
            host.username.clone(),
            host.hostname.clone(),
            host.port.clone(),
        ),
    };
    let user = if user.is_empty() {
        String::new()
    } else {
        format!("{user}@")
    };
    let port = if port.is_empty() || port == "22" {
        String::new()
    } else {
        format!(":{port}")
    };
    format!("{user}{hostname}{port}")
}

fn auth_label(auth: &AuthMethod) -> SharedString {
    match auth {
        AuthMethod::Password { .. } => t("common.auth.password", "Password"),
        AuthMethod::Key { .. } => t("common.auth.key", "Private key file"),
        AuthMethod::Agent => t("common.auth.agent", "SSH agent"),
    }
}

fn host_card(host: &Host, cx: &App) -> AnyElement {
    let status = connect::connection_status(&host.id, cx);
    let connected = status.dot == DotStatus::Connected;
    let node = Node::Host(host.clone());
    let jump = AppModel::global(cx).read(cx).jump_of(host);
    let mut details = vec![auth_label(&host.auth)];
    details.extend(crate::tunnels::card_details(&host.id, cx));
    if let Some(Some(jump)) = &jump {
        details.push(tf("jumpHost.via", "via {jump}", &[("jump", jump)]));
    }
    let card = HostCard::new(
        SharedString::from(format!("card-{}", host.id)),
        host.name.clone(),
        address(host, cx),
    )
    .flex_1()
    .min_w(px(CARD_MIN_WIDTH))
    .max_w(px(CARD_MAX_WIDTH))
    .status(status.dot, status.word.clone())
    .details(details.join(" · "))
    .problem((jump == Some(None)).then(|| t("jumpHost.missingOnCard", "Jump host missing")))
    .menu(
        tf(
            "dashboard.card.actionsFor",
            "Actions for {name}",
            &[("name", &host.name)],
        ),
        {
            let id = host.id.clone();
            move |menu, window, cx| {
                let model = AppModel::global(cx);
                let actions = super::host_menu::HostMenu::of(model.read(cx), &id, cx);
                manage::node_menu(actions.build(menu).separator(), &node, window, cx)
            }
        },
    );
    let id = host.id.clone();
    if connected {
        let files = id.clone();
        card.child(
            Button::new(SharedString::from(format!("card-terminal-{id}")))
                .small()
                .icon(IconName::SquareTerminal)
                .label(t("dashboard.card.terminal", "Terminal"))
                .on_click(move |_, window, cx| {
                    if !crate::terminal::focus_existing(&id, window, cx) {
                        crate::terminal::open(id.clone(), window, cx);
                    }
                }),
        )
        .child(
            Button::new(SharedString::from(format!("card-files-{files}")))
                .small()
                .icon(IconName::FolderOpen)
                .label(t("dashboard.card.files", "Files"))
                .on_click(move |_, window, cx| crate::files::open(files.clone(), window, cx)),
        )
        .into_any_element()
    } else {
        card.child(
            Button::new(SharedString::from(format!("card-connect-{id}")))
                .small()
                .icon(IconName::Plug)
                .loading(status.busy)
                .label(t("dashboard.card.connect", "Connect"))
                .on_click(move |_, window, cx| {
                    let environment = AppModel::global(cx).read(cx).active_environment(&id);
                    connect::connect(id.clone(), environment, window, cx).detach();
                }),
        )
        .into_any_element()
    }
}

/// A group's heading: the folder and its path. A collection other than the page's own opens
/// its page.
fn heading(group: &Group, root: Option<&str>, index: usize, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let row = h_flex()
        .id(("contents-heading", index))
        .gap_2()
        .items_center()
        .text_sm()
        .font_semibold()
        .text_color(theme.muted_foreground)
        .child(Icon::new(IconName::Folder).small())
        .child(group.label.clone());
    match &group.collection_id {
        Some(id) if Some(id.as_str()) != root => {
            let id = id.clone();
            let hover = theme.foreground;
            row.cursor_pointer()
                .hover(move |s| s.text_color(hover))
                .tooltip(|window, cx| {
                    Tooltip::new(t("dashboard.openCollection", "Open the collection"))
                        .build(window, cx)
                })
                .on_click(move |_, _, cx| open_collection(id.clone(), cx))
                .into_any_element()
        }
        _ => row.into_any_element(),
    }
}

/// Shows a collection's page.
pub fn open_collection(collection_id: String, cx: &mut App) {
    Workspace::global(cx).update(cx, |w, cx| w.navigate(Route::Collection(collection_id), cx));
}

/// The groups under `root` with at least one card left by `filter`.
pub fn sections(
    model: &AppModel,
    project: Option<&str>,
    root: Option<&str>,
    root_label: SharedString,
    filter: &Filter,
    cx: &App,
) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for (index, group) in groups(model, project, root, root_label).iter().enumerate() {
        let cards: Vec<AnyElement> = group
            .hosts
            .iter()
            .filter(|h| filter.host(h, cx))
            .map(|h| host_card(h, cx))
            .chain(
                group
                    .requests
                    .iter()
                    .filter(|r| filter.request(r))
                    .map(|r| {
                        RequestCard::new(r)
                            .flex_1()
                            .min_w(px(CARD_MIN_WIDTH))
                            .max_w(px(CARD_MAX_WIDTH))
                            .into_any_element()
                    }),
            )
            .collect();
        if cards.is_empty() {
            continue;
        }
        out.push(
            v_flex()
                .id(("contents-group", index))
                .gap_3()
                .child(heading(group, root, index, cx))
                // Cards keep their own height instead of stretching to the row's tallest.
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .gap_3()
                        .children(cards),
                )
                .into_any_element(),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use carapace_core::config::model::RequestDefinition;
    use gpui_kit::TestAppContext;

    use super::{Filter, Show, descendants, groups};
    use crate::backend::Backend;
    use crate::model::AppModel;

    #[gpui_kit::test]
    fn a_collection_groups_its_hosts_and_requests_with_its_sub_collections(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let store = &backend.store;
        let billing = store.create_collection(None, None, "Billing").unwrap();
        let edge = store
            .create_collection(None, Some(&billing.id), "Edge")
            .unwrap();
        let url = |u: &str| RequestDefinition {
            via_host_id: None,
            url: u.into(),
            ..RequestDefinition::default()
        };
        store
            .create_request(
                None,
                Some(&billing.id),
                "list",
                Some(&url("https://api.test/inv")),
            )
            .unwrap();
        store
            .create_request(None, Some(&billing.id), "Health", None)
            .unwrap();
        store
            .create_request(None, Some(&edge.id), "Ping", None)
            .unwrap();
        store.create_request(None, None, "Token", None).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
        });
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.read(|cx| AppModel::global(cx).read(cx).config.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        cx.read(|cx| {
            let model = AppModel::global(cx).read(cx);
            let names = |nodes: Vec<&carapace_core::config::Node>| {
                let mut names: Vec<String> = nodes.iter().map(|n| n.name().to_owned()).collect();
                names.sort();
                names
            };
            assert_eq!(
                names(descendants(model, None, Some(&billing.id))),
                ["Edge", "Health", "Ping", "list"]
            );
            assert_eq!(descendants(model, None, None).len(), 6);

            let groups = groups(model, None, Some(&billing.id), "Billing".into());
            let shape: Vec<(String, Vec<String>)> = groups
                .iter()
                .map(|g| {
                    (
                        g.label.to_string(),
                        g.requests.iter().map(|r| r.name.clone()).collect(),
                    )
                })
                .collect();
            assert_eq!(
                shape,
                [
                    (
                        "Billing".to_owned(),
                        vec!["Health".to_owned(), "list".to_owned()]
                    ),
                    ("Billing / Edge".to_owned(), vec!["Ping".to_owned()]),
                ]
            );

            let list = &groups[0].requests[1];
            let by_url = Filter {
                show: Show::All,
                query: "api.test".into(),
            };
            assert!(by_url.request(list), "a request matches on its URL");
            let hosts_only = Filter {
                show: Show::Hosts,
                query: String::new(),
            };
            assert!(!hosts_only.request(list));
        });
    }
}
