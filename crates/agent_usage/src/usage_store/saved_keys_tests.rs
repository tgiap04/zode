use std::sync::{Arc, Mutex};

use futures::channel::oneshot;
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};
use http_client::{AsyncBody, FakeHttpClient, Request, Response};
use workspace::{StatusBarSettings, item::Settings as _};
use zeroize::Zeroizing;

use super::{super::tests::init_settings, *};
use crate::{
    Balance, DEEPSEEK_AGENT_ID, MINIMAX_AGENT_ID, ZCODE_AGENT_ID, usage_keychain::KeychainPrompts,
    usage_machine::Machine, usage_schedule::Plan, usage_test_keychain::MemoryKeychain,
};

type Gate = Arc<Mutex<Vec<oneshot::Receiver<()>>>>;

struct Bench {
    store: Entity<AgentUsageStore>,
    keychain: Arc<MemoryKeychain>,
    /// The address and `authorization` of each request.
    asked: Arc<Mutex<Vec<(String, String)>>>,
    /// A request waits for one of these, while there is one.
    gate: Gate,
    _home: tempfile::TempDir,
}

/// A store with a machine of its own, over a memory keychain and a DeepSeek
/// that answers the length of the key it was sent.
fn bench(cx: &mut TestAppContext) -> Bench {
    init_settings(cx);
    let keychain = MemoryKeychain::install(cx);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let gate = Gate::default();
    let (heard, held) = (asked.clone(), gate.clone());
    let server = FakeHttpClient::create(move |request: Request<AsyncBody>| {
        let authorization = request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let total = authorization.len();
        heard
            .lock()
            .unwrap()
            .push((request.uri().to_string(), authorization));
        let wait = held.lock().unwrap().pop();
        async move {
            if let Some(wait) = wait {
                wait.await.ok();
            }
            let body = format!(
                r#"{{"is_available":true,"balance_infos":[{{"currency":"USD",
                "total_balance":"{total}","granted_balance":"0","topped_up_balance":"{total}"}}]}}"#
            );
            Ok(Response::builder().body(AsyncBody::from(body))?)
        }
    });
    cx.update(|cx| cx.set_http_client(server));
    let home = tempfile::tempdir().unwrap();
    let machine = Machine::test(home.path(), &[]);
    let store = cx.new(|_| {
        let mut store = AgentUsageStore::test_new();
        store.stand_in_machine(machine);
        store
    });
    cx.update(|cx| cx.set_global(GlobalAgentUsageStore(store.clone())));
    Bench {
        store,
        keychain,
        asked,
        gate,
        _home: home,
    }
}

impl Bench {
    fn save(&self, secret: SavedSecret, value: &str, cx: &mut TestAppContext) -> Result<()> {
        let value = Zeroizing::new(value.to_string());
        let saved = cx.update(|cx| save_usage_secret(secret, value, cx));
        cx.run_until_parked();
        cx.foreground_executor().block_test(saved)
    }

    fn delete(&self, secret: SavedSecret, cx: &mut TestAppContext) {
        let deleted = cx.update(|cx| delete_usage_secret(secret, cx));
        cx.run_until_parked();
        cx.foreground_executor().block_test(deleted).unwrap();
    }

    fn read_everything(&self, cx: &mut TestAppContext) {
        self.store.update(cx, |store, cx| {
            let agents = store.shown_agents(StatusBarSettings::get_global(cx));
            store.read(Plan { agents, full: true }, true, false, cx);
        });
        cx.run_until_parked();
    }

    /// The dollars DeepSeek's source shows.
    fn balance(&self, cx: &mut TestAppContext) -> Option<i64> {
        self.store.read_with(cx, |store, _| dollars(store))
    }

    fn hosts_asked(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .filter_map(|(url, _)| url.split('/').nth(2).map(str::to_string))
            .collect()
    }
}

fn dollars(store: &AgentUsageStore) -> Option<i64> {
    let source = store
        .source_states()
        .into_iter()
        .find(|source| source.agent.as_ref() == DEEPSEEK_AGENT_ID)?;
    match source.balance? {
        Balance::Prepaid(prepaid) => Some(prepaid.entries.first()?.total.minor / 100),
        _ => None,
    }
}

