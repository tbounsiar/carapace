//! "Move to…": picks a destination for a host, a request or a collection in a dialog, for menus
//! that cannot hold a submenu (the sidebar's context menu, the request menu).

use gpui_kit::component::IndexPath;
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::select::{SearchableVec, Select, SelectItem, SelectState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Window,
};

use super::form_dialog::{self, Closer};
use super::{Destination, destinations, move_node_asking};
use crate::i18n::t;
use crate::model::AppModel;

#[derive(Clone)]
pub struct Place {
    index: usize,
    label: SharedString,
}

impl SelectItem for Place {
    type Value = usize;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &usize {
        &self.index
    }
}

pub struct MoveForm {
    picker: Entity<SelectState<SearchableVec<Place>>>,
}

impl Render for MoveForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_form().child(
            field()
                .label(t("projectTree.moveDialog.destination", "Destination"))
                .child(Select::new(&self.picker)),
        )
    }
}

pub fn open(node_id: String, window: &mut Window, cx: &mut App) {
    let model = AppModel::global(cx).read(cx);
    let Some(name) = model.node(&node_id).map(|n| n.name().to_owned()) else {
        return;
    };
    let places: Vec<Destination> = destinations(model, &node_id);
    if places.is_empty() {
        return;
    }
    let items: Vec<Place> = places
        .iter()
        .enumerate()
        .map(|(index, d)| Place {
            index,
            label: d.label.clone().into(),
        })
        .collect();
    let picker = cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(items),
            Some(IndexPath::new(0)),
            window,
            cx,
        )
        .searchable(true)
    });
    let focus = picker.focus_handle(cx);
    let form = cx.new(|_| MoveForm {
        picker: picker.clone(),
    });
    let submit: form_dialog::Submit = std::rc::Rc::new(move |closer: &Closer, cx: &mut App| {
        let Some(place) = picker
            .read(cx)
            .selected_value()
            .and_then(|i| places.get(*i))
            .cloned()
        else {
            return;
        };
        // Submit runs inside the dialog's window update: the window is free again once it ends.
        let (id, closer) = (node_id.clone(), closer.clone());
        cx.defer(move |cx| {
            closer.close(cx);
            let _ = closer
                .window()
                .update(cx, |_, window, cx| move_node_asking(id, place, window, cx));
        });
    });
    form_dialog::open(
        form_dialog::Spec {
            title: crate::i18n::tf(
                "projectTree.move.title",
                "Move “{name}”",
                &[("name", &name)],
            ),
            submit_label: t("projectTree.moveDialog.move", "Move"),
            danger: false,
        },
        form,
        focus,
        submit,
        window,
        cx,
    );
}
