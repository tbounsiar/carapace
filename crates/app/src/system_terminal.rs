//! "New system terminal": the OS terminal running the system `ssh` on a host. The core builds
//! and starts the process; this module adds the menu entry and reports failures.

use carapace_core::error::CommandError;
use carapace_core::resolve;
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::{App, IntoElement as _, ParentElement as _, Styled as _, Window, div};

use crate::backend::BackendExt as _;
use crate::i18n::{error_text, t};

/// The entry for a host's menu. Its second line says that `ssh` does its own authentication
/// and host key checks, since Carapace's own prompts and known_hosts do not apply there.
/// Disabled for a host with a jump host (`has_jump`), with the reason there instead.
pub fn menu_item(host_id: String, environment_id: Option<String>, has_jump: bool) -> PopupMenuItem {
    let label = t("projectTree.actions.systemTerminal", "New system terminal");
    let hint = if has_jump {
        t(
            "jumpHost.systemTerminal",
            "Not available for hosts with a jump host. Use New terminal.",
        )
    } else {
        hint()
    };
    let spoken = if has_jump {
        format!("{label}. {hint}").into()
    } else {
        label.clone()
    };
    PopupMenuItem::element(move |_, cx| {
        v_flex()
            .gap_0p5()
            .child(label.clone())
            .child(
                div()
                    .text_xs()
                    .max_w_80()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint.clone()),
            )
            .into_any_element()
    })
    .icon(IconName::SquareTerminal)
    .accessibility_label(spoken)
    .disabled(has_jump)
    .on_click(move |_, window, cx| open(host_id.clone(), environment_id.clone(), window, cx))
}

fn hint() -> gpui_kit::SharedString {
    t(
        "projectTree.actions.systemTerminalHint",
        "Runs your ssh client, which asks for passwords and checks host keys in ~/.ssh/known_hosts itself. Carapace passes no secrets.",
    )
}

/// Resolves the host under `environment_id` and starts the terminal off the UI thread.
pub fn open(host_id: String, environment_id: Option<String>, window: &mut Window, cx: &mut App) {
    let store = cx.backend().store.clone();
    let run = cx.backend().blocking(move || {
        let target = resolve::target(&store, &host_id, environment_id.as_deref())?;
        carapace_core::system_terminal::open(&target)
    });
    window
        .spawn(cx, async move |cx| {
            let result = run.await.unwrap_or_else(|| {
                Err(CommandError::new(
                    "cancelled",
                    carapace_core::text::Text::plain("cancelled"),
                ))
            });
            if let Err(e) = result {
                let _ = cx.update(|window, cx| {
                    window.push_notification(
                        Notification::error(error_text(&e)).title(t(
                            "projectTree.actions.systemTerminalFailed",
                            "System terminal not opened",
                        )),
                        cx,
                    )
                });
            }
        })
        .detach();
}
