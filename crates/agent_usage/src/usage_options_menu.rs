//! The menu beside the usage popover's header: how much a row says, and which
//! side of a quota its percentages state. Ported from Orca's
//! `UsageOptionsMenu.tsx` (MIT). It stays open, so that a change shows.

use gpui::{DismissEvent, EventEmitter, FocusHandle, Focusable, Subscription};
use i18n::{mark, translate};
use settings::{AgentUsageDisplay, AgentUsagePercent};
use ui::{design_metrics::overlay, prelude::*};
use workspace::{StatusBarSettings, item::Settings as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    View(AgentUsageDisplay),
    Show(AgentUsagePercent),
}

/// Each section, its choices and their words.
const SECTIONS: [(&str, [(&str, &str, Choice); 2]); 2] = [
    (
        mark("View"),
        [
            (
                "usage-option-detailed",
                mark("Detailed"),
                Choice::View(AgentUsageDisplay::Detailed),
            ),
            (
                "usage-option-compact",
                mark("Compact"),
                Choice::View(AgentUsageDisplay::Compact),
            ),
        ],
    ),
    (
        mark("Show"),
        [
            (
                "usage-option-left",
                mark("Left"),
                Choice::Show(AgentUsagePercent::Remaining),
            ),
            (
                "usage-option-used",
                mark("Used"),
                Choice::Show(AgentUsagePercent::Used),
            ),
        ],
    ),
];

fn choices() -> impl Iterator<Item = Choice> {
    SECTIONS
        .iter()
        .flat_map(|(_, choices)| choices.iter().map(|(_, _, choice)| *choice))
}

fn is_current(choice: Choice, settings: &StatusBarSettings) -> bool {
    match choice {
        Choice::View(display) => settings.agent_usage_display == display,
        Choice::Show(percent) => settings.agent_usage_percent == percent,
    }
}

/// Writes the choice to the user's settings file, as the status bar reads it.
pub(crate) fn write(choice: Choice, cx: &mut App) {
    settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
        let status_bar = content.status_bar.get_or_insert_default();
        match choice {
            Choice::View(display) => status_bar.agent_usage_display = Some(display),
            Choice::Show(percent) => status_bar.agent_usage_percent = Some(percent),
        }
    });
}

pub(crate) struct UsageOptionsMenu {
    focus_handle: FocusHandle,
    /// The choice the keyboard is on.
    selected: Option<usize>,
    _blur: Subscription,
}

impl UsageOptionsMenu {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let _blur = cx.on_blur(&focus_handle, window, |_, _, cx| cx.emit(DismissEvent));
        Self {
            focus_handle,
            selected: None,
            _blur,
        }
    }

    fn select(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = choices().count() as isize;
        let next = match self.selected {
            Some(selected) => (selected as isize + step).clamp(0, count - 1),
            None if step > 0 => 0,
            None => count - 1,
        };
        self.selected = Some(next as usize);
        cx.notify();
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(choice) = self.selected.and_then(|index| choices().nth(index)) {
            write(choice, cx);
        }
    }

    fn choice(
        &self,
        index: usize,
        (id, label, choice): (&'static str, &'static str, Choice),
        cx: &App,
    ) -> Div {
        let current = is_current(choice, StatusBarSettings::get_global(cx));
        let selected = self.selected == Some(index);
        div()
            .debug_selector(move || id.to_string())
            .flex_1()
            .rounded(px(overlay::MENU_ITEM_RADIUS))
            .border_1()
            .border_color(if selected {
                cx.theme().colors().border_focused
            } else {
                gpui::transparent_black()
            })
            .child(
                Button::new(id, translate(label))
                    .label_size(LabelSize::Small)
                    .style(if current {
                        ButtonStyle::Filled
                    } else {
                        ButtonStyle::Subtle
                    })
                    .full_width()
                    .on_click(move |_, _, cx| write(choice, cx)),
            )
    }
}

impl Focusable for UsageOptionsMenu {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for UsageOptionsMenu {}

impl Render for UsageOptionsMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sections: Vec<Div> = SECTIONS
            .into_iter()
            .enumerate()
            .map(|(section, (title, choices))| {
                let choices = choices
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| self.choice(section * 2 + index, choice, cx));
                v_flex()
                    .gap(px(4.))
                    .child(
                        Label::new(translate(title))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(h_flex().gap(px(2.)).children(choices))
            })
            .collect();
        v_flex()
            .debug_selector(|| "usage-options-menu".to_string())
            .key_context("menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select(-1, cx)))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .elevation_2(cx)
            .w(rems_from_px(overlay::USAGE_OPTIONS_WIDTH))
            .p(px(overlay::MENU_PADDING))
            .gap(px(8.))
            .children(sections)
    }
}
