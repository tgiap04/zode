use super::*;
use crate::{
    browser_view_tests::{add_tab, init_test, test_workspace},
    page_view::{PageEvent, ScreenshotArea, fake::FakePageLog},
};
use agent_ui::AgentView;
use fs::FakeFs;
use gpui::{TestAppContext, VisualTestContext};
use std::{cell::RefCell, rc::Rc};

type Log = Rc<RefCell<FakePageLog>>;

async fn picking(
    cx: &mut TestAppContext,
) -> (
    Log,
    Entity<Workspace>,
    Entity<BrowserView>,
    Arc<FakeFs>,
    &mut VisualTestContext,
) {
    let log = init_test(cx, false);
    let fs = FakeFs::new(cx.executor());
    cx.update(|cx| <dyn Fs>::set_global(fs.clone(), cx));
    let (workspace, cx) = test_workspace(cx).await;
    let tab = add_tab(&workspace, "https://a.test/shop?token=secret", cx);
    toggle(&tab, cx);
    (log, workspace, tab, fs, cx)
}

fn toggle(tab: &Entity<BrowserView>, cx: &mut VisualTestContext) {
    tab.update_in(cx, |tab, window, cx| tab.toggle_design_mode(window, cx));
    cx.run_until_parked();
}

/// The commands the page's picker was given, in order.
fn commands(log: &Log) -> Vec<String> {
    log.borrow()
        .scripts
        .iter()
        .filter_map(|script| {
            let (_, given) = script.rsplit_once("\n)(\"")?;
            given.split('"').next().map(str::to_string)
        })
        .collect()
}

fn say(log: &Log, tab: &Entity<BrowserView>, body: serde_json::Value, cx: &mut VisualTestContext) {
    let token = tab.read_with(cx, |tab, _| tab.picking.clone());
    say_as(log, &token.unwrap_or_default(), body, cx);
}

fn say_as(log: &Log, token: &str, body: serde_json::Value, cx: &mut VisualTestContext) {
    let events = log.borrow().events.clone().expect("a page was made");
    events.send(PageEvent::Design(format!("zode:design:{token}:{body}")));
    cx.run_until_parked();
}

fn element(id: u32) -> serde_json::Value {
    serde_json::json!({ "pick": {
        "id": id, "tag": "button", "name": "Buy", "selector": "#buy",
        "picture": { "x": 4, "y": 8, "width": 60, "height": 40 },
    } })
}

fn queue_picture(log: &Log) {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(60, 40)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    log.borrow_mut()
        .screenshot_replies
        .push_back(png.into_inner());
}

fn notes<R>(
    tab: &Entity<BrowserView>,
    cx: &mut VisualTestContext,
    read: impl FnOnce(&DesignNotes, &App) -> R,
) -> R {
    tab.read_with(cx, |tab, cx| read(tab.design_notes.read(cx), cx))
}

fn write(tab: &Entity<BrowserView>, index: usize, text: &str, cx: &mut VisualTestContext) {
    let editor = notes(tab, cx, |notes, _| notes.notes[index].text.clone());
    editor.update_in(cx, |editor, window, cx| editor.set_text(text, window, cx));
}

#[gpui::test]
async fn a_pick_becomes_a_note_with_a_picture(cx: &mut TestAppContext) {
    let (log, _workspace, tab, fs, cx) = picking(cx).await;
    assert_eq!(commands(&log), ["start"]);
    queue_picture(&log);

    say(&log, &tab, element(7), cx);

    assert_eq!(
        log.borrow().screenshots,
        [ScreenshotArea::Rectangle {
            x: 4.,
            y: 8.,
            width: 60.,
            height: 40.
        }]
    );
    assert_eq!(
        commands(&log),
        ["start", "marks"],
        "the page can be picked from again once the picture is taken"
    );
    let (path, url, editor) = notes(&tab, cx, |notes, _| {
        let note = &notes.notes[0];
        (
            note.picture.as_ref().map(|picture| picture.path.clone()),
            note.element.url.clone(),
            note.text.clone(),
        )
    });
    assert_eq!(url, "https://a.test/shop", "as the webview gives it, plain");
    assert!(fs.is_file(&path.expect("the picture was kept")).await);
    assert!(
        cx.update(|window, cx| editor.focus_handle(cx).is_focused(window)),
        "the note can be written at once"
    );
}

