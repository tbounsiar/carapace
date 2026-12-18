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
use crate::model::AppModel;
use crate::ui::{DotStatus, EmptyState};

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
        let placeholder = match mode {
            Mode::ProjectHosts(_) => t("dashboard.toolbar.search", "Search hosts"),
            Mode::ProjectRequests(_) => t("dashboard.toolbar.searchRequests", "Search requests"),
            Mode::Home | Mode::Collection(_) => {
                t("dashboard.toolbar.searchAll", "Search hosts and requests")
            }
        };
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

fn show_label(show: Show) -> SharedString {
    match show {
        Show::All => t("dashboard.toolbar.all", "All"),
        Show::Hosts => t("sidebar.hosts", "Hosts"),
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
fn summary(nodes: &[&Node], hosts: bool, requests: bool, cx: &App) -> SharedString {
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
    SharedString::from(
        parts
            .iter()
            .map(|s| s.as_ref())
            .collect::<Vec<&str>>()
            .join(" · "),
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        if let Some(error) = &model.load_error {
            return EmptyState::new(t("home.loadFailed", "The configuration could not be read"))
                .icon(IconName::TriangleAlert)
                .description(error.message.clone())
                .size_full()
                .into_any_element();
        }
        let muted = cx.theme().muted_foreground;
        // The scope, the collection at the root (if any), and the page's title.
        let (project, root, title): (Option<String>, Option<Node>, SharedString) = match &self.mode
        {
            Mode::Home => (None, None, t("shell.home", "Home")),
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
        let summary = summary(&nodes, hosts, requests, cx);
        let actions = add_buttons(project.clone(), root_id.clone(), requests, hosts);
        let has_cards = nodes.iter().any(|n| !matches!(n, Node::Collection(_)));
        let collection = matches!(self.mode, Mode::Collection(_));
        // A collection keeps its header (path, title, actions) even when empty.
        if nodes.is_empty() && !collection {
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
                None => t("shell.home", "Home"),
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
        let body = if nodes.is_empty() {
            EmptyState::new(t("dashboard.collection.empty", "This collection is empty"))
                .icon(IconName::Folder)
                .description(t(
                    "dashboard.collection.emptyHint",
                    "Add a host, a request or a collection to it.",
                ))
                .into_any_element()
        } else if sections.is_empty() {
            let (text, icon) = if has_cards {
                (t("sidebar.noMatch", "Nothing matches"), IconName::Search)
            } else {
                (
                    t(
                        "dashboard.collection.onlyCollections",
                        "Only collections here",
                    ),
                    IconName::Folder,
                )
            };
            EmptyState::new(text).icon(icon).into_any_element()
        } else {
            v_flex().gap_6().children(sections).into_any_element()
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
                    .child(h_flex().gap_2().child(actions).children(menu))
                    .into_any_element()
            }
        };
        let has_content = !nodes.is_empty();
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
