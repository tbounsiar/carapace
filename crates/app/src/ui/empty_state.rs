use gpui_kit::component::{ActiveTheme as _, Icon, IconNamed, StyledExt as _};
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement, RenderOnce, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use smallvec::SmallVec;

/// A centred message for a screen or panel with nothing to show yet: an icon, a title, a
/// description and the actions that fill it (passed as children).
#[derive(IntoElement)]
pub struct EmptyState {
    icon: Option<Icon>,
    title: SharedString,
    description: Option<SharedString>,
    actions: SmallVec<[AnyElement; 2]>,
    announced: bool,
    style: StyleRefinement,
}

impl EmptyState {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            icon: None,
            title: title.into(),
            description: None,
            actions: SmallVec::new(),
            announced: false,
            style: StyleRefinement::default(),
        }
    }

    pub fn icon(mut self, icon: impl IconNamed) -> Self {
        self.icon = Some(Icon::new(icon));
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Screen readers announce the text when it changes, as for a progress.
    pub fn announced(mut self) -> Self {
        self.announced = true;
        self
    }
}

impl ParentElement for EmptyState {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.actions.extend(elements);
    }
}

impl Styled for EmptyState {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let spoken = match &self.description {
            Some(text) => SharedString::from(format!("{} {text}", self.title)),
            None => self.title.clone(),
        };
        div()
            .id("empty-state")
            .when(self.announced, |d| {
                d.role(gpui_kit::Role::Status).aria_label(spoken)
            })
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .p_8()
            .text_center()
            .refine_style(&self.style)
            .when_some(self.icon, |d, icon| {
                d.child(icon.size_8().text_color(theme.muted_foreground))
            })
            .child(div().text_lg().font_semibold().child(self.title))
            .when_some(self.description, |d, text| {
                d.child(
                    div()
                        .max_w_96()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(text),
                )
            })
            .when(!self.actions.is_empty(), |d| {
                d.child(div().flex().gap_2().mt_2().children(self.actions))
            })
    }
}
