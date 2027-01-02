//! The buttons at the bottom of a dialog, and the two answers of a question.
//!
//! Kit gives Enter to the dialog, not to the focused button, so that Enter with the focus on
//! Cancel would delete. [`DialogButtons`] and [`OnEnter`] give it back to the button: everywhere
//! else in the dialog it still runs the default action, except in a question with a danger.

use gpui_kit::base::actions::{Cancel, Confirm};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::{AlertDialog, Dialog, DialogFooter};
use gpui_kit::component::{StyledExt as _, WindowExt as _};
use gpui_kit::{
    AnyElement, App, Div, InteractiveElement as _, IntoElement, KeyBinding, NoAction,
    ParentElement, RenderOnce, SharedString, StyleRefinement, Styled, Window, div,
};

/// For a row of buttons that is not the footer of a dialog.
pub const CONTEXT: &str = "DialogButtons";
const CHOICE_CONTEXT: &str = "DialogChoice";

pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("enter", NoAction, Some(CONTEXT))]);
}

/// Use it for `footer` in place of Kit's `DialogFooter`.
#[derive(IntoElement, Default)]
pub struct DialogButtons {
    style: StyleRefinement,
    children: Vec<AnyElement>,
}

impl DialogButtons {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ParentElement for DialogButtons {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl Styled for DialogButtons {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for DialogButtons {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div().key_context(CONTEXT).child(
            DialogFooter::new()
                .refine_style(&self.style)
                .children(self.children),
        )
    }
}

pub trait OnEnter {
    /// The default action of a dialog, in place of Kit's `on_ok`; `true` closes the dialog. It is
    /// not for a focused button or link of the dialog, the close button included: Enter presses it.
    fn on_enter(self, act: impl Fn(&mut Window, &mut App) -> bool + 'static) -> Self;
}

impl OnEnter for Dialog {
    #[expect(clippy::disallowed_methods, reason = "the one place that wraps it")]
    fn on_enter(self, act: impl Fn(&mut Window, &mut App) -> bool + 'static) -> Self {
        self.on_ok(move |_, window, cx| {
            if presses_focused(window, cx) {
                cx.propagate();
                false
            } else {
                act(window, cx)
            }
        })
    }
}

/// Whether the focus is on a control other than a text field or a [`choice`].
fn presses_focused(window: &mut Window, cx: &mut App) -> bool {
    window.focused(cx).is_some_and(|focus| focus.tab_stop)
        && !window.has_focused_input(cx)
        && !focus_in(CHOICE_CONTEXT, window)
}

fn focus_in(context: &str, window: &Window) -> bool {
    (window.context_stack().iter()).any(|parent| parent.contains(context))
}

/// Around a checkbox, a switch or radio buttons where Enter is the default action of the dialog,
/// as in its text fields. Space changes them.
pub fn choice(control: impl IntoElement) -> Div {
    div().flex().key_context(CHOICE_CONTEXT).child(control)
}

pub trait Answers {
    /// The Cancel and OK buttons of a question, in place of `cancel_text`, `ok_text`, `ok_variant`
    /// and `on_ok`; `confirmed` is for OK, and closes the question with `true`. When OK is a
    /// danger, the question opens with the focus on Cancel, and Enter does it on that button only.
    /// Otherwise it opens on OK, which is also the default action.
    fn answers(
        self,
        cancel: impl Into<SharedString>,
        ok: impl Into<SharedString>,
        variant: ButtonVariant,
        confirmed: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self;
}

impl Answers for AlertDialog {
    #[expect(clippy::disallowed_methods, reason = "the one place that wraps it")]
    fn answers(
        self,
        cancel: impl Into<SharedString>,
        ok: impl Into<SharedString>,
        variant: ButtonVariant,
        confirmed: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        let danger = variant == ButtonVariant::Danger;
        self.footer(AnswerButtons {
            cancel: cancel.into(),
            ok: ok.into(),
            variant,
        })
        .on_ok(move |_, window, cx| {
            // OK takes the focus when it is clicked.
            if danger && !focus_in(CONTEXT, window) {
                cx.propagate();
                false
            } else {
                confirmed(window, cx)
            }
        })
    }
}

#[derive(IntoElement)]
struct AnswerButtons {
    cancel: SharedString,
    ok: SharedString,
    variant: ButtonVariant,
}

impl RenderOnce for AnswerButtons {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let danger = self.variant == ButtonVariant::Danger;
        let (cancel, ok) = window
            .use_keyed_state("answers", cx, |window, cx| {
                let handles = (cx.focus_handle(), cx.focus_handle());
                let first = if danger { &handles.0 } else { &handles.1 };
                first.focus(window, cx);
                handles
            })
            .read(cx)
            .clone();
        // Sent from the button, so that they reach this dialog wherever the focus is.
        let (cancelled, confirmed) = (cancel.clone(), ok.clone());
        DialogButtons::new()
            .child(
                Button::new("cancel")
                    .label(self.cancel)
                    .track_focus(&cancel)
                    .on_click(move |_, window, cx| cancelled.dispatch_action(&Cancel, window, cx)),
            )
            .child(
                Button::new("ok")
                    .label(self.ok)
                    .with_variant(self.variant)
                    .track_focus(&ok)
                    .on_click(move |_, window, cx| {
                        confirmed.focus(window, cx);
                        confirmed.dispatch_action(&Confirm { secondary: false }, window, cx)
                    }),
            )
    }
}

/// Keys in the dialogs of a window, for the tests of each dialog.
#[cfg(test)]
pub mod testing {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext as _, Context, ElementId, Global, InputEvent as _,
        IntoElement, KeyDownEvent, KeyUpEvent, Keystroke, Render, TestAppContext, Window, div,
    };

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    pub fn window(cx: &mut TestAppContext) -> AnyWindowHandle {
        window_of(cx, |_, _| Blank)
    }

