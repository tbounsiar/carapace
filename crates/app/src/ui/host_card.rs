use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    RenderOnce, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled, Window,
    div, prelude::FluentBuilder as _,
};
use smallvec::SmallVec;

use super::{DotStatus, StatusDot};

type MenuBuilder = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// A host on a dashboard: name, address, connection state, a details line, an actions menu and
/// the buttons passed as children in its footer.
#[derive(IntoElement)]
pub struct HostCard {
    id: ElementId,
    name: SharedString,
    address: SharedString,
    status: DotStatus,
    status_word: SharedString,
    details: Option<SharedString>,
    problem: Option<SharedString>,
    menu: Option<(SharedString, MenuBuilder)>,
    actions: SmallVec<[AnyElement; 2]>,
    style: StyleRefinement,
}

impl HostCard {
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        address: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            address: address.into(),
            status: DotStatus::Idle,
            status_word: SharedString::default(),
            details: None,
            problem: None,
            menu: None,
            actions: SmallVec::new(),
            style: StyleRefinement::default(),
        }
    }

    pub fn status(mut self, status: DotStatus, word: impl Into<SharedString>) -> Self {
        self.status = status;
        self.status_word = word.into();
        self
    }

    pub fn details(mut self, details: impl Into<SharedString>) -> Self {
        self.details = Some(details.into());
        self
    }

    /// What keeps the host from connecting, after the details.
    pub fn problem(mut self, problem: Option<SharedString>) -> Self {
        self.problem = problem;
        self
    }

    /// The "…" menu; `label` names the button for assistive technology.
    pub fn menu(
        mut self,
        label: impl Into<SharedString>,
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        self.menu = Some((label.into(), Rc::new(build)));
        self
    }
}

impl ParentElement for HostCard {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.actions.extend(elements);
    }
}

impl Styled for HostCard {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for HostCard {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let menu_id = ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "menu".into());
        v_flex()
            .gap_3()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .refine_style(&self.style)
            .child(
                h_flex()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().font_semibold().truncate().child(self.name))
                            .child({
                                // The full address when the card cuts it.
                                let full = self.address.clone();
                                div()
                                    .id("host-card-address")
                                    .text_sm()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(full.clone()).build(window, cx)
                                    })
                                    .child(self.address)
                            }),
                    )
                    .when_some(self.menu, |row, (label, build)| {
                        row.child(
                            Button::new(menu_id)
                                .ghost()
                                .xsmall()
                                .icon(IconName::Ellipsis)
                                .tooltip(label.clone())
                                .accessibility_label(label)
                                .dropdown_menu(move |menu, window, cx| build(menu, window, cx)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(StatusDot::new(self.status))
                    .child({
                        let full = self.status_word.clone();
                        div()
                            .id("host-card-status")
                            .min_w_0()
                            .truncate()
                            .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                            .child(self.status_word)
                    })
                    .when_some(self.details, |row, details| {
                        row.child("·").child(div().truncate().child(details))
                    })
                    .when_some(self.problem, |row, problem| {
                        row.child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .text_color(theme.danger)
                                .child(Icon::new(IconName::CircleX).small())
                                .child(problem),
                        )
                    }),
            )
            .when(!self.actions.is_empty(), |card| {
                card.child(h_flex().gap_2().children(self.actions))
            })
    }
}
