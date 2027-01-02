//! A held Enter only goes to what had the focus when it was pressed.
//!
//! When an Enter closes a dialog, the focus returns to what was behind it, and the repeats of the
//! held key would follow: in a terminal they run the line that waits at the prompt. In the other
//! direction, the Enter that opened a question would answer it.

use std::time::{Duration, Instant};

use gpui_kit::base::{Root, RootPlugin};
use gpui_kit::{
    App, Context, Div, Global, InputEvent as _, InteractiveElement as _, IntoElement, KeyDownEvent,
    KeyUpEvent, Render, Stateful, WeakFocusHandle, Window, div,
};

/// The longest wait before the first repeat of a held key is 1 s, the slowest setting of Windows.
const LONGEST_GAP: Duration = Duration::from_millis(1100);

/// The Enter that is down.
struct Press {
    /// What had the focus. Weak, as Kit gives the focus back only once the handle of the closed
    /// dialog is gone.
    at: WeakFocusHandle,
    last_seen: Instant,
    repeats: bool,
}

#[derive(Default)]
struct HeldEnter {
    press: Option<Press>,
    /// Whether the system marks the repeats of a held key. Its release is not enough to tell: it
    /// is not seen while nothing has the focus, and macOS sends none while Cmd is down.
    marks_repeats: bool,
    /// The key was stopped to read its mark, which only the key listeners get, after the bindings.
    reading: bool,
    /// The mark of the key, when it is sent again.
    is_repeat: Option<bool>,
}

impl Global for HeldEnter {}

/// Before the windows are created.
pub fn init(cx: &mut App) {
    cx.set_global(HeldEnter {
        marks_repeats: cx.compositor_name() != "X11",
        ..Default::default()
    });
    Root::register_plugin(cx, |_, _| KeyEvents);
    // An interceptor sees the keys before the bindings do.
    cx.intercept_keystrokes(|event, window, cx| {
        // Without focus, no listener took it.
        cx.global_mut::<HeldEnter>().reading = false;
        let keystroke = &event.keystroke;
        if keystroke.key != "enter" {
            // The system repeats the last key only.
            if !keystroke.is_modifier_key() {
                forget(cx);
            }
            return;
        }
        let now = cx.background_executor().now();
        let focused = window.focused(cx);
        let held = cx.global_mut::<HeldEnter>();
        let is_repeat = held.is_repeat.take();
        // Without marks, a key that comes after too long a gap is a new press.
        let press = (held.press.take())
            .filter(|press| is_repeat.unwrap_or(now.duration_since(press.last_seen) < LONGEST_GAP));
        let press = match press {
            Some(press) if is_repeat.is_none() && held.marks_repeats => {
                held.reading = true;
                cx.stop_propagation();
                Some(press)
            }
            Some(press) => {
                if focused.is_none_or(|focused| press.at != focused) {
                    cx.stop_propagation();
                }
                Some(Press {
                    last_seen: now,
                    repeats: true,
                    ..press
                })
            }
            None => focused.map(|focused| Press {
                at: focused.downgrade(),
                last_seen: now,
                repeats: false,
            }),
        };
        cx.global_mut::<HeldEnter>().press = press;
    })
    .detach();
}

/// Whether the key being handled repeats a held Enter, for what must act once per press.
pub fn repeats(window: &Window, cx: &App) -> bool {
    window.last_input_was_keyboard()
        && (cx.try_global::<HeldEnter>())
            .and_then(|held| held.press.as_ref())
            .is_some_and(|press| press.repeats)
}

/// Sends the key that was stopped again, with its mark known.
fn read_mark(event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    if !std::mem::take(&mut cx.global_mut::<HeldEnter>().reading) {
        return;
    }
    let event = event.clone();
    window.defer(cx, move |window, cx| {
        cx.global_mut::<HeldEnter>().is_repeat = Some(event.is_held);
        window.dispatch_event(event.to_platform_input(), cx);
    });
}

fn forget(cx: &mut App) {
    cx.global_mut::<HeldEnter>().press = None;
}

/// Sees the events of Enter wherever the focus is in the window, dialogs included.
struct KeyEvents;

impl RootPlugin for KeyEvents {
    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, _: &mut App) {
        let surface = surface.interactivity();
        surface.capture_key_down(read_mark);
        surface.capture_key_up(|event: &KeyUpEvent, _, cx| {
            if event.keystroke.key == "enter" {
                forget(cx);
            }
        });
    }

    fn has_open_layers(&self, _: &App) -> bool {
        false
    }
}

