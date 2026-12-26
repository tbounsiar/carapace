//! The Edited files page: every file open in an external editor, its state, and what can be
//! done with it (row action, "…" menu, context menu).

use carapace_core::external::{EditedFile, State};
use carapace_core::ssh::connection_id;
use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use super::view::{self, RowAction, Tone};
use super::{EditedFiles, actions, host_label};
use crate::connect::{ConnState, Connections};
use crate::i18n::{t, tf};
use crate::model::AppModel;
use crate::shell::workspace::Workspace;
use crate::ui::EmptyState;

pub struct EditedFilesPage {
    edited: Option<Entity<EditedFiles>>,
}

impl EditedFilesPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let edited = EditedFiles::global(cx);
        if let Some(edited) = &edited {
            cx.observe(edited, |_, _, cx| cx.notify()).detach();
        }
        cx.observe(&AppModel::global(cx), |_, _, cx| cx.notify())
            .detach();
        if let Some(c) = Connections::global(cx) {
            cx.observe(&c, |_, _, cx| cx.notify()).detach();
        }
        Self { edited }
    }

    fn files(&self, cx: &App) -> Vec<EditedFile> {
        self.edited
            .as_ref()
            .map(|e| e.read(cx).files.clone())
            .unwrap_or_default()
    }
}

/// What a row shows, computed once per render.
struct Row {
    file: EditedFile,
    host: Option<String>,
    location: String,
    blocked: Option<SharedString>,
    connected: bool,
}

impl Row {
    fn of(file: EditedFile, cx: &App) -> Self {
        let model = AppModel::global(cx).read(cx);
        let host = model.host(&file.host_id).map(|h| h.name.clone());
        let label = host_label(&file.host_id, cx)
            .unwrap_or_else(|| t("externalEditor.page.deletedHost", "Deleted host").to_string());
        let id = connection_id(&file.host_id, file.environment_id.as_deref());
        let connected = Connections::global(cx).is_some_and(|c| {
            c.read(cx).registry.get(&id).map(|e| e.state) == Some(ConnState::Connected)
        });
        Self {
            blocked: view::upload_blocker(&file, host.as_deref()),
            location: format!("{label}: {}", file.remote_path),
            host,
            connected,
            file,
        }
    }

    /// Why "Upload now" is unavailable.
    fn upload_reason(&self) -> Option<SharedString> {
        self.blocked.clone().or_else(|| {
            (!self.file.not_uploaded && self.file.state != State::Recovered)
                .then(|| t("externalEditor.page.noChanges", "No changes to upload"))
        })
    }
}

fn entries(row: &Row, menu: PopupMenu) -> PopupMenu {
    let item = |label: SharedString, icon: IconName, reason: Option<SharedString>| {
        let disabled = reason.is_some();
        let label = match reason {
            Some(reason) => SharedString::from(format!("{label} ({reason})")),
            None => label,
        };
        PopupMenuItem::new(label).icon(icon).disabled(disabled)
    };
    let run = |f: fn(EditedFile, &mut Window, &mut App), file: &EditedFile| {
        let file = file.clone();
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
            f(file.clone(), window, cx)
        }
    };
    let file = &row.file;
    let mut menu = menu
        .item(
            item(
                t("externalEditor.page.uploadNow", "Upload now"),
                IconName::Upload,
                row.upload_reason(),
            )
            .on_click(run(actions::upload, file)),
        )
        .item(
            item(
                t(
                    "externalEditor.page.openExternal",
                    "Open in external editor",
                ),
                IconName::ExternalLink,
                row.blocked.clone(),
            )
            .on_click(run(actions::reopen, file)),
        )
        .item(
            item(
                t("externalEditor.page.openBuiltIn", "Open in built-in editor"),
                IconName::FilePen,
                view::builtin_blocker(file),
            )
            .on_click(run(actions::open_builtin, file)),
        )
        .item(
            item(
                t("externalEditor.page.showInFolder", "Show in folder"),
                IconName::FolderOpen,
                None,
            )
            .on_click(run(actions::reveal, file)),
        );
    if let Some(host) = &row.host
        && !row.connected
        && row.blocked.is_none()
    {
        menu = menu.item(
            item(
                tf(
                    "externalEditor.page.reconnect",
                    "Reconnect {host}",
                    &[("host", host)],
                ),
                IconName::Plug,
                None,
            )
            .on_click(run(actions::reconnect, file)),
        );
    }
    menu = menu.separator();
    if file.state == State::Recovered {
        menu.item(
            item(
                t("externalEditor.page.discard", "Discard"),
                IconName::Trash,
                None,
            )
            .on_click(run(actions::discard, file)),
        )
    } else {
        menu.item(
            item(
                t("externalEditor.page.stop", "Stop editing"),
                IconName::X,
                None,
            )
            .on_click(run(actions::stop, file)),
        )
    }
}

fn state_cell(row: &Row, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let look = view::state_look(&row.file);
    let color = match look.tone {
        Tone::Busy | Tone::Neutral => theme.muted_foreground,
        Tone::Positive => crate::theme::status_text(theme.success, cx),
        Tone::Warning => crate::theme::status_text(theme.warning, cx),
        Tone::Negative => theme.danger,
    };
    let reason = view::failure_reason(&row.file, row.host.as_deref())
        .map(|r| (r, true))
        .or_else(|| row.blocked.clone().map(|b| (b, false)));
    v_flex()
        .gap_0p5()
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .text_sm()
                .text_color(color)
                .when(look.tone == Tone::Busy, |r| {
                    r.child(Spinner::new().xsmall())
                })
                .when_some(look.icon, |r, icon| r.child(Icon::new(icon).xsmall()))
                .child(look.word),
        )
        .when_some(reason, |col, (reason, negative)| {
            col.child(
                div()
                    .text_xs()
                    .text_color(if negative {
                        theme.danger
                    } else {
                        theme.muted_foreground
                    })
                    .child(reason),
            )
        })
}

