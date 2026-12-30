use std::{cell::RefCell, path::Path, rc::Rc, time::Duration};

use browser_data::{Cookie, Imported, Skipped, Zeroizing, data_directory, profiles::ProfileId};
use futures::FutureExt as _;
use gpui::{
    AppContext as _, ClipboardItem, Entity, TestAppContext, VisualTestContext,
    http_client::{AsyncBody, FakeHttpClient, Response},
};
use ui_input::manager_parts::Fallible as _;
use workspace::Workspace;
use zode_actions::browser::{ManageBrowser, NewBrowserTab};

use super::{
    BrowserManager, OfProfile as _, Page, cookies_page::CookiesPage,
    extensions_page::ExtensionsPage, open_page, passwords_page::PasswordsPage,
    profiles_page::ProfilesPage,
};
use crate::{
    BrowserView, browser_profiles,
    browser_view_tests::{add_tab, init_test, test_workspace},
    page_view::{PageEvent, fake::FakePageLog},
};

fn init_in(folder: &Path, cx: &mut TestAppContext) -> Rc<RefCell<FakePageLog>> {
    let log = init_test(cx, false);
    cx.update(|cx| browser_profiles::init(Some(folder.to_path_buf()), cx));
    log
}

async fn create_profile(name: &str, cx: &mut VisualTestContext) -> ProfileId {
    let name = name.to_string();
    let creating = cx.update(|_, cx| {
        browser_profiles::global(cx).update(cx, |store, cx| {
            store.change(move |profiles| profiles.create(&name), cx)
        })
    });
    creating.await.unwrap()
}

fn active_tab(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<BrowserView> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<BrowserView>(cx).unwrap()
    })
}

fn profile_of(view: &Entity<BrowserView>, cx: &VisualTestContext) -> ProfileId {
    view.read_with(cx, |view, _| view.profile.clone())
}

#[gpui::test]
async fn a_tab_opens_its_page_in_its_profile_and_starts_another_when_switched(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    let log = init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    let work = create_profile("Work", cx).await;
    let view = add_tab(&workspace, "https://a.test", cx);

    view.update_in(cx, |view, window, cx| {
        view.set_profile(work.clone(), window, cx)
    });
    cx.run_until_parked();

    let log = log.borrow();
    assert_eq!(log.profiles, [ProfileId::default(), work]);
    assert_eq!(log.created, ["https://a.test", "https://a.test"]);
    assert_eq!(log.dropped, 1);
}

