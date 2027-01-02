//! The Add / Edit tunnel dialog. Duplicate opens it as Add, filled from a saved tunnel and
//! inserted after it: the host refuses two tunnels on one local port, so the copy is only
//! saved once its port changed.

use std::rc::Rc;

use carapace_core::config::{ConfigError, Tunnel, TunnelInput};
use carapace_core::tunnel;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window, div,
};

use super::Running;
use super::state::{FieldErrors, check, port_number};
use super::tab::{environment_name, preview, preview_text};
use crate::i18n::{error_text, t, tf};
use crate::manage::form_dialog::{self, Closer};
use crate::model::AppModel;
use crate::ui::choice;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    Add { after: Option<String> },
    Edit(String),
}

pub struct TunnelForm {
    host_id: String,
    mode: Mode,
    pub(super) local_port: Entity<InputState>,
    pub(super) remote_host: Entity<InputState>,
    pub(super) remote_port: Entity<InputState>,
    pub(super) label: Entity<InputState>,
    pub(super) at_connect: bool,
    tried: bool,
    busy: bool,
    error: Option<SharedString>,
}

pub fn open_add(host_id: String, window: &mut Window, cx: &mut App) {
    open(host_id, Mode::Add { after: None }, None, window, cx);
}

pub fn open_edit(host_id: String, tunnel_id: String, window: &mut Window, cx: &mut App) {
    let saved = saved(&host_id, &tunnel_id, cx);
    if saved.is_some() {
        open(host_id, Mode::Edit(tunnel_id), saved, window, cx);
    }
}

pub fn open_duplicate(host_id: String, tunnel_id: String, window: &mut Window, cx: &mut App) {
    let Some(mut copy) = saved(&host_id, &tunnel_id, cx) else {
        return;
    };
    copy.label = Some(
        tf(
            "tunnels.copyLabel",
            "{name} copy",
            &[("name", &tunnel::display_name(&copy))],
        )
        .to_string(),
    );
    let mode = Mode::Add {
        after: Some(tunnel_id),
    };
    open(host_id, mode, Some(copy), window, cx);
}

fn saved(host_id: &str, tunnel_id: &str, cx: &App) -> Option<Tunnel> {
    AppModel::global(cx)
        .read(cx)
        .host(host_id)?
        .tunnels
        .iter()
        .find(|t| t.id == tunnel_id)
        .cloned()
}

fn open(host_id: String, mode: Mode, from: Option<Tunnel>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| TunnelForm::new(host_id, mode.clone(), from.as_ref(), window, cx));
    let submit: form_dialog::Submit = {
        let form = form.clone();
        Rc::new(move |closer: &Closer, cx: &mut App| {
            form.update(cx, |f, cx| f.save(closer.clone(), cx))
        })
    };
    let focus = form.read(cx).local_port.focus_handle(cx);
    let title = match mode {
        Mode::Edit(_) => t("tunnels.edit", "Edit tunnel"),
        Mode::Add { .. } => t("tunnels.add", "Add tunnel"),
    };
    form_dialog::open(
        form_dialog::Spec {
            title,
            submit_label: t("common.save", "Save"),
            danger: false,
        },
        form,
        focus,
        submit,
        window,
        cx,
    );
}

