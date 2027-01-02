//! "Import SSH config…": reads an OpenSSH client config, shows the hosts it gives, and creates
//! the chosen ones. No file is read before the user asks for one, and nothing is written before
//! **Import**.

mod choice;
mod list;
mod text;

use std::sync::Arc;

use carapace_core::data_transfer::plan::ItemKind;
use carapace_core::error::CommandError;
use carapace_core::ssh_config::{
    self, Applied, Cancel, Machine, NoKey, Parsed, Plan, ReadError, Source, SystemState, Target,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogFooter, DialogId};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _, Window,
    actions, div, prelude::FluentBuilder as _, px,
};

use super::{count_text, notify_error, pick_open};
use crate::backend::BackendExt;
use crate::i18n::{error_text, t, tf};
use crate::manage::{call, location};
use crate::model::AppModel;
use crate::ui::{OnEnter as _, notify};
use choice::Choice;
use list::HostList;

/// The search shows above this many hosts.
const SEARCH_FROM: usize = 8;

/// The system file, for the texts: the real path is in [`Machine`].
const SYSTEM_FILE: &str = if cfg!(windows) {
    r"%ProgramData%\ssh\ssh_config"
} else {
    "/etc/ssh/ssh_config"
};

const CONTEXT: &str = "SshConfigImport";

actions!(
    ssh_config_import,
    [
        /// Imports the selected hosts.
        ImportHosts,
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        },
        ImportHosts,
        Some(CONTEXT),
    )]);
    list::init(cx);
}

/// This computer as the import sees it; tests give a home directory of their own.
type FindMachine = Arc<dyn Fn() -> Option<Machine<'static>> + Send + Sync>;

/// Stops the work of the dialog when the dialog goes, or starts other work.
#[derive(Default)]
struct Running(Cancel);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

enum Failure {
    Read {
        error: ReadError,
        default: bool,
    },
    Store(CommandError),
    /// The work ended without a result.
    Lost,
}

impl Failure {
    fn text(&self) -> SharedString {
        match self {
            Self::Read { error, default } => text::read_error(error, *default),
            Self::Store(e) => error_text(e),
            Self::Lost => text::stopped(),
        }
    }
}

enum Step {
    Source {
        reading: bool,
        error: Option<SharedString>,
    },
    Preview(Preview),
}

struct Preview {
    /// Kept to plan again when the saved hosts changed meanwhile.
    parsed: Arc<Parsed>,
    choice: Choice,
    list: HostList,
    /// Shown for a file with many hosts.
    search: Option<Entity<InputState>>,
    _watch: Option<Subscription>,
}

pub struct SshConfigImportView {
    target: Target,
    /// Where the hosts go, for the texts.
    place: String,
    machine: FindMachine,
    step: Step,
    /// The import is being written.
    busy: bool,
    /// The import is written and the dialog is closing: nothing starts any more.
    done: bool,
    /// The dialog showing this view.
    dialog: Option<DialogId>,
    read_focus: FocusHandle,
    list_focus: FocusHandle,
    notes_focus: FocusHandle,
    /// Reads and plans; replacing it drops the previous result.
    work: Task<()>,
    running: Running,
    _focus: Vec<Subscription>,
}

impl SshConfigImportView {
    fn new(
        target: Target,
        machine: FindMachine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let place = location::path(
            AppModel::global(cx).read(cx),
            target.project_id.as_deref(),
            target.parent_id.as_deref(),
        );
        let list_focus = cx.focus_handle().tab_stop(true);
        let notes_focus = cx.focus_handle().tab_stop(true);
        let mut focus = Vec::new();
        for handle in [&list_focus, &notes_focus] {
            focus.push(cx.on_focus(handle, window, |_, _, cx| cx.notify()));
            focus.push(cx.on_blur(handle, window, |_, _, cx| cx.notify()));
        }
        Self {
            target,
            place,
            machine,
            step: Step::Source {
                reading: false,
                error: None,
            },
            busy: false,
            done: false,
            dialog: None,
            read_focus: cx.focus_handle(),
            list_focus,
            notes_focus,
            work: Task::ready(()),
            running: Running::default(),
            _focus: focus,
        }
    }