#[gpui::test]
async fn new_tabs_follow_the_default_and_links_follow_their_page(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    let work = create_profile("Work", cx).await;
    let home = create_profile("Home", cx).await;
    let chosen = work.clone();
    let choosing = cx.update(|_, cx| {
        browser_profiles::global(cx).update(cx, |store, cx| {
            store.change(move |profiles| profiles.set_default(&chosen), cx)
        })
    });
    choosing.await.unwrap();

    cx.update(|window, cx| window.dispatch_action(Box::new(NewBrowserTab), cx));
    cx.run_until_parked();
    let view = active_tab(&workspace, cx);
    assert_eq!(profile_of(&view, cx), work);

    view.update_in(cx, |view, window, cx| {
        view.set_profile(home.clone(), window, cx);
        view.handle_page_event(
            PageEvent::NewWindowRequested("https://b.test".into()),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    let opened = active_tab(&workspace, cx);
    assert_ne!(opened, view);
    assert_eq!(profile_of(&opened, cx), home);
}

#[gpui::test]
async fn removing_a_profile_deletes_its_data_and_moves_its_tabs(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let log = init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    let work = create_profile("Work", cx).await;
    let kept = data_directory(folder.path(), &work);
    let default = data_directory(folder.path(), &ProfileId::default());
    for folder in [&kept, &default] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("Cookies"), "x").unwrap();
    }
    let view = add_tab(&workspace, "https://a.test", cx);
    view.update_in(cx, |view, window, cx| {
        view.set_profile(work.clone(), window, cx)
    });
    cx.run_until_parked();

    // What the question promises to delete, and the same of a profile that stays.
    let vault_of =
        |profile: &ProfileId| crate::browser_passwords::vault_file(folder.path(), profile);
    let extension_of = |profile: &ProfileId| {
        let extensions = folder.path().join("browser-extensions");
        extensions.join(profile.as_str()).join("abcdefghijklmnop")
    };
    for profile in [&work, &ProfileId::default()] {
        std::fs::create_dir_all(vault_of(profile).parent().unwrap()).unwrap();
        std::fs::write(vault_of(profile), "sealed").unwrap();
        std::fs::write(vault_of(profile).with_added_extension("lock"), "").unwrap();
        std::fs::create_dir_all(extension_of(profile)).unwrap();
        std::fs::write(extension_of(profile).join("manifest.json"), "{}").unwrap();
    }

    let page = cx.update(|window, cx| cx.new(|cx| ProfilesPage::new(window, cx)));
    let profile = cx.update(|_, cx| {
        let store = browser_profiles::global(cx).read(cx);
        store.list().get(&work).unwrap()
    });
    page.update_in(cx, |page, window, cx| page.remove(profile, window, cx));
    cx.run_until_parked();
    assert!(kept.join("Cookies").exists(), "it asks first");
    assert!(vault_of(&work).exists() && extension_of(&work).exists());
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(kept.exists(), "its page has only just closed");
    // As a browser does that is still ending when its files are deleted.
    cx.executor()
        .advance_clock(browser_profiles::REMOVAL_INTERVAL);
    cx.run_until_parked();
    assert!(!kept.exists());
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::write(kept.join("Cookies"), "x").unwrap();
    let list = || std::fs::read_to_string(folder.path().join("browser-profiles.json")).unwrap();
    assert!(list().contains(work.as_str()), "not all of it is gone yet");
    for _ in 0..2 {
        cx.executor()
            .advance_clock(browser_profiles::REMOVAL_INTERVAL);
        cx.run_until_parked();
    }

    assert!(!kept.exists());
    assert!(!list().contains(work.as_str()));
    assert!(!vault_of(&work).exists(), "its passwords");
    assert!(!vault_of(&work).with_added_extension("lock").exists());
    assert!(
        !extension_of(&work).parent().unwrap().exists(),
        "its extensions"
    );
    assert!(default.join("Cookies").exists());
    assert!(vault_of(&ProfileId::default()).exists(), "not another's");
    assert!(extension_of(&ProfileId::default()).exists());
    assert_eq!(profile_of(&view, cx), ProfileId::default());
    assert!(log.borrow().forgotten_profiles.contains(&work));
    assert_eq!(log.borrow().profiles.last(), Some(&ProfileId::default()));

    // And it is still gone at the next start.
    cx.update(|_, cx| {
        browser_profiles::init(Some(folder.path().to_path_buf()), cx);
        assert_eq!(
            browser_profiles::known(Some(work.as_str()), cx),
            ProfileId::default()
        );
    });
}

#[gpui::test]
async fn a_list_of_profiles_that_cannot_be_read_is_not_written_over(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let list = folder.path().join("browser-profiles.json");
    std::fs::write(&list, "{ not json").unwrap();
    init_in(folder.path(), cx);
    let (_, cx) = test_workspace(cx).await;
    let page = cx.update(|window, cx| cx.new(|cx| ProfilesPage::new(window, cx)));

    page.update_in(cx, |page, window, cx| {
        page.name
            .update(cx, |field, cx| field.set_text("Work", window, cx));
        page.add(window, cx);
    });
    cx.run_until_parked();
    page.update(cx, |page, _| assert!(page.problem().is_some()));

    assert_eq!(std::fs::read_to_string(&list).unwrap(), "{ not json");
}

fn cookie(name: &str) -> Cookie {
    Cookie {
        name: name.into(),
        value: "v".into(),
        domain: ".a.test".into(),
        path: "/".into(),
        ..Cookie::default()
    }
}

#[gpui::test]
async fn cookies_go_into_the_chosen_profile_through_a_page_nobody_sees(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let log = init_in(folder.path(), cx);
    let (_, cx) = test_workspace(cx).await;
    let work = create_profile("Work", cx).await;
    let page = cx.update(|window, cx| cx.new(|cx| CookiesPage::new(window, cx)));

    page.update_in(cx, |page, window, cx| {
        page.turn_to_profile(work.clone(), window, cx);
        let read = Imported {
            cookies: vec![cookie("one"), cookie("two")],
            skipped: Skipped {
                app_bound: 3,
                ..Skipped::default()
            },
        };
        page.import(move |_| Ok(read), window, cx);
    });
    // Between batches the window gets to draw.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();

    assert_eq!(log.borrow().profiles, [work]);
    assert_eq!(log.borrow().visible, Some(false));
    assert_eq!(log.borrow().dropped, 1, "the page closes when it is done");
    assert_eq!(log.borrow().cookies, [cookie("one"), cookie("two")]);
    let outcome = page.read_with(cx, |page, _| page.outcome.clone()).unwrap();
    assert!(outcome.starts_with("2 cookies are now in Work. 3 cookies are locked"));

    page.update_in(cx, |page, window, cx| {
        page.import(|_| anyhow::bail!("no such file"), window, cx)
    });
    cx.run_until_parked();
    page.update(cx, |page, _| {
        assert_eq!(page.problem().as_ref().unwrap(), "no such file");
        assert_eq!(page.outcome, None);
    });
}

#[gpui::test]
async fn a_page_about_a_removed_profile_brings_nothing_along_to_the_next(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let log = init_in(folder.path(), cx);
    cx.update(|cx| crate::browser_passwords::init(Some(folder.path().to_path_buf()), cx));
    let (_, cx) = test_workspace(cx).await;
    let work = create_profile("Work", cx).await;
    let cookies = cx.update(|window, cx| cx.new(|cx| CookiesPage::new(window, cx)));
    let passwords = cx.update(|window, cx| cx.new(|cx| PasswordsPage::new(window, cx)));
    cookies.update_in(cx, |page, window, cx| {
        page.turn_to_profile(work.clone(), window, cx)
    });
    passwords.update_in(cx, |page, window, cx| {
        page.turn_to_profile(work.clone(), window, cx);
        page.password
            .update(cx, |field, cx| field.set_text("typed for Work", window, cx));
    });

    let (removed, chosen) = (work.clone(), folder.path().join("cookies.txt"));
    std::fs::write(&chosen, ".a.test\tTRUE\t/\tFALSE\t0\tone\tvalue\n").unwrap();
    let removing = cx.update(|_, cx| {
        browser_profiles::global(cx).update(cx, |store, cx| {
            store.change(move |profiles| profiles.remove(&removed), cx)
        })
    });
    removing.await.unwrap();
    cx.run_until_parked();

    passwords.update(cx, |page, cx| {
        assert_eq!(page.profile, ProfileId::default());
        assert_eq!(page.password.read(cx).text(cx), "");
        assert!(page.problem().as_ref().unwrap().contains("removed"));
    });
    // The file was asked for while the page was about Work.
    cookies.update_in(cx, |page, window, cx| {
        page.import_file(work, chosen, window, cx)
    });
    cx.run_until_parked();
    cookies.update(cx, |page, _| {
        assert!(page.problem().as_ref().unwrap().contains("another profile"));
    });
    assert!(log.borrow().cookies.is_empty());
}

#[gpui::test]
async fn passwords_are_added_imported_and_removed_in_the_profile_on_show(cx: &mut TestAppContext) {
    use gpui::UpdateGlobal as _;

    let folder = tempfile::tempdir().unwrap();
    init_in(folder.path(), cx);
    cx.update(|cx| {
        crate::browser_passwords::init(Some(folder.path().to_path_buf()), cx);
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.browser.get_or_insert_default().password_manager = Some(true);
            });
        });
    });
    let (_, cx) = test_workspace(cx).await;
    let work = create_profile("Work", cx).await;
    let page = cx.update(|window, cx| cx.new(|cx| PasswordsPage::new(window, cx)));
    cx.run_until_parked();
    let saved = |profile: &ProfileId, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let passwords = crate::browser_passwords::of(profile, cx);
            passwords.read(cx).logins().to_vec()
        })
    };
    let fill = |site: &str, password: &str, cx: &mut VisualTestContext| {
        page.update_in(cx, |page, window, cx| {
            for (field, text) in [
                (&page.site, site),
                (&page.username, "me"),
                (&page.password, password),
            ] {
                field.update(cx, |field, cx| field.set_text(text, window, cx));
            }
            page.add(window, cx);
        });
        cx.run_until_parked();
    };

    fill("a.test", "pw", cx);
    let added = saved(&ProfileId::default(), cx);
    assert_eq!(added.len(), 1);
    assert_eq!(
        (added[0].origin.as_str(), added[0].username.as_str()),
        ("https://a.test", "me")
    );
    assert_eq!(added[0].password.as_str(), "pw");
    page.update(cx, |page, cx| {
        assert_eq!(
            page.password.read(cx).text(cx),
            "",
            "what was typed is gone"
        );
        assert_eq!(page.problem().clone(), None);
    });

    fill("b.test", "", cx);
    page.update(cx, |page, cx| {
        assert!(page.problem().as_ref().unwrap().contains("no password"));
        assert_eq!(page.site.read(cx).text(cx), "b.test", "kept, to be mended");
    });
    assert_eq!(saved(&ProfileId::default(), cx).len(), 1);

    // The file was asked for while the page was about the default profile.
    let chosen = folder.path().join("passwords.csv");
    std::fs::write(
        &chosen,
        "url,username,password\nhttps://c.test,you,secret\n",
    )
    .unwrap();
    page.update_in(cx, |page, window, cx| {
        page.turn_to_profile(work.clone(), window, cx);
        page.import_file(ProfileId::default(), chosen.clone(), cx);
    });
    cx.run_until_parked();
    page.update(cx, |page, _| {
        assert!(page.problem().as_ref().unwrap().contains("another profile"));
    });
    assert!(saved(&work, cx).is_empty());
    assert_eq!(saved(&ProfileId::default(), cx).len(), 1);

    page.update(cx, |page, cx| page.import_file(work.clone(), chosen, cx));
    cx.run_until_parked();
    let imported = saved(&work, cx);
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].origin, "https://c.test");
    let outcome = page.read_with(cx, |page, _| page.outcome.clone()).unwrap();
    assert!(outcome.starts_with("1 added, 0 updated."), "{outcome}");

    for (answer, left) in [("Cancel", 1), ("Remove", 0)] {
        page.update_in(cx, |page, window, cx| {
            page.remove(imported[0].clone(), window, cx)
        });
        cx.run_until_parked();
        assert_eq!(saved(&work, cx).len(), 1, "it asks first");
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(saved(&work, cx).len(), left, "{answer}");
    }
    assert_eq!(saved(&ProfileId::default(), cx).len(), 1, "not another's");
}

