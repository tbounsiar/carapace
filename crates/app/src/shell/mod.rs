//! The main window: title bar (settings), sidebar (scope pickers, tree) and the workspace.

mod contents;
mod home;
mod host_menu;
mod scope_picker;
mod sidebar;
mod tab_strip;
mod title_bar;
pub mod workspace;

use carapace_core::config::VariableScope;
use gpui_kit::base::{h_resizable, resizable_panel};
use gpui_kit::component::{ActiveTheme as _, TitleBar};
use gpui_kit::{
    App, AppContext, Bounds, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Render, Styled as _, Window, WindowBounds, WindowOptions,
    actions, div, prelude::FluentBuilder as _, px, size,
};

use crate::model::AppModel;
use sidebar::Sidebar;
use workspace::{Route, Workspace};

actions!(
    carapace,
    [
        /// Moves to the next workspace tab.
        NextTab,
        /// Moves to the previous workspace tab.
        PreviousTab,
        /// Closes the active workspace tab.
        CloseTab,
        /// Focuses the sidebar filter.
        FocusFilter,
        /// Closes Settings back to what was showing.
        CloseSettings,
    ]
);

pub fn init(cx: &mut App) {
    workspace::init(cx);
    crate::ui::notice::init(cx);
    crate::ui::dialog_buttons::init(cx);
    crate::ui::held_enter::init(cx);
    crate::data_transfer::init(cx);
    cx.bind_keys([
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-k", FocusFilter, None),
        KeyBinding::new("escape", CloseSettings, Some("SettingsScreen")),
    ]);
}

