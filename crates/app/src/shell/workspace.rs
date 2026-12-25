//! The main area: the open tabs (terminals, files, editors, requests of any host or project) and,
//! when no tab is active, the page of the current route.

use std::rc::Rc;

use carapace_core::config::VariableScope;
use gpui_kit::{
    AnyView, App, AppContext, Context, Entity, FocusHandle, Global, IntoElement, Render,
    SharedString, Subscription, Window,
};

use crate::ui::DotStatus;

/// A page reached from the sidebar or the header (not a tab).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Route {
    #[default]
    Home,
    Project(String),
    /// A collection's page, by id.
    Collection(String),
    GlobalVariables,
    Keys,
    Settings,
    EditedFiles,
}

impl Route {
    /// Pages about the app itself rather than a scope: they hide the tabs and the environment.
    pub fn is_app_page(&self) -> bool {
        matches!(
            self,
            Self::GlobalVariables | Self::Keys | Self::Settings | Self::EditedFiles
        )
    }
}

/// What a tab without a connection of its own is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Idle,
    Running,
    /// The last run failed.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabStatus {
    /// The connection of the tab's host, shown as a dot before the icon.
    Connection(DotStatus),
    /// Shown in the place of the icon. `description` is what the tooltip and screen readers say.
    Work {
        state: Work,
        description: SharedString,
    },
}

impl From<DotStatus> for TabStatus {
    fn from(status: DotStatus) -> Self {
        Self::Connection(status)
    }
}

/// What the tab strip shows for a tab.
pub struct TabInfo {
    pub title: SharedString,
    pub status: TabStatus,
    /// The host the tab belongs to, if any: its scope becomes the current scope.
    pub host_id: Option<String>,
}

/// A view that can live in a workspace tab.
pub trait TabItem: Render {
    fn tab_info(&self, cx: &App) -> TabInfo;

    /// What takes the focus when the user switches to the tab; `None` leaves it to the shell.
    fn focus_target(&self, _: &App) -> Option<FocusHandle> {
        None
    }
}

type FocusTarget = Rc<dyn Fn(&App) -> Option<FocusHandle>>;

pub struct TabEntry {
    /// Identifies the tab, e.g. `terminal:{host}:{n}`: opening an existing key focuses it.
    pub key: SharedString,
    pub view: AnyView,
    info: Rc<dyn Fn(&App) -> TabInfo>,
    focus: FocusTarget,
    _observe: Subscription,
}

impl TabEntry {
    pub fn info(&self, cx: &App) -> TabInfo {
        (self.info)(cx)
    }

    pub fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        (self.focus)(cx)
    }
}

pub struct Workspace {
    pub route: Route,
    pub tabs: Vec<TabEntry>,
    pub active: Option<usize>,
    /// Where closing Settings returns to: the route and the tab that were showing.
    before_settings: Option<(Route, Option<SharedString>)>,
    /// Set by "Manage environments…": the project page opens on the active environment's
    /// variables instead of its hosts.
    pub show_environments: bool,
    /// The variables page to show next, and the variable whose value takes the focus.
    variables: Option<(VariableScope, Option<String>)>,
    /// Set when another tab comes to the front by the user's hand (tab click, Ctrl+Tab, closing
    /// the active tab): the shell then moves the focus into it on its next render.
    focus_pending: bool,
}

struct GlobalWorkspace(Entity<Workspace>);

impl Global for GlobalWorkspace {}

pub fn init(cx: &mut App) {
    let workspace = cx.new(|_| Workspace {
        route: Route::Home,
        tabs: Vec::new(),
        active: None,
        before_settings: None,
        show_environments: false,
        variables: None,
        focus_pending: false,
    });
    cx.set_global(GlobalWorkspace(workspace));
}

impl Workspace {
    pub fn global(cx: &App) -> Entity<Workspace> {
        cx.global::<GlobalWorkspace>().0.clone()
    }

