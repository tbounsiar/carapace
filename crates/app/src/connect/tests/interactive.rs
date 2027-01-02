use carapace_core::ssh::{InteractiveAnswers, InteractivePrompt, InteractiveReason};

use super::*;
use crate::connect::dialogs::{InteractiveQuestion, ask_interactive, show_wait};
use crate::connect::prompts::{HopContext, interactive_refusal};
use crate::connect::questions::Turn;

fn prompt(text: &str, echo: bool) -> InteractivePrompt {
    InteractivePrompt {
        text: text.into(),
        echo,
    }
}

fn questions(prompts: Vec<InteractivePrompt>) -> InteractiveQuestion {
    InteractiveQuestion {
        subject: "me@example.test:2222".into(),
        reason: None,
        said: Vec::new(),
        name: "PAM".into(),
        instructions: "Enter the code of your token.".into(),
        prompts,
    }
}

fn ask_them(
    question: InteractiveQuestion,
    handle: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Pending<InteractiveAnswers> {
    open(handle, cx, |w, cx| {
        ask_interactive(question, None, false, w, cx)
    })
}

fn answered(pending: &mut Pending<InteractiveAnswers>) -> Option<Option<Vec<String>>> {
    let answers = pending.answer.try_recv().unwrap()?;
    Some(answers.map(|a| a.iter().map(|s| s.expose_secret().to_owned()).collect()))
}

#[gpui_kit::test]
async fn enter_goes_through_the_questions_and_submits_the_last(cx: &mut TestAppContext) {
    let handle = window(cx);
    let two = questions(vec![prompt("Password:", false), prompt("Code:", true)]);
    let mut pending = ask_them(two, handle, cx);
    act(handle, cx, |w, cx| {
        w.input("pw", cx);
        w.press("enter", cx);
    });
    assert_eq!(answered(&mut pending), None);
    assert!(shown(handle, cx, "dialog"));
    act(handle, cx, |w, cx| {
        w.input("123", cx);
        w.press("enter", cx);
    });
    settled(handle, cx).await;
    assert_eq!(
        answered(&mut pending),
        Some(Some(vec!["pw".into(), "123".into()]))
    );
}

#[gpui_kit::test]
async fn an_empty_answer_can_be_sent(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut pending = ask_them(questions(vec![prompt("", true)]), handle, cx);
    act(handle, cx, |w, cx| w.click("interactive-submit", cx));
    settled(handle, cx).await;
    assert_eq!(answered(&mut pending), Some(Some(vec![String::new()])));
}

#[gpui_kit::test]
async fn questions_closed_without_an_answer_are_cancelled(cx: &mut TestAppContext) {
    let handle = window(cx);
    let one = || questions(vec![prompt("Code:", false)]);
    let mut pending = ask_them(one(), handle, cx);
    act(handle, cx, |w, cx| {
        w.input("12", cx);
        w.press("escape", cx);
    });
    settled(handle, cx).await;
    assert_eq!(answered(&mut pending), Some(None));

    let mut pending = ask_them(one(), handle, cx);
    act(handle, cx, |w, cx| w.click("interactive-cancel", cx));
    settled(handle, cx).await;
    assert_eq!(answered(&mut pending), Some(None));

    // The connect ended on its own.
    drop(ask_them(one(), handle, cx));
    settled(handle, cx).await;
}

#[gpui_kit::test]
async fn an_answer_is_shown_only_when_the_server_allows_it(cx: &mut TestAppContext) {
    let handle = window(cx);
    let two = questions(vec![prompt("Password:", false), prompt("Code:", true)]);
    let _pending = ask_them(two, handle, cx);
    act(handle, cx, |w, cx| {
        w.input("hidden-1", cx);
        w.press("enter", cx);
        w.input("shown-2", cx);
        w.render_frame(cx);
        assert_ne!(w.find("interactive-answer-0").value(), Some("hidden-1"));
        assert_eq!(w.find("interactive-answer-1").value(), Some("shown-2"));
    });
}

#[gpui_kit::test]
async fn the_dialog_names_the_hop_and_the_refusal(cx: &mut TestAppContext) {
    let handle = window(cx);
    let hop = HopContext {
        place: carapace_core::resolve::Place {
            name: "bastion".into(),
            n: 1,
            total: 2,
        },
        target: "db".into(),
        previous: None,
    };
    let refused = InteractiveQuestion {
        reason: Some(InteractiveReason::AnswerRefused),
        ..questions(vec![prompt("Code:", false)])
    };
    let _pending = open(handle, cx, |w, cx| {
        ask_interactive(refused, Some(&hop), false, w, cx)
    });
    assert!(shown(handle, cx, "interactive-refusal"));
    act(handle, cx, |w, cx| {
        w.render_frame(cx);
        assert_eq!(w.find("interactive-hop").value(), Some(&*hop.line()));
        assert_eq!(w.find("interactive-answer-0").label(), Some("Code:"));
    });
}

#[test]
fn an_accepted_first_step_is_no_refusal() {
    use InteractiveReason::*;
    assert_eq!(interactive_refusal(MoreNeeded), None);
    for refused in [PasswordRefused, KeyRefused, AnswerRefused] {
        assert!(interactive_refusal(refused).is_some());
    }
}

/// The most text the core lets through: the buttons stay in the window.
#[gpui_kit::test]
async fn long_questions_keep_the_buttons_in_reach(cx: &mut TestAppContext) {
    let handle = window(cx);
    let long = InteractiveQuestion {
        name: "n".repeat(80),
        instructions: ["w".repeat(49).as_str(); 20].join("\n"),
        reason: Some(InteractiveReason::AnswerRefused),
        prompts: (0..8).map(|_| prompt(&"p".repeat(1000), false)).collect(),
        ..questions(vec![])
    };
    let mut pending = ask_them(long, handle, cx);
    act(handle, cx, |w, cx| {
        w.render_frame(cx);
        let window = w.viewport_size();
        let button = w.find("interactive-submit").bounds();
        assert!(button.bottom() <= window.height && button.right() <= window.width);
        w.click("interactive-submit", cx);
    });
    settled(handle, cx).await;
    assert_eq!(answered(&mut pending).flatten().map(|a| a.len()), Some(8));
}

#[gpui_kit::test]
async fn enter_on_the_cancel_button_cancels(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut pending = ask_them(questions(vec![prompt("Code:", false)]), handle, cx);
    act(handle, cx, |w, cx| w.input("123", cx));
    tab_to("interactive-cancel", handle, cx);
    act(handle, cx, |w, cx| w.press("enter", cx));
    settled(handle, cx).await;
    assert_eq!(answered(&mut pending), Some(None));

    let mut pending = ask_them(questions(vec![prompt("Code:", false)]), handle, cx);
    act(handle, cx, |w, cx| w.input("123", cx));
    tab_to("interactive-submit", handle, cx);
    act(handle, cx, |w, cx| w.press("enter", cx));
    settled(handle, cx).await;
    assert_eq!(answered(&mut pending), Some(Some(vec!["123".into()])));

    let mut pending = ask_them(questions(vec![prompt("Code:", false)]), handle, cx);
    act(handle, cx, |w, cx| w.input("123", cx));
    tab_to("close", handle, cx);
    act(handle, cx, |w, cx| w.press("enter", cx));
    settled(handle, cx).await;
    assert_eq!(answered(&mut pending), Some(None));
}

#[gpui_kit::test]
async fn keys_meant_for_something_else_do_not_answer(cx: &mut TestAppContext) {
    let handle = window(cx);
    let one = questions(vec![prompt("Code:", true)]);
    let mut pending = open(handle, cx, |w, cx| ask_interactive(one, None, true, w, cx));
    // Longer than the pause it takes, without one.
    for _ in 0..4 {
        act(handle, cx, |w, cx| w.input("ls", cx));
        act(handle, cx, |w, cx| w.press("enter", cx));
        cx.executor().advance_clock(Duration::from_millis(300));
    }
    assert_eq!(answered(&mut pending), None);
    act(handle, cx, |w, cx| {
        w.render_frame(cx);
        assert_eq!(w.find("interactive-answer-0").value().unwrap_or(""), "");
    });
    cx.executor().advance_clock(Duration::from_millis(600));
    act(handle, cx, |w, cx| {
        w.input("123", cx);
        w.press("enter", cx);
    });
    settled(handle, cx).await;
    assert_eq!(answered(&mut pending), Some(Some(vec!["123".into()])));
}

#[gpui_kit::test]
async fn waiting_for_the_server_can_be_given_up(cx: &mut TestAppContext) {
    let handle = window(cx);
    let wait = |cx: &mut TestAppContext| {
        open(handle, cx, |w, cx| {
            let said = vec!["Approve on your phone.".to_owned()];
            show_wait(
                "me@example.test:22".into(),
                said,
                None,
                Default::default(),
                w,
                cx,
            )
        })
    };
    let mut pending = wait(cx);
    // Enter was for what had the focus before.
    act(handle, cx, |w, cx| w.press("enter", cx));
    assert_eq!(pending.answer.try_recv(), Ok(None));
    act(handle, cx, |w, cx| w.click("wait-cancel", cx));
    settled(handle, cx).await;
    assert_eq!(pending.answer.try_recv(), Ok(Some(())));

    for button in ["wait-cancel", "close"] {
        let mut pending = wait(cx);
        cx.executor().advance_clock(Duration::from_millis(600));
        tab_to(button, handle, cx);
        act(handle, cx, |w, cx| w.press("enter", cx));
        settled(handle, cx).await;
        assert_eq!(pending.answer.try_recv(), Ok(Some(())), "{button}");
    }

    let mut pending = wait(cx);
    act(handle, cx, |w, cx| w.press("escape", cx));
    assert_eq!(pending.answer.try_recv(), Ok(None));
    cx.executor().advance_clock(Duration::from_millis(600));
    act(handle, cx, |w, cx| w.press("escape", cx));
    settled(handle, cx).await;
    assert_eq!(pending.answer.try_recv(), Ok(Some(())));

    // The server replied.
    drop(wait(cx));
    settled(handle, cx).await;
}

struct Editing(gpui_kit::Entity<gpui_kit::component::input::InputState>);

impl Render for Editing {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui_kit::component::input::Input::new(&self.0).id("editing")
    }
}

