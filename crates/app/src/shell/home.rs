//! Dashboards: Home, a project's Hosts and Requests tabs, and a collection's page. Each shows
//! what it holds as cards grouped by collection (see [`super::contents`]), with a search and a
//! kind filter, and the actions to add more.

use carapace_core::config::Node;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::contents::{self, Filter, Show};
use crate::connect::{self, Connections};
use crate::i18n::{t, tf};
use crate::manage;
use crate::model::{AppModel, Scope};
use crate::ui::{DotStatus, EmptyState, StatusDot};

/// What a dashboard shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Home: hosts and requests.
    Home,
    /// A project's Hosts tab.
    ProjectHosts(String),
    /// A project's Requests tab.
    ProjectRequests(String),
    /// A collection's page, with everything under it.
    Collection(String),
}

impl Mode {
    /// The kinds the filter offers, in order.
    fn choices(&self) -> &'static [Show] {
        match self {
            Self::Home | Self::Collection(_) => {
                &[Show::All, Show::Hosts, Show::Requests, Show::Connected]
            }
            Self::ProjectHosts(_) => &[Show::Hosts, Show::Connected],
            Self::ProjectRequests(_) => &[],
        }
    }
}

pub struct HomePage {
    mode: Mode,
    model: Entity<AppModel>,
    search: Entity<InputState>,
    query: String,
    show: Show,
}

impl HomePage {
    pub fn new(mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = AppModel::global(cx);
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        if let Some(connections) = Connections::global(cx) {
            cx.observe(&connections, |_, _, cx| cx.notify()).detach();
        }
        if let Some(running) = crate::tunnels::Running::global(cx) {
            cx.observe(&running, |_, _, cx| cx.notify()).detach();
        }
        let placeholder = search_placeholder(&mode);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        cx.subscribe(&search, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.query = input.read(cx).value().trim().to_lowercase();
                cx.notify();
            }
        })
        .detach();
        let show = match mode {
            Mode::ProjectHosts(_) => Show::Hosts,
            Mode::ProjectRequests(_) => Show::Requests,
            Mode::Home | Mode::Collection(_) => Show::All,
        };
        Self {
            mode,
            model,
            search,
            query: String::new(),
            show,
        }
    }

    pub fn mode(&self) -> &Mode {
        &self.mode
    }
}

fn search_placeholder(mode: &Mode) -> SharedString {
    match mode {
        Mode::ProjectHosts(_) => t("dashboard.toolbar.search", "Search hosts"),
        Mode::ProjectRequests(_) => t("dashboard.toolbar.searchRequests", "Search requests"),
        Mode::Home | Mode::Collection(_) => {
            t("dashboard.toolbar.searchAll", "Search hosts and requests")
        }
    }
}

fn show_label(show: Show) -> SharedString {
    match show {
        Show::All => t("dashboard.toolbar.all", "All"),
        Show::Hosts => t("projectHome.hosts", "Hosts"),
        Show::Requests => t("sidebar.requests", "Requests"),
        Show::Connected => t("dashboard.toolbar.connected", "Connected"),
    }
}

/// The add buttons of a place: `parent` is a collection, `None` the scope's top level.
fn add_buttons(
    project: Option<String>,
    parent: Option<String>,
    request: bool,
    host: bool,
) -> impl IntoElement {
    let (p1, p2, p3, p4) = (project.clone(), project.clone(), project.clone(), project);
    let (c1, c2, c3, c4) = (parent.clone(), parent.clone(), parent.clone(), parent);
    h_flex()
        .gap_2()
        .when(host, |row| {
            row.child(
                Button::new("home-new-host")
                    .primary()
                    .small()
                    .icon(IconName::Plus)
                    .label(t("projectTree.actions.newHost", "New host"))
                    .on_click(move |_, window, cx| {
                        manage::new_host(p1.clone(), c1.clone(), window, cx)
                    }),
            )
        })
        .when(request, |row| {
            row.child(
                Button::new("home-new-request")
                    .small()
                    .when(!host, |b| b.primary())
                    .icon(IconName::Globe)
                    .label(t("requests.new", "New request"))
                    .on_click(move |_, window, cx| {
                        crate::http::new_request(p2.clone(), c2.clone(), window, cx)
                    }),
            )
        })
        .when(request, |row| {
            row.child(
                Button::new("home-import")
                    .small()
                    .icon(IconName::FilePlus)
                    .label(t("httpImport.menu.import", "Import"))
                    .dropdown_menu(move |menu, _, _| {
                        menu.item(crate::http::import_curl_item(p4.clone(), c4.clone()))
                            .item(crate::http::import_postman_item(p4.clone(), c4.clone()))
                    }),
            )
        })
        .child(
            Button::new("home-new-collection")
                .small()
                .icon(IconName::FolderPlus)
                .label(t("projectTree.actions.newCollection", "New collection"))
                .on_click(move |_, window, cx| {
                    manage::new_collection(p3.clone(), c3.clone(), window, cx)
                }),
        )
}

