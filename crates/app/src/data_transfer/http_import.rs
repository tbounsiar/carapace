//! "Import curl…" and "Import Postman collection…": a preview of what a pasted curl command or
//! a Postman file would create, the credentials it holds, and what it leaves out; nothing is
//! written before the user confirms.

use std::sync::Arc;
use std::time::Duration;

use carapace_core::config::Variable;
use carapace_core::error::CommandError;
use carapace_core::fsutil;
use carapace_core::http::import::{
    self, ApplyOptions, CredentialSource, ImportError, Imported, ImportedVariable, Notice,
    NoticeKind, VarState,
};
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::{count_text, join, notify_error, pick_open};
use crate::backend::BackendExt;
use crate::i18n::{t, tf};
use crate::manage::{call, location};
use crate::model::AppModel;
use crate::ui::{DialogButtons, OnEnter as _, notice, notify};
use carapace_core::data_transfer::plan::ItemKind;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Curl,
    Postman,
}

pub struct HttpImportView {
    source: Source,
    project_id: Option<String>,
    parent_id: Option<String>,
    existing: Vec<Variable>,
    /// Where the request or collection goes, for the texts.
    place: String,
    /// The pasted command (curl).
    editor: Option<Entity<EditorState>>,
    file_name: String,
    parsed: Option<Result<Arc<Imported>, ImportError>>,
    /// The user's choice, which only counts when there are new variables.
    add_variables: bool,
    store_credentials: bool,
    busy: bool,
    /// The pending parse of the pasted command; replacing it cancels the previous one.
    parse_task: Option<Task<()>>,
    _watch: Vec<Subscription>,
}

fn error_text(e: &ImportError) -> SharedString {
    match e {
        ImportError::Empty => t("httpImport.error.empty", "Nothing to import."),
        ImportError::TooLarge => t("httpImport.error.tooLarge", "The input is too large."),
        ImportError::NotCurl => t("httpImport.error.notCurl", "This does not start with curl."),
        ImportError::NoUrl => t("httpImport.error.noUrl", "The command has no URL."),
        ImportError::UnbalancedQuote => {
            t("httpImport.error.unbalancedQuote", "A quote is not closed.")
        }
        ImportError::UnsupportedMethod(method) => tf(
            "httpImport.error.unsupportedMethod",
            "The method {method} is not supported.",
            &[("method", method)],
        ),
        ImportError::InvalidRequest => t(
            "httpImport.error.invalidRequest",
            "The request is not valid: a URL or a value is too long, or there are too many headers.",
        ),
        ImportError::NotJson => t("httpImport.error.notJson", "The file is not valid JSON."),
        ImportError::NotPostman => t(
            "httpImport.error.notPostman",
            "The file is not a Postman collection.",
        ),
        ImportError::UnsupportedVersion => t(
            "httpImport.error.unsupportedVersion",
            "Only Postman collections in format v2.0 and v2.1 are supported.",
        ),
        ImportError::TooManyItems => t(
            "httpImport.error.tooManyItems",
            "The collection holds more items than Carapace can store.",
        ),
    }
}

