//! What a scope or a collection holds, as cards: one group per collection, at any depth and
//! labelled with its path, holding the collection's own hosts, then its requests and its
//! commands.

use carapace_core::config::model::{AuthMethod, Request};
use carapace_core::config::{Host, Node, SavedCommand};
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
use crate::ui::{CommandCard, DotStatus, HostCard, RequestCard};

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
    Commands,
    /// Connected hosts only.
    Connected,
}

/// What the cards are filtered on: a kind, and a lowercase search matched against names,
/// host addresses, request URLs, and the text and description of commands.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub show: Show,
    pub query: String,
}

impl Filter {
    fn host(&self, host: &Host, cx: &App) -> bool {
        let shown = match self.show {
            Show::All | Show::Hosts => true,
            Show::Requests | Show::Commands => false,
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

    fn command(&self, command: &SavedCommand) -> bool {
        matches!(self.show, Show::All | Show::Commands)
            && crate::commands::matches(command, &self.query)
    }
}

/// The hosts, requests and commands directly under one collection (or the scope's top level).
struct Group {
    /// `None`: the scope's top level.
    collection_id: Option<String>,
    label: SharedString,
    hosts: Vec<Host>,
    requests: Vec<Request>,
    commands: Vec<SavedCommand>,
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
        let mut commands: Vec<SavedCommand> = children
            .iter()
            .filter_map(|n| n.as_command())
            .cloned()
            .collect();
        commands.sort_by_key(|c| c.name.to_lowercase());
        out.push(Group {
            collection_id: parent.map(str::to_owned),
            label: label.clone(),
            hosts: children
                .iter()
                .filter_map(|n| n.as_host())
                .cloned()
                .collect(),
            requests,
            commands,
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

/// Every host, request, command and collection under `root` (`None`: the whole scope).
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

/// How a host connects, for its card. The jump host comes before the tunnels: it matters more
/// when the line is cut.
fn details(
    auth: &AuthMethod,
    jump: Option<&str>,
    tunnels: Option<SharedString>,
) -> Vec<SharedString> {
    let mut details = vec![auth_label(auth)];
    details.extend(jump.map(|jump| tf("jumpHost.via", "via {jump}", &[("jump", jump)])));
    details.extend(tunnels);
    details
}

fn host_card(host: &Host, cx: &App) -> AnyElement {
    let status = connect::connection_status(&host.id, cx);
    let connected = status.dot == DotStatus::Connected;
    let node = Node::Host(host.clone());
    let jump = AppModel::global(cx).read(cx).jump_of(host);
    let details = details(
        &host.auth,
        jump.as_ref().and_then(|jump| jump.as_deref()),
        crate::tunnels::card_details(&host.id, cx),
    );
    let card = HostCard::new(
        SharedString::from(format!("card-{}", host.id)),
        host.name.clone(),
        address(host, cx),
    )
    .flex_1()
    .min_w(px(CARD_MIN_WIDTH))
    .max_w(px(CARD_MAX_WIDTH))
    .status(status.dot, status.word.clone())
    .details(details)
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
            .chain(
                group
                    .commands
                    .iter()
                    .filter(|c| filter.command(c))
                    .map(|c| {
                        CommandCard::new(c)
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

    use carapace_core::config::HostInput;
    use carapace_core::config::model::{AuthMethod, RequestDefinition};
    use carapace_core::ssh::{EndReason, connection_id};
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Context, IntoElement, ParentElement as _, Pixels, Render,
        Role, Styled as _, TestAppContext, Window, div, px,
    };

    use super::{CARD_MIN_WIDTH, Filter, Show, descendants, details, groups, sections};
    use crate::backend::Backend;
    use crate::connect::{ConnState, Connections};
    use crate::model::AppModel;

    /// The cards of Home, in a column as narrow as a card gets.
    struct Cards;

    impl Render for Cards {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let model = AppModel::global(cx);
            let filter = Filter::default();
            div().w(px(CARD_MIN_WIDTH)).children(sections(
                model.read(cx),
                None,
                None,
                "Home".into(),
                &filter,
                cx,
            ))
        }
    }

    /// The height of a host's card and what its status block says.
    fn card(id: &str, window: AnyWindowHandle, cx: &mut TestAppContext) -> (Pixels, String) {
        cx.update_window(window, |_, w, cx| {
            w.render_frame(cx);
            let id = format!("card-{id}");
            let height = w.find(id.clone()).bounds().size.height;
            let state = w.within(id).find("host-card-state");
            assert_eq!(state.role(), Some(Role::Label));
            (height, state.value().unwrap().to_owned())
        })
        .unwrap()
    }

    #[test]
    fn the_jump_host_comes_before_the_tunnels() {
        let line = |jump, tunnels: Option<&'static str>| {
            details(&AuthMethod::Agent, jump, tunnels.map(Into::into)).join(" · ")
        };
        assert_eq!(line(None, None), "SSH agent");
        assert_eq!(line(None, Some("2 tunnels")), "SSH agent · 2 tunnels");
        assert_eq!(
            line(Some("bastion"), Some("2 tunnels")),
            "SSH agent · via bastion · 2 tunnels"
        );
    }

    #[gpui_kit::test]
    fn a_host_card_keeps_its_height_in_every_state(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let create = |name: &str, jump: Option<&str>| {
            let input = HostInput {
                name: name.into(),
                hostname: "a-long-host-name.internal.example.test".into(),
                port: "22".into(),
                username: "deploy".into(),
                auth: AuthMethod::Password { password: None },
                jump_host_id: jump.map(str::to_owned),
            };
            backend.store.create_host(None, None, &input).unwrap().id
        };
        let jump = create("bastion-of-the-production-network", None);
        let host = create("db-1", Some(&jump));
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(backend);
            crate::model::init(cx);
            crate::connect::init(cx);
        });
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.read(|cx| AppModel::global(cx).read(cx).config.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let window: AnyWindowHandle = cx
            .add_window(|window, cx| {
                let view = cx.new(|_| Cards);
                Root::new(view, window, cx)
            })
            .into();
        cx.run_until_parked();

        let how = "Password, via bastion-of-the-production-network";
        let (idle, spoken) = card(&host, window, cx);
        assert_eq!(spoken, format!("Not connected. {how}"));
        let id = connection_id(&host, None);
        let connections = cx.read(|cx| Connections::global(cx).unwrap());
        for (state, word) in [
            (ConnState::Connecting, "Connecting"),
            (ConnState::AwaitingHostKey, "Verify host key"),
            (ConnState::Authenticating, "Authenticating"),
            (ConnState::Connected, "Connected"),
            (ConnState::Failed, "Connection failed"),
        ] {
            connections.update(cx, |c, cx| {
                c.update_registry(cx, |r| r.set_state(&id, state));
            });
            let (height, spoken) = card(&host, window, cx);
            assert_eq!(spoken, format!("{word}. {how}"));
            assert_eq!(height, idle, "{state:?}");
        }
        connections.update(cx, |c, cx| {
            c.update_registry(cx, |r| r.ended(&id, EndReason::Lost, None));
        });
        assert_eq!(
            card(&host, window, cx),
            (idle, format!("Connection lost. {how}"))
        );
        // A host without a jump host has a card of the same height.
        assert_eq!(card(&jump, window, cx).0, idle);
    }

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
