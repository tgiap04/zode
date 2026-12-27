//! An SVG output. One that comes from a notebook's file waits for a click: if
//! the checks let through one that brings the app down, then opening the
//! notebook does not, and neither does the next start of the app, which opens
//! the notebook again. For the same reason the click is not remembered.

use anyhow::Result;
use gpui::{Entity, Task};
use i18n::{t, tr, translated};
use ui::prelude::*;
use util::{ResultExt as _, size::format_file_size};

use super::markup::MAX_LENGTH;
use super::painting::{self, Drawn};
use super::queue::{Charge, SvgQueue};
use crate::outputs::image::ImageView;

/// An error of the XML parser can repeat any amount of the text.
const MAX_REASON_LENGTH: usize = 200;

pub struct SvgView {
    state: State,
}

enum State {
    /// The text, which nothing has looked into.
    Stored(String),
    Drawing {
        /// Dropping it takes the SVG out of the queue.
        _drawing: Task<()>,
    },
    Drawn {
        picture: Entity<ImageView>,
        /// For as long as the pixels are kept.
        _charge: Charge,
    },
    NotDrawn(SharedString),
}

impl SvgView {
    /// For an SVG that a notebook's file holds.
    pub(crate) fn stored(text: &str) -> Self {
        let state = if text.len() > MAX_LENGTH {
            not_drawn(t("it is too large"))
        } else {
            State::Stored(text.to_string())
        };
        Self { state }
    }

    /// For an SVG that a kernel sends.
    pub(crate) fn live(text: &str, cx: &mut Context<Self>) -> Self {
        let mut view = Self::stored(text);
        view.draw(cx);
        view
    }

    /// Draws an SVG that is not drawn yet.
    pub(crate) fn draw(&mut self, cx: &mut Context<Self>) {
        let State::Stored(text) = &mut self.state else {
            return;
        };
        let text = std::mem::take(text);
        let queue = SvgQueue::of_app(cx);
        let budget = queue.budget.clone();
        let assets = cx.asset_source().clone();
        let drawing = queue.run(cx.background_executor().clone(), async move {
            painting::draw(text, assets, budget)
        });
        self.state = State::Drawing {
            _drawing: cx.spawn(async move |this, cx| {
                let drawn = drawing.await;
                this.update(cx, |this, cx| this.finish(drawn, cx)).log_err();
            }),
        };
        cx.notify();
    }

    /// `None` for an SVG that is still being drawn after too long.
    fn finish(&mut self, drawn: Option<Result<Drawn>>, cx: &mut Context<Self>) {
        self.state = match drawn {
            Some(Ok(Drawn { picture, charge })) => State::Drawn {
                picture: picture.into_entity(cx),
                _charge: charge,
            },
            Some(Err(error)) => {
                let reason = error.to_string();
                not_drawn(translated(&reason).unwrap_or(&reason))
            }
            None => not_drawn(t("it took too long to draw")),
        };
        cx.notify();
    }

    pub(crate) fn picture(&self) -> Option<&Entity<ImageView>> {
        match &self.state {
            State::Drawn { picture, .. } => Some(picture),
            _ => None,
        }
    }

    /// Whether another form of the output is shown for now, or for good.
    pub(crate) fn gives_way(&self) -> bool {
        matches!(self.state, State::Stored(_) | State::NotDrawn(_))
    }

    /// The line that stands for the picture.
    fn caption(&self) -> SharedString {
        match &self.state {
            State::Stored(text) => {
                let size = format_file_size(text.len() as u64, true);
                tr!("SVG picture, {size}", size).into()
            }
            State::Drawing { .. } => t("Drawing the picture…").into(),
            State::Drawn { .. } => SharedString::default(),
            State::NotDrawn(reason) => reason.clone(),
        }
    }

    /// What is on screen for the picture while it is not drawn, as text.
    #[cfg(test)]
    pub(crate) fn shown(&self) -> String {
        match self.state {
            State::Stored(_) => format!("{} [Draw SVG]", self.caption()),
            _ => self.caption().to_string(),
        }
    }
}

fn not_drawn(reason: &str) -> State {
    let reason: String = reason.chars().take(MAX_REASON_LENGTH).collect();
    State::NotDrawn(tr!("The picture is not shown: {reason}.", reason).into())
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;

impl Render for SvgView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_2()
            .text_color(cx.theme().colors().text_muted)
            .child(self.caption())
            .when(matches!(self.state, State::Stored(_)), |row| {
                row.child(
                    div().debug_selector(|| "draw-svg".into()).child(
                        Button::new("draw-svg", t("Draw SVG"))
                            .style(ButtonStyle::Outlined)
                            .size(ButtonSize::Compact)
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| this.draw(cx))),
                    ),
                )
            })
    }
}