fn notice_text(n: &Notice) -> SharedString {
    let place: SharedString = if n.place.is_empty() {
        t("httpImport.notice.theRequest", "the request")
    } else {
        n.place.clone().into()
    };
    let p = &*place;
    let d = n.detail.as_str();
    match n.kind {
        NoticeKind::PreRequestScript => tf(
            "httpImport.notice.preRequestScript",
            "Pre-request script not imported: {place}",
            &[("place", p)],
        ),
        NoticeKind::TestScript => tf(
            "httpImport.notice.testScript",
            "Test script not imported: {place}",
            &[("place", p)],
        ),
        NoticeKind::FileBody => tf(
            "httpImport.notice.fileBody",
            "A body read from a file is not imported: {place}",
            &[("place", p)],
        ),
        NoticeKind::FilePart => tf(
            "httpImport.notice.filePart",
            "A file field is not imported: {place}",
            &[("place", p)],
        ),
        NoticeKind::UnsupportedAuth => tf(
            "httpImport.notice.unsupportedAuth",
            "Authorization “{type}” is not imported: {place}",
            &[("type", d), ("place", p)],
        ),
        NoticeKind::UnsupportedBody => tf(
            "httpImport.notice.unsupportedBody",
            "Body type “{type}” is not imported: {place}",
            &[("type", d), ("place", p)],
        ),
        NoticeKind::InsecureTls => t(
            "httpImport.notice.insecureTls",
            "-k is not supported: the certificate of the server is always verified.",
        ),
        NoticeKind::DynamicVariable => tf(
            "httpImport.notice.dynamicVariable",
            "The dynamic variable {name} stays as text: {place}",
            &[("name", d), ("place", p)],
        ),
        NoticeKind::IgnoredOption => tf(
            "httpImport.notice.ignoredOption",
            "The option {name} is ignored.",
            &[("name", d)],
        ),
        NoticeKind::IgnoredHeader => tf(
            "httpImport.notice.ignoredHeader",
            "The header {name} is set by Carapace and is ignored: {place}",
            &[("name", d), ("place", p)],
        ),
        NoticeKind::MultipleUrls => t(
            "httpImport.notice.multipleUrls",
            "Only the first URL is imported.",
        ),
        NoticeKind::TooDeep => tf(
            "httpImport.notice.tooDeep",
            "Folder nested too deep, skipped: {place}",
            &[("place", p)],
        ),
        NoticeKind::UnsupportedMethod => tf(
            "httpImport.notice.unsupportedMethod",
            "The method {method} is not supported, request skipped: {place}",
            &[("method", d), ("place", p)],
        ),
        NoticeKind::InvalidRequest => tf(
            "httpImport.notice.invalidRequest",
            "Request not valid, skipped: {place}",
            &[("place", p)],
        ),
        NoticeKind::VariableConflict => tf(
            "httpImport.notice.variableConflict",
            "The variable {name} exists here with another type and is left as it is.",
            &[("name", d)],
        ),
        NoticeKind::VariableDuplicate => tf(
            "httpImport.notice.variableDuplicate",
            "The variable {name} is defined twice: the first one is used.",
            &[("name", d)],
        ),
        NoticeKind::VariableDropped => tf(
            "httpImport.notice.variableDropped",
            "The variable {name} is not added: there are too many variables, or its value is too long.",
            &[("name", d)],
        ),
        NoticeKind::PossibleSecretInBody => tf(
            "httpImport.notice.possibleSecret",
            "The body may contain a credential. Check it: {place}",
            &[("place", p)],
        ),
    }
}

fn credential_label(v: &ImportedVariable) -> SharedString {
    let field = v.field.as_str();
    let what = match v.source {
        CredentialSource::Bearer => t("httpImport.source.bearer", "Bearer token"),
        CredentialSource::BasicPassword => {
            t("httpImport.source.basicPassword", "Basic auth password")
        }
        CredentialSource::Header => tf(
            "httpImport.source.header",
            "Header {field}",
            &[("field", field)],
        ),
        CredentialSource::Query => tf(
            "httpImport.source.query",
            "Query parameter {field}",
            &[("field", field)],
        ),
        CredentialSource::Form => tf(
            "httpImport.source.form",
            "Form field {field}",
            &[("field", field)],
        ),
        CredentialSource::Part => tf(
            "httpImport.source.part",
            "Multipart field {field}",
            &[("field", field)],
        ),
        CredentialSource::Cookie => t("httpImport.source.cookie", "Cookie"),
        CredentialSource::Variable => t("httpImport.source.variable", "Variable of the collection"),
    };
    tf(
        "httpImport.credentials.item",
        "{name}: {source}",
        &[("name", &v.name), ("source", &what)],
    )
}