#[gpui::test]
async fn a_picture_that_never_comes_leaves_a_note_without_one(cx: &mut TestAppContext) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;

    say(&log, &tab, element(7), cx);
    assert_eq!(commands(&log), ["start"], "the picture is still awaited");
    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();

    assert_eq!(commands(&log), ["start", "marks"]);
    assert!(notes(&tab, cx, |notes, _| notes.notes[0].picture.is_none()));
}

#[gpui::test]
async fn only_the_picker_that_was_started_is_listened_to(cx: &mut TestAppContext) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;
    let token = tab.read_with(cx, |tab, _| tab.picking.clone()).unwrap();

    say_as(&log, "someone-else", element(1), cx);
    say_as(&log, &token, serde_json::json!({ "pick": "text" }), cx);
    assert_eq!(notes(&tab, cx, |notes, _| notes.count()), 0);

    toggle(&tab, cx);
    assert_eq!(commands(&log), ["start", "stop"]);
    say_as(&log, &token, element(1), cx);
    say_as(&log, "", element(1), cx);
    assert_eq!(notes(&tab, cx, |notes, _| notes.count()), 0);
}

#[gpui::test]
async fn escape_leaves_and_an_empty_panel_goes_with_it(cx: &mut TestAppContext) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;
    let open = |cx: &mut VisualTestContext| {
        cx.debug_bounds("browser-devtools-panel-Design Notes")
            .is_some()
    };
    assert!(open(cx));

    say(&log, &tab, serde_json::json!({ "leave": true }), cx);
    assert!(!open(cx) && tab.read_with(cx, |tab, _| tab.picking.is_none()));

    toggle(&tab, cx);
    say(&log, &tab, element(1), cx);
    say(&log, &tab, serde_json::json!({ "leave": true }), cx);
    assert!(open(cx), "its notes are still to be sent");

    toggle(&tab, cx);
    tab.update(cx, |tab, cx| tab.close_devtools_panel(PanelKind::Notes, cx));
    cx.run_until_parked();
    assert!(tab.read_with(cx, |tab, _| tab.picking.is_none()));
    assert_eq!(notes(&tab, cx, |notes, _| notes.count()), 1);
}

#[gpui::test]
async fn a_note_gone_before_its_picture_leaves_none_behind(cx: &mut TestAppContext) {
    let (log, _workspace, tab, fs, cx) = picking(cx).await;
    say(&log, &tab, element(7), cx);
    let design = tab.read_with(cx, |tab, _| tab.design_notes.clone());
    design.update(cx, |notes, cx| notes.forget(&[7], cx));
    queue_picture(&log);
    let (waiting, picture) = {
        let mut log = log.borrow_mut();
        let picture = log.screenshot_replies.pop_front().unwrap();
        (log.unanswered_screenshots.remove(0), picture)
    };
    waiting.send(Ok(picture)).unwrap();
    cx.run_until_parked();

    let left = fs.files();
    assert!(
        !left
            .iter()
            .any(|file| file.extension().is_some_and(|kind| kind == "png")),
        "{left:?}"
    );
}

#[gpui::test]
async fn a_page_that_closes_itself_leaves_the_notes_about_it(cx: &mut TestAppContext) {
    let (log, workspace, tab, _fs, cx) = picking(cx).await;
    say(&log, &tab, element(7), cx);
    tab.update(cx, |tab, cx| tab.page_closed(cx));
    cx.run_until_parked();
    let tabs = workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<BrowserView>(cx).count()
    });
    assert_eq!(tabs, 1);
    assert_eq!(notes(&tab, cx, |notes, _| notes.count()), 1);
}

