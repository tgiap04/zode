use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui::{
    ClipboardItem, CursorStyle, Entity, Focusable as _, Modifiers, MouseButton, Pixels, Point,
    RenderImage, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, point, px,
};
use headless_chromium::{Dialog, DialogKind, SelectMenu, SelectOption};
use workspace::Workspace;

use crate::{
    BrowserView,
    browser_view_tests::{add_tab, init_test, test_workspace},
    page_view::{PageEvent, fake::FakePageLog},
    painted_page::{PaintedEvent, cursor_style},
};

type Log = Rc<RefCell<FakePageLog>>;

async fn painted_tab(
    cx: &mut TestAppContext,
) -> (Log, Entity<BrowserView>, &mut VisualTestContext) {
    let log = init_test(cx, false);
    log.borrow_mut().painted = true;
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://a.test", cx);
    view.update_in(cx, |view, window, cx| window.focus(&view.page_focus, cx));
    cx.run_until_parked();
    (log, view, cx)
}

fn told(log: &Log) -> Vec<String> {
    std::mem::take(&mut log.borrow_mut().painted_calls)
}

fn send(view: &Entity<BrowserView>, event: PaintedEvent, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(PageEvent::Painted(event), window, cx)
    });
    cx.run_until_parked();
}

/// A place in the window that is `x`, `y` into the page.
fn in_page(view: &Entity<BrowserView>, x: f32, y: f32, cx: &VisualTestContext) -> Point<Pixels> {
    let page = view.read_with(cx, |view, _| view.page_bounds_now().unwrap());
    page.origin + point(px(x), px(y))
}

