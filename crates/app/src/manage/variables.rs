//! The variables of one scope (global, a project or one of its environments) as editable rows,
//! and the Global variables page around them.
//!
//! Secret values live in the keychain only. A stored value is read into its input only when the
//! eye is pressed, and dropped from the input when it is masked again unchanged; a changed value
//! travels to the core as a `SecretString`.

use carapace_core::config::{ConfigFile, Variable, VariableKind, VariableScope};
use carapace_core::edit::{self, VariableInput, VariableView};
use carapace_core::error::CommandError;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Global, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, WeakEntity, Window,
    div, prelude::FluentBuilder as _,
};
use secrecy::{ExposeSecret as _, SecretString};

use super::validate;
use crate::backend::BackendExt;
use crate::i18n::{error_text, t, tf};
use crate::model::{AppModel, ModelEvent};
use crate::shell::workspace::Workspace;

struct Row {
    id: usize,
    name: Entity<InputState>,
    kind: VariableKind,
    value: Entity<InputState>,
    /// Holds a newly typed secret value until it is saved; empty keeps the stored one.
    secret: Entity<InputState>,
    /// The name the row was loaded with, `None` for a new row.
    saved_name: Option<String>,
    /// The kind and plain value the row was loaded with.
    saved_kind: VariableKind,
    saved_value: String,
    /// Whether the keychain holds a value for `saved_name`.
    has_value: bool,
    /// The value read from the keychain by the eye, while it shows, to send only a changed one.
    loaded: Option<SecretString>,
    _watch: [Subscription; 3],
}

/// What a row checks to, read from its inputs.
#[derive(Debug, Default, PartialEq)]
pub struct RowCheck {
    pub name: Option<SharedString>,
    pub value: Option<SharedString>,
}

impl RowCheck {
    pub fn is_ok(&self) -> bool {
        self.name.is_none() && self.value.is_none()
    }
}

/// The checks of every row; names are compared with the other rows' names.
pub fn check_rows(rows: &[(String, VariableKind, usize)]) -> Vec<RowCheck> {
    rows.iter()
        .enumerate()
        .map(|(i, (name, kind, value_len))| {
            let others: Vec<&str> = rows
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, r)| r.0.as_str())
                .collect();
            let value = match kind {
                VariableKind::Plain => validate::plain_value_len(*value_len),
                VariableKind::Secret => validate::secret_value(*value_len),
            };
            RowCheck {
                name: validate::variable_name(name, &others).err(),
                value: value.err(),
            }
        })
        .collect()
}

pub struct VariablesEditor {
    scope: VariableScope,
    rows: Vec<Row>,
    next_id: usize,
    loading: bool,
    saving: bool,
    error: Option<SharedString>,
    /// Set by a save; "Saved" shows while nothing changed since.
    saved: bool,
    /// How many rows were loaded, to tell a removed row.
    loaded_rows: usize,
    task: Task<()>,
    /// The variable whose value takes the focus once the rows are loaded.
    wanted: Option<String>,
    /// The saved list the rows were made from.
    base: Vec<Variable>,
    /// The saved list is no longer `base` and the rows hold edits: saving would drop what was
    /// added elsewhere.
    changed_elsewhere: bool,
    /// The config changed during a load, which may have read it before.
    recheck: bool,
    _config: Subscription,
    /// The eye's read, apart from `task` so it never cancels a load or a save.
    read_task: Task<()>,
}

impl VariablesEditor {
    pub fn new(scope: VariableScope, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config = cx.subscribe_in(
            &AppModel::global(cx),
            window,
            |this: &mut Self, _, event: &ModelEvent, window, cx| {
                if let ModelEvent::ConfigChanged = event {
                    this.follow_config(window, cx);
                }
            },
        );
        let mut editor = Self {
            scope,
            rows: Vec::new(),
            next_id: 0,
            loading: true,
            saving: false,
            error: None,
            saved: false,
            loaded_rows: 0,
            task: Task::ready(()),
            wanted: None,
            base: Vec::new(),
            changed_elsewhere: false,
            recheck: false,
            _config: config,
            read_task: Task::ready(()),
        };
        editor.load(window, cx);
        OpenEditors::register(cx.entity().downgrade(), cx);
        editor
    }

    pub fn scope(&self) -> &VariableScope {
        &self.scope
    }

