//! Sidebar: the filter, the tree of the current scope (collections holding hosts and requests)
//! with a switch to show only hosts or only requests, and the links to global pages.

use carapace_core::config::{Node, SidebarFilter};
use gpui_kit::assets::IconName;
use gpui_kit::component::Selectable as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonGroup};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::sidebar::{
    Sidebar as KitSidebar, SidebarGroup, SidebarHeader, SidebarItem, SidebarMenu, SidebarMenuItem,
};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Collapsible, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, Window, div, px,
};

/// Room for the App block: its padding, heading and three links.
const APP_LINKS_HEIGHT: f32 = 164.;

use super::workspace::{Route, Workspace};
use crate::backend::BackendExt as _;
use crate::connect::{self, Connections};
use crate::i18n::{t, tf};
use crate::manage;
use crate::model::AppModel;
use crate::ui::StatusDot;

fn saved_filter(cx: &App) -> Option<SidebarFilter> {
    crate::settings::try_get(cx).and_then(|s| s.sidebar_filter)
}

pub struct Sidebar {
    model: Entity<AppModel>,
    workspace: Entity<Workspace>,
    filter: Entity<InputState>,
    query: String,
    selected: Option<String>,
    /// `None`: hosts and requests.
    show: Option<SidebarFilter>,
}