impl TunnelForm {
    fn new(
        host_id: String,
        mode: Mode,
        from: Option<&Tunnel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let digits =
            |text: &str, _: &mut App| text.len() <= 5 && text.chars().all(|c| c.is_ascii_digit());
        let local_port = cx.new(|cx| {
            InputState::new(window, cx)
                .validate(digits)
                .default_value(from.map(|t| t.local_port.to_string()).unwrap_or_default())
        });
        let remote_host = cx.new(|cx| {
            InputState::new(window, cx).default_value(
                from.map_or_else(|| "localhost".to_owned(), |t| t.remote_host.clone()),
            )
        });
        let remote_port = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(from.map(|t| t.remote_port.clone()).unwrap_or_default())
        });
        let label = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("tunnels.fields.labelPlaceholder", "Postgres"))
                .default_value(from.and_then(|t| t.label.clone()).unwrap_or_default())
        });
        for input in [&local_port, &remote_host, &remote_port, &label] {
            cx.subscribe(input, |f: &mut Self, _, e: &InputEvent, cx| {
                if let InputEvent::Change = e {
                    f.error = None;
                    cx.notify();
                }
            })
            .detach();
        }
        Self {
            host_id,
            mode,
            local_port,
            remote_host,
            remote_port,
            label,
            at_connect: from.is_some_and(|t| t.start_at_connect),
            tried: false,
            busy: false,
            error: None,
        }
    }

    fn editing(&self) -> Option<&str> {
        match &self.mode {
            Mode::Edit(id) => Some(id),
            Mode::Add { .. } => None,
        }
    }

    fn host_name(&self, cx: &App) -> String {
        AppModel::global(cx)
            .read(cx)
            .host(&self.host_id)
            .map(|h| h.name.clone())
            .unwrap_or_default()
    }

    fn errors(&self, cx: &App) -> FieldErrors {
        let taken: Vec<u16> = AppModel::global(cx)
            .read(cx)
            .host(&self.host_id)
            .map(|h| {
                h.tunnels
                    .iter()
                    .filter(|t| Some(t.id.as_str()) != self.editing())
                    .map(|t| t.local_port)
                    .collect()
            })
            .unwrap_or_default();
        check(
            &self.local_port.read(cx).value(),
            &self.remote_port.read(cx).value(),
            &taken,
            &self.host_name(cx),
        )
    }

    /// The tunnel as typed, `None` while a field is invalid.
    pub(super) fn input(&self, cx: &App) -> Option<TunnelInput> {
        if !self.errors(cx).is_empty() {
            return None;
        }
        let local_port = port_number(&self.local_port.read(cx).value())?;
        let remote_host = self.remote_host.read(cx).value().trim().to_owned();
        let label = self.label.read(cx).value().trim().to_owned();
        Some(TunnelInput {
            id: self.editing().map(str::to_owned),
            label: (!label.is_empty()).then_some(label),
            local_port,
            remote_host: if remote_host.is_empty() {
                "localhost".to_owned()
            } else {
                remote_host
            },
            remote_port: self.remote_port.read(cx).value().trim().to_owned(),
            start_at_connect: self.at_connect,
        })
    }

    fn save(&mut self, closer: Closer, cx: &mut Context<Self>) {
        self.tried = true;
        cx.notify();
        if self.busy {
            return;
        }
        let Some(input) = self.input(cx) else {
            return;
        };
        self.busy = true;
        let mode = self.mode.clone();
        let form = cx.entity();
        super::edit(
            self.host_id.clone(),
            move |list| {
                match mode {
                    Mode::Edit(id) => {
                        // Deleted meanwhile (another window, an import): say so, save nothing.
                        let at = list
                            .iter()
                            .position(|t| t.id.as_deref() == Some(&id))
                            .ok_or(ConfigError::NotFound("tunnel"))?;
                        list[at] = input;
                    }
                    Mode::Add { after } => {
                        let at = after
                            .and_then(|id| list.iter().position(|t| t.id.as_deref() == Some(&id)))
                            .map_or(list.len(), |i| i + 1);
                        list.insert(at, input);
                    }
                }
                Ok(())
            },
            move |result, cx| match result {
                Ok(()) => closer.close(cx),
                Err(e) => form.update(cx, |f, cx| {
                    f.busy = false;
                    f.error = Some(error_text(&e));
                    cx.notify();
                }),
            },
            cx,
        );
    }

    fn running(&self, cx: &App) -> bool {
        let (Some(id), Some(running)) = (self.editing(), Running::global(cx)) else {
            return false;
        };
        let running = running.read(cx);
        running
            .instances(&self.host_id, id)
            .iter()
            .any(|c| running.row(c, id).running())
    }

    fn preview(&self, cx: &App) -> Option<(SharedString, bool)> {
        let model = AppModel::global(cx);
        let model = model.read(cx);
        let host = model.host(&self.host_id)?;
        let remote_port = self.remote_port.read(cx).value().trim().to_owned();
        if remote_port.is_empty() {
            return None;
        }
        let environment = model.active_environment(&self.host_id);
        let draft = Tunnel {
            id: String::new(),
            label: None,
            local_port: 1,
            remote_host: self.remote_host.read(cx).value().trim().to_owned(),
            remote_port,
            start_at_connect: false,
        };
        let shown = preview(model.config.as_ref()?, host, &draft, environment.as_deref());
        preview_text(
            &shown,
            environment_name(model, host, environment.as_deref()).as_deref(),
        )
    }
}