pub fn open_main_window(cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(720.), px(480.))),
        ..TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| Shell::new(window, cx))
    });
    cx.spawn(async move |cx| {
        if let Err(e) = opened.await {
            log::error!("cannot open the main window: {e:#}");
            // Without a window the app would keep running unseen: say why, then quit.
            window_failed(&format!("{e:#}"));
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

/// Tells the user the main window could not open. Release builds have no console, so the log
/// alone is not seen.
fn window_failed(reason: &str) {
    let text = crate::i18n::tf(
        "shell.windowFailed",
        "Carapace cannot open its window.\n\n{reason}",
        &[("reason", reason)],
    );
    native_message(&text);
}

/// A message for when no window of the app can show it.
pub(crate) fn native_message(text: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (text, title) = (wide(text), wide("Carapace"));
        // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call; no owner window.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    eprintln!("{text}");
}

pub struct Shell {
    model: Entity<AppModel>,
    workspace: Entity<Workspace>,
    sidebar: Entity<Sidebar>,
    title_bar: Entity<title_bar::AppTitleBar>,
    home: Entity<home::HomePage>,
    global_variables: Entity<crate::manage::GlobalVariablesPage>,
    edited_files: Entity<crate::external::EditedFilesPage>,
    project: Option<Entity<crate::manage::ProjectPage>>,
    /// Pages of other projects left with unsaved variables, reused when they show again.
    kept_projects: Vec<Entity<crate::manage::ProjectPage>>,
    collection: Option<Entity<home::HomePage>>,
    keys: Entity<crate::keys::KeysPage>,
    /// Takes the focus when Settings opens, so Escape reaches it.
    settings_focus: FocusHandle,
    settings_was_open: bool,
    /// Focused after a switch to a tab that has no focus target of its own, so the shell's
    /// shortcuts (Ctrl+Tab, Ctrl+W) still reach it.
    focus: FocusHandle,
}

impl Shell {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = AppModel::global(cx);
        let workspace = Workspace::global(cx);
        cx.observe(&model, |this: &mut Self, model, cx| {
            // A deleted project's unsaved variables have nowhere to go.
            let model = model.read(cx);
            this.kept_projects
                .retain(|p| model.project(p.read(cx).project_id()).is_some());
            cx.notify();
        })
        .detach();
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        // Following the system appearance needs the window: Windows reports it per window.
        crate::editor::guard_quit(window, cx);
        cx.observe_window_appearance(window, |_, window, cx| {
            crate::theme::apply(Some(window), cx);
        })
        .detach();
        // Kit reads the reduced-motion preference once at start on Windows and macOS.
        cx.observe_window_activation(window, |_, window, cx| {
            if window.is_window_active() {
                gpui_kit::base::apply_system_reduce_motion(cx);
            }
        })
        .detach();
        Self {
            sidebar: cx.new(|cx| Sidebar::new(window, cx)),
            title_bar: cx.new(|cx| title_bar::AppTitleBar::new(window, cx)),
            home: cx.new(|cx| home::HomePage::new(home::Mode::Home, window, cx)),
            global_variables: cx.new(|cx| crate::manage::GlobalVariablesPage::new(window, cx)),
            edited_files: cx.new(crate::external::EditedFilesPage::new),
            project: None,
            kept_projects: Vec::new(),
            collection: None,
            keys: cx.new(crate::keys::KeysPage::new),
            settings_focus: cx.focus_handle(),
            settings_was_open: false,
            focus: cx.focus_handle(),
            model,
            workspace,
        }
    }

    fn next_tab(&mut self, _: &NextTab, _: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if !w.tabs.is_empty() {
                let next = w.active.map_or(0, |a| (a + 1) % w.tabs.len());
                w.activate(next, cx);
            }
        });
    }

    fn previous_tab(&mut self, _: &PreviousTab, _: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if !w.tabs.is_empty() {
                let len = w.tabs.len();
                let prev = w.active.map_or(len - 1, |a| (a + len - 1) % len);
                w.activate(prev, cx);
            }
        });
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = self.workspace.read(cx).active {
            crate::editor::close_tab(&self.workspace, active, window, cx);
        }
    }

    fn new_terminal(
        &mut self,
        _: &crate::terminal::NewTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::terminal::open_on_active_host(window, cx);
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, cx| s.focus_filter(window, cx));
    }

    fn close_settings(&mut self, _: &CloseSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| w.close_settings(cx));
    }

    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let workspace = self.workspace.read(cx);
        if let Some(view) = workspace.active_view() {
            return view.into_any_element();
        }
        match workspace.route.clone() {
            Route::Home => self.home.clone().into_any_element(),
            Route::Collection(id) => {
                let mode = home::Mode::Collection(id);
                match &self.collection {
                    Some(page) if *page.read(cx).mode() == mode => page.clone(),
                    _ => {
                        let page = cx.new(|cx| home::HomePage::new(mode, window, cx));
                        self.collection = Some(page.clone());
                        page
                    }
                }
                .into_any_element()
            }
            Route::Project(id) => {
                let page = self.project_page(id.clone(), window, cx);
                let show = self
                    .workspace
                    .update(cx, |w, _| std::mem::take(&mut w.show_environments));
                if show {
                    let layer = self
                        .model
                        .read(cx)
                        .project(&id)
                        .and_then(|p| p.active_environment_id.clone());
                    page.update(cx, |p, cx| p.show_layer(layer, cx));
                }
                if let Some((scope, name)) = self.workspace.update(cx, |w, _| w.take_variables()) {
                    let layer = match scope {
                        VariableScope::Environment { environment_id, .. } => Some(environment_id),
                        _ => None,
                    };
                    page.update(cx, |p, cx| {
                        p.show_layer(layer, cx);
                        if let Some(name) = name {
                            p.focus_variable(name, window, cx);
                        }
                    });
                }
                page.into_any_element()
            }
            Route::Settings => crate::settings::page(window, cx).into_any_element(),
            Route::GlobalVariables => {
                let wanted = self.workspace.update(cx, |w, _| w.take_variables());
                if let Some((_, Some(name))) = wanted {
                    self.global_variables
                        .update(cx, |p, cx| p.focus_variable(name, window, cx));
                }
                self.global_variables.clone().into_any_element()
            }
            Route::Keys => self.keys.clone().into_any_element(),
            Route::EditedFiles => self.edited_files.clone().into_any_element(),
        }
    }

    /// The page of project `id`, kept while the route stays on it.
    fn project_page(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::manage::ProjectPage> {
        if let Some(page) = &self.project
            && page.read(cx).project_id() == id
        {
            return page.clone();
        }
        if let Some(old) = self.project.take()
            && old.read(cx).is_dirty(cx)
        {
            self.kept_projects.push(old);
        }
        self.kept_projects.retain(|p| p.read(cx).is_dirty(cx));
        if let Some(i) = self
            .kept_projects
            .iter()
            .position(|p| p.read(cx).project_id() == id)
        {
            let page = self.kept_projects.remove(i);
            self.project = Some(page.clone());
            return page;
        }
        let mut list = |mode| cx.new(|cx| home::HomePage::new(mode, window, cx)).into();
        let lists = crate::manage::Lists {
            hosts: list(home::Mode::ProjectHosts(id.clone())),
            requests: list(home::Mode::ProjectRequests(id.clone())),
            commands: list(home::Mode::ProjectCommands(id.clone())),
        };
        let page = cx.new(|cx| crate::manage::ProjectPage::new(id, lists, cx));
        self.project = Some(page.clone());
        page
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = &self.model;
        let page = self.render_page(window, cx);
        let workspace = self.workspace.read(cx);
        let settings_open = workspace.settings_open();
        let app_page = workspace.active.is_none() && workspace.route.is_app_page();
        if settings_open && !self.settings_was_open {
            window.focus(&self.settings_focus, cx);
        }
        let fallback = self.focus.clone();
        self.workspace
            .update(cx, |w, cx| w.apply_focus(&fallback, window, cx));
        self.settings_was_open = settings_open;
        let theme = cx.theme();
        let main = if settings_open {
            div()
                .flex_1()
                .min_h_0()
                .key_context("SettingsScreen")
                .track_focus(&self.settings_focus)
                .on_action(cx.listener(Self::close_settings))
                .child(page)
                .into_any_element()
        } else {
            // The split alone would grow with a long page and push the sidebar's end out.
            div()
                .flex_1()
                .min_h_0()
                .child(
                    h_resizable("shell-split")
                        .child(
                            resizable_panel()
                                .size(px(280.))
                                .size_range(px(200.)..px(480.))
                                .child(self.sidebar.clone()),
                        )
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .when(!app_page, |this| {
                                        this.child(tab_strip::TabStrip::new(self.workspace.clone()))
                                    })
                                    .child(div().flex_1().min_h_0().child(page)),
                            ),
                        ),
                )
                .into_any_element()
        };
        div()
            .id("shell")
            .key_context("Shell")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::new_terminal))
            .on_action(cx.listener(Self::focus_filter))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.title_bar.clone())
            .child(main)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext};

    use super::Shell;
    use crate::backend::Backend;
    use crate::manage::variables::VariablesEditor;
    use crate::model::AppModel;
    use crate::shell::workspace::Workspace;

    fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out");
    }

    #[gpui_kit::test]
    fn the_variables_a_request_lacks_open_on_their_value(cx: &mut TestAppContext) {
        use carapace_core::config::{EnvironmentKind, Variable, VariableKind, VariableScope};
        use gpui_kit::test::TestWindowExt as _;
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let store = backend.store.clone();
        let shop = store.create_project("Shop").unwrap();
        let dev = store
            .create_environment(&shop.id, "Dev", EnvironmentKind::Development)
            .unwrap();
        let scope = VariableScope::Environment {
            project_id: shop.id.clone(),
            environment_id: dev.id.clone(),
        };
        let secret = |name: &str| Variable {
            name: name.into(),
            kind: VariableKind::Secret,
            value: None,
        };
        store
            .set_variables(&scope, &[secret("other"), secret("api_token")])
            .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(backend);
            crate::settings::init(cx);
            crate::theme::init(cx);
            crate::model::init(cx);
            crate::connect::init(cx);
            crate::shell::init(cx);
            crate::terminal::init(cx);
            crate::files::init(cx);
            crate::http::init(cx);
            crate::editor::init(cx);
        });
        let mut shell = None;
        let window: gpui_kit::AnyWindowHandle = cx
            .add_window(|window, cx| {
                let view = cx.new(|cx| Shell::new(window, cx));
                shell = Some(view.clone());
                gpui_kit::base::Root::new(view, window, cx)
            })
            .into();
        let shell = shell.unwrap();
        let cx = &mut VisualTestContext::from_window(window, cx);
        wait(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).project(&shop.id).is_some())
        });
        let show = |scope: VariableScope, name: &str, cx: &mut VisualTestContext| {
            let name = Some(name.to_owned());
            cx.update(|_, cx| {
                Workspace::global(cx).update(cx, |w, cx| w.open_variables(scope, name, cx))
            });
        };
        let focused = |editor: &gpui_kit::Entity<VariablesEditor>, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.render_frame(cx);
                editor.read(cx).focused_for_tests(window, cx)
            })
        };

        show(scope.clone(), "api_token", cx);
        cx.update(|window, cx| window.render_frame(cx));
        let page = shell.read_with(cx, |s, _| s.project.clone().unwrap());
        let editor =
            cx.update(|window, cx| page.update(cx, |p, cx| p.editor_for_tests(window, cx)));
        editor.read_with(cx, |e, _| assert_eq!(*e.scope(), scope));
        wait(cx, |cx| {
            focused(&editor, cx).as_deref() == Some("api_token")
        });

        // Unsaved edits stay; only the focus moves.
        cx.update(|window, cx| {
            editor.update(cx, |e, cx| e.add_named_for_tests("region", window, cx))
        });
        show(scope, "other", cx);
        wait(cx, |cx| focused(&editor, cx).as_deref() == Some("other"));
        editor.read_with(cx, |e, cx| assert!(e.is_dirty(cx)));

        // A variable added since the page was loaded is read again.
        store
            .set_variables(&VariableScope::Global, &[secret("global_token")])
            .unwrap();
        let editor = cx.read(|cx| shell.read(cx).global_variables.read(cx).editor_for_tests());
        show(VariableScope::Global, "global_token", cx);
        wait(cx, |cx| {
            focused(&editor, cx).as_deref() == Some("global_token")
        });
    }

    #[gpui_kit::test]
    fn a_long_page_leaves_the_app_links_in_the_window(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let mut last = String::new();
        for i in 0..60 {
            last = backend.store.create_project(&format!("P{i}")).unwrap().id;
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(backend);
            crate::settings::init(cx);
            crate::theme::init(cx);
            crate::model::init(cx);
            crate::connect::init(cx);
            crate::shell::init(cx);
        });
        let window: gpui_kit::AnyWindowHandle = cx
            .add_window(|window, cx| {
                let view = cx.new(|cx| Shell::new(window, cx));
                gpui_kit::base::Root::new(view, window, cx)
            })
            .into();
        let cx = &mut VisualTestContext::from_window(window, cx);
        wait(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).project(&last).is_some())
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
        });
        let links = cx.debug_bounds("app-links").unwrap();
        let height = cx.update(|window, _| window.viewport_size().height);
        assert!(links.bottom() <= height, "{links:?} in {height:?}");
    }

    #[gpui_kit::test]
    fn a_project_with_unsaved_variables_is_kept_until_deleted(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let shop = backend.store.create_project("Shop").unwrap();
        let blog = backend.store.create_project("Blog").unwrap();
        let store = backend.store.clone();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(backend);
            crate::settings::init(cx);
            crate::theme::init(cx);
            crate::model::init(cx);
            crate::connect::init(cx);
            crate::shell::init(cx);
            crate::terminal::init(cx);
            crate::files::init(cx);
            crate::http::init(cx);
            crate::editor::init(cx);
        });
        let (shell, cx) = cx.add_window_view(Shell::new);
        wait(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).project(&blog.id).is_some())
        });
        let page = |id: &str, cx: &mut VisualTestContext| {
            let id = id.to_owned();
            cx.update(|window, cx| shell.update(cx, |s, cx| s.project_page(id, window, cx)))
        };

        let first = page(&shop.id, cx);
        let editor =
            cx.update(|window, cx| first.update(cx, |p, cx| p.editor_for_tests(window, cx)));
        wait(cx, |cx| !editor.read_with(cx, |e, _| e.is_loading()));
        cx.update(|window, cx| {
            editor.update(cx, |e, cx| e.add_named_for_tests("region", window, cx))
        });
        page(&blog.id, cx);
        assert_eq!(page(&shop.id, cx), first, "kept with its unsaved edits");
        page(&blog.id, cx);
        shell.read_with(cx, |s, _| assert_eq!(s.kept_projects.len(), 1));
        drop((first, editor));

        store.delete_project(&shop.id).unwrap();
        cx.update(|_, cx| AppModel::global(cx).update(cx, |m, cx| m.reload(cx)));
        wait(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).project(&shop.id).is_none())
        });
        shell.read_with(cx, |s, _| assert!(s.kept_projects.is_empty()));
        cx.read(|cx| assert!(crate::manage::variables::OpenEditors::dirty(cx).is_empty()));
    }
}