#[gpui_kit::test]
fn a_dialog_waits_for_the_user_to_stop_typing(cx: &mut TestAppContext) {
    use futures::FutureExt as _;
    use gpui_kit::component::input::InputState;
    cx.update(gpui_kit::init);
    let handle: AnyWindowHandle = cx
        .add_window(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            input.update(cx, |input, cx| input.focus(window, cx));
            Root::new(cx.new(|_| Editing(input)), window, cx)
        })
        .into();
    let mut turn = None;
    act(handle, cx, |w, cx| {
        w.render_frame(cx);
        turn = Some(Turn::new(w, cx));
    });
    let turn = turn.unwrap();
    let mut comes = None;
    act(handle, cx, |w, cx| {
        w.press("a", cx);
        comes = Some(turn.comes(&w.to_async(cx)).boxed_local());
    });
    let mut comes = comes.unwrap();
    for _ in 0..5 {
        assert!((&mut comes).now_or_never().is_none());
        cx.executor().advance_clock(Duration::from_millis(500));
        act(handle, cx, |w, cx| w.press("b", cx));
    }
    act(handle, cx, |w, cx| {
        w.render_frame(cx);
        assert_eq!(w.find("editing").focused(), Some(true));
    });
    cx.executor().advance_clock(Duration::from_millis(1100));
    assert!((&mut comes).now_or_never().is_some());
}

