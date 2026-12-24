use gpui::{AnyElement, App, Entity, FontWeight, Window};
use ui::{Label, h_flex, prelude::*, v_flex};

use crate::outputs::plain::TerminalOutput;

/// Userspace error from the kernel
#[derive(Clone)]
pub struct ErrorView {
    pub ename: String,
    pub evalue: String,
    pub traceback: Entity<TerminalOutput>,
}

impl ErrorView {
    /// The name, the value and the whole traceback, as they are copied.
    pub(crate) fn whole_text(&self, cx: &App) -> String {
        let traceback = self.traceback.read(cx).whole_text(cx);
        format!("{}: {}\n{}", self.ename, self.evalue, traceback)
    }

    pub fn render(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let theme = cx.theme();

        let padding = window.line_height() / 2.;

        Some(
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .font_buffer(cx)
                        .child(
                            Label::new(format!("{}: ", self.ename.clone()))
                                .color(Color::Error)
                                .weight(FontWeight::BOLD),
                        )
                        .child(Label::new(self.evalue.clone()).weight(FontWeight::BOLD)),
                )
                .child(
                    div()
                        .w_full()
                        .px(padding)
                        .py(padding)
                        .border_l_1()
                        .border_color(theme.status().error_border)
                        .child(self.traceback.clone()),
                )
                .into_any_element(),
        )
    }
}
