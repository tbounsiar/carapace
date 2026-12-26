//! One row of workspace tabs: status dot, kind icon, host and title, close button. Hidden when
//! no tab is open.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex};
use gpui_kit::{
    App, Entity, IntoElement, ParentElement as _, RenderOnce, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use super::workspace::{TabStatus, Work, Workspace};
use crate::connect::Connections;
use crate::i18n::{t, tf};
use crate::model::AppModel;
use crate::terminal::NewTerminal;
use crate::ui::StatusDot;

#[derive(IntoElement)]
pub struct TabStrip {
    workspace: Entity<Workspace>,
}

impl TabStrip {
    pub fn new(workspace: Entity<Workspace>) -> Self {
        Self { workspace }
    }
}

impl RenderOnce for TabStrip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scroll = reveal_active(&self.workspace, window, cx);
        let workspace = self.workspace.read(cx);
        if workspace.tabs.is_empty() {
            return div().into_any_element();
        }
        let tabs: Vec<Tab> = workspace
            .tabs
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let info = entry.info(cx);
                let label = label(info.title.clone(), info.host_id.as_deref(), cx);
                let close = {
                    let workspace = self.workspace.clone();
                    Button::new(("close-tab", i))
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .tooltip(t("workspace.closeTab", "Close tab"))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            crate::editor::close_tab(&workspace, i, window, cx);
                        })
                };
                let icon = Icon::new(kind_icon(&entry.key)).small();
                let prefix = h_flex().pl_2().gap_1p5();
                let tab = Tab::new().label(label.clone()).suffix(close);
                match info.status {
                    TabStatus::Connection(status) => tab
                        .aria_label(label)
                        .prefix(prefix.child(StatusDot::new(status)).child(icon)),
                    TabStatus::Work { state, description } => tab
                        .aria_label(description.clone())
                        .tooltip(move |window, cx| {
                            Tooltip::new(description.clone()).build(window, cx)
                        })
                        .prefix(match state {
                            Work::Idle => prefix.child(icon),
                            Work::Running => prefix.child(Spinner::new().small()),
                            Work::Failed => prefix.child(
                                Icon::new(IconName::TriangleAlert)
                                    .small()
                                    .text_color(cx.theme().danger),
                            ),
                        }),
                }
            })
            .collect();
        let selected = workspace.active;
        let workspace = self.workspace.clone();
        let mut bar = TabBar::new("workspace-tabs")
            .track_scroll(&scroll)
            .children(tabs)
            .on_click(move |index: &usize, _, cx| {
                let index = *index;
                workspace.update(cx, |w, cx| w.activate(index, cx));
            });
        if let Some(selected) = selected {
            bar = bar.selected_index(selected);
        }
        bar.suffix(new_terminal_button(cx)).into_any_element()
    }
}

/// The strip's scroll position, moved once to the active tab each time another becomes active:
/// Kit only reveals a clicked tab, not one opened from the tree or reached by a shortcut.
fn reveal_active(workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) -> ScrollHandle {
    let scroll = window
        .use_keyed_state("workspace-tabs-scroll", cx, |_, _| ScrollHandle::new())
        .read(cx)
        .clone();
    let shown = window.use_keyed_state("workspace-tabs-shown", cx, |_, _| None::<SharedString>);
    let workspace = workspace.read(cx);
    let active = workspace
        .active
        .and_then(|i| Some((i, workspace.tabs.get(i)?.key.clone())));
    let key = active.as_ref().map(|(_, key)| key.clone());
    if *shown.read(cx) != key {
        if let Some((i, _)) = active {
            scroll.scroll_to_item(i);
        }
        shown.update(cx, |shown, _| *shown = key);
    }
    scroll
}

/// "+": another terminal on the active tab's host.
fn new_terminal_button(cx: &App) -> Button {
    let host = crate::terminal::active_host(cx).and_then(|id| {
        let model = AppModel::global(cx);
        let name = model.read(cx).host(&id)?.name.clone();
        Some(name)
    });
    let button = Button::new("new-terminal")
        .ghost()
        .small()
        .icon(IconName::Plus);
    match host {
        Some(name) => button
            .tooltip_with_action(
                tf(
                    "shell.tabStrip.newTerminalOn",
                    "New terminal on {host}",
                    &[("host", &name)],
                ),
                &NewTerminal,
                None,
            )
            .on_click(|_, window, cx| {
                crate::terminal::open_on_active_host(window, cx);
            }),
        None => button.disabled(true).tooltip(t(
            "shell.tabStrip.newTerminalNoHost",
            "New terminal: switch to a tab of a host first",
        )),
    }
}

