//! What an SVG would cost to draw is judged here without ever drawing one, so
//! that a check that is broken fails a test instead of using up the machine.

use anyhow::Result;
use base64::Engine as _;

use super::{Svg, expansion, inspect, markup};

fn inspected(text: &str) -> Result<Option<Svg>> {
    inspect(text, &())
}

fn svg(attributes: &str, content: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" {attributes}>{content}</svg>"#
    )
}

fn assert_too_large(text: &str) {
    match inspected(text) {
        Ok(None) => {}
        Ok(Some(_)) => panic!("accepted: {}", &text[..text.len().min(200)]),
        Err(error) => panic!("refused as broken, not as too large: {error:#}"),
    }
}

fn assert_not_drawn(text: &str) {
    assert!(
        inspected(text).is_err(),
        "accepted or only too large: {}",
        &text[..text.len().min(200)]
    );
}

fn assert_drawn(text: &str) {
    match inspected(text) {
        Ok(Some(_)) => {}
        Ok(None) => panic!("too large: {}", &text[..text.len().min(200)]),
        Err(error) => panic!("refused: {error:#}: {}", &text[..text.len().min(200)]),
    }
}

fn nested(open: &str, content: &str, levels: usize) -> String {
    format!("{}{content}{}", open.repeat(levels), "</g>".repeat(levels))
}

const PAGE: &str = r#"width="2800" height="2800""#;
const SMALL: &str = r#"width="100" height="100""#;
const HUGE_RECT: &str = r#"<rect x="-9999" y="-9999" width="30000" height="30000"/>"#;

