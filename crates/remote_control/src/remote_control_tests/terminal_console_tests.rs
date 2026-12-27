//! Zode served from a terminal: what is said there, and what an answer typed
//! there does, against the real host.

use std::{cell::RefCell, rc::Rc};

use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::TestAppContext;
use project::trusted_worktrees::{DbTrustedPaths, PathTrust, TrustedWorktrees};

use super::{
    qr_pairing_tests::{ScannedCode, pair_with_proof, parse_code},
    session_requests::{Folder, greeted, window},
    *,
};
use crate::terminal_console::{TerminalConsole, keep};

struct AtTerminal {
    said: Rc<RefCell<Vec<String>>>,
    lines: Option<UnboundedSender<String>>,
}

impl AtTerminal {
    fn open(rig: &Rig, attended: bool, cx: &mut TestAppContext) -> Self {
        let said = Rc::new(RefCell::new(Vec::new()));
        let (sender, lines) = unbounded();
        cx.update(|cx| {
            let said = said.clone();
            let console = cx.new(|cx| {
                TerminalConsole::new(
                    rig.host.clone(),
                    rig.account.clone(),
                    attended.then_some(lines),
                    Box::new(move |text| said.borrow_mut().push(text.to_string())),
                    cx,
                )
            });
            keep(console, cx);
        });
        cx.run_until_parked();
        Self {
            said,
            lines: attended.then_some(sender),
        }
    }

    fn types(&self, line: &str, cx: &mut TestAppContext) -> String {
        self.said.borrow_mut().clear();
        self.lines
            .as_ref()
            .expect("somebody is there")
            .unbounded_send(line.to_string())
            .expect("the console listens");
        cx.run_until_parked();
        self.heard()
    }

    fn leaves(&mut self, cx: &mut TestAppContext) {
        self.said.borrow_mut().clear();
        self.lines = None;
        cx.run_until_parked();
    }

    /// Everything said since the last line was typed.
    fn heard(&self) -> String {
        self.said.borrow().join("\n")
    }
}

/// `browser` asks to pair, up to where a person has to decide. Returns the
/// pairing session and the digits the browser shows.
fn ask_to_pair(rig: &Rig, browser: &Browser, cx: &mut TestAppContext) -> (u32, String) {
    let session_id = browser.client.open(HOST_DEVICE, OpenMode::Pair);
    let nonce = random_nonce().expect("randomness");
    let (requester, request) = PairingRequester::start(*browser.keypair.public_key(), nonce);
    browser
        .client
        .send_text(&encode_pairing(session_id, &request).expect("encodes"));
    cx.run_until_parked();
    let Some(PairingMessage::PairAccept { public_key, nonce }) =
        browser.client.take_pairing().pop()
    else {
        panic!("expected an accept");
    };
    assert_eq!(Some(public_key), *rig.host_public_key.lock());
    let (reveal, outcome) = requester
        .receive_accept(public_key, nonce)
        .expect("accepts");
    browser
        .client
        .send_text(&encode_pairing(session_id, &reveal).expect("encodes"));
    cx.run_until_parked();
    (session_id, outcome.short_authentication_string)
}

fn trusted(rig: &Rig, cx: &mut TestAppContext) -> Vec<String> {
    rig.host.read_with(cx, |host, _| {
        host.trusted_devices()
            .into_iter()
            .map(|device| device.device_id)
            .collect()
    })
}

fn is_asking(rig: &Rig, cx: &mut TestAppContext) -> bool {
    rig.host
        .read_with(cx, |host, _| host.pending_pairing().is_some())
}

fn shown_code(rig: &Rig, cx: &mut TestAppContext) -> Option<ScannedCode> {
    rig.host
        .read_with(cx, |host, cx| host.qr_pairing(cx))
        .map(|code| parse_code(&code.uri))
}

/// Six digits that are not `code`.
fn other_digits(code: &str) -> &'static str {
    if code == "000000" { "111111" } else { "000000" }
}