impl HttpImportView {
    fn new(
        source: Source,
        project_id: Option<String>,
        parent_id: Option<String>,
        parsed: Option<Result<Arc<Imported>, ImportError>>,
        file_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (existing, place) = {
            let model = AppModel::global(cx).read(cx);
            let existing = model
                .config
                .as_ref()
                .map(|c| import::scope_variables(c, project_id.as_deref()))
                .unwrap_or_default();
            (
                existing,
                location::path(model, project_id.as_deref(), parent_id.as_deref()),
            )
        };
        let mut watch = Vec::new();
        let editor = (source == Source::Curl).then(|| {
            let editor = cx.new(|cx| EditorState::new(window, cx).line_number(false));
            watch.push(
                cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
                    if let InputEvent::Change = event {
                        let text = editor.read(cx).value().to_string();
                        this.store_credentials = false;
                        this.reparse(text, cx);
                    }
                }),
            );
            editor
        });
        Self {
            source,
            project_id,
            parent_id,
            existing,
            place,
            editor,
            file_name,
            parsed,
            add_variables: true,
            store_credentials: false,
            busy: false,
            parse_task: None,
            _watch: watch,
        }
    }

    /// Parses after a short pause, off the UI thread: a long command is not parsed per key.
    fn reparse(&mut self, text: String, cx: &mut Context<Self>) {
        if text.trim().is_empty() {
            self.parse_task = None;
            self.parsed = None;
            cx.notify();
            return;
        }
        let existing = self.existing.clone();
        self.parse_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let parsed = cx
                .background_executor()
                .spawn(async move { import::parse_curl(&text, &existing).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.parsed = Some(parsed);
                cx.notify();
            });
        }));
    }

    fn imported(&self) -> Option<&Arc<Imported>> {
        self.parsed.as_ref().and_then(|p| p.as_ref().ok())
    }

    fn adds_variables(&self) -> bool {
        self.add_variables && self.imported().is_some_and(|i| i.new_variables() > 0)
    }

    fn can_import(&self) -> bool {
        !self.busy
            && self
                .imported()
                .is_some_and(|i| i.requests > 0 || self.adds_variables())
    }

    fn render_preview(&self, imported: &Imported, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut body = v_flex().gap_3();

        let mut parts: Vec<SharedString> = Vec::new();
        if imported.requests > 0 {
            parts.push(count_text(ItemKind::Request, imported.requests));
        }
        if self.source == Source::Postman && imported.folders > 0 {
            parts.push(count_text(ItemKind::Collection, imported.folders));
        }
        if !parts.is_empty() {
            body = body.child(div().text_sm().child(tf(
                "httpImport.summary",
                "{list} will be created in {place}.",
                &[("list", &join(&parts)), ("place", &self.place)],
            )));
        } else {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t("httpImport.noRequests", "No request in this file.")),
            );
        }
        if self.source == Source::Curl
            && let Some(carapace_core::config::TreeNode::Request { name, .. }) =
                imported.tree.first()
        {
            body = body.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.clone()),
            );
        }

        let new_vars = imported.new_variables();
        if new_vars > 0 {
            let scope = self.scope_label();
            body = body.child(
                Checkbox::new("http-import-variables")
                    .self_start()
                    .checked(self.add_variables)
                    .label(tf(
                        "httpImport.variables.add",
                        "Add {list} to {scope}",
                        &[
                            ("list", &count_text(ItemKind::Variable, new_vars)),
                            ("scope", &scope),
                        ],
                    ))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.add_variables = *checked;
                        if !*checked {
                            this.store_credentials = false;
                        }
                        cx.notify();
                    })),
            );
        }

        let credentials: Vec<&ImportedVariable> = imported.credentials().collect();
        if !credentials.is_empty() {
            let note = if new_vars > 0 && !self.add_variables {
                t(
                    "httpImport.credentials.noteNotAdded",
                    "They are not written in the requests, which refer to secret variables that are not added.",
                )
            } else {
                t(
                    "httpImport.credentials.note",
                    "They are not written in the requests. Each one goes into a secret variable that the requests refer to.",
                )
            };
            let mut list = v_flex().gap_1().text_sm();
            for v in &credentials {
                list = list.child(credential_label(v));
            }
            body = body.child(
                v_flex()
                    .gap_2()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(tf(
                        "httpImport.credentials.title",
                        "{count, plural, one {# credential found} other {# credentials found}}",
                        &[("count", &credentials.len().to_string())],
                    )))
                    .child(div().text_sm().text_color(muted).child(note))
                    .child(list)
                    .child(
                        Checkbox::new("http-import-credentials")
                            .self_start()
                            .checked(self.store_credentials && self.adds_variables())
                            .disabled(!self.adds_variables())
                            .label(t(
                                "httpImport.credentials.store",
                                "Store these credentials in the keychain",
                            ))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.store_credentials = *checked;
                                cx.notify();
                            })),
                    )
                    .when(self.adds_variables(), |section| {
                        section.child(div().text_xs().text_color(muted).child(t(
                            "httpImport.credentials.storeNote",
                            "Without it, the secret variables are created empty and you fill them in.",
                        )))
                    }),
            );
        }

        let conflicts = imported
            .variables
            .iter()
            .filter(|v| v.state != VarState::New)
            .count();
        if conflicts > 0 {
            body = body.child(div().text_sm().text_color(muted).child(tf(
                "httpImport.variables.existing",
                "{count, plural, one {# variable already exists here and is kept.} other {# variables already exist here and are kept.}}",
                &[("count", &conflicts.to_string())],
            )));
        }
        if !imported.undefined.is_empty() {
            body = body.child(div().text_sm().text_color(muted).child(tf(
                "httpImport.undefined",
                "Variables to define before sending: {names}",
                &[("names", &imported.undefined.join(", "))],
            )));
        }

        if !imported.notices.is_empty() {
            let mut lines: Vec<String> = imported
                .notices
                .iter()
                .take(8)
                .map(|n| format!("• {}", notice_text(n)))
                .collect();
            let more = imported.notices.len().saturating_sub(8) + imported.notices_more;
            if more > 0 {
                lines.push(
                    tf(
                        "httpImport.notices.more",
                        "and {count} more",
                        &[("count", &more.to_string())],
                    )
                    .to_string(),
                );
            }
            body = body.child(
                Alert::warning("http-import-notices", lines.join("\n"))
                    .title(t("httpImport.notices.title", "Not imported, or to check")),
            );
        }
        body.into_any_element()
    }

    /// "project Shop" or "Home": where the variables go.
    fn scope_label(&self) -> SharedString {
        match self.project_id.as_deref() {
            Some(_) => self
                .place
                .split(" / ")
                .next()
                .unwrap_or("")
                .to_owned()
                .into(),
            None => t("common.home", "Home"),
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(imported) = self.imported().cloned() else {
            return;
        };
        self.busy = true;
        cx.notify();
        let options = ApplyOptions {
            variables: self.adds_variables(),
            credentials: self.store_credentials && self.adds_variables(),
        };
        let (project, parent) = (self.project_id.clone(), self.parent_id.clone());
        let place = self.place.clone();
        let handle = window.window_handle();
        let me = cx.entity();
        let (store, secrets) = {
            let b = cx.backend();
            (b.store.clone(), b.secrets.clone())
        };
        call(
            async move {
                import::apply(
                    &store,
                    &secrets,
                    project.as_deref(),
                    parent.as_deref(),
                    &imported,
                    options,
                )
            },
            move |result: Result<import::Applied, CommandError>, cx| match result {
                Ok(done) => {
                    let mut parts: Vec<SharedString> = Vec::new();
                    if done.requests > 0 {
                        parts.push(count_text(ItemKind::Request, done.requests));
                    }
                    if done.collections > 0 {
                        parts.push(count_text(ItemKind::Collection, done.collections));
                    }
                    if done.variables > 0 {
                        parts.push(count_text(ItemKind::Variable, done.variables));
                    }
                    notify(
                        Notification::success(tf(
                            "httpImport.done.text",
                            "{list} created in {place}.",
                            &[("list", &join(&parts)), ("place", &place)],
                        ))
                        .title(t("httpImport.done.title", "Import done")),
                        cx,
                    );
                    if done.credentials_too_long > 0 {
                        notify(
                            notice::warning(t(
                                "httpImport.done.tooLong",
                                "A credential is too long for the system keychain and was left empty.",
                            ))
                            .title(t("httpImport.done.title", "Import done")),
                            cx,
                        );
                    }
                    let _ = handle.update(cx, |_, window, cx| {
                        window.close_dialog(cx);
                        if let Some(id) = &done.first_request {
                            crate::http::open(id.clone(), window, cx);
                        }
                    });
                }
                Err(e) => {
                    me.update(cx, |v, cx| {
                        v.busy = false;
                        cx.notify();
                    });
                    notify_error(t("httpImport.failed", "Import failed"), &e, cx);
                }
            },
            cx,
        );
    }
}