    /// Reads the scope's variables again, with whether the keychain holds each secret.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = cx.backend();
        let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
        let scope = self.scope.clone();
        let read = backend.blocking(move || {
            let view = edit::config_view(&store, &secrets)?;
            views_of(view, &scope)
        });
        self.loading = true;
        self.task = cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading = false;
                match result {
                    // Typed while the list was read.
                    Some(Ok(views)) if this.is_dirty(cx) => {
                        this.changed_elsewhere = list_of(&views) != this.base;
                    }
                    Some(Ok(views)) => {
                        this.set_rows(&views, window, cx);
                        this.error = None;
                        this.focus_wanted(window, cx);
                        this.wanted = None;
                    }
                    Some(Err(e)) => this.error = Some(error_text(&e)),
                    None => {}
                }
                if std::mem::take(&mut this.recheck) {
                    this.follow_config(window, cx);
                }
                cx.notify();
            });
        });
    }

    /// Follows a list saved elsewhere (an import, another view): reads it again when the rows
    /// hold no edits, else blocks the save until [`Self::reload`].
    fn follow_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.saving {
            self.recheck = true;
            return;
        }
        let model = AppModel::global(cx);
        let Some(saved) = model
            .read(cx)
            .config
            .as_ref()
            .and_then(|c| variables_of(c, &self.scope))
        else {
            return;
        };
        let differs = saved != self.base.as_slice();
        if differs && !self.is_dirty(cx) {
            self.saved = false;
            self.load(window, cx);
            return;
        }
        if self.changed_elsewhere != differs {
            self.changed_elsewhere = differs;
            cx.notify();
        }
    }

    /// Drops the edits and shows the saved list.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.rows.clear();
        self.loaded_rows = 0;
        self.base.clear();
        self.changed_elsewhere = false;
        self.load(window, cx);
        cx.notify();
    }

    /// Puts the focus on the value of variable `name`, reading the scope again when it has no
    /// such row yet. Unsaved edits stay as they are.
    pub fn focus_value(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.wanted = Some(name);
        if self.loading || self.focus_wanted(window, cx) {
            return;
        }
        if self.saving || self.is_dirty(cx) {
            self.wanted = None;
            Workspace::global(cx).update(cx, |w, cx| w.focus_page(cx));
            return;
        }
        self.load(window, cx);
    }

    /// Whether the wanted variable has a row, which then takes the focus.
    fn focus_wanted(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(row) = self
            .wanted
            .as_deref()
            .and_then(|name| self.rows.iter().find(|r| r.name.read(cx).value() == name))
        else {
            return false;
        };
        let input = match row.kind {
            VariableKind::Plain => row.value.clone(),
            VariableKind::Secret => row.secret.clone(),
        };
        self.wanted = None;
        // After the frame, which may still give the focus to the page.
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx))
        });
        true
    }

    fn set_rows(&mut self, views: &[VariableView], window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        self.loaded_rows = views.len();
        self.base = list_of(views);
        self.changed_elsewhere = false;
        for v in views {
            let row = self.new_row(Some(v), window, cx);
            self.rows.push(row);
        }
    }

    fn new_row(
        &mut self,
        view: Option<&VariableView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Row {
        self.next_id += 1;
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("variables.editor.namePlaceholder", "name"))
                .default_value(view.map(|v| v.name.clone()).unwrap_or_default())
        });
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("variables.editor.valuePlaceholder", "value"))
                .default_value(view.and_then(|v| v.value.clone()).unwrap_or_default())
        });
        let has_value = view.is_some_and(|v| v.has_value && v.kind == VariableKind::Secret);
        let secret = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(if has_value {
                    t("variables.editor.setReplace", "Set. Type to replace")
                } else {
                    t("variables.editor.notSet", "Not set")
                })
        });
        let edited =
            |this: &mut Self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>| {
                if let InputEvent::Change = event {
                    this.saved = false;
                    cx.notify();
                }
            };
        let watch = [
            cx.subscribe(&name, edited),
            cx.subscribe(&value, edited),
            cx.subscribe(&secret, edited),
        ];
        Row {
            id: self.next_id,
            name,
            kind: view.map_or(VariableKind::Plain, |v| v.kind),
            value,
            secret,
            saved_name: view.map(|v| v.name.clone()),
            saved_kind: view.map_or(VariableKind::Plain, |v| v.kind),
            saved_value: view.and_then(|v| v.value.clone()).unwrap_or_default(),
            has_value,
            loaded: None,
            _watch: watch,
        }
    }

    /// Shows or masks the secret of row `id`. Showing a stored value that is not in the input
    /// reads it from the keychain; masking it again unchanged empties the input.
    fn toggle_secret(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.iter_mut().find(|r| r.id == id) else {
            return;
        };
        let input = row.secret.clone();
        let masked = input.read(cx).presentation().is_masked();
        if !masked {
            let unchanged = row
                .loaded
                .as_ref()
                .is_some_and(|l| l.expose_secret() == input.read(cx).value().as_ref());
            if unchanged {
                row.loaded = None;
                self.quietly(&input, "", window, cx);
            }
            input.update(cx, |i, cx| i.set_masked(true, window, cx));
            return;
        }
        let stored_name = row.saved_name.clone().filter(|_| row.has_value);
        let Some(name) = stored_name.filter(|_| input.read(cx).value().is_empty()) else {
            input.update(cx, |i, cx| i.set_masked(false, window, cx));
            return;
        };
        let backend = cx.backend();
        let secrets = backend.secrets.clone();
        let scope = self.scope.clone();
        let read = backend.blocking(move || edit::secret_variable(&secrets, &scope, &name));
        self.read_task = cx.spawn_in(window, async move |this, cx| {
            let value = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(row) = this.rows.iter_mut().find(|r| r.id == id) else {
                    return;
                };
                match value {
                    Some(Ok(Some(value))) => {
                        let input = row.secret.clone();
                        let text = value.expose_secret().to_owned();
                        row.loaded = Some(value);
                        this.quietly(&input, &text, window, cx);
                        input.update(cx, |i, cx| i.set_masked(false, window, cx));
                    }
                    _ => {
                        this.error = Some(t(
                            "variables.editor.readFailed",
                            "Could not read this value from the system keychain.",
                        ))
                    }
                }
                cx.notify();
            });
        });
    }

    /// Sets `input` without counting it as an edit.
    fn quietly(
        &mut self,
        input: &Entity<InputState>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved;
        input.update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
        self.saved = saved;
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.new_row(None, window, cx);
        row.name.update(cx, |input, cx| input.focus(window, cx));
        self.rows.push(row);
        self.saved = false;
        cx.notify();
    }

    fn remove(&mut self, id: usize, cx: &mut Context<Self>) {
        self.rows.retain(|r| r.id != id);
        self.saved = false;
        cx.notify();
    }

    fn set_kind(&mut self, id: usize, kind: VariableKind, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == id) {
            row.kind = kind;
            self.saved = false;
            cx.notify();
        }
    }

    /// Whether a row was added, removed or edited since the last load or save. A secret shown
    /// with the eye and left as read is not a change.
    pub fn is_dirty(&self, cx: &App) -> bool {
        if self.loading {
            return false;
        }
        self.rows.len() != self.loaded_rows
            || self.rows.iter().any(|r| {
                let typed = r.secret.read(cx).value();
                let secret_changed = !typed.is_empty()
                    && r.loaded
                        .as_ref()
                        .is_none_or(|l| l.expose_secret() != typed.as_ref());
                r.saved_name.as_deref() != Some(r.name.read(cx).value().as_ref())
                    || r.kind != r.saved_kind
                    || (r.kind == VariableKind::Plain
                        && r.value.read(cx).value().as_ref() != r.saved_value)
                    || (r.kind == VariableKind::Secret && secret_changed)
            })
    }

    /// What the unsaved-changes questions call this editor: "Global variables",
    /// "Shop (Project variables)", "Shop (Dev)".
    pub fn label(&self, cx: &App) -> String {
        let model = AppModel::global(cx).read(cx);
        let project = |id: &str| {
            model
                .project(id)
                .map(|p| p.name.clone())
                .unwrap_or_default()
        };
        match &self.scope {
            VariableScope::Global => t("variables.page.globalTitle", "Global variables").into(),
            VariableScope::Project { project_id } => format!(
                "{} ({})",
                project(project_id),
                t("variables.page.projectSection", "Project variables")
            ),
            VariableScope::Environment {
                project_id,
                environment_id,
            } => {
                let env = model
                    .project(project_id)
                    .and_then(|p| p.environment(environment_id))
                    .map(|e| e.name.clone())
                    .unwrap_or_default();
                format!("{} ({env})", project(project_id))
            }
        }
    }

    fn checks(&self, cx: &Context<Self>) -> Vec<RowCheck> {
        let rows: Vec<(String, VariableKind, usize)> = self
            .rows
            .iter()
            .map(|r| {
                let len = match r.kind {
                    VariableKind::Plain => r.value.read(cx).value().chars().count(),
                    VariableKind::Secret => r.secret.read(cx).value().encode_utf16().count(),
                };
                (r.name.read(cx).value().to_string(), r.kind, len)
            })
            .collect();
        check_rows(&rows)
    }

    /// Saved secrets renamed without a new value: their stored value is dropped.
    fn renamed_secrets(&self, cx: &Context<Self>) -> Vec<String> {
        self.rows
            .iter()
            .filter(|r| r.kind == VariableKind::Secret && r.has_value)
            .filter(|r| r.secret.read(cx).value().is_empty())
            .filter_map(|r| {
                let name = r.name.read(cx).value().to_string();
                let old = r.saved_name.as_deref()?;
                (old != name).then(|| old.to_owned())
            })
            .collect()
    }

    fn inputs(&self, cx: &Context<Self>) -> Vec<VariableInput> {
        self.rows
            .iter()
            .map(|r| {
                let name = r.name.read(cx).value().to_string();
                match r.kind {
                    VariableKind::Plain => VariableInput {
                        name,
                        kind: VariableKind::Plain,
                        value: Some(r.value.read(cx).value().to_string()),
                        secret_value: None,
                    },
                    VariableKind::Secret => {
                        let typed = r.secret.read(cx).value();
                        // Unchanged and not renamed: the keychain keeps what it has.
                        let unchanged = r
                            .loaded
                            .as_ref()
                            .is_some_and(|l| l.expose_secret() == typed.as_ref())
                            && r.saved_name.as_deref() == Some(name.as_str());
                        VariableInput {
                            secret_value: (!typed.is_empty() && !unchanged)
                                .then(|| SecretString::from(typed.to_string())),
                            name,
                            kind: VariableKind::Secret,
                            value: None,
                        }
                    }
                }
            })
            .collect()
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving
            || self.loading
            || self.changed_elsewhere
            || !self.checks(cx).iter().all(RowCheck::is_ok)
        {
            return;
        }
        if !validate::variable_count(self.rows.len()) {
            return;
        }
        let inputs = self.inputs(cx);
        let backend = cx.backend();
        let (store, secrets, analytics) = (
            backend.store.clone(),
            backend.secrets.clone(),
            backend.analytics.clone(),
        );
        let scope = self.scope.clone();
        let base = self.base.clone();
        let given: Vec<Variable> = inputs
            .iter()
            .map(|i| Variable {
                name: i.name.clone(),
                kind: i.kind,
                value: i.value.clone(),
            })
            .collect();
        let save = backend.blocking(move || {
            let result =
                edit::set_variables_in(&store, &secrets, Some(&analytics), &scope, &base, inputs);
            // The keychain can fail once the list is written: a retry then starts from it.
            let written = result.is_err()
                && store
                    .snapshot()
                    .is_ok_and(|c| variables_of(&c, &scope) == Some(given.as_slice()));
            (result, written.then_some(given))
        });
        self.saving = true;
        self.error = None;
        cx.notify();
        self.task = cx.spawn_in(window, async move |this, cx| {
            let (result, written) = save.await.unwrap_or_else(|| {
                let stopped = CommandError::new("unknown", "the save stopped before it finished");
                (Err(stopped), None)
            });
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(views) => {
                        this.set_rows(&views, window, cx);
                        this.saved = true;
                        AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
                    }
                    // The list changed and the model does not know it yet.
                    Err(e) if e.code == "conflict" => {
                        this.changed_elsewhere = true;
                        AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
                    }
                    Err(e) => {
                        this.error = Some(error_text(&e));
                        if let Some(written) = written {
                            this.base = written;
                            AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
                        } else if this.recheck {
                            this.recheck = false;
                            this.follow_config(window, cx);
                        }
                    }
                }
                this.recheck = false;
                cx.notify();
            });
        });
    }

    fn render_row(
        &self,
        index: usize,
        check: &RowCheck,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row = &self.rows[index];
        let id = row.id;
        let danger = cx.theme().danger;
        let n = (index + 1).to_string();
        let value_input = match row.kind {
            VariableKind::Plain => Input::new(&row.value)
                .small()
                .aria_label(index_label(
                    "variables.editor.valueOf",
                    "Value of variable {index}",
                    &n,
                ))
                .into_any_element(),
            VariableKind::Secret => {
                let masked = row.secret.read(cx).presentation().is_masked();
                let eye = Button::new(("secret-eye", id))
                    .icon(if masked {
                        IconName::Eye
                    } else {
                        IconName::EyeOff
                    })
                    .accessibility_label(if masked {
                        t("variables.editor.showValue", "Show value")
                    } else {
                        t("variables.editor.hideValue", "Hide value")
                    })
                    .xsmall()
                    .ghost()
                    .tab_stop(false)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.toggle_secret(id, window, cx)),
                    );
                Input::new(&row.secret)
                    .small()
                    .aria_label(index_label(
                        "variables.editor.secretOf",
                        "Secret value of variable {index}",
                        &n,
                    ))
                    .suffix(eye)
                    .into_any_element()
            }
        };
        let kind_index = match row.kind {
            VariableKind::Plain => 0,
            VariableKind::Secret => 1,
        };
        let errors: Vec<SharedString> = [
            check.name.as_ref().map(|m| {
                tf(
                    "variables.editor.rowError",
                    "Row {row}, {field}: {message}",
                    &[
                        ("row", &n),
                        ("field", &t("variables.editor.fields.name", "name")),
                        ("message", m),
                    ],
                )
            }),
            check.value.as_ref().map(|m| {
                tf(
                    "variables.editor.rowError",
                    "Row {row}, {field}: {message}",
                    &[
                        ("row", &n),
                        ("field", &t("variables.editor.fields.value", "value")),
                        ("message", m),
                    ],
                )
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let entity = cx.entity().downgrade();
        let remove = entity.clone();
        v_flex()
            .id(("variable-row", id))
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().w_48().child(Input::new(&row.name).small().aria_label(
                        index_label("variables.editor.nameOf", "Name of variable {index}", &n),
                    )))
                    .child(
                        div().w_48().flex_none().child(
                            RadioGroup::horizontal(("variable-kind", id))
                                .child(
                                    Radio::new(("plain", id))
                                        .label(t("variables.editor.kinds.plain", "Plain")),
                                )
                                .child(
                                    Radio::new(("secret", id))
                                        .label(t("variables.editor.kinds.secret", "Secret")),
                                )
                                .selected_index(Some(kind_index))
                                .on_change(move |ix, _, cx| {
                                    let kind = if *ix == 1 {
                                        VariableKind::Secret
                                    } else {
                                        VariableKind::Plain
                                    };
                                    let _ =
                                        entity.update(cx, |this, cx| this.set_kind(id, kind, cx));
                                }),
                        ),
                    )
                    .child(div().flex_1().child(value_input))
                    .child(
                        Button::new(("variable-remove", id))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .tooltip(tf(
                                "variables.editor.removeRow",
                                "Remove variable {index}",
                                &[("index", &n)],
                            ))
                            .on_click(move |_, _, cx| {
                                let _ = remove.update(cx, |this, cx| this.remove(id, cx));
                            }),
                    ),
            )
            .children(
                errors
                    .into_iter()
                    .map(|e| div().text_xs().text_color(danger).child(e)),
            )
    }
}

