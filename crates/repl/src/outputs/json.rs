//! # JSON Output for REPL
//!
//! This module provides an interactive JSON viewer for displaying JSON data in the REPL.
//! It supports collapsible/expandable tree views for objects and arrays, with syntax
//! highlighting for different value types.

use i18n::{tr, tr_plural};
use std::cell::Cell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui::{App, ClipboardItem, Context, Entity, Window, div, prelude::*};
use language::Buffer;
use serde_json::Value;
use ui::{Disclosure, prelude::*};

use crate::outputs::OutputContent;

pub struct JsonView {
    root: Value,
    expanded_paths: HashMap<String, bool>,
    /// The lines a frame draws at most, however much of the tree is open. All of
    /// them, for what a kernel sent.
    most_entries: usize,
    /// The lines of the last frame, and what its lines for entries left out count.
    #[cfg(test)]
    last_frame: (usize, Vec<usize>),
}

/// What a frame may still draw of a tree.
struct EntriesLeft {
    count: Cell<usize>,
    /// What each line that counts entries left out says.
    #[cfg(test)]
    not_shown: std::cell::RefCell<Vec<usize>>,
}

impl EntriesLeft {
    fn new(count: usize) -> Self {
        Self {
            count: Cell::new(count),
            #[cfg(test)]
            not_shown: Default::default(),
        }
    }

    fn take(&self, lines: usize) -> bool {
        match self.count.get().checked_sub(lines) {
            Some(left) => {
                self.count.set(left);
                true
            }
            None => false,
        }
    }
}

/// What an object or a list with something in it takes to draw, in lines that
/// cannot be opened: it comes with a control that opens it, and took 92 units of
/// `DRAWN_BUDGET` where a number took 13.
const LINES_OF_AN_OPENABLE_ENTRY: usize = 8;

fn lines_of_entry(value: &Value) -> usize {
    match value {
        Value::Array(items) if !items.is_empty() => LINES_OF_AN_OPENABLE_ENTRY,
        Value::Object(fields) if !fields.is_empty() => LINES_OF_AN_OPENABLE_ENTRY,
        _ => 1,
    }
}

/// The line under the entries that a tree from a file has no room for.
pub(crate) fn entries_not_shown(count: usize) -> String {
    tr_plural!(
        count,
        "{count} more entry is not shown. It is kept in the file.",
        "{count} more entries are not shown. They are kept in the file."
    )
}

impl JsonView {
    /// The lines that a value takes with all of it open, those of its first entry
    /// alone, and the bytes of text in its names and strings.
    pub(crate) fn measure(value: &Value) -> (usize, usize, usize) {
        let (mut lines, mut text_length) = (0usize, 0usize);
        let mut values = vec![value];
        while let Some(value) = values.pop() {
            lines = lines.saturating_add(lines_of_entry(value));
            match value {
                Value::Array(items) => values.extend(items),
                Value::Object(fields) => {
                    for (name, value) in fields {
                        text_length = text_length.saturating_add(name.len());
                        values.push(value);
                    }
                }
                Value::String(text) => text_length = text_length.saturating_add(text.len()),
                Value::Null | Value::Bool(_) | Value::Number(_) => {}
            }
        }
        (lines, lines_of_entry(value), text_length)
    }

    pub fn from_value(value: Value) -> anyhow::Result<Self> {
        let mut expanded_paths = HashMap::new();
        expanded_paths.insert("root".to_string(), true);

        Ok(Self {
            root: value,
            expanded_paths,
            most_entries: usize::MAX,
            #[cfg(test)]
            last_frame: Default::default(),
        })
    }

    /// Draws `most_entries` lines at most in a frame, counting as `measure` does,
    /// and says how many more entries there are where it stops.
    pub(crate) fn limited_to(mut self, most_entries: usize) -> Self {
        self.most_entries = most_entries;
        self
    }

    #[cfg(test)]
    pub(crate) fn last_frame(&self) -> (usize, Vec<usize>) {
        self.last_frame.clone()
    }

    #[cfg(test)]
    pub(crate) fn expand(&mut self, path: &str) {
        self.expanded_paths.insert(path.to_string(), true);
    }

