use gpui::{Action, Context, Focusable as _, FontWeight, MouseButton, Pixels, Window};
use i18n::{mark, translate};
use ui::{ButtonLike, Tooltip, prelude::*};

use crate::markdown_formatting::{BlockTemplate, Command, LinePrefix};
use crate::markdown_preview_view::MarkdownPreviewView;
use crate::{InsertLink, ToggleBold, ToggleInlineCode, ToggleItalic, ToggleStrikethrough};

pub(crate) const TOOLBAR_HEIGHT: Pixels = px(32.);

#[derive(Clone, Copy)]
pub(crate) enum ToolbarCommand {
    Bold,
    Italic,
    Strikethrough,
    InlineCode,
    Link,
    Prefix(LinePrefix),
    Insert(BlockTemplate),
    Image,
}

impl ToolbarCommand {
    pub(crate) fn run(
        self,
        view: &mut MarkdownPreviewView,
        window: &mut Window,
        cx: &mut Context<MarkdownPreviewView>,
    ) {
        let command = match self {
            Self::Bold => Command::Wrap("**"),
            Self::Italic => Command::Wrap("_"),
            Self::Strikethrough => Command::Wrap("~~"),
            Self::InlineCode => Command::Wrap("`"),
            Self::Link => Command::Link,
            Self::Prefix(prefix) => Command::Prefix(prefix),
            Self::Insert(template) => return view.insert_block(template, window, cx),
            Self::Image => return view.pick_image(None, window, cx),
        };
        view.format_selection(command, window, cx);
    }

    /// The action whose key binding the button's tooltip shows.
    fn action(self) -> Option<Box<dyn Action>> {
        match self {
            Self::Bold => Some(Box::new(ToggleBold)),
            Self::Italic => Some(Box::new(ToggleItalic)),
            Self::Strikethrough => Some(Box::new(ToggleStrikethrough)),
            Self::InlineCode => Some(Box::new(ToggleInlineCode)),
            Self::Link => Some(Box::new(InsertLink)),
            Self::Prefix(_) | Self::Insert(_) | Self::Image => None,
        }
    }
}

