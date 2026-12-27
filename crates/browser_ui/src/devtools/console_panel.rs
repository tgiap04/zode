use std::collections::HashSet;

use editor::Editor;
use gpui::{
    ClipboardItem, Context, Entity, Render, Subscription, WeakEntity, Window, uniform_list,
};
use i18n::{mark, t, tr, translate};
use ui::{ContextMenu, ContextMenuEntry, Tooltip, prelude::*, right_click_menu};

use crate::devtools::devtools_ui::{ROW_HEIGHT, empty_state, search_box, toolbar, toolbar_divider};

use crate::browser_url::is_web_url;
use crate::browser_view::BrowserView;
use crate::devtools::devtools_copy::{console_text, source_url};
use crate::devtools::devtools_protocol::ConsoleLevel;
use crate::devtools::devtools_store::{ConsoleEntry, DevtoolsStore};

/// Earlier prompt lines kept for the up and down keys.
/// The page describes a value in at most a few kilobytes; more is a page
/// answering for itself, and is refused unread.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
const MAX_HISTORY: usize = 50;
/// How much of a message "Filter Messages Like This" puts in the filter.
const FILTER_LIKE_CHARS: usize = 80;

const LEVELS: [(ConsoleLevel, &str); 5] = [
    (ConsoleLevel::Error, mark("Errors")),
    (ConsoleLevel::Warn, mark("Warnings")),
    (ConsoleLevel::Info, mark("Info")),
    (ConsoleLevel::Log, mark("Logs")),
    (ConsoleLevel::Debug, mark("Debug")),
];

pub(crate) struct ConsolePanel {
    store: Entity<DevtoolsStore>,
    tab: WeakEntity<BrowserView>,
    hidden_levels: HashSet<ConsoleLevel>,
    /// Pages whose messages are hidden, by `source_url`.
    hidden_sources: HashSet<SharedString>,
    filter: Entity<Editor>,
    /// The shown entry's position (`DevtoolsStore::console_entry`), which
    /// keeps naming it while older entries are dropped.
    selected: Option<u64>,
    prompt: Entity<Editor>,
    history: Vec<String>,
    /// Where the up and down keys are in `history`; `None` at a fresh line.
    history_index: Option<usize>,
    /// What was being typed before the up key went into `history`.
    draft: String,
    _subscriptions: Vec<Subscription>,
}

