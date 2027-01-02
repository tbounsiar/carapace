//! Environments of a project: the dialog that creates, edits or duplicates one, its delete
//! confirmation, and the active environment.

use std::rc::Rc;

use carapace_core::config::{Environment, EnvironmentKind};
use carapace_core::edit;
use carapace_core::error::CommandError;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window, div,
};

use super::form_dialog::{self, Closer};
use super::name_dialog::submit_on_enter;
use super::{apply, call, notify_error, validate};
use crate::backend::BackendExt;
use crate::i18n::{error_text, t, tf};
use crate::model::AppModel;
use crate::ui::{Answers as _, choice};

pub const KINDS: [EnvironmentKind; 4] = [
    EnvironmentKind::Production,
    EnvironmentKind::Staging,
    EnvironmentKind::Development,
    EnvironmentKind::Other,
];

pub fn kind_label(kind: EnvironmentKind) -> SharedString {
    match kind {
        EnvironmentKind::Production => t("environments.kind.production", "Production"),
        EnvironmentKind::Staging => t("environments.kind.staging", "Staging"),
        EnvironmentKind::Development => t("environments.kind.development", "Development"),
        EnvironmentKind::Other => t("environments.kind.other", "Other"),
    }
}

/// Gets the id of the environment the dialog saved.
type Created = Rc<dyn Fn(String, &mut App)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Create,
    Edit,
    Duplicate,
}

struct EnvironmentForm {
    name: Entity<InputState>,
    kind: EnvironmentKind,
    project: String,
    error: Option<SharedString>,
    busy: bool,
}

impl EnvironmentForm {
    fn failed(&mut self, error: &CommandError, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = Some(match error.code {
            "conflict" | "already_exists" => tf(
                "environments.dialog.nameTaken",
                "An environment with this name already exists in {project}.",
                &[("project", &self.project)],
            ),
            _ => error_text(error),
        });
        cx.notify();
    }
}

impl Render for EnvironmentForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let this = cx.entity().downgrade();
        let selected = KINDS.iter().position(|k| *k == self.kind);
        let mut name = field()
            .label(t("environments.dialog.name", "Name"))
            .required(true)
            .child(Input::new(&self.name));
        if let Some(error) = &self.error {
            name = name.error(error.clone());
        }
        let mut kind = field()
            .label(t("environments.dialog.kind", "Kind"))
            .child(choice(
                RadioGroup::vertical("environment-kind")
                    .children(KINDS.iter().map(|k| {
                        Radio::new(SharedString::from(format!("kind-{k:?}"))).label(kind_label(*k))
                    }))
                    .selected_index(selected)
                    .on_change(move |ix, _, cx| {
                        let _ = this.update(cx, |f, cx| {
                            f.kind = KINDS[*ix];
                            cx.notify();
                        });
                    }),
            ));
        if self.kind == EnvironmentKind::Production {
            kind = kind.child(div().text_xs().text_color(muted).child(t(
                "environments.dialog.productionNote",
                "Production: shown in red with a shield on tabs and in the selector.",
            )));
        }
        v_form().child(name).child(kind)
    }
}

fn project_of(project_id: &str, cx: &App) -> Option<(String, Vec<Environment>)> {
    let model = AppModel::global(cx).read(cx);
    let p = model.project(project_id)?;
    Some((p.name.clone(), p.environments.clone()))
}

fn open(
    mode: Mode,
    project_id: String,
    source: Option<Environment>,
    then: Created,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((project, _)) = project_of(&project_id, cx) else {
        return;
    };
    let source_name = source.as_ref().map(|e| e.name.clone()).unwrap_or_default();
    let initial = match mode {
        Mode::Create => String::new(),
        Mode::Edit => source_name.clone(),
        Mode::Duplicate => tf(
            "environments.dialog.copyName",
            "{name} copy",
            &[("name", &source_name)],
        )
        .to_string(),
    };
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(initial)
            .placeholder(t("environments.dialog.placeholder", "Staging"))
    });
    let form = cx.new(|cx| {
        cx.subscribe(
            &input,
            |f: &mut EnvironmentForm, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event
                    && f.error.take().is_some()
                {
                    cx.notify();
                }
            },
        )
        .detach();
        EnvironmentForm {
            name: input.clone(),
            kind: source.as_ref().map_or(EnvironmentKind::Other, |e| e.kind),
            project,
            error: None,
            busy: false,
        }
    });
    let source_id = source.map(|e| e.id);
    let submit: form_dialog::Submit = {
        let form = form.clone();
        Rc::new(move |closer: &Closer, cx: &mut App| {
            let Some((name, kind)) = form.update(cx, |f, cx| {
                if f.busy {
                    return None;
                }
                let label = t("environments.dialog.name", "Name");
                let value = f.name.read(cx).value().to_string();
                if let Err(message) = validate::name(&label, &value) {
                    f.error = Some(message);
                    cx.notify();
                    return None;
                }
                f.busy = true;
                Some((value.trim().to_owned(), f.kind))
            }) else {
                return;
            };
            let backend = cx.backend();
            let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
            let (project_id, source_id) = (project_id.clone(), source_id.clone());
            let (form, closer, then) = (form.clone(), closer.clone(), then.clone());
            call(
                async move {
                    let source = source_id.as_deref().unwrap_or_default();
                    match mode {
                        Mode::Create => edit::create_environment(&store, &project_id, &name, kind),
                        Mode::Edit => edit::update_environment(
                            &store,
                            &secrets,
                            &project_id,
                            source,
                            &name,
                            kind,
                        ),
                        Mode::Duplicate => {
                            edit::duplicate_environment(&store, &project_id, source, &name, kind)
                        }
                    }
                    .map(|e| e.id)
                },
                move |result, cx| match result {
                    Ok(id) => {
                        closer.close(cx);
                        then(id, cx);
                    }
                    Err(e) => form.update(cx, |f, cx| f.failed(&e, cx)),
                },
                cx,
            );
        })
    };
    let (title, submit_label) = match mode {
        Mode::Create => (
            t("environments.dialog.title.create", "New environment"),
            t("environments.dialog.submit.create", "Create"),
        ),
        Mode::Edit => (
            t("environments.dialog.title.edit", "Edit environment"),
            t("environments.dialog.submit.edit", "Save"),
        ),
        Mode::Duplicate => (
            tf(
                "environments.dialog.title.duplicate",
                "Duplicate {name}",
                &[("name", &source_name)],
            ),
            t("environments.dialog.submit.duplicate", "Duplicate"),
        ),
    };
    let focus = input.focus_handle(cx);
    let closer = form_dialog::open(
        form_dialog::Spec {
            title,
            submit_label,
            danger: false,
        },
        form,
        focus,
        submit.clone(),
        window,
        cx,
    );
    submit_on_enter(&input, closer, submit, cx);
}