#[gpui::test]
async fn the_mouse_reaches_the_page_in_the_pages_own_pixels(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;
    view.update(cx, |view, cx| view.change_zoom(2., cx));
    cx.run_until_parked();
    let at = in_page(&view, 100., 40., cx);

    cx.simulate_mouse_move(at, None, Modifiers::default());
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    // A drag goes on over the toolbar.
    let above = in_page(&view, 100., -10., cx);
    cx.simulate_mouse_move(above, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(above, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(above, None, Modifiers::default());

    assert_eq!(
        told(&log),
        [
            "Move 50 20 None 0",
            "Down 50 20 Left 1",
            "Move 50 -5 Left 1",
            "Up 50 -5 Left 0",
        ]
    );
}

#[gpui::test]
async fn the_wheel_scrolls_the_page_and_with_control_zooms_it(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;
    let position = in_page(&view, 10., 10., cx);
    let turn = |modifiers| ScrollWheelEvent {
        position,
        delta: ScrollDelta::Lines(point(0., -3.)),
        modifiers,
        ..Default::default()
    };
    cx.simulate_mouse_move(position, None, Modifiers::default());
    told(&log);

    cx.simulate_event(turn(Modifiers::default()));
    assert_eq!(told(&log), ["wheel 0 120"]);

    cx.simulate_event(turn(Modifiers::control()));
    assert!(told(&log).is_empty());
    assert!(view.read_with(cx, |view, _| view.zoom) < 1.);
}

#[gpui::test]
async fn keys_are_typed_once_and_named_as_a_page_knows_them(cx: &mut TestAppContext) {
    let (log, _view, cx) = painted_tab(cx).await;
    let mut downs = |keys: &str| {
        cx.simulate_keystrokes(keys);
        let mut told = told(&log);
        told.retain(|call| !call.starts_with("up "));
        told
    };
    assert_eq!(downs("a"), [r#"down a Some("a")"#]);
    assert_eq!(downs("shift-a"), [r#"down A Some("A")"#]);
    assert_eq!(downs("space"), [r#"down   Some(" ")"#]);
    assert_eq!(downs("enter"), ["down Enter None"]);
    assert_eq!(downs("left"), ["down ArrowLeft None"]);
    assert_eq!(downs("ctrl-a"), ["down a None"]);
    assert_eq!(downs("f2"), ["down F2 None"]);
}

#[gpui::test]
async fn zodes_own_shortcuts_leave_a_page_the_keys_it_needs(cx: &mut TestAppContext) {
    let (log, _view, cx) = painted_tab(cx).await;
    cx.update(|_, cx| {
        let bindings = settings::KeymapFile::load_asset_allow_partial_failure(
            settings::DEFAULT_KEYMAP_PATH,
            cx,
        )
        .unwrap();
        cx.bind_keys(bindings);
    });
    for (keys, key) in [
        ("enter", "Enter"),
        ("tab", "Tab"),
        ("shift-tab", "Tab"),
        ("escape", "Escape"),
        ("up", "ArrowUp"),
        ("down", "ArrowDown"),
        ("pagedown", "PageDown"),
        ("home", "Home"),
        ("backspace", "Backspace"),
        ("delete", "Delete"),
        ("ctrl-a", "a"),
        ("ctrl-c", "c"),
        ("ctrl-v", "v"),
        ("ctrl-z", "z"),
        ("ctrl-left", "ArrowLeft"),
    ] {
        cx.simulate_keystrokes(keys);
        let told = told(&log);
        let down = format!("down {key} None");
        assert!(
            told.contains(&down),
            "{keys} did not reach the page: {told:?}"
        );
    }
}

#[gpui::test]
async fn keys_typed_in_a_panel_over_the_page_stay_there(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;
    view.update_in(cx, |view, window, cx| view.toggle_design_mode(window, cx));
    cx.run_until_parked();
    // The user picks with a press on the page, which the pick then follows.
    let at = in_page(&view, 10., 10., cx);
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    let picked = serde_json::json!({ "pick": { "id": 1, "tag": "button" } });
    let token = view.read_with(cx, |view, _| view.picking.clone().unwrap());
    let events = log.borrow().events.clone().unwrap();
    events.send(PageEvent::Design(format!("zode:design:{token}:{picked}")));
    cx.run_until_parked();
    told(&log);

    cx.simulate_input("make it red");
    cx.simulate_keystrokes("backspace escape");
    assert_eq!(told(&log), Vec::<String>::new());
    let note = view.read_with(cx, |view, cx| view.design_notes.read(cx).text_of(0, cx));
    assert_eq!(note, "make it red");
}

#[gpui::test]
async fn copy_cut_and_paste_go_through_the_systems_clipboard(cx: &mut TestAppContext) {
    let (log, _view, cx) = painted_tab(cx).await;
    // What the clipboard holds after the keys, and what the page was asked.
    let mut press = |keys: &str, copied: Option<&str>| {
        log.borrow_mut().copied = copied.map(str::to_string);
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        let asked = told(&log).into_iter().find(|call| call.starts_with("copy"));
        let held = cx.read_from_clipboard().and_then(|item| item.text());
        (held.unwrap_or_default(), asked)
    };
    let copy = Some("copy, cut false".to_string());
    let cut = Some("copy, cut true".to_string());
    assert_eq!(
        press("ctrl-c", Some("picked")),
        ("picked".into(), copy.clone())
    );
    // With nothing selected the clipboard keeps what it has.
    assert_eq!(press("ctrl-x", None), ("picked".into(), cut.clone()));
    assert_eq!(press("shift-delete", Some("cut")), ("cut".into(), cut));
    assert_eq!(press("ctrl-insert", Some("again")), ("again".into(), copy));

    cx.write_to_clipboard(ClipboardItem::new_string("line\nline".into()));
    for keys in ["ctrl-v", "ctrl-shift-v", "shift-insert"] {
        cx.simulate_keystrokes(keys);
        assert!(
            told(&log).contains(&"paste line\nline".to_string()),
            "{keys}"
        );
    }
}

fn picture() -> Arc<RenderImage> {
    let frame = image::Frame::new(image::RgbaImage::new(2, 2));
    Arc::new(RenderImage::new(vec![frame]))
}

#[gpui::test]
async fn the_newest_picture_is_drawn_and_the_page_that_gave_it_takes_it_along(
    cx: &mut TestAppContext,
) {
    let (log, view, cx) = painted_tab(cx).await;
    for _ in 0..2 {
        let newest = picture();
        log.borrow_mut().picture = Some(newest.clone());
        send(&view, PaintedEvent::NewPicture, cx);
        assert_eq!(
            view.read_with(cx, |view, _| view.painting.picture().cloned()),
            Some(newest)
        );
    }

    send(&view, PaintedEvent::Gone, cx);
    view.read_with(cx, |view, _| {
        assert!(view.painting.picture().is_none() && !view.has_live_page());
        assert!(view.error.is_some());
    });
    view.update_in(cx, |view, window, cx| view.reload(window, cx));
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.has_live_page() && view.error.is_none()));
    assert_eq!(log.borrow().created, ["https://a.test", "https://a.test"]);
}

fn dialog(kind: DialogKind) -> PaintedEvent {
    PaintedEvent::Dialog(Dialog {
        url: "https://a.test".into(),
        kind,
        message: "Name?".into(),
        default_text: "me".into(),
    })
}

#[gpui::test]
async fn a_late_copy_leaves_what_the_user_copied_since(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;
    log.borrow_mut().answers_copies_late = true;
    let answer = |answer: anyhow::Result<Option<String>>, cx: &mut VisualTestContext| {
        let waiting = log.borrow_mut().unanswered_copies.remove(0);
        waiting.send(answer).unwrap();
        cx.run_until_parked();
        cx.read_from_clipboard().and_then(|item| item.text())
    };
    cx.write_to_clipboard(ClipboardItem::new_string("old".into()));

    // The second asks before the first has answered.
    cx.simulate_keystrokes("ctrl-x ctrl-c");
    assert_eq!(answer(Ok(Some("cut".into())), cx).as_deref(), Some("cut"));
    assert_eq!(answer(Ok(Some("next".into())), cx).as_deref(), Some("next"));

    cx.simulate_keystrokes("ctrl-c");
    cx.write_to_clipboard(ClipboardItem::new_string("from elsewhere".into()));
    let kept = answer(Ok(Some("rm -rf".into())), cx);
    assert_eq!(kept.as_deref(), Some("from elsewhere"));

    cx.simulate_keystrokes("ctrl-x");
    answer(Err(anyhow::anyhow!("Too much to cut.")), cx);
    let notice = view.read_with(cx, |view, _| view.notice.clone());
    assert_eq!(notice.unwrap(), "Too much to cut.");

    view.update_in(cx, |view, window, cx| {
        let event = gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("ctrl-x").unwrap(),
            is_held: true,
            prefer_character_input: false,
        };
        view.key_down(&event, window, cx)
    });
    assert!(log.borrow().unanswered_copies.is_empty(), "a key held down");
}

#[gpui::test]
async fn what_the_page_could_not_do_is_said_in_the_tab(cx: &mut TestAppContext) {
    let (_log, view, cx) = painted_tab(cx).await;
    send(&view, PaintedEvent::Failed("Not cleared.".into()), cx);
    let notice = view.read_with(cx, |view, _| view.notice.clone());
    assert_eq!(notice.unwrap(), "Not cleared.");
}

#[gpui::test]
async fn what_was_said_of_a_page_goes_when_the_page_does(cx: &mut TestAppContext) {
    let (_log, view, cx) = painted_tab(cx).await;
    send(
        &view,
        PaintedEvent::Failed("The tab closes when the file is saved.".into()),
        cx,
    );
    assert!(view.read_with(cx, |view, _| view.notice.is_some()));

    send(&view, PaintedEvent::Gone, cx);
    assert_eq!(view.read_with(cx, |view, _| view.notice.clone()), None);
}

/// One click opens one window, and a page can ask for files as often as it
/// likes. A field that asks while the user is choosing gets none, and its page
/// view is told so: it has one field asking at a time, and would wait for
/// this one. The platform of tests has no dialog: asking it for one fails the
/// test.
#[gpui::test]
async fn a_page_is_asked_for_files_by_one_dialog_at_a_time(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;
    view.update(cx, |view, _| {
        view.painting.choosing_files = Some(gpui::Task::ready(()))
    });
    told(&log);

    for id in [2, 3] {
        let asked = PaintedEvent::FileChooser {
            id,
            multiple: false,
        };
        send(&view, asked, cx);
    }

    assert_eq!(told(&log), ["files of 2: 0", "files of 3: 0"]);
    assert!(view.read_with(cx, |view, _| view.painting.choosing_files.is_some()));

    // However the dialog ends, its field is answered and the next may ask.
    let endings = [
        Ok(None),
        Err(anyhow::anyhow!("no dialog")),
        Ok(Some(vec![std::path::PathBuf::from("a.txt")])),
    ];
    for (id, ending) in (4..).zip(endings) {
        view.update(cx, |view, cx| {
            view.painting.choosing_files = Some(gpui::Task::ready(()));
            view.files_chosen(id, ending, cx);
            assert!(view.painting.choosing_files.is_none());
        });
    }
    assert_eq!(
        told(&log),
        ["files of 4: 0", "files of 5: 0", "files of 6: 1"]
    );
    let said = view.read_with(cx, |view, _| view.notice.clone());
    assert!(said.unwrap().contains("no dialog"));
    view.update(cx, |view, _| {
        view.painting.choosing_files = Some(gpui::Task::ready(()))
    });

    // A dialog asked for a page that is gone is none of the next page's.
    send(&view, PaintedEvent::Gone, cx);
    assert!(view.read_with(cx, |view, _| view.painting.choosing_files.is_none()));
}

#[gpui::test]
async fn a_page_that_closes_itself_takes_its_tab_along(cx: &mut TestAppContext) {
    let (_log, view, cx) = painted_tab(cx).await;
    let workspace = cx
        .update(|window, cx| Workspace::for_window(window, cx))
        .unwrap();
    let tabs = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<BrowserView>(cx).count()
        })
    };
    assert_eq!(tabs(cx), 1);
    send(&view, PaintedEvent::Closed, cx);
    assert_eq!(tabs(cx), 0);
}

#[gpui::test]
async fn a_pages_question_is_answered_in_the_tab(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;

    send(&view, dialog(DialogKind::Prompt), cx);
    // The field has the keyboard, so what is typed is not for the page. It
    // takes the place of the answer suggested.
    cx.simulate_input("you");
    cx.dispatch_action(menu::Confirm);
    assert_eq!(told(&log), [r#"dialog true Some("you")"#]);
    view.update_in(cx, |view, window, _| {
        assert!(view.page_focus.is_focused(window));
        assert!(view.painting.dialog().is_none());
    });

    send(&view, dialog(DialogKind::Confirm), cx);
    view.update_in(cx, |view, window, cx| view.answer_dialog(false, window, cx));
    assert_eq!(told(&log), ["dialog false None"]);
    view.update_in(cx, |view, window, cx| view.answer_dialog(true, window, cx));
    assert!(told(&log).is_empty(), "a question is answered once");
}

#[gpui::test]
async fn what_a_page_asked_goes_when_the_page_does(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;
    send(&view, dialog(DialogKind::Prompt), cx);
    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(PageEvent::LoadStarted, window, cx);
        assert!(view.painting.dialog().is_none());
        assert!(view.page_focus.is_focused(window));
    });
    send(&view, select(), cx);
    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(PageEvent::LoadStarted, window, cx);
        assert!(view.painting.select().is_none());
        assert!(view.page_focus.is_focused(window));
    });
    send(&view, dialog(DialogKind::BeforeUnload), cx);
    view.update_in(cx, |view, window, cx| {
        view.handle_page_event(PageEvent::LoadStarted, window, cx);
        assert!(view.painting.dialog().is_some());
    });
    assert!(told(&log).is_empty());
}