/// An input's accessible name, e.g. "Name of variable 2".
fn index_label(key: &'static str, english: &'static str, index: &str) -> SharedString {
    tf(key, english, &[("index", index)])
}

/// Every variables editor alive, so quitting can ask about their unsaved changes.
#[derive(Default)]
pub struct OpenEditors(Vec<WeakEntity<VariablesEditor>>);

impl Global for OpenEditors {}

impl OpenEditors {
    fn register(editor: WeakEntity<VariablesEditor>, cx: &mut App) {
        let open = cx.default_global::<Self>();
        open.0.retain(|e| e.upgrade().is_some());
        open.0.push(editor);
    }

    /// The editors with unsaved changes.
    pub fn dirty(cx: &App) -> Vec<Entity<VariablesEditor>> {
        cx.try_global::<Self>()
            .map(|open| {
                open.0
                    .iter()
                    .filter_map(WeakEntity::upgrade)
                    .filter(|e| e.read(cx).is_dirty(cx))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The variables of `scope` in the saved config, `None` when the scope is gone.
fn variables_of<'a>(config: &'a ConfigFile, scope: &VariableScope) -> Option<&'a [Variable]> {
    match scope {
        VariableScope::Global => Some(&config.variables),
        VariableScope::Project { project_id } => {
            config.project(project_id).map(|p| p.variables.as_slice())
        }
        VariableScope::Environment {
            project_id,
            environment_id,
        } => config
            .project(project_id)?
            .environments
            .iter()
            .find(|e| &e.id == environment_id)
            .map(|e| e.variables.as_slice()),
    }
}

fn list_of(views: &[VariableView]) -> Vec<Variable> {
    views
        .iter()
        .map(|v| Variable {
            name: v.name.clone(),
            kind: v.kind,
            value: v.value.clone(),
        })
        .collect()
}

/// The variables of `scope` in a config view.
fn views_of(
    view: edit::ConfigView,
    scope: &VariableScope,
) -> Result<Vec<VariableView>, CommandError> {
    let missing = || CommandError::new("not_found", "this scope no longer exists");
    match scope {
        VariableScope::Global => Ok(view.variables),
        VariableScope::Project { project_id } => view
            .projects
            .into_iter()
            .find(|p| &p.id == project_id)
            .map(|p| p.variables)
            .ok_or_else(missing),
        VariableScope::Environment {
            project_id,
            environment_id,
        } => view
            .projects
            .into_iter()
            .find(|p| &p.id == project_id)
            .and_then(|p| p.environments.into_iter().find(|e| &e.id == environment_id))
            .map(|e| e.variables)
            .ok_or_else(missing),
    }
}

impl Render for VariablesEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger, warning) = (
            theme.muted_foreground,
            theme.danger,
            crate::theme::status_text(theme.warning, cx),
        );
        let checks = self.checks(cx);
        let valid = checks.iter().all(RowCheck::is_ok);
        let dirty = self.is_dirty(cx);
        let renamed = self.renamed_secrets(cx);
        let rows: Vec<_> = (0..self.rows.len())
            .map(|i| self.render_row(i, &checks[i], cx).into_any_element())
            .collect();
        let this = cx.entity().downgrade();
        let add = this.clone();
        let reload = this.clone();
        v_flex()
            .id("variables-editor")
            .gap_3()
            .when(!self.loading && self.rows.is_empty(), |d| {
                d.child(div().text_sm().text_color(muted).child(tf(
                    "variables.editor.empty",
                    "No variables yet. Add one to use it in host and request fields as {example} and in saved commands as {command}.",
                    &[
                        ("example", "${name}"),
                        ("command", &crate::commands::reference("name")),
                    ],
                )))
            })
            .when(!self.rows.is_empty(), |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(div().w_48().child(t("variables.editor.name", "Name")))
                        .child(div().w_48().child(t("variables.editor.type", "Type")))
                        .child(div().flex_1().child(t("variables.editor.value", "Value"))),
                )
            })
            .children(rows)
            .when(!renamed.is_empty(), |d| {
                d.child(div().text_sm().text_color(warning).child(tf(
                    "variables.editor.renameWarning",
                    "Renaming a secret drops its stored value: {names}. Type the value again or keep the old name.",
                    &[("names", &renamed.join(", "))],
                )))
            })
            .when_some(self.error.clone(), |d, e| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(danger)
                        .child(format!("{}: {e}", t("variables.editor.saveFailed", "Variables not saved"))),
                )
            })
            .when(self.changed_elsewhere, |d| {
                d.child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().min_w_0().text_sm().text_color(warning).child(t(
                            "variables.editor.changedElsewhere",
                            "These variables were changed elsewhere, for example by an import. Reload to see them; your unsaved changes here will be dropped.",
                        )))
                        .child(
                            Button::new("variables-reload")
                                .small()
                                .label(t("variables.editor.reload", "Reload"))
                                .on_click(move |_, window, cx| {
                                    let _ = reload.update(cx, |this, cx| this.reload(window, cx));
                                }),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("variable-add")
                            .small()
                            .icon(IconName::Plus)
                            .label(t("variables.editor.add", "Add variable"))
                            .disabled(!validate::variable_count(self.rows.len() + 1))
                            .on_click(move |_, window, cx| {
                                let _ = add.update(cx, |this, cx| this.add(window, cx));
                            }),
                    )
                    .child(
                        Button::new("variables-save")
                            .small()
                            .primary()
                            .label(t("common.save", "Save"))
                            .loading(self.saving)
                            .disabled(
                                !dirty
                                    || !valid
                                    || self.loading
                                    || self.saving
                                    || self.changed_elsewhere,
                            )
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| this.save(window, cx));
                            }),
                    )
                    .when(self.saved && !dirty, |d| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child(t("variables.editor.saved", "Saved")),
                        )
                    }),
            )
    }
}