    struct Started;

    impl Global for Started {}

    pub fn window_of<V: Render>(
        cx: &mut TestAppContext,
        build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> AnyWindowHandle {
        cx.update(|cx| {
            // A test may open several windows.
            if !cx.has_global::<Started>() {
                cx.set_global(Started);
                gpui_kit::init(cx);
                super::init(cx);
                crate::ui::held_enter::init(cx);
                cx.set_reduce_motion(true);
            }
        });
        cx.add_window(|window, cx| {
            let view = cx.new(|cx| build(window, cx));
            gpui_kit::base::Root::new(view, window, cx)
        })
        .into()
    }

    pub fn act<T>(
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> T {
        let result = cx.update_window(window, |_, w, cx| act(w, cx)).unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, cx| w.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        result
    }

    pub fn is_open(window: AnyWindowHandle, cx: &mut TestAppContext) -> bool {
        act(window, cx, |w, _| w.try_find("dialog").is_some())
    }

    pub fn focused(
        id: impl Into<ElementId>,
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
    ) -> bool {
        let id = id.into();
        act(window, cx, |w, _| w.find(id).focused() == Some(true))
    }

    pub fn tab_to(id: &'static str, window: AnyWindowHandle, cx: &mut TestAppContext) {
        for _ in 0..8 {
            act(window, cx, |w, cx| w.press("tab", cx));
            if focused(id, window, cx) {
                return;
            }
        }
        panic!("Tab does not reach {id}");
    }

    /// A key down of Enter, sent to the window as it is, without a frame first. On X11, so are
    /// the repeats of a held one.
    pub fn enter_down(window: &mut Window, cx: &mut App) {
        enter(false, window, cx);
    }

    /// A repeat of a held Enter, marked as such by the system.
    pub fn enter_held(window: &mut Window, cx: &mut App) {
        enter(true, window, cx);
    }

    fn enter(is_held: bool, window: &mut Window, cx: &mut App) {
        let event = KeyDownEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
            is_held,
            prefer_character_input: false,
        };
        window.dispatch_event(event.to_platform_input(), cx);
    }

    pub fn enter_up(window: &mut Window, cx: &mut App) {
        let event = KeyUpEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
        };
        window.dispatch_event(event.to_platform_input(), cx);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::component::checkbox::Checkbox;
    use gpui_kit::component::input::{Input, InputState};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};

