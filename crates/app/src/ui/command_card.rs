use carapace_core::config::SavedCommand;
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled, TestSupportExt as _,
    Window, div, prelude::FluentBuilder as _,
};

/// A saved command on a dashboard: name, first line as typed (variables unresolved) and
/// description. A click opens its editor.
#[derive(IntoElement)]
pub struct CommandCard {
    command_id: String,
    name: SharedString,
    line: SharedString,
    description: Option<SharedString>,
    style: StyleRefinement,
}

impl CommandCard {
    pub fn new(command: &SavedCommand) -> Self {
        Self {
            command_id: command.id.clone(),
            name: command.name.clone().into(),
            line: crate::commands::first_line(&command.text),
            description: command.description.clone().map(Into::into),
            style: StyleRefinement::default(),
        }
    }
}

impl Styled for CommandCard {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for CommandCard {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let id = self.command_id.clone();
        div()
            .id(ElementId::Name(
                format!("command-card-{}", self.command_id).into(),
            ))
            .test_support()
            .role(gpui_kit::Role::Button)
            .aria_label(SharedString::from(format!("{}, {}", self.name, self.line)))
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .cursor_pointer()
            .hover(|s| s.bg(theme.secondary_hover))
            .refine_style(&self.style)
            .on_click(move |_, window, cx| crate::commands::edit_command(id.clone(), window, cx))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(IconName::SquareChevronRight)
                                    .small()
                                    .text_color(muted),
                            )
                            .child(div().font_semibold().truncate().child(self.name)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .font_family(crate::terminal::mono_font(cx))
                            .truncate()
                            .child(self.line),
                    )
                    .when_some(self.description, |card, text| {
                        card.child(div().text_xs().text_color(muted).truncate().child(text))
                    }),
            )
    }
}
