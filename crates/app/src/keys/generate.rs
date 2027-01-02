//! The "Generate key" dialog: type, name, folder, file name, comment, optional passphrase.
//! The folder and file name are checked against the disk as they are typed. The passphrase
//! leaves its fields when the form is submitted and only travels to the core.

use std::rc::Rc;
use std::time::Duration;

use carapace_core::config::{self, SettingsPatch};
use carapace_core::error::CommandError;
use carapace_core::key_edit::{self, GenerateRequest, KeyLocationView};
use carapace_core::keys::KeyType;
use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, Hsla, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, StyledText, Subscription, Task, TextRun, Window, div, font,
    prelude::FluentBuilder as _,
};
use secrecy::SecretString;

use super::{picker, store, validate};
use crate::backend::BackendExt;
use crate::i18n::{error_text, t, tf};
use crate::manage::form_dialog::{self, Closer};
use crate::manage::notify_error;
use crate::ui::choice;

const NAME_START: char = '\u{E000}';
const NAME_END: char = '\u{E001}';

/// Splits a translated sentence whose file names were wrapped in [`NAME_START`] and
/// [`NAME_END`] into its text and `(len, is_name)` byte runs. The markers are private-use
/// characters, which a file name never holds (see `validate::file_name`).
fn name_runs(marked: &str) -> (String, Vec<(usize, bool)>) {
    let mut text = String::with_capacity(marked.len());
    let mut runs: Vec<(usize, bool)> = Vec::new();
    let mut in_name = false;
    let mut start = 0;
    for c in marked.chars() {
        if c == NAME_START || c == NAME_END {
            if text.len() > start {
                runs.push((text.len() - start, in_name));
            }
            start = text.len();
            in_name = c == NAME_START;
        } else {
            text.push(c);
        }
    }
    if text.len() > start {
        runs.push((text.len() - start, in_name));
    }
    (text, runs)
}

/// "Saved as {file} and {pub} in this folder." in the UI font, with the file names alone in
/// the monospace one.
fn saved_as(file: &str, ui: SharedString, mono: SharedString, color: Hsla) -> StyledText {
    let wrap = |name: &str| format!("{NAME_START}{name}{NAME_END}");
    let marked = tf(
        "keys.keygen.savedAs",
        "Saved as {file} and {pub} in this folder.",
        &[
            ("file", &wrap(file)),
            ("pub", &wrap(&format!("{file}.pub"))),
        ],
    );
    let (text, parts) = name_runs(&marked);
    let runs = parts
        .into_iter()
        .map(|(len, is_name)| TextRun {
            len,
            font: font(if is_name { mono.clone() } else { ui.clone() }),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        })
        .collect();
    StyledText::new(text).with_runs(runs)
}

const CHECK_DELAY: Duration = Duration::from_millis(400);
const TYPES: [KeyType; 2] = [KeyType::Ed25519, KeyType::Rsa4096];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Folder,
    FileName,
}

/// What the disk said about a folder and file name.
#[derive(Debug, Clone, PartialEq)]
pub struct LocationCheck {
    pub folder: String,
    pub file_name: String,
    pub result: Option<KeyLocationView>,
    pub problem: Option<(Field, SharedString)>,
}

/// The field and message an error is shown with; `None` for errors not about the location.
pub fn location_problem(err: &CommandError, file_name: &str) -> Option<(Field, SharedString)> {
    match err.code {
        "not_found" => Some((
            Field::Folder,
            t(
                "keys.keygen.folderMissing",
                "This folder does not exist. Create it, or choose another one.",
            ),
        )),
        "permission_denied" => Some((
            Field::Folder,
            t(
                "keys.keygen.folderDenied",
                "Carapace cannot write to this folder. Choose another one.",
            ),
        )),
        "already_exists" => Some((
            Field::FileName,
            tf(
                "keys.keygen.fileExists",
                "{file} or {file}.pub already exists in this folder.",
                &[("file", file_name)],
            ),
        )),
        // One code covers several folder problems (link, file, relative path); the core's
        // message names the one found.
        "invalid_input" => Some((Field::Folder, error_text(err))),
        _ => None,
    }
}

pub fn core_type(kind: config::KeyType) -> KeyType {
    match kind {
        config::KeyType::Ed25519 => KeyType::Ed25519,
        config::KeyType::Rsa4096 => KeyType::Rsa4096,
    }
}

