//! An SVG in a notebook's file is drawn when someone asks for it, and one that a
//! kernel sends is drawn at once.

use super::*;
use crate::outputs::svg_drawings_started;

const RED_SQUARE: &str = r#"<rect width="8" height="8" fill="red"/>"#;

fn red_square() -> String {
    svg(r#"width="8" height="8""#, RED_SQUARE)
}

/// A PNG as a notebook's file holds it.
fn png(width: u32, height: u32) -> String {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::GrayImage::new(width, height)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .expect("the picture is written");
    base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        bytes.into_inner(),
    )
}

/// The line and the button that stand for a picture that is not drawn.
fn waiting(svg: &str) -> String {
    format!("SVG picture, {}B [Draw SVG]", svg.len())
}

impl TestNotebook<'_> {
    fn draw_first_svg(&mut self) {
        click(self, "draw-svg");
    }
}

#[gpui::test]
async fn test_a_stored_svg_is_not_read_when_a_notebook_opens(cx: &mut TestAppContext) {
    // Neither would get past the checks.
    let hostile = svg(r#"width="8" height="8""#, r#"<pattern id="p"/>"#);
    let broken = "<svg".to_string();
    let started = svg_drawings_started();
    let mut notebook = open_notebook(
        &notebook_showing(json!([
            display(json!({ "image/svg+xml": hostile, "text/plain": ["<Figure>"] })),
            svg_output(&broken),
        ])),
        cx,
    )
    .await;
    notebook.draw_window();
    notebook.cx.run_until_parked();

    assert_eq!(
        svg_drawings_started() - started,
        0,
        "opening a notebook reads its SVG outputs"
    );
    assert_eq!(
        notebook.shown_outputs(0),
        [format!("{}\n<Figure>", waiting(&hostile)), waiting(&broken)]
    );
    assert!(
        notebook.cx.debug_bounds("draw-svg").is_some(),
        "the button is on screen"
    );
}

#[gpui::test]
async fn test_the_button_draws_one_stored_svg(cx: &mut TestAppContext) {
    let picture = red_square();
    let content = notebook_showing(json!([
        display(json!({ "image/svg+xml": picture, "text/plain": ["<Figure>"] })),
        svg_output(&picture),
    ]));
    let mut notebook = open_notebook(&content, cx).await;
    let started = svg_drawings_started();

    // The last button drawn is the one that the test window finds.
    notebook.draw_first_svg();

    assert_eq!(svg_drawings_started() - started, 1);
    assert_eq!(
        notebook.pictures(),
        [Err(format!("{}\n<Figure>", waiting(&picture))), Ok((8, 8))]
    );

    notebook.draw_first_svg();

    assert_eq!(notebook.pictures(), [Ok((8, 8)), Ok((8, 8))]);
    assert!(
        !notebook.is_dirty(),
        "drawing changes nothing that is saved"
    );
    click(&mut notebook, "ICON-Copy");
    let copied = notebook.cx.read_from_clipboard();
    assert!(
        copied.is_some_and(|item| matches!(
            item.entries().first(),
            Some(gpui::ClipboardEntry::Image(_))
        )),
        "a drawn picture can be copied"
    );
}

#[gpui::test]
async fn test_drawing_the_stored_svgs_is_not_remembered(cx: &mut TestAppContext) {
    let picture = red_square();
    let content = notebook_showing(json!([svg_output(&picture)]));
    for _ in 0..2 {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&content, &mut cx).await;
        assert_eq!(notebook.pictures(), [Err(waiting(&picture))]);
        notebook.dispatch(DrawSvgOutputs);
        assert_eq!(notebook.pictures(), [Ok((8, 8))]);
    }
}

#[gpui::test]
async fn test_the_action_draws_every_stored_svg(cx: &mut TestAppContext) {
    let picture = red_square();
    // Not drawn as HTML with this many tags, so that the SVG is what is left.
    let html = "<br>".repeat(9_000);
    let outputs = json!([
        svg_output(&picture),
        display(json!({ "text/html": html, "image/svg+xml": picture })),
        stream_output("text\n"),
    ]);
    let content = notebook_of(vec![
        code_cell_with_outputs("a", "x", outputs.clone()),
        markdown_cell("m", "text"),
        code_cell_with_outputs("b", "y", outputs),
    ]);
    let mut notebook = open_notebook(&content, cx).await;
    let started = svg_drawings_started();

    notebook.dispatch(DrawSvgOutputs);

    assert_eq!(svg_drawings_started() - started, 4);
    for cell in [0, 2] {
        assert_eq!(
            notebook.shown_outputs(cell),
            [
                DRAWN.to_string(),
                format!(
                    "A richer form of this output is not shown. It is kept in the file.\n{DRAWN}"
                ),
                "text".to_string(),
            ]
        );
    }

    // What is drawn already is not drawn again.
    notebook.dispatch(DrawSvgOutputs);
    assert_eq!(svg_drawings_started() - started, 4);
}