    fn preview(&self) -> Option<&Preview> {
        match &self.step {
            Step::Preview(p) => Some(p),
            Step::Source { .. } => None,
        }
    }

    fn preview_mut(&mut self) -> Option<&mut Preview> {
        match &mut self.step {
            Step::Preview(p) => Some(p),
            Step::Source { .. } => None,
        }
    }

    fn can_import(&self) -> bool {
        !self.busy && !self.done && self.preview().is_some_and(|p| p.choice.count() > 0)
    }

    /// Reads `source` and plans its hosts, off the UI thread. A preview on screen is dropped.
    fn read(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        // A file picked in a dialog opened before the import started.
        if self.busy || self.done {
            return;
        }
        self.step = Step::Source {
            reading: true,
            error: None,
        };
        cx.notify();
        let (find, target) = (self.machine.clone(), self.target.clone());
        let store = cx.backend().store.clone();
        let cancel = self.start();
        let work = cx.backend().blocking(move || {
            let default = matches!(source, Source::Default);
            let failed = |error| Failure::Read { error, default };
            let machine = find().ok_or_else(|| {
                failed(ReadError::Unreadable {
                    path: "~/.ssh/config".into(),
                })
            })?;
            let parsed = ssh_config::read(&source, &machine, &cancel).map_err(failed)?;
            let config = store.snapshot().map_err(|e| Failure::Store(e.into()))?;
            let plan =
                ssh_config::plan(&parsed, &config, target, &machine, &cancel).map_err(failed)?;
            Ok((Arc::new(parsed), plan))
        });
        self.work = cx.spawn_in(window, async move |this, cx| {
            let result = work.await.unwrap_or(Err(Failure::Lost));
            let _ = this.update_in(cx, |this, window, cx| this.show(result, window, cx));
        });
    }

    /// The flag of new work; the work before it stops.
    fn start(&mut self) -> Cancel {
        self.running = Running::default();
        self.running.0.clone()
    }

