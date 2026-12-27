use serde_json::{Value, json};

use crate::adf::adf_to_markdown;
use crate::markdown_to_adf::{editable_markdown, markdown_to_adf};

fn document(content: Value) -> Value {
    json!({ "type": "doc", "version": 1, "content": content })
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn paragraph(content: Value) -> Value {
    json!({ "type": "paragraph", "content": content })
}

fn marked(value: &str, mark: &str) -> Value {
    json!({ "type": "text", "text": value, "marks": [{ "type": mark }] })
}

#[test]
fn a_document_is_drawn_as_markdown() {
    let document = document(json!([
        { "type": "heading", "attrs": { "level": 2 }, "content": [text("Steps")] },
        paragraph(json!([
            text("Open "),
            marked("settings", "strong"),
            text(" then "),
            marked("save", "em"),
            text(" with "),
            marked("Cmd-S", "code"),
            { "type": "hardBreak" },
            { "type": "text", "text": "the docs",
              "marks": [{ "type": "link", "attrs": { "href": "https://acme.test/a b" } }] },
        ])),
        { "type": "bulletList", "content": [
            { "type": "listItem", "content": [paragraph(json!([text("one")]))] },
            { "type": "listItem", "content": [
                paragraph(json!([text("two")])),
                { "type": "orderedList", "attrs": { "order": 3 }, "content": [
                    { "type": "listItem", "content": [paragraph(json!([text("deeper")]))] },
                ] },
            ] },
        ] },
        { "type": "codeBlock", "attrs": { "language": "rust" },
          "content": [text("let a = `b`;\n*not emphasis*")] },
        { "type": "blockquote", "content": [paragraph(json!([text("quoted")]))] },
        { "type": "rule" },
        { "type": "table", "content": [
            { "type": "tableRow", "content": [
                { "type": "tableHeader", "content": [paragraph(json!([text("a|b")]))] },
            ] },
            { "type": "tableRow", "content": [
                { "type": "tableCell", "content": [paragraph(json!([text("cell")]))] },
            ] },
        ] },
    ]));
    assert_eq!(
        adf_to_markdown(&document),
        "## Steps\n\n\
         Open **settings** then *save* with `Cmd-S`\\\n\
         [the docs](<https://acme.test/a b>)\n\n\
         - one\n\
         - two\n\n  3. deeper\n\n\
         ```rust\nlet a = `b`;\n*not emphasis*\n```\n\n\
         > quoted\n\n\
         ---\n\n\
         | a\\|b |\n| --- |\n| cell |"
    );
}

#[test]
fn an_image_without_a_description_is_sent_as_its_address() {
    let sent = |markdown: &str| markdown_to_adf(markdown).to_string();
    assert!(sent("![](https://acme.test/a.png)").contains(r#""text":"https://acme.test/a.png""#));
    let described = sent("![a chart](https://acme.test/a.png)");
    assert!(described.contains(r#""text":"a chart""#), "{described}");
    assert!(!described.contains(r#""text":"https"#), "{described}");
}

#[test]
fn a_table_that_would_grow_far_past_its_size_is_left_out() {
    let cell = json!({ "type": "tableCell", "content": [] });
    let mut rows = vec![json!({ "type": "tableRow", "content": vec![cell; 1_000] })];
    rows.extend(vec![json!({ "type": "tableRow", "content": [] }); 1_000]);
    let shown = adf_to_markdown(&document(json!([{ "type": "table", "content": rows }])));
    assert!(shown.contains("left out"), "{} bytes", shown.len());
}

#[test]
fn text_that_looks_like_markdown_stays_text() {
    let document = document(json!([
        paragraph(json!([text(
            "[click](javascript:alert(1)) <img src=x> a_b *c*"
        )])),
        paragraph(json!([text("# not a heading")])),
        paragraph(json!([text("1. not a list")])),
        paragraph(json!([text("see https://acme.test/a_b_c now")])),
    ]));
    assert_eq!(
        adf_to_markdown(&document),
        "\\[click\\](javascript:alert(1)) \\<img src=x\\> a\\_b \\*c\\*\n\n\
         \\# not a heading\n\n\
         1\\. not a list\n\n\
         see https://acme.test/a_b_c now"
    );
}

#[test]
fn what_is_not_known_is_shown_and_never_dropped() {
    let document = document(json!([
        paragraph(json!([
            { "type": "mention", "attrs": { "id": "1", "text": "@Dana" } },
            text(" "),
            { "type": "emoji", "attrs": { "shortName": ":tada:", "text": "🎉" } },
            text(" "),
            { "type": "status", "attrs": { "text": "BLOCKED" } },
            text(" "),
            { "type": "date", "attrs": { "timestamp": "1767225600000" } },
            text(" "),
            { "type": "inlineCard", "attrs": { "url": "https://acme.test/x" } },
            text(" "),
            { "type": "somethingNew", "attrs": {} },
        ])),
        { "type": "panel", "attrs": { "panelType": "warning" },
          "content": [paragraph(json!([text("careful")]))] },
        { "type": "expand", "attrs": { "title": "More" },
          "content": [paragraph(json!([text("hidden text")]))] },
        { "type": "mediaSingle", "content": [
            { "type": "media", "attrs": { "id": "abc", "type": "file", "alt": "shot.png" } },
        ] },
        { "type": "futureBlock", "content": [paragraph(json!([text("kept")]))] },
        { "type": "futureLeaf" },
    ]));
    let markdown = adf_to_markdown(&document);
    for expected in [
        "@Dana",
        "🎉",
        "BLOCKED",
        "2026-01-01",
        "https://acme.test/x",
        "unsupported content: somethingNew",
        "warning",
        "careful",
        "More",
        "hidden text",
        "shot.png",
        "kept",
        "unsupported content: futureLeaf",
    ] {
        assert!(markdown.contains(expected), "{expected:?} in {markdown}");
    }
    assert_eq!(editable_markdown(&document), None);
}

#[test]
fn typed_markdown_becomes_a_document() {
    assert_eq!(
        markdown_to_adf("Fix **it** in `a.rs`\nsecond line\n\n- [docs](https://acme.test)"),
        document(json!([
            paragraph(json!([
                text("Fix "),
                marked("it", "strong"),
                text(" in "),
                marked("a.rs", "code"),
                { "type": "hardBreak" },
                text("second line"),
            ])),
            { "type": "bulletList", "content": [
                { "type": "listItem", "content": [paragraph(json!([
                    { "type": "text", "text": "docs",
                      "marks": [{ "type": "link", "attrs": { "href": "https://acme.test" } }] },
                ]))] },
            ] },
        ]))
    );
    // HTML is not markup to Jira: it stays as typed.
    assert_eq!(
        markdown_to_adf("<b>x</b>"),
        document(json!([paragraph(json!([text("<b>x</b>")]))]))
    );
    assert_eq!(markdown_to_adf("  \n"), document(json!([])));
}

#[test]
fn a_description_is_editable_only_when_nothing_would_be_lost() {
    let simple = document(json!([
        { "type": "heading", "attrs": { "level": 1 }, "content": [text("Title")] },
        paragraph(json!([text("a_b and "), marked("bold", "strong"), { "type": "hardBreak" }, text("# x")])),
        { "type": "bulletList", "content": [
            { "type": "listItem", "content": [paragraph(json!([text("one")]))] },
        ] },
        { "type": "codeBlock", "content": [text("code")] },
        { "type": "rule" },
    ]));
    let markdown = editable_markdown(&simple).expect("editable");
    assert_eq!(markdown_to_adf(&markdown)["content"], simple["content"]);
    assert_eq!(editable_markdown(&Value::Null), Some(String::new()));

    for lossy in [
        json!([paragraph(json!([marked("underlined", "underline")]))]),
        json!([paragraph(json!([
            { "type": "mention", "attrs": { "id": "1", "text": "@Dana" } },
        ]))]),
        json!([{ "type": "panel", "attrs": { "panelType": "info" },
                 "content": [paragraph(json!([text("x")]))] }]),
        json!([{ "type": "mediaSingle", "content": [
            { "type": "media", "attrs": { "id": "abc", "type": "file" } },
        ] }]),
        json!([{ "type": "paragraph", "attrs": { "indentation": 1 }, "content": [text("x")] }]),
    ] {
        assert_eq!(editable_markdown(&document(lossy.clone())), None, "{lossy}");
    }
}