impl Sidebar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = AppModel::global(cx);
        let workspace = Workspace::global(cx);
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        if let Some(edited) = crate::external::EditedFiles::global(cx) {
            cx.observe(&edited, |_, _, cx| cx.notify()).detach();
        }
        if let Some(connections) = Connections::global(cx) {
            cx.observe(&connections, |_, _, cx| cx.notify()).detach();
        }
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("sidebar.filter", "Filter")));
        cx.subscribe(&filter, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.query = input.read(cx).value().trim().to_lowercase();
                cx.notify();
            }
        })
        .detach();
        Self {
            model,
            workspace,
            filter,
            query: String::new(),
            selected: None,
            show: saved_filter(cx),
        }
    }

    /// Shows only hosts or only requests (`None`: both) and saves the choice, so the sidebar
    /// opens the same way next time.
    fn set_show(&mut self, show: Option<SidebarFilter>, cx: &mut Context<Self>) {
        if self.show == show {
            return;
        }
        self.show = show;
        cx.notify();
        let store = cx.backend().store.clone();
        let save = cx
            .backend()
            .blocking(move || store.set_sidebar_filter(show));
        cx.spawn(async move |_, cx| {
            if let Some(Ok(settings)) = save.await {
                cx.update(|cx| crate::settings::remember(settings, cx));
            }
        })
        .detach();
    }

    pub fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Whether `node` or something under it matches the filter.
    fn matches(&self, model: &AppModel, node: &Node) -> bool {
        if self.query.is_empty() || node.name().to_lowercase().contains(&self.query) {
            return true;
        }
        if let Node::Request(r) = node {
            return r.definition.url.to_lowercase().contains(&self.query);
        }
        matches!(node, Node::Collection(_))
            && model
                .children(node.project_id(), Some(node.id()))
                .any(|child| self.matches(model, child))
    }

    /// Whether `node` shows under `show`: a collection does when something shown is under it,
    /// and an empty one always does, so things can be created in it or dropped on it.
    fn holds(model: &AppModel, node: &Node, show: Option<SidebarFilter>) -> bool {
        match (node, show) {
            (_, None) => true,
            (Node::Host(_), Some(f)) => f == SidebarFilter::Hosts,
            (Node::Request(_), Some(f)) => f == SidebarFilter::Requests,
            (Node::Collection(_), Some(_)) => {
                let mut children = model
                    .children(node.project_id(), Some(node.id()))
                    .peekable();
                children.peek().is_none() || children.any(|child| Self::holds(model, child, show))
            }
        }
    }

    fn items(
        &self,
        model: &AppModel,
        parent: Option<&str>,
        this: &WeakEntity<Self>,
        cx: &App,
    ) -> Vec<SidebarMenuItem> {
        let project = model.scope.project_id();
        let workspace = self.workspace.read(cx);
        let route = &workspace.route;
        let open_tab = workspace
            .active
            .and_then(|i| workspace.tabs.get(i))
            .map(|t| t.key.clone());
        model
            .children(project, parent)
            .filter(|node| Self::holds(model, node, self.show) && self.matches(model, node))
            .map(|node| {
                let id = node.id().to_owned();
                let label = SharedString::from(node.name().to_owned());
                let edit = node.clone();
                // A leaf takes drops for its own collection; a collection, for itself.
                let into = match node {
                    Node::Collection(_) => Some(id.clone()),
                    _ => parent.map(str::to_owned),
                };
                let drag = (id.clone(), label.clone(), into);
                match node {
                    Node::Collection(_) => SidebarMenuItem::new(label)
                        .id(SharedString::from(format!("node-{id}")))
                        .suffix(move |_, _| drop_layer(drag.clone()))
                        .icon(IconName::Folder)
                        .default_open(true)
                        .active(*route == Route::Collection(id.clone()))
                        .on_click({
                            let open = id.clone();
                            move |_, _, cx| super::contents::open_collection(open.clone(), cx)
                        })
                        .context_menu(move |popup, _, _| manage::node_context_menu(popup, &edit))
                        .children(self.items(model, Some(&id), this, cx)),
                    Node::Host(_) => {
                        let menu = HostMenu::of(model, &id, cx);
                        let status = connect::connection_status(&id, cx);
                        let dot_id = SharedString::from(format!("status-{id}"));
                        let word = status.word.clone();
                        SidebarMenuItem::new(label.clone())
                            .id(SharedString::from(format!("node-{id}")))
                            .accessibility_label(format!("{label}, {}", status.word))
                            .icon(IconName::Server)
                            .suffix(move |_, _| {
                                let word = word.clone();
                                drop_layer(drag.clone()).child(
                                    div()
                                        .id(dot_id.clone())
                                        .p_1()
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(word.clone()).build(window, cx)
                                        })
                                        .child(StatusDot::new(status.dot)),
                                )
                            })
                            .active(self.selected.as_deref() == Some(id.as_str()))
                            .on_click({
                                let select = select(this, id.clone());
                                move |event, window, cx| {
                                    select(event, window, cx);
                                    crate::terminal::focus_existing(&id, window, cx);
                                }
                            })
                            .context_menu(move |popup, _, _| {
                                let popup = menu.build(popup).separator();
                                manage::node_context_menu(popup, &edit)
                            })
                    }
                    Node::Request(_) => {
                        let select = select(this, id.clone());
                        let open = id.clone();
                        SidebarMenuItem::new(label)
                            .id(SharedString::from(format!("node-{id}")))
                            .suffix(move |_, _| drop_layer(drag.clone()))
                            .icon(IconName::Globe)
                            .active(open_tab.as_ref() == Some(&crate::http::tab_key(&id)))
                            .on_click(move |event, window, cx| {
                                select(event, window, cx);
                                crate::http::open(open.clone(), window, cx);
                            })
                            .context_menu(move |popup, _, _| {
                                manage::node_context_menu(popup, &edit)
                            })
                    }
                }
            })
            .collect()
    }

    fn tree(&self, items: Vec<SidebarMenuItem>) -> SidebarMenu {
        if !items.is_empty() {
            return SidebarMenu::new().children(items);
        }
        let empty = match (self.show, self.query.is_empty()) {
            (_, false) => t("sidebar.noMatch", "Nothing matches"),
            (None, true) => t("sidebar.emptyTree", "Nothing here yet"),
            (Some(SidebarFilter::Hosts), true) => t("dashboard.stats.noHosts", "No hosts yet"),
            (Some(SidebarFilter::Requests), true) => t("sidebar.noRequests", "No requests yet"),
        };
        SidebarMenu::new().child(SidebarMenuItem::new(empty).disable(true))
    }

    fn page_link(
        &self,
        label: SharedString,
        icon: IconName,
        route: Route,
        current: &Route,
    ) -> SidebarMenuItem {
        let workspace = self.workspace.clone();
        let active = *current == route;
        SidebarMenuItem::new(label)
            .icon(icon)
            .active(active)
            .on_click(move |_, _, cx| {
                workspace.update(cx, |w, cx| w.navigate(route.clone(), cx));
            })
    }
}