#[gpui::test]
async fn notes_stay_when_the_page_goes_and_the_next_one_can_be_picked_from(
    cx: &mut TestAppContext,
) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;
    say(&log, &tab, element(1), cx);
    let before = commands(&log).len();
    let events = log.borrow().events.clone().unwrap();

    events.send(PageEvent::LoadStarted);
    events.send(PageEvent::UrlChanged("https://a.test/cart".into()));
    events.send(PageEvent::LoadFinished);
    cx.run_until_parked();

    assert_eq!(commands(&log)[before..], ["start"]);
    say(&log, &tab, element(2), cx);
    let urls = notes(&tab, cx, |notes, _| {
        let urls = notes.notes.iter().map(|note| note.element.url.clone());
        urls.collect::<Vec<_>>()
    });
    assert_eq!(urls, ["https://a.test/shop", "https://a.test/cart"]);

    toggle(&tab, cx);
    let before = commands(&log).len();
    events.send(PageEvent::LoadFinished);
    cx.run_until_parked();
    assert_eq!(commands(&log).len(), before, "off, a page is left alone");
}

#[gpui::test]
async fn there_is_an_end_to_how_many_notes_are_taken(cx: &mut TestAppContext) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;
    for id in 0..MAX_NOTES as u32 + 1 {
        queue_picture(&log);
        say(&log, &tab, element(id), cx);
    }
    assert_eq!(notes(&tab, cx, |notes, _| notes.count()), MAX_NOTES);
    assert_eq!(log.borrow().screenshots.len(), MAX_NOTES);
}

#[gpui::test]
async fn removing_a_note_numbers_the_rest_anew_on_the_page(cx: &mut TestAppContext) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;
    for id in [5, 6] {
        queue_picture(&log);
        say(&log, &tab, element(id), cx);
    }
    let design = tab.read_with(cx, |tab, _| tab.design_notes.clone());

    design.update(cx, |notes, cx| notes.forget(&[5], cx));
    cx.run_until_parked();

    let script = log.borrow().scripts.last().cloned().unwrap();
    assert!(
        script.contains("[[6,1]]"),
        "{}",
        &script[script.len() - 200..]
    );
}

#[gpui::test]
async fn a_page_cannot_take_the_keyboard_with_picks_of_its_own(cx: &mut TestAppContext) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;
    say(&log, &tab, element(1), cx);
    let first = notes(&tab, cx, |notes, _| notes.notes[0].text.clone());
    assert!(cx.update(|window, cx| first.focus_handle(cx).is_focused(window)));

    say(&log, &tab, element(2), cx);
    assert_eq!(notes(&tab, cx, |notes, _| notes.count()), 2);
    assert!(
        cx.update(|window, cx| first.focus_handle(cx).is_focused(window)),
        "the first note is still being written"
    );
}