/// Every prompt that opens on its own ignores the keys of the first moments.
#[gpui_kit::test]
async fn early_keys_answer_no_prompt(cx: &mut TestAppContext) {
    let handle = window(cx);
    let early = |cx: &mut TestAppContext| {
        for key in ["enter", "escape", "space"] {
            act(handle, cx, |w, cx| w.press(key, cx));
            assert!(shown(handle, cx, "dialog"), "{key}");
        }
    };
    let mut key = open(handle, cx, |w, cx| {
        dialogs::ask_host_key(question(), None, true, w, cx)
    });
    early(cx);
    assert_eq!(key.answer.try_recv(), Ok(None));
    drop(key);
    settled(handle, cx).await;

    let mut key = open(handle, cx, |w, cx| {
        dialogs::confirm_replace(changed(), None, true, w, cx)
    });
    early(cx);
    assert_eq!(key.answer.try_recv(), Ok(None));
    drop(key);
    settled(handle, cx).await;

    let mut secret = open(handle, cx, |w, cx| {
        dialogs::ask_test_secret(password(), "me@example.test:22".into(), None, true, w, cx)
    });
    act(handle, cx, |w, cx| w.input("ls -l", cx));
    early(cx);
    assert!(secret.answer.try_recv().unwrap().is_none());
    // A click is meant for the dialog.
    act(handle, cx, |w, cx| w.click("credential-cancel", cx));
    settled(handle, cx).await;
    assert!(matches!(secret.answer.try_recv(), Ok(Some(None))));
}
