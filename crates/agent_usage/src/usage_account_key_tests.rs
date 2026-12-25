//! Whose the held numbers are, for each agent whose sign-in or key can change
//! between two reads. Everything here is made up.

use std::{path::Path, sync::Arc};

use base64::Engine as _;
use gpui::TestAppContext;
use serde_json::json;

use crate::{
    Outcome, SourceState, antigravity, cursor, deepseek, gemini, grok, kimi, minimax, opencode_go,
    usage_agents::LocalAgent,
    usage_machine::Machine,
    usage_secrets::{API_KEY, COOKIE},
    usage_test_cli::{FakePrograms, exited, printed},
    usage_test_server::{Server, handed},
    zcode_credentials::tests::write,
};

/// What an agent is read with: who is signed in, and which of the tokens the
/// CLI has renewed since.
#[derive(Clone, Copy)]
struct SignedIn {
    who: &'static str,
    renewal: u32,
    /// Which token the CLI renews with, that a renewal can change too.
    renewed_with: u32,
    /// Its files say who it is.
    named: bool,
}

const A: SignedIn = SignedIn {
    who: "made-up-a",
    renewal: 1,
    renewed_with: 1,
    named: true,
};
const A_RENEWED: SignedIn = SignedIn {
    renewal: 2,
    renewed_with: 2,
    ..A
};
const B: SignedIn = SignedIn {
    who: "made-up-b",
    renewal: 1,
    renewed_with: 1,
    named: true,
};

impl SignedIn {
    fn jwt(self) -> String {
        let encode = |text: String| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text);
        format!(
            "{}.{}.signature",
            encode(r#"{"alg":"none"}"#.to_string()),
            encode(json!({"sub": self.who, "jti": self.renewal}).to_string())
        )
    }

    fn opaque(self) -> String {
        format!("{}-{}", self.who, self.renewal)
    }
}

const QUOTAS: &[(&str, &str)] = &[
    ("kimi.com", r#"{"usage":{"limit":"100","used":"20"}}"#),
    (
        "grok.com",
        r#"{"config":{"creditUsagePercent":20,"billingPeriodEnd":"2099-01-08T00:00:00Z"}}"#,
    ),
    (":loadCodeAssist", r#"{"cloudaicompanionProject":"p"}"#),
    (
        ":retrieveUserQuota",
        r#"{"buckets":[{"remainingFraction":0.6,"resetTime":"2099-01-08T00:00:00Z","modelId":"m"}]}"#,
    ),
    (
        "cursor.com",
        r#"{"billingCycleStart":"2026-12-01T00:00:00Z","billingCycleEnd":"2099-01-01T00:00:00Z",
            "membershipType":"pro","individualUsage":{"plan":{"enabled":true,"used":10,"limit":100,"totalPercentUsed":10}}}"#,
    ),
    (
        "opencode.ai",
        r#"{"usage":{"rolling":{"percent":12},"weekly":{"percent":40}}}"#,
    ),
    (
        "deepseek.com",
        r#"{"is_available":true,"balance_infos":[{"currency":"USD","total_balance":"3",
            "granted_balance":"1.00","topped_up_balance":"2.00"}]}"#,
    ),
    (
        "minimax.io",
        r#"{"base_resp":{"status_code":0},"model_remains":[{"model_name":"general",
            "current_interval_remaining_percent":75,"start_time":1,"end_time":4070908800000}]}"#,
    ),
];

fn server(answers: bool) -> Server {
    if !answers {
        return Server::always(429, "");
    }
    Server::new(|sent| {
        let body = QUOTAS
            .iter()
            .find(|(url, _)| sent.url.contains(url))
            .map(|(_, body)| *body);
        crate::usage_test_server::answer(200, body.unwrap_or_default())
    })
}

fn installed(name: &'static str) -> Arc<FakePrograms> {
    Arc::new(FakePrograms::new(vec![(name, "made-up".into())], |_| {
        exited(1, "", "")
    }))
}

