//! The "Import key" dialog: registers an existing OpenSSH private key where it is. The file is
//! never copied. The passphrase is only needed to remember it, and leaves its field on submit.

use std::rc::Rc;

use carapace_core::error::CommandError;
use carapace_core::key_edit::{self, KeyView};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window,
};
use secrecy::SecretString;

use super::{picker, store, validate};
use crate::backend::BackendExt;
use crate::i18n::{error_text, t};
use crate::manage::form_dialog::{self, Closer};
use crate::manage::notify_error;
use crate::ui::choice;

/// Called with the registered key once the dialog closed on success.
pub type Imported = Box<dyn FnOnce(KeyView, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Path,
    Passphrase,
}

/// The field an import error is shown under; `None` for a notification.
pub fn error_field(err: &CommandError) -> Option<(Target, SharedString)> {
    match err.code {
        "invalid_passphrase" => Some((
            Target::Passphrase,
            t("keys.import.wrongPassphrase", "Wrong passphrase"),
        )),
        "already_exists" | "invalid_input" | "not_found" | "too_large" => {
            Some((Target::Path, error_text(err)))
        }
        _ => None,
    }
}

pub struct ImportForm {
    path: Entity<InputState>,
    name: Entity<InputState>,
    passphrase: Entity<InputState>,
    remember: bool,
    name_edited: bool,
    names: Vec<String>,
    tried: bool,
    saving: bool,
    failed: Option<(Target, SharedString)>,
    done: Option<Imported>,
    _watch: Vec<Subscription>,
}

impl ImportForm {
    fn new(
        initial: Option<String>,
        done: Option<Imported>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = initial.unwrap_or_default();
        let base = validate::base_name(&initial).to_owned();
        let path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("~/.ssh/id_ed25519")
                .default_value(initial.clone())
        });
        let name = cx.new(|cx| InputState::new(window, cx).default_value(base));
        let passphrase = cx.new(|cx| InputState::new(window, cx).masked(true));
        let watch = vec![
            cx.subscribe_in(&path, window, |this, input, e: &InputEvent, window, cx| {
                if let InputEvent::Change = e {
                    this.clear_failure(Target::Path);
                    if !this.name_edited {
                        let base = validate::base_name(&input.read(cx).value()).to_owned();
                        this.name.update(cx, |i, cx| i.set_value(base, window, cx));
                    }
                    cx.notify();
                }
            }),
            cx.subscribe_in(&name, window, |this, _, e: &InputEvent, _, cx| {
                if let InputEvent::Change = e {
                    this.name_edited = true;
                    cx.notify();
                }
            }),
            cx.subscribe_in(&passphrase, window, |this, input, e: &InputEvent, _, cx| {
                if let InputEvent::Change = e {
                    this.clear_failure(Target::Passphrase);
                    if input.read(cx).value().is_empty() {
                        this.remember = false;
                    }
                    cx.notify();
                }
            }),
        ];
        Self {
            tried: !initial.is_empty(),
            path,
            name,
            passphrase,
            remember: false,
            name_edited: false,
            names: store::KeyStore::global(cx).read(cx).names(),
            saving: false,
            failed: None,
            done,
            _watch: watch,
        }
    }

    fn clear_failure(&mut self, target: Target) {
        if self.failed.as_ref().is_some_and(|(t, _)| *t == target) {
            self.failed = None;
        }
    }

    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn errors(&self, cx: &App) -> [Option<SharedString>; 3] {
        let failed = |target| {
            self.failed
                .as_ref()
                .filter(|(t, _)| *t == target)
                .map(|(_, m)| m.clone())
        };
        let shown = |e: Option<SharedString>| e.filter(|_| self.tried);
        [
            shown(validate::key_file_path(&Self::value(&self.path, cx)).err())
                .or(failed(Target::Path)),
            shown(validate::key_name(&Self::value(&self.name, cx), &self.names, None).err()),
            shown(validate::passphrase(&Self::value(&self.passphrase, cx)).err())
                .or(failed(Target::Passphrase)),
        ]
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = picker::pick(false, cx);
        cx.spawn_in(window, async move |this, cx| {
            let picked = pick.await;
            let _ = this.update_in(cx, |this, window, cx| match picked {
                Ok(Some(path)) => {
                    this.failed = None;
                    if !this.name_edited {
                        let base = validate::base_name(&path).to_owned();
                        this.name.update(cx, |i, cx| i.set_value(base, window, cx));
                    }
                    this.path.update(cx, |i, cx| i.set_value(path, window, cx));
                    cx.notify();
                }
                Ok(None) => {}
                Err(e) => notify_error(
                    t("keys.import.pickerFailed", "File picker not opened"),
                    &e,
                    cx,
                ),
            });
        })
        .detach();
    }

    fn submit(&mut self, closer: &Closer, cx: &mut Context<Self>) {
        self.tried = true;
        cx.notify();
        if self.saving || self.errors(cx).iter().any(Option::is_some) {
            return;
        }
        let typed = Self::value(&self.passphrase, cx);
        let passphrase = (!typed.is_empty()).then(|| SecretString::from(typed));
        let remember = passphrase.is_some() && self.remember;
        let name = Self::value(&self.name, cx).trim().to_owned();
        let path = Self::value(&self.path, cx).trim().to_owned();
        super::clear_inputs(closer.window(), vec![self.passphrase.clone()], cx);
        self.remember = false;
        self.saving = true;
        let backend = cx.backend();
        let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
        let run = backend.spawn(async move {
            key_edit::import(&store, &secrets, None, name, path, passphrase, remember).await
        });
        let closer = closer.clone();
        cx.spawn(async move |this, cx| {
            let result = run.await.unwrap_or_else(|| Err(super::stopped()));
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                cx.notify();
                match result {
                    Ok(key) => {
                        store::refresh(cx);
                        closer.close(cx);
                        if let Some(done) = this.done.take() {
                            cx.defer(move |cx| done(key, cx));
                        }
                    }
                    Err(e) => match error_field(&e) {
                        Some(failed) => this.failed = Some(failed),
                        None => {
                            notify_error(t("keys.import.notImported", "Key not imported"), &e, cx)
                        }
                    },
                }
            });
        })
        .detach();
    }
}