fn render_row(ix: usize, row: Row, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let file = row.file.clone();
    let action = view::row_action(&file).filter(|_| row.blocked.is_none());
    let menu_row = Row { ..row_clone(&row) };
    let context_row = row_clone(&row);
    let name = file.name.clone();
    div()
        .id(("edited-row", ix))
        .flex()
        .items_center()
        .gap_3()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(theme.border)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    // Its own row, so the link keeps its width instead of the column's.
                    h_flex().min_w_0().child(
                        Button::new(("edited-open", ix))
                            .link()
                            .label(name.clone())
                            .tooltip(tf(
                                "externalEditor.page.openAria",
                                "Open {name} in the external editor",
                                &[("name", &name)],
                            ))
                            .disabled(row.blocked.is_some())
                            .on_click({
                                let file = file.clone();
                                move |_, window, cx| actions::reopen(file.clone(), window, cx)
                            }),
                    ),
                )
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(row.location.clone()),
                ),
        )
        .child(div().w(gpui_kit::px(260.)).child(state_cell(&row, cx)))
        .child(
            h_flex()
                .gap_1()
                .w(gpui_kit::px(150.))
                .justify_end()
                .when_some(action, |r, (action, label)| {
                    let file = file.clone();
                    r.child(
                        Button::new(("edited-action", ix))
                            .small()
                            .label(label)
                            .on_click(move |_, window, cx| {
                                let file = file.clone();
                                match action {
                                    RowAction::Resolve => actions::resolve(file, window, cx),
                                    RowAction::Retry | RowAction::Upload => {
                                        actions::upload(file, window, cx)
                                    }
                                    RowAction::Reconnect => actions::reconnect(file, window, cx),
                                }
                            }),
                    )
                })
                .child(
                    Button::new(("edited-menu", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Ellipsis)
                        .tooltip(tf(
                            "externalEditor.page.actionsFor",
                            "Actions for {name}",
                            &[("name", &name)],
                        ))
                        .dropdown_menu(move |menu, _, _| entries(&menu_row, menu)),
                ),
        )
        .context_menu(move |menu, _, _| entries(&context_row, menu))
}

fn row_clone(row: &Row) -> Row {
    Row {
        file: row.file.clone(),
        host: row.host.clone(),
        location: row.location.clone(),
        blocked: row.blocked.clone(),
        connected: row.connected,
    }
}

impl Render for EditedFilesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let files = self.files(cx);
        let theme = cx.theme();
        let header = h_flex()
            .gap_3()
            .items_start()
            .child(
                v_flex()
                    .flex_1()
                    .gap_1()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(t("externalEditor.page.title", "Edited files")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(t(
                                "externalEditor.page.subtitle",
                                "Files open in an external editor. Each save there is uploaded to the server.",
                            ))
                            .when(!files.is_empty(), |d| {
                                d.child(" ").child(t(
                                    "externalEditor.page.subtitleMore",
                                    "Closing the file in your editor does not stop syncing; use Stop editing. If your editor briefly says the file is in use, save again.",
                                ))
                            }),
                    ),
            )
            .when(!files.is_empty(), |h| {
                let all = files.clone();
                h.child(
                    Button::new("edited-stop-all")
                        .small()
                        .label(t("shell.locationBar.stopAll", "Stop all"))
                        .on_click(move |_, window, cx| {
                            actions::stop_all(all.clone(), window, cx)
                        }),
                )
            });
        if files.is_empty() {
            return v_flex()
                .size_full()
                .p_6()
                .gap_4()
                .child(header)
                .child(
                    EmptyState::new(t("externalEditor.page.emptyTitle", "No edited files"))
                        .icon(IconName::ExternalLink)
                        .description(t(
                            "externalEditor.page.emptyText",
                            "Open a remote file from a Files tab: right-click it → Open in external editor, or press Shift+Enter.",
                        ))
                        .flex_1()
                        .child(
                            Button::new("edited-settings")
                                .small()
                                .label(t("externalEditor.page.settings", "Settings"))
                                .on_click(|_, _, cx| {
                                    Workspace::global(cx)
                                        .update(cx, |w, cx| w.open_settings(cx))
                                }),
                        ),
                )
                .into_any_element();
        }
        let rows: Vec<_> = files
            .into_iter()
            .enumerate()
            .map(|(ix, file)| render_row(ix, Row::of(file, cx), cx).into_any_element())
            .collect();
        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .child(header)
            .child(Alert::info(
                "edited-note",
                t(
                    "externalEditor.page.note",
                    "While you edit, a copy of each file is stored on this computer. Stop editing deletes it; your editor may keep its own copies (backups, history).",
                ),
            ))
            .child(
                div()
                    .id("edited-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius)
                    .child(
                        h_flex()
                            .gap_3()
                            .px_3()
                            .py_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .border_b_1()
                            .border_color(theme.border)
                            .child(div().flex_1().child(t("externalEditor.page.file", "File")))
                            .child(
                                div()
                                    .w(gpui_kit::px(260.))
                                    .child(t("externalEditor.page.state", "State")),
                            )
                            .child(
                                div()
                                    .w(gpui_kit::px(150.))
                                    .flex()
                                    .justify_end()
                                    .child(t("externalEditor.page.actions", "Actions")),
                            ),
                    )
                    .children(rows),
            )
            .into_any_element()
    }
}