fn agy(answers: bool) -> Arc<FakePrograms> {
    Arc::new(FakePrograms::new(
        vec![("agy", "made-up-agy".into())],
        move |call| {
            if call.args == ["--version"] {
                printed("1.6.1")
            } else if answers {
                assert_eq!(call.limit, 1024 * 1024);
                let bucket = json!({"id": "w", "window": "weekly", "remaining_fraction": 0.5,
                    "reset_time": "2099-12-26T09:45:57Z"});
                let data = json!({"groups": [{"name": "Gemini Models", "buckets": [bucket]}]});
                let command = json!({"name": "usage", "data": data});
                printed(&json!({"status": "SUCCESS", "command": command}).to_string())
            } else {
                exited(1, "", "something else went wrong")
            }
        },
    ))
}

async fn read(
    agent: LocalAgent,
    home: &Path,
    signed_in: SignedIn,
    answers: bool,
    cx: &TestAppContext,
) -> Outcome {
    let server = server(answers);
    let reach = server.reach(cx);
    let machine = |name| Machine::test(home, &[]).with_programs(installed(name).programs());
    let no_home = Machine::test("no-home-under-test", &[]);
    match agent {
        LocalAgent::Kimi => {
            write(
                &home.join(".kimi-code/credentials/kimi-code.json"),
                json!({
                    "access_token": if signed_in.named { signed_in.jwt() } else { signed_in.opaque() },
                    "refresh_token": format!("{}-{}", signed_in.who, signed_in.renewed_with),
                    "expires_at": 4_070_908_800_i64,
                })
                .to_string(),
            );
            kimi::fetch(reach, handed(machine("kimi"), &[])).await
        }
        LocalAgent::Grok => {
            write(
                &home.join(".grok/auth.json"),
                json!({"https://auth.x.ai::client": {
                    "key": signed_in.opaque(), "user_id": signed_in.named.then_some(signed_in.who),
                    "refresh_token": format!("{}-{}", signed_in.who, signed_in.renewed_with),
                    "expires_at": "2099-01-01T00:00:00Z",
                }})
                .to_string(),
            );
            grok::fetch(reach, handed(machine("grok"), &[])).await
        }
        LocalAgent::Gemini => {
            let credentials = gemini::parse_credentials(
                &json!({
                    "access_token": signed_in.opaque(),
                    "id_token": signed_in.named.then(|| signed_in.jwt()),
                    "refresh_token": format!("{}-{}", signed_in.who, signed_in.renewed_with), "expiry_date": 4_070_908_800_000_i64,
                })
                .to_string(),
            )
            .expect("a sign-in");
            gemini::read_with(&credentials, None, reach.http_client, reach.executor).await
        }
        LocalAgent::Cursor => {
            let token = cursor::parse_token(&signed_in.jwt()).expect("a token");
            cursor::read_with(&token, reach.http_client, reach.executor).await
        }
        LocalAgent::Antigravity => {
            write(
                &home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
                json!({"token": {
                    "access_token": signed_in.opaque(), "refresh_token": signed_in.who,
                }})
                .to_string(),
            );
            antigravity::read(&agy(answers).programs(), home, reach.executor).await
        }
        LocalAgent::OpenCodeGo => {
            opencode_go::fetch(reach, handed(no_home, &[(API_KEY, signed_in.who)])).await
        }
        LocalAgent::DeepSeek => {
            deepseek::fetch(reach, handed(no_home, &[(API_KEY, signed_in.who)])).await
        }
        LocalAgent::MiniMax => {
            let cookie = format!("_token={}", signed_in.who);
            minimax::fetch(reach, handed(no_home, &[(COOKIE, &cookie)])).await
        }
        _ => panic!("not one of these"),
    }
}

const AGENTS: [LocalAgent; 8] = [
    LocalAgent::Kimi,
    LocalAgent::Grok,
    LocalAgent::Gemini,
    LocalAgent::Cursor,
    LocalAgent::Antigravity,
    LocalAgent::OpenCodeGo,
    LocalAgent::DeepSeek,
    LocalAgent::MiniMax,
];

