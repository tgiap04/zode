//! The sign in the status bar that dictation is going on.

use gpui::{Entity, Subscription};
use i18n::{t, tr};
use ui::{Indicator, Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView};

use crate::{Dictation, Status, Toggle};

/// How much of what was last heard is shown.
const SHOWN_CHARACTERS: usize = 60;

pub struct DictationIndicator {
    dictation: Option<Entity<Dictation>>,
    _observe: Option<Subscription>,
}

impl DictationIndicator {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let dictation = Dictation::try_global(cx);
        let observe = dictation
            .as_ref()
            .map(|dictation| cx.observe(dictation, |_, _, cx| cx.notify()));
        Self {
            dictation,
            _observe: observe,
        }
    }

    /// What the item of `window` reads, `None` while there is nothing to show.
    fn label(&self, window: &Window, cx: &App) -> Option<SharedString> {
        let dictation = self.dictation.as_ref()?.read(cx);
        if !dictation.is_in(window) {
            return None;
        }
        let words = last_words(dictation.heard());
        Some(match dictation.status() {
            Status::Idle => return None,
            Status::Starting => t("Starting dictation…").into(),
            Status::Listening if words.is_empty() => t("Listening…").into(),
            Status::Listening => tr!("Listening: {words}", words).into(),
            Status::Transcribing => t("Transcribing…").into(),
        })
    }
}

fn last_words(heard: &str) -> String {
    let heard = crate::text::sanitize(heard);
    let skipped = heard.chars().count().saturating_sub(SHOWN_CHARACTERS);
    if skipped == 0 {
        return heard;
    }
    format!("…{}", heard.chars().skip(skipped).collect::<String>())
}

impl Render for DictationIndicator {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(label) = self.label(window, cx) else {
            return h_flex();
        };
        let listening = self
            .dictation
            .as_ref()
            .is_some_and(|dictation| dictation.read(cx).status() == Status::Listening);
        let color = if listening {
            Color::Error
        } else {
            Color::Muted
        };
        h_flex()
            .debug_selector(|| "dictation-status".into())
            .gap_1()
            .child(Indicator::dot().color(color))
            .child(
                Button::new("dictation-status", label)
                    .label_size(LabelSize::Small)
                    .color(color)
                    .tooltip(|_, cx| {
                        Tooltip::with_meta(
                            t("Stop Dictation"),
                            Some(&Toggle),
                            t("Escape drops what you said"),
                            cx,
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(dictation) = &this.dictation {
                            dictation.update(cx, |dictation, cx| dictation.finish(cx));
                        }
                    })),
            )
    }
}

impl StatusItemView for DictationIndicator {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_dictation_shows_its_last_words() {
        assert_eq!(last_words("short\nenough"), "short enough");
        let long = "é".repeat(100);
        assert_eq!(
            last_words(&long),
            format!("…{}", "é".repeat(SHOWN_CHARACTERS))
        );
    }
}