/// "4 hosts · 1 connected · 3 requests · 2 collections"; a kind the page does not show, or with
/// none, is left out.
fn summary(
    nodes: &[&Node],
    hosts: bool,
    requests: bool,
    projects: usize,
    cx: &App,
) -> SharedString {
    let count = |f: fn(&Node) -> bool| nodes.iter().filter(|n| f(n)).count();
    let host_count = count(|n| matches!(n, Node::Host(_)));
    let request_count = count(|n| matches!(n, Node::Request(_)));
    let collection_count = count(|n| matches!(n, Node::Collection(_)));
    let connected = nodes
        .iter()
        .filter(|n| {
            matches!(n, Node::Host(h) if connect::connection_status(&h.id, cx).dot == DotStatus::Connected)
        })
        .count();
    let mut parts = Vec::new();
    if hosts {
        parts.push(tf(
            "dashboard.stats.hosts",
            "{count, plural, one {# host} other {# hosts}}",
            &[("count", &host_count.to_string())],
        ));
        parts.push(tf(
            "dashboard.stats.connected",
            "{count} connected",
            &[("count", &connected.to_string())],
        ));
    }
    if requests && (request_count > 0 || !hosts) {
        parts.push(tf(
            "projectTree.counts.requests",
            "{count, plural, one {# request} other {# requests}}",
            &[("count", &request_count.to_string())],
        ));
    }
    if collection_count > 0 {
        parts.push(tf(
            "dashboard.stats.collections",
            "{count, plural, one {# collection} other {# collections}}",
            &[("count", &collection_count.to_string())],
        ));
    }
    if projects > 0 {
        parts.push(tf(
            "dashboard.stats.projects",
            "{count, plural, one {# project} other {# projects}}",
            &[("count", &projects.to_string())],
        ));
    }
    SharedString::from(
        parts
            .iter()
            .map(|s| s.as_ref())
            .collect::<Vec<&str>>()
            .join(" · "),
    )
}

/// A project as Home shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectEntry {
    id: String,
    name: String,
    hosts: usize,
    connected: usize,
}

impl ProjectEntry {
    /// "20 hosts · 2 connected", the connected part left out at 0.
    fn stats(&self) -> SharedString {
        let hosts = tf(
            "dashboard.stats.hosts",
            "{count, plural, one {# host} other {# hosts}}",
            &[("count", &self.hosts.to_string())],
        );
        if self.connected == 0 {
            return hosts;
        }
        let connected = tf(
            "dashboard.stats.connected",
            "{count} connected",
            &[("count", &self.connected.to_string())],
        );
        format!("{hosts} · {connected}").into()
    }

    /// Whether the card shows under `filter`: its name matches, and with Connected, it has an
    /// open connection. The Hosts and Requests views have no projects.
    fn shown(&self, filter: &Filter) -> bool {
        let kind = match filter.show {
            Show::All => true,
            Show::Connected => self.connected > 0,
            Show::Hosts | Show::Requests => false,
        };
        kind && (filter.query.is_empty() || self.name.to_lowercase().contains(&filter.query))
    }
}