impl ConsolePanel {
    pub(crate) fn new(
        store: Entity<DevtoolsStore>,
        tab: WeakEntity<BrowserView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_translated_placeholder_text(mark("Filter"), window, cx);
            editor
        });
        let prompt = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_translated_placeholder_text(mark("Evaluate in the page"), window, cx);
            editor
        });
        let subscriptions = vec![
            cx.observe(&store, |this, store, cx| {
                if this
                    .selected
                    .is_some_and(|position| store.read(cx).console_entry(position).is_none())
                {
                    this.selected = None;
                }
                cx.notify();
            }),
            cx.subscribe(&filter, |_, _, event: &editor::EditorEvent, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    cx.notify();
                }
            }),
        ];
        Self {
            store,
            tab,
            hidden_levels: HashSet::default(),
            hidden_sources: HashSet::default(),
            filter,
            selected: None,
            prompt,
            history: Vec::new(),
            history_index: None,
            draft: String::new(),
            _subscriptions: subscriptions,
        }
    }

    /// The positions of the entries to list, oldest first.
    pub(crate) fn shown(&self, cx: &App) -> Vec<u64> {
        let query = self.filter.read(cx).text(cx).to_lowercase();
        let store = self.store.read(cx);
        let start = store.console_start();
        store
            .console()
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                !self.hidden_levels.contains(&entry.level)
                    && !entry
                        .source
                        .as_ref()
                        .is_some_and(|source| self.hidden_sources.contains(source_url(source)))
                    && (query.is_empty() || entry.text.to_lowercase().contains(&query))
            })
            .map(|(index, _)| start + index as u64)
            .collect()
    }

    pub(crate) fn toggle_level(&mut self, level: ConsoleLevel, cx: &mut Context<Self>) {
        if !self.hidden_levels.remove(&level) {
            self.hidden_levels.insert(level);
        }
        cx.notify();
    }

    fn entry(&self, position: u64, cx: &App) -> Option<ConsoleEntry> {
        self.store.read(cx).console_entry(position).cloned()
    }

    pub(crate) fn copy_message(&self, position: u64, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry(position, cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(console_text(&entry)));
        }
    }

    pub(crate) fn copy_shown(&self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let text = self
            .shown(cx)
            .into_iter()
            .filter_map(|position| store.console_entry(position).map(console_text))
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub(crate) fn filter_like(
        &mut self,
        position: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.entry(position, cx) else {
            return;
        };
        let first_line = entry.text.lines().next().unwrap_or_default();
        let text: String = first_line.chars().take(FILTER_LIKE_CHARS).collect();
        self.filter
            .update(cx, |filter, cx| filter.set_text(text, window, cx));
        cx.notify();
    }

    pub(crate) fn hide_source(&mut self, position: u64, cx: &mut Context<Self>) {
        if let Some(source) = self.entry(position, cx).and_then(|entry| entry.source) {
            self.hidden_sources
                .insert(source_url(&source).to_string().into());
            if self
                .selected
                .is_some_and(|selected| !self.shown(cx).contains(&selected))
            {
                self.selected = None;
            }
            cx.notify();
        }
    }

    pub(crate) fn open_source(&self, position: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.entry(position, cx).and_then(|entry| entry.source) else {
            return;
        };
        let url = source_url(&source).to_string();
        if let Some(tab) = self.tab.upgrade() {
            tab.update(cx, |tab, cx| tab.open_requested_window(url, window, cx));
        }
    }

    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.store.update(cx, |store, cx| {
            store.clear_console();
            cx.notify();
        });
    }

    fn toggle_preserve_log(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.preserve_log = !store.preserve_log;
            cx.notify();
        });
    }

    /// Runs the prompt's text in the page, as a browser console does: in the
    /// page's global scope, writing what was typed and what it gave.
    pub(crate) fn evaluate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.prompt.read(cx).text(cx);
        if code.trim().is_empty() {
            return;
        }
        let Some(tab) = self.tab.upgrade() else {
            return;
        };
        self.prompt
            .update(cx, |prompt, cx| prompt.set_text("", window, cx));
        if self.history.last() != Some(&code) {
            self.history.push(code.clone());
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
        }
        self.history_index = None;
        self.store.update(cx, |store, cx| {
            store.push_prompt_line(ConsoleLevel::Log, format!("› {code}"));
            cx.notify();
        });
        let answer =
            tab.read(cx)
                .run_page_script(&evaluate_expression(&code), MAX_ANSWER_BYTES, cx);
        // Detached, each its own: a second line typed before the first answers
        // must not cancel it.
        let store = self.store.downgrade();
        cx.spawn(async move |_, cx| {
            let (level, text) = match answer.await {
                Ok(Some(answer)) => match answer.split_once(':') {
                    Some(("ok", value)) => (ConsoleLevel::Log, format!("‹ {value}")),
                    Some((_, error)) => (ConsoleLevel::Error, format!("Uncaught {error}")),
                    None => (ConsoleLevel::Error, answer),
                },
                Ok(None) => (
                    ConsoleLevel::Error,
                    "The page gave nothing back".to_string(),
                ),
                Err(error) => (ConsoleLevel::Error, format!("{error:#}")),
            };
            store
                .update(cx, |store, cx| {
                    store.push_prompt_line(level, text);
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }

    fn recall(&mut self, older: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.is_empty() {
            return;
        }
        if self.history_index.is_none() {
            self.draft = self.prompt.read(cx).text(cx);
        }
        let last = self.history.len() - 1;
        self.history_index = match (self.history_index, older) {
            (None, true) => Some(last),
            (Some(index), true) => Some(index.saturating_sub(1)),
            (Some(index), false) if index < last => Some(index + 1),
            (_, false) => None,
        };
        let text = self
            .history_index
            .and_then(|index| self.history.get(index).cloned())
            .unwrap_or_else(|| std::mem::take(&mut self.draft));
        self.prompt
            .update(cx, |prompt, cx| prompt.set_text(text, window, cx));
    }

    pub(crate) fn row_menu(
        panel: WeakEntity<Self>,
        position: u64,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ContextMenu> {
        let entry = panel
            .upgrade()
            .and_then(|panel| panel.read(cx).entry(position, cx));
        let preserve = panel
            .upgrade()
            .is_some_and(|panel| panel.read(cx).store.read(cx).preserve_log);
        let has_stack = entry.as_ref().is_some_and(|entry| entry.stack.is_some());
        let source = entry
            .as_ref()
            .and_then(|entry| entry.source.clone())
            .map(|source| source_url(&source).to_string());
        let source_opens = source.as_deref().is_some_and(is_web_url);
        let act = move |action: fn(&mut Self, u64, &mut Window, &mut Context<Self>)| {
            let panel = panel.clone();
            move |window: &mut Window, cx: &mut App| {
                panel
                    .update(cx, |panel, cx| action(panel, position, window, cx))
                    .ok();
            }
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            menu.entry(
                t("Copy Message"),
                None,
                act(|this, position, _, cx| this.copy_message(position, cx)),
            )
            .item(
                ContextMenuEntry::new(t("Copy Stack Trace"))
                    .disabled(!has_stack)
                    .handler(act(|this, position, _, cx| this.copy_stack(position, cx))),
            )
            .when_some(source.clone(), |menu, source| {
                menu.entry(t("Copy Source URL"), None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(source.clone()))
                })
            })
            .when(source_opens, |menu| {
                menu.entry(
                    t("Open Source in New Tab"),
                    None,
                    act(|this, position, window, cx| this.open_source(position, window, cx)),
                )
            })
            .separator()
            .entry(
                t("Filter Messages Like This"),
                None,
                act(|this, position, window, cx| this.filter_like(position, window, cx)),
            )
            .when(source.is_some(), |menu| {
                menu.entry(
                    t("Hide Messages from This Source"),
                    None,
                    act(|this, position, _, cx| this.hide_source(position, cx)),
                )
            })
            .separator()
            .entry(
                t("Copy All Shown Messages"),
                None,
                act(|this, _, _, cx| this.copy_shown(cx)),
            )
            .toggleable_entry(
                t("Preserve Log"),
                preserve,
                IconPosition::Start,
                None,
                act(|this, _, _, cx| this.toggle_preserve_log(cx)),
            )
            .entry(
                t("Clear Console"),
                None,
                act(|this, _, _, cx| this.clear(cx)),
            )
        })
    }

    fn copy_stack(&mut self, position: u64, cx: &mut Context<Self>) {
        if let Some(stack) = self.entry(position, cx).and_then(|entry| entry.stack) {
            cx.write_to_clipboard(ClipboardItem::new_string(stack.to_string()));
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let mut counts = [0usize; LEVELS.len()];
        for entry in store.console() {
            if let Some(slot) = LEVELS.iter().position(|(level, _)| *level == entry.level) {
                counts[slot] += entry.repeats as usize;
            }
        }
        let preserve = store.preserve_log;
        let dropped = store.dropped();
        toolbar(cx)
            .child(search_box(self.filter.clone(), px(160.), cx))
            .child(toolbar_divider(cx))
            .children(LEVELS.iter().zip(counts).map(|((level, label), count)| {
                let level = *level;
                Button::new(
                    ("console-level", level as usize),
                    format!("{} {count}", translate(label)),
                )
                .label_size(LabelSize::XSmall)
                .toggle_state(!self.hidden_levels.contains(&level))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_level(level, cx)))
            }))
            .child(div().flex_1())
            .when(!self.hidden_sources.is_empty(), |this| {
                let count = self.hidden_sources.len();
                this.child(
                    Button::new("console-show-sources", tr!("{count} hidden sources", count))
                        .label_size(LabelSize::XSmall)
                        .color(Color::Warning)
                        .tooltip(Tooltip::text(t("Show messages from every source")))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.hidden_sources.clear();
                            cx.notify();
                        })),
                )
            })
            .when(dropped > 0, |this| {
                this.child(
                    Label::new(tr!("{dropped} dropped", dropped))
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                )
            })
            .child(
                Button::new("console-preserve", t("Preserve log"))
                    .label_size(LabelSize::XSmall)
                    .toggle_state(preserve)
                    .tooltip(Tooltip::text(t("Keep the log when the page navigates")))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_preserve_log(cx))),
            )
            .child(
                IconButton::new("console-clear", IconName::Trash)
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text(t("Clear")))
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
    }
}