/// Where the tab sees the presses a page gets, a pick has the keyboard only
/// right after one. A page's script can have the picker say that something was
/// picked, and what the user types next would go to an agent in the note.
#[gpui::test]
async fn a_note_takes_the_keyboard_only_after_a_press_the_tab_saw(cx: &mut TestAppContext) {
    use crate::painted_page::PICK_AFTER_PRESS;
    use gpui::{Modifiers, MouseButton};

    let log = init_test(cx, false);
    log.borrow_mut().painted = true;
    let fs = FakeFs::new(cx.executor());
    cx.update(|cx| <dyn Fs>::set_global(fs.clone(), cx));
    let (workspace, cx) = test_workspace(cx).await;
    let tab = add_tab(&workspace, "https://a.test/", cx);
    toggle(&tab, cx);
    let writing = |index: usize, cx: &mut VisualTestContext| {
        let text = notes(&tab, cx, |notes, _| notes.notes[index].text.clone());
        cx.update(|window, cx| text.focus_handle(cx).is_focused(window))
    };
    let press = |cx: &mut VisualTestContext| {
        let page = tab.read_with(cx, |tab, _| tab.page_bounds_now().unwrap());
        cx.simulate_mouse_down(page.center(), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(page.center(), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
    };
    let to_the_page = |cx: &mut VisualTestContext| {
        tab.update_in(cx, |tab, window, cx| window.focus(&tab.page_focus, cx));
        cx.run_until_parked();
    };

    to_the_page(cx);
    say(&log, &tab, element(1), cx);
    assert!(!writing(0, cx), "no press came before it");

    press(cx);
    say(&log, &tab, element(2), cx);
    assert!(writing(1, cx), "the user picked it");

    to_the_page(cx);
    say(&log, &tab, element(3), cx);
    assert!(!writing(2, cx), "one press is one pick");

    press(cx);
    cx.executor()
        .advance_clock(PICK_AFTER_PRESS + Duration::from_millis(1));
    say(&log, &tab, element(4), cx);
    assert!(!writing(3, cx), "that press was for something else");
}

#[gpui::test]
async fn a_note_is_not_sent_before_its_picture_is_there(cx: &mut TestAppContext) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;
    say(&log, &tab, element(1), cx);
    assert!(notes(&tab, cx, |notes, _| notes.awaits_picture()));
    cx.executor().advance_clock(PICTURE_WITHIN);
    cx.run_until_parked();
    assert!(!notes(&tab, cx, |notes, _| notes.awaits_picture()));
}

/// The notes are the user's work: they go only once an agent's input has them.
#[gpui::test]
async fn notes_go_only_once_the_agent_has_them(cx: &mut TestAppContext) {
    use terminal::terminal_settings::{AlternateScroll, CursorShape};

    let (log, workspace, tab, _fs, cx) = picking(cx).await;
    queue_picture(&log);
    say(&log, &tab, element(1), cx);
    write(&tab, 0, "make it green", cx);
    let design = tab.read_with(cx, |tab, _| tab.design_notes.clone());
    let send = |cx: &mut VisualTestContext| {
        design.update_in(cx, |notes, window, cx| notes.send(window, cx));
        cx.run_until_parked();
    };

    send(cx);
    assert_eq!(
        notes(&tab, cx, |notes, _| notes.count()),
        1,
        "no agent: kept"
    );
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.notification_ids().len()),
        1,
        "and said so"
    );

    let agent = workspace.update_in(cx, |workspace, window, cx| {
        let project = workspace.project().clone();
        let weak_workspace = workspace.weak_handle();
        let agent = cx.new(|cx| {
            AgentView::test_new(
                project::AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                zode_actions::agent::AgentViewMode::Terminal,
                project,
                weak_workspace,
                agent_ui::SessionOrigin::new(agent_ui::SessionIntent::Untracked, None),
                cx,
            )
        });
        workspace.add_item_to_active_pane(Box::new(agent.clone()), None, true, window, cx);
        agent
    });
    agent.update(cx, |agent, cx| agent.simulate_cli_alive(true, cx));
    send(cx);
    assert_eq!(
        notes(&tab, cx, |notes, _| (notes.count(), notes.sending)),
        (1, false),
        "the input did not take them: kept, to be sent again"
    );

    let terminal_view = workspace.update_in(cx, |workspace, window, cx| {
        let project = workspace.project().downgrade();
        let weak_workspace = workspace.weak_handle();
        cx.new(|cx| {
            let terminal = cx.new(|cx| {
                terminal::TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    util::paths::PathStyle::local(),
                )
                .expect("a display-only terminal needs nothing from the system")
                .subscribe(cx)
            });
            terminal_view::TerminalView::new(terminal, weak_workspace, None, project, window, cx)
        })
    });
    agent.update(cx, |agent, cx| agent.simulate_terminal(terminal_view, cx));
    cx.run_until_parked();
    let terminal = agent.read_with(cx, |agent, cx| {
        agent.terminal().unwrap().read(cx).terminal().clone()
    });
    let show = |screen: &str, cx: &mut VisualTestContext| {
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(format!("\x1b[2J\x1b[H{screen}").as_bytes(), cx)
        });
        cx.run_until_parked();
    };
    let typed =
        |cx: &mut VisualTestContext| terminal.update(cx, |terminal, _| terminal.take_input_log());
    send(cx);
    assert_eq!(
        notes(&tab, cx, |notes, _| notes.count()),
        1,
        "a CLI that is still starting drops what is typed at it"
    );
    show(
        "\x1b[?2004hTrust this folder?\n\u{276f} 1. Yes\n  2. No",
        cx,
    );
    send(cx);
    assert_eq!(
        notes(&tab, cx, |notes, _| notes.count()),
        1,
        "they would have chosen from what it asks"
    );
    assert!(typed(cx).is_empty(), "and nothing was typed at it");
    show("> ", cx);
    agent.update(cx, |agent, cx| agent.simulate_approval(true, cx));
    send(cx);
    assert_eq!(
        notes(&tab, cx, |notes, _| notes.count()),
        1,
        "they would have answered what the agent asks"
    );
    assert!(typed(cx).is_empty());
    agent.update(cx, |agent, cx| agent.simulate_approval(false, cx));
    send(cx);
    assert_eq!(notes(&tab, cx, |notes, _| notes.count()), 0, "it has them");
    assert!(!typed(cx).is_empty());

    queue_picture(&log);
    say(&log, &tab, element(2), cx);
    design.update_in(cx, |notes, window, cx| {
        notes.send(window, cx);
        let all = notes.ids();
        notes.forget(&all, cx);
    });
    cx.run_until_parked();
    assert!(
        typed(cx).is_empty(),
        "with every note removed meanwhile there is nothing to ask for"
    );
    assert!(!notes(&tab, cx, |notes, _| notes.sending));
}