fn clipboard_text(cx: &TestAppContext) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

async fn passwords_page<'a>(
    folder: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<PasswordsPage>, &'a mut VisualTestContext) {
    init_in(folder, cx);
    cx.update(|cx| crate::browser_passwords::init(Some(folder.to_path_buf()), cx));
    let (_, cx) = test_workspace(cx).await;
    let page = cx.update(|window, cx| cx.new(|cx| PasswordsPage::new(window, cx)));
    (page, cx)
}

fn copy_password(page: &Entity<PasswordsPage>, password: &str, cx: &mut VisualTestContext) {
    let password = Zeroizing::new(password.to_string());
    page.update(cx, |page, cx| page.copy_password(password, cx));
}

fn pass_seconds(seconds: u64, cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(seconds));
    cx.run_until_parked();
}

#[gpui::test]
async fn a_copied_password_is_a_secret_and_leaves_the_clipboard_after_a_minute(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    let (page, cx) = passwords_page(folder.path(), cx).await;

    copy_password(&page, "hunter2", cx);
    assert_eq!(clipboard_text(cx).as_deref(), Some("hunter2"));
    assert!(cx.cx.clipboard_holds_a_secret(), "kept out of the history");

    pass_seconds(59, cx);
    assert_eq!(clipboard_text(cx).as_deref(), Some("hunter2"));
    pass_seconds(2, cx);
    assert_eq!(clipboard_text(cx), None);
}

