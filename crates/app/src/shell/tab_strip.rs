//! One row of workspace tabs: status dot, kind icon, host and title, close button. Hidden when
//! no tab is open.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::{
    App, Entity, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _, Window,
    div,
};

use super::workspace::Workspace;
use crate::connect::Connections;
use crate::i18n::t;
use crate::model::AppModel;
use crate::ui::StatusDot;

#[derive(IntoElement)]
pub struct TabStrip {
    workspace: Entity<Workspace>,
}

impl TabStrip {
    pub fn new(workspace: Entity<Workspace>) -> Self {
        Self { workspace }
    }
}

impl RenderOnce for TabStrip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        if workspace.tabs.is_empty() {
            return div().into_any_element();
        }
        let tabs: Vec<Tab> = workspace
            .tabs
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let info = entry.info(cx);
                let label = label(info.title.clone(), info.host_id.as_deref(), cx);
                let close = {
                    let workspace = self.workspace.clone();
                    Button::new(("close-tab", i))
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .tooltip(t("workspace.closeTab", "Close tab"))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            crate::editor::close_tab(&workspace, i, window, cx);
                        })
                };
                Tab::new()
                    .label(label.clone())
                    .aria_label(label)
                    .prefix(
                        h_flex()
                            .pl_2()
                            .gap_1p5()
                            .child(StatusDot::new(info.status))
                            .child(Icon::new(kind_icon(&entry.key)).small()),
                    )
                    .suffix(close)
            })
            .collect();
        let selected = workspace.active;
        let workspace = self.workspace.clone();
        let mut bar =
            TabBar::new("workspace-tabs")
                .children(tabs)
                .on_click(move |index: &usize, _, cx| {
                    let index = *index;
                    workspace.update(cx, |w, cx| w.activate(index, cx));
                });
        if let Some(selected) = selected {
            bar = bar.selected_index(selected);
        }
        bar.into_any_element()
    }
}

fn kind_icon(key: &str) -> IconName {
    match key.split(':').next() {
        Some("terminal") => IconName::SquareTerminal,
        Some("files") => IconName::FolderOpen,
        Some("edit") => IconName::FilePen,
        Some("request") => IconName::Globe,
        Some("host-editor") => IconName::Server,
        Some("tunnels") => IconName::ArrowRightLeft,
        _ => IconName::File,
    }
}

/// `host · title`, with the environment the host is connected under when there is one.
fn label(title: SharedString, host_id: Option<&str>, cx: &App) -> SharedString {
    let Some(host_id) = host_id else {
        return title;
    };
    let model = AppModel::global(cx);
    let model = model.read(cx);
    let Some(host) = model.host(host_id) else {
        return title;
    };
    let environment = Connections::global(cx).and_then(|c| {
        let connected = c.read(cx).registry.connected_of(host_id);
        // Only a single environment names the tab without guessing which one it uses.
        let [entry] = connected.as_slice() else {
            return None;
        };
        let env = entry.environment_id.as_deref()?;
        let project = model.project(host.project_id.as_deref()?)?;
        Some(project.environment(env)?.name.clone())
    });
    match environment {
        Some(env) => format!("{} ({env}) · {title}", host.name).into(),
        None => format!("{} · {title}", host.name).into(),
    }
}