pub struct GenerateForm {
    algorithm: KeyType,
    name: Entity<InputState>,
    folder: Entity<InputState>,
    file_name: Entity<InputState>,
    comment: Entity<InputState>,
    passphrase: Entity<InputState>,
    confirm: Entity<InputState>,
    remember: bool,
    name_edited: bool,
    file_edited: bool,
    /// The managed keys directory.
    default_dir: String,
    names: Vec<String>,
    check: Option<LocationCheck>,
    checked: Option<(String, String)>,
    check_task: Task<()>,
    tried: bool,
    saving: bool,
    _watch: Vec<Subscription>,
}

fn input(value: &str, masked: bool, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .masked(masked)
            .default_value(value.to_owned())
    })
}

impl GenerateForm {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = crate::settings::try_get(cx).cloned().unwrap_or_default();
        let algorithm = core_type(settings.default_key_type.unwrap_or_default());
        let default_dir = key_edit::keys_dir(&cx.backend().store).unwrap_or_default();
        let folder_text = settings
            .key_folder
            .clone()
            .unwrap_or_else(|| default_dir.clone());
        let name_text = validate::default_name(algorithm);
        let name = input(name_text, false, window, cx);
        let folder = input(&folder_text, false, window, cx);
        let file_name = input(&validate::file_name_for(name_text), false, window, cx);
        let comment = input("carapace", false, window, cx);
        let passphrase = input("", true, window, cx);
        let confirm = input("", true, window, cx);
        let names = store::KeyStore::global(cx).read(cx).names();
        let mut watch = vec![
            cx.subscribe_in(&name, window, |this, _, e: &InputEvent, window, cx| {
                if let InputEvent::Change = e {
                    this.name_edited = true;
                    this.sync_file_name(window, cx);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&file_name, window, |this, _, e: &InputEvent, _, cx| {
                if let InputEvent::Change = e {
                    this.file_edited = true;
                    this.schedule_check(cx);
                }
            }),
            cx.subscribe_in(&folder, window, |this, _, e: &InputEvent, _, cx| match e {
                InputEvent::Change => this.schedule_check(cx),
                InputEvent::Blur => this.run_check(true, cx),
                _ => {}
            }),
            cx.subscribe_in(&passphrase, window, |this, input, e: &InputEvent, _, cx| {
                if let InputEvent::Change = e {
                    if input.read(cx).value().is_empty() {
                        this.remember = false;
                    }
                    cx.notify();
                }
            }),
        ];
        watch.extend([&comment, &confirm].map(|i| {
            cx.subscribe_in(i, window, |_, _, e: &InputEvent, _, cx| {
                if let InputEvent::Change = e {
                    cx.notify();
                }
            })
        }));
        let mut form = Self {
            algorithm,
            name,
            folder,
            file_name,
            comment,
            passphrase,
            confirm,
            remember: false,
            name_edited: false,
            file_edited: false,
            default_dir,
            names,
            check: None,
            checked: None,
            check_task: Task::ready(()),
            tried: false,
            saving: false,
            _watch: watch,
        };
        form.run_check(true, cx);
        form
    }

    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn set_algorithm(&mut self, kind: KeyType, window: &mut Window, cx: &mut Context<Self>) {
        self.algorithm = kind;
        if !self.name_edited {
            self.name.update(cx, |i, cx| {
                i.set_value(validate::default_name(kind), window, cx)
            });
            self.sync_file_name(window, cx);
        }
        cx.notify();
    }

    fn sync_file_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_edited {
            return;
        }
        let file = validate::file_name_for(&Self::value(&self.name, cx));
        self.file_name
            .update(cx, |i, cx| i.set_value(file, window, cx));
        self.schedule_check(cx);
    }

    fn is_default(&self, folder: &str) -> bool {
        if let Some(c) = &self.check
            && c.folder == folder
            && c.result.as_ref().is_some_and(|r| r.is_default)
        {
            return true;
        }
        validate::same_path(folder, &self.default_dir)
    }

    fn dir_arg(&self, folder: &str) -> Option<String> {
        (!self.is_default(folder)).then(|| folder.to_owned())
    }