/// `then` gets the id of the new environment.
pub fn new_environment(
    project_id: String,
    then: impl Fn(String, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    open(Mode::Create, project_id, None, Rc::new(then), window, cx);
}

fn find(project_id: &str, environment_id: &str, cx: &App) -> Option<Environment> {
    project_of(project_id, cx)?
        .1
        .into_iter()
        .find(|e| e.id == environment_id)
}

pub fn edit_environment(
    project_id: String,
    environment_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(env) = find(&project_id, &environment_id, cx) else {
        return;
    };
    open(
        Mode::Edit,
        project_id,
        Some(env),
        Rc::new(|_, _| {}),
        window,
        cx,
    );
}

/// `then` gets the id of the copy.
pub fn duplicate_environment(
    project_id: String,
    environment_id: String,
    then: impl Fn(String, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(env) = find(&project_id, &environment_id, cx) else {
        return;
    };
    open(
        Mode::Duplicate,
        project_id,
        Some(env),
        Rc::new(then),
        window,
        cx,
    );
}

pub fn delete_environment(
    project_id: String,
    environment_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(env) = find(&project_id, &environment_id, cx) else {
        return;
    };
    let affected: Vec<_> = crate::external::EditedFiles::global(cx)
        .map(|e| {
            e.read(cx)
                .files
                .iter()
                .filter(|f| f.environment_id.as_deref() == Some(environment_id.as_str()))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let content = if env.variables.is_empty() {
        tf(
            "environments.delete.empty",
            "“{name}” will be deleted, with the passwords saved for it. This cannot be undone.",
            &[("name", &env.name)],
        )
    } else {
        tf(
            "environments.delete.content",
            "“{name}” and its {count, plural, one {# variable} other {# variables}} will be deleted, with its secret values and the passwords saved for it. This cannot be undone.",
            &[
                ("name", &env.name),
                ("count", &env.variables.len().to_string()),
            ],
        )
    };
    let mut content = content.to_string();
    content.push_str(&crate::external::view::delete_lines(&affected));
    let content = SharedString::from(content);
    let ids = Rc::new((project_id, environment_id));
    window.open_alert_dialog(cx, move |alert, _, _| {
        let ids = ids.clone();
        alert
            .title(t("environments.delete.label", "Delete environment?"))
            .description(content.clone())
            .answers(
                t("common.cancel", "Cancel"),
                t("common.delete", "Delete"),
                ButtonVariant::Danger,
                move |_, cx| {
                    let backend = cx.backend();
                    let (store, secrets, ssh, edits) = (
                        backend.store.clone(),
                        backend.secrets.clone(),
                        backend.ssh.clone(),
                        backend.edits.clone(),
                    );
                    let (project, env) = (ids.0.clone(), ids.1.clone());
                    apply(
                        t("environments.delete.failed", "Environment not deleted"),
                        async move {
                            edit::delete_environment(
                                &store,
                                &secrets,
                                &ssh,
                                Some(&edits),
                                &project,
                                &env,
                            )
                            .await
                        },
                        cx,
                    );
                    true
                },
            )
    });
}

/// `environment_id` `None` is "no environment".
pub fn set_active(project_id: String, environment_id: Option<String>, cx: &mut App) {
    let store = cx.backend().store.clone();
    call(
        async move { edit::set_active_environment(&store, &project_id, environment_id.as_deref()) },
        |result, cx| {
            if let Err(e) = result {
                notify_error(
                    t("environments.select.notChanged", "Environment not changed"),
                    &e,
                    cx,
                );
            }
        },
        cx,
    );
}