#[gpui::test]
async fn copied_notes_name_their_pictures(cx: &mut TestAppContext) {
    let (log, _workspace, tab, _fs, cx) = picking(cx).await;
    queue_picture(&log);
    say(&log, &tab, element(1), cx);
    write(&tab, 0, "make it green", cx);
    let design = tab.read_with(cx, |tab, _| tab.design_notes.clone());

    design.update(cx, |notes, cx| notes.copy(cx));

    let copied = cx
        .update(|_, cx| cx.read_from_clipboard())
        .and_then(|item| item.text())
        .unwrap();
    let path = notes(&tab, cx, |notes, _| {
        notes.notes[0].picture.as_ref().unwrap().path.clone()
    });
    assert!(copied.contains("1. make it green\n"), "{copied}");
    assert!(
        copied.contains(&format!("Picture: {}\n", path.display())),
        "{copied}"
    );
}

#[gpui::test]
async fn a_toolbar_button_acts_on_its_own_tab_whatever_holds_the_keyboard(cx: &mut TestAppContext) {
    init_test(cx, false);
    let fs = FakeFs::new(cx.executor());
    cx.update(|cx| <dyn Fs>::set_global(fs.clone(), cx));
    let (workspace, cx) = test_workspace(cx).await;
    let left = add_tab(&workspace, "https://a.test/", cx);
    let right = workspace.update_in(cx, |workspace, window, cx| {
        let pane = workspace.active_pane().clone();
        let beside = workspace.split_pane(pane, workspace::SplitDirection::Right, window, cx);
        let right = cx.new(|cx| BrowserView::new("https://b.test/".into(), 1.0, window, cx));
        workspace.add_item(
            beside,
            Box::new(right.clone()),
            None,
            false,
            false,
            window,
            cx,
        );
        right
    });
    cx.run_until_parked();
    // As after a click in the first tab's page, where an agent's tab opens beside.
    left.update_in(cx, |tab, window, cx| window.focus(&tab.page_focus, cx));
    cx.run_until_parked();

    // Each tab draws the button, and the tab beside is drawn last.
    let button = cx
        .debug_bounds("browser-design-mode-button")
        .expect("the button");
    let window_width = cx.update(|window, _| window.viewport_size().width);
    assert!(
        button.center().x > window_width / 2.,
        "the button of the tab beside"
    );
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let picking = |tab: &Entity<BrowserView>, cx: &mut VisualTestContext| {
        tab.read_with(cx, |tab, _| tab.picking.is_some())
    };
    assert!(picking(&right, cx), "the tab whose button it is");
    assert!(!picking(&left, cx), "not the one the keyboard is in");
}

use super::picture_drawing::{INK, PictureDrawing};
use gpui::{Modifiers, MouseButton, Pixels, Point, point};

