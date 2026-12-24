use anyhow::Result;
use html_to_markdown::markdown::{
    CodeHandler, HeadingHandler, ListHandler, ParagraphHandler, StyledTextHandler, TableHandler,
    WebpageChromeRemover,
};
use html_to_markdown::{
    HandleTag, HtmlElement, MarkdownWriter, StartTagOutcome, TagHandler, convert_html_to_markdown,
};
use std::cell::RefCell;
use std::rc::Rc;

/// Counts the columns of every `<thead>` anew. The handler it wraps adds up those of
/// a whole table and writes a separator of that length after each, which makes the
/// Markdown grow with the square of the HTML.
struct TableHeadHandler(TableHandler);

impl HandleTag for TableHeadHandler {
    fn should_handle(&self, tag: &str) -> bool {
        self.0.should_handle(tag)
    }

    fn handle_tag_start(
        &mut self,
        tag: &HtmlElement,
        writer: &mut MarkdownWriter,
    ) -> StartTagOutcome {
        if tag.tag() == "thead" {
            self.0 = TableHandler::new();
        }
        self.0.handle_tag_start(tag, writer)
    }

    fn handle_tag_end(&mut self, tag: &HtmlElement, writer: &mut MarkdownWriter) {
        self.0.handle_tag_end(tag, writer);
    }
}

/// Elements inside each other that the converter descends into. It leaves out,
/// without a word, whatever the element at this depth holds.
const CONVERTED_DEPTH: usize = 200;

/// Notices when the converter reaches an element whose content it leaves out.
#[derive(Default)]
struct DepthWatcher {
    is_cut: bool,
}

impl HandleTag for DepthWatcher {
    fn should_handle(&self, _tag: &str) -> bool {
        true
    }

    fn handle_tag_start(
        &mut self,
        _tag: &HtmlElement,
        writer: &mut MarkdownWriter,
    ) -> StartTagOutcome {
        // The element itself is put on the stack after this.
        if writer.current_element_stack().len() + 1 >= CONVERTED_DEPTH {
            self.is_cut = true;
        }
        StartTagOutcome::Continue
    }
}

/// Convert HTML to Markdown for rendering in the REPL.
#[cfg(test)]
pub fn html_to_markdown(html: &str) -> Result<String> {
    convert(html).map(|(markdown, _)| markdown)
}

/// The Markdown for `html`, and whether it lacks what was nested too deeply for
/// the converter.
pub(crate) fn convert(html: &str) -> Result<(String, bool)> {
    let depth_watcher = Rc::new(RefCell::new(DepthWatcher::default()));
    let mut handlers: Vec<TagHandler> = vec![
        // WebpageChromeRemover must come first to skip style, script, head, nav tags
        Rc::new(RefCell::new(WebpageChromeRemover)),
        depth_watcher.clone(),
        Rc::new(RefCell::new(ParagraphHandler)),
        Rc::new(RefCell::new(HeadingHandler)),
        Rc::new(RefCell::new(ListHandler)),
        Rc::new(RefCell::new(TableHeadHandler(TableHandler::new()))),
        Rc::new(RefCell::new(StyledTextHandler)),
        Rc::new(RefCell::new(CodeHandler)),
    ];

    let markdown = convert_html_to_markdown(html.as_bytes(), &mut handlers)?;
    let is_cut = depth_watcher.borrow().is_cut;
    Ok((clean_markdown_tables(&markdown), is_cut))
}

/// Clean up markdown table formatting and ensure tables have separator rows.
fn clean_markdown_tables(markdown: &str) -> String {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut result: Vec<String> = Vec::new();
    let mut in_table = false;
    let mut has_separator = false;

    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();

        if trimmed.starts_with('|') {
            let normalized = normalize_table_row(trimmed);

            if !in_table {
                // Starting a new table
                in_table = true;
                has_separator = false;
            }

            // Check if this line is a separator row
            if trimmed.contains("---") {
                has_separator = true;
            }

            result.push(normalized.clone());

            // If this is the first row and no separator exists yet,
            // check if next row is a table row (not separator) and add one
            if !has_separator {
                let next_is_table_row = i + 1 < lines.len()
                    && lines[i + 1].trim().starts_with('|')
                    && !lines[i + 1].contains("---");

                if next_is_table_row {
                    // Insert separator after first row
                    let col_count = normalized.matches('|').count().saturating_sub(1);
                    if col_count > 0 {
                        let separator = (0..col_count)
                            .map(|_| "---")
                            .collect::<Vec<_>>()
                            .join(" | ");
                        result.push(format!("| {} |", separator));
                        has_separator = true;
                    }
                }
            }
        } else {
            // Not a table row
            if !trimmed.is_empty() {
                result.push(trimmed.to_string());
            }
            in_table = false;
            has_separator = false;
        }
    }

    result.join("\n")
}