/// The Global variables page.
pub struct GlobalVariablesPage {
    editor: Entity<VariablesEditor>,
}

impl GlobalVariablesPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            editor: cx.new(|cx| VariablesEditor::new(VariableScope::Global, window, cx)),
        }
    }

    pub fn focus_variable(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.focus_value(name, window, cx));
    }
}

impl Render for GlobalVariablesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        div().id("global-variables").size_full().overflow_y_scrollbar().child(
            v_flex()
                .p_6()
                .gap_4()
                .max_w(gpui_kit::rems(64.))
                .child(
                    div()
                        .text_xl()
                        .font_semibold()
                        .child(t("variables.page.globalTitle", "Global variables")),
                )
                .child(div().text_sm().text_color(muted).child(tf(
                    "variables.page.globalOverride",
                    "Host and request fields use them as {example}, saved commands as {command}. Projects and their environments can override them.",
                    &[
                        ("example", "${name}"),
                        ("command", &crate::commands::reference("name")),
                    ],
                )))
                .child(self.editor.clone()),
        )
    }
}

#[cfg(test)]
impl GlobalVariablesPage {
    pub fn editor_for_tests(&self) -> Entity<VariablesEditor> {
        self.editor.clone()
    }
}

#[cfg(test)]
impl VariablesEditor {
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// The variable whose value has the focus.
    pub fn focused_for_tests(&self, window: &Window, cx: &App) -> Option<String> {
        use gpui_kit::Focusable as _;
        self.rows
            .iter()
            .find(|r| {
                [&r.value, &r.secret]
                    .iter()
                    .any(|i| i.read(cx).focus_handle(cx).is_focused(window))
            })
            .map(|r| r.name.read(cx).value().to_string())
    }