#[gpui::test]
async fn the_digits_typed_here_pair_the_device_that_shows_them(cx: &mut TestAppContext) {
    let rig = rig(cx, true).await;
    let terminal = AtTerminal::open(&rig, true, cx);
    let browser = Browser::new(&rig, "browser-1");
    let (session_id, code) = ask_to_pair(&rig, &browser, cx);
    let question = terminal.heard();
    assert!(question.contains("Ada's browser"), "{question}");
    assert!(
        question.contains(&format!("{} {}", &code[..3], &code[3..])),
        "the person at the phone compares them: {question}"
    );
    assert!(trusted(&rig, cx).is_empty(), "nothing is trusted by asking");

    for unclear in ["", "yes", "y", "pair", "help", &code[..5]] {
        terminal.types(unclear, cx);
        assert!(is_asking(&rig, cx), "{unclear:?} answers nothing");
        assert!(trusted(&rig, cx).is_empty());
    }

    let heard = terminal.types(&format!(" {} {} ", &code[..3], &code[3..]), cx);
    assert!(heard.contains("is paired"), "{heard}");
    assert_eq!(trusted(&rig, cx), ["browser-1"]);
    assert!(browser.client.was_told_closed(session_id));

    let heard = terminal.types(&code, cx);
    assert!(!heard.contains(&code), "{heard}");
    assert_eq!(
        trusted(&rig, cx),
        ["browser-1"],
        "typed again it is nothing"
    );
}

