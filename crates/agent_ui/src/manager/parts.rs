//! What only the pages about agents are made of.

use ui::{SwitchField, prelude::*};
pub(super) use ui_input::manager_parts::{
    Fallible, card, empty, form, glyph, muted, page, redraw_on_edit, remove_button, row, section,
};

/// An agent's own mark in its own colour.
pub(super) fn agent_glyph(agent: &str) -> Icon {
    Icon::new(crate::agent_icon(agent))
        .size(IconSize::Small)
        .color(Color::Custom(crate::agent_color(agent)))
}

/// A switch for one of the `agents` settings, written to the user's file.
pub(super) fn setting_switch(
    id: &'static str,
    title: &'static str,
    about: &'static str,
    on: bool,
    write: fn(&mut settings::AgentsContent, bool),
) -> SwitchField {
    SwitchField::new(
        id,
        Some(title),
        Some(about.into()),
        on,
        move |state, _, cx| {
            let on = state.selected();
            settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
                write(content.agents.get_or_insert_default(), on)
            });
        },
    )
}
