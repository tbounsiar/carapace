//! The actions on a host: terminals, files, tunnels, connect or disconnect. The sidebar row and the
//! dashboard card put them above the edit, move and delete items, so both menus match.

use gpui_kit::App;
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};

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
        } else {
            menu.item(
                PopupMenuItem::new(t("sidebar.connect", "Connect"))
                    .icon(IconName::Plug)
                    .disabled(self.busy)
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
