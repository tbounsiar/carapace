//! The import dialog: the file's facts, the three strategies and what each changes, then the
//! result with its undo.

use carapace_core::data_transfer::ops::{self, FileScopeView, ImportPreview, ImportResult};
use carapace_core::data_transfer::plan::{
    ChangeValue, Destination, ImportPlan, ItemKind, JumpView, RouteChange, Row, SecretScope,
    SecretSent, SentBy, Strategy,
};
use carapace_core::error::CommandError;
use carapace_core::text::Text;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogButtonProps, DialogFooter};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px, rems,
};

use super::{count_text, join, kind_label, notify_error, pick_open};
use crate::backend::BackendExt;
use crate::i18n::{error_text, t, tf};
use crate::manage::call;
use crate::model::AppModel;
use crate::ui::notify;

pub struct ImportView {
    preview: ImportPreview,
    strategy: Strategy,
    trust: bool,
    /// Hosts losing their jump host, and requests the host they go through, were accepted.
    direct: bool,
    busy: bool,
    /// The data changed since the preview, which was computed again.
    refreshed: bool,
    result: Option<ImportResult>,
}

fn text_of(text: &Text) -> SharedString {
    error_text(&CommandError::new("invalid_input", text.clone()))
}

fn strategy_label(s: Strategy) -> SharedString {
    match s {
        Strategy::Merge => t("dataTransfer.strategy.merge", "Merge"),
        Strategy::Replace => t("dataTransfer.strategy.replace", "Replace"),
        Strategy::Duplicate => t("dataTransfer.strategy.duplicate", "Keep both"),
    }
}

impl ImportView {
    fn plan(&self) -> &ImportPlan {
        match self.strategy {
            Strategy::Merge => &self.preview.plans.merge,
            Strategy::Replace => &self.preview.plans.replace,
            Strategy::Duplicate => &self.preview.plans.duplicate,
        }
    }

    fn strategy_note(&self, s: Strategy) -> SharedString {
        match s {
            Strategy::Merge => t(
                "dataTransfer.import.mergeNote",
                "Add new items, update matching ones, keep the rest",
            ),
            Strategy::Duplicate => t(
                "dataTransfer.import.duplicateNote",
                "Import matching items as copies",
            ),
            Strategy::Replace => match &self.preview.file.scope {
                FileScopeView::Project { project_name } => tf(
                    "dataTransfer.replaceNote.project",
                    "Make {name} exactly like the file",
                    &[("name", project_name)],
                ),
                FileScopeView::Home => t(
                    "dataTransfer.replaceNote.home",
                    "Make Home and global variables exactly like the file",
                ),
                FileScopeView::All => t(
                    "dataTransfer.replaceNote.all",
                    "Make all your data exactly like the file",
                ),
            },
        }
    }

    /// Nothing blocks it, and what sends secrets or connections elsewhere was accepted.
    fn can_apply(&self) -> bool {
        let plan = self.plan();
        !self.busy
            && self.result.is_none()
            && plan.blocking.is_empty()
            && !nothing(plan)
            && (plan.secrets_sent_to.is_empty() || self.trust)
            && (self.direct || !plan.route_changes.iter().any(RouteChange::makes_direct))
    }

