//! The Tunnels tab of a host (key `tunnels:{hostId}`): its saved tunnels with their state under
//! the active environment, and a line per other environment where some run. Opening it never
//! connects.

use std::time::Duration;

use carapace_core::config::{ConfigFile, Host, Tunnel};
use carapace_core::ssh::{connection_id, split_connection_id};
use carapace_core::tunnel;
use carapace_core::vars::{Layers, resolve_forward};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::table::{Table, TableBody, TableCell, TableHead, TableHeader, TableRow};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    Window, div, px,
};

use super::Running;
use super::state::{Row, route};
use crate::connect::Connections;
use crate::i18n::{t, tf};
use crate::model::AppModel;
use crate::shell::workspace::{TabInfo, TabItem, Workspace};
use crate::ui::{DotStatus, EmptyState, StatusDot};

/// The addresses and the traffic line get twice the room of a switch, and are cut first.
const TEXT_SPAN: usize = 2;
/// Room for the longest Start label and the menu, so they never leave the window.
const ACTIONS_WIDTH: f32 = 144.;

/// How often byte counts refresh while the tab is open: the core does not signal them.
const BYTES_EVERY: Duration = Duration::from_secs(1);

/// Opens (or focuses) the Tunnels tab of `host_id`.
pub fn open(host_id: String, _: &mut Window, cx: &mut App) {
    let workspace = Workspace::global(cx);
    workspace.update(cx, |w, cx| {
        w.open(
            format!("tunnels:{host_id}"),
            |cx| cx.new(|cx| TunnelsTab::new(host_id, cx)),
            cx,
        )
    });
}

pub struct TunnelsTab {
    pub(super) host_id: String,
    _bytes: Task<()>,
}

/// What the target line's tooltip says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    Resolved(String),
    Missing(Vec<String>),
    Invalid,
}

/// The tunnel's target resolved with the host's variables under `environment_id`.
pub fn preview(
    config: &ConfigFile,
    host: &Host,
    tunnel: &Tunnel,
    environment_id: Option<&str>,
) -> Preview {
    let project = host.project_id.as_deref().and_then(|p| config.project(p));
    let environment = project.and_then(|p| p.environment(environment_id?));
    match resolve_forward(tunnel, Layers::of(config, project, environment)) {
        Ok((host, port)) => Preview::Resolved(format!("{host}:{port}")),
        Err(carapace_core::vars::ResolveError::Missing(names)) => Preview::Missing(names),
        Err(_) => Preview::Invalid,
    }
}

/// "Resolves to …" (with the environment when there is one) or "Missing: …"; the flag marks a
/// warning.
pub fn preview_text(preview: &Preview, environment: Option<&str>) -> Option<(SharedString, bool)> {
    match (preview, environment) {
        (Preview::Resolved(address), Some(env)) => Some((
            tf(
                "tunnels.resolvesIn",
                "Resolves to {address} in {env}",
                &[("address", address), ("env", env)],
            ),
            false,
        )),
        (Preview::Resolved(address), None) => Some((
            tf(
                "projectTree.hostDialog.resolves",
                "Resolves to {address}",
                &[("address", address)],
            ),
            false,
        )),
        (Preview::Missing(names), _) => Some((
            tf(
                "projectTree.hostDialog.missing",
                "Missing: {names}",
                &[("names", &names.join(", "))],
            ),
            true,
        )),
        (Preview::Invalid, _) => None,
    }
}

/// The name of an environment of the host's project, by id.
pub fn environment_name(model: &AppModel, host: &Host, id: Option<&str>) -> Option<String> {
    let project = model.project(host.project_id.as_deref()?)?;
    Some(project.environment(id?)?.name.clone())
}

