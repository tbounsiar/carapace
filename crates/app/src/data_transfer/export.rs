//! The export dialog: what to export, then the save dialog.

use std::time::SystemTime;

use carapace_core::config::Node;
use carapace_core::data_transfer::ops::{self, DataScope};
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};

use super::{notify_error, pick_save};
use crate::backend::{BackendExt, VERSION};
use crate::i18n::{t, tf};
use crate::model::AppModel;
use crate::ui::{DialogButtons, OnEnter as _, notify};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    All,
    Home,
    Project,
}

pub struct ExportView {
    choice: Choice,
    project: Option<String>,
    include_shared: bool,
}

impl ExportView {
    /// Whether the file will hold commands, written as typed.
    fn holds_commands(&self, cx: &App) -> bool {
        let Some(scope) = self.scope() else {
            return false;
        };
        let model = AppModel::global(cx).read(cx);
        model.config.as_ref().is_some_and(|config| {
            config
                .nodes
                .iter()
                .filter_map(Node::as_command)
                .any(|c| match &scope {
                    DataScope::All => true,
                    DataScope::Home => c.project_id.is_none(),
                    DataScope::Project { project_id } => c.project_id.as_ref() == Some(project_id),
                })
        })
    }

    fn scope(&self) -> Option<DataScope> {
        Some(match self.choice {
            Choice::All => DataScope::All,
            Choice::Home => DataScope::Home,
            Choice::Project => DataScope::Project {
                project_id: self.project.clone()?,
            },
        })
    }
}

impl Render for ExportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let projects: Vec<(String, String)> = AppModel::global(cx)
            .read(cx)
            .projects()
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let choices = [
            (
                Choice::All,
                t("dataTransfer.export.all", "Everything"),
                t(
                    "dataTransfer.export.allNote",
                    "Projects, Home, global variables, SSH keys",
                ),
            ),
            (
                Choice::Home,
                t("dataTransfer.export.home", "Home"),
                t(
                    "dataTransfer.export.homeNote",
                    "Hosts outside projects, global variables, SSH keys",
                ),
            ),
            (
                Choice::Project,
                t("dataTransfer.export.project", "A project"),
                if projects.is_empty() {
                    t("dataTransfer.export.noProjects", "No projects yet")
                } else {
                    t(
                        "dataTransfer.export.projectNote",
                        "One project with its variables",
                    )
                },
            ),
        ];
        let selected = choices.iter().position(|(c, _, _)| *c == self.choice);
        let scope = RadioGroup::vertical("export-scope")
            .selected_index(selected)
            .children(choices.iter().map(|(c, label, note)| {
                Radio::new(format!("export-{c:?}"))
                    .label(format!("{label} — {note}"))
                    .disabled(*c == Choice::Project && projects.is_empty())
            }))
            .on_click(cx.listener(|this, index: &usize, _, cx| {
                this.choice = [Choice::All, Choice::Home, Choice::Project][*index];
                cx.notify();
            }));
        let mut body = v_flex()
            .gap_3()
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(t("dataTransfer.export.legend", "What to export")),
            )
            .child(scope);
        if self.choice == Choice::Project {
            if self.project.is_none() {
                self.project = projects.first().map(|(id, _)| id.clone());
            }
            let index = projects
                .iter()
                .position(|(id, _)| Some(id) == self.project.as_ref());
            let ids: Vec<String> = projects.iter().map(|(id, _)| id.clone()).collect();
            body = body
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(t("dataTransfer.export.projectLabel", "Project")),
                )
                .child(
                    RadioGroup::vertical("export-project")
                        .selected_index(index)
                        .children(projects.iter().map(|(id, name)| {
                            Radio::new(format!("export-p-{id}")).label(name.clone())
                        }))
                        .on_click(cx.listener(move |this, index: &usize, _, cx| {
                            this.project = ids.get(*index).cloned();
                            cx.notify();
                        })),
                )
                .child(
                    Checkbox::new("export-include-shared")
                        .self_start()
                        .checked(self.include_shared)
                        .label(t(
                            "dataTransfer.export.includeShared",
                            "Include the global variables and SSH keys its hosts use",
                        ))
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.include_shared = *checked;
                            cx.notify();
                        })),
                );
        }
        body.child(
            Alert::info(
                "export-not-included",
                t(
                    "dataTransfer.export.notIncludedText",
                    "Passwords and passphrases (saved ones included), secret variable values and key files. Secret variables are exported by name: set their values after importing. The file lists your hosts and user names; share it only with people who may see them.",
                ),
            )
            .title(t("dataTransfer.export.notIncluded", "Not included")),
        )
        .when(self.holds_commands(cx), |body| {
            body.child(Alert::warning(
                "export-commands",
                t(
                    "dataTransfer.export.commandsNote",
                    "Commands are exported as you wrote them. Check that none contains a password.",
                ),
            ))
        })
    }
}

fn run_export(scope: DataScope, include_shared: bool, window: &mut Window, cx: &mut App) {
    let store = cx.backend().store.clone();
    let name = match ops::default_file_name(&store, &scope, SystemTime::now()) {
        Ok(name) => name,
        Err(e) => {
            notify_error(t("dataTransfer.export.error", "File not saved"), &e, cx);
            return;
        }
    };
    window.close_dialog(cx);
    pick_save(
        name,
        move |path, cx| {
            let Some(path) = path else {
                return;
            };
            let run = cx
                .backend()
                .blocking(move || ops::export_to(&store, &scope, include_shared, VERSION, path));
            cx.spawn(async move |cx| {
                let result = run.await;
                cx.update(|cx| match result {
                    Some(Ok(done)) => notify(
                        Notification::success(tf(
                            "dataTransfer.export.toast",
                            "Exported to {file}",
                            &[("file", &done.file_name)],
                        )),
                        cx,
                    ),
                    Some(Err(e)) => {
                        notify_error(t("dataTransfer.export.error", "File not saved"), &e, cx)
                    }
                    None => {}
                });
            })
            .detach();
        },
        cx,
    );
}

/// Opens the export dialog; `project` preselects that project.
pub fn open(project: Option<String>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| ExportView {
        choice: if project.is_some() {
            Choice::Project
        } else {
            Choice::All
        },
        project,
        include_shared: false,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let submit = view.clone();
        dialog
            .title(t("dataTransfer.export.title", "Export data"))
            .w(px(560.))
            .on_enter(|_, _| true)
            .child(view.clone())
            .footer(
                DialogButtons::new()
                    .child(
                        Button::new("export-cancel")
                            .label(t("common.cancel", "Cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("export-submit")
                            .primary()
                            .label(t("dataTransfer.export.submit", "Export…"))
                            .on_click(move |_, window, cx| {
                                let (scope, shared) = {
                                    let v = submit.read(cx);
                                    (v.scope(), v.include_shared)
                                };
                                if let Some(scope) = scope {
                                    run_export(scope, shared, window, cx);
                                }
                            }),
                    ),
            )
    });
}