fn kind_icon(key: &str) -> IconName {
    match key.split(':').next() {
        Some("terminal") => IconName::SquareTerminal,
        Some("files") => IconName::FolderOpen,
        Some("edit") => IconName::FilePen,
        Some("request") => IconName::Globe,
        Some("host-editor") => IconName::Server,
        Some("tunnels") => IconName::ArrowRightLeft,
        _ => IconName::File,
    }
}

/// `host · title`, with the environment the host is connected under when there is one.
fn label(title: SharedString, host_id: Option<&str>, cx: &App) -> SharedString {
    let Some(host_id) = host_id else {
        return title;
    };
    let model = AppModel::global(cx);
    let model = model.read(cx);
    let Some(host) = model.host(host_id) else {
        return title;
    };
    let connected = Connections::global(cx)
        .map(|c| c.read(cx).registry.connected_of(host_id))
        .unwrap_or_default();
    // Only a single environment names the tab without guessing which one it uses. Before the
    // host is connected it is the active one, which the connection will use: the title does not
    // change once connected.
    let environment = match connected.as_slice() {
        [] => model.active_environment(host_id),
        [entry] => entry.environment_id.clone(),
        _ => None,
    }
    .and_then(|env| {
        let project = model.project(host.project_id.as_deref()?)?;
        Some(project.environment(&env)?.name.clone())
    });
    match environment {
        Some(env) => format!("{} ({env}) · {title}", host.name).into(),
        None => format!("{} · {title}", host.name).into(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use carapace_core::config::HostInput;
    use carapace_core::config::model::{AuthMethod, EnvironmentKind};
    use carapace_core::terminal::TerminalManager;
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext as _, Context, FocusHandle, IntoElement, Render,
        TestAppContext, Window, div,
    };

    use crate::backend::{Backend, BackendExt as _};
    use crate::model::AppModel;
    use crate::shell::Shell;
    use crate::shell::workspace::{TabInfo, TabItem, Workspace};
    use crate::terminal::TerminalView;
    use crate::ui::DotStatus;

    /// A tab with no focus target of its own, like a page that leaves the focus to the shell.
    struct Plain;

    impl Render for Plain {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    impl TabItem for Plain {
        fn tab_info(&self, _: &App) -> TabInfo {
            TabInfo {
                title: "Plain".into(),
                status: DotStatus::Idle.into(),
                host_id: None,
            }
        }
    }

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

    fn focused(handle: &FocusHandle, window: AnyWindowHandle, cx: &mut TestAppContext) -> bool {
        cx.update_window(window, |_, window, _| handle.is_focused(window))
            .unwrap()
    }

    fn tab_keys(cx: &mut TestAppContext) -> Vec<String> {
        cx.read(|cx| {
            Workspace::global(cx)
                .read(cx)
                .tabs
                .iter()
                .map(|t| t.key.to_string())
                .collect()
        })
    }

    #[gpui_kit::test]
    fn the_title_names_the_environment_before_the_host_is_connected(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let store = &backend.store;
        let project = store.create_project("Shop").unwrap();
        let dev = store
            .create_environment(&project.id, "Dev", EnvironmentKind::Development)
            .unwrap();
        store
            .set_active_environment(&project.id, Some(&dev.id))
            .unwrap();
        let host = store
            .create_host(Some(&project.id), None, &input())
            .unwrap();
        let plain = store.create_host(None, None, &input()).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
            crate::connect::init(cx);
        });
        settle(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).config.is_some())
        });
        cx.read(|cx| {
            let label = |id: &str| super::label("Terminal 1".into(), Some(id), cx);
            assert_eq!(label(&host.id).as_ref(), "web-1 (Dev) · Terminal 1");
            assert_eq!(label(&plain.id).as_ref(), "web-1 · Terminal 1");
        });
    }

    fn input() -> HostInput {
        HostInput {
            name: "web-1".into(),
            // Nothing listens there: a terminal on it fails to connect, which these tests allow.
            hostname: "127.0.0.1".into(),
            port: "1".into(),
            username: "deploy".into(),
            auth: AuthMethod::Agent,
            jump_host_id: None,
        }
    }

    #[gpui_kit::test]
    fn switching_to_a_terminal_tab_focuses_it_and_plus_opens_another(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let host = backend.store.create_host(None, None, &input()).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::settings::init(cx);
            crate::model::init(cx);
            crate::connect::init(cx);
            crate::shell::init(cx);
            crate::terminal::init(cx);
        });
        settle(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).config.is_some())
        });
        let mut shell = None;
        let window: AnyWindowHandle = cx
            .add_window(|window, cx| {
                let view = cx.new(|cx| Shell::new(window, cx));
                shell = Some(view.clone());
                Root::new(view, window, cx)
            })
            .into();
        let shell_focus = shell.unwrap().read_with(cx, |s, _| s.focus.clone());
        let host_id = host.id.clone();
        let terminal = cx.update(|cx| {
            let workspace = Workspace::global(cx);
            let mut terminal = None;
            workspace.update(cx, |w, cx| {
                w.open(
                    format!("terminal:{host_id}:9"),
                    |cx| {
                        let terminals = Arc::new(TerminalManager::default());
                        let view =
                            cx.new(|cx| TerminalView::new(host_id.clone(), 9, terminals, cx));
                        terminal = Some(view.clone());
                        view
                    },
                    cx,
                );
                w.open("plain", |cx| cx.new(|_| Plain), cx);
            });
            terminal.unwrap()
        });
        let terminal_focus = terminal.read_with(cx, |v, cx| v.focus_target(cx).unwrap());
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(!focused(&terminal_focus, window, cx));

        // A click on the terminal's tab puts the keyboard in the terminal.
        cx.update_window(window, |_, window, cx| {
            window.within("workspace-tabs").click(0usize, cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert!(focused(&terminal_focus, window, cx));

        // Ctrl+Tab from the terminal goes to the plain tab: the shell keeps the focus, so the
        // next Ctrl+Tab still works and comes back to the terminal.
        cx.update_window(window, |_, window, cx| {
            window.press("ctrl-tab", cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(cx.read(|cx| Workspace::global(cx).read(cx).active), Some(1));
        assert!(focused(&shell_focus, window, cx));
        cx.update_window(window, |_, window, cx| {
            window.press("ctrl-tab", cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert!(focused(&terminal_focus, window, cx));

        // "+" opens a second terminal on the active tab's host, next to the first.
        cx.update_window(window, |_, window, cx| {
            window.click("new-terminal", cx);
            window.render_frame(cx);
        })
        .unwrap();
        let keys = tab_keys(cx);
        assert_eq!(keys.len(), 3, "{keys:?}");
        assert!(
            keys[1].starts_with(&format!("terminal:{}:", host.id)),
            "{keys:?}"
        );
        assert_ne!(keys[0], keys[1]);
        let new_focus = cx
            .read(|cx| Workspace::global(cx).read(cx).tabs[1].focus_target(cx))
            .expect("a terminal has a focus target");
        assert!(
            focused(&new_focus, window, cx),
            "the new terminal has the focus"
        );
        assert!(!focused(&terminal_focus, window, cx));

        // Once its host is deleted, "+" and the shortcut open nothing.
        cx.update(|cx| {
            cx.backend().store.delete_host(&host.id).unwrap();
            AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
        });
        settle(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).host(&host.id).is_none())
        });
        let opened = cx
            .update_window(window, |_, window, cx| {
                crate::terminal::open_on_active_host(window, cx)
            })
            .unwrap();
        assert!(!opened);
        assert_eq!(tab_keys(cx).len(), 3);
    }

    #[gpui_kit::test]
    fn a_tab_opened_past_the_end_of_the_strip_is_scrolled_into_view(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::settings::init(cx);
            crate::model::init(cx);
            crate::connect::init(cx);
            crate::shell::init(cx);
        });
        let window: AnyWindowHandle = cx
            .add_window(|window, cx| {
                let view = cx.new(|cx| Shell::new(window, cx));
                Root::new(view, window, cx)
            })
            .into();
        let in_view = |index: usize, cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.render_frame(cx);
                let start = window.find("sidebar-show-requests").bounds().right();
                let end = window.find("new-terminal").bounds().left();
                let tab = window.within("workspace-tabs").find(index).bounds();
                tab.left() >= start && tab.right() <= end
            })
            .unwrap()
        };
        for i in 0..30usize {
            cx.update(|cx| {
                Workspace::global(cx).update(cx, |w, cx| {
                    w.open(format!("plain:{i}"), |cx| cx.new(|_| Plain), cx)
                })
            });
        }
        assert!(in_view(29, cx) && !in_view(0, cx));
        cx.update(|cx| Workspace::global(cx).update(cx, |w, cx| w.activate(0, cx)));
        assert!(in_view(0, cx) && !in_view(29, cx));
    }
}