    use super::testing::*;
    use super::*;

    /// The keys pressed as the question opens, and whether that answered OK or Cancel.
    fn answer(variant: ButtonVariant, keys: &[&str], cx: &mut TestAppContext) -> &'static str {
        let window = window(cx);
        let answer = Rc::new(Cell::new("none"));
        let given = answer.clone();
        act(window, cx, |w, cx| {
            w.open_alert_dialog(cx, move |alert, _, _| {
                let (ok, cancel) = (given.clone(), given.clone());
                alert
                    .title("Sure?")
                    .child(Checkbox::new("files").label("Files too"))
                    .answers("No", "Yes", variant, move |_, _| {
                        ok.set("ok");
                        true
                    })
                    .on_cancel(move |_, _, _| {
                        cancel.set("cancel");
                        true
                    })
            });
        });
        for key in keys {
            act(window, cx, |w, cx| w.press(key, cx));
        }
        assert_eq!(is_open(window, cx), answer.get() == "none");
        answer.get()
    }

    #[gpui_kit::test]
    fn a_dangerous_question_opens_on_cancel(cx: &mut TestAppContext) {
        for (keys, expected) in [
            (["enter"].as_slice(), "cancel"),
            (&["space"], "cancel"),
            (&["escape"], "cancel"),
            (&["tab", "enter"], "ok"),
            (&["tab", "space"], "ok"),
            // On the checkbox.
            (&["shift-tab", "enter"], "none"),
        ] {
            assert_eq!(
                answer(ButtonVariant::Danger, keys, cx),
                expected,
                "{keys:?}"
            );
        }
    }

    #[gpui_kit::test]
    fn another_question_opens_on_ok(cx: &mut TestAppContext) {
        for (keys, expected) in [
            (["enter"].as_slice(), "ok"),
            (&["escape"], "cancel"),
            (&["shift-tab", "enter"], "cancel"),
            // From the rest of the dialog, Enter is the default action as before.
            (&["tab", "enter"], "ok"),
        ] {
            assert_eq!(
                answer(ButtonVariant::Primary, keys, cx),
                expected,
                "{keys:?}"
            );
        }
    }
    #[gpui_kit::test]
    fn enter_presses_the_focused_button_of_a_dialog_and_is_its_default_action_elsewhere(
        cx: &mut TestAppContext,
    ) {
        for (focus, expected) in [
            ("field", ("default", true)),
            ("remember", ("default", true)),
            ("notes", ("link", true)),
            ("browse", ("button", true)),
            ("close", ("none", false)),
        ] {
            let window = window(cx);
            let done = Rc::new(Cell::new("none"));
            let did = done.clone();
            act(window, cx, |w, cx| {
                let input = cx.new(|cx| InputState::new(w, cx));
                w.open_dialog(cx, move |dialog, _, _| {
                    let (default, link, button) = (did.clone(), did.clone(), did.clone());
                    dialog
                        .title("Form")
                        .on_enter(move |_, _| {
                            default.set("default");
                            false
                        })
                        .child(
                            Input::new(&input).id("field").suffix(
                                Button::new("browse")
                                    .label("Browse")
                                    .on_click(move |_, _, _| button.set("button")),
                            ),
                        )
                        .child(choice(Checkbox::new("remember").label("Remember")))
                        .child(
                            Button::new("notes")
                                .link()
                                .label("Notes")
                                .on_click(move |_, _, _| link.set("link")),
                        )
                });
            });
            tab_to(focus, window, cx);
            act(window, cx, |w, cx| w.press("enter", cx));
            assert_eq!((done.get(), is_open(window, cx)), expected, "{focus}");
        }
    }
}
