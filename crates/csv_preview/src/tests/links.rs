//! Cells that hold a web address.

use gpui::Point;

use super::*;

const SITE: &str = "https://example.com/a?b=1";
const SITES: &str = "site,note\nhttps://example.com/a?b=1,see https://example.com\n";
const TWO_SITES: &str = "n,url\n1,https://a.example\n2,https://b.example\n";

impl Preview {
    /// Presses on a link with the key that opens it held, and leaves the button down.
    fn press_link(&mut self, selector: &'static str) -> Point<Pixels> {
        let position = self
            .bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not on screen"))
            .center();
        self.cx.simulate_event(MouseDownEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::secondary_key(),
            click_count: 1,
            first_mouse: false,
        });
        settle(&mut self.cx);
        position
    }

    fn release_link(&mut self, position: Point<Pixels>) {
        self.cx.simulate_event(MouseUpEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::secondary_key(),
            click_count: 1,
        });
        settle(&mut self.cx);
    }

    fn open_link(&mut self, selector: &'static str) {
        let position = self.press_link(selector);
        self.release_link(position);
    }

    fn opened(&mut self) -> Option<String> {
        self.cx.opened_url()
    }
}

#[gpui::test]
async fn a_plain_click_on_a_link_only_selects_the_cell(cx: &mut TestAppContext) {
    let mut preview = open_preview("sites.csv", SITES, cx).await;
    assert!(
        !preview.on_screen("csv-link-0-1"),
        "text around it is no link"
    );

    preview.click("csv-link-0-0");

    assert_eq!(preview.opened(), None);
    assert_eq!(preview.copied().as_deref(), Some(SITE));
}

#[gpui::test]
async fn a_double_click_on_a_link_edits_the_cell_and_opens_nothing(cx: &mut TestAppContext) {
    let mut preview = open_preview("sites.csv", SITES, cx).await;

    preview.double_click("csv-link-0-0");

    assert_eq!(preview.opened(), None);
    assert!(preview.on_screen("csv-cell-editor"));
}

#[gpui::test]
async fn a_click_with_the_secondary_key_opens_the_link(cx: &mut TestAppContext) {
    let mut preview = open_preview("sites.csv", SITES, cx).await;

    preview.open_link("csv-link-0-0");

    assert_eq!(preview.opened().as_deref(), Some(SITE));
    assert_eq!(preview.copied().as_deref(), Some(SITE));
}

#[gpui::test]
async fn the_link_text_says_how_to_open_it(cx: &mut TestAppContext) {
    let mut preview = open_preview("sites.csv", SITES, cx).await;
    let position = preview
        .bounds("csv-link-0-0")
        .expect("the link is on screen")
        .center();

    preview
        .cx
        .simulate_mouse_move(position, None, Modifiers::default());
    preview
        .cx
        .executor()
        .advance_clock(Duration::from_millis(600));
    preview.cx.run_until_parked();

    assert!(preview.on_screen("csv-link-hint"));
}

#[gpui::test]
async fn nothing_opens_when_the_rows_re_sort_under_a_pressed_link(cx: &mut TestAppContext) {
    let mut preview = open_preview("sites.csv", TWO_SITES, cx).await;
    preview.click("csv-sort-0");

    let position = preview.press_link("csv-link-0-1");
    // The 1 that the pressed row is sorted by.
    preview.type_elsewhere(6..7, "3");
    preview.release_link(position);

    assert_eq!(preview.opened(), None);
}

#[gpui::test]
async fn nothing_opens_when_the_press_commits_an_edit_that_moves_the_row(cx: &mut TestAppContext) {
    let mut preview = open_preview("sites.csv", TWO_SITES, cx).await;
    preview.click("csv-sort-0");
    preview.click("csv-cell-0-0");
    preview.keys("enter");
    preview.input("9");

    let position = preview.press_link("csv-link-0-1");
    preview.release_link(position);

    assert_eq!(
        preview.text(),
        "n,url\n9,https://a.example\n2,https://b.example\n"
    );
    assert_eq!(preview.opened(), None);
}

#[gpui::test]
async fn nothing_opens_when_the_pressed_address_is_replaced_before_release(
    cx: &mut TestAppContext,
) {
    let mut preview = open_preview("sites.csv", TWO_SITES, cx).await;

    let position = preview.press_link("csv-link-0-1");
    // The "a" of the address under the pointer.
    preview.type_elsewhere(16..17, "c");
    preview.release_link(position);

    assert_eq!(preview.opened(), None);
}

#[gpui::test]
async fn a_change_to_another_row_leaves_a_pressed_link_to_open(cx: &mut TestAppContext) {
    let mut preview = open_preview("sites.csv", TWO_SITES, cx).await;

    let position = preview.press_link("csv-link-0-1");
    preview.type_elsewhere(26..27, "7");
    preview.release_link(position);

    assert_eq!(preview.opened().as_deref(), Some("https://a.example"));
}