    fn schedule_check(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.check_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let _ = this.update(cx, |this, cx| this.run_check(false, cx));
        });
    }

    /// `force` checks values already checked again: the folder may have changed on disk.
    fn run_check(&mut self, force: bool, cx: &mut Context<Self>) {
        let folder = Self::value(&self.folder, cx).trim().to_owned();
        let file_name = Self::value(&self.file_name, cx);
        if validate::key_folder(&folder).is_err() || validate::file_name(&file_name).is_err() {
            return;
        }
        let key = (folder.clone(), file_name.clone());
        if !force && self.checked.as_ref() == Some(&key) {
            return;
        }
        self.checked = Some(key);
        let store = cx.backend().store.clone();
        let dir = self.dir_arg(&folder);
        let file = file_name.clone();
        let run = cx
            .backend()
            .spawn(async move { key_edit::check_location(&store, dir, file).await });
        self.check_task = cx.spawn(async move |this, cx| {
            let Some(result) = run.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let current = (
                    Self::value(&this.folder, cx).trim().to_owned(),
                    Self::value(&this.file_name, cx),
                );
                if current != (folder.clone(), file_name.clone()) {
                    return;
                }
                this.check = Some(match result {
                    Ok(view) => LocationCheck {
                        folder,
                        file_name,
                        result: Some(view),
                        problem: None,
                    },
                    Err(e) => LocationCheck {
                        problem: location_problem(&e, &file_name),
                        folder,
                        file_name,
                        result: None,
                    },
                });
                cx.notify();
            });
        });
    }

    /// The message of a location problem that still matches what is typed.
    fn problem(&self, field: Field, cx: &App) -> Option<SharedString> {
        let check = self.check.as_ref()?;
        let (at, message) = check.problem.as_ref()?;
        let folder = Self::value(&self.folder, cx);
        let matches = check.folder == folder.trim()
            && (field == Field::Folder || check.file_name == Self::value(&self.file_name, cx));
        (*at == field && matches).then(|| message.clone())
    }

    fn warning(&self, cx: &App) -> bool {
        let folder = Self::value(&self.folder, cx);
        let folder = folder.trim();
        self.check.as_ref().is_some_and(|c| {
            c.result.as_ref().is_some_and(|r| r.warning.is_some())
                && c.folder == folder
                && c.file_name == Self::value(&self.file_name, cx)
        }) && !self.is_default(folder)
    }

    fn errors(&self, cx: &App) -> Errors {
        let passphrase = Self::value(&self.passphrase, cx);
        Errors {
            name: validate::key_name(&Self::value(&self.name, cx), &self.names, None).err(),
            folder: validate::key_folder(&Self::value(&self.folder, cx)).err(),
            file_name: validate::file_name(&Self::value(&self.file_name, cx)).err(),
            comment: validate::comment(&Self::value(&self.comment, cx)).err(),
            passphrase: validate::passphrase(&passphrase).err(),
            confirm: validate::confirm(&Self::value(&self.confirm, cx), &passphrase).err(),
        }
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = picker::pick(true, cx);
        cx.spawn_in(window, async move |this, cx| {
            let picked = pick.await;
            let _ = this.update_in(cx, |this, window, cx| match picked {
                Ok(Some(path)) => {
                    this.folder
                        .update(cx, |i, cx| i.set_value(path, window, cx));
                    this.run_check(true, cx);
                    cx.notify();
                }
                Ok(None) => {}
                Err(e) => notify_error(
                    t("keys.keygen.pickerFailed", "Folder picker not opened"),
                    &e,
                    cx,
                ),
            });
        })
        .detach();
    }

    fn reset_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.default_dir.clone();
        self.folder.update(cx, |i, cx| i.set_value(dir, window, cx));
        crate::settings::update(
            SettingsPatch {
                key_folder: Some(None),
                ..SettingsPatch::default()
            },
            cx,
        );
        self.run_check(true, cx);
        cx.notify();
    }

    fn submit(&mut self, closer: &Closer, cx: &mut Context<Self>) {
        self.tried = true;
        cx.notify();
        if self.saving
            || !self.errors(cx).is_empty()
            || self.problem(Field::Folder, cx).is_some()
            || self.problem(Field::FileName, cx).is_some()
        {
            return;
        }
        let folder = Self::value(&self.folder, cx).trim().to_owned();
        let dir = self.dir_arg(&folder);
        let file_name = Self::value(&self.file_name, cx);
        let typed = Self::value(&self.passphrase, cx);
        let passphrase = (!typed.is_empty()).then(|| SecretString::from(typed));
        let request = GenerateRequest {
            name: Self::value(&self.name, cx).trim().to_owned(),
            file_name: file_name.clone(),
            dir: dir.clone(),
            algorithm: self.algorithm,
            comment: Self::value(&self.comment, cx),
            remember_passphrase: passphrase.is_some() && self.remember,
            passphrase,
        };
        // The passphrase only lives in this call: the fields are cleared before the core answers.
        super::clear_inputs(
            closer.window(),
            vec![self.passphrase.clone(), self.confirm.clone()],
            cx,
        );
        self.remember = false;
        self.saving = true;
        let backend = cx.backend();
        let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
        let run =
            backend.spawn(async move { key_edit::generate(&store, &secrets, None, request).await });
        let closer = closer.clone();
        cx.spawn(async move |this, cx| {
            let result = run.await.unwrap_or_else(|| Err(super::stopped()));
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                cx.notify();
                match result {
                    Ok(_) => {
                        crate::settings::update(
                            SettingsPatch {
                                key_folder: Some(dir),
                                ..SettingsPatch::default()
                            },
                            cx,
                        );
                        store::refresh(cx);
                        closer.close(cx);
                    }
                    Err(e) => match location_problem(&e, &file_name) {
                        // Without a custom folder, invalid_input is not about the folder.
                        Some(problem) if !(dir.is_none() && e.code == "invalid_input") => {
                            this.checked = Some((folder.clone(), file_name.clone()));
                            this.check = Some(LocationCheck {
                                folder,
                                file_name,
                                result: None,
                                problem: Some(problem),
                            });
                        }
                        _ => {
                            notify_error(t("keys.keygen.notGenerated", "Key not generated"), &e, cx)
                        }
                    },
                }
            });
        })
        .detach();
    }
}

