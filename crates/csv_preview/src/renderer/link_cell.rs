//! A cell that holds nothing but a web address shows it as a link.

use gpui::{AnyElement, ClickEvent, Context, MouseButton};
use ui::{SharedString, Tooltip, div, prelude::*};

use crate::{CsvPreviewView, selection::CellPosition};

/// The address `value` is, when all of it is a web address.
pub(crate) fn web_link(value: &str) -> Option<&str> {
    let link = value.trim();
    let (scheme, rest) = link.split_once("://")?;
    let is_web = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
    let has_host = !rest.is_empty() && !rest.starts_with(['/', '?', '#']);
    (is_web && has_host && !link.contains(char::is_whitespace)).then_some(link)
}

const OPEN_HINT: &str = if cfg!(target_os = "macos") {
    "Cmd-click to open"
} else {
    "Ctrl-click to open"
};

impl CsvPreviewView {
    /// The text opens the address when clicked with the key the editor opens links with. A plain
    /// click is left to the cell around it, which every click reaches as well.
    pub(crate) fn render_link(
        &self,
        cell: CellPosition,
        link: String,
        cell_content: SharedString,
        cx: &Context<CsvPreviewView>,
    ) -> AnyElement {
        let row = cell
            .row
            .map_or("header".to_string(), |row| row.0.to_string());
        let name = format!("csv-link-{row}-{}", cell.column.0);
        let address = cell_content.clone();
        div()
            .id("csv-link")
            .debug_selector(move || name)
            .underline()
            .text_color(cx.theme().colors().text_accent)
            .child(cell_content)
            .tooltip(Tooltip::element(move |_, cx| {
                v_flex()
                    .child(address.clone())
                    .child(
                        div()
                            .debug_selector(|| "csv-link-hint".into())
                            .text_color(cx.theme().colors().text_muted)
                            .child(OPEN_HINT),
                    )
                    .into_any_element()
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, _| {
                    this.pressed_link = Some(link.clone());
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                let pressed = this.pressed_link.take();
                // A second click is on its way to editing the cell.
                if event.click_count() != 1 || !event.modifiers().secondary() {
                    return;
                }
                // Since the press the rows may have moved, or the file changed: what opens is
                // the address that was pressed, and only while its record is still under the
                // pointer.
                let value = this.cell_value(cell);
                if let Some(pressed) = pressed
                    && this.aimed_cell() == Some(cell)
                    && web_link(&value) == Some(pressed.as_str())
                {
                    cx.open_url(&pressed);
                }
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_web_address_is_a_link() {
        for link in ["http://a.b", " HTTPS://example.com/x?y=1#z "] {
            assert_eq!(web_link(link), Some(link.trim()), "{link:?}");
        }
        for text in [
            "",
            "example.com",
            "see http://a.b",
            "http://a.b c",
            "http://",
            "http:///path",
            "ftp://a.b",
            "file:///etc/hosts",
            "javascript://a",
        ] {
            assert_eq!(web_link(text), None, "{text:?}");
        }
    }
}