/// What a button shows: an icon, or a letter drawn the way the format looks.
enum Face {
    Icon(IconName),
    Letter(&'static str, FontWeight),
    Italic(&'static str),
    Struck(&'static str),
}

struct ToolbarButton {
    id: &'static str,
    face: Face,
    tooltip: &'static str,
    command: ToolbarCommand,
}

fn button(
    id: &'static str,
    face: Face,
    tooltip: &'static str,
    command: ToolbarCommand,
) -> ToolbarButton {
    ToolbarButton {
        id,
        face,
        tooltip,
        command,
    }
}

fn button_groups() -> [Vec<ToolbarButton>; 3] {
    use Face::{Icon, Italic, Letter, Struck};
    use ToolbarCommand::{Insert, Prefix};
    let bold = FontWeight::BOLD;
    let normal = FontWeight::NORMAL;
    [
        vec![
            button(
                "bold",
                Letter("B", bold),
                mark("Bold"),
                ToolbarCommand::Bold,
            ),
            button(
                "italic",
                Italic("I"),
                mark("Italic"),
                ToolbarCommand::Italic,
            ),
            button(
                "strikethrough",
                Struck("S"),
                mark("Strikethrough"),
                ToolbarCommand::Strikethrough,
            ),
            button(
                "code",
                Icon(IconName::Code),
                mark("Inline Code"),
                ToolbarCommand::InlineCode,
            ),
            button(
                "link",
                Icon(IconName::Link),
                mark("Link"),
                ToolbarCommand::Link,
            ),
        ],
        vec![
            button(
                "body",
                Letter("¶", normal),
                mark("Body Text"),
                Prefix(LinePrefix::Body),
            ),
            button(
                "heading-1",
                Letter("H1", bold),
                mark("Heading 1"),
                Prefix(LinePrefix::Heading(1)),
            ),
            button(
                "heading-2",
                Letter("H2", bold),
                mark("Heading 2"),
                Prefix(LinePrefix::Heading(2)),
            ),
            button(
                "heading-3",
                Letter("H3", bold),
                mark("Heading 3"),
                Prefix(LinePrefix::Heading(3)),
            ),
            button(
                "bullet-list",
                Icon(IconName::ListTree),
                mark("Bulleted List"),
                Prefix(LinePrefix::Bullet),
            ),
            button(
                "numbered-list",
                Letter("1.", normal),
                mark("Numbered List"),
                Prefix(LinePrefix::Numbered),
            ),
            button(
                "task-list",
                Icon(IconName::ListTodo),
                mark("Task List"),
                Prefix(LinePrefix::Task),
            ),
            button(
                "quote",
                Icon(IconName::Quote),
                mark("Quote"),
                Prefix(LinePrefix::Quote),
            ),
        ],
        vec![
            button(
                "code-block",
                Letter("{ }", normal),
                mark("Insert Code Block"),
                Insert(BlockTemplate::Code),
            ),
            button(
                "table",
                Icon(IconName::Table),
                mark("Insert Table"),
                Insert(BlockTemplate::Table),
            ),
            button(
                "divider",
                Icon(IconName::Dash),
                mark("Insert Divider"),
                Insert(BlockTemplate::Divider),
            ),
            button(
                "image",
                Icon(IconName::Image),
                mark("Insert Image"),
                ToolbarCommand::Image,
            ),
        ],
    ]
}

impl MarkdownPreviewView {
    pub(crate) fn render_toolbar(
        &self,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let block_focus = self
            .block_edit
            .as_ref()
            .map(|edit| edit.editor.focus_handle(cx));
        let in_table = self
            .block_edit
            .as_ref()
            .is_some_and(|edit| edit.grid.is_some());
        let tooltip_focus = block_focus
            .clone()
            .unwrap_or_else(|| self.focus_handle.clone());

        h_flex()
            .id("markdown-preview-toolbar")
            .flex_none()
            .h(TOOLBAR_HEIGHT)
            .w_full()
            .overflow_x_scroll()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            // A click here must not take the focus, and the selection with it, off the block.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .child(self.render_source_switch(cx))
            .children(
                editable
                    .then(button_groups)
                    .into_iter()
                    .flatten()
                    .map(|group| {
                        h_flex()
                            .flex_none()
                            .gap_0p5()
                            .children(group.into_iter().map(|button| {
                                let ToolbarButton {
                                    id,
                                    face,
                                    tooltip,
                                    command,
                                } = button;
                                let disabled = match command {
                                    ToolbarCommand::Insert(_) | ToolbarCommand::Image => false,
                                    ToolbarCommand::Prefix(_) if in_table => true,
                                    _ => block_focus.is_none(),
                                };
                                let color = if disabled {
                                    Color::Disabled
                                } else {
                                    Color::Muted
                                };
                                let letter = |text: &'static str| {
                                    Label::new(text).size(LabelSize::Small).color(color)
                                };
                                let face = match face {
                                    Face::Icon(icon) => Icon::new(icon)
                                        .size(IconSize::Small)
                                        .color(color)
                                        .into_any_element(),
                                    Face::Letter(text, weight) => {
                                        letter(text).weight(weight).into_any_element()
                                    }
                                    Face::Italic(text) => letter(text).italic().into_any_element(),
                                    Face::Struck(text) => {
                                        letter(text).strikethrough().into_any_element()
                                    }
                                };
                                let tooltip_focus = tooltip_focus.clone();
                                div()
                                    .debug_selector(move || {
                                        format!("markdown-preview-toolbar-{id}")
                                    })
                                    .child(
                                        ButtonLike::new(id)
                                            .size(ButtonSize::Compact)
                                            .disabled(disabled)
                                            .child(
                                                h_flex()
                                                    .min_w(rems_from_px(18.))
                                                    .justify_center()
                                                    .child(face),
                                            )
                                            .tooltip(move |_, cx| match command.action() {
                                                Some(action) => Tooltip::for_action_in(
                                                    translate(tooltip),
                                                    action.as_ref(),
                                                    &tooltip_focus,
                                                    cx,
                                                ),
                                                None => Tooltip::simple(translate(tooltip), cx),
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                command.run(this, window, cx)
                                            })),
                                    )
                            }))
                    }),
            )
    }
}