    fn show(
        &mut self,
        result: Result<(Arc<Parsed>, Plan), Failure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((parsed, plan)) => {
                let search = (plan.hosts.len() > SEARCH_FROM).then(|| {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(t("sshImport.search", "Search hosts"))
                            .clean_on_escape()
                    })
                });
                let watch = search.as_ref().map(|search| {
                    cx.subscribe(search, |this, search, event: &InputEvent, cx| {
                        if let InputEvent::Change = event {
                            let query = search.read(cx).value().to_string();
                            this.filter(&query, cx);
                        }
                    })
                });
                match &search {
                    Some(search) => search.update(cx, |s, cx| s.focus(window, cx)),
                    None => self.list_focus.focus(window, cx),
                }
                let choice = Choice::new(plan);
                self.step = Step::Preview(Preview {
                    parsed,
                    list: HostList::new(choice.matching("")),
                    choice,
                    search,
                    _watch: watch,
                });
            }
            Err(failure) => {
                self.step = Step::Source {
                    reading: false,
                    error: Some(failure.text()),
                };
                self.read_focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    fn filter(&mut self, query: &str, cx: &mut Context<Self>) {
        if let Some(p) = self.preview_mut() {
            p.list.show(p.choice.matching(query));
            cx.notify();
        }
    }

    fn change(&mut self, edit: impl FnOnce(&mut Choice), cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(p) = self.preview_mut() {
            edit(&mut p.choice);
            cx.notify();
        }
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let handle = window.window_handle();
        pick_open(
            t("sshImport.title", "Import SSH config"),
            move |path, cx| {
                let Some(path) = path else { return };
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ =
                            this.update(cx, |this, cx| this.read(Source::File(path), window, cx));
                    });
                });
            },
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_import() {
            return;
        }
        let Some(preview) = self.preview() else {
            return;
        };
        let (plan, selected, options) = preview.choice.order();
        self.busy = true;
        cx.notify();
        let place = self.place.clone();
        let handle = window.window_handle();
        let me = cx.entity();
        let store = cx.backend().store.clone();
        call(
            async move {
                ssh_config::apply(&store, &plan, &selected, &options).map_err(CommandError::from)
            },
            move |result, cx| match result {
                Ok(done) => {
                    notify(
                        Notification::success(done_text(&done, &place))
                            .title(t("sshImport.done.title", "Import done")),
                        cx,
                    );
                    let dialog = me.update(cx, |this, cx| {
                        this.busy = false;
                        this.done = true;
                        cx.notify();
                        this.dialog
                    });
                    let _ = handle.update(cx, |_, window, cx| match dialog {
                        Some(id) => window.close_dialog_by_id(id, cx),
                        None => window.close_dialog(cx),
                    });
                }
                Err(e) => {
                    notify_error(t("sshImport.failed", "Import failed"), &e, cx);
                    let _ = handle.update(cx, |_, window, cx| {
                        me.update(cx, |this, cx| this.plan_again(window, cx))
                    });
                }
            },
            cx,
        );
    }

    /// After a refused import: the saved hosts may not be those the plan was made with.
    fn plan_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parsed) = self.preview().map(|p| p.parsed.clone()) else {
            return;
        };
        let (find, target) = (self.machine.clone(), self.target.clone());
        let store = cx.backend().store.clone();
        let cancel = self.start();
        let work = cx.backend().blocking(move || {
            let (machine, config) = (find()?, store.snapshot().ok()?);
            ssh_config::plan(&parsed, &config, target, &machine, &cancel).ok()
        });
        self.work = cx.spawn_in(window, async move |this, cx| {
            let plan = work.await.flatten();
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                if let (Some(p), Some(plan)) = (this.preview_mut(), plan) {
                    p.choice = p.choice.carried_to(plan);
                    let query = p.search.as_ref().map(|s| s.read(cx).value().to_string());
                    p.list
                        .show(p.choice.matching(query.as_deref().unwrap_or_default()));
                }
                cx.notify();
            });
        });
    }

    fn source_step(
        &self,
        reading: bool,
        error: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .child(div().text_sm().child(tf(
                "sshImport.target",
                "Target: {place}",
                &[("place", &self.place)],
            )))
            .children(error.map(|text| {
                div()
                    .id("ssh-import-error")
                    .test_support()
                    .role(Role::Alert)
                    .aria_label(text.clone())
                    .child(Alert::error("ssh-import-error-text", text))
            }))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("ssh-import-read")
                            .primary()
                            .icon(IconName::Server)
                            .label(t("sshImport.readDefault", "Read ~/.ssh/config"))
                            .track_focus(&self.read_focus)
                            .disabled(reading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.read(Source::Default, window, cx)
                            })),
                    )
                    .child(
                        Button::new("ssh-import-choose")
                            .icon(IconName::FolderOpen)
                            .label(t("sshImport.chooseFile", "Choose file…"))
                            .disabled(reading)
                            .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
                    )
                    .when(reading, |row| {
                        let text = t("sshImport.reading", "Reading…");
                        row.child(
                            h_flex()
                                .id("ssh-import-reading")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(text.clone())
                                .gap_2()
                                .items_center()
                                .text_sm()
                                .child(Spinner::new().small())
                                .child(text),
                        )
                    }),
            )
            .child(div().text_sm().text_color(muted).child(tf(
                "sshImport.sourceHint",
                "With ~/.ssh/config, the system file ({path}) is read too, as ssh does. A file you choose is read alone. The files named by Include are read as well. Key files are not opened.",
                &[("path", SYSTEM_FILE)],
            )))
            .into_any_element()
    }

    /// The file read, with **Choose another file**.
    fn source_line(&self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let mut source = plan.source.clone();
        if let Some(system) = plan
            .system
            .as_ref()
            .filter(|s| s.state == SystemState::Read)
        {
            source = format!("{source} · {}", system.file);
        }
        if plan.included_files > 0 {
            source = format!(
                "{source} · {}",
                tf(
                    "sshImport.included",
                    "{count, plural, one {# included file} other {# included files}}",
                    &[("count", &plan.included_files.to_string())],
                )
            );
        }
        h_flex()
            .gap_3()
            .items_center()
            .justify_between()
            .child(div().min_w_0().text_sm().truncate().child(source))
            .child(
                Button::new("ssh-import-choose")
                    .small()
                    .flex_shrink_0()
                    .label(t("sshImport.chooseAnother", "Choose another file"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
            )
            .into_any_element()
    }

    fn select_all(&self, p: &Preview, cx: &mut Context<Self>) -> AnyElement {
        let (state, any) = p.choice.all(p.list.shown());
        let count = tf(
            "sshImport.selected",
            "{selected} of {total} selected",
            &[
                ("selected", &p.choice.count().to_string()),
                ("total", &p.choice.plan.hosts.len().to_string()),
            ],
        );
        h_flex()
            .gap_3()
            .items_center()
            .justify_between()
            // Lines up with the checkboxes of the rows.
            .px(px(9.))
            .child(
                Checkbox::new("ssh-import-all")
                    .checked(state == Some(true))
                    .indeterminate(state.is_none())
                    .disabled(!any || self.busy)
                    .label(t("sshImport.selectAll", "Select all"))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let shown = this
                            .preview()
                            .map(|p| p.list.shown().to_vec())
                            .unwrap_or_default();
                        this.change(|c| c.set_all(&shown, *on), cx)
                    })),
            )
            .child(
                div()
                    .id("ssh-import-count")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(count.clone())
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(count),
            )
            .into_any_element()
    }

    fn key_choice(&self, choice: &Choice, cx: &mut Context<Self>) -> Option<AnyElement> {
        let path = choice.plan.default_key.as_ref()?;
        if !choice.asks_for_key() {
            return None;
        }
        let label = t("sshImport.noKey.label", "Hosts without IdentityFile use:");
        Some(
            v_flex()
                .gap_2()
                .child(div().text_sm().child(label))
                .child(
                    RadioGroup::vertical("ssh-import-key")
                        .selected_index(Some(usize::from(choice.no_key == NoKey::DefaultKey)))
                        .child(
                            Radio::new("ssh-import-key-agent")
                                .label(t("sshImport.noKey.agent", "SSH agent")),
                        )
                        .child(Radio::new("ssh-import-key-file").label(tf(
                            "sshImport.noKey.file",
                            "Key file {path}",
                            &[("path", path)],
                        )))
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            let no_key = if *ix == 1 {
                                NoKey::DefaultKey
                            } else {
                                NoKey::Agent
                            };
                            this.change(|c| c.no_key = no_key, cx)
                        })),
                )
                .into_any_element(),
        )
    }

    fn preview_step(&self, p: &Preview, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let choice = &p.choice;
        let name = choice.collection_name();
        v_flex()
            .gap_3()
            .child(self.source_line(&choice.plan, cx))
            .children(p.search.as_ref().map(|search| {
                Input::new(search)
                    .id("ssh-import-search")
                    .small()
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).small())
            }))
            .child(
                v_flex()
                    .gap_2()
                    .child(self.select_all(p, cx))
                    .child(self.host_list(p, window, cx))
                    .child(self.host_notes(p, window, cx)),
            )
            .children(self.key_choice(choice, cx))
            .child(
                Checkbox::new("ssh-import-collection")
                    .self_start()
                    .checked(choice.collection())
                    .disabled(self.busy)
                    .label(tf(
                        "sshImport.collection",
                        "Put them in a new collection “{name}”",
                        &[("name", &name)],
                    ))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.change(|c| c.set_collection(*on), cx)
                    })),
            )
            .when(choice.nothing_new(), |d| {
                let text = t(
                    "sshImport.error.allExist",
                    "Every host of this file is already here.",
                );
                d.child(alert("ssh-import-all-exist", text, Alert::info))
            })
            .when(!choice.plan.never_applied.is_empty(), |d| {
                let text = tf(
                    "sshImport.neverApplied",
                    "Not applied from the file: {list}. Carapace always verifies host keys.",
                    &[("list", &choice.plan.never_applied.join(", "))],
                );
                d.child(alert("ssh-import-never-applied", text, Alert::info))
            })
            .children(
                text::bad_lines(choice)
                    .map(|text| alert("ssh-import-bad-lines", text.into(), Alert::warning)),
            )
            .into_any_element()
    }
}