/// Normalize a table row by trimming cells and ensuring consistent spacing.
fn normalize_table_row(row: &str) -> String {
    let parts: Vec<&str> = row.split('|').collect();
    let normalized: Vec<String> = parts.iter().map(|cell| cell.trim().to_string()).collect();
    normalized.join(" | ").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_html_table_to_markdown() {
        let html = r#"<table>
            <thead><tr><th>A</th><th>B</th></tr></thead>
            <tbody><tr><td>1</td><td>x</td></tr></tbody>
        </table>"#;

        let md = html_to_markdown(html).unwrap();
        assert!(md.contains("|"));
        assert!(md.contains("---"));
    }

    #[test]
    fn test_many_table_heads_stay_in_proportion() {
        let html = format!(
            "<table><thead><tr>{}</tr></thead>{}</table>",
            "<th>".repeat(500),
            "<thead></thead>".repeat(500)
        );

        let markdown = html_to_markdown(&html).unwrap();

        assert!(
            markdown.len() < 2 * html.len(),
            "{} bytes of HTML became {} of Markdown",
            html.len(),
            markdown.len()
        );
    }

    #[test]
    fn test_html_with_headings() {
        let html = "<h1>Title</h1><p>Content</p>";
        let md = html_to_markdown(html).unwrap();
        assert!(md.contains("# Title"));
    }

    #[test]
    fn test_pandas_dataframe_html() {
        let html = r#"<table border="1" class="dataframe">
            <thead><tr><th></th><th>A</th><th>B</th></tr></thead>
            <tbody>
                <tr><th>0</th><td>1</td><td>x</td></tr>
                <tr><th>1</th><td>2</td><td>y</td></tr>
            </tbody>
        </table>"#;

        let md = html_to_markdown(html).unwrap();
        assert!(md.contains("|"));
        // Verify table rows are properly formatted (start with |)
        for line in md.lines() {
            if line.contains("|") {
                assert!(
                    line.starts_with("|"),
                    "Table line should start with |: {:?}",
                    line
                );
            }
        }
    }

    #[test]
    fn test_table_format_normalized() {
        let html = r#"<table>
  <thead>
    <tr><th>Name</th><th>Age</th></tr>
  </thead>
  <tbody>
    <tr><td>Alice</td><td>25</td></tr>
  </tbody>
</table>"#;

        let md = html_to_markdown(html).unwrap();

        // Should have clean table format
        assert!(md.contains("| Name | Age |"));
        assert!(md.contains("| --- | --- |"));
        assert!(md.contains("| Alice | 25 |"));
    }

    #[test]
    fn test_style_tags_are_filtered() {
        let html = r#"<style>
            .dataframe { border: 1px solid; }
        </style>
        <table>
            <thead><tr><th>A</th></tr></thead>
            <tbody><tr><td>1</td></tr></tbody>
        </table>"#;

        let md = html_to_markdown(html).unwrap();

        // Style content should not appear in output
        assert!(!md.contains("dataframe"));
        assert!(!md.contains("border"));
        // Table should still be present
        assert!(md.contains("| A |"));
    }

    #[test]
    fn test_table_without_thead() {
        // Tables without <thead> should still get a separator row
        let html = r#"<table>
            <tr><th>Feature</th><th>Supported</th></tr>
            <tr><td>Tables</td><td>✓</td></tr>
            <tr><td>Lists</td><td>✓</td></tr>
        </table>"#;

        let md = html_to_markdown(html).unwrap();

        // Should have separator row inserted after first row
        assert!(
            md.contains("| --- | --- |"),
            "Missing separator row: {}",
            md
        );
        assert!(md.contains("| Feature | Supported |"));
        assert!(md.contains("| Tables | ✓ |"));
    }

    #[test]
    fn test_what_the_converter_leaves_out_is_noticed() {
        let nested = |depth: usize| {
            format!(
                "{}deep text{}",
                "<div>".repeat(depth),
                "</div>".repeat(depth)
            )
        };
        // What the parser wraps a fragment in is on the converter's stack as well.
        let deepest = CONVERTED_DEPTH - 3;
        let (markdown, is_cut) = convert(&nested(deepest)).unwrap();
        assert!(markdown.contains("deep text") && !is_cut);

        let (markdown, is_cut) = convert(&nested(deepest + 1)).unwrap();
        assert!(!markdown.contains("deep text"), "the converter got deeper");
        assert!(is_cut);

        // Tags the other handlers know are counted too, and so are empty ones.
        for html in [
            "<ul><li>".repeat(150),
            "<b>".repeat(250),
            "<br>".repeat(3) + &"<i>".repeat(250),
        ] {
            assert!(convert(&html).unwrap().1, "{}", &html[..12]);
        }
        for html in [
            "<ul><li>x".repeat(60),
            "<p>x</p>".repeat(1000),
            "<b>".repeat(100),
        ] {
            assert!(!convert(&html).unwrap().1, "{}", &html[..12]);
        }
    }

    #[test]
    fn test_tables_of_data_frames_are_converted_whole() {
        use crate::outputs::test_tables::{data_frame, styled_data_frame};

        let table_rows = |markdown: &str| {
            let rows: Vec<_> = markdown
                .lines()
                .filter(|line| line.starts_with('|'))
                .collect();
            let columns = rows.first().map_or(0, |row| row.matches('|').count() - 1);
            (rows.len(), columns)
        };

        let (markdown, is_cut) = convert(&data_frame(100, 20)).unwrap();
        // The head, the line under it, and the rows; a column for the index.
        assert_eq!(table_rows(&markdown), (102, 21));
        assert!(!is_cut && !markdown.contains("vertical-align"));

        let (markdown, is_cut) = convert(&styled_data_frame(50, 10)).unwrap();
        assert_eq!(table_rows(&markdown), (52, 11));
        assert!(!is_cut && !markdown.contains("background-color"));
    }
}
