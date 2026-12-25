//! The request tab: method and URL bar, the request's sections, and its last response.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use carapace_core::config::VariableScope;
use carapace_core::config::model::{
    ApiKeyPlace, HttpMethod, Part, PartKind, Request, RequestAuth, RequestBody, RequestDefinition,
    RequestSettings, Row,
};
use carapace_core::error::CommandError;
use carapace_core::http::format::{self as pretty, Refusal, TextFormat};
use carapace_core::http::query::{self, Kept, QuerySplit};
use carapace_core::http::requests::{self, Preview};
use carapace_core::http::{self, HttpResult};
use carapace_core::vars;
use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable, SharedString,
    Subscription, Task, Window,
};

use super::format;
use super::history::{self, HistoryView};
use super::kv::KvRows;
use crate::backend::BackendExt as _;
use crate::i18n::{error_text, t, tf};
use crate::model::AppModel;
use crate::shell::workspace::{TabInfo, TabItem, TabStatus, Work};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Params,
    Headers,
    Body,
    Auth,
    Settings,
}

pub const SECTIONS: [Section; 5] = [
    Section::Params,
    Section::Headers,
    Section::Body,
    Section::Auth,
    Section::Settings,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    None,
    Raw,
    Json,
    Form,
    Multipart,
}

pub const BODY_KINDS: [BodyKind; 5] = [
    BodyKind::None,
    BodyKind::Raw,
    BodyKind::Json,
    BodyKind::Form,
    BodyKind::Multipart,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    None,
    Basic,
    Bearer,
    ApiKey,
}

pub const AUTH_KINDS: [AuthKind; 4] = [
    AuthKind::None,
    AuthKind::Basic,
    AuthKind::Bearer,
    AuthKind::ApiKey,
];

pub const API_KEY_PLACES: [ApiKeyPlace; 2] = [ApiKeyPlace::Header, ApiKeyPlace::Query];

/// The name an API key has until the user types another.
fn default_key_name(place: ApiKeyPlace) -> &'static str {
    match place {
        ApiKeyPlace::Header => "X-API-Key",
        ApiKeyPlace::Query => "api_key",
    }
}

/// What the line under the API key fields says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiKeyNote {
    SentAs(String),
    /// An enabled row of the same name is sent instead.
    Replaced(String),
}

pub const METHODS: [HttpMethod; 7] = [
    HttpMethod::Get,
    HttpMethod::Post,
    HttpMethod::Put,
    HttpMethod::Patch,
    HttpMethod::Delete,
    HttpMethod::Head,
    HttpMethod::Options,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseTab {
    Body,
    Headers,
    Request,
}

pub enum Phase {
    Idle,
    /// Opening the connection of the host the request is sent through.
    Connecting {
        host: SharedString,
        host_id: String,
        environment: Option<String>,
    },
    Sending {
        send_id: String,
        started: Instant,
    },
    Done(Box<HttpResult>),
    Failed(CommandError),
    /// `sent` is false when it was cancelled before the request left.
    Cancelled {
        sent: bool,
    },
}

static SENDS: AtomicUsize = AtomicUsize::new(0);

pub struct RequestView {
    pub request_id: String,
    pub(super) project_id: Option<String>,
    fallback_name: SharedString,
    pub(super) saved: RequestDefinition,
    pub(super) method: HttpMethod,
    pub(super) url: Entity<InputState>,
    /// The URL as loaded or as the last move of its query left it: only one edited since has
    /// its query moved to Params.
    settled_url: String,
    /// What the last move said, and the draft it left: it shows until the next edit.
    query_note: Option<(SharedString, RequestDefinition)>,
    pub(super) query: Entity<KvRows>,
    pub(super) headers: Entity<KvRows>,
    pub(super) body_kind: BodyKind,
    pub(super) body_text: Entity<EditorState>,
    pub(super) content_type: Entity<InputState>,
    pub(super) form: Entity<KvRows>,
    pub(super) parts: Entity<KvRows>,
    pub(super) auth_kind: AuthKind,
    pub(super) username: Entity<InputState>,
    pub(super) password: Entity<InputState>,
    pub(super) token: Entity<InputState>,
    pub(super) api_key_place: ApiKeyPlace,
    pub(super) api_key_name: Entity<InputState>,
    pub(super) api_key_value: Entity<InputState>,
    pub(super) follow_redirects: bool,
    pub(super) timeout: Entity<InputState>,
    pub(super) via_host_id: Option<String>,
    pub(super) section: Section,
    pub(super) response_tab: ResponseTab,
    pub(super) phase: Phase,
    pub(super) pretty: bool,
    /// The response's formatted body, keyed by response id; `None` inside when it does not
    /// format. Formatting runs off the UI thread.
    pretty_body: Option<(String, Option<String>)>,
    format_task: Task<()>,
    pub(super) response_body: Entity<EditorState>,
    /// The format a Format click on the Text body could not parse; cleared on the next edit.
    pub(super) format_failed: Option<(TextFormat, Refusal)>,
    body_format_task: Task<()>,
    pub(super) saving: bool,
    pub(super) save_error: Option<SharedString>,
    pub(super) saved_once: bool,
    pub(super) focus: FocusHandle,
    /// The history, shown in place of the response.
    pub(super) history: Option<Entity<HistoryView>>,
    pub(super) history_button: FocusHandle,
    /// Why the last send is not in the history.
    pub(super) not_recorded: Option<SharedString>,
    restored: Option<Restored>,
    /// The model has listed this request at least once.
    listed: bool,
    send_task: Task<()>,
    /// Waits for the connection of the host the request is sent through. Dropping it stops the
    /// connect unless another screen waits for the same one.
    connect_task: Task<()>,
    /// The project and environment of the last send.
    pub(super) sent_in: (Option<String>, Option<String>),
    save_task: Task<()>,
    tick: Task<()>,
    _watch: Vec<Subscription>,
}

fn text_input(
    value: &str,
    placeholder: &str,
    window: &mut Window,
    cx: &mut Context<RequestView>,
) -> Entity<InputState> {
    let placeholder = placeholder.to_owned();
    cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(value.to_owned())
            .placeholder(placeholder)
    })
}

