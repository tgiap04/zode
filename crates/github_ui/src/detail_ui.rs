//! The pieces an issue's tab and a pull request's tab draw the same way: the
//! title, the state pill, cards, comment headers and the composer's frame.

use std::rc::Rc;

use github::{ReactionContent, Reactions};
use gpui::{AnyElement, Entity, FontWeight, Hsla, Pixels, px};
use i18n::t;
use ui::{
    ButtonLike, ContextMenu, FieldColors, PopoverMenu, TintColor, Tooltip, brand_sunken,
    brand_text_secondary, design_metrics::github as metrics, prelude::*,
};

use crate::markdown_composer::MarkdownComposer;
use crate::untrusted_text::reveal_hidden_characters;

/// A dialog `width` wide, or narrower in a window that cannot hold it: the
/// modal layer sizes to its dialog, so a narrow window would otherwise cut
/// both of its sides off.
pub(crate) fn dialog_width(width: Rems, window: &gpui::Window) -> Pixels {
    let room = (window.viewport_size().width - px(DIALOG_MARGIN * 2.)).max(px(0.));
    width.to_pixels(window.rem_size()).min(room)
}

const DIALOG_MARGIN: f32 = 12.;
/// What a state is drawn in. Only the pill, the tab icon and the counters
/// read it; the words always say the state too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Success,
    Merged,
    Danger,
    Muted,
}

impl Tone {
    pub(crate) fn color(self, cx: &App) -> Hsla {
        match self {
            Tone::Success => cx.theme().status().success,
            Tone::Merged => cx.theme().colors().terminal_ansi_magenta,
            Tone::Danger => cx.theme().status().error,
            Tone::Muted => cx.theme().colors().text_muted,
        }
    }
}

/// `◎ Open`: a pill tinted by the state it names.
pub(crate) fn render_state_pill(
    label: impl Into<SharedString>,
    icon: IconName,
    tone: Tone,
    cx: &App,
) -> AnyElement {
    let color = tone.color(cx);
    h_flex()
        .flex_none()
        .h(px(22.))
        .px(px(10.))
        .gap_1()
        .rounded(px(metrics::STATE_PILL_RADIUS))
        .bg(color.opacity(0.12))
        .border_1()
        .border_color(color.opacity(0.3))
        .child(
            Icon::new(icon)
                .size(IconSize::XSmall)
                .color(Color::Custom(color)),
        )
        .child(
            Label::new(label)
                .size(LabelSize::Small)
                .weight(FontWeight::MEDIUM)
                .color(Color::Custom(color))
                .single_line(),
        )
        .into_any_element()
}

/// A borderless tinted pill for a fact beside the state: `✓ 3/3 checks`.
pub(crate) fn render_soft_pill(text: impl Into<SharedString>, tone: Tone, cx: &App) -> AnyElement {
    let color = tone.color(cx);
    div()
        .flex_none()
        .px(px(8.))
        .py(px(1.))
        .rounded(px(metrics::PILL_RADIUS))
        .bg(color.opacity(0.1))
        .child(
            Label::new(text)
                .size(LabelSize::Small)
                .color(Color::Custom(color))
                .single_line(),
        )
        .into_any_element()
}

/// A word in the code font on a raised pill: a branch name.
pub(crate) fn render_branch_pill(name: &str, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    div()
        .flex_none()
        .min_w_0()
        .max_w(px(320.))
        .px(px(8.))
        .py(px(1.))
        .rounded(px(metrics::BRANCH_PILL_RADIUS))
        .bg(colors.element_background)
        .border_1()
        .border_color(colors.border_selected)
        .child(
            Label::new(reveal_hidden_characters(name).into_owned())
                .size(LabelSize::Custom(rems_from_px(11.5)))
                .buffer_font(cx)
                .color(Color::Custom(brand_text_secondary(cx)))
                .single_line()
                .truncate(),
        )
        .into_any_element()
}

/// A card of the pull request's sidebar: a small capitalised title over
/// its content.
pub(crate) fn render_sidebar_card(
    title: &'static str,
    content: impl IntoElement,
    cx: &App,
) -> AnyElement {
    v_flex()
        .w_full()
        .gap_2()
        .px(px(metrics::SIDEBAR_CARD_PADDING_X))
        .py(px(metrics::SIDEBAR_CARD_PADDING_Y))
        .rounded(px(metrics::CARD_RADIUS))
        .border_1()
        .border_color(cx.theme().colors().border)
        .bg(cx.theme().colors().surface_background)
        .child(
            Label::new(title.to_uppercase())
                .size(LabelSize::Custom(rems_from_px(11.)))
                .weight(FontWeight::SEMIBOLD)
                .color(Color::Muted),
        )
        .child(content)
        .into_any_element()
}