    /// The entries of an open object or list that there is room for, and under
    /// them a line that counts the rest.
    fn render_entries<'a>(
        &self,
        entries: impl ExactSizeIterator<Item = (String, Option<&'a str>, &'a Value)>,
        depth: usize,
        left: &EntriesLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let count = entries.len();
        let mut shown = Vec::new();
        for (path, key, value) in entries {
            if !left.take(lines_of_entry(value)) {
                #[cfg(test)]
                left.not_shown.borrow_mut().push(count - shown.len());
                shown.push(
                    div()
                        .pl(px((depth * 16) as f32))
                        .child(
                            Label::new(entries_not_shown(count - shown.len())).color(Color::Muted),
                        )
                        .into_any_element(),
                );
                break;
            }
            shown.push(self.render_value(path, key, value, depth, left, window, cx));
        }
        shown
    }

    fn toggle_path(&mut self, path: &str, cx: &mut Context<Self>) {
        let current = self.expanded_paths.get(path).copied().unwrap_or(false);
        self.expanded_paths.insert(path.to_string(), !current);
        cx.notify();
    }

    fn is_expanded(&self, path: &str) -> bool {
        self.expanded_paths.get(path).copied().unwrap_or(false)
    }

    fn path_hash(path: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        path.hash(&mut hasher);
        hasher.finish()
    }

    fn render_value(
        &self,
        path: String,
        key: Option<&str>,
        value: &Value,
        depth: usize,
        left: &EntriesLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let indent = depth * 12;

        match value {
            Value::Object(map) if map.is_empty() => {
                self.render_line(path, key, "{}", depth, Color::Muted, window, cx)
            }
            Value::Object(map) => {
                let is_expanded = self.is_expanded(&path);
                let preview = if is_expanded {
                    String::new()
                } else {
                    format!("{{ {} }}", tr!("{count} fields", count = map.len()))
                };

                v_flex()
                    .child(
                        h_flex()
                            .gap_1()
                            .pl(px(indent as f32))
                            .cursor_pointer()
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener({
                                    let path = path.clone();
                                    move |this, _, _, cx| {
                                        this.toggle_path(&path, cx);
                                    }
                                }),
                            )
                            .child(Disclosure::new(
                                ("json-disclosure", Self::path_hash(&path)),
                                is_expanded,
                            ))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .when_some(key, |this, k| {
                                        this.child(
                                            Label::new(format!("{}: ", k)).color(Color::Accent),
                                        )
                                    })
                                    .when(!is_expanded, |this| {
                                        this.child(Label::new("{").color(Color::Muted))
                                            .child(
                                                Label::new(format!(" {} ", preview))
                                                    .color(Color::Muted),
                                            )
                                            .child(Label::new("}").color(Color::Muted))
                                    }),
                            ),
                    )
                    .when(is_expanded, |this| {
                        let entries = map
                            .iter()
                            .map(|(k, v)| (format!("{}.{}", path, k), Some(k.as_str()), v));
                        this.children(self.render_entries(entries, depth + 1, left, window, cx))
                    })
                    .into_any_element()
            }
            Value::Array(arr) if arr.is_empty() => {
                self.render_line(path, key, "[]", depth, Color::Muted, window, cx)
            }
            Value::Array(arr) => {
                let is_expanded = self.is_expanded(&path);
                let preview = if is_expanded {
                    String::new()
                } else {
                    format!("[ {} ]", tr!("{count} items", count = arr.len()))
                };

                v_flex()
                    .child(
                        h_flex()
                            .gap_1()
                            .pl(px(indent as f32))
                            .cursor_pointer()
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener({
                                    let path = path.clone();
                                    move |this, _, _, cx| {
                                        this.toggle_path(&path, cx);
                                    }
                                }),
                            )
                            .child(Disclosure::new(
                                ("json-disclosure", Self::path_hash(&path)),
                                is_expanded,
                            ))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .when_some(key, |this, k| {
                                        this.child(
                                            Label::new(format!("{}: ", k)).color(Color::Accent),
                                        )
                                    })
                                    .when(!is_expanded, |this| {
                                        this.child(Label::new("[").color(Color::Muted))
                                            .child(
                                                Label::new(format!(" {} ", preview))
                                                    .color(Color::Muted),
                                            )
                                            .child(Label::new("]").color(Color::Muted))
                                    }),
                            ),
                    )
                    .when(is_expanded, |this| {
                        let entries = arr
                            .iter()
                            .enumerate()
                            .map(|(i, v)| (format!("{}[{}]", path, i), None, v));
                        this.children(self.render_entries(entries, depth + 1, left, window, cx))
                    })
                    .into_any_element()
            }
            Value::String(s) => {
                let display = format!("\"{}\"", s);
                self.render_line(path, key, &display, depth, Color::Success, window, cx)
            }
            Value::Number(n) => {
                let display = n.to_string();
                self.render_line(path, key, &display, depth, Color::Modified, window, cx)
            }
            Value::Bool(b) => {
                let display = b.to_string();
                self.render_line(path, key, &display, depth, Color::Info, window, cx)
            }
            Value::Null => self.render_line(path, key, "null", depth, Color::Disabled, window, cx),
        }
    }

    fn render_line(
        &self,
        _path: String,
        key: Option<&str>,
        value: &str,
        depth: usize,
        color: Color,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let indent = depth * 16;

        h_flex()
            .pl(px(indent as f32))
            .gap_1()
            .when_some(key, |this, k| {
                this.child(Label::new(format!("{}: ", k)).color(Color::Accent))
            })
            .child(Label::new(value.to_string()).color(color))
            .into_any_element()
    }
}

impl Render for JsonView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let left = EntriesLeft::new(self.most_entries);
        left.take(lines_of_entry(&self.root));
        let root_element =
            self.render_value("root".to_string(), None, &self.root, 0, &left, window, cx);
        #[cfg(test)]
        {
            self.last_frame = (self.most_entries - left.count.get(), left.not_shown.take());
        }
        div().w_full().child(root_element)
    }
}