/// A definition as the values of the tab's inputs. Kinds not in use hold their first values.
#[derive(Clone)]
struct Fields {
    body_kind: BodyKind,
    text: String,
    content_type: String,
    form: Vec<Row>,
    parts: Vec<Row>,
    auth_kind: AuthKind,
    username: String,
    password: String,
    token: String,
    api_key_place: ApiKeyPlace,
    api_key_name: String,
    api_key_value: String,
}

impl Fields {
    fn of(d: &RequestDefinition) -> Self {
        let mut f = Self {
            body_kind: BodyKind::None,
            text: String::new(),
            content_type: "text/plain".into(),
            form: Vec::new(),
            parts: Vec::new(),
            auth_kind: AuthKind::None,
            username: String::new(),
            password: String::new(),
            token: String::new(),
            api_key_place: ApiKeyPlace::Header,
            api_key_name: default_key_name(ApiKeyPlace::Header).into(),
            api_key_value: String::new(),
        };
        match &d.body {
            RequestBody::None => {}
            RequestBody::Raw { text, content_type } => {
                f.body_kind = BodyKind::Raw;
                f.text = text.clone();
                f.content_type = content_type.clone();
            }
            RequestBody::Json { text } => {
                f.body_kind = BodyKind::Json;
                f.text = text.clone();
            }
            RequestBody::Form { fields } => {
                f.body_kind = BodyKind::Form;
                f.form = fields.clone();
            }
            RequestBody::Multipart { parts } => {
                f.body_kind = BodyKind::Multipart;
                f.parts = parts_as_rows(parts);
            }
        }
        match &d.auth {
            RequestAuth::None => {}
            RequestAuth::Basic { username, password } => {
                f.auth_kind = AuthKind::Basic;
                f.username = username.clone();
                f.password = password.clone().unwrap_or_default();
            }
            RequestAuth::Bearer { token } => {
                f.auth_kind = AuthKind::Bearer;
                f.token = token.clone().unwrap_or_default();
            }
            RequestAuth::ApiKey { place, name, value } => {
                f.auth_kind = AuthKind::ApiKey;
                f.api_key_place = *place;
                f.api_key_name = name.clone();
                f.api_key_value = value.clone().unwrap_or_default();
            }
        }
        f
    }

    /// The fields this body and authentication do not use, taken from `other`.
    fn keeping_unused_of(mut self, other: Self) -> Self {
        match self.body_kind {
            BodyKind::Raw => {}
            BodyKind::Json => self.content_type = other.content_type,
            _ => (self.text, self.content_type) = (other.text, other.content_type),
        }
        if self.body_kind != BodyKind::Form {
            self.form = other.form;
        }
        if self.body_kind != BodyKind::Multipart {
            self.parts = other.parts;
        }
        if self.auth_kind != AuthKind::Basic {
            (self.username, self.password) = (other.username, other.password);
        }
        if self.auth_kind != AuthKind::Bearer {
            self.token = other.token;
        }
        if self.auth_kind != AuthKind::ApiKey {
            self.api_key_place = other.api_key_place;
            self.api_key_name = other.api_key_name;
            self.api_key_value = other.api_key_value;
        }
        self
    }
}

/// A request put back in the editor from its history, until the next edit, send or save.
pub(super) struct Restored {
    at: i64,
    /// The environment it was sent in.
    environment: Option<(String, String)>,
    definition: RequestDefinition,
    previous: RequestDefinition,
    /// Every field as it was, those `previous` does not use included.
    fields: Fields,
}

fn parts_as_rows(parts: &[Part]) -> Vec<Row> {
    parts
        .iter()
        .map(|p| Row {
            name: p.name.clone(),
            value: p.value.clone(),
            enabled: p.enabled,
        })
        .collect()
}