#[cfg(test)]
impl ConsolePanel {
    pub(crate) fn set_prompt_for_test(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompt
            .update(cx, |prompt, cx| prompt.set_text(text, window, cx));
    }

    pub(crate) fn set_filter_for_test(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter
            .update(cx, |filter, cx| filter.set_text(text, window, cx));
    }

    pub(crate) fn prompt_text(&self, cx: &App) -> String {
        self.prompt.read(cx).text(cx)
    }

    pub(crate) fn recall_for_test(
        &mut self,
        older: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recall(older, window, cx);
    }
}

/// The script the prompt runs: indirect `eval`, so it sees the page's globals
/// and not ours, answering `ok:` or `error:` and how the console shows the value.
pub(crate) fn evaluate_expression(code: &str) -> String {
    let code = serde_json::to_string(code).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(() => {{ const show = (value) => {{ try {{ const tools = window.__zodeDevtools; \
         return tools && typeof tools.describe === 'function' ? tools.describe(value) : String(value); }} \
         catch (_) {{ return '[unreadable]'; }} }}; \
         try {{ return 'ok:' + show((0, eval)({code})); }} \
         catch (error) {{ return 'error:' + show(error); }} }})()"
    )
}

fn level_icon(level: ConsoleLevel) -> Option<IconName> {
    match level {
        ConsoleLevel::Error => Some(IconName::XCircle),
        ConsoleLevel::Warn => Some(IconName::Warning),
        ConsoleLevel::Info => Some(IconName::Info),
        ConsoleLevel::Log | ConsoleLevel::Debug => None,
    }
}