fn update_settings(cx: &mut TestAppContext, change: impl FnOnce(&mut settings::SettingsContent)) {
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, change);
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn a_saved_key_is_read_with_at_once_and_a_deleted_one_forgotten(cx: &mut TestAppContext) {
    let bench = bench(cx);

    bench
        .save(SavedSecret::DeepSeekApiKey, " sk-made-up \n", cx)
        .unwrap();

    assert!(!bench.keychain.urls().is_empty());
    assert_eq!(bench.asked.lock().unwrap()[0].1, "Bearer sk-made-up");
    assert_eq!(bench.balance(cx), Some("Bearer sk-made-up".len() as i64));

    bench.delete(SavedSecret::DeepSeekApiKey, cx);

    assert_eq!(bench.keychain.urls(), Vec::<String>::new());
    assert_eq!(bench.balance(cx), None);
    assert_eq!(bench.hosts_asked().len(), 1, "with no key nothing is asked");
}

/// The answer to a request made with the key before is of another account.
#[gpui::test]
async fn an_answer_for_a_key_since_replaced_is_never_shown(cx: &mut TestAppContext) {
    let bench = bench(cx);
    let (release, wait) = oneshot::channel();
    bench.gate.lock().unwrap().push(wait);
    bench.save(SavedSecret::DeepSeekApiKey, "a", cx).unwrap();
    assert_eq!(bench.hosts_asked().len(), 1, "a read is under way");
    let shown = Arc::new(Mutex::new(Vec::new()));
    let seen = shown.clone();
    let _watch = cx.update(|cx| {
        cx.observe(&bench.store, move |store, cx| {
            seen.lock().unwrap().extend(dollars(store.read(cx)));
        })
    });

    bench.save(SavedSecret::DeepSeekApiKey, "abc", cx).unwrap();
    release.send(()).ok();
    cx.run_until_parked();

    let new = "Bearer abc".len() as i64;
    assert_eq!(bench.balance(cx), Some(new));
    assert!(
        shown.lock().unwrap().iter().all(|dollars| *dollars == new),
        "{shown:?}"
    );
}

#[gpui::test]
async fn what_cannot_be_saved_is_refused_and_nothing_is_written(cx: &mut TestAppContext) {
    let bench = bench(cx);
    for (secret, value, message) in [
        (
            SavedSecret::DeepSeekApiKey,
            "  ",
            "DeepSeek API key is required",
        ),
        (
            SavedSecret::DeepSeekApiKey,
            "one\ntwo",
            "DeepSeek API key must be a single line",
        ),
        (
            SavedSecret::MiniMaxCookie,
            "",
            "MiniMax session cookie is required",
        ),
        (
            SavedSecret::DeepSeekApiKey,
            "sk-made\u{200b}-up",
            "DeepSeek API key has a character that cannot be sent, such as an invisible space",
        ),
        (
            SavedSecret::MiniMaxCookie,
            "_token=made\u{200b}up; theme=dark",
            "MiniMax session cookie has a character that cannot be sent, such as an invisible space",
        ),
        (
            SavedSecret::OpenCodeGoCookie,
            "auth=made\u{200b}up",
            "OpenCode Go session cookie has a character that cannot be sent, such as an invisible \
             space",
        ),
    ] {
        let refused = bench.save(secret, value, cx).unwrap_err();

        assert_eq!(refused.to_string(), message);
        assert_eq!(bench.keychain.urls(), Vec::<String>::new());
    }

    // A browser's export of a cookie runs over several lines.
    bench
        .save(SavedSecret::MiniMaxCookie, "_token: \"a\"\nb: \"c\"", cx)
        .unwrap();
    let urls = bench.keychain.urls();
    assert!(
        urls.iter()
            .all(|url| url.starts_with("zode-agent-usage://minimax/cookie")),
        "{urls:?}"
    );

    bench
        .keychain
        .locked
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let failed = bench
        .save(SavedSecret::GlmCodingPlanApiKey, "made-up-secret", cx)
        .unwrap_err();
    assert!(!format!("{failed:?}").contains("made-up-secret"));
}