impl RequestView {
    pub fn new(request: Request, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let request_id = request.id.clone();
        let listed = AppModel::global(cx).read(cx).node(&request_id).is_some();
        let d = request.definition.clone();
        let url = text_input(&d.url, "https://${base_url}/users", window, cx);
        url.update(cx, |input, cx| input.focus(window, cx));
        let query = cx.new(|cx| KvRows::new(&d.query, "name", window, cx));
        let headers = cx.new(|cx| KvRows::new(&d.headers, "Header-Name", window, cx));
        let f = Fields::of(&d);
        let text = f.text;
        let body_text = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .default_value(text)
        });
        let content_type = text_input(&f.content_type, "text/plain", window, cx);
        let form = cx.new(|cx| KvRows::new(&f.form, "name", window, cx));
        let parts = cx.new(|cx| KvRows::new(&f.parts, "name", window, cx));
        let username = text_input(&f.username, "", window, cx);
        let password = text_input(&f.password, "${password}", window, cx);
        let token = text_input(&f.token, "${token}", window, cx);
        let api_key_name = text_input(&f.api_key_name, "", window, cx);
        let api_key_value = text_input(&f.api_key_value, "${api_key}", window, cx);
        let timeout = text_input(&d.settings.timeout_secs.to_string(), "30", window, cx);
        let response_body = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
        });

        let mut watch: Vec<Subscription> = [
            &url,
            &content_type,
            &username,
            &password,
            &token,
            &api_key_name,
            &api_key_value,
            &timeout,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe(input, |this: &mut Self, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    this.save_error = None;
                    this.format_failed = None;
                    cx.notify();
                }
            })
        })
        .collect();
        watch.push(cx.subscribe_in(
            &url,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                // Leaving the window is not leaving the field.
                InputEvent::Blur if window.is_window_active() => this.settle_query(window, cx),
                InputEvent::PressEnter { .. } => this.settle_query(window, cx),
                _ => {}
            },
        ));
        if let Some(connections) = crate::connect::Connections::global(cx) {
            watch.push(cx.observe(&connections, |this: &mut Self, _, cx| {
                if matches!(this.phase, Phase::Connecting { .. }) {
                    cx.notify();
                }
            }));
        }
        watch.push(cx.subscribe(&body_text, |this, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.format_failed = None;
                cx.notify();
            }
        }));
        for rows in [&query, &headers, &form, &parts] {
            watch.push(cx.observe(rows, |_, _, cx| cx.notify()));
        }
        watch.push(cx.observe_self(|this: &mut Self, cx| {
            if let Some(restored) = &this.restored
                && restored.definition != this.draft(cx)
            {
                this.restored = None;
                cx.notify();
            }
        }));
        watch.push(
            cx.observe(&AppModel::global(cx), |this: &mut Self, model, cx| {
                // Deleted with its collection or project: the tab goes too. Only once the model
                // has listed it, as a request just created reaches the model after its tab opens.
                let node = model.read(cx).node(&this.request_id);
                let listed = node.is_some();
                if let Some(node) = node {
                    // Moved to another scope: its variables and environments change with it.
                    this.project_id = node.project_id().map(str::to_owned);
                }
                if listed {
                    this.listed = true;
                } else if this.listed {
                    let id = this.request_id.clone();
                    cx.defer(move |cx| super::close_tab(&id, cx));
                }
                cx.notify();
            }),
        );
        watch.push(cx.on_release(|this: &mut Self, cx| {
            if let Phase::Done(r) = &this.phase {
                http::send::drop_response(&cx.backend().http, &r.response_id);
            }
            if let Phase::Sending { send_id, .. } = &this.phase {
                http::send::cancel(&cx.backend().http, send_id);
            }
        }));

        Self {
            request_id,
            project_id: request.project_id.clone(),
            fallback_name: request.name.clone().into(),
            saved: d.clone(),
            method: d.method,
            settled_url: d.url.clone(),
            query_note: None,
            url,
            query,
            headers,
            body_kind: f.body_kind,
            body_text,
            content_type,
            form,
            parts,
            auth_kind: f.auth_kind,
            username,
            password,
            token,
            api_key_place: f.api_key_place,
            api_key_name,
            api_key_value,
            follow_redirects: d.settings.follow_redirects,
            timeout,
            via_host_id: d.via_host_id.clone(),
            section: Section::Params,
            response_tab: ResponseTab::Body,
            phase: Phase::Idle,
            pretty: true,
            pretty_body: None,
            format_task: Task::ready(()),
            response_body,
            format_failed: None,
            body_format_task: Task::ready(()),
            saving: false,
            save_error: None,
            saved_once: false,
            focus: cx.focus_handle(),
            history: None,
            history_button: cx.focus_handle(),
            not_recorded: None,
            restored: None,
            listed,
            send_task: Task::ready(()),
            connect_task: Task::ready(()),
            sent_in: (None, None),
            save_task: Task::ready(()),
            tick: Task::ready(()),
            _watch: watch,
        }
    }

    /// The definition as currently typed.
    pub fn draft(&self, cx: &App) -> RequestDefinition {
        let v = |i: &Entity<InputState>| i.read(cx).value().to_string();
        let secret = |i: &Entity<InputState>| {
            let value = v(i).trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        let body = match self.body_kind {
            BodyKind::None => RequestBody::None,
            BodyKind::Raw => RequestBody::Raw {
                text: self.body_text.read(cx).value().to_string(),
                content_type: v(&self.content_type),
            },
            BodyKind::Json => RequestBody::Json {
                text: self.body_text.read(cx).value().to_string(),
            },
            BodyKind::Form => RequestBody::Form {
                fields: self.form.read(cx).values(cx),
            },
            BodyKind::Multipart => RequestBody::Multipart {
                parts: self
                    .parts
                    .read(cx)
                    .values(cx)
                    .into_iter()
                    .map(|r| Part {
                        kind: PartKind::Text,
                        name: r.name,
                        value: r.value,
                        enabled: r.enabled,
                    })
                    .collect(),
            },
        };
        let auth = match self.auth_kind {
            AuthKind::None => RequestAuth::None,
            AuthKind::Basic => RequestAuth::Basic {
                username: v(&self.username),
                password: secret(&self.password),
            },
            AuthKind::Bearer => RequestAuth::Bearer {
                token: secret(&self.token),
            },
            AuthKind::ApiKey => RequestAuth::ApiKey {
                place: self.api_key_place,
                name: v(&self.api_key_name),
                value: secret(&self.api_key_value),
            },
        };
        RequestDefinition {
            method: self.method,
            url: v(&self.url).trim().to_owned(),
            query: self.query.read(cx).values(cx),
            headers: self.headers.read(cx).values(cx),
            body,
            auth,
            settings: RequestSettings {
                follow_redirects: self.follow_redirects,
                timeout_secs: v(&self.timeout).trim().parse().unwrap_or(0),
            },
            via_host_id: self.via_host_id.clone(),
        }
    }

    fn fields(&self, cx: &App) -> Fields {
        let v = |i: &Entity<InputState>| i.read(cx).value().to_string();
        Fields {
            body_kind: self.body_kind,
            text: self.body_text.read(cx).value().to_string(),
            content_type: v(&self.content_type),
            form: self.form.read(cx).values(cx),
            parts: self.parts.read(cx).values(cx),
            auth_kind: self.auth_kind,
            username: v(&self.username),
            password: v(&self.password),
            token: v(&self.token),
            api_key_place: self.api_key_place,
            api_key_name: v(&self.api_key_name),
            api_key_value: v(&self.api_key_value),
        }
    }

    pub fn dirty(&self, cx: &App) -> bool {
        self.draft(cx) != self.saved
    }

    pub fn sending(&self) -> bool {
        matches!(self.phase, Phase::Sending { .. } | Phase::Connecting { .. })
    }

    /// Hosts the request can be sent through: those of its own scope, by name.
    pub fn via_hosts(&self, cx: &App) -> Vec<(String, SharedString)> {
        let model = AppModel::global(cx).read(cx);
        let Some(config) = model.config.as_ref() else {
            return Vec::new();
        };
        let mut hosts: Vec<(String, SharedString)> = config
            .nodes
            .iter()
            .filter_map(|n| n.as_host())
            .filter(|h| h.project_id == self.project_id)
            .map(|h| (h.id.clone(), h.name.clone().into()))
            .collect();
        hosts.sort_by_key(|(_, name)| name.to_lowercase());
        hosts
    }

    /// The chosen host to send through: `None` for direct, `Some(None)` when it is no longer
    /// a host of the request's scope.
    pub fn via(&self, cx: &App) -> Option<Option<(String, SharedString)>> {
        let id = self.via_host_id.as_deref()?;
        Some(self.via_hosts(cx).into_iter().find(|(h, _)| h == id))
    }

    pub fn set_via(&mut self, host_id: Option<String>, cx: &mut Context<Self>) {
        self.via_host_id = host_id;
        self.save_error = None;
        cx.notify();
    }

    pub fn name(&self, cx: &App) -> SharedString {
        AppModel::global(cx)
            .read(cx)
            .node(&self.request_id)
            .map(|n| SharedString::from(n.name().to_owned()))
            .unwrap_or_else(|| self.fallback_name.clone())
    }

    /// The environment a send uses: the project's active one; none at Home.
    pub fn environment(&self, cx: &App) -> Option<(String, String)> {
        let model = AppModel::global(cx).read(cx);
        let project = model.project(self.project_id.as_deref()?)?;
        let id = project.active_environment_id.as_deref()?;
        let env = project.environment(id)?;
        Some((env.id.clone(), env.name.clone()))
    }

    /// Moves the query typed in the URL to Params, or says why it stays. Does nothing to a URL
    /// that was not edited.
    pub(super) fn settle_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().trim().to_owned();
        if url == self.settled_url.trim() {
            return;
        }
        let existing = self.query.read(cx).rows.len();
        let mut settled = url.clone();
        let split = query::split(&url, existing, &|name| self.plain_variable(name, cx));
        let text = match split {
            QuerySplit::None => None,
            QuerySplit::Moved { url, rows } => {
                let count = rows.len().to_string();
                self.query
                    .update(cx, |query, cx| query.append(&rows, window, cx));
                self.url
                    .update(cx, |input, cx| input.set_value(url.clone(), window, cx));
                settled = url;
                Some(tf(
                    "requests.query.moved",
                    "{count, plural, one {# parameter} other {# parameters}} moved to Params.",
                    &[("count", &count)],
                ))
            }
            QuerySplit::Kept(Kept::NoValue { part }) => Some(tf(
                "requests.query.keptNoValue",
                "The query stays in the URL: “{part}” has no “=”.",
                &[("part", &format::shortened(&part))],
            )),
            QuerySplit::Kept(Kept::Invalid { part }) => Some(tf(
                "requests.query.keptInvalid",
                "The query stays in the URL: “{part}” is not valid.",
                &[("part", &format::shortened(&part))],
            )),
            QuerySplit::Kept(Kept::Encoded { name }) => Some(tf(
                "requests.query.keptEncoded",
                "The query stays in the URL: Params would encode the “%”, “&”, “+” or “#” in the value of {name}.",
                &[("name", &name)],
            )),
            QuerySplit::Kept(Kept::Full) => {
                // Tried again at the next send or save: rows may be gone by then.
                settled = self.settled_url.clone();
                Some(t(
                    "requests.query.keptFull",
                    "The query stays in the URL: Params holds 100 rows at most.",
                ))
            }
        };
        self.settled_url = settled;
        self.query_note = text.map(|text| (text, self.draft(cx)));
        cx.notify();
    }

    pub(super) fn query_note(&self, cx: &App) -> Option<SharedString> {
        let (text, draft) = self.query_note.as_ref()?;
        (*draft == self.draft(cx)).then(|| text.clone())
    }

    pub fn preview(&self, cx: &App) -> Preview {
        let mut draft = self.draft(cx);
        if draft.url != self.settled_url.trim() {
            draft = query::moved(draft, &|name| self.plain_variable(name, cx));
        }
        let env = self.environment(cx).map(|(id, _)| id);
        match AppModel::global(cx).read(cx).config.as_ref() {
            Some(config) => {
                requests::preview(config, self.project_id.as_deref(), env.as_deref(), &draft)
            }
            None => Preview {
                state: requests::PreviewState::Empty,
                url: String::new(),
                secrets: Vec::new(),
                plain_http_host: None,
            },
        }
    }

    pub fn focus_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.url.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = cx.entity();
        self.history =
            Some(cx.new(|cx| HistoryView::new(&request, self.request_id.clone(), window, cx)));
        cx.notify();
    }

    /// Back to the current response, on the History button.
    pub(super) fn close_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history = None;
        self.history_button.focus(window, cx);
        cx.notify();
    }

    /// The history gives way to a send. The focus stays in the tab, so its keys still work.
    fn leave_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(history) = self.history.take()
            && history
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        {
            self.focus.focus(window, cx);
        }
    }

    /// Puts a request of the history in the editor, unsaved. Asks first when that would lose
    /// changes.
    pub(super) fn restore(
        &mut self,
        definition: RequestDefinition,
        at: i64,
        environment: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dirty(cx) {
            self.put_back(definition, at, environment, window, cx);
            return;
        }
        let this = cx.entity().downgrade();
        history::confirm(
            t(
                "history.restoreConfirm.title",
                "Replace your unsaved changes?",
            ),
            tf(
                "history.restoreConfirm.text",
                "{name} has changes you did not save. Restoring the request of {time} replaces them in the editor.",
                &[("name", &self.name(cx)), ("time", &history::when(at))],
            ),
            t("history.restoreConfirm.yes", "Replace"),
            move |window, cx| {
                let (definition, environment) = (definition.clone(), environment.clone());
                let _ = this.update(cx, |this, cx| {
                    this.put_back(definition, at, environment, window, cx)
                });
            },
            window,
            cx,
        );
    }

    fn put_back(
        &mut self,
        definition: RequestDefinition,
        at: i64,
        environment: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.draft(cx);
        let fields = self.fields(cx);
        let shown = Fields::of(&definition).keeping_unused_of(fields.clone());
        self.load(&definition, shown, window, cx);
        self.restored = Some(Restored {
            at,
            environment,
            // As the inputs give it back, to tell the next edit.
            definition: self.draft(cx),
            previous,
            fields,
        });
        self.focus_url(window, cx);
        cx.notify();
    }

    pub(super) fn undo_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(restored) = self.restored.take() else {
            return;
        };
        self.load(&restored.previous, restored.fields, window, cx);
        self.focus_url(window, cx);
        cx.notify();
    }

    /// What was restored, and what a send now does differently.
    pub(super) fn restored_note(&self, cx: &App) -> Option<SharedString> {
        let restored = self.restored.as_ref()?;
        let mut text = tf(
            "history.restored",
            "Request of {time} restored, not saved.",
            &[("time", &history::when(restored.at))],
        )
        .to_string();
        let more = match (&restored.environment, self.environment(cx)) {
            (Some((id, _)), Some((now, _))) if *id == now => None,
            (None, None) => None,
            (Some((_, from)), Some((_, to))) => Some(tf(
                "history.restoredEnv",
                "It was sent in {from}; Send now uses {to}.",
                &[("from", from), ("to", &to)],
            )),
            (Some((_, from)), None) => Some(tf(
                "history.restoredNoEnv",
                "It was sent in {from}; no environment is active now.",
                &[("from", from)],
            )),
            (None, Some((_, to))) => Some(tf(
                "history.restoredFromNone",
                "It was sent without an environment; Send now uses {to}.",
                &[("to", &to)],
            )),
        };
        if let Some(more) = more {
            text.push(' ');
            text.push_str(&more);
        }
        Some(text.into())
    }

    /// Shows `d` in the inputs. The saved request stays as it is.
    fn load(
        &mut self,
        d: &RequestDefinition,
        f: Fields,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (input, value) in [
            (&self.url, d.url.clone()),
            (&self.content_type, f.content_type),
            (&self.username, f.username),
            (&self.password, f.password),
            (&self.token, f.token),
            (&self.api_key_name, f.api_key_name),
            (&self.api_key_value, f.api_key_value),
            (&self.timeout, d.settings.timeout_secs.to_string()),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        for (rows, values) in [
            (&self.query, &d.query),
            (&self.headers, &d.headers),
            (&self.form, &f.form),
            (&self.parts, &f.parts),
        ] {
            rows.update(cx, |rows, cx| rows.set(values, window, cx));
        }
        self.body_text
            .update(cx, |editor, cx| editor.set_value(f.text, window, cx));
        self.method = d.method;
        self.body_kind = f.body_kind;
        self.auth_kind = f.auth_kind;
        self.api_key_place = f.api_key_place;
        self.follow_redirects = d.settings.follow_redirects;
        self.via_host_id = d.via_host_id.clone();
        self.settled_url = d.url.clone();
        self.query_note = None;
        self.save_error = None;
        self.format_failed = None;
        self.body_format_task = Task::ready(());
    }

    pub fn set_method(&mut self, method: HttpMethod, cx: &mut Context<Self>) {
        self.method = method;
        cx.notify();
    }

    pub fn set_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        cx.notify();
    }

    pub fn set_body_kind(&mut self, kind: BodyKind, cx: &mut Context<Self>) {
        self.body_kind = kind;
        self.format_failed = None;
        cx.notify();
    }

    pub fn set_auth_kind(&mut self, kind: AuthKind, cx: &mut Context<Self>) {
        self.auth_kind = kind;
        cx.notify();
    }

    pub fn set_api_key_place(
        &mut self,
        place: ApiKeyPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.api_key_name.read(cx).value() == default_key_name(self.api_key_place) {
            self.api_key_name.update(cx, |input, cx| {
                input.set_value(default_key_name(place), window, cx)
            });
        }
        self.api_key_place = place;
        cx.notify();
    }

    /// `template` with its plain variables resolved under the active environment.
    fn plain_variable(&self, name: &str, cx: &App) -> Option<String> {
        self.plain_text(&format!("${{{name}}}"), cx)
    }

    fn plain_text(&self, template: &str, cx: &App) -> Option<String> {
        let config = AppModel::global(cx).read(cx).config.as_ref()?;
        let env = self.environment(cx).map(|(id, _)| id);
        requests::plain_text(config, self.project_id.as_deref(), env.as_deref(), template)
    }

    /// The API key's name once resolved; `None` while a variable of it is missing or secret.
    pub(super) fn resolved_key_name(&self, cx: &App) -> Option<String> {
        self.plain_text(&self.api_key_name.read(cx).value(), cx)
            .map(|name| name.trim().to_owned())
    }

    /// `None` while the key has no usable name or value.
    pub(super) fn api_key_note(&self, cx: &App) -> Option<ApiKeyNote> {
        let place = self.api_key_place;
        let name = self.resolved_key_name(cx)?;
        vars::api_key_name(place, &name).ok()?;
        vars::single_reference(self.api_key_value.read(cx).value().trim())?;
        let rows = match place {
            ApiKeyPlace::Header => &self.headers,
            ApiKeyPlace::Query => &self.query,
        };
        let replaced = rows.read(cx).values(cx).iter().any(|row| {
            row.enabled
                && self
                    .plain_text(&row.name, cx)
                    .is_some_and(|n| vars::replaces_api_key(place, &n, &name))
        }) || (place == ApiKeyPlace::Query
            && self
                .plain_text(&self.url.read(cx).value(), cx)
                .is_some_and(|url| query::has_parameter(&url, &name)));
        Some(if replaced {
            ApiKeyNote::Replaced(name)
        } else {
            ApiKeyNote::SentAs(match place {
                ApiKeyPlace::Header => format!("{name}: {}", http::MASK),
                ApiKeyPlace::Query => format!("{name}={}", http::MASK),
            })
        })
    }

    pub fn set_follow_redirects(&mut self, on: bool, cx: &mut Context<Self>) {
        self.follow_redirects = on;
        cx.notify();
    }

    pub fn set_pretty(&mut self, pretty: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.pretty = pretty;
        self.show_body(window, cx);
        cx.notify();
    }

    /// The format the Text body is in: its content type, or the text itself when that is
    /// blank or `text/plain` (the default, often left as is when pasting JSON or XML).
    pub(super) fn raw_body_format(&self, cx: &App) -> Option<TextFormat> {
        let content_type = self.content_type.read(cx).value();
        let essence = content_type.split(';').next().unwrap_or("").trim();
        if essence.is_empty() || essence.eq_ignore_ascii_case("text/plain") {
            pretty::sniff(&self.body_text.read(cx).value())
        } else {
            pretty::from_content_type(&content_type)
        }
    }

    /// Formats a JSON or Text body; references stay where they were. A Text body that does
    /// cannot be formatted is left as typed and `format_failed` says why.
    pub fn format_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let format = match self.body_kind {
            BodyKind::Json => TextFormat::Json,
            BodyKind::Raw => match self.raw_body_format(cx) {
                Some(f) if f.editable() => f,
                _ => return,
            },
            _ => return,
        };
        let text = self.body_text.read(cx).value().to_string();
        let source = text.clone();
        let formatting = cx
            .background_executor()
            .spawn(async move { pretty::format_template(format, &source) });
        self.body_format_task = cx.spawn_in(window, async move |this, cx| {
            let formatted = formatting.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Typed over while it ran: the result no longer fits the text.
                if this.body_text.read(cx).value() != text.as_str() {
                    return;
                }
                match formatted {
                    Ok(formatted) => {
                        this.body_text
                            .update(cx, |editor, cx| editor.set_value(formatted, window, cx));
                        this.format_failed = None;
                    }
                    Err(refusal) => this.format_failed = Some((format, refusal)),
                }
                cx.notify();
            });
        });
    }

    /// The body text of the response as the code view shows it: formatted once Pretty is on
    /// and the formatter has finished, as received otherwise.
    pub fn shown_body(&self) -> Option<String> {
        let Phase::Done(result) = &self.phase else {
            return None;
        };
        let http::BodyView::Text { text, .. } = &result.body else {
            return None;
        };
        if self.pretty
            && let Some((id, Some(formatted))) = &self.pretty_body
            && *id == result.response_id
        {
            return Some(formatted.clone());
        }
        Some(text.clone())
    }

    fn show_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.shown_body().unwrap_or_default();
        self.response_body
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        if !self.pretty {
            return;
        }
        let Phase::Done(result) = &self.phase else {
            self.format_task = Task::ready(());
            return;
        };
        let http::BodyView::Text {
            text, content_type, ..
        } = &result.body
        else {
            self.format_task = Task::ready(());
            return;
        };
        if self
            .pretty_body
            .as_ref()
            .is_some_and(|(id, _)| *id == result.response_id)
        {
            return;
        }
        self.format_task = Task::ready(());
        let Some(format) = pretty::detect(content_type.as_deref(), text) else {
            return;
        };
        let id = result.response_id.clone();
        let text = text.clone();
        let formatting = cx
            .background_executor()
            .spawn(async move { pretty::pretty(format, &text) });
        self.format_task = cx.spawn_in(window, async move |this, cx| {
            let formatted = formatting.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pretty_body = Some((id, formatted));
                this.show_body(window, cx);
                cx.notify();
            });
        });
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending() {
            return;
        }
        self.settle_query(window, cx);
        self.restored = None;
        self.not_recorded = None;
        self.leave_history(window, cx);
        let draft = self.draft(cx);
        let environment = self.environment(cx).map(|(id, _)| id);
        self.sent_in = (self.project_id.clone(), environment.clone());
        // A host that is gone goes straight to the send, which refuses it with its reason.
        let Some(Some((host_id, host))) = self.via(cx) else {
            self.start_send(draft, environment, window, cx);
            return;
        };
        if let Phase::Done(previous) = &self.phase {
            http::send::drop_response(&cx.backend().http, &previous.response_id);
        }
        self.phase = Phase::Connecting {
            host: host.clone(),
            host_id: host_id.clone(),
            environment: environment.clone(),
        };
        cx.notify();
        // Already connected: returns at once. Otherwise the usual prompts (host key,
        // credentials), never a silent connect.
        let connecting = crate::connect::connect(host_id, environment.clone(), window, cx);
        self.connect_task = cx.spawn_in(window, async move |this, cx| {
            let result = connecting.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(_) => this.start_send(draft, environment, window, cx),
                Err(e) if e.code == "cancelled" => {
                    this.phase = Phase::Cancelled { sent: false };
                    cx.notify();
                }
                // The connect flow has already told the user why.
                Err(_) => {
                    this.phase = Phase::Failed(CommandError::new(
                        "not_connected",
                        carapace_core::text!(
                            "errors.http.viaNotConnected",
                            "{host} is not connected",
                            host = host.as_ref()
                        ),
                    ));
                    cx.notify();
                }
            });
        });
    }

    fn start_send(
        &mut self,
        draft: RequestDefinition,
        environment: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend = cx.backend();
        let (store, secrets, client, ssh, history) = (
            backend.store.clone(),
            backend.secrets.clone(),
            backend.http.clone(),
            backend.ssh.clone(),
            backend.history.clone(),
        );
        if let Phase::Done(previous) = &self.phase {
            http::send::drop_response(&client, &previous.response_id);
        }
        let send_id = format!(
            "{}:{}",
            self.request_id,
            SENDS.fetch_add(1, Ordering::Relaxed)
        );
        let request_id = self.request_id.clone();
        let id = send_id.clone();
        let running = backend.spawn(async move {
            http::send::send(
                &store,
                &secrets,
                &client,
                &ssh,
                &history,
                &request_id,
                &draft,
                environment.as_deref(),
                &id,
            )
            .await
        });
        self.phase = Phase::Sending {
            send_id,
            started: Instant::now(),
        };
        self.send_task = cx.spawn_in(window, async move |this, cx| {
            let (result, recording) = match running.await {
                Some(sending) => (sending.result, sending.recording),
                None => (
                    Err(CommandError::new(
                        "unknown",
                        "the send stopped before it finished",
                    )),
                    None,
                ),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.phase = match result {
                    Ok(r) => Phase::Done(Box::new(r)),
                    Err(e) if e.code == "cancelled" => Phase::Cancelled { sent: true },
                    Err(e) => Phase::Failed(e),
                };
                this.tick = Task::ready(());
                this.show_body(window, cx);
                cx.notify();
            });
            let Some(recording) = recording else { return };
            if let Ok(recorded) = recording.await {
                let _ = this.update(cx, |this, cx| {
                    this.not_recorded = recorded.err().and_then(history::not_recorded);
                    if let Some(history) = &this.history {
                        history.update(cx, |history, cx| history.reload(cx));
                    }
                    cx.notify();
                });
            }
        });
        self.tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        match &self.phase {
            Phase::Sending { send_id, .. } => http::send::cancel(&cx.backend().http, send_id),
            Phase::Connecting { .. } => {
                self.connect_task = Task::ready(());
                self.phase = Phase::Cancelled { sent: false };
                cx.notify();
            }
            _ => {}
        }
    }

    /// The variables page that gives a refused send what it lacks: its scope, the variable to
    /// focus and the button that opens it.
    pub(super) fn variables_to_open(
        &self,
        e: &CommandError,
        cx: &App,
    ) -> Option<(VariableScope, Option<String>, SharedString)> {
        let text = |name: &str| e.params.get(name).and_then(|v| v.as_str());
        let (project, environment) = &self.sent_in;
        let environment = project.as_deref().zip(environment.as_deref());
        let (level, name) = match e.code {
            "secret_not_set" => (text("level")?, text("name").map(str::to_owned)),
            "missing_variables" if environment.is_some() => ("environment", None),
            "missing_variables" if project.is_some() => ("project", None),
            "missing_variables" => ("global", None),
            _ => return None,
        };
        // An environment deleted since then has no page.
        let named = environment
            .filter(|_| level == "environment")
            .and_then(|(p, env)| {
                let found = AppModel::global(cx).read(cx).project(p)?.environment(env)?;
                Some((p.to_owned(), env.to_owned(), found.name.clone()))
            });
        if let Some((project_id, environment_id, env)) = named {
            return Some((
                VariableScope::Environment {
                    project_id,
                    environment_id,
                },
                name,
                tf(
                    "requests.error.openEnv",
                    "Open {env} variables",
                    &[("env", &env)],
                ),
            ));
        }
        match project {
            Some(project_id) if level != "global" => Some((
                VariableScope::Project {
                    project_id: project_id.clone(),
                },
                name,
                t("requests.error.openProject", "Open project variables"),
            )),
            _ => Some((
                VariableScope::Global,
                name,
                t("requests.error.openGlobal", "Open global variables"),
            )),
        }
    }

    pub fn send_or_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending() {
            self.cancel(cx);
        } else {
            self.send(window, cx);
        }
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A running save keeps its task: replacing it would drop its completion.
        if self.saving {
            return;
        }
        let saved = self.save_then(window, cx);
        self.save_task = cx.spawn(async move |_, _| {
            saved.await;
        });
    }

    /// Saves the draft; the task tells whether it was written.
    pub fn save_then(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        if self.saving {
            return Task::ready(false);
        }
        self.settle_query(window, cx);
        self.restored = None;
        let draft = self.draft(cx);
        let store = cx.backend().store.clone();
        let id = self.request_id.clone();
        let saving = cx
            .backend()
            .spawn(async move { requests::update(&store, &id, &draft) });
        self.saving = true;
        self.save_error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = saving.await.unwrap_or_else(|| {
                Err(CommandError::new(
                    "unknown",
                    "the save stopped before it finished",
                ))
            });
            this.update(cx, |this, cx| {
                this.saving = false;
                let saved = match result {
                    Ok(request) => {
                        this.saved = request.definition;
                        this.saved_once = true;
                        AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
                        true
                    }
                    Err(e) => {
                        this.save_error = Some(tf(
                            "requests.bar.saveError",
                            "Not saved: {error}",
                            &[("error", &error_text(&e))],
                        ));
                        false
                    }
                };
                cx.notify();
                saved
            })
            .unwrap_or(false)
        })
    }

    #[cfg(test)]
    pub fn cancelled_for_tests(&self) -> Option<bool> {
        match self.phase {
            Phase::Cancelled { sent } => Some(sent),
            _ => None,
        }
    }

    pub fn copy_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::component::notification::Notification;
        let Some(text) = self.shown_body() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.push_notification(
            Notification::success(t("requests.response.copied", "Body copied")),
            cx,
        );
    }

    /// Asks where to save the body as received (decoded, unmasked), then writes it there.
    pub fn save_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Phase::Done(result) = &self.phase else {
            return;
        };
        let response_id = result.response_id.clone();
        let truncated = matches!(
            result.body,
            http::BodyView::Text {
                stopped_at_cap: true,
                ..
            } | http::BodyView::Binary {
                stopped_at_cap: true,
                ..
            }
        );
        let backend = cx.backend();
        let client = backend.http.clone();
        let home = backend.store.dir().to_path_buf();
        let Some(name) = http::send::body_file_name(&client, &response_id) else {
            let gone = t(
                "errors.http.responseGone",
                "the response is no longer available; send the request again",
            );
            notify_save_failed(gone, window, cx);
            return;
        };
        let start = std::env::home_dir()
            .map(|h| h.join("Downloads"))
            .filter(|d| d.is_dir())
            .or_else(std::env::home_dir)
            .unwrap_or_default();
        let picked = cx.prompt_for_new_path(&start, Some(&name));
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            // File I/O off the UI thread; the picked path never leaves this machine.
            let (tx, rx) = futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(http::send::save_body(&client, &home, &response_id, path));
            });
            let result = rx.await.unwrap_or_else(|_| {
                Err(CommandError::new(
                    "unknown",
                    "the save stopped before it finished",
                ))
            });
            let _ = cx.update(|window, cx| match result {
                Ok(file) => {
                    use gpui_kit::component::WindowExt as _;
                    use gpui_kit::component::notification::Notification;
                    let text = if truncated {
                        tf(
                            "requests.response.savedTruncated",
                            "Saved {file}. Only the first {size} was received.",
                            &[
                                ("file", &file),
                                ("size", &format::size(http::KEEP_CAP as u64)),
                            ],
                        )
                    } else {
                        tf(
                            "requests.response.saved",
                            "Saved {file}",
                            &[("file", &file)],
                        )
                    };
                    window.push_notification(Notification::success(text), cx);
                }
                Err(e) => notify_save_failed(error_text(&e), window, cx),
            });
        })
        .detach();
    }
}