#[gpui::test]
async fn closing_the_passwords_page_does_not_keep_the_password_on_the_clipboard(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    let (page, cx) = passwords_page(folder.path(), cx).await;

    copy_password(&page, "hunter2", cx);
    drop(page);
    cx.update(|_, _| {});
    pass_seconds(30, cx);
    assert_eq!(
        clipboard_text(cx).as_deref(),
        Some("hunter2"),
        "still there to be pasted"
    );
    pass_seconds(31, cx);
    assert_eq!(clipboard_text(cx), None);
}

#[gpui::test]
async fn what_was_copied_after_a_password_is_left_alone(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let (page, cx) = passwords_page(folder.path(), cx).await;

    copy_password(&page, "hunter2", cx);
    cx.write_to_clipboard(ClipboardItem::new_string("a shopping list".into()));
    pass_seconds(120, cx);

    assert_eq!(clipboard_text(cx).as_deref(), Some("a shopping list"));
}

#[gpui::test]
async fn copying_a_password_again_starts_the_minute_anew(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let (page, cx) = passwords_page(folder.path(), cx).await;

    copy_password(&page, "hunter2", cx);
    pass_seconds(30, cx);
    copy_password(&page, "hunter2", cx);
    pass_seconds(31, cx);
    assert_eq!(
        clipboard_text(cx).as_deref(),
        Some("hunter2"),
        "the first copy's timer cleared the second"
    );
    pass_seconds(30, cx);
    assert_eq!(clipboard_text(cx), None);
}