impl OutputContent for JsonView {
    fn clipboard_content(&self, _window: &Window, _cx: &App) -> Option<ClipboardItem> {
        serde_json::to_string_pretty(&self.root)
            .ok()
            .map(ClipboardItem::new_string)
    }

    fn has_clipboard_content(&self, _window: &Window, _cx: &App) -> bool {
        true
    }

    fn has_buffer_content(&self, _window: &Window, _cx: &App) -> bool {
        true
    }

    fn buffer_content(&mut self, _window: &mut Window, cx: &mut App) -> Option<Entity<Buffer>> {
        let json_text = serde_json::to_string_pretty(&self.root).ok()?;
        let buffer = cx.new(|cx| {
            let mut buffer =
                Buffer::local(json_text, cx).with_language(language::PLAIN_TEXT.clone(), cx);
            buffer.set_capability(language::Capability::ReadOnly, cx);
            buffer
        });
        Some(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_json_view_from_value_root_expanded() {
        let view = JsonView::from_value(serde_json::json!({"key": "value"})).unwrap();
        assert!(
            view.is_expanded("root"),
            "root should be expanded by default"
        );
    }

    #[test]
    fn test_json_view_is_expanded_unknown_path() {
        let view = JsonView::from_value(serde_json::json!({"key": "value"})).unwrap();
        assert!(
            !view.is_expanded("root.key"),
            "non-root paths should not be expanded by default"
        );
        assert!(
            !view.is_expanded("nonexistent"),
            "unknown paths should not be expanded"
        );
    }

    #[gpui::test]
    fn test_json_view_toggle_path(cx: &mut gpui::App) {
        let view =
            cx.new(|_cx| JsonView::from_value(serde_json::json!({"nested": {"a": 1}})).unwrap());

        view.update(cx, |view, cx| {
            assert!(!view.is_expanded("root.nested"));
            view.toggle_path("root.nested", cx);
            assert!(view.is_expanded("root.nested"));
            view.toggle_path("root.nested", cx);
            assert!(!view.is_expanded("root.nested"));
        });
    }

    #[test]
    fn test_a_value_is_measured_with_all_of_it_open() {
        let value = serde_json::json!({
            "name": "text",
            "list": [1, null, true, { "inner": [[], {}] }],
        });
        // What can be opened counts as eight lines: the root, the list, the object
        // in it and that object's list. Six lines cannot.
        let text_length = "name".len() * 2 + "list".len() + "inner".len();
        assert_eq!(JsonView::measure(&value), (4 * 8 + 6, 8, text_length));
        assert_eq!(JsonView::measure(&serde_json::json!(7)), (1, 1, 0));
        assert_eq!(JsonView::measure(&serde_json::json!([])), (1, 1, 0));

        let mut deep = serde_json::json!(0);
        for _ in 0..100 {
            deep = serde_json::json!([deep]);
        }
        assert_eq!(JsonView::measure(&deep), (801, 8, 0));
    }

    /// The lines of a frame of `view`, and what its lines for entries left out count.
    fn frame(
        view: &gpui::Entity<JsonView>,
        cx: &mut gpui::VisualTestContext,
    ) -> (usize, Vec<usize>) {
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.render(window, cx);
                view.last_frame()
            })
        })
    }

    #[gpui::test]
    fn test_a_tree_draws_the_lines_it_was_given_at_every_depth(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let cx = cx.add_empty_window();
        let rows: Vec<_> = (0..300)
            .map(|row| serde_json::json!({ "values": vec![row; 300], "label": "x" }))
            .collect();
        let tree = |most_entries: usize| {
            let view = JsonView::from_value(serde_json::json!(rows.clone())).unwrap();
            view.limited_to(most_entries)
        };

        // A tree from a kernel draws all that is open: the root and its rows, each
        // of which can be opened.
        let view = cx.new(|_| tree(usize::MAX));
        assert_eq!(frame(&view, cx), (301 * 8, vec![]));

        // One from a file draws the lines it was given, and counts the rest.
        let view = cx.new(|_| tree(1000));
        assert_eq!(frame(&view, cx), (1000, vec![300 - 124]));

        // Open, the rows share the lines with what is inside them.
        view.update(cx, |view, _| {
            for row in 0..300 {
                view.expand(&format!("root[{row}]"));
                view.expand(&format!("root[{row}].values"));
            }
        });
        // Three rows of 317 lines each, and of the fourth its list with 25 items.
        // Each place where it stops counts what it leaves out.
        assert_eq!(frame(&view, cx), (1000, vec![300 - 25, 1, 300 - 4]));

        let view = cx.new(|_| tree(8 + 11 * 8 + 5));
        assert_eq!(frame(&view, cx), (8 + 11 * 8, vec![300 - 11]));
        let view = cx.new(|_| tree(8));
        assert_eq!(frame(&view, cx), (8, vec![300]));
        assert_eq!(
            entries_not_shown(300),
            "300 more entries are not shown. They are kept in the file."
        );
        assert_eq!(
            entries_not_shown(1),
            "1 more entry is not shown. It is kept in the file."
        );
    }
}