fn notify_save_failed(message: SharedString, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::notification::Notification;
    window.push_notification(
        Notification::error(message).title(t("requests.response.saveFailed", "Body not saved")),
        cx,
    );
}

impl Focusable for RequestView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabItem for RequestView {
    fn tab_info(&self, cx: &App) -> TabInfo {
        let name = self.name(cx);
        let dirty = self.dirty(cx);
        let mut description = vec![name.clone()];
        let state = match &self.phase {
            Phase::Sending { .. } | Phase::Connecting { .. } => {
                description.push(t("requests.tab.sending", "sending"));
                Work::Running
            }
            Phase::Failed(e) => {
                let reason = super::response::failure(e).0;
                description.push(tf(
                    "requests.tab.failed",
                    "failed: {reason}",
                    &[("reason", &reason)],
                ));
                Work::Failed
            }
            Phase::Idle | Phase::Done(_) | Phase::Cancelled { .. } => Work::Idle,
        };
        if dirty {
            description.push(t("requests.tab.unsaved", "unsaved changes"));
        }
        TabInfo {
            title: if dirty {
                format!("{name} \u{2022}").into()
            } else {
                name
            },
            status: TabStatus::Work {
                state,
                description: description.join(", ").into(),
            },
            host_id: None,
        }
    }
}
