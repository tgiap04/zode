//! A container's log as rows of columns: the time, the level, the `[context]`
//! and the message.
//!
//! The engine's own follow (`docker logs -f -t`, `kubectl logs -f --timestamps`)
//! is read line by line and kept in a ring of at most [`MAX_LOG_LINES`]. The
//! view owns the task reading it and the task owns the stream, so dropping the
//! view drops the stream and the process behind it dies; the task holds the
//! view only weakly, so nothing keeps the view alive in turn.
//!
//! Each row keeps at most [`crate::log_line::MAX_MESSAGE_BYTES`] of its message,
//! and a batch is parsed on the background executor, so a process printing
//! enormous lines neither fills memory nor stalls the window.
//!
//! The raw log in a real terminal stays one click away, for search, colour and
//! a scrollback longer than the ring.

use std::collections::VecDeque;
use std::rc::Rc;

use futures::StreamExt as _;
use futures::stream::BoxStream;
use gpui::{
    Anchor, App, ClipboardItem, DismissEvent, Entity, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, Pixels, Point, ScrollStrategy, Subscription, Task, UniformListScrollHandle,
    Window, uniform_list,
};
use i18n::t;
use ui::design_metrics::container as metrics;
use ui::{ContextMenu, WithScrollbar, prelude::*};

use crate::log_line::{LogLine, parse_log_line};

/// The most lines the view keeps. The oldest go first; the full log is the
/// engine's, a click away in a terminal.
pub(crate) const MAX_LOG_LINES: usize = 10_000;

/// Lines are taken from the stream in batches of up to this many, so a burst
/// of output is one redraw rather than one per line.
const LINES_PER_BATCH: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogState {
    Following,
    /// The process ended: the container stopped, or the engine went away.
    Ended,
}

/// What the footer's "Follow again" button does. The panel owns the stream, so
/// it is the panel that starts a new one.
pub(crate) type FollowAgain = Rc<dyn Fn(&mut Window, &mut App)>;

pub(crate) struct LogView {
    lines: VecDeque<LogLine>,
    state: LogState,
    follow_again: FollowAgain,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    /// Reads the stream. Dropped with the view, which ends the process.
    _reader: Task<()>,
}

impl LogView {
    pub(crate) fn new(
        lines: BoxStream<'static, String>,
        follow_again: FollowAgain,
        cx: &mut Context<Self>,
    ) -> Self {
        let reader = cx.spawn(async move |this, cx| {
            let mut batches = lines.ready_chunks(LINES_PER_BATCH);
            while let Some(batch) = batches.next().await {
                let parsed = cx
                    .background_spawn(async move {
                        let zone = chrono::Local;
                        batch
                            .iter()
                            .map(|line| parse_log_line(line, &zone))
                            .collect::<Vec<_>>()
                    })
                    .await;
                if this
                    .update(cx, |this, cx| this.push_lines(parsed, cx))
                    .is_err()
                {
                    return;
                }
            }
            if let Err(error) = this.update(cx, |this, cx| {
                this.state = LogState::Ended;
                cx.notify();
            }) {
                log::debug!("log view closed as its stream ended: {error}");
            }
        });
        Self {
            lines: VecDeque::new(),
            state: LogState::Following,
            follow_again,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            context_menu: None,
            _reader: reader,
        }
    }

    #[cfg(test)]
    pub(crate) fn lines(&self) -> &VecDeque<LogLine> {
        &self.lines
    }

    pub(crate) fn state(&self) -> LogState {
        self.state
    }

    fn push_lines(&mut self, parsed: Vec<LogLine>, cx: &mut Context<Self>) {
        let follow = self.is_at_bottom();
        let row_height = self.row_height();
        let evicted = push_bounded(&mut self.lines, parsed, MAX_LOG_LINES);
        if follow {
            self.scroll
                .scroll_to_item(usize::MAX, ScrollStrategy::Bottom);
        } else if let Some(row_height) = row_height {
            // Rows leaving the top pull everything up by their height; shift the
            // offset by the same so the line being read stays where it is.
            let state = self.scroll.0.borrow();
            let mut offset = state.base_handle.offset();
            offset.y = (offset.y + row_height * evicted as f32).min(gpui::px(0.));
            state.base_handle.set_offset(offset);
        }
        cx.notify();
    }

    /// One row's height as the list last laid it out. `None` until drawn.
    fn row_height(&self) -> Option<Pixels> {
        let contents = self.scroll.0.borrow().last_item_size?.contents.height;
        (!self.lines.is_empty()).then(|| contents / self.lines.len() as f32)
    }

    /// Whether the newest line is in view, so new lines should keep it there.
    /// Unmeasured (nothing drawn yet) counts as at the bottom.
    fn is_at_bottom(&self) -> bool {
        let state = self.scroll.0.borrow();
        let max = state.base_handle.max_offset().y;
        let offset = state.base_handle.offset().y;
        let slack = gpui::px(metrics::LOG_FONT_SIZE * metrics::LOG_LINE_HEIGHT);
        max <= gpui::px(0.) || -offset >= max - slack
    }