/// What a dashboard says when the filter leaves nothing to show: "Nothing matches" when it
/// hides cards or projects the current kind could show, otherwise why the list is empty.
fn no_result(
    filter: &Filter,
    (has_hosts, has_requests): (bool, bool),
    projects: &[ProjectEntry],
    has_collections: bool,
) -> (SharedString, IconName) {
    let has_cards = match filter.show {
        Show::All => has_hosts || has_requests,
        Show::Hosts | Show::Connected => has_hosts,
        Show::Requests => has_requests,
    };
    let any_kind = Filter {
        show: filter.show,
        query: String::new(),
    };
    if has_cards || projects.iter().any(|p| p.shown(&any_kind)) {
        return (t("sidebar.noMatch", "Nothing matches"), IconName::Search);
    }
    if has_collections {
        return (
            t(
                "dashboard.collection.onlyCollections",
                "Only collections here",
            ),
            IconName::Folder,
        );
    }
    match filter.show {
        Show::Hosts => (
            t("dashboard.stats.noHosts", "No hosts yet"),
            IconName::Server,
        ),
        Show::Requests => (
            t("requests.dashboard.noRequests", "No requests yet"),
            IconName::Globe,
        ),
        Show::All | Show::Connected => (t("sidebar.noMatch", "Nothing matches"), IconName::Search),
    }
}

/// Every project with its host counts, in the model's order.
fn project_entries(model: &AppModel, cx: &App) -> Vec<ProjectEntry> {
    model
        .projects()
        .iter()
        .map(|p| {
            let hosts: Vec<&Node> = contents::descendants(model, Some(&p.id), None)
                .into_iter()
                .filter(|n| matches!(n, Node::Host(_)))
                .collect();
            let connected = hosts
                .iter()
                .filter(|n| connect::connection_status(n.id(), cx).dot == DotStatus::Connected)
                .count();
            ProjectEntry {
                id: p.id.clone(),
                name: p.name.clone(),
                hosts: hosts.len(),
                connected,
            }
        })
        .collect()
}

/// A project card: a button that opens the project.
fn project_card(project: &ProjectEntry, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let stats = project.stats();
    let id = project.id.clone();
    Button::new(SharedString::from(format!("project-card-{}", project.id)))
        .outline()
        .h_auto()
        .px_4()
        .py_3()
        .flex_1()
        .min_w(px(contents::CARD_MIN_WIDTH))
        .max_w(px(contents::CARD_MAX_WIDTH))
        .accessibility_label(format!("{}, {stats}", project.name))
        .tooltip(tf(
            "sidebar.openProject",
            "Open {name}",
            &[("name", &project.name)],
        ))
        .child(
            h_flex()
                .w_full()
                .gap_3()
                .items_center()
                .child(Icon::new(IconName::FolderKanban))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .items_start()
                        .gap_0p5()
                        .child(
                            div()
                                .w_full()
                                .font_semibold()
                                .truncate()
                                .child(project.name.clone()),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_sm()
                                .text_color(muted)
                                .truncate()
                                .child(stats),
                        ),
                )
                .when(project.connected > 0, |row| {
                    row.child(StatusDot::new(DotStatus::Connected))
                })
                .child(Icon::new(IconName::ChevronRight).small().text_color(muted)),
        )
        .on_click(move |_, _, cx| super::scope_picker::go_to(Scope::Project(id.clone()), cx))
        .into_any_element()
}

/// Home's Projects section: the cards left by `filter`, then New project. `None` when the
/// filter leaves no project.
fn projects_section(projects: &[ProjectEntry], filter: &Filter, cx: &App) -> Option<AnyElement> {
    let shown: Vec<&ProjectEntry> = projects.iter().filter(|p| p.shown(filter)).collect();
    if shown.is_empty() {
        return None;
    }
    let muted = cx.theme().muted_foreground;
    Some(
        v_flex()
            .id("home-projects")
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .font_semibold()
                    .text_color(muted)
                    .child(Icon::new(IconName::FolderKanban).small())
                    .child(t("sidebar.projects", "Projects")),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_3()
                    .children(shown.into_iter().map(|p| project_card(p, cx)))
                    .child(
                        Button::new("home-new-project")
                            .ghost()
                            .icon(IconName::Plus)
                            .label(t("projectTree.actions.newProject", "New project"))
                            .on_click(|_, window, cx| manage::new_project(window, cx)),
                    ),
            )
            .into_any_element(),
    )
}