    fn render_preview(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let scope = match &self.preview.file.scope {
            FileScopeView::Project { project_name } => tf(
                "dataTransfer.scope.project",
                "Project “{name}”",
                &[("name", project_name)],
            ),
            FileScopeView::Home => t("dataTransfer.scope.home", "Home"),
            FileScopeView::All => t("dataTransfer.scope.all", "Everything"),
        };
        let mut facts = format!("{} · {scope}", self.preview.file_name);
        if let Some(date) = &self.preview.file.exported_at {
            facts.push_str(&format!(
                " · {}",
                tf(
                    "dataTransfer.import.exported",
                    "exported {date}",
                    &[("date", date.get(..10).unwrap_or(date))]
                )
            ));
        }
        let selected = Strategy::ALL.iter().position(|s| *s == self.strategy);
        let mut body = v_flex()
            .gap_3()
            .child(div().text_sm().text_color(muted).child(facts));
        if self.refreshed {
            body = body.child(Alert::info(
                "import-refreshed",
                t(
                    "dataTransfer.import.refreshed",
                    "Your data changed since this preview. The preview was updated.",
                ),
            ));
        }
        body = body
            .child(div().font_weight(FontWeight::SEMIBOLD).child(t(
                "dataTransfer.import.legend",
                "If an item already exists here",
            )))
            .child(
                RadioGroup::vertical("import-strategy")
                    .selected_index(selected)
                    .children(Strategy::ALL.map(|s| {
                        Radio::new(format!("import-{s:?}")).label(format!(
                            "{} — {}",
                            strategy_label(s),
                            self.strategy_note(s)
                        ))
                    }))
                    .on_click(cx.listener(|this, index: &usize, _, cx| {
                        this.strategy = Strategy::ALL[*index];
                        this.trust = false;
                        this.direct = false;
                        cx.notify();
                    })),
            );
        let plan = self.plan().clone();
        if !plan.blocking.is_empty() {
            let reasons: Vec<String> = plan
                .blocking
                .iter()
                .map(|r| text_of(r).to_string())
                .collect();
            body = body.child(Alert::error(
                "import-blocking",
                tf(
                    "dataTransfer.import.blocking",
                    "This import cannot be done with {strategy}: {reasons}.",
                    &[
                        ("strategy", &strategy_label(self.strategy)),
                        ("reasons", &reasons.join("; ")),
                    ],
                ),
            ));
        } else if nothing(&plan) {
            body = body.child(Alert::info(
                "import-nothing",
                t(
                    "dataTransfer.import.nothing",
                    "Nothing to import: this computer already has everything in the file.",
                ),
            ));
        } else {
            body = body
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t("dataTransfer.import.caption", "What changes")),
                )
                .child(rows_table(&plan.rows, muted));
        }
        let (direct, changed): (Vec<_>, Vec<_>) =
            plan.route_changes.iter().partition(|c| c.makes_direct());
        let route_lines =
            |changes: Vec<&RouteChange>| changes.into_iter().map(route_line).collect();
        if !changed.is_empty() {
            body = body.child(full_list("import-routes", route_lines(changed), cx));
        }
        if !plan.missing_jump_hosts.is_empty() {
            let missing = t(
                "dataTransfer.detail.jumpMissing",
                "Jump host missing: this host will not connect until you choose one",
            );
            let lines = plan
                .missing_jump_hosts
                .iter()
                .map(|m| format!("{} — {missing}", place(&m.location, &m.host)).into())
                .collect();
            body = body.child(div().text_color(cx.theme().danger).child(full_list(
                "import-missing-jumps",
                lines,
                cx,
            )));
        }
        if !plan.affected_connected_hosts.is_empty() {
            let names = host_names(&plan.affected_connected_hosts, cx);
            let count = plan.affected_connected_hosts.len().to_string();
            body = body.child(
                Alert::warning(
                    "import-connections",
                    tf(
                        "dataTransfer.import.connectionsBody",
                        "{names} {count, plural, one {is deleted, moved to another project, open in a deleted environment or reached through such a host. It is disconnected.} other {are deleted, moved to another project, open in a deleted environment or reached through such a host. They are disconnected.}}",
                        &[("names", &names), ("count", &count)],
                    ),
                )
                .title(tf(
                    "dataTransfer.import.connectionsTitle",
                    "{count, plural, one {# connected host is affected} other {# connected hosts are affected}}",
                    &[("count", &count)],
                )),
            );
        }
        if plan.secret_values_deleted > 0 || plan.saved_secret_hosts > 0 {
            body = body.child(Alert::warning(
                "import-deleted-secrets",
                t(
                    "dataTransfer.confirm.secretsDeleted",
                    "Secret values and saved passwords will be deleted from this computer.",
                ),
            ));
        }
        if !plan.needs_secret.is_empty() {
            let lines = plan.needs_secret.iter().map(|n| {
                div().text_sm().child(tf(
                    "dataTransfer.needsSecret.line",
                    "{name} ({scope}) — used by {count, plural, one {# host} other {# hosts}}",
                    &[
                        ("name", &n.name),
                        ("scope", &scope_text(&n.scope)),
                        ("count", &(n.host_count + n.request_count).to_string()),
                    ],
                ))
            });
            body = body.child(
                v_flex()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t(
                        "dataTransfer.import.secretsTitle",
                        "Secrets to set after importing",
                    )))
                    .children(lines)
                    .child(div().text_sm().text_color(muted).child(t(
                        "dataTransfer.import.askedWhenConnecting",
                        "You will be asked for them when connecting until you set them in Variables.",
                    ))),
            );
        }
        if !plan.secrets_sent_to.is_empty() {
            let line = |s: &SecretSent| {
                let (from, to) = destinations(s.from.as_ref(), &s.to);
                match &from {
                    Some(from) => tf(
                        "dataTransfer.secretsSent.lineFrom",
                        "{host} will send {variable} to {to} instead of {from}",
                        &[
                            ("host", &s.host),
                            ("variable", &s.variable),
                            ("to", &to),
                            ("from", from),
                        ],
                    ),
                    None => tf(
                        "dataTransfer.secretsSent.line",
                        "{host} will send {variable} to {to}",
                        &[("host", &s.host), ("variable", &s.variable), ("to", &to)],
                    ),
                }
            };
            let lines = plan.secrets_sent_to.iter().map(line).collect();
            body = body.child(
                v_flex()
                    .gap_1()
                    .child(Alert::warning(
                        "import-secrets-sent",
                        t(
                            "dataTransfer.import.secretsWarning",
                            "Saved secrets will go to new servers",
                        ),
                    ))
                    .child(full_list("import-secret-lines", lines, cx))
                    .child(
                        Checkbox::new("import-trust")
                            .self_start()
                            .checked(self.trust)
                            .label(t("dataTransfer.import.trust", "I trust these servers"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.trust = *checked;
                                cx.notify();
                            })),
                    ),
            );
        }
        if !direct.is_empty() {
            body = body.child(
                v_flex()
                    .gap_1()
                    .child(Alert::warning(
                        "import-made-direct",
                        t(
                            "dataTransfer.import.directWarning",
                            "These will connect directly, without the host they go through",
                        ),
                    ))
                    .child(full_list("import-direct-lines", route_lines(direct), cx))
                    .child(
                        Checkbox::new("import-direct")
                            .self_start()
                            .checked(self.direct)
                            .label(t("dataTransfer.import.direct", "Connect them directly"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.direct = *checked;
                                cx.notify();
                            })),
                    ),
            );
        }
        body.child(div().text_sm().text_color(muted).child(t(
            "dataTransfer.import.backupNote",
            "A backup of your current data is saved first.",
        )))
        .into_any_element()
    }

    fn render_result(&self, result: &ImportResult, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut body = v_flex().gap_2();
        let sentences = summary(&result.rows);
        if sentences.is_empty() {
            body = body.child(div().child(t("dataTransfer.summary.nothing", "Nothing changed.")));
        }
        body = body.children(sentences.into_iter().map(|s| div().child(s)));
        if !result.disconnected.is_empty() {
            body = body.child(
                Alert::info("import-disconnected", host_names(&result.disconnected, cx))
                    .title(t("dataTransfer.summary.disconnected", "Disconnected")),
            );
        }
        if !result.needs_secret.is_empty() {
            body = body
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t("dataTransfer.summary.secretsTitle", "Secrets to set")),
                )
                .children(result.needs_secret.iter().map(|n| {
                    div().text_sm().child(tf(
                        "dataTransfer.summary.secretLine",
                        "{name} ({scope}) — {count, plural, one {# host} other {# hosts}}",
                        &[
                            ("name", &n.name),
                            ("scope", &scope_text(&n.scope)),
                            ("count", &(n.host_count + n.request_count).to_string()),
                        ],
                    ))
                }));
        }
        body.child(div().text_sm().text_color(muted).child(format!(
            "{} {}",
            t("dataTransfer.summary.backup", "Backup:"),
            result.backup_name
        )))
        .child(div().text_sm().text_color(muted).child(t(
            "dataTransfer.summary.lostHint",
            "Restores your data as before the import. Deleted secret values cannot be restored.",
        )))
        .into_any_element()
    }
}