    fn copy_all(&self, cx: &mut App) {
        let mut text = String::new();
        for line in &self.lines {
            text.push_str(&line.plain_text());
            text.push('\n');
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// `line` is the row that was right-clicked, held by value: a row index
    /// would point at another line once the ring has dropped older ones.
    fn deploy_menu(
        &mut self,
        line: Option<LogLine>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _window, _cx| {
            menu.when_some(line, move |menu, line| {
                menu.entry(t("Copy Line"), None, move |_window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(line.plain_text()));
                })
            })
            .entry(t("Copy All"), None, move |_window, cx| {
                if let Err(error) = view.update(cx, |view, cx| view.copy_all(cx)) {
                    log::debug!("log view gone before it was copied: {error}");
                }
            })
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
                this.context_menu.take();
                window.focus(&this.focus_handle, cx);
                cx.notify();
            });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn render_line(&self, index: usize, line: &LogLine, cx: &mut Context<Self>) -> AnyElement {
        let row_height = rems_from_px(metrics::LOG_FONT_SIZE * metrics::LOG_LINE_HEIGHT);
        let clicked = line.clone();
        h_flex()
            .id(("container-log-line", index))
            .h(row_height)
            .w_full()
            .gap(px(12.))
            .overflow_hidden()
            .whitespace_nowrap()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.deploy_menu(Some(clicked.clone()), event.position, window, cx);
                }),
            )
            .when_some(line.time.clone(), |row, time| {
                row.child(
                    div()
                        .flex_none()
                        .text_color(cx.theme().colors().text_disabled)
                        .child(time),
                )
            })
            .when_some(line.level, |row, level| {
                row.child(
                    div()
                        .flex_none()
                        .text_color(level.color().color(cx))
                        .child(level.label()),
                )
            })
            .when_some(line.context.clone(), |row, context| {
                row.child(
                    div()
                        .flex_none()
                        .text_color(cx.theme().colors().text_accent)
                        .child(format!("[{context}]")),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(ui::brand_text_secondary(cx))
                    .child(line.message.clone()),
            )
            .into_any_element()
    }
}

impl LogView {
    /// A followed log that has stopped looks the same as a quiet one; this says
    /// which it is, and offers to start again.
    fn render_ended_footer(&self) -> AnyElement {
        let follow_again = self.follow_again.clone();
        h_flex()
            .id("container-log-ended")
            .debug_selector(|| "container-log-ended".into())
            .flex_none()
            .pt(px(metrics::LOG_PADDING_Y))
            .gap_2()
            .child(
                Label::new(t("Log ended"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Button::new("container-log-follow-again", t("Follow again"))
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .on_click(move |_, window, cx| follow_again(window, cx)),
            )
            .into_any_element()
    }
}

/// Appends `incoming` to `lines`, dropping the oldest past `cap`. Returns how
/// many were dropped.
pub(crate) fn push_bounded<T>(
    lines: &mut VecDeque<T>,
    incoming: impl IntoIterator<Item = T>,
    cap: usize,
) -> usize {
    let mut evicted = 0;
    for line in incoming {
        if lines.len() == cap {
            lines.pop_front();
            evicted += 1;
        }
        lines.push_back(line);
    }
    evicted
}

impl Focusable for LogView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let body = if self.lines.is_empty() {
            let message = match self.state {
                LogState::Following => t("Waiting for output\u{2026}"),
                LogState::Ended => t("Nothing was logged."),
            };
            div()
                .size_full()
                .child(
                    Label::new(message)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element()
        } else {
            let view = cx.entity();
            uniform_list(
                "container-log-lines",
                self.lines.len(),
                move |range, _window, cx| {
                    view.update(cx, |this, cx| {
                        range
                            .filter_map(|index| {
                                let line = this.lines.get(index)?.clone();
                                Some(this.render_line(index, &line, cx))
                            })
                            .collect()
                    })
                },
            )
            .size_full()
            .track_scroll(&self.scroll)
            .into_any_element()
        };

        v_flex()
            .id("container-log-view")
            .debug_selector(|| "container-log-view".into())
            .key_context("ContainerLogView")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .bg(colors.background)
            .px(px(metrics::LOG_PADDING_X))
            .py(px(metrics::LOG_PADDING_Y))
            .font_data(cx)
            .text_size(rems_from_px(metrics::LOG_FONT_SIZE))
            .line_height(relative(metrics::LOG_LINE_HEIGHT))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.deploy_menu(None, event.position, window, cx);
                }),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(body)
                    .vertical_scrollbar_for(&self.scroll, window, cx),
            )
            .when(
                self.state == LogState::Ended && !self.lines.is_empty(),
                |view| view.child(self.render_ended_footer()),
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                gpui::deferred(
                    gpui::anchored()
                        .position(*position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_never_grows_past_its_cap_and_drops_the_oldest() {
        let mut lines = VecDeque::new();
        assert_eq!(push_bounded(&mut lines, 0..5, 3), 2);
        assert_eq!(lines, VecDeque::from([2, 3, 4]));
        assert_eq!(push_bounded(&mut lines, 5..6, 3), 1);
        assert_eq!(lines, VecDeque::from([3, 4, 5]));
        assert_eq!(push_bounded(&mut lines, std::iter::empty(), 3), 0);
        assert_eq!(lines.len(), 3);
    }
}