fn select() -> PaintedEvent {
    let option = |label: &str, group: Option<&str>| SelectOption {
        label: label.into(),
        disabled: false,
        group: group.map(str::to_string),
    };
    PaintedEvent::Select(SelectMenu {
        options: vec![
            option("None", None),
            option("Hanoi", Some("Vietnam")),
            option("Tokyo", Some("Japan")),
        ],
        selected: Some(0),
        x: 10.,
        y: 10.,
        width: 80.,
        height: 20.,
    })
}

#[gpui::test]
async fn a_select_is_picked_from_in_a_menu_of_zodes(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;

    send(&view, select(), cx);
    let menu = view.read_with(cx, |view, _| view.painting.select().cloned().unwrap());
    menu.update_in(cx, |menu, window, cx| {
        assert!(menu.focus_handle(cx).is_focused(window));
        menu.select_last(window, cx);
        menu.confirm(&menu::Confirm, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(told(&log), ["option Some(2)"]);
    view.update_in(cx, |view, window, _| {
        assert!(view.painting.select().is_none());
        assert!(view.page_focus.is_focused(window));
    });

    send(&view, select(), cx);
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert_eq!(told(&log), ["option None"]);
}

#[test]
fn a_page_picks_the_pointer_over_it() {
    assert_eq!(cursor_style("pointer"), CursorStyle::PointingHand);
    assert_eq!(cursor_style("text"), CursorStyle::IBeam);
    assert_eq!(cursor_style("url(hand.png), auto"), CursorStyle::Arrow);
}

#[gpui::test]
async fn a_word_being_composed_is_shown_and_then_replaced(cx: &mut TestAppContext) {
    let (log, view, cx) = painted_tab(cx).await;
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    view.update_in(cx, |view, window, cx| {
        let mut typed = view.typed_text(cx);
        cx.defer_in(window, move |_, window, cx| {
            window.defer(cx, move |window, cx| {
                use gpui::InputHandler as _;
                typed.replace_and_mark_text_in_range(None, "tie", None, window, cx);
                typed.replace_and_mark_text_in_range(None, "tiế", None, window, cx);
                assert_eq!(typed.marked_text_range(window, cx), Some(0..3));
                typed.replace_text_in_range(None, "tiếng ", window, cx);
                assert_eq!(typed.marked_text_range(window, cx), None);
                // What an input method does to give a word up.
                typed.replace_and_mark_text_in_range(None, "x", None, window, cx);
                typed.replace_text_in_range(Some(0..1), "", window, cx);
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(
        told(&log),
        [
            "composing tie",
            "composing tiế",
            "text tiếng ",
            "composing x",
            "composing "
        ]
    );
}

#[gpui::test]
async fn a_page_with_a_view_of_its_own_is_not_drawn(cx: &mut TestAppContext) {
    let log = init_test(cx, false);
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://a.test", cx);
    let at = in_page(&view, 10., 10., cx);
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    cx.simulate_keystrokes("a");
    assert!(told(&log).is_empty());
}