/// An alert a screen reader reads as one text.
fn alert(
    id: &'static str,
    text: SharedString,
    kind: fn(&'static str, SharedString) -> Alert,
) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Note)
        .aria_label(text.clone())
        .child(kind("text", text))
}

fn done_text(done: &Applied, place: &str) -> String {
    let place = match &done.collection {
        Some(c) => format!("{place} / {}", c.name),
        None => place.to_owned(),
    };
    let mut text = tf(
        "sshImport.done.text",
        "{list} created in {place}.",
        &[
            ("list", &count_text(ItemKind::Host, done.hosts.len())),
            ("place", &place),
        ],
    )
    .to_string();
    if done.tunnels > 0 {
        text.push(' ');
        text.push_str(&tf(
            "sshImport.done.tunnels",
            "{count, plural, one {# tunnel added. It does not start on connect.} other {# tunnels added. They do not start on connect.}}",
            &[("count", &done.tunnels.to_string())],
        ));
    }
    text
}

impl Render for SshConfigImportView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.step {
            Step::Source { reading, error } => self.source_step(*reading, error.clone(), cx),
            Step::Preview(p) => self.preview_step(p, window, cx),
        };
        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &ImportHosts, window, cx| this.submit(window, cx)))
            .child(body)
    }
}

fn footer(view: &Entity<SshConfigImportView>, cx: &App) -> AnyElement {
    let v = view.read(cx);
    let (busy, can_import) = (v.busy, v.can_import());
    let count = v.preview().map(|p| p.choice.count());
    let (by_key, by_click) = (view.clone(), view.clone());
    div()
        .key_context(CONTEXT)
        .on_action(move |_: &ImportHosts, window, cx| {
            by_key.update(cx, |v, cx| v.submit(window, cx))
        })
        .child(
            DialogFooter::new()
                .child(
                    Button::new("ssh-import-cancel")
                        .label(t("common.cancel", "Cancel"))
                        .disabled(busy)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .children(count.map(|count| {
                    Button::new("ssh-import-submit")
                        .primary()
                        .loading(busy)
                        .label(tf(
                            "sshImport.submit",
                            "{count, plural, one {Import # host} other {Import # hosts}}",
                            &[("count", &count.to_string())],
                        ))
                        .disabled(!can_import)
                        .on_click(move |_, window, cx| {
                            by_click.update(cx, |v, cx| v.submit(window, cx))
                        })
                })),
        )
        .into_any_element()
}

fn open_with(
    target: Target,
    machine: FindMachine,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SshConfigImportView> {
    let view = cx.new(|cx| SshConfigImportView::new(target, machine, window, cx));
    let shown = view.clone();
    let id = window.open_dialog(cx, move |dialog, _, cx| {
        let busy = shown.read(cx).busy;
        dialog
            .title(t("sshImport.title", "Import SSH config"))
            .w(px(680.))
            .child(shown.clone())
            .footer(footer(&shown, cx))
            // Kit would close the dialog on Enter. It goes on to the focused button or checkbox
            // instead, and does nothing elsewhere.
            .on_enter(|_, cx| {
                cx.propagate();
                false
            })
            .close_button(!busy)
            .overlay_closable(!busy)
            .on_cancel(move |_, _, _| !busy)
    });
    let focus = view.update(cx, |v, _| {
        v.dialog = Some(id);
        v.read_focus.clone()
    });
    focus.focus(window, cx);
    view
}

/// The dialog for the hosts of `project_id` (`None`: Home), under the collection `parent_id`.
pub fn open(
    project_id: Option<String>,
    parent_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let target = Target {
        project_id,
        parent_id,
    };
    open_with(target, Arc::new(Machine::system), window, cx);
}

/// "Import SSH config…" of a scope or collection menu.
pub fn menu_item(project_id: Option<String>, parent_id: Option<String>) -> PopupMenuItem {
    PopupMenuItem::new(t("sshImport.menu", "Import SSH config…"))
        .icon(IconName::Server)
        .on_click(move |_, window, cx| open(project_id.clone(), parent_id.clone(), window, cx))
}

#[cfg(test)]
mod tests;
