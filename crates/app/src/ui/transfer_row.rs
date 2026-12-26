use gpui_kit::assets::IconName;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _};
use gpui_kit::{
    AnyElement, App, ElementId, IntoElement, ParentElement as _, RenderOnce, SharedString,
    StyleRefinement, Styled, Window, div, prelude::FluentBuilder as _,
};

/// How a transfer row reads: its colour and whether its progress is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferTone {
    Active,
    Waiting,
    Done,
    Failed,
    Cancelled,
}

/// One job of the transfer queue: direction, name and destination, a progress bar, the state
/// in words and its actions (passed as children, e.g. a cancel button).
#[derive(IntoElement)]
pub struct TransferRow {
    id: ElementId,
    icon: IconName,
    name: SharedString,
    target: SharedString,
    /// Percent; `None` is an indeterminate bar.
    progress: Option<f32>,
    state: SharedString,
    tone: TransferTone,
    actions: Vec<AnyElement>,
    style: StyleRefinement,
}

impl TransferRow {
    pub fn new(id: impl Into<ElementId>, icon: IconName, name: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            icon,
            name: name.into(),
            target: SharedString::default(),
            progress: None,
            state: SharedString::default(),
            tone: TransferTone::Active,
            actions: Vec::new(),
            style: StyleRefinement::default(),
        }
    }

    pub fn target(mut self, target: impl Into<SharedString>) -> Self {
        self.target = target.into();
        self
    }

    pub fn progress(mut self, percent: Option<f32>) -> Self {
        self.progress = percent;
        self
    }

    pub fn state(mut self, state: impl Into<SharedString>, tone: TransferTone) -> Self {
        self.state = state.into();
        self.tone = tone;
        self
    }
}

impl gpui_kit::ParentElement for TransferRow {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.actions.extend(elements);
    }
}

impl Styled for TransferRow {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for TransferRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let color = match self.tone {
            TransferTone::Done => Some(theme.success),
            TransferTone::Failed => Some(theme.danger),
            TransferTone::Cancelled => Some(theme.muted_foreground),
            TransferTone::Active | TransferTone::Waiting => None,
        };
        let state_color = match self.tone {
            TransferTone::Failed => theme.danger,
            TransferTone::Waiting => crate::theme::status_text(theme.warning, cx),
            _ => theme.muted_foreground,
        };
        let bar = Progress::new(self.id)
            .small()
            .accessibility_label(self.name.clone())
            .map(|bar| match self.progress {
                Some(value) => bar.value(value),
                None => bar.loading(true),
            })
            .when_some(color, |bar, color| bar.color(color));
        div()
            .flex()
            .items_center()
            .gap_3()
            .w_full()
            .px_2()
            .py_1()
            .text_sm()
            .refine_style(&self.style)
            .child(
                Icon::new(self.icon)
                    .small()
                    .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_48()
                    .flex_none()
                    .min_w_0()
                    .child(div().truncate().child(self.name))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.target),
                    ),
            )
            .child(div().flex_1().min_w_16().child(bar))
            .child(
                div()
                    .w_56()
                    .flex_none()
                    .truncate()
                    .text_xs()
                    .text_color(state_color)
                    .child(self.state),
            )
            .child(div().flex().flex_none().w_6().children(self.actions))
    }
}