#[gpui::test]
async fn quitting_takes_a_copied_password_off_the_clipboard(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let (page, cx) = passwords_page(folder.path(), cx).await;

    copy_password(&page, "hunter2", cx);
    cx.cx.update(|cx| cx.shutdown());

    assert_eq!(clipboard_text(cx), None);
}

#[gpui::test]
async fn a_password_that_could_not_be_copied_is_said_and_an_earlier_one_still_leaves(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    let (page, cx) = passwords_page(folder.path(), cx).await;
    copy_password(&page, "hunter2", cx);
    pass_seconds(30, cx);

    cx.cx
        .set_clipboard_write_error(Some("another program holds the clipboard".into()));
    copy_password(&page, "correct horse", cx);
    cx.cx.set_clipboard_write_error(None);
    page.update(cx, |page, _| {
        let problem = page.problem().clone().expect("the failure is said");
        assert!(problem.contains("could not be copied"), "{problem}");
        assert!(problem.contains("another program holds"), "{problem}");
    });
    assert_eq!(clipboard_text(cx).as_deref(), Some("hunter2"));
    pass_seconds(31, cx);
    assert_eq!(clipboard_text(cx), None);

    copy_password(&page, "correct horse", cx);
    page.update(cx, |page, _| assert_eq!(page.problem().clone(), None));
}

#[gpui::test]
async fn a_tab_given_another_profile_while_it_starts_gets_that_ones_extensions(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    let log = init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    let work = create_profile("Work", cx).await;
    let into = folder.path().join("browser-extensions").join(work.as_str());
    browser_data::install_folder(&extension_source(folder.path()), &into).unwrap();

    let turn =
        cx.update(|_, cx| crate::browser_view::page_creation_turn(&ProfileId::default(), cx));
    let held = turn.try_lock().unwrap();
    let view = add_tab(&workspace, "https://a.test", cx);
    assert!(log.borrow().created.is_empty(), "it waits for its turn");
    drop(held);
    // Far enough to be reading the first profile's extensions.
    cx.executor().tick();
    view.update_in(cx, |view, window, cx| {
        view.set_profile(work.clone(), window, cx)
    });
    cx.run_until_parked();

    let log = log.borrow();
    assert_eq!(log.profiles, [work]);
    assert_eq!(log.extensions, [["Notes"]]);
}

