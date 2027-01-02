//! A dialog around a form view: title, the form, Cancel and a submit button. Submitting runs
//! the caller's closure (button, Enter), which closes the dialog through [`Closer`] once the
//! save succeeded.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogId;
use gpui_kit::{
    AnyWindowHandle, App, Entity, FocusHandle, ParentElement as _, Render, SharedString, Window,
};

use crate::i18n::t;
use crate::ui::{DialogButtons, OnEnter as _};

#[derive(Clone)]
pub struct Closer {
    window: AnyWindowHandle,
    id: Rc<Cell<Option<DialogId>>>,
}

impl Closer {
    /// A closer of no dialog, for forms driven directly in tests.
    #[cfg(test)]
    pub fn for_tests(window: AnyWindowHandle) -> Self {
        Self {
            window,
            id: Rc::new(Cell::new(None)),
        }
    }

    pub fn window(&self) -> AnyWindowHandle {
        self.window
    }

    pub fn close(&self, cx: &mut App) {
        if let Some(id) = self.id.get() {
            let _ = self
                .window
                .update(cx, |_, window, cx| window.close_dialog_by_id(id, cx));
        }
    }
}

pub type Submit = Rc<dyn Fn(&Closer, &mut App)>;

pub struct Spec {
    pub title: SharedString,
    pub submit_label: SharedString,
    pub danger: bool,
}

pub fn open<V: Render>(
    spec: Spec,
    view: Entity<V>,
    focus: FocusHandle,
    submit: Submit,
    window: &mut Window,
    cx: &mut App,
) -> Closer {
    let closer = Closer {
        window: window.window_handle(),
        id: Rc::new(Cell::new(None)),
    };
    let first = Cell::new(true);
    let result = closer.clone();
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            focus.focus(window, cx);
        }
        let on_enter = {
            let (closer, submit) = (closer.clone(), submit.clone());
            move |_: &mut Window, cx: &mut App| {
                submit(&closer, cx);
                false
            }
        };
        let on_click = {
            let (closer, submit) = (closer.clone(), submit.clone());
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| submit(&closer, cx)
        };
        let mut save = Button::new("dialog-submit")
            .label(spec.submit_label.clone())
            .on_click(on_click);
        save = if spec.danger {
            save.danger()
        } else {
            save.primary()
        };
        dialog
            .title(spec.title.clone())
            .on_enter(on_enter)
            .child(view.clone())
            .footer(
                DialogButtons::new()
                    .child(
                        Button::new("dialog-cancel")
                            .label(t("common.cancel", "Cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(save),
            )
    });
    result.id.set(Some(id));
    result
}