#[gpui::test]
async fn a_change_of_how_an_agent_is_read_reads_that_agent_again(cx: &mut TestAppContext) {
    let bench = bench(cx);
    bench
        .save(SavedSecret::GlmCodingPlanApiKey, "made-up-glm", cx)
        .unwrap();
    bench
        .save(SavedSecret::MiniMaxApiKey, "made-up-minimax", cx)
        .unwrap();
    bench
        .store
        .update(cx, |store, cx| store.follow_settings(cx));
    let before = bench.hosts_asked().len();
    let since = || bench.hosts_asked().split_off(before);

    update_settings(cx, |content| {
        let glm = content.agent_usage.get_or_insert_default();
        glm.glm.get_or_insert_default().plan_site = Some(settings::GlmPlanSite::Bigmodel);
    });
    assert_eq!(since(), ["open.bigmodel.cn"]);

    update_settings(cx, |content| {
        let usage = content.agent_usage.get_or_insert_default();
        usage.minimax.get_or_insert_default().endpoint = Some(settings::MiniMaxEndpoint::Cn);
    });
    assert_eq!(since(), ["open.bigmodel.cn", "www.minimaxi.com"]);

    // A setting of something else reads nothing again.
    update_settings(cx, |content| {
        let status_bar = content.status_bar.get_or_insert_default();
        status_bar.agent_usage_format = Some("x".into());
    });
    assert_eq!(since().len(), 2);
}

#[gpui::test]
async fn a_switched_off_agent_is_not_asked(cx: &mut TestAppContext) {
    let bench = bench(cx);
    update_settings(cx, |content| {
        let status_bar = content.status_bar.get_or_insert_default();
        status_bar.deepseek_usage_button = Some(false);
    });

    bench
        .save(SavedSecret::DeepSeekApiKey, "sk-made-up", cx)
        .unwrap();
    bench.read_everything(cx);

    assert_eq!(bench.hosts_asked(), Vec::<String>::new());
    assert_eq!(bench.balance(cx), None);
}

/// Whether each of the three agents read with a saved secret shows a failure.
fn failing(bench: &Bench, cx: &mut TestAppContext) -> Vec<String> {
    bench.store.read_with(cx, |store, _| {
        store
            .source_states()
            .into_iter()
            .filter(|source| {
                [DEEPSEEK_AGENT_ID, ZCODE_AGENT_ID, MINIMAX_AGENT_ID]
                    .contains(&source.agent.as_ref())
            })
            .filter(|source| source.failure.is_some())
            .map(|source| source.agent.to_string())
            .collect()
    })
}

#[gpui::test]
async fn a_keyring_that_cannot_be_opened_troubles_nobody_who_saved_nothing(
    cx: &mut TestAppContext,
) {
    let bench = bench(cx);
    bench
        .keychain
        .locked
        .store(true, std::sync::atomic::Ordering::SeqCst);

    bench.read_everything(cx);

    assert_eq!(failing(&bench, cx), Vec::<String>::new());
    assert_eq!(bench.keychain.reads(), 0);
}

#[gpui::test]
async fn a_refused_prompt_comes_back_only_when_a_person_presses(cx: &mut TestAppContext) {
    for whole_bar in [false, true] {
        let bench = bench(cx);
        bench
            .save(SavedSecret::DeepSeekApiKey, "sk-made-up", cx)
            .unwrap();
        cx.update(crate::usage_secrets::forget_held);
        let locked = |value| {
            bench
                .keychain
                .locked
                .store(value, std::sync::atomic::Ordering::SeqCst)
        };
        locked(true);
        let before = bench.keychain.reads();

        bench.read_everything(cx);
        bench.read_everything(cx);

        assert_eq!(bench.keychain.reads(), before + 1, "{whole_bar}");
        assert_eq!(failing(&bench, cx), [DEEPSEEK_AGENT_ID]);
        assert_eq!(bench.balance(cx), None);

        locked(false);
        bench.read_everything(cx);
        assert_eq!(bench.keychain.reads(), before + 1, "nobody pressed");

        bench.store.update(cx, |store, cx| {
            if whole_bar {
                store.refresh_now(cx);
            } else {
                store.refresh_agent(&AgentId::new(DEEPSEEK_AGENT_ID), true, cx);
            }
        });
        cx.run_until_parked();

        assert_eq!(failing(&bench, cx), Vec::<String>::new(), "{whole_bar}");
        assert_eq!(bench.balance(cx), Some("Bearer sk-made-up".len() as i64));
    }
}