impl Render for HttpImportView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut body = v_flex().gap_3();
        match self.source {
            Source::Curl => {
                if let Some(editor) = &self.editor {
                    body = body
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(t("httpImport.curl.label", "Paste a curl command")),
                        )
                        .child(
                            div().h(px(150.)).child(
                                Editor::new(editor)
                                    .h_full()
                                    .aria_label(t("httpImport.curl.label", "Paste a curl command")),
                            ),
                        );
                }
            }
            Source::Postman => {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(self.file_name.clone()),
                );
            }
        }
        match &self.parsed {
            Some(Err(e)) => {
                body = body.child(Alert::error("http-import-error", error_text(e)));
            }
            Some(Ok(imported)) => {
                let imported = imported.clone();
                body = body.child(self.render_preview(&imported, cx));
            }
            None => {
                if self.source == Source::Curl {
                    body = body.child(div().text_sm().text_color(muted).child(t(
                        "httpImport.curl.hint",
                        "Bash, Windows cmd and PowerShell quoting are read. Shell variables are not expanded.",
                    )));
                }
            }
        }
        let can_import = self.can_import();
        body.child(
            DialogButtons::new()
                .child(
                    Button::new("http-import-cancel")
                        .label(t("common.cancel", "Cancel"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("http-import-submit")
                        .primary()
                        .label(t("httpImport.submit", "Import"))
                        .disabled(!can_import)
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
        )
    }
}

fn open_dialog(
    view: Entity<HttpImportView>,
    title: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .w(px(680.))
            .on_enter(|_, _| true)
            .child(view.clone())
    });
}

