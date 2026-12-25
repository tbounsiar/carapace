//! A project's page: its name and actions, then three tabs. Hosts and Requests show the views
//! the shell passes in; Variables shows one layer at a time: the project's own variables or one environment's,
//! with the environment actions.

use carapace_core::config::{EnvironmentKind, VariableScope};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyView, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use super::environments::{self, kind_label};
use super::variables::VariablesEditor;
use crate::i18n::{t, tf};
use crate::model::AppModel;
use crate::ui::EmptyState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Hosts,
    Variables,
    Requests,
}

/// The variables layer shown: the project's (`None`) or an environment's.
type Layer = Option<String>;

pub struct ProjectPage {
    project_id: String,
    hosts: AnyView,
    requests: AnyView,
    section: Section,
    layer: Layer,
    /// One editor per layer shown, so switching layers keeps unsaved edits.
    editors: Vec<Entity<VariablesEditor>>,
    model: Entity<AppModel>,
}

impl ProjectPage {
    pub fn new(
        project_id: String,
        hosts: AnyView,
        requests: AnyView,
        cx: &mut Context<Self>,
    ) -> Self {
        let model = AppModel::global(cx);
        cx.observe(&model, |this: &mut Self, model, cx| {
            // A deleted environment falls back to the project layer.
            let project = model.read(cx).project(&this.project_id);
            let exists = |env: &str| project.is_some_and(|p| p.environment(env).is_some());
            if this.layer.as_deref().is_some_and(|env| !exists(env)) {
                this.layer = None;
            }
            // A deleted project takes its unsaved edits with it.
            this.editors.retain(|e| match e.read(cx).scope() {
                VariableScope::Environment { environment_id, .. } => exists(environment_id),
                _ => project.is_some(),
            });
            cx.notify();
        })
        .detach();
        Self {
            project_id,
            hosts,
            requests,
            section: Section::Hosts,
            layer: None,
            editors: Vec::new(),
            model,
        }
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    /// Shows the variables of `layer`.
    pub fn show_layer(&mut self, layer: Layer, cx: &mut Context<Self>) {
        self.section = Section::Variables;
        self.layer = layer;
        cx.notify();
    }

    /// Puts the focus on the value of variable `name` of the layer shown.
    pub fn focus_variable(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor(window, cx)
            .update(cx, |editor, cx| editor.focus_value(name, window, cx));
    }

    /// Whether a variables layer of the page holds unsaved changes.
    pub fn is_dirty(&self, cx: &gpui_kit::App) -> bool {
        self.editors.iter().any(|e| e.read(cx).is_dirty(cx))
    }

    fn scope(&self) -> VariableScope {
        match &self.layer {
            None => VariableScope::Project {
                project_id: self.project_id.clone(),
            },
            Some(env) => VariableScope::Environment {
                project_id: self.project_id.clone(),
                environment_id: env.clone(),
            },
        }
    }

    fn editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<VariablesEditor> {
        let scope = self.scope();
        if let Some(editor) = self.editors.iter().find(|e| *e.read(cx).scope() == scope) {
            return editor.clone();
        }
        // Editors left without changes are read again from the file next time.
        self.editors.retain(|e| e.read(cx).is_dirty(cx));
        let editor = cx.new(|cx| VariablesEditor::new(scope, window, cx));
        self.editors.push(editor.clone());
        editor
    }

    fn header(&self, name: &str) -> gpui_kit::AnyElement {
        let id = self.project_id.clone();
        let (new_host, new_request, menu_id) = (id.clone(), id.clone(), id);
        h_flex()
            .justify_between()
            .items_center()
            .child(div().text_xl().font_semibold().child(name.to_owned()))
            .child(
                h_flex()
                    .gap_2()
                    .when(self.section == Section::Hosts, |row| {
                        row.child(
                            Button::new("project-new-host")
                                .primary()
                                .small()
                                .icon(IconName::Plus)
                                .label(t("projectHome.newHost", "New host"))
                                .on_click(move |_, window, cx| {
                                    super::new_host(Some(new_host.clone()), None, window, cx)
                                }),
                        )
                    })
                    .when(self.section == Section::Requests, |row| {
                        row.child(
                            Button::new("project-new-request")
                                .primary()
                                .small()
                                .icon(IconName::Plus)
                                .label(t("requests.new", "New request"))
                                .on_click(move |_, window, cx| {
                                    crate::http::new_request(
                                        Some(new_request.clone()),
                                        None,
                                        window,
                                        cx,
                                    )
                                }),
                        )
                    })
                    .child(
                        Button::new("project-actions")
                            .ghost()
                            .small()
                            .icon(IconName::Ellipsis)
                            .tooltip(t("projectHome.actions", "Project actions"))
                            .dropdown_menu(move |menu, _, _| {
                                let (coll, rename, delete) =
                                    (menu_id.clone(), menu_id.clone(), menu_id.clone());
                                menu.item(crate::http::new_request_item(
                                    Some(menu_id.clone()),
                                    None,
                                ))
                                .item(crate::http::import_curl_item(Some(menu_id.clone()), None))
                                .item(crate::http::import_postman_item(
                                    Some(menu_id.clone()),
                                    None,
                                ))
                                .item(
                                    PopupMenuItem::new(t(
                                        "projectHome.menu.newCollection",
                                        "New collection",
                                    ))
                                    .icon(IconName::FolderPlus)
                                    .on_click(
                                        move |_, window, cx| {
                                            super::new_collection(
                                                Some(coll.clone()),
                                                None,
                                                window,
                                                cx,
                                            )
                                        },
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(t(
                                        "projectTree.actions.renameProject",
                                        "Rename project",
                                    ))
                                    .icon(IconName::Pencil)
                                    .on_click(
                                        move |_, window, cx| {
                                            super::rename_project(rename.clone(), window, cx)
                                        },
                                    ),
                                )
                                .separator()
                                .item(
                                    PopupMenuItem::new(t("common.delete", "Delete"))
                                        .icon(IconName::Trash)
                                        .on_click(move |_, window, cx| {
                                            super::delete_project(delete.clone(), window, cx)
                                        }),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn variables(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let Some(project) = model.project(&self.project_id) else {
            return div().into_any_element();
        };
        let envs: Vec<(String, String, EnvironmentKind)> = project
            .environments
            .iter()
            .map(|e| (e.id.clone(), e.name.clone(), e.kind))
            .collect();
        let active = project.active_environment_id.clone();
        let project_name = project.name.clone();
        let muted = cx.theme().muted_foreground;
        let selected = match &self.layer {
            None => 0,
            Some(id) => envs.iter().position(|e| &e.0 == id).map_or(0, |i| i + 1),
        };
        let this = cx.entity().downgrade();
        let pick = this.clone();
        let ids: Vec<Option<String>> = std::iter::once(None)
            .chain(envs.iter().map(|e| Some(e.0.clone())))
            .collect();
        let mut tabs = TabBar::new("variable-layers")
            .underline()
            .child(Tab::new().label(t("variables.layers.project", "Project")));
        for (id, name, kind) in &envs {
            let label = if active.as_deref() == Some(id.as_str()) {
                format!(
                    "{name} · {}",
                    t("variables.layers.active", "Active").to_lowercase()
                )
            } else {
                name.clone()
            };
            let tab = Tab::new().label(label);
            tabs = tabs.child(if *kind == EnvironmentKind::Production {
                tab.prefix(Icon::new(IconName::TriangleAlert).small())
            } else {
                tab
            });
        }
        tabs = tabs.selected_index(selected).on_click(move |ix, _, cx| {
            let layer = ids.get(*ix).cloned().flatten();
            let _ = pick.update(cx, |p, cx| p.show_layer(layer, cx));
        });
        let new_env = {
            let (id, this) = (self.project_id.clone(), this.clone());
            Button::new("environment-new")
                .ghost()
                .small()
                .icon(IconName::Plus)
                .label(t("variables.layers.newEnvironment", "New environment"))
                .on_click(move |_, window, cx| {
                    let this = this.clone();
                    environments::new_environment(
                        id.clone(),
                        move |env, cx| {
                            let _ = this.update(cx, |p, cx| p.show_layer(Some(env), cx));
                        },
                        window,
                        cx,
                    )
                })
        };
        let (title, subtitle) = match self
            .layer
            .as_ref()
            .and_then(|l| envs.iter().find(|e| &e.0 == l))
        {
            None => (
                t("variables.layers.projectTitle", "Project variables"),
                tf(
                    "variables.layers.projectSubtitle",
                    "Used by every host and request of {project}. Environments can override them.",
                    &[("project", &project_name)],
                ),
            ),
            Some((_, name, kind)) => (
                tf(
                    "variables.layers.envSection",
                    "{name} variables",
                    &[("name", name)],
                ),
                SharedString::from(format!(
                    "{} · {}",
                    kind_label(*kind),
                    tf(
                        "variables.layers.envSubtitle",
                        "Values here win over project and global variables for every host and request when {name} is active.",
                        &[("name", name)],
                    )
                )),
            ),
        };
        let env_actions = self.layer.clone().map(|env| {
            let project = self.project_id.clone();
            let is_active = active.as_deref() == Some(env.as_str());
            let this = this.clone();
            h_flex()
                .gap_2()
                .when(!is_active, |d| {
                    let (project, env) = (project.clone(), env.clone());
                    d.child(
                        Button::new("environment-activate")
                            .small()
                            .label(t("variables.layers.makeActive", "Make active"))
                            .on_click(move |_, _, cx| {
                                environments::set_active(project.clone(), Some(env.clone()), cx)
                            }),
                    )
                })
                .child(
                    Button::new("environment-menu")
                        .ghost()
                        .small()
                        .icon(IconName::Ellipsis)
                        .dropdown_menu(move |menu, _, _| {
                            let (p1, e1) = (project.clone(), env.clone());
                            let (p2, e2, this) = (project.clone(), env.clone(), this.clone());
                            let (p3, e3) = (project.clone(), env.clone());
                            menu.item(
                                PopupMenuItem::new(t("variables.layers.edit", "Edit…")).on_click(
                                    move |_, window, cx| {
                                        environments::edit_environment(
                                            p1.clone(),
                                            e1.clone(),
                                            window,
                                            cx,
                                        )
                                    },
                                ),
                            )
                            .item(
                                PopupMenuItem::new(t("variables.layers.duplicate", "Duplicate…"))
                                    .on_click(move |_, window, cx| {
                                        let this = this.clone();
                                        environments::duplicate_environment(
                                            p2.clone(),
                                            e2.clone(),
                                            move |copy, cx| {
                                                let _ = this.update(cx, |p, cx| {
                                                    p.show_layer(Some(copy), cx)
                                                });
                                            },
                                            window,
                                            cx,
                                        )
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new(t("variables.layers.delete", "Delete…"))
                                    .on_click(move |_, window, cx| {
                                        environments::delete_environment(
                                            p3.clone(),
                                            e3.clone(),
                                            window,
                                            cx,
                                        )
                                    }),
                            )
                        }),
                )
        });
        let editor = self.editor(window, cx);
        v_flex()
            .gap_4()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(tabs))
                    .child(new_env),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_start()
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_lg().font_semibold().child(title))
                            .child(div().text_sm().text_color(muted).child(subtitle)),
                    )
                    .children(env_actions),
            )
            .child(editor)
            .into_any_element()
    }
}

impl Render for ProjectPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(name) = self
            .model
            .read(cx)
            .project(&self.project_id)
            .map(|p| p.name.clone())
        else {
            return EmptyState::new(t("projectHome.notFound.title", "Project not found"))
                .icon(IconName::TriangleAlert)
                .description(t("projectHome.notFound.text", "It may have been deleted."))
                .size_full()
                .into_any_element();
        };
        let this = cx.entity().downgrade();
        let selected = match self.section {
            Section::Hosts => 0,
            Section::Requests => 1,
            Section::Variables => 2,
        };
        let tabs = TabBar::new("project-sections")
            .child(Tab::new().label(t("projectHome.hosts", "Hosts")))
            .child(Tab::new().label(t("requests.dashboard.tab", "Requests")))
            .child(Tab::new().label(t("projectHome.variables", "Variables")))
            .selected_index(selected)
            .on_click(move |ix, _, cx| {
                let _ = this.update(cx, |p, cx| {
                    p.section = match *ix {
                        1 => Section::Requests,
                        2 => Section::Variables,
                        _ => Section::Hosts,
                    };
                    cx.notify();
                });
            });
        let header = self.header(&name);
        let body = match self.section {
            Section::Hosts => div()
                .flex_1()
                .min_h_0()
                .child(self.hosts.clone())
                .into_any_element(),
            Section::Variables => div()
                .id("project-variables")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(div().px_6().pb_6().child(self.variables(window, cx)))
                .into_any_element(),
            Section::Requests => div()
                .flex_1()
                .min_h_0()
                .child(self.requests.clone())
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .px_6()
                    .pt_6()
                    .gap_3()
                    .child(header)
                    .child(tabs.small()),
            )
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
impl ProjectPage {
    pub fn editor_for_tests(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<VariablesEditor> {
        self.editor(window, cx)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{TestAppContext, VisualTestContext};

    use super::*;
    use crate::backend::Backend;
    use crate::manage::variables::OpenEditors;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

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
    fn unsaved_variables_survive_a_layer_switch(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let shop = backend.store.create_project("Shop").unwrap();
        let dev = backend
            .store
            .create_environment(&shop.id, "Dev", EnvironmentKind::Development)
            .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
        });
        let (page, cx) = cx.add_window_view(|_, cx| {
            let blank: AnyView = cx.new(|_| Blank).into();
            ProjectPage::new(shop.id.clone(), blank.clone(), blank, cx)
        });
        wait(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).project(&shop.id).is_some())
        });
        let editor = cx.update(|window, cx| page.update(cx, |p, cx| p.editor(window, cx)));
        wait(cx, |cx| !editor.read_with(cx, |e, _| e.is_loading()));
        cx.update(|window, cx| {
            editor.update(cx, |e, cx| e.add_named_for_tests("region", window, cx))
        });

        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.show_layer(Some(dev.id.clone()), cx);
                p.editor(window, cx);
                p.show_layer(None, cx);
            })
        });
        let back = cx.update(|window, cx| page.update(cx, |p, cx| p.editor(window, cx)));
        assert_eq!(back, editor, "the same editor, with its unsaved row");
        back.read_with(cx, |e, cx| assert!(e.is_dirty(cx)));
    }

    #[gpui_kit::test]
    fn a_deleted_project_drops_its_unsaved_variables(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        let shop = backend.store.create_project("Shop").unwrap();
        let store = backend.store.clone();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
        });
        let (page, cx) = cx.add_window_view(|_, cx| {
            let blank: AnyView = cx.new(|_| Blank).into();
            ProjectPage::new(shop.id.clone(), blank.clone(), blank, cx)
        });
        wait(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).project(&shop.id).is_some())
        });
        let editor = cx.update(|window, cx| page.update(cx, |p, cx| p.editor(window, cx)));
        wait(cx, |cx| !editor.read_with(cx, |e, _| e.is_loading()));
        cx.update(|window, cx| {
            editor.update(cx, |e, cx| e.add_named_for_tests("region", window, cx))
        });
        page.read_with(cx, |p, cx| assert!(p.is_dirty(cx)));
        drop(editor);

        store.delete_project(&shop.id).unwrap();
        cx.update(|_, cx| AppModel::global(cx).update(cx, |m, cx| m.reload(cx)));
        wait(cx, |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).project(&shop.id).is_none())
        });
        page.read_with(cx, |p, cx| assert!(!p.is_dirty(cx)));
        cx.read(|cx| assert!(OpenEditors::dirty(cx).is_empty()));
    }
}