#[gpui::test]
async fn wrong_digits_turn_the_device_away_and_three_lock_pairing(cx: &mut TestAppContext) {
    let rig = rig(cx, true).await;
    let terminal = AtTerminal::open(&rig, true, cx);
    let browser = Browser::new(&rig, "browser-1");
    for answer in ["digits", "no", "digits"] {
        let (session_id, code) = ask_to_pair(&rig, &browser, cx);
        let answer = if answer == "no" {
            answer
        } else {
            other_digits(&code)
        };
        let heard = terminal.types(answer, cx);
        assert!(heard.contains("turned away"), "{heard}");
        assert!(browser.client.was_told_closed(session_id));
        assert!(!is_asking(&rig, cx));
        terminal.types(&code, cx);
        assert!(trusted(&rig, cx).is_empty(), "the right ones come too late");
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
    assert!(rig.host.read_with(cx, |host, _| host.pairing_locked_out()));
    let heard = terminal.types("pair", cx);
    assert!(heard.contains("unlock"), "{heard}");
    assert!(shown_code(&rig, cx).is_none());

    terminal.types("unlock", cx);
    assert!(!rig.host.read_with(cx, |host, _| host.pairing_locked_out()));
}

#[gpui::test]
async fn an_answer_after_two_minutes_is_too_late(cx: &mut TestAppContext) {
    let rig = rig(cx, true).await;
    let terminal = AtTerminal::open(&rig, true, cx);
    let browser = Browser::new(&rig, "browser-1");
    let (session_id, code) = ask_to_pair(&rig, &browser, cx);
    cx.executor().advance_clock(Duration::from_secs(125));
    cx.run_until_parked();
    let heard = terminal.heard();
    assert!(heard.contains("is closed"), "{heard}");
    assert!(browser.client.was_told_closed(session_id));
    terminal.types(&code, cx);
    assert!(trusted(&rig, cx).is_empty());
}

#[gpui::test]
async fn with_nobody_at_the_terminal_a_device_is_turned_away_at_once(cx: &mut TestAppContext) {
    let rig = rig(cx, true).await;
    let terminal = AtTerminal::open(&rig, false, cx);
    let browser = Browser::new(&rig, "browser-1");
    let (session_id, code) = ask_to_pair(&rig, &browser, cx);
    assert!(!is_asking(&rig, cx), "it does not wait for nobody");
    assert!(browser.client.was_told_closed(session_id));
    assert!(trusted(&rig, cx).is_empty());
    let heard = terminal.heard();
    assert!(heard.contains("turned away"), "{heard}");
    assert!(
        !heard.contains(&code) && !heard.contains(&code[..3]),
        "{heard}"
    );
    assert!(
        !rig.host.read_with(cx, |host, _| host.pairing_locked_out()),
        "nobody compared anything, so it is no mismatch"
    );
}

#[gpui::test]
async fn when_the_person_leaves_what_waited_for_them_ends(cx: &mut TestAppContext) {
    let rig = rig(cx, true).await;
    let mut terminal = AtTerminal::open(&rig, true, cx);
    terminal.types("pair", cx);
    assert!(shown_code(&rig, cx).is_some());
    let browser = Browser::new(&rig, "browser-1");
    let (session_id, _) = ask_to_pair(&rig, &browser, cx);
    assert!(is_asking(&rig, cx));

    terminal.leaves(cx);
    assert!(!is_asking(&rig, cx));
    assert!(browser.client.was_told_closed(session_id));
    assert!(shown_code(&rig, cx).is_none());
    assert!(trusted(&rig, cx).is_empty());
}

#[gpui::test]
async fn a_code_is_shown_when_asked_for_and_pairs_the_phone_that_read_it(cx: &mut TestAppContext) {
    let rig = rig(cx, true).await;
    let terminal = AtTerminal::open(&rig, true, cx);
    assert!(shown_code(&rig, cx).is_none(), "nobody asked for one");
    let heard = terminal.types("pair", cx);
    let shown = rig
        .host
        .read_with(cx, |host, cx| host.qr_pairing(cx))
        .expect("shown");
    assert!(heard.contains(&shown.confirm_code), "{heard}");
    assert!(heard.contains('\u{2588}'), "the code is drawn");
    assert!(!heard.contains("zode://"), "its text is not written out");

    let browser = Browser::new(&rig, "browser-1");
    pair_with_proof(&rig, &browser, parse_code(&shown.uri).secret, cx);
    assert_eq!(trusted(&rig, cx), ["browser-1"]);
    let heard = terminal.heard();
    assert!(heard.contains("Ada's browser is paired"), "{heard}");
    assert!(shown_code(&rig, cx).is_none(), "it works once");
}

#[gpui::test]
async fn a_code_that_was_taken_down_or_ran_out_pairs_nobody(cx: &mut TestAppContext) {
    let rig = rig(cx, true).await;
    let terminal = AtTerminal::open(&rig, true, cx);
    let browser = Browser::new(&rig, "browser-1");

    terminal.types("pair", cx);
    let code = shown_code(&rig, cx).expect("shown");
    terminal.types("", cx);
    assert!(shown_code(&rig, cx).is_none());
    pair_with_proof(&rig, &browser, code.secret, cx);

    terminal.types("pair", cx);
    let code = shown_code(&rig, cx).expect("another one");
    cx.executor().advance_clock(Duration::from_secs(121));
    cx.run_until_parked();
    assert!(terminal.heard().contains("ran out"), "{}", terminal.heard());
    assert!(shown_code(&rig, cx).is_none(), "no new one comes by itself");
    pair_with_proof(&rig, &browser, code.secret, cx);
    assert!(trusted(&rig, cx).is_empty());
}

#[gpui::test]
async fn a_known_device_with_another_key_is_asked_about_even_with_the_code(
    cx: &mut TestAppContext,
) {
    let rig = rig(cx, true).await;
    let terminal = AtTerminal::open(&rig, true, cx);
    let first = Browser::new(&rig, "browser-1");
    let (_, code) = ask_to_pair(&rig, &first, cx);
    terminal.types(&code, cx);
    let key_of_browser = |cx: &mut TestAppContext| {
        rig.host
            .read_with(cx, |host, _| host.trusted_devices()[0].public_key)
    };
    assert_eq!(key_of_browser(cx), *first.keypair.public_key());

    let again = Browser::new(&rig, "browser-1");
    terminal.types("pair", cx);
    let code = shown_code(&rig, cx).expect("shown");
    pair_with_proof(&rig, &again, code.secret, cx);
    let question = terminal.heard();
    assert!(question.contains("replaces"), "{question}");
    assert_eq!(key_of_browser(cx), *first.keypair.public_key());
    terminal.types("123456", cx);
    assert!(is_asking(&rig, cx), "there are no digits to type");

    let heard = terminal.types("yes", cx);
    assert!(heard.contains("is paired"), "{heard}");
    assert_eq!(key_of_browser(cx), *again.keypair.public_key());
}

#[gpui::test]
async fn devices_are_listed_and_forgotten_by_number(cx: &mut TestAppContext) {
    let rig = rig(cx, true).await;
    let terminal = AtTerminal::open(&rig, true, cx);
    assert!(terminal.types("devices", cx).contains("No device"));
    let browser = Browser::new(&rig, "browser-1");
    let (_, code) = ask_to_pair(&rig, &browser, cx);
    terminal.types(&code, cx);
    let heard = terminal.types("forget 1", cx);
    assert!(heard.contains("Type `devices`"), "not listed yet: {heard}");
    assert_eq!(trusted(&rig, cx).len(), 1);

    let mut connected = open_session(&rig, &browser, cx);
    connected.send(&browser, &hello(1));
    cx.run_until_parked();
    assert_eq!(
        terminal.types("devices", cx),
        "  1  Ada's browser  (connected)"
    );
    terminal.types("disconnect", cx);
    assert!(browser.client.was_told_closed(connected.session_id));

    terminal.types("forget 2", cx);
    assert_eq!(trusted(&rig, cx).len(), 1);
    let heard = terminal.types("forget 1", cx);
    assert!(heard.contains("no longer trusted"), "{heard}");
    assert!(trusted(&rig, cx).is_empty());
}

#[gpui::test]
async fn serving_is_on_without_the_setting_and_does_not_change_it(cx: &mut TestAppContext) {
    let rig = rig(cx, false).await;
    let state = |cx: &mut TestAppContext| rig.host.read_with(cx, |host, _| host.state().clone());
    assert_eq!(state(cx), HostState::Disabled);
    let terminal = AtTerminal::open(&rig, true, cx);
    rig.host
        .update(cx, |host, cx| host.turn_on_for_this_run(cx));
    cx.run_until_parked();
    assert_eq!(state(cx), HostState::Online);
    assert!(!cx.update(|cx| crate::RemoteControlSettings::is_enabled(cx)));
    assert!(terminal.heard().contains("Remote control is on"));

    // Any change of the settings has the host look at them again.
    set_remote_control(cx, false, Some(5));
    cx.run_until_parked();
    assert_eq!(state(cx), HostState::Online);

    terminal.types("retry", cx);
    assert_eq!(state(cx), HostState::Online);
}

fn waiting_for_approval() -> AccountStatus {
    AccountStatus::WaitingForApproval {
        user_code: "WXYZ-1234".into(),
        verification_uri: "https://account.test/device".into(),
        verification_uri_complete: "https://account.test/device?code=WXYZ-1234\u{1b}[2J".into(),
    }
}

#[gpui::test]
async fn the_address_to_sign_in_at_is_shown_only_to_somebody(cx: &mut TestAppContext) {
    let rig = rig_with_status(cx, false, AccountStatus::SignedOut).await;
    let mut terminal = AtTerminal::open(&rig, true, cx);
    rig.host
        .update(cx, |host, cx| host.turn_on_for_this_run(cx));
    cx.run_until_parked();
    assert!(
        !terminal.heard().contains("signed in"),
        "the saved sign-in may still be being read: {}",
        terminal.heard()
    );
    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
    assert!(terminal.heard().contains("`sign-in`"));

    let account = rig.account.clone();
    let set = |status: AccountStatus, cx: &mut TestAppContext| {
        account.update(cx, |account, cx| account.set_status_for_test(status, cx));
        cx.run_until_parked();
    };
    set(waiting_for_approval(), cx);
    let heard = terminal.heard();
    assert!(heard.contains("https://account.test/device?code=WXYZ-1234"));
    assert!(heard.contains("WXYZ-1234"));
    assert!(
        !heard.contains('\u{1b}'),
        "the service cannot drive the terminal"
    );

    terminal.leaves(cx);
    assert!(
        rig.account.read_with(cx, |account, _| *account.status()
            == AccountStatus::SignedOut),
        "a sign-in nobody will finish is given up"
    );
    set(waiting_for_approval(), cx);
    assert!(!terminal.heard().contains("WXYZ"), "{}", terminal.heard());
}

#[gpui::test]
async fn a_folder_in_restricted_mode_is_named_and_trusted_from_here(cx: &mut TestAppContext) {
    let (rig, _browser, _connected) = greeted(cx).await;
    let folder = Folder::new();
    let (workspaces, cx) = window(cx, &[&folder]).await;
    cx.update(|_, cx| project::trusted_worktrees::init(DbTrustedPaths::default(), cx));
    let terminal = AtTerminal::open(&rig, true, cx);
    assert!(terminal.types("trust", cx).contains("Every open folder"));

    let store = workspaces[0].read_with(cx, |workspace, cx| {
        workspace.project().read(cx).worktree_store()
    });
    let (id, location) = store.read_with(cx, |store, cx| {
        let worktree = store.visible_worktrees(cx).next().expect("a folder");
        let worktree = worktree.read(cx);
        (worktree.id(), worktree.abs_path())
    });
    let is_restricted = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            TrustedWorktrees::try_get_global(cx)
                .expect("trust is tracked")
                .read(cx)
                .has_restricted_worktrees(&store, cx)
        })
    };
    // As opening it in the app does.
    cx.update(|_, cx| {
        TrustedWorktrees::try_get_global(cx)
            .expect("trust is tracked")
            .update(cx, |trust, cx| trust.can_trust(&store, id, cx));
    });
    cx.run_until_parked();
    assert!(terminal.heard().contains("Restricted Mode"));

    let heard = terminal.types("trust", cx);
    assert!(
        heard.contains(&format!("  1  {}", location.display())),
        "{heard}"
    );
    terminal.types("trust 2", cx);
    assert!(is_restricted(cx));
    terminal.types("trust 1", cx);
    assert!(!is_restricted(cx));
}