#[derive(Default, PartialEq)]
struct Errors {
    name: Option<SharedString>,
    folder: Option<SharedString>,
    file_name: Option<SharedString>,
    comment: Option<SharedString>,
    passphrase: Option<SharedString>,
    confirm: Option<SharedString>,
}

impl Errors {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

fn shown(error: Option<SharedString>, tried: bool) -> Option<SharedString> {
    error.filter(|_| tried)
}

impl Render for GenerateForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let errors = self.errors(cx);
        let folder_valid = errors.folder.is_none();
        let tried = self.tried;
        let this = cx.entity().downgrade();
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let ui_font = cx.theme().font_family.clone();
        let folder_text = Self::value(&self.folder, cx);
        let show_reset = !self.is_default(folder_text.trim());
        let has_passphrase = !Self::value(&self.passphrase, cx).is_empty();
        let file = Self::value(&self.file_name, cx);
        let type_index = TYPES.iter().position(|k| *k == self.algorithm);

        let with_error = |f: gpui_kit::component::form::Field, e: Option<SharedString>| match e {
            Some(e) => f.error(e),
            None => f,
        };
        let (pick, reset, kind, toggle) = (this.clone(), this.clone(), this.clone(), this);
        let mut folder_input = Input::new(&self.folder).suffix(
            h_flex()
                .gap_1()
                .when(show_reset, |d| {
                    d.child(
                        Button::new("keygen-folder-reset")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Undo2)
                            .tooltip(t("keys.keygen.resetFolder", "Use the default folder"))
                            .on_click(move |_, window, cx| {
                                let _ = reset.update(cx, |f, cx| f.reset_folder(window, cx));
                            }),
                    )
                })
                .child(
                    Button::new("keygen-folder-browse")
                        .ghost()
                        .xsmall()
                        .icon(IconName::FolderOpen)
                        .tooltip(t("keys.keygen.chooseFolder", "Choose a folder"))
                        .on_click(move |_, window, cx| {
                            let _ = pick.update(cx, |f, cx| f.browse(window, cx));
                        }),
                ),
        );
        folder_input = folder_input.aria_label(t("keys.keygen.folder", "Folder"));

        v_form()
            .child(
                field()
                    .label(t("keys.keygen.type", "Type"))
                    .description(t(
                        "keys.keygen.typeNote",
                        "Ed25519 is recommended. RSA 4096 is slower, for servers without Ed25519.",
                    ))
                    .child(
                        choice(
                            RadioGroup::horizontal("keygen-type")
                                .child(Radio::new("keygen-type-ed25519").label("Ed25519"))
                                .child(Radio::new("keygen-type-rsa").label("RSA 4096"))
                                .selected_index(type_index)
                                .on_change(move |ix, window, cx| {
                                    let _ = kind
                                        .update(cx, |f, cx| f.set_algorithm(TYPES[*ix], window, cx));
                                }),
                        ),
                    ),
            )
            .child(with_error(
                field()
                    .label(t("keys.fields.name", "Name"))
                    .child(Input::new(&self.name)),
                shown(errors.name, tried),
            ))
            .child(with_error(
                field()
                    .label(t("keys.keygen.folder", "Folder"))
                    .child(folder_input),
                shown(errors.folder, tried).or(self.problem(Field::Folder, cx)),
            ))
            .child(with_error(
                field()
                    .label(t("keys.keygen.fileName", "File name"))
                    .description(t(
                        "keys.keygen.fileNameHint",
                        "Letters, digits, '.', '_' and '-'. The public key gets a .pub suffix.",
                    ))
                    .child(Input::new(&self.file_name)),
                shown(errors.file_name, tried).or(self.problem(Field::FileName, cx)),
            ))
            .when(folder_valid, |f| {
                f.child(field().child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(saved_as(&file, ui_font, mono, muted)),
                ))
            })
            .when(self.warning(cx), |f| {
                f.child(field().child(Alert::warning(
                    "keygen-folder-warning",
                    t(
                        "keys.keygen.folderWarning",
                        "Other users can open this folder. The private key file stays readable only by you, but they may be able to replace or delete it.",
                    ),
                )))
            })
            .child(with_error(
                field()
                    .label(t("keys.keygen.comment", "Comment"))
                    .child(Input::new(&self.comment)),
                shown(errors.comment, tried),
            ))
            .child(with_error(
                field()
                    .label(t("keys.fields.passphraseOptional", "Passphrase (optional)"))
                    .child(Input::new(&self.passphrase).mask_toggle()),
                shown(errors.passphrase, tried),
            ))
            .child(with_error(
                field()
                    .label(t("keys.keygen.confirm", "Confirm passphrase"))
                    .child(Input::new(&self.confirm).mask_toggle()),
                shown(errors.confirm, tried),
            ))
            .child(
                field().child(
                    choice(
                        Checkbox::new("keygen-remember")
                            .self_start()
                            .label(t(
                                "keys.fields.rememberPassphrase",
                                "Remember passphrase in the system keychain",
                            ))
                            .checked(self.remember)
                            .disabled(!has_passphrase)
                            .on_click(move |checked, _, cx| {
                                let _ = toggle.update(cx, |f, cx| {
                                    f.remember = *checked;
                                    cx.notify();
                                });
                            }),
                    ),
                ),
            )
            .when(self.saving && self.algorithm == KeyType::Rsa4096, |f| {
                f.child(field().child(div().text_sm().text_color(muted).child(t(
                    "keys.keygen.rsaSlow",
                    "Generating an RSA key takes a few seconds.",
                ))))
            })
    }
}