impl TunnelsTab {
    fn new(host_id: String, cx: &mut Context<Self>) -> Self {
        cx.observe(&AppModel::global(cx), |_, _, cx| cx.notify())
            .detach();
        if let Some(c) = Connections::global(cx) {
            cx.observe(&c, |_, _, cx| cx.notify()).detach();
        }
        if let Some(r) = Running::global(cx) {
            cx.observe(&r, |_, _, cx| cx.notify()).detach();
        }
        let bytes = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BYTES_EVERY).await;
                let alive = this.update(cx, |tab, cx| {
                    let Some(running) = Running::global(cx) else {
                        return;
                    };
                    let listening = running
                        .read(cx)
                        .statuses
                        .iter()
                        .any(|s| s.host_id == tab.host_id);
                    if listening {
                        running.update(cx, |r, cx| r.refresh(cx));
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        Self {
            host_id,
            _bytes: bytes,
        }
    }

    fn add_button(&self, id: &'static str) -> Button {
        let host = self.host_id.clone();
        Button::new(id)
            .primary()
            .small()
            .icon(IconName::Plus)
            .label(t("tunnels.add", "Add tunnel"))
            .on_click(move |_, window, cx| super::open_add(host.clone(), window, cx))
    }

    fn header(
        &self,
        host: &Host,
        environment: Option<&str>,
        has_tunnels: bool,
        cx: &App,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let status = crate::connect::connection_status(&host.id, cx);
        let connected = status.dot == DotStatus::Connected;
        let word = match environment {
            Some(env) => format!("{} · {env}", status.word),
            None => status.word.to_string(),
        };
        h_flex()
            .gap_4()
            .items_start()
            .justify_between()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xl()
                            .font_semibold()
                            .child(t("tunnels.title", "Tunnels")),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_sm()
                            .child(StatusDot::new(status.dot))
                            .child(word)
                            .when(!connected, |d| {
                                d.child(div().text_color(muted).child(t(
                                    "tunnels.connectsFirst",
                                    "Starting a tunnel connects first.",
                                )))
                            }),
                    ),
            )
            .when(has_tunnels, |d| d.child(self.add_button("tunnels-add")))
            .into_any_element()
    }