#[gpui::test]
async fn test_a_stored_svg_beside_another_picture_is_ignored(cx: &mut TestAppContext) {
    let picture = red_square();
    let started = svg_drawings_started();
    let mut notebook = open_notebook(
        &notebook_showing(json!([
            display(json!({ "image/png": png(3, 2), "image/svg+xml": picture })),
            // Also when that picture is too large to be drawn.
            display(json!({
                "image/png": png_header(20_000),
                "image/svg+xml": picture,
                "text/plain": ["<Figure>"],
            })),
        ])),
        cx,
    )
    .await;

    notebook.dispatch(DrawSvgOutputs);

    assert_eq!(
        notebook.pictures(),
        [
            Ok((3, 2)),
            Err(
                "A richer form of this output is not shown. It is kept in the file.\n<Figure>"
                    .to_string()
            ),
        ]
    );
    assert_eq!(svg_drawings_started() - started, 0);
}

#[gpui::test]
async fn test_a_live_svg_is_drawn_without_a_button(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "x")]), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    let started = svg_drawings_started();

    notebook.reply(
        &request,
        DisplayData::from(vec![
            MediaType::Svg(red_square()),
            MediaType::Plain("<Figure>".to_string()),
        ]),
    );

    assert_eq!(svg_drawings_started() - started, 1);
    assert_eq!(notebook.pictures(), [Ok((8, 8))]);
    notebook.draw_window();
    assert!(notebook.cx.debug_bounds("draw-svg").is_none());
}

#[gpui::test]
async fn test_a_refused_svg_says_why_in_one_way(cx: &mut TestAppContext) {
    let refused = [
        (
            svg(r#"width="8" height="8""#, r#"<pattern id="p"/>"#),
            "patterns are not drawn",
        ),
        (svg(r#"width="100000" height="8""#, ""), "it is too large"),
    ];
    let mut file_cx = cx.new_app();
    let mut from_file = open_notebook(
        &notebook_showing(json!(
            refused
                .iter()
                .flat_map(|(text, _)| [
                    svg_output(text),
                    display(json!({ "image/svg+xml": text, "text/plain": ["<Figure>"] })),
                ])
                .collect::<Vec<_>>()
        )),
        &mut file_cx,
    )
    .await;
    from_file.dispatch(DrawSvgOutputs);

    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "x")]), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    for (text, _) in &refused {
        for more in [None, Some(MediaType::Plain("<Figure>".to_string()))] {
            let forms = [MediaType::Svg(text.clone())].into_iter().chain(more);
            notebook.reply(&request, DisplayData::from(forms.collect::<Vec<_>>()));
        }
    }

    let expected: Vec<String> = refused
        .iter()
        .flat_map(|(_, reason)| {
            let line = format!("The picture is not shown: {reason}.");
            [line.clone(), format!("{line}\n<Figure>")]
        })
        .collect();
    assert_eq!(from_file.shown_outputs(0), expected);
    assert_eq!(notebook.shown_outputs(0), expected);
}

#[gpui::test]
async fn test_the_reason_for_a_refusal_is_cut(cx: &mut TestAppContext) {
    // The parser repeats the name, which has two bytes to a character.
    let name = "é".repeat(100_000);
    let broken = svg(r#"width="8" height="8""#, &format!("<{name}:g/>"));
    let mut notebook = open_notebook(&notebook_showing(json!([svg_output(&broken)])), cx).await;

    notebook.dispatch(DrawSvgOutputs);

    let shown = notebook.shown_outputs(0).concat();
    let reason = shown
        .strip_prefix("The picture is not shown: ")
        .and_then(|reason| reason.strip_suffix('.'))
        .unwrap_or_else(|| panic!("no reason: {}", shown.chars().take(300).collect::<String>()));
    assert_eq!(reason.chars().count(), 200);
}