impl Sidebar {
    /// "Edited files" with its count, and how many need attention.
    fn edited_link(&self, current: &Route, cx: &App) -> SidebarMenuItem {
        let (count, attention) = crate::external::EditedFiles::global(cx)
            .map(|e| {
                let e = e.read(cx);
                (e.files.len(), e.attention())
            })
            .unwrap_or_default();
        let link = self
            .page_link(
                t("shell.pages.editedFiles", "Edited files"),
                IconName::FilePen,
                Route::EditedFiles,
                current,
            )
            .accessibility_label(tf(
                "shell.aside.editedLabel",
                "Edited files, {count, plural, one {# file} other {# files}}{attention, plural, =0 {} one {, # needs attention} other {, # need attention}}",
                &[
                    ("count", &count.to_string()),
                    ("attention", &attention.to_string()),
                ],
            ));
        if count == 0 {
            return link;
        }
        link.suffix(move |_, _| {
            let tag = if attention > 0 {
                Tag::warning()
            } else {
                Tag::secondary()
            };
            tag.small().child(count.to_string()).into_any_element()
        })
    }
}

/// A tree row being dragged: its node id and name.
#[derive(Clone)]
struct DraggedNode {
    id: String,
    name: SharedString,
}

impl Render for DraggedNode {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .text_sm()
            .child(self.name.clone())
    }
}

/// Whether `node_id` can move under `into` (`None`: the top level) in the current scope: not
/// into itself or what it holds, nor where it already is.
fn can_move(node_id: &str, into: Option<&str>, cx: &App) -> bool {
    let model = AppModel::global(cx);
    let model = model.read(cx);
    let scope = model.scope.project_id();
    manage::destinations(model, node_id)
        .iter()
        .any(|d| d.project_id.as_deref() == scope && d.parent_id.as_deref() == into)
}

fn move_into(node_id: &str, into: Option<String>, cx: &mut App) {
    if !can_move(node_id, into.as_deref(), cx) {
        return;
    }
    let scope = AppModel::global(cx)
        .read(cx)
        .scope
        .project_id()
        .map(str::to_owned);
    manage::move_node(node_id.to_owned(), scope, into, cx);
}

/// A transparent layer over the row's label and suffix that drags the row and takes drops, with
/// the suffix's content at its end: Kit's sidebar rows have no drag and drop of their own, and
/// an absolute element covers its direct parent only.
fn drop_layer(
    (id, name, into): (String, SharedString, Option<String>),
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let dragged = DraggedNode {
        id: id.clone(),
        name: name.clone(),
    };
    let (check, target) = (into.clone(), into);
    div()
        .id(SharedString::from(format!("drag-{id}")))
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_end()
        .rounded(px(6.))
        .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
        // Every row takes the drop, a no-op where the node cannot go, so a refused drop never
        // falls through to the tree around it, which moves to the top level.
        .drag_over::<DraggedNode>(move |style, d, _, cx| {
            if can_move(&d.id, check.as_deref(), cx) {
                style.bg(cx.theme().drop_target)
            } else {
                style
            }
        })
        .on_drop(move |d: &DraggedNode, _, cx| move_into(&d.id, target.clone(), cx))
}

/// The actions on a host row: open a terminal, open its files, connect or disconnect under
/// the active environment, and disconnect the host's other environments.
struct HostMenu {
    host_id: String,
    environment_id: Option<String>,
    connected: bool,
    busy: bool,
    /// Open connections under other environments: (environment id, name).
    others: Vec<(Option<String>, String)>,
}