fn shows_numbers(source: &SourceState) -> bool {
    !source.windows.is_empty() || source.balance.is_some() || source.plan.is_some()
}

#[gpui::test]
async fn numbers_stay_under_a_failure_of_their_own_account_alone(cx: &mut TestAppContext) {
    let now = chrono::Utc::now();
    let mut wrong = Vec::new();
    for agent in AGENTS {
        for (next, stay) in [(A, true), (A_RENEWED, true), (B, false)] {
            let home = tempfile::tempdir().unwrap();
            let mut source = SourceState::new(project::AgentId::new(agent.row().id));
            let good = read(agent, home.path(), A, true, cx).await;
            assert!(matches!(good, Outcome::Windows(_)), "{agent:?}: {good:?}");
            source.apply(good, now);
            assert!(shows_numbers(&source), "{agent:?}");

            let failed = read(agent, home.path(), next, false, cx).await;
            assert!(matches!(failed, Outcome::Keep(_)), "{agent:?}: {failed:?}");
            source.apply(failed, now);
            if shows_numbers(&source) != stay {
                wrong.push((agent, next.who, next.renewal));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A file can say who is signed in at one read and not at the next, and what is
/// the same in both tells then.
#[gpui::test]
async fn an_account_whose_id_comes_and_goes_is_the_same_one(cx: &mut TestAppContext) {
    let unnamed = |signed_in| SignedIn {
        named: false,
        renewal: 2,
        ..signed_in
    };
    let mut wrong = Vec::new();
    for agent in [LocalAgent::Kimi, LocalAgent::Grok, LocalAgent::Gemini] {
        for (before, after, stay) in [
            (A, unnamed(A), true),
            (unnamed(A), A, true),
            (A, unnamed(B), false),
            (unnamed(A), B, false),
        ] {
            let home = tempfile::tempdir().unwrap();
            let mut source = SourceState::new(project::AgentId::new(agent.row().id));
            let now = chrono::Utc::now();
            source.apply(read(agent, home.path(), before, true, cx).await, now);
            assert!(shows_numbers(&source), "{agent:?}");
            source.apply(read(agent, home.path(), after, false, cx).await, now);
            if shows_numbers(&source) != stay {
                wrong.push((agent, before.named, after.who));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The CLI rewrites its file as it renews the sign-in, and a read can come upon
/// half of it. That names nobody, so it says nothing against the numbers.
#[gpui::test]
async fn numbers_stay_while_a_sign_in_file_is_being_written(cx: &mut TestAppContext) {
    let now = chrono::Utc::now();
    let mut wrong = Vec::new();
    for (agent, file) in [
        (LocalAgent::Kimi, ".kimi-code/credentials/kimi-code.json"),
        (LocalAgent::Grok, ".grok/auth.json"),
        (LocalAgent::Gemini, ".gemini/oauth_creds.json"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join(file);
        let broken = async || {
            write(&file, "{\"access_tok");
            let reach = server(true).reach(cx);
            let machine = |name| {
                let programs = installed(name).programs();
                Machine::test(home.path(), &[]).with_programs(programs)
            };
            match agent {
                LocalAgent::Kimi => kimi::fetch(reach, handed(machine("kimi"), &[])).await,
                LocalAgent::Grok => grok::fetch(reach, handed(machine("grok"), &[])).await,
                _ => gemini::fetch_from(file.clone(), reach.http_client, reach.executor).await,
            }
        };
        let mut source = SourceState::new(project::AgentId::new(agent.row().id));
        source.apply(read(agent, home.path(), A, true, cx).await, now);
        assert!(shows_numbers(&source), "{agent:?}");

        source.apply(broken().await, now);
        if !shows_numbers(&source) || source.failure.is_none() {
            wrong.push((agent, "half a file"));
            continue;
        }
        // Whoever signed in meanwhile is told from the one before all the same.
        source.apply(read(agent, home.path(), B, false, cx).await, now);
        if shows_numbers(&source) {
            wrong.push((agent, "another account after it"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