impl Render for ImportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let [path_error, name_error, passphrase_error] = self.errors(cx);
        let this = cx.entity().downgrade();
        let (pick, toggle) = (this.clone(), this);
        let has_passphrase = !Self::value(&self.passphrase, cx).is_empty();
        let with_error = |f: gpui_kit::component::form::Field, e: Option<SharedString>| match e {
            Some(e) => f.error(e),
            None => f,
        };
        v_form()
            .child(with_error(
                field()
                    .label(t("keys.import.path", "Private key path"))
                    .description(t(
                        "keys.import.pathHint",
                        "An OpenSSH private key. The file is not copied: it stays where it is and is only registered.",
                    ))
                    .child(
                        Input::new(&self.path).suffix(
                            Button::new("keyimport-browse")
                                .ghost()
                                .xsmall()
                                .icon(IconName::FolderOpen)
                                .tooltip(t("keys.import.chooseFile", "Choose a key file"))
                                .on_click(move |_, window, cx| {
                                    let _ = pick.update(cx, |f, cx| f.browse(window, cx));
                                }),
                        ),
                    ),
                path_error,
            ))
            .child(with_error(
                field()
                    .label(t("keys.fields.name", "Name"))
                    .child(Input::new(&self.name)),
                name_error,
            ))
            .child(with_error(
                field()
                    .label(t("keys.fields.passphraseOptional", "Passphrase (optional)"))
                    .description(t(
                        "keys.import.passphraseNote",
                        "Only needed to remember the passphrase of an encrypted key.",
                    ))
                    .child(Input::new(&self.passphrase).mask_toggle()),
                passphrase_error,
            ))
            .child(
                field().child(
                    choice(
                        Checkbox::new("keyimport-remember")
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
    }
}

/// `path` prefills the path (a file just picked elsewhere); `done` runs once the key is in.
pub fn open(
    title: SharedString,
    path: Option<String>,
    done: Option<Imported>,
    window: &mut Window,
    cx: &mut App,
) {
    let prefilled = path.is_some();
    let form = cx.new(|cx| ImportForm::new(path, done, window, cx));
    let focus = if prefilled {
        form.read(cx).name.focus_handle(cx)
    } else {
        form.read(cx).path.focus_handle(cx)
    };
    let submit: form_dialog::Submit = {
        let form = form.clone();
        Rc::new(move |closer: &Closer, cx: &mut App| {
            form.update(cx, |f, cx| f.submit(closer, cx));
        })
    };
    form_dialog::open(
        form_dialog::Spec {
            title,
            submit_label: t("keys.import.submit", "Import"),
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
    fn import_errors_go_to_their_field() {
        let e = |code| CommandError::new(code, "bad file");
        assert_eq!(
            error_field(&e("invalid_passphrase")).unwrap(),
            (Target::Passphrase, "Wrong passphrase".into())
        );
        assert_eq!(
            error_field(&e("not_found")).unwrap(),
            (Target::Path, "Bad file".into())
        );
        assert!(error_field(&e("keychain_unavailable")).is_none());
    }
}