/// A picked element whose picture is white, ready to be drawn on.
async fn with_a_picture(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<BrowserView>,
    Arc<FakeFs>,
    &mut VisualTestContext,
) {
    let (log, workspace, tab, fs, cx) = picking(cx).await;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(60, 40, image::Rgba([255; 4]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    log.borrow_mut()
        .screenshot_replies
        .push_back(png.into_inner());
    say(&log, &tab, element(1), cx);
    (workspace, tab, fs, cx)
}

fn open_drawing(tab: &Entity<BrowserView>, cx: &mut VisualTestContext) {
    let design_notes = tab.read_with(cx, |tab, _| tab.design_notes.clone());
    design_notes.update_in(cx, |notes, window, cx| notes.draw(1, window, cx));
    cx.run_until_parked();
}

fn drawing_is_open(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<PictureDrawing>(cx).is_some()
    })
}

/// Drags across the picture as shown, between places given as fractions of it.
fn drag(from: (f32, f32), to: (f32, f32), cx: &mut VisualTestContext) {
    let area = cx
        .debug_bounds("picture-drawing")
        .expect("the picture is shown");
    let at = |(x, y): (f32, f32)| -> Point<Pixels> {
        area.origin + point(area.size.width * x, area.size.height * y)
    };
    cx.simulate_mouse_down(at(from), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(at(to), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(at(to), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

fn picture_path(tab: &Entity<BrowserView>, cx: &mut VisualTestContext) -> PathBuf {
    notes(tab, cx, |notes, _| {
        notes.notes[0]
            .picture
            .as_ref()
            .expect("the note has a picture")
            .path
            .clone()
    })
}

async fn kept(fs: &Arc<FakeFs>, path: &std::path::Path) -> image::RgbaImage {
    let png = fs.load_bytes(path).await.unwrap();
    image::load_from_memory(&png).unwrap().to_rgba8()
}

fn inked_rows(picture: &image::RgbaImage) -> Vec<bool> {
    [10, 30]
        .into_iter()
        .map(|row| (0..picture.width()).any(|x| *picture.get_pixel(x, row) == INK))
        .collect()
}

#[gpui::test]
async fn what_is_drawn_on_a_notes_picture_is_what_the_agent_gets(cx: &mut TestAppContext) {
    let (workspace, tab, fs, cx) = with_a_picture(cx).await;
    let before = picture_path(&tab, cx);
    open_drawing(&tab, cx);
    assert!(drawing_is_open(&workspace, cx));

    drag((0.1, 0.25), (0.9, 0.25), cx);
    drag((0.1, 0.75), (0.9, 0.75), cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    assert!(!drawing_is_open(&workspace, cx));
    let after = picture_path(&tab, cx);
    assert_ne!(after, before);
    assert_eq!(inked_rows(&kept(&fs, &after).await), [true, true]);
    assert!(
        fs.load_bytes(&before).await.is_err(),
        "a picture no agent was told of is not left behind"
    );

    // Drawn on again, the earlier lines are still there to be taken back.
    open_drawing(&tab, cx);
    let shapes = workspace.read_with(cx, |workspace, cx| {
        let drawing = workspace.active_modal::<PictureDrawing>(cx).unwrap();
        drawing.read(cx).shapes.len()
    });
    assert_eq!(shapes, 2);
    let undo = cx.debug_bounds("picture-drawing-undo").unwrap();
    cx.simulate_click(undo.center(), Modifiers::default());
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    let undone = picture_path(&tab, cx);
    assert_eq!(inked_rows(&kept(&fs, &undone).await), [true, false]);
}

#[gpui::test]
async fn a_cancelled_drawing_changes_nothing(cx: &mut TestAppContext) {
    let (workspace, tab, fs, cx) = with_a_picture(cx).await;
    let before = picture_path(&tab, cx);
    open_drawing(&tab, cx);

    drag((0.1, 0.25), (0.9, 0.25), cx);
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();

    assert!(!drawing_is_open(&workspace, cx));
    assert_eq!(picture_path(&tab, cx), before);
    assert_eq!(inked_rows(&kept(&fs, &before).await), [false, false]);
}