impl Render for KeyEvents {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::button::ButtonVariant;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, FocusHandle, ParentElement as _, TestAppContext};

    use super::*;
    use crate::ui::dialog_buttons::{Answers as _, testing::*};

    /// Counts each Enter, as a terminal takes them; it may open a question with it.
    struct Line {
        focus: FocusHandle,
        asks: bool,
        entered: Rc<Cell<usize>>,
        answered: Rc<Cell<usize>>,
    }

    impl Render for Line {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|line, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key != "enter" {
                        return;
                    }
                    line.entered.set(line.entered.get() + 1);
                    if line.asks {
                        ask(line.answered.clone(), window, cx);
                    }
                }))
                .child("line")
        }
    }

    fn ask(answered: Rc<Cell<usize>>, window: &mut Window, cx: &mut App) {
        window.open_alert_dialog(cx, move |alert, _, _| {
            let answered = answered.clone();
            alert
                .title("Sure?")
                .answers("No", "Yes", ButtonVariant::Danger, move |_, _| {
                    answered.set(answered.get() + 1);
                    true
                })
        });
    }

    /// A window on a system that marks the repeats of a held key, or on X11.
    fn line(
        marks: bool,
        asks: bool,
        cx: &mut TestAppContext,
    ) -> (AnyWindowHandle, Rc<Cell<usize>>, Rc<Cell<usize>>) {
        let (entered, answered) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let counts = (entered.clone(), answered.clone());
        let window = window_of(cx, |window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Line {
                focus,
                asks,
                entered,
                answered,
            }
        });
        cx.update(|cx| cx.global_mut::<HeldEnter>().marks_repeats = marks);
        act(window, cx, |_, _| {});
        (window, counts.0, counts.1)
    }

    fn repeat(marks: bool) -> fn(&mut Window, &mut App) {
        if marks { enter_held } else { enter_down }
    }

    /// A [`Line`] behind a dialog that an Enter has closed. The Enter is still down.
    fn closed(marks: bool, cx: &mut TestAppContext) -> (AnyWindowHandle, Rc<Cell<usize>>) {
        let (window, entered, _) = line(marks, false, cx);
        act(window, cx, |w, cx| {
            let content = cx.focus_handle();
            let inside = content.clone();
            w.open_dialog(cx, move |dialog, _, _| {
                dialog.child(div().track_focus(&inside).child("text"))
            });
            content.focus(w, cx);
        });
        assert!(is_open(window, cx));
        act(window, cx, enter_down);
        assert!(!is_open(window, cx));
        (window, entered)
    }

    /// Kit gives the focus back once the dialog has faded out.
    fn faded(window: AnyWindowHandle, cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_millis(300));
        act(window, cx, |w, cx| assert!(w.focused(cx).is_some()));
    }

    fn stays_where_it_was_pressed(marks: bool, cx: &mut TestAppContext) {
        let (window, entered, _) = line(marks, false, cx);
        act(window, cx, enter_down);
        for _ in 0..2 {
            act(window, cx, repeat(marks));
        }
        assert_eq!(entered.get(), 3);
    }

    #[gpui_kit::test]
    fn a_held_enter_stays_where_it_was_pressed(cx: &mut TestAppContext) {
        stays_where_it_was_pressed(true, cx);
    }

    #[gpui_kit::test]
    fn a_held_enter_stays_where_it_was_pressed_on_x11(cx: &mut TestAppContext) {
        stays_where_it_was_pressed(false, cx);
    }

    fn does_not_reach_what_is_behind(marks: bool, cx: &mut TestAppContext) {
        let (window, entered) = closed(marks, cx);
        act(window, cx, repeat(marks));
        faded(window, cx);
        for _ in 0..20 {
            cx.executor().advance_clock(Duration::from_millis(500));
            act(window, cx, repeat(marks));
        }
        assert_eq!(entered.get(), 0);

        act(window, cx, enter_up);
        act(window, cx, enter_down);
        assert_eq!(entered.get(), 1);
    }

    #[gpui_kit::test]
    fn the_enter_that_closed_a_dialog_does_not_reach_what_is_behind(cx: &mut TestAppContext) {
        does_not_reach_what_is_behind(true, cx);
    }

    #[gpui_kit::test]
    fn the_enter_that_closed_a_dialog_does_not_reach_what_is_behind_on_x11(
        cx: &mut TestAppContext,
    ) {
        does_not_reach_what_is_behind(false, cx);
    }

    #[gpui_kit::test]
    fn a_release_nobody_saw_costs_no_enter(cx: &mut TestAppContext) {
        let (window, entered) = closed(true, cx);
        faded(window, cx);
        act(window, cx, enter_down);
        assert_eq!(entered.get(), 1);
        act(window, cx, enter_held);
        assert_eq!(entered.get(), 2);
    }

    #[gpui_kit::test]
    fn a_release_nobody_saw_costs_no_enter_after_a_key_or_a_while_on_x11(cx: &mut TestAppContext) {
        let (window, entered) = closed(false, cx);
        act(window, cx, enter_up);
        faded(window, cx);
        act(window, cx, |w, cx| {
            w.press("l", cx);
            w.press("enter", cx);
        });
        assert_eq!(entered.get(), 1);

        act(window, cx, enter_down);
        cx.executor().advance_clock(Duration::from_secs(2));
        act(window, cx, |w, cx| w.press("enter", cx));
        assert_eq!(entered.get(), 3);
    }

    fn does_not_answer(marks: bool, cx: &mut TestAppContext) {
        let (window, entered, answered) = line(marks, true, cx);
        act(window, cx, |w, cx| {
            enter_down(w, cx);
            repeat(marks)(w, cx);
        });
        act(window, cx, repeat(marks));
        act(window, cx, enter_up);
        assert!(is_open(window, cx));
        assert_eq!((entered.get(), answered.get()), (1, 0));
        assert!(focused("cancel", window, cx));
    }

    #[gpui_kit::test]
    fn the_enter_that_opened_a_question_does_not_answer_it(cx: &mut TestAppContext) {
        does_not_answer(true, cx);
    }

    #[gpui_kit::test]
    fn the_enter_that_opened_a_question_does_not_answer_it_on_x11(cx: &mut TestAppContext) {
        does_not_answer(false, cx);
    }
}