impl Render for ImportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.result.clone() {
            Some(result) => self.render_result(&result, cx),
            None => self.render_preview(cx),
        }
    }
}

/// "Project / Collection / host".
fn place(location: &[String], host: &str) -> String {
    let mut parts: Vec<&str> = location.iter().map(String::as_str).collect();
    parts.push(host);
    parts.join(" / ")
}

/// The lines of a [`full_list`] that show without scrolling; the next one is cut in half.
const LIST_ROWS: usize = 6;

/// Every line: what an import does to routes and secrets is never cut. A long list scrolls and
/// says how long it is, the scrollbar alone does not always show.
fn full_list(id: &'static str, lines: Vec<SharedString>, cx: &App) -> impl IntoElement {
    let count = lines.len();
    v_flex()
        .gap_1()
        .child(
            v_flex()
                .max_h(rems(10.75))
                .gap_1()
                .overflow_y_scrollbar()
                // By default an id is per call site: the lists would scroll together.
                .id(id)
                .children(
                    lines
                        .into_iter()
                        .map(|line| div().flex_none().text_sm().child(line)),
                ),
        )
        .when(count > LIST_ROWS, |d| {
            d.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tf(
                        "dataTransfer.import.listTotal",
                        "{count} in total. Scroll the list to see them all.",
                        &[("count", &count.to_string())],
                    )),
            )
        })
}