/// A run of a title: plain words, or text that was written between backticks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TitlePart {
    pub text: String,
    pub code: bool,
}

/// Splits `title` at its backtick pairs. A backtick with no partner stays
/// in the text as it was typed.
pub(crate) fn title_parts(title: &str) -> Vec<TitlePart> {
    let mut parts = Vec::new();
    let mut rest = title;
    while let Some(open) = rest.find('`') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('`').filter(|close| *close > 0) else {
            break;
        };
        if open > 0 {
            parts.push(TitlePart {
                text: rest[..open].to_string(),
                code: false,
            });
        }
        parts.push(TitlePart {
            text: after_open[..close].to_string(),
            code: true,
        });
        rest = &after_open[close + 1..];
    }
    if !rest.is_empty() {
        parts.push(TitlePart {
            text: rest.to_string(),
            code: false,
        });
    }
    parts
}

/// The tab's heading: 20px semibold, inline code as small chips, the number
/// muted after it. Each word is its own item so a long title wraps.
pub(crate) fn render_title(title: &str, number: u64, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let size = LabelSize::Custom(rems_from_px(metrics::DETAIL_TITLE_SIZE));
    let code_size = LabelSize::Custom(rems_from_px(metrics::DETAIL_TITLE_SIZE * 0.86));
    let safe = reveal_hidden_characters(title).into_owned();
    let mut items: Vec<AnyElement> = Vec::new();
    for part in title_parts(&safe) {
        if part.code {
            items.push(
                div()
                    .px(px(5.))
                    .rounded(px(metrics::BADGE_RADIUS))
                    .bg(colors.element_background)
                    .border_1()
                    .border_color(colors.border)
                    .child(
                        Label::new(part.text)
                            .size(code_size)
                            .buffer_font(cx)
                            .single_line(),
                    )
                    .into_any_element(),
            );
        } else {
            items.extend(part.text.split_whitespace().map(|word| {
                Label::new(word.to_string())
                    .size(size)
                    .weight(FontWeight::SEMIBOLD)
                    .into_any_element()
            }));
        }
    }
    items.push(
        Label::new(format!("#{number}"))
            .size(size)
            .color(Color::Muted)
            .into_any_element(),
    );
    h_flex()
        .w_full()
        .flex_wrap()
        .gap_x(px(6.))
        .items_center()
        .line_height(px(metrics::DETAIL_TITLE_LINE_HEIGHT))
        .children(items)
        .into_any_element()
}

/// The card's fill: a step between the page and the panel, with no theme key
/// of its own.
pub(crate) fn card_background(cx: &App) -> Hsla {
    let colors = cx.theme().colors();
    colors
        .editor_background
        .blend(colors.surface_background.opacity(0.5))
}

/// A bordered, rounded frame that clips what it holds.
pub(crate) fn card_frame(cx: &App) -> Div {
    // Clipping lets a flex parent shrink the card below its text, so a long
    // body inside a scrolling column would be cut to the column's height.
    v_flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .rounded(px(metrics::CARD_RADIUS))
        .border_1()
        .border_color(cx.theme().colors().border)
        .overflow_hidden()
}

/// The issue or pull request's own text, in its card.
pub(crate) fn render_body_card(body: impl IntoElement, cx: &App) -> AnyElement {
    card_frame(cx)
        .debug_selector(|| "github-body-card".into())
        .bg(card_background(cx))
        .px(px(metrics::CARD_BODY_PADDING_X))
        .py(px(metrics::CARD_BODY_PADDING_Y))
        .child(body)
        .into_any_element()
}

/// A small outlined word on the right of a header: `Author`, `bot`.
pub(crate) fn render_badge(text: &'static str, cx: &App) -> AnyElement {
    div()
        .flex_none()
        .px(px(7.))
        .rounded(px(metrics::BADGE_RADIUS))
        .border_1()
        .border_color(cx.theme().colors().border_selected)
        .child(
            Label::new(text)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .single_line(),
        )
        .into_any_element()
}

/// What a comment's header says.
pub(crate) struct CardHeader {
    /// Drawn before the login when the picture sits inside the card.
    pub avatar: Option<AnyElement>,
    pub login: String,
    pub time: String,
    pub badges: Vec<&'static str>,
}