#[gpui::test]
async fn a_number_means_the_folder_it_was_shown_beside(cx: &mut TestAppContext) {
    let (rig, _browser, _connected) = greeted(cx).await;
    let folders = [Folder::new(), Folder::new()];
    let (workspaces, cx) = window(cx, &[&folders[0], &folders[1]]).await;
    cx.update(|_, cx| project::trusted_worktrees::init(DbTrustedPaths::default(), cx));
    let terminal = AtTerminal::open(&rig, true, cx);
    let mut restricted: Vec<_> = workspaces
        .iter()
        .map(|workspace| {
            let store = workspace.read_with(cx, |workspace, cx| {
                workspace.project().read(cx).worktree_store()
            });
            let (id, location) = store.read_with(cx, |store, cx| {
                let worktree = store.visible_worktrees(cx).next().expect("a folder");
                let worktree = worktree.read(cx);
                (worktree.id(), worktree.abs_path())
            });
            (location, id, store)
        })
        .collect();
    restricted.sort_by(|a, b| a.0.cmp(&b.0));
    let trust = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| TrustedWorktrees::try_get_global(cx).expect("trust is tracked"))
    };
    for (_, id, store) in &restricted {
        trust(cx).update(cx, |trust, cx| trust.can_trust(store, *id, cx));
    }
    let is_restricted = |index: usize, cx: &mut gpui::VisualTestContext| {
        let store = restricted[index].2.clone();
        trust(cx).read_with(cx, |trust, cx| trust.has_restricted_worktrees(&store, cx))
    };

    let heard = terminal.types("trust 1", cx);
    assert!(heard.contains("Type `trust`"), "{heard}");
    assert!(
        is_restricted(0, cx) && is_restricted(1, cx),
        "no list was shown"
    );

    terminal.types("trust", cx);
    // The first is trusted some other way before a number is typed.
    let (_, id, store) = &restricted[0];
    trust(cx).update(cx, |trust, cx| {
        let paths = std::iter::once(PathTrust::Worktree(*id)).collect();
        trust.trust(store, paths, cx);
    });
    let heard = terminal.types("trust 1", cx);
    assert!(
        is_restricted(1, cx),
        "the second is not what was meant: {heard}"
    );
    terminal.types("trust 2", cx);
    assert!(!is_restricted(1, cx));
}
