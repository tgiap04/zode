//! The button that uses a reset, as a row, the detail card and the account
//! cards draw it.

use gpui::{ClickEvent, MouseButton};
use ui::{Tooltip, prelude::*};

use crate::usage_store::resetting::ResetButton;

/// `button`, found in a test as `selector`.
pub fn reset_control(
    selector: String,
    button: &ResetButton,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let id = SharedString::from(selector.clone());
    div()
        .debug_selector(move || selector)
        .flex_none()
        // A press here is not a press of the row it stands on, disabled or not.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            Button::new(id, button.label.clone())
                .style(ButtonStyle::Outlined)
                .size(ButtonSize::Compact)
                .label_size(LabelSize::XSmall)
                .disabled(button.busy)
                .when_some(button.tooltip.clone(), |control, tooltip| {
                    control.tooltip(Tooltip::text(tooltip))
                })
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    on_click(event, window, cx);
                }),
        )
}