fn jump_text(value: &ChangeValue) -> SharedString {
    match value {
        ChangeValue::Jump(JumpView::Host { name }) => name.clone().into(),
        ChangeValue::Jump(JumpView::Missing) => t("jumpHost.missing", "Host missing"),
        _ => t("jumpHost.none", "None (direct connection)"),
    }
}

fn route_line(c: &RouteChange) -> SharedString {
    let (from, to) = (jump_text(&c.from), jump_text(&c.to));
    let args = [("from", from.as_ref()), ("to", to.as_ref())];
    let detail = match c.kind {
        SentBy::Host => tf(
            "dataTransfer.detail.jumpHost",
            "Jump host: {from} → {to}",
            &args,
        ),
        SentBy::Request => tf(
            "dataTransfer.detail.viaHost",
            "Sent through: {from} → {to}",
            &args,
        ),
    };
    format!("{} — {detail}", place(&c.location, &c.host)).into()
}

/// "deploy@10.0.0.5:22 via bastion → app-gw". `addresses` adds where each jump host is.
fn destination_text(d: &Destination, addresses: bool) -> String {
    if d.via.is_empty() {
        return d.address.clone();
    }
    let jump = d
        .via
        .iter()
        .map(|h| {
            if addresses {
                format!("{} ({})", h.name, h.address)
            } else {
                h.name.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" → ");
    tf(
        "jumpHost.addressVia",
        "{address} via {jump}",
        &[("address", &d.address), ("jump", &jump)],
    )
    .to_string()
}

/// Both ends as text. When only the address of a jump host changed, the names alone would read
/// the same on both sides, so the addresses are added.
fn destinations(from: Option<&Destination>, to: &Destination) -> (Option<String>, String) {
    let both = |addresses| {
        (
            from.map(|f| destination_text(f, addresses)),
            destination_text(to, addresses),
        )
    };
    let short = both(false);
    if short.0.as_ref() == Some(&short.1) {
        both(true)
    } else {
        short
    }
}

fn nothing(plan: &ImportPlan) -> bool {
    plan.rows
        .iter()
        .all(|r| r.added + r.updated + r.copied + r.removed == 0)
        && plan
            .environments
            .iter()
            .all(|e| e.added + e.updated + e.removed == 0)
}

fn scope_text(scope: &SecretScope) -> String {
    match scope {
        SecretScope::Global => t("dataTransfer.global", "global").to_string(),
        SecretScope::Project { project_name, .. } => project_name.clone(),
        SecretScope::Environment {
            project_name,
            environment_name,
            ..
        } => format!("{project_name} / {environment_name}"),
    }
}

fn host_names(ids: &[String], cx: &App) -> String {
    let model = AppModel::global(cx).read(cx);
    let names: Vec<SharedString> = ids
        .iter()
        .map(|id| {
            SharedString::from(
                model
                    .host(id)
                    .map_or_else(|| id.clone(), |h| format!("“{}”", h.name)),
            )
        })
        .collect();
    join(&names)
}

fn rows_table(rows: &[Row], muted: gpui_kit::Hsla) -> impl IntoElement {
    let cell = |text: SharedString| div().w(px(80.)).child(text);
    let header = h_flex()
        .gap_2()
        .text_sm()
        .text_color(muted)
        .child(
            div()
                .w(px(120.))
                .child(t("dataTransfer.import.item", "Item")),
        )
        .child(cell(t("dataTransfer.columns.added", "New")))
        .child(cell(t("dataTransfer.columns.updated", "Updated")))
        .child(cell(t("dataTransfer.columns.unchanged", "Unchanged")))
        .child(cell(t("dataTransfer.columns.copied", "Copied")))
        .child(cell(t("dataTransfer.columns.removed", "Deleted")))
        .child(cell(t("dataTransfer.columns.skipped", "Skipped")));
    let shown = rows
        .iter()
        .filter(|r| r.added + r.updated + r.unchanged + r.copied + r.removed + r.skipped > 0);
    v_flex().gap_1().child(header).children(shown.map(|r| {
        let n = |v: usize| SharedString::from(if v == 0 { "–".into() } else { v.to_string() });
        h_flex()
            .gap_2()
            .text_sm()
            .child(div().w(px(120.)).child(kind_label(r.kind)))
            .child(cell(n(r.added)))
            .child(cell(n(r.updated)))
            .child(cell(n(r.unchanged)))
            .child(cell(n(r.copied)))
            .child(cell(n(r.removed)))
            .child(cell(n(r.skipped)))
    }))
}

/// "2 hosts and 1 project added.", one sentence per kind of change.
fn summary(rows: &[Row]) -> Vec<SharedString> {
    let list = |pick: fn(&Row) -> usize| -> Vec<SharedString> {
        rows.iter()
            .filter(|r| pick(r) > 0)
            .map(|r| count_text(r.kind, pick(r)))
            .collect()
    };
    let mut out = Vec::new();
    let mut add = |parts: Vec<SharedString>, key: &'static str, english: &'static str| {
        if !parts.is_empty() {
            let text = tf(key, english, &[("list", &join(&parts))]);
            out.push(tf(
                "dataTransfer.summary.sentence",
                "{text}.",
                &[("text", &text)],
            ));
        }
    };
    add(
        list(|r| r.added),
        "dataTransfer.summary.added",
        "{list} added",
    );
    add(
        list(|r| r.copied),
        "dataTransfer.summary.copied",
        "{list} copied",
    );
    add(
        list(|r| r.updated),
        "dataTransfer.summary.updated",
        "{list} updated",
    );
    add(
        list(|r| r.removed),
        "dataTransfer.summary.removed",
        "{list} deleted",
    );
    out
}

fn pending_and_backend(
    cx: &App,
) -> (
    std::sync::Arc<carapace_core::config::ConfigStore>,
    carapace_core::secrets::SecretStore,
    std::sync::Arc<carapace_core::ssh::SshManager>,
    std::sync::Arc<carapace_core::data_transfer::pending::PendingImports>,
    carapace_core::external::ExternalEdits,
) {
    let b = cx.backend();
    (
        b.store.clone(),
        b.secrets.clone(),
        b.ssh.clone(),
        b.pending_imports.clone(),
        b.edits.clone(),
    )
}

fn apply(view: Entity<ImportView>, cx: &mut App) {
    let (id, strategy) = {
        let v = view.read(cx);
        (v.preview.import_id.clone(), v.strategy)
    };
    view.update(cx, |v, cx| {
        v.busy = true;
        cx.notify();
    });
    let (store, secrets, ssh, pending, edits) = pending_and_backend(cx);
    call(
        async move {
            ops::apply_import(
                &store,
                &secrets,
                &ssh,
                Some(&edits),
                &pending,
                &id,
                strategy,
            )
            .await
        },
        move |result, cx| match result {
            Ok(done) => view.update(cx, |v, cx| {
                v.busy = false;
                v.result = Some(done);
                cx.notify();
            }),
            Err(e) if e.key == Some("errors.dataTransfer.changedSincePreview") => {
                refresh(view, cx);
            }
            Err(e) => {
                view.update(cx, |v, cx| {
                    v.busy = false;
                    cx.notify();
                });
                notify_error(t("dataTransfer.import.title", "Import data"), &e, cx);
            }
        },
        cx,
    );
}

fn refresh(view: Entity<ImportView>, cx: &mut App) {
    let id = view.read(cx).preview.import_id.clone();
    let (store, secrets, ssh, pending, _) = pending_and_backend(cx);
    call(
        async move { ops::refresh_import(&store, &secrets, &ssh, &pending, &id).await },
        move |result, cx| match result {
            Ok(preview) => view.update(cx, |v, cx| {
                v.preview = preview;
                v.busy = false;
                v.refreshed = true;
                v.trust = false;
                v.direct = false;
                cx.notify();
            }),
            Err(e) => {
                view.update(cx, |v, cx| {
                    v.busy = false;
                    cx.notify();
                });
                notify_error(t("dataTransfer.import.title", "Import data"), &e, cx);
            }
        },
        cx,
    );
}

fn undo(view: Entity<ImportView>, window: &mut Window, cx: &mut App) {
    let (id, backup) = {
        let v = view.read(cx);
        (
            v.preview.import_id.clone(),
            v.result
                .as_ref()
                .map(|r| r.backup_name.clone())
                .unwrap_or_default(),
        )
    };
    window.close_dialog(cx);
    let (store, secrets, ssh, pending, edits) = pending_and_backend(cx);
    call(
        async move { ops::undo_import(&store, &secrets, &ssh, Some(&edits), &pending, &id).await },
        move |result, cx| {
            match result {
            Ok(()) => notify(
                Notification::success(t(
                    "dataTransfer.summary.undoneText",
                    "Your data is back as before the import.",
                ))
                .title(t("dataTransfer.summary.undoneTitle", "Import undone")),
                cx,
            ),
            Err(e) => notify(
                Notification::error(format!(
                    "{} {}",
                    error_text(&e),
                    tf(
                        "dataTransfer.summary.undoError",
                        "Could not undo the import. Your data before the import is in {name} in the Carapace folder.",
                        &[("name", &backup)],
                    )
                ))
                .title(t("dataTransfer.import.title", "Import data")),
                cx,
            ),
        }
        },
        cx,
    );
}

fn confirm_replace(view: Entity<ImportView>, window: &mut Window, cx: &mut App) {
    let plan = view.read(cx).plan().clone();
    let mut lines = Vec::new();
    let removed: Vec<SharedString> = plan
        .rows
        .iter()
        .filter(|r| r.removed > 0)
        .map(|r| count_text(r.kind, r.removed))
        .collect();
    if !removed.is_empty() {
        let hosts = plan
            .rows
            .iter()
            .find(|r| r.kind == ItemKind::Host)
            .map_or(0, |r| r.removed);
        lines.push(tf(
            "dataTransfer.confirm.deleted",
            "{list} will be deleted from this computer, with {form, select, ms {its} fs {its} other {their}} saved passwords.",
            &[
                ("list", &join(&removed)),
                ("form", if hosts == 1 && removed.len() == 1 { "ms" } else { "other" }),
            ],
        ));
    }
    if !plan.affected_connected_hosts.is_empty() {
        lines.push(tf(
            "dataTransfer.confirm.connections",
            "{count, plural, one {# open connection is closed.} other {# open connections are closed.}}",
            &[("count", &plan.affected_connected_hosts.len().to_string())],
        ));
    }
    lines.push(t(
        "dataTransfer.confirm.backup",
        "A backup of your data is kept.",
    ));
    let content: SharedString = lines
        .iter()
        .map(SharedString::as_ref)
        .collect::<Vec<&str>>()
        .join(" ")
        .into();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let view = view.clone();
        alert
            .title(t("dataTransfer.import.confirmTitle", "Replace data?"))
            .description(content.clone())
            .show_cancel(true)
            .cancel_text(t("common.cancel", "Cancel"))
            .ok_text(t("dataTransfer.import.confirmYes", "Replace"))
            .ok_variant(ButtonVariant::Danger)
            .button_props(DialogButtonProps::default().on_ok(move |_, _, cx| {
                apply(view.clone(), cx);
                true
            }))
    });
}