/// The curl dialog: paste, preview live, import into the given location.
pub fn import_curl(
    project_id: Option<String>,
    parent_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| {
        HttpImportView::new(
            Source::Curl,
            project_id,
            parent_id,
            None,
            String::new(),
            window,
            cx,
        )
    });
    open_dialog(
        view,
        t("httpImport.title.curl", "Import curl command"),
        window,
        cx,
    );
}

/// Picks a Postman file, reads and parses it off the UI thread, then opens the preview.
pub fn import_postman(project_id: Option<String>, parent_id: Option<String>, cx: &mut App) {
    pick_open(
        t("httpImport.title.postman", "Import Postman collection"),
        move |path, cx| {
            let Some(path) = path else {
                return;
            };
            let existing = AppModel::global(cx)
                .read(cx)
                .config
                .as_ref()
                .map(|c| import::scope_variables(c, project_id.as_deref()))
                .unwrap_or_default();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let read = cx.backend().blocking(move || {
                let bytes =
                    fsutil::read_regular_capped(&path, import::MAX_POSTMAN_BYTES as u64, true)
                        .map_err(|e| {
                            if e.kind() == std::io::ErrorKind::FileTooLarge {
                                None
                            } else {
                                Some(e.kind())
                            }
                        });
                match bytes {
                    Ok(bytes) => Ok(import::parse_postman(&bytes, &existing).map(Arc::new)),
                    Err(None) => Ok(Err(ImportError::TooLarge)),
                    Err(Some(_)) => Err(()),
                }
            });
            cx.spawn(async move |cx| {
                let result = read.await;
                cx.update(|cx| {
                    let parsed = match result {
                        Some(Ok(parsed)) => parsed,
                        Some(Err(())) => {
                            notify(
                                notice::error(t(
                                    "httpImport.readFailed",
                                    "The file could not be read.",
                                ))
                                .title(t("httpImport.title.postman", "Import Postman collection")),
                                cx,
                            );
                            return;
                        }
                        None => return,
                    };
                    if let Some(window) = crate::ui::any_window(cx) {
                        let _ = window.update(cx, |_, window, cx| {
                            let view = cx.new(|cx| {
                                HttpImportView::new(
                                    Source::Postman,
                                    project_id,
                                    parent_id,
                                    Some(parsed),
                                    name,
                                    window,
                                    cx,
                                )
                            });
                            open_dialog(
                                view,
                                t("httpImport.title.postman", "Import Postman collection"),
                                window,
                                cx,
                            );
                        });
                    }
                });
            })
            .detach();
        },
        cx,
    );
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::base::Root;
    use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext};

    use super::{HttpImportView, Source};
    use crate::backend::Backend;

    /// The curl dialog opens without a command: what is pasted later still adds its variables,
    /// and clearing the choice holds while the command is edited.
    #[gpui_kit::test]
    fn a_pasted_command_adds_its_variables_by_default(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            crate::model::init(cx);
        });
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let import = cx.new(|cx| {
                HttpImportView::new(Source::Curl, None, None, None, String::new(), window, cx)
            });
            view = Some(import.clone());
            Root::new(import, window, cx)
        });
        let view = view.unwrap();
        let paste = |command: &str, cx: &mut VisualTestContext| {
            view.update(cx, |v, cx| v.reparse(command.into(), cx));
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            view.read_with(cx, |v, _| (v.imported().is_some(), v.adds_variables()))
        };

        assert_eq!(paste("curl https://api.example.com", cx), (true, false));
        let with_token = "curl -H 'Authorization: Bearer demo' https://api.example.com";
        assert_eq!(paste(with_token, cx), (true, true));
        view.update(cx, |v, _| v.add_variables = false);
        assert_eq!(paste(&format!("{with_token}/orders"), cx), (true, false));
    }
}