/// A card with a header strip over its body.
pub(crate) fn render_comment_card(
    header: CardHeader,
    body: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let strip = h_flex()
        .w_full()
        .gap_2()
        .px(px(metrics::CARD_HEADER_PADDING_X))
        .py(px(metrics::CARD_HEADER_PADDING_Y))
        .bg(colors.surface_background)
        .border_b_1()
        .border_color(colors.border)
        .children(header.avatar)
        .child(
            Label::new(header.login)
                .size(LabelSize::Small)
                .weight(FontWeight::MEDIUM)
                .single_line()
                .truncate(),
        )
        .child(
            Label::new(format!("· {}", header.time))
                .size(LabelSize::Small)
                .color(Color::Muted)
                .single_line(),
        )
        .child(div().flex_1())
        .children(
            header
                .badges
                .into_iter()
                .map(|badge| render_badge(badge, cx)),
        );
    card_frame(cx)
        .child(strip)
        .child(
            div()
                .w_full()
                .px(px(metrics::CARD_HEADER_PADDING_X))
                .py(px(12.))
                .child(body),
        )
        .into_any_element()
}

/// The reactions under a text, each with its count and lit when the viewer
/// left it, then a menu of all eight. `may_react` is `false` when the tab
/// cannot write; `None` when there is nothing to show.
pub(crate) fn render_reaction_bar(
    subject_id: &str,
    reactions: &Reactions,
    may_react: bool,
    on_toggle: impl Fn(ReactionContent, &mut Window, &mut App) + 'static,
) -> Option<AnyElement> {
    let may_react = may_react && reactions.viewer_can_react;
    if reactions.counts.is_empty() && !may_react {
        return None;
    }
    let on_toggle: Rc<dyn Fn(ReactionContent, &mut Window, &mut App)> = Rc::new(on_toggle);
    let present = reactions.counts.iter().map(|count| {
        let content = count.content;
        let on_toggle = on_toggle.clone();
        let id = format!("github-reaction-{subject_id}-{}", content.graphql_name());
        let selector = id.clone();
        div().debug_selector(move || selector).child(
            Button::new(
                SharedString::from(id),
                format!("{} {}", content.emoji(), count.count),
            )
            .style(ButtonStyle::Outlined)
            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
            .toggle_state(count.viewer_reacted)
            .size(ButtonSize::Compact)
            .label_size(LabelSize::Small)
            .disabled(!may_react)
            .tooltip(Tooltip::text(content.label()))
            .on_click(move |_, window, cx| on_toggle(content, window, cx)),
        )
    });
    let present = present.collect::<Vec<_>>();
    let picker = may_react.then(|| {
        let reactions = reactions.clone();
        let on_toggle = on_toggle.clone();
        PopoverMenu::new(SharedString::from(format!(
            "github-reaction-menu-{subject_id}"
        )))
        .trigger_with_tooltip(
            Button::new(
                SharedString::from(format!("github-react-{subject_id}")),
                t("React"),
            )
            .start_icon(
                Icon::new(IconName::Plus)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .size(ButtonSize::Compact)
            .label_size(LabelSize::Small)
            .color(Color::Muted),
            Tooltip::text(t("Add a reaction")),
        )
        .menu(move |window, cx| {
            let reactions = reactions.clone();
            let on_toggle = on_toggle.clone();
            Some(ContextMenu::build(window, cx, move |menu, _, _| {
                ReactionContent::ALL
                    .into_iter()
                    .fold(menu, |menu, content| {
                        let on_toggle = on_toggle.clone();
                        menu.toggleable_entry(
                            format!("{} {}", content.emoji(), content.label()),
                            reactions.viewer_reacted(content),
                            IconPosition::End,
                            None,
                            move |window, cx| on_toggle(content, window, cx),
                        )
                    })
            }))
        })
    });
    Some(
        h_flex()
            .flex_wrap()
            .gap_1()
            .children(present)
            .children(picker)
            .into_any_element(),
    )
}

/// A comment as the issue tab draws it: the picture beside the card.
pub(crate) fn render_beside(avatar: AnyElement, card: AnyElement) -> AnyElement {
    h_flex()
        .w_full()
        .items_start()
        .gap(px(metrics::COMMENT_GAP))
        .child(avatar)
        .child(div().flex_1().min_w_0().child(card))
        .into_any_element()
}

/// The framed composer: the Write and Preview bar and the text over a footer
/// strip, with the focus ring around it while the text has focus.
pub(crate) fn render_composer_card(
    composer: Entity<MarkdownComposer>,
    footer: AnyElement,
    focused: bool,
    cx: &App,
) -> AnyElement {
    let field = FieldColors::resolve(focused, cx);
    v_flex()
        .w_full()
        .rounded(px(metrics::COMPOSER_RADIUS))
        .border_1()
        .border_color(cx.theme().colors().border_focused)
        .overflow_hidden()
        .bg(brand_sunken(cx))
        .shadow(field.ring_shadow())
        .child(composer)
        .child(footer)
        .into_any_element()
}

/// The strip under the composer: a hint on the left, the buttons on the right.
pub(crate) fn render_composer_footer(
    hint: &'static str,
    secondary: Option<AnyElement>,
    primary: AnyElement,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    h_flex()
        .w_full()
        .gap_2()
        .px(px(10.))
        .py(px(8.))
        .border_t_1()
        .border_color(colors.border)
        .bg(card_background(cx))
        .child(
            // The hint gives way to the buttons in a narrow panel.
            div().flex_1().min_w_0().child(
                Label::new(hint)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .single_line()
                    .truncate(),
            ),
        )
        .child(
            h_flex()
                .debug_selector(|| "github-composer-buttons".into())
                .flex_none()
                .gap_2()
                .children(secondary)
                .child(primary),
        )
        .into_any_element()
}

/// The footer's quiet button: `Close issue`, `Reopen`.
pub(crate) fn footer_secondary_button(
    id: impl Into<ElementId>,
    label: &'static str,
    disabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Button::new(id, label)
        .style(ButtonStyle::Outlined)
        .label_size(LabelSize::Small)
        .height(px(metrics::COMPOSER_FOOTER_BUTTON_HEIGHT).into())
        .disabled(disabled)
        .on_click(on_click)
        .into_any_element()
}

/// The footer's main button, with the shortcut after its name.
pub(crate) fn footer_primary_button(
    id: impl Into<ElementId>,
    label: &'static str,
    disabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonLike::new(id)
        .style(ButtonStyle::Brand)
        .height(px(metrics::COMPOSER_FOOTER_BUTTON_HEIGHT).into())
        .disabled(disabled)
        .on_click(on_click)
        .child(
            h_flex()
                .gap_1()
                .child(
                    Label::new(label)
                        .size(LabelSize::Small)
                        .weight(FontWeight::SEMIBOLD)
                        .color(Color::OnBrand),
                )
                .child(
                    Label::new(if cfg!(target_os = "macos") {
                        "⌘⏎"
                    } else {
                        "Ctrl ⏎"
                    })
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                ),
        )
        .into_any_element()
}

/// An outlined button of the header zone: `↗ GitHub`, `Check out`.
pub(crate) fn header_button(
    id: impl Into<ElementId>,
    label: &'static str,
    height: Pixels,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Button::new(id, label)
        .style(ButtonStyle::Outlined)
        .label_size(LabelSize::Small)
        .height(height.into())
        .on_click(on_click)
        .into_any_element()
}

/// `@login` in the secondary text colour, as a header names an author.
pub(crate) fn render_login(login: &str, cx: &App) -> Label {
    Label::new(format!("@{}", reveal_hidden_characters(login)))
        .size(LabelSize::Small)
        .weight(FontWeight::MEDIUM)
        .color(Color::Custom(brand_text_secondary(cx)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(text: &str, code: bool) -> TitlePart {
        TitlePart {
            text: text.to_string(),
            code,
        }
    }

    #[test]
    fn backtick_pairs_become_code_parts() {
        assert_eq!(
            title_parts("UI freezes at `platform.rs:692` again"),
            vec![
                part("UI freezes at ", false),
                part("platform.rs:692", true),
                part(" again", false),
            ]
        );
    }

    #[test]
    fn a_backtick_with_no_partner_stays_text() {
        assert_eq!(title_parts("a ` b"), vec![part("a ` b", false)]);
        assert_eq!(title_parts("a `` b"), vec![part("a `` b", false)]);
        assert_eq!(title_parts(""), Vec::<TitlePart>::new());
    }

    #[test]
    fn two_pairs_in_a_row_are_two_code_parts() {
        assert_eq!(
            title_parts("`a``b`"),
            vec![part("a", true), part("b", true)]
        );
    }
}