#[test]
fn test_the_canvas_is_the_one_the_renderer_makes() {
    // The renderer reads neither as a length, and takes the view box instead.
    for size in [
        r#"width="4 " height="4 ""#,
        r#"width="&#160;4" height="&#160;4""#,
    ] {
        assert_too_large(&svg(&format!(r#"{size} viewBox="0 0 100000 100000""#), ""));
    }
}

#[test]
fn test_nested_layers_are_counted() {
    for open in [
        r#"<g opacity="0.9">"#,
        r#"<g style="mix-blend-mode:multiply">"#,
        r#"<g style="isolation:isolate">"#,
        r#"<g clip-path="url(#c)">"#,
    ] {
        let content = format!(
            r#"<defs><clipPath id="c"><rect width="30000" height="30000"/></clipPath></defs>{}"#,
            nested(open, HUGE_RECT, 100)
        );
        assert_too_large(&svg(PAGE, &content));
    }
    // No layer is over the limit by itself: what counts is all that are held
    // at once.
    let page = r#"width="2000" height="2000""#;
    let rect = r#"<rect width="2000" height="2000"/>"#;
    let layer = r#"<g opacity="0.9">"#;
    assert_drawn(&svg(page, &nested(layer, rect, 1)));
    assert_too_large(&svg(page, &nested(layer, rect, 8)));
    // Clip paths that are clipped in turn hold a layer each.
    let chain: String = (0..100)
        .map(|index| {
            format!(
                r#"<clipPath id="c{index}" clip-path="url(#c{})"><rect width="30000" height="30000"/></clipPath>"#,
                index + 1
            )
        })
        .collect();
    let content = format!(
        r#"<defs>{chain}<clipPath id="c100"><rect width="9" height="9"/></clipPath></defs><g clip-path="url(#c0)">{HUGE_RECT}</g>"#
    );
    assert_too_large(&svg(PAGE, &content));
}

#[test]
fn test_filters_masks_and_markers_are_not_drawn() {
    let primitives = [
        r#"<feTurbulence numOctaves="4000000000"/>"#,
        r#"<feMorphology radius="2000"/>"#,
        r#"<feGaussianBlur stdDeviation="3"/>"#,
    ];
    for primitive in primitives {
        assert_not_drawn(&svg(
            SMALL,
            &format!(
                r#"<filter id="f">{primitive}</filter><rect filter="url(#f)" width="9" height="9"/>"#
            ),
        ));
    }
    for content in [
        r#"<rect filter="blur(5)" width="9" height="9"/>"#,
        r#"<rect style="filter:drop-shadow(1 1 1)" width="9" height="9"/>"#,
        r#"<style>rect{filter:blur(5)}</style><rect width="9" height="9"/>"#,
        r#"<mask id="m"><rect width="9" height="9"/></mask><rect mask="url(#m)" width="9" height="9"/>"#,
        r#"<marker id="m" markerWidth="9" markerHeight="9"><rect width="9" height="9"/></marker><path marker-mid="url(#m)" d="M0 0L9 9L18 0"/>"#,
        r##"<text><textPath xlink:href="#p">along</textPath></text><path id="p" d="M0 0L9 9"/>"##,
    ] {
        assert_not_drawn(&svg(SMALL, content));
    }
}

/// `levels` groups, each drawing the one before it ten times.
fn fan_out(leaf: &str, levels: usize) -> String {
    let mut content = format!(r#"<defs><g id="g0">{leaf}</g>"#);
    for level in 1..=levels {
        let uses = format!(r##"<use xlink:href="#g{}"/>"##, level - 1).repeat(10);
        content.push_str(&format!(r#"<g id="g{level}">{uses}</g>"#));
    }
    format!(r##"{content}</defs><use xlink:href="#g{levels}"/>"##)
}

#[test]
fn test_what_use_draws_again_is_counted_before_it_is_made() {
    assert_too_large(&svg(SMALL, &fan_out(r#"<rect width="1" height="1"/>"#, 6)));
    // One long path, drawn many times.
    let path = format!(r#"<path d="M0 0{}"/>"#, "L1 1".repeat(5000));
    assert_too_large(&svg(SMALL, &fan_out(&path, 3)));
    // And a clip path, which is made again for each element that it clips.
    let clip = r#"<clipPath id="c" clipPathUnits="objectBoundingBox">"#.to_string()
        + &r#"<rect width="1" height="1"/>"#.repeat(1000)
        + "</clipPath>";
    let clipped = r#"<rect clip-path="url(#c)" width="9" height="9"/>"#.repeat(1000);
    assert_too_large(&svg(SMALL, &(clip + &clipped)));
}

/// What the references of an SVG make of it: `Some` within the limits. The
/// renderer, which a circle would send round until the stack is used up, never
/// sees the text.
fn expanded(content: &str) -> Result<Option<expansion::Expanded>> {
    let text = svg(SMALL, content);
    let document = roxmltree::Document::parse(&text)?;
    expansion::expand(document.root_element())
}

fn assert_expansion_refused(content: &str) {
    assert!(expanded(content).is_err(), "accepted: {content}");
}

fn assert_expands_too_far(content: &str) {
    match expanded(content) {
        Ok(None) => {}
        Ok(Some(_)) => panic!("accepted: {}", &content[..content.len().min(200)]),
        Err(error) => panic!("refused as broken, not as too large: {error:#}"),
    }
}

/// Three clip paths, each clipped by the next one.
fn clipped_in_a_circle(reference: impl Fn(&str) -> String) -> String {
    [("a", "b"), ("b", "c"), ("c", "a")]
        .map(|(id, next)| {
            format!(
                r#"<clipPath id="{id}" clip-path="{}"><rect width="9" height="9"/></clipPath>"#,
                reference(next)
            )
        })
        .concat()
}

#[test]
fn test_references_that_go_in_a_circle_are_not_drawn() {
    let uses = r##"<defs><g id="a"><use href="#b"/></g><g id="b"><use href="#c"/></g><g id="c"><use href="#a"/></g></defs><use href="#a"/>"##;
    let clips = clipped_in_a_circle(|id| format!("url(#{id})"));
    let inside = r#"<clipPath id="a"><rect clip-path="url(#b)" width="9" height="9"/></clipPath><clipPath id="b"><rect style="clip-path:url(#a)" width="9" height="9"/></clipPath>"#;
    let twice = r##"<rect id="a" width="1" height="1"/><rect id="a" width="1" height="1"/><use href="#a"/>"##;
    for content in [uses, &clips, inside, twice] {
        assert_expansion_refused(content);
    }
}

#[test]
fn test_gradients_that_go_in_a_circle_are_not_drawn() {
    // The renderer notices only a way back to where it started, here `a`.
    for (first, second) in [
        ("linearGradient", "linearGradient"),
        ("radialGradient", "linearGradient"),
        ("pattern", "pattern"),
    ] {
        assert_expansion_refused(&format!(
            r##"<{first} id="a" href="#b"/><{second} id="b" xlink:href="#c"/><{second} id="c" href="#b"/><rect width="9" height="9" fill="url(#a)"/>"##
        ));
    }
}

#[test]
fn test_references_are_read_as_the_renderer_reads_them() {
    let spellings: [fn(&str) -> String; 6] = [
        |id| format!("url(' #{id}')"),
        |id| format!("url(&quot; #{id} &quot;)"),
        |id| format!("url('#{id}&#160;')"),
        |id| format!("url('&#9;#{id}')"),
        |id| format!("&#10; url( #{id} ) "),
        |id| format!("url('#{id}'&#9;)"),
    ];
    for spelling in spellings {
        assert_expansion_refused(&clipped_in_a_circle(spelling));
    }
    // An address ends at a space and at nothing else.
    for blank in ["&#9;", "&#10;", "&#13;", "&#160;"] {
        let fan_out = fan_out(r#"<rect width="1" height="1"/>"#, 6);
        let blank_ids = (0..=6).fold(fan_out, |content, level| {
            content
                .replace(
                    &format!(r#"id="g{level}""#),
                    &format!(r#"id="g{level}{blank}""#),
                )
                .replace(
                    &format!(r##""#g{level}""##),
                    &format!(r##"" #g{level}{blank} ""##),
                )
        });
        assert_expands_too_far(&blank_ids);
    }
}

#[test]
fn test_a_reference_that_cannot_be_read_is_refused() {
    for content in [
        r#"<rect clip-path="url(#c" width="9" height="9"/>"#,
        r#"<rect clip-path="url(c)" width="9" height="9"/>"#,
        r#"<rect clip-path="url(#c) url(#d)" width="9" height="9"/>"#,
        r#"<rect clip-path="none url(#c)" width="9" height="9"/>"#,
        r#"<rect clip-path="url(other.svg#c)" width="9" height="9"/>"#,
        r#"<rect fill="url(#c) url(#d)" width="9" height="9"/>"#,
        r#"<rect style="stroke:url(#c) url(#d)" width="9" height="9"/>"#,
        r##"<use href="other.svg#a"/>"##,
        r##"<use xlink:href="#a b"/>"##,
        r##"<linearGradient id="a" href="b"/>"##,
    ] {
        assert_expansion_refused(content);
    }
    for content in [
        r#"<rect fill="url(#c) none" stroke="url('#d') red" width="9" height="9"/>"#,
        r#"<rect clip-path="none" fill="none" width="9" height="9"/>"#,
        r##"<a href="https://example.com/#a b"><rect width="9" height="9"/></a>"##,
    ] {
        assert!(
            matches!(expanded(content), Ok(Some(_))),
            "refused: {content}"
        );
    }
}

#[test]
fn test_what_references_nest_is_bounded() {
    let uses: String = (1..100)
        .map(|level| format!(r##"<g id="g{level}"><use href="#g{}"/></g>"##, level - 1))
        .collect();
    assert_expands_too_far(&format!(r#"<g id="g0"/>{uses}"#));
    let gradients: String = (1..200)
        .map(|level| {
            format!(
                r##"<linearGradient id="g{level}" href="#g{}"/>"##,
                level - 1
            )
        })
        .collect();
    assert_expands_too_far(&format!(r#"<linearGradient id="g0"/>{gradients}"#));
}

#[test]
fn test_what_each_copy_takes_from_elsewhere_is_counted() {
    // Every element looks for the stops that its parent's fill leads to.
    let gradients: String = (1..100)
        .map(|level| {
            format!(
                r##"<linearGradient id="g{level}" href="#g{}"/>"##,
                level - 1
            )
        })
        .collect();
    let rects = r#"<rect width="1" height="1"/>"#.repeat(30_000);
    assert_expands_too_far(&format!(
        r#"<linearGradient id="g0"/>{gradients}<g fill="url(#g99)">{rects}</g>"#
    ));
    // Short values, but many of them.
    let attributes: String = (0..200).map(|index| format!(r#" a{index}="1""#)).collect();
    let marks = format!("<rect{attributes}/>").repeat(100);
    let uses = r##"<use href="#marks"/>"##.repeat(200);
    assert_expands_too_far(&format!(r#"<g id="marks">{marks}</g>{uses}"#));
}

fn picture(width: u32, height: u32) -> String {
    let pixels = image::GrayImage::new(width, height);
    let mut bytes = Vec::new();
    pixels
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .expect("the picture is written");
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

#[test]
fn test_a_picture_is_counted_for_every_place_it_is_drawn() {
    let image = format!(
        r#"<image id="i" width="1" height="1" xlink:href="{}"/>"#,
        picture(2048, 1024)
    );
    assert_drawn(&svg(SMALL, &image));
    let places = r##"<use xlink:href="#i"/>"##.repeat(1000);
    assert_too_large(&svg(SMALL, &format!("<defs>{image}</defs>{places}")));
}

#[test]
fn test_the_time_that_drawing_takes_is_bounded() {
    let rects = r#"<rect width="2800" height="2800"/>"#.repeat(2000);
    assert_too_large(&svg(PAGE, &rects));
    let dashes = r#"<path fill="none" stroke="black" stroke-dasharray="0.01" d="M0 0L100000 0"/>"#
        .repeat(2000);
    assert_too_large(&svg(PAGE, &dashes));
}

#[test]
fn test_what_the_renderer_reads_over_and_over_is_bounded() {
    let long_list = format!(
        r#"<g stroke="black" stroke-dasharray="{}">{}</g>"#,
        "1 ".repeat(10_000),
        r#"<path d="M0 0L9 9"/>"#.repeat(10)
    );
    let many_rules = format!("<style>{}</style>", "rect{fill:red}".repeat(5_000));
    let deep_selector = format!(
        "<style>{}rect{{fill:red}}</style>{}",
        "g ".repeat(60),
        nested("<g>", r#"<rect width="1" height="1"/>"#, 100)
    );
    let hidden_reference = r#"<style>rect{clip-path:url(#c)}</style><clipPath id="c"><rect width="9" height="9"/></clipPath><rect width="9" height="9"/>"#;
    let many_stops = format!(
        r#"<linearGradient id="g">{}</linearGradient><g fill="url(#g)"><rect width="9" height="9"/></g>"#,
        r#"<stop offset="0"/>"#.repeat(1000)
    );
    let much_text = format!("<text>{}</text>", "a".repeat(200_000));
    for content in [
        long_list,
        many_rules,
        deep_selector,
        hidden_reference.to_string(),
        many_stops,
        much_text,
    ] {
        assert!(
            !matches!(inspected(&svg(SMALL, &content)), Ok(Some(_))),
            "accepted: {}",
            &content[..content.len().min(200)]
        );
    }
}

#[test]
fn test_a_long_value_is_too_large_wherever_it_is_written() {
    let long_list = "1 ".repeat(2_500);
    for content in [
        format!(r#"<g stroke-dasharray="{long_list}"/>"#),
        format!(r#"<g xlink:stroke-dasharray="{long_list}"/>"#),
        format!(r#"<g xml:stroke-dasharray="{long_list}"/>"#),
        format!(r#"<g xmlns:s="http://www.w3.org/2000/svg" s:stroke-dasharray="{long_list}"/>"#),
        format!(r#"<g xlink:points="{long_list}"/>"#),
        format!(r##"<a href="#{long_list}"/>"##),
        format!(r#"<g style="stroke-dasharray:{long_list}"/>"#),
        format!("<style>g{{stroke-dasharray:{long_list}}}</style>"),
    ] {
        assert_too_large(&svg(SMALL, &content));
    }
    for content in [
        format!(r#"<path d="M0 0L{long_list}"/>"#),
        format!(r#"<polyline points="{long_list}"/>"#),
    ] {
        assert_drawn(&svg(SMALL, &content));
    }
}

#[test]
fn test_a_value_is_counted_for_every_element_that_takes_it() {
    let list = "1 ".repeat(2_000);
    let paths = r#"<path d="M0 0L9 9"/>"#.repeat(5_000);
    for content in [
        format!("<style>*{{stroke-dasharray:{list}}}</style>{paths}"),
        format!(r#"<g stroke-dasharray="{list}">{paths}</g>"#),
        format!(r#"<g style="stroke-dasharray:{list}">{paths}</g>"#),
    ] {
        assert_too_large(&svg(SMALL, &content));
    }
}

#[test]
fn test_a_style_sheet_is_read_as_the_renderer_reads_it() {
    let nested_rect = nested("<g>", r#"<rect width="1" height="1"/>"#, 20);
    // The brace in the comment hides how many ancestors the selector names.
    for sheet in [
        "/*{*/x g g rect{fill:red}",
        "rect{fill:red/**/}",
        "rect + rect{fill:red}",
        "rect:first-child{fill:red}",
        "rect[width]{fill:red}",
        "rect{clip-path:url(' #c')}",
        "rect{fill:url(other.svg)}",
        "rect{marker:url(#c)}",
    ] {
        assert_not_drawn(&svg(SMALL, &format!("<style>{sheet}</style>{nested_rect}")));
    }
    // Every selector of a rule takes a copy of its declarations.
    let copies = format!(
        "<style>{}rect{{{}}}</style>{nested_rect}",
        "a,".repeat(600),
        "x:y;".repeat(600)
    );
    assert_too_large(&svg(SMALL, &copies));
    // The renderer reads no text but that of the element itself.
    let elsewhere = format!("<style>rect{{}}<g>{}</g></style>", "a ".repeat(10_000));
    assert_drawn(&svg(SMALL, &elsewhere));
}

#[test]
fn test_what_the_xml_parser_takes_is_bounded_before_it_runs() {
    let namespaces = |count: usize| -> String {
        (0..count)
            .map(|index| format!(r#"<g xmlns:p{index}="u"/>"#))
            .collect()
    };
    assert_drawn(&svg(SMALL, &namespaces(30)));
    assert_too_large(&svg(SMALL, &namespaces(31)));
    let attributes = |count: usize| -> String {
        let attributes: String = (0..count).map(|index| format!(r#" a{index}="""#)).collect();
        format!("<g{attributes}/>")
    };
    assert_drawn(&svg(SMALL, &attributes(256)));
    assert_too_large(&svg(SMALL, &attributes(257)));
}

/// Asks only the check that comes before any parser, because a parser would not
/// come back from what this is for.
fn is_affordable_to_parse(text: &str) -> bool {
    markup::is_affordable_to_parse(text).expect("it declares no entities")
}

#[test]
fn test_a_long_text_is_not_parsed() {
    let around = svg(SMALL, "").len();
    let of_length = |length: usize| svg(SMALL, &" ".repeat(length - around));
    assert!(is_affordable_to_parse(&of_length(8 * 1024 * 1024)));
    assert!(!is_affordable_to_parse(&of_length(8 * 1024 * 1024 + 1)));
}

#[test]
fn test_a_deep_text_is_not_parsed() {
    // The element around them is one more.
    assert!(is_affordable_to_parse(&svg(SMALL, &nested("<g>", "", 127))));
    assert!(!is_affordable_to_parse(&svg(
        SMALL,
        &nested("<g>", "", 128)
    )));
    let hidden = r#"<!-- <g> --><![CDATA[</g></g>]]><?a </g>?><g a="/>" b='</g>'>"#;
    let hidden = hidden.replace("</g>'", "'");
    assert!(!is_affordable_to_parse(&svg(
        SMALL,
        &nested(&hidden, "", 128)
    )));
}

#[test]
fn test_a_text_that_declares_entities_is_not_parsed() {
    for declaration in [
        r#"<!DOCTYPE svg [<!ENTITY a "aaaa">]>"#,
        r#"<!DOCTYPE svg SYSTEM ">" [<!ENTITY a "aaaa">]>"#,
        "<!-- --><!DOCTYPE svg\n[]>",
    ] {
        let text = format!("{declaration}{}", svg(SMALL, ""));
        assert!(
            markup::is_affordable_to_parse(&text).is_err(),
            "accepted: {declaration}"
        );
    }
}

/// A graph as graphviz writes one, with polygons for the heads of its arrows.
const GRAPHVIZ: &str = r##"<?xml version="1.0" encoding="UTF-8" standalone="no"?>
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN"
 "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<!-- Generated by graphviz version 9.0.0 -->
<!-- Title: G Pages: 1 -->
<svg width="89pt" height="116pt"
 viewBox="0.00 0.00 89.00 116.00" xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
<g id="graph0" class="graph" transform="scale(1 1) rotate(0) translate(4 112)">
<title>G</title>
<polygon fill="white" stroke="none" points="-4,4 -4,-112 85,-112 85,4 -4,4"/>
<!-- a -->
<g id="node1" class="node">
<title>a</title>
<g id="a_node1"><a xlink:href="https://example.com/a#top" xlink:title="first">
<ellipse fill="none" stroke="black" cx="27" cy="-90" rx="27" ry="18"/>
<text text-anchor="middle" x="27" y="-84.95" font-family="Times,serif" font-size="14.00">a</text>
</a></g>
</g>
<!-- b -->
<g id="node2" class="node">
<title>b</title>
<ellipse fill="none" stroke="black" cx="27" cy="-18" rx="27" ry="18"/>
<text text-anchor="middle" x="27" y="-12.95" font-family="Times,serif" font-size="14.00">b</text>
</g>
<!-- a&#45;&gt;b -->
<g id="edge1" class="edge">
<title>a&#45;&gt;b</title>
<path fill="none" stroke="black" d="M27,-71.7C27,-64.41 27,-55.73 27,-47.54"/>
<polygon fill="black" stroke="black" points="30.5,-47.62 27,-37.62 23.5,-47.62 30.5,-47.62"/>
<text text-anchor="middle" x="50" y="-48.95" font-family="Times,serif" font-size="14.00">an edge</text>
</g>
</g>
</svg>
"##;

#[test]
fn test_a_graph_like_graphviz_writes_is_drawn() {
    assert_drawn(GRAPHVIZ);
}

#[test]
fn test_an_ordinary_chart_is_within_the_limits() {
    let marks: String = (0..200)
        .map(|index| {
            format!(
                r#"<rect class="mark" x="{index}" y="10" width="3" height="90" opacity="0.7"/><text x="{index}" y="110" font-size="10">label {index}</text>"#
            )
        })
        .collect();
    assert_drawn(&svg(
        r#"width="800" height="600""#,
        &format!(
            r#"<style>.mark {{ fill: steelblue; }} g text {{ fill: black; }}</style><defs><clipPath id="c"><rect width="800" height="600"/></clipPath><linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="800" height="600" fill="url(#g)"/><g clip-path="url(#c)">{marks}</g>"#
        ),
    ));
}
