//! Files tabs: the local and remote panes of a host, with the transfer queue. One tab per host
//! (key `files:{hostId}`), on the connection of the host's active environment.

mod dialogs;
pub mod listing;
mod pane;
pub mod path;
mod selection;
mod source;
pub mod transfers;

use carapace_core::error::CommandError;
use carapace_core::ssh::ConnectionInfo;
use carapace_core::transfer::Direction;
use gpui_kit::assets::IconName;
use gpui_kit::base::{h_resizable, resizable_panel};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Task, Window, div,
};

use crate::i18n::t;
use crate::model::AppModel;
use crate::shell::workspace::{TabInfo, TabItem, Workspace};
use crate::ui::{DotStatus, EmptyState};
pub use pane::{FilePane, PaneEvent, PaneTransfer};
use path::Side;
use source::Source;
use transfers::TransferQueue;
use transfers::panel::{Reveal, TransferPanel};

pub fn init(cx: &mut App) {
    pane::init(cx);
}

/// Opens (or focuses) the files tab of `host_id`, connecting when it is created.
pub fn open(host_id: String, window: &mut Window, cx: &mut App) {
    let workspace = Workspace::global(cx);
    let key = format!("files:{host_id}");
    let mut created = None;
    workspace.update(cx, |w, cx| {
        w.open(
            key,
            |cx| {
                let tab = cx.new(|cx| FilesTab::new(host_id, cx));
                created = Some(tab.clone());
                tab
            },
            cx,
        )
    });
    if let Some(tab) = created {
        tab.update(cx, |tab, cx| tab.connect(window, cx));
    }
}

enum Remote {
    Connecting,
    Connected(Entity<FilePane>),
    Failed,
    Disconnected,
}

pub struct FilesTab {
    host_id: String,
    connection: Option<ConnectionInfo>,
    remote: Remote,
    /// The last remote directory, where a reconnected pane starts.
    remote_path: Option<String>,
    local: Entity<FilePane>,
    transfers: Entity<TransferPanel>,
    connect_task: Task<()>,
    /// The environment of the last connect.
    environment: Option<String>,
}

impl FilesTab {
    fn new(host_id: String, cx: &mut Context<Self>) -> Self {
        // Panes follow the queue to refresh after transfers: it must exist first.
        TransferQueue::global(cx);
        let local =
            cx.new(|cx| FilePane::new(Source::Local, t("files.panel.local", "Local"), None, cx));
        cx.subscribe(&local, Self::on_pane).detach();
        if let Some(connections) = crate::connect::Connections::global(cx) {
            cx.observe(&connections, |this, _, cx| {
                if matches!(this.remote, Remote::Connecting) {
                    cx.notify();
                }
            })
            .detach();
        }
        let transfers = cx.new(TransferPanel::new);
        cx.subscribe(&transfers, |this, _, reveal: &Reveal, cx| {
            this.reveal(reveal, cx)
        })
        .detach();
        Self {
            host_id,
            connection: None,
            remote: Remote::Disconnected,
            remote_path: None,
            local,
            transfers,
            connect_task: Task::ready(()),
            environment: None,
        }
    }