impl Render for TunnelForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, warning, danger) = (
            theme.muted_foreground,
            crate::theme::status_text(theme.warning, cx),
            theme.danger,
        );
        let host = self.host_name(cx);
        let errors = if self.tried {
            self.errors(cx)
        } else {
            FieldErrors::default()
        };
        let preview = self.preview(cx);
        let running = self.running(cx);
        let mut local = field()
            .label(t("tunnels.fields.localPort", "Local port"))
            .required(true)
            .description(t(
                "tunnels.fields.localPortHint",
                "Listens on 127.0.0.1 only.",
            ))
            .child(Input::new(&self.local_port).id("tunnel-local-port"));
        if let Some(e) = errors.local_port {
            local = local.error(e);
        }
        let remote_host = field()
            .label(t("tunnels.fields.remoteHost", "Remote host"))
            .description(tf(
                "tunnels.fields.remoteHostHint",
                "Seen from {host}. localhost is the server itself.",
                &[("host", &host)],
            ))
            .child(Input::new(&self.remote_host).id("tunnel-remote-host"));
        let mut remote_port = field()
            .label(t("tunnels.fields.remotePort", "Remote port"))
            .required(true)
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(Input::new(&self.remote_port).id("tunnel-remote-port"))
                    .when_some(preview, |d, (text, missing)| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(if missing { warning } else { muted })
                                .child(text),
                        )
                    }),
            );
        if let Some(e) = errors.remote_port {
            remote_port = remote_port.error(e);
        }
        let label = field()
            .label(t("tunnels.fields.label", "Label"))
            .child(Input::new(&self.label).id("tunnel-label"));
        let at_connect = field().child(choice(
            Checkbox::new("tunnel-start-at-connect")
                .label(tf(
                    "tunnels.startWhen",
                    "Start when {host} connects",
                    &[("host", &host)],
                ))
                .checked(self.at_connect)
                .on_click(cx.listener(|f, checked: &bool, _, cx| {
                    f.at_connect = *checked;
                    cx.notify();
                })),
        ));
        v_flex()
            .gap_3()
            .child(
                v_form()
                    .child(local)
                    .child(remote_host)
                    .child(remote_port)
                    .child(label)
                    .child(at_connect),
            )
            .when(running, |d| {
                d.child(div().text_sm().text_color(muted).child(t(
                    "tunnels.runningNote",
                    "Running now. Changes apply the next time it starts.",
                )))
            })
            .when_some(self.error.clone(), |d, e| {
                d.child(div().text_sm().text_color(danger).child(e))
            })
    }
}

#[cfg(test)]
impl TunnelForm {
    pub(super) fn for_tests(host_id: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new(host_id, Mode::Add { after: None }, None, window, cx)
    }

    pub(super) fn save_for_tests(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.save(Closer::for_tests(window.window_handle()), cx);
    }

    pub(super) fn errors_for_tests(&self, cx: &App) -> FieldErrors {
        self.errors(cx)
    }
}