/// Saving a key is no press of refresh: a prompt of Claude's left unanswered
/// stays left.
#[gpui::test]
async fn saving_a_key_raises_no_prompt_left_unanswered_before(cx: &mut TestAppContext) {
    let bench = bench(cx);
    let home = tempfile::tempdir().unwrap();
    let executor = cx.background_executor.clone();
    let prompts = cx.update(|cx| cx.default_global::<KeychainPrompts>().clone());
    let asked = async || {
        prompts
            .ask(
                None,
                home.path(),
                &executor,
                || futures::future::ready(()),
                |_| true,
            )
            .await
            .is_some()
    };
    assert!(asked().await);

    bench
        .save(SavedSecret::DeepSeekApiKey, "sk-made-up", cx)
        .unwrap();
    bench.delete(SavedSecret::DeepSeekApiKey, cx);

    assert!(!asked().await);
}

#[gpui::test]
async fn whether_a_secret_is_saved_is_told_without_opening_the_keychain(cx: &mut TestAppContext) {
    let bench = bench(cx);
    let saved = |cx: &mut TestAppContext| {
        cx.update(|cx| saved_usage_secret(SavedSecret::DeepSeekApiKey, cx))
            .unwrap()
    };
    assert_eq!(saved(cx), SecretState::NotSaved);

    bench
        .save(SavedSecret::DeepSeekApiKey, "sk-made-up", cx)
        .unwrap();
    let reads = bench.keychain.reads();
    assert_eq!(saved(cx), SecretState::Saved);
    assert_eq!(bench.keychain.reads(), reads);

    bench.keychain.refuse_deletes(Some("/head"));
    let deleted = cx.update(|cx| delete_usage_secret(SavedSecret::DeepSeekApiKey, cx));
    cx.run_until_parked();
    let refused = cx.foreground_executor().block_test(deleted).unwrap_err();

    assert!(
        !format!("{refused:?}").contains("sk-made-up"),
        "{refused:?}"
    );
    assert_eq!(saved(cx), SecretState::NotRemoved);
    assert_eq!(bench.balance(cx), None, "what was not deleted is not used");
}

#[gpui::test]
async fn a_change_of_the_opencode_workspace_reads_opencode_again(cx: &mut TestAppContext) {
    let bench = bench(cx);
    bench
        .save(SavedSecret::OpenCodeGoCookie, "auth=made-up", cx)
        .unwrap();
    bench
        .store
        .update(cx, |store, cx| store.follow_settings(cx));
    let before = bench.asked.lock().unwrap().len();

    update_settings(cx, |content| {
        let usage = content.agent_usage.get_or_insert_default();
        usage.opencode_go.get_or_insert_default().workspace_id = Some("wrk_1".into());
    });

    let asked = bench.asked.lock().unwrap();
    assert_eq!(
        asked.get(before).map(|(url, _)| url.as_str()),
        Some("https://opencode.ai/console/api/go/status")
    );
}

/// A value held for an agent nobody reads is one more copy of it for nothing.
#[gpui::test]
async fn a_switched_off_agent_s_key_is_no_longer_held(cx: &mut TestAppContext) {
    let bench = bench(cx);
    bench
        .save(SavedSecret::DeepSeekApiKey, "sk-made-up", cx)
        .unwrap();
    bench
        .store
        .update(cx, |store, cx| store.follow_settings(cx));
    let switch = |on, cx: &mut TestAppContext| {
        update_settings(cx, move |content| {
            content
                .status_bar
                .get_or_insert_default()
                .deepseek_usage_button = Some(on);
        });
    };
    switch(false, cx);
    let before = bench.keychain.reads();

    switch(true, cx);
    bench.read_everything(cx);

    assert!(bench.keychain.reads() > before);
    assert_eq!(bench.balance(cx), Some("Bearer sk-made-up".len() as i64));
}

/// The card saves whether or not the agent is read.
#[gpui::test]
async fn a_key_saved_while_its_agent_is_off_is_not_held(cx: &mut TestAppContext) {
    let bench = bench(cx);
    bench
        .store
        .update(cx, |store, cx| store.follow_settings(cx));
    let switch = |on, cx: &mut TestAppContext| {
        update_settings(cx, move |content| {
            content
                .status_bar
                .get_or_insert_default()
                .deepseek_usage_button = Some(on);
        });
    };
    switch(false, cx);
    bench
        .save(SavedSecret::DeepSeekApiKey, "sk-made-up", cx)
        .unwrap();
    let before = bench.keychain.reads();

    switch(true, cx);
    bench.read_everything(cx);

    assert!(bench.keychain.reads() > before);
    assert_eq!(bench.balance(cx), Some("Bearer sk-made-up".len() as i64));
}