fn open_dialog(preview: ImportPreview, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| ImportView {
        preview,
        strategy: Strategy::Merge,
        trust: false,
        direct: false,
        busy: false,
        refreshed: false,
        result: None,
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let v = view.read(cx);
        let done = v.result.is_some();
        let (can_apply, strategy) = (v.can_apply(), v.strategy);
        let title = if done {
            t("dataTransfer.summary.completeTitle", "Import complete")
        } else {
            t("dataTransfer.import.title", "Import data")
        };
        let footer = if done {
            let undo_view = view.clone();
            DialogFooter::new()
                .child(
                    Button::new("import-undo")
                        .label(t("dataTransfer.summary.undo", "Undo import"))
                        .on_click(move |_, window, cx| undo(undo_view.clone(), window, cx)),
                )
                .child(
                    Button::new("import-done")
                        .primary()
                        .label(t("dataTransfer.summary.done", "Done"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
        } else {
            let submit_view = view.clone();
            let label = if strategy == Strategy::Replace {
                t("dataTransfer.import.submitReplace", "Replace…")
            } else {
                t("dataTransfer.import.submit", "Import")
            };
            let mut submit = Button::new("import-submit")
                .label(label)
                .disabled(!can_apply)
                .on_click(move |_, window, cx| {
                    if submit_view.read(cx).strategy == Strategy::Replace {
                        confirm_replace(submit_view.clone(), window, cx);
                    } else {
                        apply(submit_view.clone(), cx);
                    }
                });
            submit = if strategy == Strategy::Replace {
                submit.danger()
            } else {
                submit.primary()
            };
            DialogFooter::new()
                .child(
                    Button::new("import-cancel")
                        .label(t("common.cancel", "Cancel"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("import-another")
                        .label(t(
                            "dataTransfer.import.chooseAnother",
                            "Choose another file",
                        ))
                        .on_click(|_, window, cx| {
                            window.close_dialog(cx);
                            start(cx);
                        }),
                )
                .child(submit)
        };
        let closing = view.clone();
        dialog
            .title(title)
            .w(px(680.))
            .child(view.clone())
            .footer(footer)
            .on_close(move |_, _, cx| {
                let id = closing.read(cx).preview.import_id.clone();
                // A finished import keeps its undo until another preview starts.
                if closing.read(cx).result.is_none() {
                    cx.backend().pending_imports.cancel(&id);
                }
            })
    });
}

/// Picks a file, previews it and opens the import dialog.
pub fn start(cx: &mut App) {
    pick_open(
        t("dataTransfer.import.title", "Import data"),
        |path, cx| {
            let Some(path) = path else {
                return;
            };
            let (store, secrets, ssh, pending, _) = pending_and_backend(cx);
            let run = cx.backend().spawn(async move {
                ops::preview_import(&store, &secrets, &ssh, &pending, path).await
            });
            cx.spawn(async move |cx| {
                let result = run.await;
                cx.update(|cx| match result {
                    Some(Ok(preview)) => {
                        if let Some(window) = crate::ui::any_window(cx) {
                            let _ =
                                window.update(cx, |_, window, cx| open_dialog(preview, window, cx));
                        }
                    }
                    Some(Err(e)) => {
                        notify_error(t("dataTransfer.import.title", "Import data"), &e, cx)
                    }
                    None => {}
                });
            })
            .detach();
        },
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: ItemKind, added: usize, removed: usize) -> Row {
        Row {
            kind,
            added,
            updated: 0,
            unchanged: 0,
            copied: 0,
            removed,
            skipped: 0,
        }
    }

    #[test]
    fn a_destination_names_its_route_and_its_addresses_when_the_names_are_equal() {
        use carapace_core::data_transfer::plan::Hop;
        let to = |hops: &[(&str, &str)]| Destination {
            address: "deploy@10.0.0.5:22".into(),
            via: hops
                .iter()
                .map(|(name, address)| Hop {
                    id: String::new(),
                    name: (*name).into(),
                    address: (*address).into(),
                })
                .collect(),
        };
        let direct = to(&[]);
        let two = to(&[("bastion", "u@a:22"), ("gw", "u@b:22")]);
        assert_eq!(
            destinations(Some(&direct), &two),
            (
                Some("deploy@10.0.0.5:22".into()),
                "deploy@10.0.0.5:22 via bastion → gw".into()
            )
        );
        let (old, new) = (
            to(&[("bastion", "u@a:22")]),
            to(&[("bastion", "u@evil:22")]),
        );
        assert_eq!(
            destinations(Some(&old), &new),
            (
                Some("deploy@10.0.0.5:22 via bastion (u@a:22)".into()),
                "deploy@10.0.0.5:22 via bastion (u@evil:22)".into()
            )
        );
    }

    #[test]
    fn the_summary_names_each_kind_of_change() {
        let rows = [row(ItemKind::Host, 2, 0), row(ItemKind::Project, 1, 1)];
        assert_eq!(
            summary(&rows),
            vec![
                SharedString::from("2 hosts and 1 project added."),
                SharedString::from("1 project deleted."),
            ]
        );
        assert!(summary(&[row(ItemKind::Key, 0, 0)]).is_empty());
    }
}