impl HomePage {
    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let choices = self.mode.choices();
        let show = self.show;
        h_flex()
            .gap_3()
            .items_center()
            .child(
                div().w(px(280.)).child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).small()),
                ),
            )
            .when(!choices.is_empty(), |row| {
                let mut group = ButtonGroup::new("home-show").small().outline();
                for (ix, choice) in choices.iter().enumerate() {
                    // The project's Hosts tab offers All (its hosts) and Connected.
                    let label = if matches!(self.mode, Mode::ProjectHosts(_)) && ix == 0 {
                        show_label(Show::All)
                    } else {
                        show_label(*choice)
                    };
                    group = group.child(
                        Button::new(("home-show", ix))
                            .label(label)
                            .selected(show == *choice),
                    );
                }
                row.child(group.on_click(move |selected, _, cx| {
                    let Some(choice) = selected.first().and_then(|ix| choices.get(*ix)) else {
                        return;
                    };
                    let _ = this.update(cx, |page, cx| {
                        page.show = *choice;
                        cx.notify();
                    });
                }))
            })
    }
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::i18n::sync_placeholder(&self.search, search_placeholder(&self.mode), window, cx);
        let model = self.model.read(cx);
        if let Some(error) = &model.load_error {
            return EmptyState::new(t(
                "dashboard.loadFailed",
                "The configuration could not be read",
            ))
            .icon(IconName::TriangleAlert)
            .description(crate::i18n::error_text(error))
            .size_full()
            .into_any_element();
        }
        let muted = cx.theme().muted_foreground;
        // The scope, the collection at the root (if any), and the page's title.
        let (project, root, title): (Option<String>, Option<Node>, SharedString) = match &self.mode
        {
            Mode::Home => (None, None, t("common.home", "Home")),
            Mode::ProjectHosts(id) | Mode::ProjectRequests(id) => {
                let name = model
                    .project(id)
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                (Some(id.clone()), None, name.into())
            }
            Mode::Collection(id) => match model.node(id) {
                Some(node @ Node::Collection(c)) => (
                    c.project_id.clone(),
                    Some(node.clone()),
                    c.name.clone().into(),
                ),
                _ => {
                    return EmptyState::new(t(
                        "dashboard.collection.notFound",
                        "Collection not found",
                    ))
                    .icon(IconName::TriangleAlert)
                    .description(t("projectHome.notFound.text", "It may have been deleted."))
                    .size_full()
                    .into_any_element();
                }
            },
        };
        let root_id = root.as_ref().map(|n| n.id().to_owned());
        let (hosts, requests) = match self.mode {
            Mode::ProjectHosts(_) => (true, false),
            Mode::ProjectRequests(_) => (false, true),
            Mode::Home | Mode::Collection(_) => (true, true),
        };
        let nodes: Vec<&Node> =
            contents::descendants(model, project.as_deref(), root_id.as_deref())
                .into_iter()
                .filter(|n| match n {
                    Node::Host(_) => hosts,
                    Node::Request(_) => requests,
                    Node::Collection(_) => true,
                })
                .collect();
        let projects = if self.mode == Mode::Home {
            project_entries(model, cx)
        } else {
            Vec::new()
        };
        let summary = summary(&nodes, hosts, requests, projects.len(), cx);
        let actions = add_buttons(project.clone(), root_id.clone(), requests, hosts);
        let collection = matches!(self.mode, Mode::Collection(_));
        // A collection keeps its header (path, title, actions) even when empty.
        if nodes.is_empty() && projects.is_empty() && !collection {
            let (empty, hint, icon) = match self.mode {
                Mode::Home => (
                    t("welcome.empty.title", "Nothing here yet"),
                    t(
                        "dashboard.emptyHint",
                        "Add a host to connect to it over SSH, or a request to call an HTTP API.",
                    ),
                    IconName::Server,
                ),
                Mode::ProjectHosts(_) => (
                    t("dashboard.stats.noHosts", "No hosts yet"),
                    t(
                        "dashboard.emptyHostsHint",
                        "Add a host to connect to it over SSH.",
                    ),
                    IconName::Server,
                ),
                Mode::ProjectRequests(_) => (
                    t("requests.dashboard.noRequests", "No requests yet"),
                    t(
                        "requests.dashboard.noRequestsText",
                        "Add HTTP requests next to your hosts. They use the same variables and environments.",
                    ),
                    IconName::Globe,
                ),
                Mode::Collection(_) => unreachable!("a collection keeps its page"),
            };
            return EmptyState::new(empty)
                .icon(icon)
                .description(hint)
                .size_full()
                .child(actions)
                .into_any_element();
        }
        let root_label = match &root {
            Some(_) => title.clone(),
            None => match &project {
                Some(_) => title.clone(),
                None => t("common.home", "Home"),
            },
        };
        let filter = Filter {
            show: self.show,
            query: self.query.clone(),
        };
        let sections = contents::sections(
            model,
            project.as_deref(),
            root_id.as_deref(),
            root_label,
            &filter,
            cx,
        );
        let projects_section = projects_section(&projects, &filter, cx);
        let body = if nodes.is_empty() && collection {
            EmptyState::new(t("dashboard.collection.empty", "This collection is empty"))
                .icon(IconName::Folder)
                .description(t(
                    "dashboard.collection.emptyHint",
                    "Add a host, a request or a collection to it.",
                ))
                .into_any_element()
        } else if sections.is_empty() && projects_section.is_none() {
            let has_collections = nodes.iter().any(|n| matches!(n, Node::Collection(_)));
            let cards = (
                nodes.iter().any(|n| matches!(n, Node::Host(_))),
                nodes.iter().any(|n| matches!(n, Node::Request(_))),
            );
            let (text, icon) = no_result(&filter, cards, &projects, has_collections);
            EmptyState::new(text).icon(icon).into_any_element()
        } else {
            v_flex()
                .gap_6()
                .children(projects_section)
                .children(sections)
                .into_any_element()
        };
        let header: AnyElement = match (&self.mode, &root) {
            // The project page shows the name and the add actions above its tabs.
            (Mode::ProjectHosts(_) | Mode::ProjectRequests(_), _) => div()
                .text_sm()
                .text_color(muted)
                .child(summary)
                .into_any_element(),
            (_, root) => {
                let place = root.as_ref().map(|node| {
                    crate::manage::location::path(model, node.project_id(), node.parent_id())
                });
                let menu = root.clone().map(|node| {
                    Button::new("collection-actions")
                        .ghost()
                        .small()
                        .icon(IconName::Ellipsis)
                        .tooltip(t("dashboard.collection.actions", "Collection actions"))
                        .dropdown_menu(move |menu, _, _| manage::node_context_menu(menu, &node))
                });
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_4()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .when_some(place, |col, place| {
                                col.child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(Icon::new(IconName::Folder).xsmall())
                                        .child(place),
                                )
                            })
                            .child(div().text_xl().font_semibold().child(title))
                            .child(div().text_sm().text_color(muted).child(summary)),
                    )
                    .child(h_flex().flex_none().gap_2().child(actions).children(menu))
                    .into_any_element()
            }
        };
        let has_content = !nodes.is_empty() || !projects.is_empty();
        let toolbar = self.toolbar(cx);
        div()
            .id("home-page")
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_6()
                    .gap_5()
                    .child(header)
                    .when(has_content, |page| page.child(toolbar))
                    .child(body),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use carapace_core::config::HostInput;
    use carapace_core::config::model::AuthMethod;
    use gpui_kit::base::Root;
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, TestAppContext};

    use super::super::contents::{Filter, Show};
    use super::{HomePage, Mode, ProjectEntry, no_result};
    use crate::backend::Backend;
    use crate::model::{AppModel, Scope};
    use crate::shell::workspace::{Route, Workspace};

    fn act(
        handle: AnyWindowHandle,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App),
    ) {
        cx.update_window(handle, |_, window, cx| f(window, cx))
            .unwrap();
        cx.run_until_parked();
    }

    #[test]
    fn projects_alone_do_not_make_the_hosts_or_requests_filter_a_no_match() {
        let projects = [ProjectEntry {
            id: "p".into(),
            name: "Payments".into(),
            hosts: 0,
            connected: 0,
        }];
        let filter = |show, query: &str| Filter {
            show,
            query: query.into(),
        };
        let text = |show, query, cards, collections| {
            no_result(&filter(show, query), cards, &projects, collections)
                .0
                .to_string()
        };
        let none = (false, false);
        let hosts = (true, false);
        let requests = (false, true);
        assert_eq!(text(Show::Hosts, "", none, false), "No hosts yet");
        assert_eq!(text(Show::Requests, "", none, false), "No requests yet");
        assert_eq!(text(Show::Hosts, "", requests, false), "No hosts yet");
        assert_eq!(text(Show::Requests, "", hosts, false), "No requests yet");
        assert_eq!(text(Show::Hosts, "", none, true), "Only collections here");
        assert_eq!(text(Show::All, "zzz", none, false), "Nothing matches");
        assert_eq!(text(Show::Hosts, "zzz", hosts, false), "Nothing matches");
        assert_eq!(
            text(Show::Requests, "zzz", requests, false),
            "Nothing matches"
        );
    }

    #[test]
    fn a_project_card_shows_under_all_and_connected_only() {
        let project = |connected| ProjectEntry {
            id: "p".into(),
            name: "Payments".into(),
            hosts: 3,
            connected,
        };
        let filter = |show, query: &str| Filter {
            show,
            query: query.into(),
        };
        assert_eq!(project(0).stats(), "3 hosts");
        assert_eq!(project(2).stats(), "3 hosts · 2 connected");
        assert!(project(0).shown(&filter(Show::All, "")));
        assert!(project(0).shown(&filter(Show::All, "pay")));
        assert!(!project(0).shown(&filter(Show::All, "billing")));
        assert!(!project(0).shown(&filter(Show::Connected, "")));
        assert!(project(1).shown(&filter(Show::Connected, "")));
        assert!(!project(1).shown(&filter(Show::Hosts, "")));
        assert!(!project(1).shown(&filter(Show::Requests, "")));
    }

    /// Home lists the projects as cards that open them, and a host card's menu has the host's
    /// actions (terminal, files, connect) above edit, move and delete, as the sidebar row has.
    #[gpui_kit::test]
    fn home_shows_projects_and_the_host_actions_on_its_cards(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let project = backend.store.create_project("Payments").unwrap();
        let host = backend
            .store
            .create_host(
                None,
                None,
                &HostInput {
                    name: "bastion".into(),
                    hostname: "bastion.example.test".into(),
                    port: "22".into(),
                    username: "admin".into(),
                    auth: AuthMethod::Agent,
                    jump_host_id: None,
                },
            )
            .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(backend);
            crate::model::init(cx);
            crate::shell::workspace::init(cx);
        });
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.read(|cx| AppModel::global(cx).read(cx).config.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let handle: AnyWindowHandle = cx
            .add_window(|window, cx| {
                let page = cx.new(|cx| HomePage::new(Mode::Home, window, cx));
                Root::new(page, window, cx)
            })
            .into();
        cx.run_until_parked();

        let menu = ElementId::NamedChild(
            std::sync::Arc::new(ElementId::Name(format!("card-{}", host.id).into())),
            "menu".into(),
        );
        act(handle, cx, |w, cx| w.click(menu, cx));
        act(handle, cx, |w, _| {
            for label in ["New terminal", "Browse files", "Edit host", "Delete"] {
                assert!(w.try_find_by_label(label).is_some(), "{label}");
            }
            // The card's own Connect button, and the menu's.
            assert_eq!(w.find_all_by_label("Connect").len(), 2);
        });
        act(handle, cx, |w, cx| w.press("escape", cx));

        act(handle, cx, |w, cx| {
            w.find("home-new-project");
            w.click(format!("project-card-{}", project.id), cx);
        });
        let (scope, route) = cx.read(|cx| {
            (
                AppModel::global(cx).read(cx).scope.clone(),
                Workspace::global(cx).read(cx).route.clone(),
            )
        });
        assert_eq!(scope, Scope::Project(project.id.clone()));
        assert_eq!(route, Route::Project(project.id));
    }
}
