//! What `security` and `secret-tool` answer, from made-up programs.

use std::{sync::Arc, time::Duration};

use gpui::TestAppContext;

use super::*;
use crate::{
    usage_cli::{Call, NotRun, Ran},
    usage_test_cli::{FakePrograms, exited, printed},
};

const ITEM: Item = Item {
    service: "ai.mistral.vibe",
    account: "MISTRAL_API_KEY",
};

fn tool(
    name: &'static str,
    respond: impl Fn(&Call) -> Result<Ran, NotRun> + Send + Sync + 'static,
) -> Arc<FakePrograms> {
    Arc::new(FakePrograms::new(vec![(name, name.into())], respond))
}

/// What an answer amounts to.
fn said(answer: Answer) -> String {
    match answer {
        Ok(Lookup::Found(secret)) => format!("found {}", secret.as_str()),
        Ok(Lookup::Missing) => "missing".to_string(),
        Ok(Lookup::ToolMissing) => "no tool".to_string(),
        Err(Unreadable) => "unreadable".to_string(),
    }
}

async fn security_says(
    programs: &Arc<FakePrograms>,
    prompts: &KeychainPrompts,
    secret: bool,
    cx: &TestAppContext,
) -> String {
    let programs = programs.programs();
    let executor = cx.executor();
    let through = Through {
        programs: &programs,
        prompts,
        executor: &executor,
    };
    said(security(&through, ITEM, secret).await)
}

async fn secret_tool_says(programs: &Arc<FakePrograms>, cx: &TestAppContext) -> String {
    let programs = programs.programs();
    let prompts = KeychainPrompts::default();
    let executor = cx.executor();
    let through = Through {
        programs: &programs,
        prompts: &prompts,
        executor: &executor,
    };
    said(secret_tool(&through, ITEM).await)
}

#[gpui::test]
async fn security_is_asked_for_one_entry(cx: &mut TestAppContext) {
    let prompts = KeychainPrompts::default();
    let found = tool("/usr/bin/security", |_| printed("made-up-secret\n"));
    assert_eq!(
        security_says(&found, &prompts, true, cx).await,
        "found made-up-secret"
    );
    security_says(&found, &prompts, false, cx).await;
    assert_eq!(
        found.runs(),
        [
            "find-generic-password -s ai.mistral.vibe -a MISTRAL_API_KEY -w",
            "find-generic-password -s ai.mistral.vibe -a MISTRAL_API_KEY",
        ]
    );
    assert_eq!(
        found.calls()[0].program,
        std::path::Path::new("/usr/bin/security")
    );
    assert_eq!(found.calls()[0].deadline, Duration::from_secs(5));

    let absent = tool("/usr/bin/security", |_| exited(44, "", "not found"));
    assert_eq!(security_says(&absent, &prompts, true, cx).await, "missing");
    let empty = tool("/usr/bin/security", |_| printed("\n"));
    assert_eq!(security_says(&empty, &prompts, true, cx).await, "missing");
}

#[gpui::test]
async fn an_entry_nobody_answered_for_is_not_asked_about_again(cx: &mut TestAppContext) {
    let refusals: [fn(&Call) -> Result<Ran, NotRun>; 2] =
        [|_| exited(128, "", "cancelled"), |_| Err(NotRun::TimedOut)];
    for respond in refusals {
        let prompts = KeychainPrompts::default();
        let refused = tool("/usr/bin/security", respond);
        assert_eq!(
            security_says(&refused, &prompts, true, cx).await,
            "unreadable"
        );
        assert_eq!(
            security_says(&refused, &prompts, true, cx).await,
            "unreadable"
        );
        assert_eq!(refused.runs().len(), 1);

        prompts.clear();
        security_says(&refused, &prompts, true, cx).await;
        assert_eq!(refused.runs().len(), 2, "a person asked");
    }
}

#[gpui::test]
async fn secret_tool_is_searched_without_unlocking(cx: &mut TestAppContext) {
    let found = tool("secret-tool", |_| {
        printed(
            "[/org/freedesktop/secrets/collection/login/1]\nlabel = x\nsecret = made-up-secret\n",
        )
    });
    assert_eq!(secret_tool_says(&found, cx).await, "found made-up-secret");
    assert_eq!(
        found.runs(),
        ["search service ai.mistral.vibe username MISTRAL_API_KEY"]
    );
    assert_eq!(found.calls()[0].deadline, Duration::from_secs(5));
    assert!(
        found.calls()[0].env.contains(&("LC_ALL", "C".into())),
        "the secret service's own environment"
    );

    let locked = tool("secret-tool", |_| {
        printed("[/org/freedesktop/secrets/collection/login/1]\nlabel = x\n")
    });
    assert_eq!(secret_tool_says(&locked, cx).await, "unreadable");
    let none = tool("secret-tool", |_| printed(""));
    assert_eq!(secret_tool_says(&none, cx).await, "missing");
    let failing = tool("secret-tool", |_| exited(1, "", "no bus"));
    assert_eq!(secret_tool_says(&failing, cx).await, "unreadable");
    let silent = tool("secret-tool", |_| Err(NotRun::TimedOut));
    assert_eq!(secret_tool_says(&silent, cx).await, "unreadable");
    let absent = Arc::new(FakePrograms::default());
    assert_eq!(secret_tool_says(&absent, cx).await, "no tool");
}

#[test]
fn a_windows_secret_is_utf16() {
    let decoded = |bytes: &[u8]| from_utf16le(bytes).map(|secret| secret.to_string());
    assert_eq!(decoded(b"a\0b\0").as_deref(), Some("ab"));
    assert_eq!(decoded(b"a\0b"), None, "a half unit");
    assert_eq!(decoded(&[0x00, 0xD8]), None, "a lone surrogate");
}

#[gpui::test]
async fn a_test_build_reads_no_keyring(cx: &mut TestAppContext) {
    let programs = Programs::default();
    let prompts = KeychainPrompts::default();
    let executor = cx.executor();
    let through = Through {
        programs: &programs,
        prompts: &prompts,
        executor: &executor,
    };
    assert_eq!(
        said(Keyring::default().read(&through, ITEM).await),
        "missing"
    );
}