impl HostMenu {
    fn of(model: &AppModel, host_id: &str, cx: &App) -> Self {
        let environment_id = model.active_environment(host_id);
        let status = connect::connection_status(host_id, cx);
        let project = model
            .host(host_id)
            .and_then(|h| h.project_id.as_deref())
            .and_then(|p| model.project(p));
        let others = Connections::global(cx)
            .map(|c| {
                c.read(cx)
                    .registry
                    .connected_of(host_id)
                    .into_iter()
                    .filter(|e| e.environment_id != environment_id)
                    .filter_map(|e| {
                        let name = match &e.environment_id {
                            Some(env) => project?.environment(env)?.name.clone(),
                            None => t("environments.none", "No environment").to_string(),
                        };
                        Some((e.environment_id.clone(), name))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            host_id: host_id.to_owned(),
            environment_id,
            connected: status.dot == crate::ui::DotStatus::Connected,
            busy: status.busy,
            others,
        }
    }

    fn build(&self, menu: PopupMenu) -> PopupMenu {
        let terminal = self.host_id.clone();
        let files = self.host_id.clone();
        let tunnels = self.host_id.clone();
        let host = self.host_id.clone();
        let env = self.environment_id.clone();
        let mut menu = menu
            .item(
                PopupMenuItem::new(t("sidebar.menu.newTerminal", "New terminal"))
                    .icon(IconName::SquareTerminal)
                    .on_click(move |_, window, cx| {
                        crate::terminal::open(terminal.clone(), window, cx)
                    }),
            )
            .item(crate::system_terminal::menu_item(
                self.host_id.clone(),
                self.environment_id.clone(),
            ))
            .item(
                PopupMenuItem::new(t("sidebar.menu.openFiles", "Browse files"))
                    .icon(IconName::FolderOpen)
                    .on_click(move |_, window, cx| crate::files::open(files.clone(), window, cx)),
            )
            .item(
                PopupMenuItem::new(t("tunnels.title", "Tunnels"))
                    .icon(IconName::ArrowRightLeft)
                    .on_click(move |_, window, cx| {
                        crate::tunnels::open(tunnels.clone(), window, cx)
                    }),
            );
        menu = if self.connected {
            menu.item(
                PopupMenuItem::new(t("sidebar.disconnect", "Disconnect"))
                    .icon(IconName::Unplug)
                    .on_click(move |_, window, cx| {
                        connect::disconnect_notifying(&host, env.as_deref(), window, cx)
                    }),
            )
        } else {
            menu.item(
                PopupMenuItem::new(t("sidebar.connect", "Connect"))
                    .icon(IconName::Plug)
                    .disabled(self.busy)
                    .on_click(move |_, window, cx| {
                        connect::connect(host.clone(), env.clone(), window, cx).detach()
                    }),
            )
        };
        for (env, name) in &self.others {
            let host = self.host_id.clone();
            let env = env.clone();
            menu = menu.item(
                PopupMenuItem::new(tf(
                    "environments.disconnectIn",
                    "Disconnect in {env}",
                    &[("env", name)],
                ))
                .icon(IconName::Unplug)
                .on_click(move |_, window, cx| {
                    connect::disconnect_notifying(&host, env.as_deref(), window, cx)
                }),
            );
        }
        menu
    }
}

/// The All / Hosts / Requests switch above the tree.
fn show_switch(show: Option<SidebarFilter>, this: WeakEntity<Sidebar>) -> impl IntoElement {
    ButtonGroup::new("sidebar-show")
        .small()
        .outline()
        .w_full()
        .child(
            Button::new("sidebar-show-all")
                .flex_1()
                .label(t("dashboard.toolbar.all", "All"))
                .selected(show.is_none()),
        )
        .child(
            Button::new("sidebar-show-hosts")
                .flex_1()
                .icon(IconName::Server)
                .label(t("sidebar.hosts", "Hosts"))
                .selected(show == Some(SidebarFilter::Hosts)),
        )
        .child(
            Button::new("sidebar-show-requests")
                .flex_1()
                .icon(IconName::Globe)
                .label(t("sidebar.requests", "Requests"))
                .selected(show == Some(SidebarFilter::Requests)),
        )
        .on_click(move |selected, _, cx| {
            let show = match selected.first() {
                Some(1) => Some(SidebarFilter::Hosts),
                Some(2) => Some(SidebarFilter::Requests),
                _ => None,
            };
            let _ = this.update(cx, |sidebar, cx| sidebar.set_show(show, cx));
        })
}

/// A block of the sidebar that lights up under the pointer, like the pickers' header: the
/// filter, the switch and the tree they act on, or the App links.
#[derive(Clone)]
struct Panel {
    filter: Option<Entity<InputState>>,
    switch: Option<(Option<SidebarFilter>, WeakEntity<Sidebar>)>,
    tree: Option<SidebarMenu>,
    groups: Vec<SidebarGroup<SidebarMenu>>,
    collapsed: bool,
}

impl Panel {
    fn new(groups: Vec<SidebarGroup<SidebarMenu>>) -> Self {
        Self {
            filter: None,
            switch: None,
            tree: None,
            groups,
            collapsed: false,
        }
    }

    /// The filter, a switch under it and the tree, which takes a drop to the top level on
    /// blank space.
    fn tree(
        filter: Entity<InputState>,
        switch: (Option<SidebarFilter>, WeakEntity<Sidebar>),
        tree: SidebarMenu,
    ) -> Self {
        Self {
            filter: Some(filter),
            switch: Some(switch),
            tree: Some(tree),
            ..Self::new(Vec::new())
        }
    }
}

impl Collapsible for Panel {
    fn is_collapsed(&self) -> bool {
        self.collapsed
    }

    fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }
}

impl SidebarItem for Panel {
    fn render(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let id = id.into();
        // Lighter than the header's full accent: hovered and selected rows inside use the
        // accent too and must stay visible on it.
        let hover = cx.theme().sidebar_accent.opacity(0.5);
        let collapsed = self.collapsed;
        v_flex()
            .id(id.clone())
            .gap_2()
            .p_2()
            .rounded(cx.theme().radius)
            .hover(move |style| style.bg(hover))
            .when(self.tree.is_some(), |panel| {
                panel
                    .drag_over::<DraggedNode>(|style, d, _, cx| {
                        if can_move(&d.id, None, cx) {
                            style.bg(cx.theme().drop_target)
                        } else {
                            style
                        }
                    })
                    .on_drop(|d: &DraggedNode, _, cx| move_into(&d.id, None, cx))
            })
            .when_some(self.filter, |panel, filter| {
                panel.child(
                    Input::new(&filter)
                        .small()
                        .cleanable(true)
                        .prefix(gpui_kit::component::Icon::new(IconName::Search).small()),
                )
            })
            .children(self.switch.map(|(show, this)| show_switch(show, this)))
            .when_some(self.tree, |panel, tree| {
                panel.child(
                    tree.collapsed(collapsed)
                        .render(format!("{id}-tree"), window, cx)
                        .into_any_element(),
                )
            })
            .children(self.groups.into_iter().enumerate().map(|(ix, group)| {
                group
                    .collapsed(collapsed)
                    .render(format!("{id}-{ix}"), window, cx)
                    .into_any_element()
            }))
    }
}

fn select(
    this: &WeakEntity<Sidebar>,
    id: String,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
    let this = this.clone();
    move |_, _, cx| {
        let _ = this.update(cx, |sidebar, cx| {
            sidebar.selected = Some(id.clone());
            cx.notify();
        });
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let model = self.model.read(cx);
        let items = self.items(model, None, &this, cx);
        let workspace = self.workspace.read(cx);
        let route = if workspace.active.is_some() {
            None
        } else {
            Some(workspace.route.clone())
        };
        let current = route.unwrap_or(Route::Home);
        let footer = SidebarMenu::new().children([
            self.page_link(
                t("sidebar.globalVariables", "Global variables"),
                IconName::Variable,
                Route::GlobalVariables,
                &current,
            ),
            self.page_link(
                t("sidebar.keys", "SSH keys"),
                IconName::KeyRound,
                Route::Keys,
                &current,
            ),
            self.edited_link(&current, cx),
        ]);
        let tree = KitSidebar::new("sidebar")
            .w_full()
            .flex_1()
            .min_h_0()
            .header(SidebarHeader::new().child(super::scope_picker::pickers(self.model.read(cx))))
            .child(Panel::tree(
                self.filter.clone(),
                (self.show, this.clone()),
                self.tree(items),
            ));
        // The App links stay at the bottom, below the tree however long it is.
        let app = KitSidebar::new("sidebar-app")
            .w_full()
            .h(px(APP_LINKS_HEIGHT))
            .flex_none()
            .child(Panel::new(vec![
                SidebarGroup::new(t("sidebar.app", "App")).child(footer),
            ]));
        v_flex().size_full().child(tree).child(app)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::TestAppContext;

    use carapace_core::config::SidebarFilter;

    use super::{Sidebar, can_move, move_into};
    use crate::backend::Backend;
    use crate::model::AppModel;

    fn settle(cx: &mut TestAppContext, done: impl Fn(&mut TestAppContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out");
    }

    fn parent_of(id: &str, cx: &mut TestAppContext) -> Option<String> {
        cx.read(|cx| {
            let model = AppModel::global(cx).read(cx);
            model
                .node(id)
                .and_then(|n| n.parent_id().map(str::to_owned))
        })
    }

    #[gpui_kit::test]
    fn a_dropped_row_moves_only_where_it_can_go(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let outer = backend
            .store
            .create_collection(None, None, "Outer")
            .unwrap();
        let inner = backend
            .store
            .create_collection(None, Some(&outer.id), "Inner")
            .unwrap();
        let request = backend
            .store
            .create_request(None, Some(&outer.id), "Ping", None)
            .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
        });
        settle(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).config.is_some())
        });