#[gpui::test]
async fn an_extension_for_a_profile_since_removed_is_not_offered_for_the_next(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    let work = create_profile("Work", cx).await;
    let page =
        cx.update(|window, cx| cx.new(|cx| ExtensionsPage::new(workspace.downgrade(), window, cx)));
    page.update_in(cx, |page, window, cx| {
        page.turn_to_profile(work.clone(), window, cx);
        page.offer_folder(extension_source(folder.path()), cx);
        // Removed in another window while the folder is copied.
        page.turn_to_profile(ProfileId::default(), window, cx);
    });
    cx.run_until_parked();

    page.update(cx, |page, _| {
        assert!(page.offered.is_none());
        assert!(page.problem().as_ref().unwrap().contains("another profile"));
    });
    page.update_in(cx, |page, window, cx| {
        page.turn_to_profile(work, window, cx)
    });
    assert_eq!(page.update(cx, |page, _| page.problem().clone()), None);
}

/// Two Zodes share a data folder, and each read the list when it started. What
/// one of them keeps for a profile the other has removed, nothing deletes.
#[gpui::test]
async fn a_profile_another_zode_removed_is_given_nothing_more(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let source = extension_source(folder.path());
    let log = init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    let list = folder.path().join("browser-profiles.json");
    let remove_elsewhere = |profile: &ProfileId, cx: &mut VisualTestContext| {
        let removed = profile.clone();
        browser_data::profiles::Profiles::change(&list, move |profiles| profiles.remove(&removed))
            .unwrap();
        let heard = cx.update(|_, cx| !browser_profiles::global(cx).read(cx).has(profile));
        assert!(!heard, "this Zode has its own, older list");
    };

    let work = create_profile("Work", cx).await;
    let extensions =
        cx.update(|window, cx| cx.new(|cx| ExtensionsPage::new(workspace.downgrade(), window, cx)));
    extensions.update_in(cx, |page, window, cx| {
        page.turn_to_profile(work.clone(), window, cx);
        page.offer_folder(source, cx);
    });
    cx.run_until_parked();
    assert!(extensions.read_with(cx, |page, _| page.offered.is_some()));
    remove_elsewhere(&work, cx);
    extensions.update_in(cx, |page, window, cx| page.add_offered(window, cx));
    cx.run_until_parked();
    let kept = folder.path().join("browser-extensions").join(work.as_str());
    assert!(!kept.exists(), "no extension is kept for it");

    let mail = create_profile("Mail", cx).await;
    remove_elsewhere(&mail, cx);
    let taken = cx.update(|window, cx| {
        browser_profiles::add_cookies(mail.clone(), vec![cookie("one")], window, cx)
    });
    cx.run_until_parked();
    assert!(taken.await.unwrap_err().to_string().contains("removed"));
    assert!(log.borrow().cookies.is_empty());

    let shop = create_profile("Shop", cx).await;
    let view = add_tab(&workspace, "https://a.test", cx);
    remove_elsewhere(&shop, cx);
    view.update_in(cx, |view, window, cx| {
        view.set_profile(shop.clone(), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(profile_of(&view, cx), ProfileId::default());
    for gone in [&work, &mail, &shop] {
        assert!(
            !log.borrow().profiles.contains(gone),
            "no page is made in it"
        );
    }
}

/// Only a list that names a profile as removed says that its data is to go. One
/// that is gone says nothing, and one put back from a copy leaves a profile
/// out without anybody having removed it.
#[gpui::test]
async fn a_profile_missing_from_the_list_keeps_its_data(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let _log = init_in(folder.path(), cx);
    let (_workspace, cx) = test_workspace(cx).await;
    let list = folder.path().join("browser-profiles.json");
    let home = create_profile("Home", cx).await;
    let before_work = std::fs::read(&list).unwrap();
    let work = create_profile("Work", cx).await;
    let mail = create_profile("Mail", cx).await;
    let cookies_of = |profile: &ProfileId| data_directory(folder.path(), profile).join("Cookies");
    for profile in [&home, &work, &mail] {
        std::fs::create_dir_all(cookies_of(profile).parent().unwrap()).unwrap();
        std::fs::write(cookies_of(profile), "x").unwrap();
    }
    let still_there = |profile: &ProfileId, cx: &mut VisualTestContext| {
        let asked = cx.update(|_, cx| {
            browser_profiles::global(cx)
                .update(cx, |profiles, cx| profiles.still_there(profile, cx))
        });
        cx.run_until_parked();
        let there = asked.now_or_never().expect("the list was read");
        // Long enough for what is to be deleted to be gone.
        cx.executor()
            .advance_clock(browser_profiles::REMOVAL_INTERVAL);
        cx.run_until_parked();
        there
    };
    let listed = |profile: &ProfileId, cx: &mut VisualTestContext| {
        cx.update(|_, cx| browser_profiles::global(cx).read(cx).has(profile))
    };

    let whole = std::fs::read(&list).unwrap();
    std::fs::remove_file(&list).unwrap();
    assert!(still_there(&work, cx), "a list that is gone tells nothing");
    assert!(listed(&work, cx) && cookies_of(&work).exists());

    std::fs::write(&list, &before_work).unwrap();
    assert!(!still_there(&work, cx), "it is given nothing more");
    assert!(!listed(&work, cx), "its tabs are given another");
    assert!(cookies_of(&work).exists(), "nobody removed it");
    assert!(listed(&home, cx) && cookies_of(&home).exists());

    // Removed in another Zode, whose list names it so until its data is gone.
    std::fs::write(&list, &whole).unwrap();
    let read_again = cx.update(|_, cx| {
        browser_profiles::global(cx).update(cx, |profiles, cx| profiles.change(|_| Ok(()), cx))
    });
    cx.run_until_parked();
    read_again
        .now_or_never()
        .expect("the list was read")
        .unwrap();
    assert!(listed(&mail, cx));
    let removed = mail.clone();
    browser_data::profiles::Profiles::change(&list, move |profiles| profiles.remove(&removed))
        .unwrap();
    assert!(!still_there(&mail, cx));
    assert!(!cookies_of(&mail).exists(), "its data is to go");
    assert!(cookies_of(&home).exists() && cookies_of(&work).exists());
}

/// What deletes a removed profile's data may have been here before the copy.
#[gpui::test]
async fn an_extension_copied_into_a_profile_removed_meanwhile_is_deleted(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let source = extension_source(folder.path());
    let _log = init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    let list = folder.path().join("browser-profiles.json");
    let work = create_profile("Work", cx).await;
    let page =
        cx.update(|window, cx| cx.new(|cx| ExtensionsPage::new(workspace.downgrade(), window, cx)));
    page.update_in(cx, |page, window, cx| {
        page.turn_to_profile(work.clone(), window, cx);
        page.offer_folder(source, cx);
    });
    cx.run_until_parked();

    page.update_in(cx, |page, window, cx| page.add_offered(window, cx));
    let kept = folder.path().join("browser-extensions").join(work.as_str());
    // As far as the copy, and no further.
    while !kept.exists() {
        assert!(cx.executor().tick(), "the extension is copied");
    }
    browser_data::profiles::Profiles::change(&list, move |profiles| profiles.remove(&work))
        .unwrap();
    cx.run_until_parked();

    assert!(!kept.exists(), "what was copied is deleted");
    page.update(cx, |page, _| {
        assert!(page.problem().as_ref().unwrap().contains("removed"));
    });
}

fn extension_source(folder: &Path) -> std::path::PathBuf {
    let source = folder.join("source");
    std::fs::create_dir_all(&source).unwrap();
    let manifest = r#"{
        "manifest_version": 3, "name": "Notes", "version": "1.2",
        "permissions": ["storage"], "host_permissions": ["https://a.test/*"],
        "action": { "default_popup": "popup.html" }
    }"#;
    std::fs::write(source.join("manifest.json"), manifest).unwrap();
    std::fs::write(source.join("popup.html"), "hello").unwrap();
    source
}

#[gpui::test]
async fn an_extension_is_added_only_once_agreed_to_and_can_be_removed(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let source = extension_source(folder.path());
    let log = init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    add_tab(&workspace, "https://a.test", cx);
    let installed = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            browser_profiles::global(cx)
                .read(cx)
                .extensions(&ProfileId::default())
                .to_vec()
        })
    };
    let page =
        cx.update(|window, cx| cx.new(|cx| ExtensionsPage::new(workspace.downgrade(), window, cx)));

    page.update(cx, |page, cx| page.offer_folder(source, cx));
    cx.run_until_parked();
    assert!(page.read_with(cx, |page, _| page.offered.is_some()));
    assert!(installed(cx).is_empty() && log.borrow().renewed_extensions.is_empty());

    page.update_in(cx, |page, window, cx| page.add_offered(window, cx));
    cx.run_until_parked();
    let added = installed(cx);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].popup.as_deref(), Some("popup.html"));
    assert!(added[0].folder.starts_with(folder.path()));
    assert_eq!(log.borrow().renewed_extensions, [Some(added[0].id.clone())]);
    assert_eq!(log.borrow().extensions.last().unwrap(), &["Notes"]);

    // The page after it has it from the start.
    add_tab(&workspace, "https://b.test", cx);
    assert_eq!(log.borrow().extensions.last().unwrap(), &["Notes"]);

    page.update_in(cx, |page, window, cx| {
        page.remove(added[0].clone(), window, cx)
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(installed(cx).is_empty() && !added[0].folder.exists());
    assert!(log.borrow().extensions.last().unwrap().is_empty());
}

#[gpui::test]
async fn an_extension_page_is_shown_only_for_an_extension_the_profile_has(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let source = extension_source(folder.path());
    init_in(folder.path(), cx);
    let into = cx
        .update(|cx| {
            browser_profiles::global(cx)
                .read(cx)
                .extensions_folder(&ProfileId::default())
        })
        .unwrap();
    let id = browser_data::install_folder(&source, &into).unwrap().id;
    let (workspace, cx) = test_workspace(cx).await;
    let view = add_tab(&workspace, "https://a.test", cx);

    let mut go = |url: String| {
        view.update_in(cx, |view, window, cx| {
            view.handle_page_event(PageEvent::UrlChanged(url), window, cx);
            view.url().to_string()
        })
    };
    let other = format!("chrome-extension://{}/popup.html", "a".repeat(32));
    assert_eq!(go(other), "https://a.test");
    let own = format!("chrome-extension://{id}/popup.html");
    assert_eq!(go(own.clone()), own);
}

#[gpui::test]
async fn a_store_link_is_asked_for_with_the_browsers_version(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    init_in(folder.path(), cx);
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    cx.update(|cx| {
        let asked = asked.clone();
        cx.set_http_client(FakeHttpClient::create(move |request| {
            asked.lock().unwrap().push(request.uri().to_string());
            async { Ok(Response::builder().body(AsyncBody::from("not a package"))?) }
        }));
    });
    let (workspace, cx) = test_workspace(cx).await;
    let page =
        cx.update(|window, cx| cx.new(|cx| ExtensionsPage::new(workspace.downgrade(), window, cx)));
    let fetch = |link: &str, cx: &mut VisualTestContext| {
        page.update_in(cx, |page, window, cx| {
            page.source
                .update(cx, |field, cx| field.set_text(link, window, cx));
            page.fetch(window, cx);
        });
        cx.run_until_parked();
        page.update(cx, |page, _| page.problem().clone())
    };

    let elsewhere = fetch(
        "https://evil.test/detail/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        cx,
    );
    assert!(elsewhere.unwrap().contains("Chrome Web Store"));
    assert!(asked.lock().unwrap().is_empty());

    let id = "fmkadmapgofadopljbjfkapdkoienihi";
    let link = format!("https://chromewebstore.google.com/detail/react-developer-tools/{id}");
    assert!(fetch(&link, cx).is_some(), "what came is no package");
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("prodversion=140.0.1.2") && asked[0].contains(id));
    assert!(page.read_with(cx, |page, _| page.offered.is_none()));
}

#[gpui::test]
async fn the_window_opens_at_a_page_and_turns_to_others(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    init_in(folder.path(), cx);
    let (workspace, cx) = test_workspace(cx).await;
    let page_shown = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            let manager = workspace.active_modal::<BrowserManager>(cx)?;
            Some(manager.read(cx).page)
        })
    };

    cx.update(|window, cx| window.dispatch_action(Box::new(ManageBrowser), cx));
    assert_eq!(page_shown(cx), Some(Page::Profiles));
    for page in Page::ALL {
        cx.update(|window, cx| open_page(page, window, cx));
        assert_eq!(page_shown(cx), Some(page));
    }
    cx.dispatch_action(menu::Cancel);
    assert_eq!(page_shown(cx), None);
}
