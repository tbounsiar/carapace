//! Notifications from code that holds no window: background results, menu actions, global state.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{AnyWindowHandle, App};

/// The window to talk to the user in: the active one, else the app's window. No window is active
/// while the user is in another application, or on Windows while a system dialog is open.
pub fn any_window(cx: &App) -> Option<AnyWindowHandle> {
    cx.active_window()
        .or_else(|| cx.windows().into_iter().next())
}

/// Shows `note` in [`any_window`], once the current update is over: a window cannot be updated
/// again from inside its own update, such as a menu item's click.
pub fn notify(note: Notification, cx: &mut App) {
    cx.defer(move |cx| {
        let shown = any_window(cx)
            .map(|window| window.update(cx, |_, window, cx| window.push_notification(note, cx)));
        if !matches!(shown, Some(Ok(()))) {
            log::warn!("a notification had no window to show in");
        }
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::base::Root;
    use gpui_kit::{AppContext as _, Empty, TestAppContext};

    use super::*;

    fn shown(window: AnyWindowHandle, cx: &mut TestAppContext) -> usize {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.notifications(cx).len())
            .unwrap()
    }

    #[gpui_kit::test]
    fn a_notification_shows_without_an_active_window_and_from_a_window_update(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let window: AnyWindowHandle = cx
            .add_window(|window, cx| {
                let view = cx.new(|_| Empty);
                Root::new(view, window, cx)
            })
            .into();
        cx.update(|cx| {
            assert!(cx.active_window().is_none());
            notify(Notification::success("one"), cx);
        });
        assert_eq!(shown(window, cx), 1);
        cx.update_window(window, |_, _, cx| notify(Notification::success("two"), cx))
            .unwrap();
        assert_eq!(shown(window, cx), 2);
    }
}
