//! Asks for a name: new and renamed projects, collections and requests; a new request also
//! picks its location.

use std::rc::Rc;

use carapace_core::error::CommandError;
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::Select;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Window,
};

use super::form_dialog::{self, Closer};
use super::location::{self, Picker};
use super::{name_taken, validate};
use crate::i18n::{error_text, t};

pub type Done = Box<dyn FnOnce(Result<(), CommandError>, &mut App)>;

pub struct Spec {
    pub title: SharedString,
    pub submit: SharedString,
    pub initial: String,
    pub placeholder: Option<SharedString>,
    /// `project` or `collection`, for the conflict message.
    pub noun: &'static str,
}

pub struct NameForm {
    input: Entity<InputState>,
    location: Option<Picker>,
    error: Option<SharedString>,
    busy: bool,
    noun: &'static str,
}

impl NameForm {
    /// The trimmed name, or the message shown under the field.
    fn checked(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let label = t("projectTree.nameDialog.name", "Name");
        let value = self.input.read(cx).value().to_string();
        match validate::name(&label, &value) {
            Ok(()) => Some(value.trim().to_owned()),
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                None
            }
        }
    }

    fn failed(&mut self, error: &CommandError, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = Some(match error.code {
            "conflict" | "already_exists" => name_taken(self.noun),
            _ => error_text(error),
        });
        cx.notify();
    }
}

impl Render for NameForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut name = field()
            .label(t("projectTree.nameDialog.name", "Name"))
            .required(true)
            .child(Input::new(&self.input));
        if let Some(error) = &self.error {
            name = name.error(error.clone());
        }
        let form = v_form().child(name);
        match &self.location {
            Some(location) => form.child(
                field()
                    .label(t("manage.hostEditor.location", "Location"))
                    .child(Select::new(location)),
            ),
            None => form,
        }
    }
}

/// `save` gets the checked name and a callback for the result: the dialog closes on success
/// and shows the error under the field otherwise.
pub fn open(
    spec: Spec,
    save: impl Fn(String, &mut App, Done) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    open_form(
        spec,
        None,
        Rc::new(move |name, _, cx, done| save(name, cx, done)),
        window,
        cx,
    );
}

/// [`open`] with a location select under the name, on `parent_id` of scope `project_id`;
/// `save` also gets the picked collection (`None`: the top level).
pub fn open_placed(
    spec: Spec,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    save: impl Fn(String, Option<String>, &mut App, Done) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let picker = location::picker(project_id, parent_id, window, cx);
    open_form(spec, Some(picker), Rc::new(save), window, cx);
}

type Save = Rc<dyn Fn(String, Option<String>, &mut App, Done)>;

fn open_form(spec: Spec, location: Option<Picker>, save: Save, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| {
        let state = InputState::new(window, cx).default_value(spec.initial.clone());
        match spec.placeholder.clone() {
            Some(p) => state.placeholder(p),
            None => state,
        }
    });
    let form = cx.new(|cx| {
        cx.subscribe(&input, |this: &mut NameForm, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event
                && this.error.take().is_some()
            {
                cx.notify();
            }
        })
        .detach();
        NameForm {
            input: input.clone(),
            location: location.clone(),
            error: None,
            busy: false,
            noun: spec.noun,
        }
    });
    let submit: form_dialog::Submit = {
        let form = form.clone();
        Rc::new(move |closer: &Closer, cx: &mut App| {
            let Some((name, parent)) = form.update(cx, |f, cx| {
                if f.busy {
                    return None;
                }
                let name = f.checked(cx)?;
                f.busy = true;
                Some((
                    name,
                    f.location.as_ref().and_then(|l| location::picked(l, cx)),
                ))
            }) else {
                return;
            };
            let (form, closer) = (form.clone(), closer.clone());
            save(
                name,
                parent,
                cx,
                Box::new(move |result, cx| match result {
                    Ok(()) => closer.close(cx),
                    Err(e) => form.update(cx, |f, cx| f.failed(&e, cx)),
                }),
            );
        })
    };
    let focus = input.focus_handle(cx);
    let closer = form_dialog::open(
        form_dialog::Spec {
            title: spec.title,
            submit_label: spec.submit,
            danger: false,
        },
        form,
        focus,
        submit.clone(),
        window,
        cx,
    );
    submit_on_enter(&input, closer, submit, cx);
}

pub fn submit_on_enter(
    input: &Entity<InputState>,
    closer: Closer,
    submit: form_dialog::Submit,
    cx: &mut App,
) {
    cx.subscribe(input, move |_, event: &InputEvent, cx| {
        if let InputEvent::PressEnter { .. } = event {
            submit(&closer, cx);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext};

    use super::*;
    use crate::ui::dialog_buttons::testing::*;

    fn asked(cx: &mut TestAppContext) -> (AnyWindowHandle, Rc<Cell<usize>>) {
        let window = window(cx);
        let saved = Rc::new(Cell::new(0));
        let count = saved.clone();
        act(window, cx, |w, cx| {
            let spec = Spec {
                title: "Rename".into(),
                submit: "Save".into(),
                initial: "demo".into(),
                placeholder: None,
                noun: "project",
            };
            let save = move |_: String, _: &mut App, done: Done| {
                count.set(count.get() + 1);
                drop(done);
            };
            super::open(spec, save, w, cx)
        });
        (window, saved)
    }

    #[gpui_kit::test]
    fn enter_on_the_cancel_of_a_form_saves_nothing(cx: &mut TestAppContext) {
        let (window, saved) = asked(cx);
        tab_to("dialog-cancel", window, cx);
        act(window, cx, |w, cx| w.press("enter", cx));
        assert_eq!(saved.get(), 0);
        assert!(!is_open(window, cx));
    }

    #[gpui_kit::test]
    fn enter_on_the_close_button_of_a_form_saves_nothing(cx: &mut TestAppContext) {
        let (window, saved) = asked(cx);
        tab_to("close", window, cx);
        act(window, cx, |w, cx| w.press("enter", cx));
        assert_eq!(saved.get(), 0);
        assert!(!is_open(window, cx));
    }

    #[gpui_kit::test]
    fn enter_in_the_field_or_on_save_saves_once(cx: &mut TestAppContext) {
        let (window, saved) = asked(cx);
        act(window, cx, |w, cx| w.press("enter", cx));
        assert_eq!(saved.get(), 1);

        for key in ["enter", "space"] {
            let (window, saved) = asked(cx);
            tab_to("dialog-submit", window, cx);
            act(window, cx, |w, cx| w.press(key, cx));
            assert_eq!(saved.get(), 1, "{key}");
        }
    }
}