pub(crate) fn level_color(level: ConsoleLevel) -> Color {
    match level {
        ConsoleLevel::Error => Color::Error,
        ConsoleLevel::Warn => Color::Warning,
        ConsoleLevel::Info => Color::Accent,
        ConsoleLevel::Log => Color::Default,
        ConsoleLevel::Debug => Color::Muted,
    }
}

fn render_row(
    position: u64,
    entry: &ConsoleEntry,
    selected: bool,
    cx: &mut Context<ConsolePanel>,
) -> AnyElement {
    let colors = cx.theme().colors();
    let source_opens = entry
        .source
        .as_deref()
        .is_some_and(|source| is_web_url(source_url(source)));
    let panel = cx.weak_entity();
    let row = h_flex()
        .id(("console-row", position as usize))
        .w_full()
        .h(ROW_HEIGHT)
        .px_3()
        .gap_2()
        .border_b_1()
        .border_color(colors.border_variant)
        .when(selected, |this| this.bg(colors.element_selected))
        .when(entry.level == ConsoleLevel::Error, |this| {
            this.bg(cx.theme().status().error_background)
        })
        .when(entry.level == ConsoleLevel::Warn, |this| {
            this.bg(cx.theme().status().warning_background)
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.selected = (this.selected != Some(position)).then_some(position);
            cx.notify();
        }))
        .child(
            div()
                .w(px(14.))
                .flex_none()
                .when_some(level_icon(entry.level), |this, icon| {
                    this.child(
                        Icon::new(icon)
                            .size(IconSize::XSmall)
                            .color(level_color(entry.level)),
                    )
                }),
        )
        .child(
            div().flex_1().min_w_0().child(
                Label::new(entry.text.clone())
                    .size(LabelSize::Small)
                    .buffer_font(cx)
                    .color(level_color(entry.level))
                    .single_line()
                    .truncate(),
            ),
        )
        .when(entry.repeats > 1, |this| {
            this.child(
                Label::new(entry.repeats.to_string())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
        .when_some(entry.source.clone(), |this, source| {
            this.child(
                div()
                    .id(("console-source", position as usize))
                    .max_w(px(200.))
                    .when(source_opens, |this| {
                        this.cursor_pointer()
                            .tooltip(Tooltip::text(t("Open in a new tab")))
                            .on_click(cx.listener(
                                move |this, event: &gpui::ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    // Once per gesture: a double click is two clicks.
                                    if event.click_count() == 1 {
                                        this.open_source(position, window, cx)
                                    }
                                },
                            ))
                    })
                    .child(
                        Label::new(source)
                            .size(LabelSize::XSmall)
                            .color(if source_opens {
                                Color::Accent
                            } else {
                                Color::Muted
                            })
                            .single_line()
                            .truncate(),
                    ),
            )
        })
        .into_any_element();
    right_click_menu(("console-row-menu", position as usize))
        .trigger(move |_, _, _| row)
        .menu(move |window, cx| ConsolePanel::row_menu(panel.clone(), position, window, cx))
        .into_any_element()
}

impl Render for ConsolePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown(cx);
        let selected = self
            .selected
            .and_then(|position| self.store.read(cx).console_entry(position).cloned());
        let selected_index = self.selected;
        v_flex()
            .size_full()
            .child(self.render_toolbar(cx))
            .child(if shown.is_empty() {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(empty_state(
                        IconName::Terminal,
                        t("No messages"),
                        Some(t("What the page logs shows up here")),
                    ))
                    .into_any_element()
            } else {
                uniform_list(
                    "console-rows",
                    shown.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        let store = this.store.clone();
                        let store = store.read(cx);
                        range
                            .filter_map(|row| {
                                let position = *shown.get(row)?;
                                let entry = store.console_entry(position)?.clone();
                                Some((position, entry))
                            })
                            .collect::<Vec<_>>()
                            .into_iter()
                            .map(|(position, entry)| {
                                render_row(position, &entry, selected_index == Some(position), cx)
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .into_any_element()
            })
            .when_some(selected, |this, entry| {
                this.child(
                    v_flex()
                        .id("console-detail")
                        .debug_selector(|| "browser-console-detail".into())
                        .flex_none()
                        .max_h(px(120.))
                        .overflow_y_scroll()
                        .p_2()
                        .gap_1()
                        .border_t_1()
                        .border_color(cx.theme().colors().border)
                        .child(
                            Label::new(entry.text.clone())
                                .size(LabelSize::Small)
                                .buffer_font(cx)
                                .color(level_color(entry.level)),
                        )
                        .when_some(entry.stack, |this, stack| {
                            this.child(
                                Label::new(stack)
                                    .size(LabelSize::XSmall)
                                    .buffer_font(cx)
                                    .color(Color::Muted),
                            )
                        }),
                )
            })
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .key_context("BrowserDevtoolsConsolePrompt")
                    .on_action(
                        cx.listener(|this, _: &menu::Confirm, window, cx| {
                            this.evaluate(window, cx)
                        }),
                    )
                    .on_action(
                        cx.listener(|this, _: &zode_actions::editor::MoveUp, window, cx| {
                            this.recall(true, window, cx)
                        }),
                    )
                    .on_action(cx.listener(
                        |this, _: &zode_actions::editor::MoveDown, window, cx| {
                            this.recall(false, window, cx)
                        },
                    ))
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                    .child(div().flex_1().min_w_0().child(self.prompt.clone())),
            )
    }
}
