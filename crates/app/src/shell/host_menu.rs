//! The actions on a host: terminals, files, tunnels, connect or disconnect. The sidebar row and the
//! dashboard card put them above the edit, move and delete items, so both menus match.

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, InteractiveElement as _, ParentElement as _, div};

use crate::connect::{self, Connections};
use crate::i18n::{t, tf};
use crate::model::AppModel;

/// Open a terminal (in the app or the system's), browse files, open the tunnels, connect or
/// disconnect under the active environment, and disconnect the host's other environments.
pub struct HostMenu {
    host_id: String,
    environment_id: Option<String>,
    connected: bool,
    busy: bool,
    has_jump: bool,
    /// Open connections under other environments: (environment id, name).
    others: Vec<(Option<String>, String)>,
}

impl HostMenu {
    pub fn of(model: &AppModel, host_id: &str, cx: &App) -> Self {
        let environment_id = model.active_environment(host_id);
        let status = connect::connection_status(host_id, cx);
        let project = model
            .host(host_id)
            .and_then(|h| h.project_id.as_deref())
            .and_then(|p| model.project(p));
        let others = Connections::global(cx)
            .map(|c| {
                c.read(cx)
                    .registry
                    .connected_of(host_id)
                    .into_iter()
                    .filter(|e| e.environment_id != environment_id)
                    .filter_map(|e| {
                        let name = match &e.environment_id {
                            Some(env) => project?.environment(env)?.name.clone(),
                            None => t("environments.none", "No environment").to_string(),
                        };
                        Some((e.environment_id.clone(), name))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            host_id: host_id.to_owned(),
            environment_id,
            connected: status.dot == crate::ui::DotStatus::Connected,
            busy: status.busy,
            has_jump: model
                .host(host_id)
                .is_some_and(|h| h.jump_host_id.is_some()),
            others,
        }
    }

    pub fn build(&self, menu: PopupMenu) -> PopupMenu {
        let terminal = self.host_id.clone();
        let files = self.host_id.clone();
        let tunnels = self.host_id.clone();
        let host = self.host_id.clone();
        let env = self.environment_id.clone();
        let mut menu = menu
            .item(
                PopupMenuItem::new(t("sidebar.menu.newTerminal", "New terminal"))
                    .icon(IconName::SquareTerminal)
                    .on_click(move |_, window, cx| {
                        crate::terminal::open(terminal.clone(), window, cx)
                    }),
            )
            .item(crate::system_terminal::menu_item(
                self.host_id.clone(),
                self.environment_id.clone(),
                self.has_jump,
            ))
            .item(
                PopupMenuItem::new(t("sidebar.menu.openFiles", "Browse files"))
                    .icon(IconName::FolderOpen)
                    .on_click(move |_, window, cx| crate::files::open(files.clone(), window, cx)),
            )
            .item(
                PopupMenuItem::new(t("tunnels.title", "Tunnels"))
                    .icon(IconName::ArrowRightLeft)
                    .on_click(move |_, window, cx| {
                        crate::tunnels::open(tunnels.clone(), window, cx)
                    }),
            );
        menu = if self.connected {
            menu.item(
                PopupMenuItem::new(t("sidebar.disconnect", "Disconnect"))
                    .icon(IconName::Unplug)
                    .on_click(move |_, window, cx| {
                        connect::disconnect_notifying(&host, env.as_deref(), window, cx)
                    }),
            )
        } else if self.busy {
            let label = t("jumpHost.cancelMenu", "Cancel connecting");
            menu.item(
                PopupMenuItem::element({
                    let label = label.clone();
                    move |_, _| div().id("host-menu-cancel-connect").child(label.clone())
                })
                .accessibility_label(label)
                .icon(IconName::X)
                .on_click(move |_, _, cx| connect::cancel(&host, env.as_deref(), cx)),
            )
        } else {
            menu.item(
                PopupMenuItem::new(t("sidebar.connect", "Connect"))
                    .icon(IconName::Plug)
                    .on_click(move |_, window, cx| {
                        connect::connect(host.clone(), env.clone(), window, cx).detach()
                    }),
            )
        };
        for (env, name) in &self.others {
            let host = self.host_id.clone();
            let env = env.clone();
            menu = menu.item(
                PopupMenuItem::new(tf(
                    "environments.disconnectIn",
                    "Disconnect in {env}",
                    &[("env", name)],
                ))
                .icon(IconName::Unplug)
                .on_click(move |_, window, cx| {
                    connect::disconnect_notifying(&host, env.as_deref(), window, cx)
                }),
            );
        }
        menu
    }
}