        cx.update(|cx| {
            assert!(!can_move(&request.id, Some(&outer.id), cx), "already there");
            assert!(can_move(&request.id, Some(&inner.id), cx));
            assert!(can_move(&request.id, None, cx));
            assert!(!can_move(&outer.id, Some(&inner.id), cx), "into itself");
            assert!(!can_move(&outer.id, Some(&outer.id), cx));
        });

        cx.update(|cx| move_into(&request.id, Some(inner.id.clone()), cx));
        settle(cx, |cx| {
            parent_of(&request.id, cx).as_deref() == Some(&inner.id)
        });

        cx.update(|cx| move_into(&outer.id, Some(inner.id.clone()), cx));
        cx.run_until_parked();
        assert_eq!(parent_of(&outer.id, cx), None);
    }

    #[gpui_kit::test]
    fn a_collection_shows_under_every_filter_that_finds_something_in_it(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let store = &backend.store;
        let mixed = store.create_collection(None, None, "Billing").unwrap();
        let requests_only = store.create_collection(None, None, "Monitoring").unwrap();
        let nested = store
            .create_collection(None, Some(&requests_only.id), "Grafana")
            .unwrap();
        let empty = store.create_collection(None, None, "Archive").unwrap();
        store
            .create_request(None, Some(&mixed.id), "Health", None)
            .unwrap();
        store
            .create_request(None, Some(&nested.id), "Status", None)
            .unwrap();
        let host = carapace_core::config::HostInput {
            name: "api-1".into(),
            hostname: "api-1.example.test".into(),
            port: "22".into(),
            username: "deploy".into(),
            auth: carapace_core::config::model::AuthMethod::Agent,
        };
        store.create_host(None, Some(&mixed.id), &host).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
        });
        settle(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).config.is_some())
        });

        cx.read(|cx| {
            let model = AppModel::global(cx).read(cx);
            let shown = |id: &str, show| Sidebar::holds(model, model.node(id).unwrap(), show);
            for id in [&mixed.id, &requests_only.id, &empty.id] {
                assert!(shown(id, None), "everything shows with no filter");
            }
            assert!(shown(&mixed.id, Some(SidebarFilter::Hosts)));
            assert!(shown(&mixed.id, Some(SidebarFilter::Requests)));
            assert!(!shown(&requests_only.id, Some(SidebarFilter::Hosts)));
            assert!(
                shown(&requests_only.id, Some(SidebarFilter::Requests)),
                "nested request"
            );
            assert!(shown(&empty.id, Some(SidebarFilter::Hosts)));
            assert!(shown(&empty.id, Some(SidebarFilter::Requests)));
        });
    }
}