    pub fn add_named_for_tests(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.add(window, cx);
        let input = self.rows.last().unwrap().name.clone();
        input.update(cx, |i, cx| i.set_value(name.to_owned(), window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_check_names_values_and_duplicates() {
        let rows = vec![
            ("host".to_owned(), VariableKind::Plain, 3),
            ("HOST".to_owned(), VariableKind::Plain, 0),
            ("1bad".to_owned(), VariableKind::Secret, 0),
            ("pw".to_owned(), VariableKind::Secret, 5000),
        ];
        let checks = check_rows(&rows);
        assert_eq!(
            checks[0].name.as_deref(),
            Some("This name is already used in this scope")
        );
        assert!(checks[1].name.is_some());
        assert!(checks[2].name.is_some());
        assert!(
            checks[2].value.is_none(),
            "an empty secret keeps the stored value"
        );
        assert!(checks[3].name.is_none());
        assert!(checks[3].value.is_some());
        assert!(check_rows(&[("ok".into(), VariableKind::Plain, 1)])[0].is_ok());
    }

    #[test]
    fn views_of_picks_the_scope() {
        let var = |name: &str| VariableView {
            name: name.into(),
            kind: VariableKind::Plain,
            value: Some("v".into()),
            has_value: true,
        };
        let view = edit::ConfigView {
            variables: vec![var("g")],
            projects: vec![edit::ProjectView {
                id: "p".into(),
                name: "P".into(),
                variables: vec![var("p")],
                environments: vec![edit::EnvironmentView {
                    id: "e".into(),
                    name: "E".into(),
                    kind: carapace_core::config::EnvironmentKind::Other,
                    variables: vec![var("e")],
                }],
                active_environment_id: None,
            }],
            nodes: vec![],
        };
        let names = |scope: VariableScope| -> Vec<String> {
            views_of(view.clone(), &scope)
                .unwrap()
                .into_iter()
                .map(|v| v.name)
                .collect()
        };
        assert_eq!(names(VariableScope::Global), ["g"]);
        assert_eq!(
            names(VariableScope::Project {
                project_id: "p".into()
            }),
            ["p"]
        );
        assert_eq!(
            names(VariableScope::Environment {
                project_id: "p".into(),
                environment_id: "e".into()
            }),
            ["e"]
        );
        let gone = views_of(
            view.clone(),
            &VariableScope::Project {
                project_id: "x".into(),
            },
        );
        assert_eq!(gone.unwrap_err().code, "not_found");
    }

    mod ui {
        use std::time::Duration;

        use gpui_kit::{TestAppContext, VisualTestContext};

        use super::*;
        use crate::backend::Backend;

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
        fn edits_are_unsaved_until_saved_and_listed_for_quit(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let dir = tempfile::tempdir().unwrap();
            let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
            cx.update(|cx| {
                gpui_kit::init(cx);
                cx.set_global(backend);
                crate::model::init(cx);
            });
            let (editor, cx) = cx.add_window_view(|window, cx| {
                VariablesEditor::new(VariableScope::Global, window, cx)
            });
            wait(cx, |cx| !editor.read_with(cx, |e, _| e.loading));
            editor.read_with(cx, |e, cx| assert!(!e.is_dirty(cx)));
            cx.update(|window, cx| {
                editor.update(cx, |e, cx| {
                    e.add(window, cx);
                    let name = e.rows[0].name.clone();
                    name.update(cx, |i, cx| i.set_value("region", window, cx));
                })
            });
            editor.read_with(cx, |e, cx| assert!(e.is_dirty(cx)));
            cx.read(|cx| {
                let dirty = OpenEditors::dirty(cx);
                assert_eq!(dirty.len(), 1);
                assert_eq!(dirty[0].read(cx).label(cx), "Global variables");
            });
            cx.update(|window, cx| editor.update(cx, |e, cx| e.save(window, cx)));
            wait(cx, |cx| editor.read_with(cx, |e, _| e.saved));
            editor.read_with(cx, |e, cx| assert!(!e.is_dirty(cx), "saved"));
            cx.read(|cx| assert!(OpenEditors::dirty(cx).is_empty()));

            // An edit after the save is unsaved again; typing the saved value back is not.
            let value = editor.read_with(cx, |e, _| e.rows[0].value.clone());
            cx.update(|window, cx| value.update(cx, |i, cx| i.set_value("eu", window, cx)));
            editor.read_with(cx, |e, cx| assert!(e.is_dirty(cx)));
            cx.update(|window, cx| value.update(cx, |i, cx| i.set_value("", window, cx)));
            editor.read_with(cx, |e, cx| assert!(!e.is_dirty(cx)));
            cx.update(|_, cx| editor.update(cx, |e, cx| e.remove(e.rows[0].id, cx)));
            editor.read_with(cx, |e, cx| assert!(e.is_dirty(cx), "a removed row"));
        }

        #[gpui_kit::test]
        fn a_saved_secret_goes_to_the_keychain_only(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let dir = tempfile::tempdir().unwrap();
            let (backend, memory) = Backend::for_tests(dir.path().to_path_buf());
            cx.update(|cx| {
                gpui_kit::init(cx);
                cx.set_global(backend);
                crate::model::init(cx);
            });
            let (editor, cx) = cx.add_window_view(|window, cx| {
                VariablesEditor::new(VariableScope::Global, window, cx)
            });
            wait(cx, |cx| !editor.read_with(cx, |e, _| e.loading));
            cx.update(|window, cx| {
                editor.update(cx, |e, cx| {
                    e.add(window, cx);
                    e.add(window, cx);
                    let (a, b) = (&e.rows[0], &e.rows[1]);
                    let (a_id, a_name, a_secret) = (a.id, a.name.clone(), a.secret.clone());
                    let (b_name, b_value) = (b.name.clone(), b.value.clone());
                    a_name.update(cx, |i, cx| i.set_value("db_pw", window, cx));
                    a_secret.update(cx, |i, cx| i.set_value("s3cret value", window, cx));
                    b_name.update(cx, |i, cx| i.set_value("host", window, cx));
                    b_value.update(cx, |i, cx| i.set_value("db.example", window, cx));
                    e.set_kind(a_id, VariableKind::Secret, cx);
                    e.save(window, cx);
                })
            });
            wait(cx, |cx| {
                editor.read_with(cx, |e, _| e.saved || e.error.is_some())
            });
            let a_id = editor.read_with(cx, |e, cx| {
                assert!(e.error.is_none());
                assert_eq!(e.rows.len(), 2);
                assert!(e.rows[0].has_value);
                assert_eq!(
                    e.rows[0].secret.read(cx).value().as_ref(),
                    "",
                    "a stored secret is not read until the eye is pressed"
                );
                e.rows[0].id
            });
            cx.update(|window, cx| editor.update(cx, |e, cx| e.toggle_secret(a_id, window, cx)));
            wait(cx, |cx| {
                editor.read_with(cx, |e, cx| !e.rows[0].secret.read(cx).value().is_empty())
            });
            editor.read_with(cx, |e, cx| {
                assert_eq!(e.rows[0].secret.read(cx).value().as_ref(), "s3cret value");
                assert!(!e.rows[0].secret.read(cx).presentation().is_masked());
                assert!(e.saved, "showing the value is not an edit");
            });
            cx.update(|window, cx| editor.update(cx, |e, cx| e.toggle_secret(a_id, window, cx)));
            editor.read_with(cx, |e, cx| {
                assert_eq!(e.rows[0].secret.read(cx).value().as_ref(), "");
                assert!(e.rows[0].secret.read(cx).presentation().is_masked());
                assert!(e.rows[0].loaded.is_none());
            });
            assert_eq!(
                memory.raw("var/global/db_pw").as_deref(),
                Some("s3cret value")
            );
            let file = std::fs::read_to_string(dir.path().join("data.json")).unwrap();
            assert!(file.contains("db.example"));
            assert!(!file.contains("s3cret"), "no secret value in the file");
        }

        fn plain(name: &str, value: &str) -> Variable {
            Variable {
                name: name.into(),
                kind: VariableKind::Plain,
                value: Some(value.into()),
            }
        }

        /// A project and an environment, as scopes next to the global one.
        fn scopes(cx: &mut TestAppContext) -> [VariableScope; 3] {
            let store = cx.read(|cx| cx.backend().store.clone());
            let project_id = store.create_project("p").unwrap().id;
            let kind = carapace_core::config::EnvironmentKind::Development;
            let environment_id = store
                .create_environment(&project_id, "dev", kind)
                .unwrap()
                .id;
            [
                VariableScope::Global,
                VariableScope::Project {
                    project_id: project_id.clone(),
                },
                VariableScope::Environment {
                    project_id,
                    environment_id,
                },
            ]
        }

        fn names(e: &VariablesEditor, cx: &App) -> Vec<String> {
            e.rows
                .iter()
                .map(|r| r.name.read(cx).value().to_string())
                .collect()
        }

        fn start(cx: &mut TestAppContext) -> tempfile::TempDir {
            cx.executor().allow_parking();
            let dir = tempfile::tempdir().unwrap();
            let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
            cx.update(|cx| {
                gpui_kit::init(cx);
                cx.set_global(backend);
                crate::model::init(cx);
            });
            dir
        }

        #[gpui_kit::test]
        fn a_list_saved_elsewhere_shows_without_a_reload(cx: &mut TestAppContext) {
            let _dir = start(cx);
            for scope in scopes(cx) {
                let store = cx.read(|cx| cx.backend().store.clone());
                let (editor, cx) = cx
                    .add_window_view(|window, cx| VariablesEditor::new(scope.clone(), window, cx));
                wait(cx, |cx| !editor.read_with(cx, |e, _| e.loading));
                store
                    .set_variables(&scope, &[plain("imported", "1")])
                    .unwrap();
                cx.update(|_, cx| AppModel::global(cx).update(cx, |m, cx| m.reload(cx)));
                wait(cx, |cx| {
                    editor.read_with(cx, |e, cx| names(e, cx) == ["imported"])
                });
                editor.read_with(cx, |e, cx| {
                    assert!(!e.is_dirty(cx) && !e.changed_elsewhere);
                });

                // A save made from the new list keeps it.
                cx.update(|window, cx| {
                    editor.update(cx, |e, cx| {
                        e.add(window, cx);
                        let name = e.rows[1].name.clone();
                        name.update(cx, |i, cx| i.set_value("mine", window, cx));
                        e.save(window, cx);
                    })
                });
                wait(cx, |cx| editor.read_with(cx, |e, _| e.saved));
                let config = store.snapshot().unwrap();
                let saved = variables_of(&config, &scope).unwrap();
                assert_eq!(saved, [plain("imported", "1"), plain("mine", "")]);
            }
        }

        #[gpui_kit::test]
        fn a_save_the_keychain_refused_can_be_tried_again(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let dir = tempfile::tempdir().unwrap();
            let (backend, memory) = Backend::for_tests(dir.path().to_path_buf());
            cx.update(|cx| {
                gpui_kit::init(cx);
                cx.set_global(backend);
                crate::model::init(cx);
            });
            let (editor, cx) = cx.add_window_view(|window, cx| {
                VariablesEditor::new(VariableScope::Global, window, cx)
            });
            wait(cx, |cx| !editor.read_with(cx, |e, _| e.loading));
            memory.set_failing(true);
            cx.update(|window, cx| {
                editor.update(cx, |e, cx| {
                    e.add(window, cx);
                    let row = &e.rows[0];
                    let (id, name, secret) = (row.id, row.name.clone(), row.secret.clone());
                    name.update(cx, |i, cx| i.set_value("pw", window, cx));
                    secret.update(cx, |i, cx| i.set_value("typed", window, cx));
                    e.set_kind(id, VariableKind::Secret, cx);
                    e.save(window, cx);
                })
            });
            wait(cx, |cx| editor.read_with(cx, |e, _| e.error.is_some()));
            memory.set_failing(false);
            cx.run_until_parked();
            cx.update(|window, cx| editor.update(cx, |e, cx| e.save(window, cx)));
            wait(cx, |cx| {
                editor.read_with(cx, |e, _| e.saved || e.changed_elsewhere)
            });
            editor.read_with(cx, |e, _| assert!(e.saved && !e.changed_elsewhere));
            assert_eq!(memory.raw("var/global/pw").as_deref(), Some("typed"));
        }

        #[gpui_kit::test]
        fn unsaved_edits_never_overwrite_a_list_saved_elsewhere(cx: &mut TestAppContext) {
            let _dir = start(cx);
            let scopes = scopes(cx);
            // Whether the editor hears of the change before the save, or from the refused save.
            for told in [true, false] {
                for scope in &scopes {
                    let store = cx.read(|cx| cx.backend().store.clone());
                    store.set_variables(scope, &[]).unwrap();
                    cx.update(|cx| AppModel::global(cx).update(cx, |m, cx| m.reload(cx)));
                    let (editor, cx) = cx.add_window_view(|window, cx| {
                        VariablesEditor::new(scope.clone(), window, cx)
                    });
                    wait(cx, |cx| !editor.read_with(cx, |e, _| e.loading));
                    cx.update(|window, cx| {
                        editor.update(cx, |e, cx| {
                            e.add(window, cx);
                            let name = e.rows[0].name.clone();
                            name.update(cx, |i, cx| i.set_value("mine", window, cx));
                        })
                    });
                    let imported = [plain("imported", "1")];
                    store.set_variables(scope, &imported).unwrap();
                    if told {
                        cx.update(|_, cx| AppModel::global(cx).update(cx, |m, cx| m.reload(cx)));
                        wait(cx, |cx| editor.read_with(cx, |e, _| e.changed_elsewhere));
                    }
                    cx.update(|window, cx| editor.update(cx, |e, cx| e.save(window, cx)));
                    wait(cx, |cx| {
                        editor.read_with(cx, |e, _| e.changed_elsewhere && !e.saving)
                    });
                    editor.read_with(cx, |e, cx| {
                        assert_eq!(names(e, cx), ["mine"], "the edits stay");
                    });
                    let config = store.snapshot().unwrap();
                    assert_eq!(variables_of(&config, scope).unwrap(), imported);

                    cx.update(|window, cx| editor.update(cx, |e, cx| e.reload(window, cx)));
                    wait(cx, |cx| {
                        editor.read_with(cx, |e, cx| names(e, cx) == ["imported"])
                    });
                    editor.read_with(cx, |e, cx| {
                        assert!(!e.is_dirty(cx) && !e.changed_elsewhere);
                    });
                }
            }
        }
    }
}