    pub fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.remote, Remote::Connecting) {
            return;
        }
        self.remote = Remote::Connecting;
        cx.notify();
        let env = AppModel::global(cx)
            .read(cx)
            .active_environment(&self.host_id);
        self.environment = env.clone();
        let connect = crate::connect::connect(self.host_id.clone(), env, window, cx);
        self.connect_task = cx.spawn(async move |this, cx| {
            let result = connect.await;
            let _ = this.update(cx, |tab, cx| tab.connected(result, cx));
        });
    }

    fn connected(&mut self, result: Result<ConnectionInfo, CommandError>, cx: &mut Context<Self>) {
        match result {
            Ok(info) => {
                let source = Source::Remote {
                    connection_id: info.connection_id.clone(),
                };
                let start = self.remote_path.clone();
                let pane = cx.new(|cx| {
                    let mut pane =
                        FilePane::new(source, t("files.panel.remote", "Remote"), start, cx);
                    pane.set_host(info.host_id.clone(), info.environment_id.clone());
                    pane
                });
                cx.subscribe(&pane, Self::on_pane).detach();
                self.connection = Some(info);
                self.remote = Remote::Connected(pane);
            }
            Err(_) => self.remote = Remote::Failed,
        }
        self.sync(cx);
    }

    /// Tells the panes where the other one is, and the transfer panel which connection is up.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let remote = match &self.remote {
            Remote::Connected(pane) => Some(pane.clone()),
            _ => None,
        };
        let remote_dir = remote
            .as_ref()
            .and_then(|p| p.read(cx).path().map(str::to_owned));
        let local_dir = self
            .local
            .read(cx)
            .path()
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        self.local
            .update(cx, |p, cx| p.set_transfer_target(remote_dir, cx));
        if let Some(remote) = &remote {
            remote.update(cx, |p, cx| p.set_transfer_target(local_dir, cx));
        }
        let id = self.connection.as_ref().map(|c| c.connection_id.clone());
        let connected = remote.is_some();
        self.transfers
            .update(cx, |p, cx| p.set_connection(id, connected, cx));
        cx.notify();
    }

    fn on_pane(&mut self, pane: Entity<FilePane>, event: &PaneEvent, cx: &mut Context<Self>) {
        let side = pane.read(cx).side();
        match event {
            PaneEvent::PathChanged(path) => {
                if side == Side::Remote {
                    self.remote_path = Some(path.clone());
                }
                self.sync(cx);
            }
            PaneEvent::Send(request) => {
                let direction = match side {
                    Side::Local => Direction::Upload,
                    Side::Remote => Direction::Download,
                };
                self.enqueue(direction, request, cx);
            }
            PaneEvent::Receive(request) => {
                let direction = match side {
                    Side::Local => Direction::Download,
                    Side::Remote => Direction::Upload,
                };
                self.enqueue(direction, request, cx);
            }
            PaneEvent::NotConnected => {
                if side == Side::Remote {
                    self.remote = Remote::Disconnected;
                    self.sync(cx);
                }
            }
        }
    }

    fn enqueue(&mut self, direction: Direction, request: &PaneTransfer, cx: &mut Context<Self>) {
        let (Some(info), Remote::Connected(_)) = (&self.connection, &self.remote) else {
            return;
        };
        let id = info.connection_id.clone();
        let request = request.clone();
        TransferQueue::global(cx).update(cx, |q, cx| {
            q.enqueue(id, direction, request.sources, request.target_dir, cx)
        });
    }

    fn reveal(&mut self, reveal: &Reveal, cx: &mut Context<Self>) {
        let pane = match (reveal.side, &self.remote) {
            (Side::Local, _) => self.local.clone(),
            (Side::Remote, Remote::Connected(pane)) => pane.clone(),
            _ => return,
        };
        let (dir, path) = (reveal.dir.clone(), reveal.path.clone());
        pane.update(cx, |p, cx| p.show(dir, path, cx));
    }

    fn render_remote(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let title = t("files.panel.notConnected", "Not connected");
        let connect = |loading: bool| {
            Button::new("pane-connect")
                .primary()
                .small()
                .icon(IconName::Plug)
                .label(t("files.panel.connect", "Connect"))
                .loading(loading)
                .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx)))
        };
        let state = match &self.remote {
            Remote::Connected(pane) => return pane.clone().into_any_element(),
            Remote::Connecting => {
                let environment = self.environment.as_deref();
                let state = EmptyState::new(title).icon(IconName::Unplug).announced();
                match crate::connect::progress(&self.host_id, environment, cx) {
                    Some(hop) => state.description(hop),
                    None => state,
                }
                .child(connect(true))
                .child(crate::connect::cancel_button(&self.host_id, environment))
            }
            // The connect flow already notified the failure.
            Remote::Failed | Remote::Disconnected => EmptyState::new(title)
                .icon(IconName::Unplug)
                .description(t(
                    "files.panel.connectHint",
                    "Connect to browse the files on this host.",
                ))
                .child(connect(false)),
        };
        state.size_full().into_any_element()
    }
}

impl TabItem for FilesTab {
    fn tab_info(&self, cx: &App) -> TabInfo {
        let status = match &self.remote {
            Remote::Connecting => DotStatus::Connecting,
            Remote::Connected(_) => {
                match crate::connect::connection_status(&self.host_id, cx).dot {
                    DotStatus::Idle => DotStatus::Connected,
                    dot => dot,
                }
            }
            Remote::Failed | Remote::Disconnected => {
                crate::connect::connection_status(&self.host_id, cx).dot
            }
        };
        TabInfo {
            title: t("workspace.tab.files", "Files"),
            status: status.into(),
            host_id: Some(self.host_id.clone()),
        }
    }
}

impl Render for FilesTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let remote = self.render_remote(cx);
        let border = cx.theme().border;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable(SharedString::from(format!("files-split-{}", self.host_id)))
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .border_r_1()
                                    .border_color(border)
                                    .child(self.local.clone()),
                            ),
                        )
                        .child(resizable_panel().child(remote)),
                ),
            )
            .child(self.transfers.clone())
    }
}
