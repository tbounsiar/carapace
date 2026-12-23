//! The scope pickers at the top of the sidebar: Home or a project, and the project's
//! environment.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, h_flex};
use gpui_kit::{AnyElement, IntoElement, ParentElement as _, SharedString, Styled as _};

use super::workspace::{Route, Workspace};
use crate::i18n::t;
use crate::manage::environments;
use crate::model::{AppModel, Scope};

/// The project picker and, in a project, its environment picker.
pub fn pickers(model: &AppModel) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_1()
        .justify_between()
        .child(scope_select(model))
        .children(environment_select(model))
}

fn scope_label(model: &AppModel) -> SharedString {
    match &model.scope {
        Scope::Home => t("common.home", "Home"),
        Scope::Project(id) => model
            .project(id)
            .map(|p| SharedString::from(p.name.clone()))
            .unwrap_or_else(|| t("common.home", "Home")),
    }
}

fn scope_select(model: &AppModel) -> AnyElement {
    let projects: Vec<(String, String)> = model
        .projects()
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    let label = scope_label(model);
    Button::new("scope-select")
        .ghost()
        .small()
        .label(label)
        .icon(IconName::ChevronDown)
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu.item(
                PopupMenuItem::new(t("common.home", "Home"))
                    .icon(IconName::House)
                    .on_click(|_, _, cx| go_to(Scope::Home, cx)),
            );
            if !projects.is_empty() {
                menu = menu.separator().label(t("sidebar.projects", "Projects"));
            }
            for (id, name) in &projects {
                let id = id.clone();
                menu = menu.item(
                    PopupMenuItem::new(name.clone())
                        .icon(IconName::FolderKanban)
                        .on_click(move |_, _, cx| go_to(Scope::Project(id.clone()), cx)),
                );
            }
            menu.separator().item(
                PopupMenuItem::new(t("projectTree.actions.newProject", "New project"))
                    .icon(IconName::Plus)
                    .on_click(|_, window, cx| crate::manage::new_project(window, cx)),
            )
        })
        .into_any_element()
}

/// The current project's environment picker: none, its environments, new, manage.
fn environment_select(model: &AppModel) -> Option<AnyElement> {
    let Scope::Project(project_id) = &model.scope else {
        return None;
    };
    let project = model.project(project_id)?;
    let active = project.active_environment_id.clone();
    let label = active
        .as_deref()
        .and_then(|id| project.environments.iter().find(|e| e.id == id))
        .map(|e| SharedString::from(e.name.clone()))
        .unwrap_or_else(|| t("environments.none", "No environment"));
    let environments: Vec<(String, String)> = project
        .environments
        .iter()
        .map(|e| (e.id.clone(), e.name.clone()))
        .collect();
    let project_id = project_id.clone();
    Some(
        Button::new("environment-select")
            .ghost()
            .small()
            .label(label)
            .icon(IconName::ChevronDown)
            .dropdown_menu(move |menu, _, _| {
                let none = project_id.clone();
                let mut menu = menu.item(
                    PopupMenuItem::new(t("environments.none", "No environment"))
                        .checked(active.is_none())
                        .on_click(move |_, _, cx| environments::set_active(none.clone(), None, cx)),
                );
                if !environments.is_empty() {
                    menu = menu.separator();
                }
                for (id, name) in &environments {
                    let (project, id) = (project_id.clone(), id.clone());
                    menu = menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(active.as_deref() == Some(id.as_str()))
                            .on_click(move |_, _, cx| {
                                environments::set_active(project.clone(), Some(id.clone()), cx)
                            }),
                    );
                }
                let (create, manage) = (project_id.clone(), project_id.clone());
                menu.separator()
                    .item(
                        PopupMenuItem::new(t("environments.select.new", "New environment…"))
                            .icon(IconName::Plus)
                            .on_click(move |_, window, cx| {
                                let project = create.clone();
                                environments::new_environment(
                                    project.clone(),
                                    move |id, cx| {
                                        environments::set_active(project.clone(), Some(id), cx)
                                    },
                                    window,
                                    cx,
                                )
                            }),
                    )
                    .item(
                        PopupMenuItem::new(t("environments.select.manage", "Manage environments…"))
                            .icon(IconName::Settings)
                            .on_click(move |_, _, cx| {
                                Workspace::global(cx).update(cx, |w, cx| {
                                    w.navigate(Route::Project(manage.clone()), cx);
                                    w.show_environments = true;
                                })
                            }),
                    )
            })
            .into_any_element(),
    )
}

/// Selects a scope and shows its dashboard.
pub(super) fn go_to(scope: Scope, cx: &mut gpui_kit::App) {
    let route = dashboard_route(&scope);
    AppModel::global(cx).update(cx, |m, cx| m.set_scope(scope, cx));
    Workspace::global(cx).update(cx, |w, cx| w.navigate(route, cx));
}

/// The page a scope's dashboard is on.
pub(super) fn dashboard_route(scope: &Scope) -> Route {
    match scope {
        Scope::Home => Route::Home,
        Scope::Project(id) => Route::Project(id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};

    use super::{Route, dashboard_route};
    use crate::backend::Backend;
    use crate::model::{AppModel, Scope};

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

    #[test]
    fn a_scope_leads_to_its_dashboard() {
        assert_eq!(dashboard_route(&Scope::Home), Route::Home);
        assert_eq!(
            dashboard_route(&Scope::Project("p1".into())),
            Route::Project("p1".into())
        );
    }

    #[gpui_kit::test]
    fn the_scope_menu_works_with_the_keyboard(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let shop = backend.store.create_project("Shop").unwrap();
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
        settle(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).config.is_some())
        });
        let handle = cx.add_window(|window, cx| {
            let shell = cx.new(|cx| crate::shell::Shell::new(window, cx));
            Root::new(shell, window, cx)
        });
        let window: gpui_kit::AnyWindowHandle = handle.into();
        // The menu opened in the full window moves and picks with the keyboard alone.
        cx.update_window(window, |_, window, cx| window.click("scope-select", cx))
            .unwrap();
        cx.run_until_parked();
        for key in ["down", "down", "enter"] {
            cx.update_window(window, |_, window, cx| window.press(key, cx))
                .unwrap();
            cx.run_until_parked();
        }
        let scope = cx.read(|cx| AppModel::global(cx).read(cx).scope.clone());
        assert_eq!(scope, Scope::Project(shop.id));
    }
}