pub fn open(window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| GenerateForm::new(window, cx));
    let focus = form.read(cx).name.focus_handle(cx);
    let submit: form_dialog::Submit = {
        let form = form.clone();
        Rc::new(move |closer: &Closer, cx: &mut App| {
            form.update(cx, |f, cx| f.submit(closer, cx));
        })
    };
    form_dialog::open(
        form_dialog::Spec {
            title: t("keys.page.generate", "Generate key"),
            submit_label: t("keys.keygen.submit", "Generate"),
            danger: false,
        },
        form,
        focus,
        submit,
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_file_names_of_saved_as_are_marked_monospace() {
        let marked =
            format!("Saved as {NAME_START}id{NAME_END} and {NAME_START}id.pub{NAME_END} here.");
        let (text, runs) = name_runs(&marked);
        assert_eq!(text, "Saved as id and id.pub here.");
        assert_eq!(
            runs,
            vec![(9, false), (2, true), (5, false), (6, true), (6, false)]
        );
        assert_eq!(runs.iter().map(|r| r.0).sum::<usize>(), text.len());
        let text = saved_as("k", "UI".into(), "Mono".into(), Hsla::default());
        drop(text);
    }

    #[test]
    fn location_errors_go_to_their_field() {
        let e = |code| CommandError::new(code, "x");
        assert_eq!(
            location_problem(&e("not_found"), "k").unwrap().0,
            Field::Folder
        );
        let (field, message) = location_problem(&e("already_exists"), "id_work").unwrap();
        assert_eq!(field, Field::FileName);
        assert_eq!(
            message,
            "id_work or id_work.pub already exists in this folder."
        );
        assert_eq!(location_problem(&e("invalid_input"), "k").unwrap().1, "x");
        assert!(location_problem(&e("io"), "k").is_none());
    }

    mod ui {
        use std::time::Duration;

        use carapace_core::fsutil;
        use gpui_kit::{TestAppContext, VisualTestContext};

        use super::*;
        use crate::backend::Backend;

        fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
            for _ in 0..1000 {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("timed out");
        }

        #[gpui_kit::test]
        fn a_generated_key_is_owner_only_and_its_passphrase_goes_to_the_keychain(
            cx: &mut TestAppContext,
        ) {
            cx.executor().allow_parking();
            let dir = tempfile::tempdir().unwrap();
            let (backend, memory) = Backend::for_tests(dir.path().to_path_buf());
            cx.update(|cx| {
                gpui_kit::init(cx);
                cx.set_global(backend);
                crate::model::init(cx);
            });
            let (form, cx) = cx.add_window_view(GenerateForm::new);
            wait(cx, |cx| {
                form.read_with(cx, |f, _| {
                    f.check.as_ref().is_some_and(|c| c.result.is_some())
                })
            });
            let secret = "correct horse battery staple";
            cx.update(|window, cx| {
                form.update(cx, |f, cx| {
                    assert_eq!(f.algorithm, KeyType::Ed25519, "the default type");
                    f.name
                        .update(cx, |i, cx| i.set_value("Work key", window, cx));
                    f.sync_file_name(window, cx);
                    for i in [&f.passphrase, &f.confirm] {
                        i.update(cx, |i, cx| i.set_value(secret, window, cx));
                    }
                    f.remember = true;
                    let closer = Closer::for_tests(window.window_handle());
                    f.submit(&closer, cx);
                })
            });
            wait(cx, |cx| form.read_with(cx, |f, _| !f.saving));
            let keys = cx.update(|_, cx| store::KeyStore::global(cx));
            wait(cx, |cx| keys.read_with(cx, |s, _| s.keys.len() == 1));
            let key = keys.read_with(cx, |s, _| s.keys[0].clone());
            assert_eq!(key.key.name, "Work key");
            assert!(key.key.path.ends_with("Work-key"));
            assert!(key.key.managed && key.key.encrypted && key.has_passphrase);
            let file = std::fs::File::open(&key.key.path).unwrap();
            assert!(fsutil::is_owner_only(&file));
            assert_eq!(
                memory
                    .raw(&format!("key/{}/passphrase", key.key.id))
                    .as_deref(),
                Some(secret)
            );
            form.read_with(cx, |f, cx| {
                assert!(f.passphrase.read(cx).value().is_empty());
                assert!(f.confirm.read(cx).value().is_empty());
            });
            let data = std::fs::read_to_string(dir.path().join("data.json")).unwrap();
            assert!(!data.contains(secret) && !data.contains("PRIVATE"));
        }

        #[gpui_kit::test]
        fn enter_on_browse_opens_the_picker_and_generates_no_key(cx: &mut TestAppContext) {
            use gpui_kit::test::TestWindowExt as _;

            use crate::ui::dialog_buttons::testing::*;

            cx.executor().allow_parking();
            let dir = tempfile::tempdir().unwrap();
            let window = window(cx);
            cx.update(|cx| {
                cx.set_global(Backend::for_tests(dir.path().to_path_buf()).0);
                crate::model::init(cx);
            });
            act(window, cx, |w, cx| {
                open(w, cx);
                w.render_frame(cx);
                w.input("Work key", cx);
            });
            tab_to("keygen-folder-browse", window, cx);
            act(window, cx, |w, cx| w.press("enter", cx));
            assert!(cx.did_prompt_for_paths());
            cx.simulate_path_prompt_response(|_| None);
            assert!(is_open(window, cx));
            let keys = cx.update(store::KeyStore::global);
            assert!(keys.read_with(cx, |s, _| s.keys.is_empty()));
            assert!(!dir.path().join("keys").join("Work-key").exists());
        }
    }
}
