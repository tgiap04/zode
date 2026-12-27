use editor::{Editor, EditorElement, EditorStyle, MultiBufferOffset, ToOffset};
use gpui::{Action, App, Entity, FocusHandle, Hsla, IntoElement, TextStyle};
use i18n::t;
use settings::Settings;
use theme_settings::ThemeSettings;
use ui::{FieldColors, IconButton, IconButtonShape};
use ui::{Tooltip, prelude::*};

pub(super) enum HistoryNavigationDirection {
    Previous,
    Next,
}

pub(super) fn should_navigate_history(
    editor: &Entity<Editor>,
    direction: HistoryNavigationDirection,
    cx: &App,
) -> bool {
    let editor_ref = editor.read(cx);
    let snapshot = editor_ref.buffer().read(cx).snapshot(cx);
    if snapshot.max_point().row == 0 {
        return true;
    }
    let selections = editor_ref.selections.disjoint_anchors();
    if let [selection] = selections {
        let offset = selection.end.to_offset(&snapshot);
        match direction {
            HistoryNavigationDirection::Previous => offset == MultiBufferOffset(0),
            HistoryNavigationDirection::Next => offset == snapshot.len(),
        }
    } else {
        true
    }
}

pub(super) enum ActionButtonState {
    Disabled,
    Toggled,
}

pub(super) fn render_action_button(
    id_prefix: &'static str,
    icon: ui::IconName,
    button_state: Option<ActionButtonState>,
    tooltip: &'static str,
    action: &'static dyn Action,
    focus_handle: FocusHandle,
) -> impl IntoElement {
    IconButton::new(
        SharedString::from(format!("{id_prefix}-{}", action.name())),
        icon,
    )
    .shape(IconButtonShape::Square)
    .on_click({
        let focus_handle = focus_handle.clone();
        move |_, window, cx| {
            if !focus_handle.is_focused(window) {
                window.focus(&focus_handle, cx);
            }
            window.dispatch_action(action.boxed_clone(), cx);
        }
    })
    .tooltip(move |_window, cx| Tooltip::for_action_in(tooltip, action, &focus_handle, cx))
    .when_some(button_state, |this, state| match state {
        ActionButtonState::Toggled => this.toggle_state(true),
        ActionButtonState::Disabled => this.disabled(true),
    })
}

/// A search field drawn like the shared text field: the field fill, its border,
/// and the focus ring while `focused`. `error_border` replaces the border color
/// for an input whose content is rejected.
pub(crate) fn input_base_styles(
    error_border: Option<Hsla>,
    focused: bool,
    cx: &App,
    map: impl FnOnce(Div) -> Div,
) -> Div {
    let field = FieldColors::resolve(focused, cx);
    h_flex()
        .map(map)
        .min_w_32()
        .min_h_8()
        .pl_2()
        .pr_1()
        .border_1()
        .border_color(error_border.unwrap_or(field.border))
        .bg(field.background)
        .shadow(field.ring_shadow())
        .rounded(px(ui::design_metrics::search::FIELD_RADIUS))
}
pub(crate) fn filter_search_results_input(
    error_border: Option<Hsla>,
    focused: bool,
    map: impl FnOnce(Div) -> Div,
    cx: &App,
) -> Div {
    input_base_styles(error_border, focused, cx, map)
        .pl_0()
        .child(
            h_flex()
                .mr_2()
                .px_2()
                .h_full()
                .border_r_1()
                .border_color(cx.theme().colors().border)
                .bg(cx.theme().colors().text_accent.opacity(0.05))
                .child(Label::new(t("Find in Results")).color(Color::Muted)),
        )
}

pub(crate) fn render_text_input(
    editor: &Entity<Editor>,
    color_override: Option<Color>,
    app: &App,
) -> impl IntoElement {
    let (color, use_syntax) = if editor.read(app).read_only(app) {
        (app.theme().colors().text_disabled, false)
    } else {
        match color_override {
            Some(color_override) => (color_override.color(app), false),
            None => (app.theme().colors().text, true),
        }
    };

    let settings = ThemeSettings::get_global(app);
    let text_style = TextStyle {
        color,
        font_family: settings.buffer_font.family.clone(),
        font_features: settings.buffer_font.features.clone(),
        font_fallbacks: settings.buffer_font.fallbacks.clone(),
        font_size: rems(0.875).into(),
        font_weight: settings.buffer_font.weight,
        line_height: relative(1.3),
        ..TextStyle::default()
    };

    let mut editor_style = EditorStyle {
        background: FieldColors::resolve(false, app).background,
        local_player: app.theme().players().local(),
        text: text_style,
        ..EditorStyle::default()
    };
    if use_syntax {
        editor_style.syntax = app.theme().syntax().clone();
    }

    EditorElement::new(editor, editor_style)
}

/// This element makes all search inputs align as if they were in the same column
pub(crate) fn alignment_element() -> Div {
    div().size_5().flex_none().ml_0p5()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn init_theme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            settings::init(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    #[gpui::test]
    fn test_idle_input_has_field_fill_and_plain_border_without_ring(cx: &mut TestAppContext) {
        init_theme(cx);
        cx.update(|cx| {
            let field = FieldColors::resolve(false, cx);
            let mut input = input_base_styles(None, false, cx, |div| div);
            let style = input.style();
            assert_eq!(style.border_color, Some(field.border));
            assert!(style.background.is_some());
            assert!(style.box_shadow.clone().unwrap_or_default().is_empty());
        });
    }

    #[gpui::test]
    fn test_focused_input_takes_focus_border_and_three_pixel_ring(cx: &mut TestAppContext) {
        init_theme(cx);
        cx.update(|cx| {
            let field = FieldColors::resolve(true, cx);
            let mut input = input_base_styles(None, true, cx, |div| div);
            let style = input.style();
            assert_eq!(style.border_color, Some(field.border));
            let shadow = style.box_shadow.clone().unwrap_or_default();
            assert_eq!(shadow.len(), 1);
            assert_eq!(shadow[0].spread_radius, px(3.));
        });
    }

    #[gpui::test]
    fn test_rejected_input_keeps_error_border_even_when_focused(cx: &mut TestAppContext) {
        init_theme(cx);
        cx.update(|cx| {
            let error = Color::Error.color(cx);
            let mut input = input_base_styles(Some(error), true, cx, |div| div);
            assert_eq!(input.style().border_color, Some(error));
        });
    }
}