    /// Shows a page; tabs stay open but none is active.
    pub fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        self.before_settings = None;
        self.route = route;
        self.active = None;
        cx.notify();
    }

    /// Shows the variables of `scope`, with the focus on the value of `name`.
    pub fn open_variables(
        &mut self,
        scope: VariableScope,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let route = match &scope {
            VariableScope::Global => Route::GlobalVariables,
            VariableScope::Project { project_id }
            | VariableScope::Environment { project_id, .. } => Route::Project(project_id.clone()),
        };
        self.navigate(route, cx);
        self.focus_pending |= name.is_none();
        self.variables = Some((scope, name));
    }

    /// Gives the focus to the page at the next frame, so the shell's shortcuts keep working.
    pub fn focus_page(&mut self, cx: &mut Context<Self>) {
        self.focus_pending = true;
        cx.notify();
    }

    pub fn take_variables(&mut self) -> Option<(VariableScope, Option<String>)> {
        self.variables.take()
    }

    /// Whether Settings covers the window.
    pub fn settings_open(&self) -> bool {
        self.route == Route::Settings && self.active.is_none()
    }

    /// Opens Settings over the window, or closes it back to what was showing.
    pub fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_open() {
            self.close_settings(cx);
            return;
        }
        // By key: tabs opened or closed while Settings shows shift the indices.
        let active = self
            .active
            .and_then(|i| self.tabs.get(i))
            .map(|t| t.key.clone());
        let before = (self.route.clone(), active);
        self.navigate(Route::Settings, cx);
        self.before_settings = Some(before);
    }

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        if !self.settings_open() {
            self.toggle_settings(cx);
        }
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        let (route, active) = self.before_settings.take().unwrap_or_default();
        self.route = route;
        self.active = active.and_then(|k| self.tabs.iter().position(|t| t.key == k));
        cx.notify();
    }

    /// Focuses the tab with `key`, or adds the one `build` makes after the last tab of the same
    /// host (tabs of a host stay together), else at the end.
    pub fn open<V: TabItem>(
        &mut self,
        key: impl Into<SharedString>,
        build: impl FnOnce(&mut Context<Self>) -> Entity<V>,
        cx: &mut Context<Self>,
    ) {
        let key = key.into();
        if let Some(i) = self.tabs.iter().position(|t| t.key == key) {
            self.activate(i, cx);
            return;
        }
        let view = build(cx);
        let host = view.read(cx).tab_info(cx).host_id;
        let observe = cx.observe(&view, |_, _, cx| cx.notify());
        let info: Rc<dyn Fn(&App) -> TabInfo> = {
            let view = view.clone();
            Rc::new(move |cx| view.read(cx).tab_info(cx))
        };
        let focus: FocusTarget = {
            let view = view.clone();
            Rc::new(move |cx| view.read(cx).focus_target(cx))
        };
        let at = host
            .and_then(|host| {
                self.tabs
                    .iter()
                    .rposition(|t| t.info(cx).host_id.as_deref() == Some(host.as_str()))
                    .map(|i| i + 1)
            })
            .unwrap_or(self.tabs.len());
        self.tabs.insert(
            at,
            TabEntry {
                key,
                view: view.into(),
                info,
                focus,
                _observe: observe,
            },
        );
        self.active = Some(at);
        cx.notify();
    }

    pub fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.active = Some(index);
            self.focus_pending = true;
            cx.notify();
        }
    }

    /// After a tab switch, focuses the active tab's target, else `fallback` (so the shell's
    /// shortcuts keep working). Does nothing when no switch is pending.
    pub fn apply_focus(&mut self, fallback: &FocusHandle, window: &mut Window, cx: &mut App) {
        if !std::mem::take(&mut self.focus_pending) {
            return;
        }
        let target = self
            .active
            .and_then(|i| self.tabs.get(i))
            .and_then(|tab| tab.focus_target(cx));
        window.focus(target.as_ref().unwrap_or(fallback), cx);
    }

    /// Closes a tab; the next one (or the previous) becomes active, else the page shows.
    pub fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        self.focus_pending |= self.active == Some(index);
        self.active = match self.active {
            Some(a) if a == index => {
                (!self.tabs.is_empty()).then(|| index.min(self.tabs.len() - 1))
            }
            Some(a) if a > index => Some(a - 1),
            other => other,
        };
        cx.notify();
    }

    pub fn active_view(&self) -> Option<AnyView> {
        self.active
            .and_then(|i| self.tabs.get(i))
            .map(|t| t.view.clone())
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The shell renders the workspace through its parts; this entity only holds state.
        gpui_kit::div()
    }
}