    fn status_cell(&self, row: &Row, id: &str, host_name: &str, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let marker = match row {
            Row::Starting => Spinner::new().xsmall().into_any_element(),
            Row::Listening { .. } => StatusDot::new(DotStatus::Connected).into_any_element(),
            Row::Refused | Row::Failed(_) => Icon::new(IconName::CircleX)
                .small()
                .text_color(theme.danger)
                .into_any_element(),
            Row::Stopped | Row::Closed => StatusDot::new(DotStatus::Idle).into_any_element(),
        };
        let word_color = if row.failed() {
            theme.danger
        } else {
            theme.foreground
        };
        let line = row.line(host_name).map(|(text, warning)| {
            let color = if warning {
                crate::theme::status_text(theme.warning, cx)
            } else if row.failed() {
                theme.danger
            } else {
                theme.muted_foreground
            };
            let full = text.clone();
            div()
                .id(SharedString::from(format!("tunnel-line-{id}")))
                .text_sm()
                .text_color(color)
                .truncate()
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                .child(text)
        });
        v_flex()
            .id(SharedString::from(format!("tunnel-status-{id}")))
            .min_w_0()
            .gap_0p5()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_color(word_color)
                    .child(marker)
                    .child(row.word()),
            )
            .children(line)
            .into_any_element()
    }

    fn tunnel_cell(
        &self,
        tunnel: &Tunnel,
        preview: Option<(SharedString, bool)>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let warning = preview.as_ref().is_some_and(|(_, w)| *w);
        let color = if warning {
            crate::theme::status_text(theme.warning, cx)
        } else {
            theme.muted_foreground
        };
        let target = div()
            .id(SharedString::from(format!("tunnel-target-{}", tunnel.id)))
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .text_color(color)
            .truncate()
            .child(route(
                tunnel.local_port,
                &tunnel.remote_host,
                &tunnel.remote_port,
            ))
            .when_some(preview, |d, (text, _)| {
                d.tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            });
        v_flex()
            .min_w_0()
            .gap_0p5()
            .child(
                div()
                    .font_semibold()
                    .truncate()
                    .child(tunnel::display_name(tunnel)),
            )
            .child(target)
            .into_any_element()
    }

    fn table(&self, host: &Host, environment: Option<&str>, cx: &App) -> AnyElement {
        let model = AppModel::global(cx);
        let model = model.read(cx);
        let config = model.config.as_ref();
        let env_name = environment_name(model, host, environment);
        let connection = connection_id(&host.id, environment);
        let running = Running::global(cx);
        let head =
            |key: &'static str, english: &'static str| TableHead::new().child(t(key, english));
        let rows: Vec<TableRow> = host
            .tunnels
            .iter()
            .map(|tunnel| {
                let id = tunnel.id.clone();
                let row = running
                    .as_ref()
                    .map_or(Row::Stopped, |r| r.read(cx).row(&connection, &id));
                let preview = config
                    .map(|c| preview(c, host, tunnel, environment))
                    .and_then(|p| preview_text(&p, env_name.as_deref()));
                let at_connect = {
                    let (host_id, id) = (host.id.clone(), id.clone());
                    Switch::new(SharedString::from(format!("tunnel-at-connect-{id}")))
                        .small()
                        .checked(tunnel.start_at_connect)
                        .accessibility_label(t("tunnels.columns.atConnect", "At connect"))
                        .tooltip(tf(
                            "tunnels.startWhen",
                            "Start when {host} connects",
                            &[("host", &host.name)],
                        ))
                        .on_click(move |on, _, cx| {
                            super::set_at_connect(host_id.clone(), id.clone(), *on, cx)
                        })
                };
                let toggle = {
                    let (host_id, id, conn) = (host.id.clone(), id.clone(), connection.clone());
                    let running = row.running();
                    Button::new(SharedString::from(format!("tunnel-toggle-{id}")))
                        .outline()
                        .small()
                        .map(|b| {
                            if running {
                                b.icon(IconName::Square).label(t("tunnels.stop", "Stop"))
                            } else {
                                b.icon(IconName::Play).label(t("tunnels.start", "Start"))
                            }
                        })
                        .loading(row == Row::Starting)
                        .on_click(move |_, window, cx| {
                            if running {
                                super::stop(conn.clone(), id.clone(), cx);
                            } else {
                                super::start(host_id.clone(), id.clone(), window, cx);
                            }
                        })
                };
                let menu = {
                    let (host_id, id) = (host.id.clone(), id.clone());
                    Button::new(SharedString::from(format!("tunnel-menu-{id}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Ellipsis)
                        .tooltip(tf(
                            "tunnels.menu.actionsFor",
                            "Actions for {name}",
                            &[("name", &tunnel::display_name(tunnel))],
                        ))
                        .dropdown_menu(move |menu, _, _| row_menu(menu, &host_id, &id))
                };
                TableRow::new()
                    .id(SharedString::from(format!("tunnel-row-{id}")))
                    .child(
                        TableCell::new()
                            .col_span(TEXT_SPAN)
                            .min_w_0()
                            .child(self.tunnel_cell(tunnel, preview, cx)),
                    )
                    .child(
                        TableCell::new()
                            .col_span(TEXT_SPAN)
                            .min_w_0()
                            .child(self.status_cell(&row, &id, &host.name, cx)),
                    )
                    .child(TableCell::new().child(at_connect))
                    .child(
                        TableCell::new()
                            .flex_none()
                            .w(px(ACTIONS_WIDTH))
                            .text_right()
                            .child(h_flex().gap_1().justify_end().child(toggle).child(menu)),
                    )
            })
            .collect();
        Table::new()
            .small()
            .accessibility_label(t("tunnels.title", "Tunnels"))
            .child(
                TableHeader::new().child(
                    TableRow::new()
                        .child(
                            head("tunnels.columns.tunnel", "Tunnel")
                                .col_span(TEXT_SPAN)
                                .min_w_0(),
                        )
                        .child(
                            head("tunnels.columns.status", "Status")
                                .col_span(TEXT_SPAN)
                                .min_w_0(),
                        )
                        .child(head("tunnels.columns.atConnect", "At connect"))
                        .child(
                            TableHead::new()
                                .flex_none()
                                .w(px(ACTIONS_WIDTH))
                                .text_right()
                                .child(t("tunnels.columns.actions", "Actions")),
                        ),
                ),
            )
            .child(TableBody::new().children(rows))
            .into_any_element()
    }

    /// One muted line per other connection of the host with listening tunnels.
    fn elsewhere(&self, host: &Host, environment: Option<&str>, cx: &App) -> Vec<AnyElement> {
        let Some(running) = Running::global(cx) else {
            return Vec::new();
        };
        let model = AppModel::global(cx);
        let model = model.read(cx);
        let muted = cx.theme().muted_foreground;
        running
            .read(cx)
            .elsewhere(&host.id, &connection_id(&host.id, environment))
            .into_iter()
            .map(|(conn, count)| {
                let env_id = split_connection_id(&conn).1.map(str::to_owned);
                let name = environment_name(model, host, env_id.as_deref())
                    .unwrap_or_else(|| t("environments.none", "No environment").to_string());
                let (host_id, stop_conn) = (host.id.clone(), conn.clone());
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .text_color(muted)
                    .child(tf(
                        "tunnels.otherEnv",
                        "{count, plural, one {# tunnel running in {env}.} other {# tunnels running in {env}.}}",
                        &[("count", &count.to_string()), ("env", &name)],
                    ))
                    .child(
                        Button::new(SharedString::from(format!(
                            "tunnels-other-env-{}",
                            env_id.as_deref().unwrap_or("none")
                        )))
                        .link()
                        .xsmall()
                        .label(t("tunnels.stopThem", "Stop them"))
                        .on_click(move |_, _, cx| {
                            super::stop_on(host_id.clone(), stop_conn.clone(), cx)
                        }),
                    )
                    .into_any_element()
            })
            .collect()
    }
}

fn row_menu(menu: PopupMenu, host_id: &str, tunnel_id: &str) -> PopupMenu {
    let (edit_host, edit_id) = (host_id.to_owned(), tunnel_id.to_owned());
    let (dup_host, dup_id) = (host_id.to_owned(), tunnel_id.to_owned());
    let (del_host, del_id) = (host_id.to_owned(), tunnel_id.to_owned());
    menu.item(
        PopupMenuItem::new(t("tunnels.menu.edit", "Edit…"))
            .icon(IconName::Pencil)
            .on_click(move |_, window, cx| {
                super::open_edit(edit_host.clone(), edit_id.clone(), window, cx)
            }),
    )
    .item(
        PopupMenuItem::new(t("tunnels.menu.duplicate", "Duplicate"))
            .icon(IconName::CopyPlus)
            .on_click(move |_, window, cx| {
                super::open_duplicate(dup_host.clone(), dup_id.clone(), window, cx)
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new(t("tunnels.menu.delete", "Delete…"))
            .icon(IconName::Trash)
            .on_click(move |_, window, cx| {
                super::delete(del_host.clone(), del_id.clone(), window, cx)
            }),
    )
}

impl TabItem for TunnelsTab {
    fn tab_info(&self, cx: &App) -> TabInfo {
        TabInfo {
            title: t("tunnels.title", "Tunnels"),
            status: crate::connect::connection_status(&self.host_id, cx)
                .dot
                .into(),
            host_id: Some(self.host_id.clone()),
        }
    }
}

impl Render for TunnelsTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = AppModel::global(cx);
        let (host, environment) = {
            let model = model.read(cx);
            (
                model.host(&self.host_id).cloned(),
                model.active_environment(&self.host_id),
            )
        };
        let Some(host) = host else {
            return div().id("tunnels-tab").size_full().into_any_element();
        };
        let env_name = environment_name(model.read(cx), &host, environment.as_deref());
        let has_tunnels = !host.tunnels.is_empty();
        let body = if has_tunnels {
            self.table(&host, environment.as_deref(), cx)
        } else {
            EmptyState::new(t("tunnels.empty.title", "No tunnels yet"))
                .icon(IconName::ArrowRightLeft)
                .description(tf(
                    "tunnels.empty.text",
                    "Forward a local port to a service reachable from {host}, such as a database on the server.",
                    &[("host", &host.name)],
                ))
                .child(self.add_button("tunnels-empty"))
                .into_any_element()
        };
        div()
            .id("tunnels-tab")
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_6()
                    .gap_4()
                    .child(self.header(&host, env_name.as_deref(), has_tunnels, cx))
                    .child(body)
                    .children(self.elsewhere(&host, environment.as_deref(), cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
pub(super) fn tab_entity(host_id: String, cx: &mut App) -> gpui_kit::Entity<TunnelsTab> {
    cx.new(|cx| TunnelsTab::new(host_id, cx))
}
