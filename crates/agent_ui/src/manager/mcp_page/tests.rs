//! The page over a list in a temporary folder, a credential store in memory
//! and a server that answers by itself. No browser, program or network.

use std::{
    collections::BTreeMap,
    io::{Read as _, Write as _},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_toolkit::{mcp_import, mcp_servers::McpTransport};
use credentials_provider::CredentialsProvider;
use futures::AsyncReadExt as _;
use gpui::{
    AsyncApp, TestAppContext, VisualTestContext,
    http_client::{AsyncBody, FakeHttpClient, Request, Response},
};
use serde_json::{Value, json};
use settings::SettingsStore;
use zode_credentials_provider::ZodeCredentialsProvider;

use super::*;

const ADDRESS: &str = "https://mcp.example.com/mcp";
const TOKEN: &str = "made-up-access";

#[derive(Default)]
pub(super) struct Store(Mutex<BTreeMap<String, (String, Vec<u8>)>>);

impl Store {
    fn holds(&self, text: &str) -> bool {
        let items = self.0.lock().unwrap();
        items
            .values()
            .any(|(_, secret)| String::from_utf8_lossy(secret).contains(text))
    }
}

impl CredentialsProvider for Store {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        Box::pin(async move { Ok(self.0.lock().unwrap().get(url).cloned()) })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            let item = (username.to_string(), password.to_vec());
            self.0.lock().unwrap().insert(url.to_string(), item);
            Ok(())
        })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            self.0.lock().unwrap().remove(url);
            Ok(())
        })
    }
}

async fn answer(mut request: Request<AsyncBody>) -> Result<Response<AsyncBody>> {
    let mut body = String::new();
    request.body_mut().read_to_string(&mut body).await?;
    let is_signed_in = request
        .headers()
        .get("Authorization")
        .is_some_and(|value| value == &format!("Bearer {TOKEN}"));
    let path = request.uri().path().to_string();
    let (status, answer) = if path.contains("oauth-protected-resource") {
        (
            200,
            json!({ "resource": ADDRESS, "authorization_servers": ["https://auth.example.com"] }),
        )
    } else if path.contains("oauth-authorization-server") {
        (
            200,
            json!({
                "issuer": "https://auth.example.com",
                "authorization_endpoint": "https://auth.example.com/authorize",
                "token_endpoint": "https://auth.example.com/token",
                "registration_endpoint": "https://auth.example.com/register",
                "code_challenge_methods_supported": ["S256"],
            }),
        )
    } else if path == "/register" {
        (201, json!({ "client_id": "zode" }))
    } else if path == "/token" {
        (
            200,
            json!({ "access_token": TOKEN, "refresh_token": "made-up-refresh",
                "expires_in": 3600 }),
        )
    } else if !is_signed_in {
        (401, json!({}))
    } else {
        let message: Value = serde_json::from_str(&body).unwrap_or_default();
        let result = match message["method"].as_str() {
            Some("initialize") => {
                json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} } })
            }
            _ => json!({ "tools": [{ "name": "a" }, { "name": "b" }] }),
        };
        (
            200,
            json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }),
        )
    };
    Ok(Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(AsyncBody::from(answer.to_string()))?)
}

struct Fixture {
    page: Entity<McpPage>,
    store: Arc<Store>,
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        let store = Arc::new(Store::default());
        let directory = tempfile::tempdir().unwrap();
        let files = Files {
            list: directory.path().join("servers.json"),
            sign_in_locks: directory.path().join("locks"),
        };
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            cx.set_global(ZodeCredentialsProvider(store.clone()));
            cx.set_global(db::AppDatabase::test_new());
            cx.set_http_client(FakeHttpClient::create(answer));
        });
        let (page, cx) = cx.add_window_view(|window, cx| McpPage::over(files, window, cx));
        cx.run_until_parked();
        let fixture = Self {
            page,
            store,
            directory,
        };
        (fixture, cx)
    }

    fn add(&self, source: &str, cx: &mut VisualTestContext) {
        self.page.update_in(cx, |page, window, cx| {
            page.source
                .update(cx, |field, cx| field.set_text(source, window, cx));
            page.add(window, cx);
        });
        cx.run_until_parked();
    }

    fn list(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("servers.json")).unwrap_or_default()
    }

    fn names(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.page.read_with(cx, |page, _| {
            page.servers
                .iter()
                .map(|server| server.name.clone())
                .collect()
        })
    }

    fn only_name(&self, cx: &mut VisualTestContext) -> String {
        let names = self.names(cx);
        assert_eq!(names.len(), 1);
        names[0].clone()
    }

    /// Signs in to `name`, with this standing in for the browser.
    fn sign_in(&self, name: &str, cx: &mut VisualTestContext) {
        self.page
            .update(cx, |page, cx| page.sign_in(name.to_string(), cx));
        self.until(cx, |_, cx| cx.opened_url().is_some());
        let asked = Url::parse(&cx.opened_url().unwrap()).unwrap();
        let query: BTreeMap<_, _> = asked.query_pairs().into_owned().collect();
        let back = Url::parse(&query["redirect_uri"]).unwrap();
        let state = query["state"].clone();
        let browser = std::thread::spawn(move || {
            let mut browser =
                std::net::TcpStream::connect(("127.0.0.1", back.port().unwrap())).unwrap();
            write!(
                browser,
                "GET /callback?code=the-code&state={state} HTTP/1.1\r\nHost: localhost\r\n\
                 Connection: close\r\n\r\n"
            )
            .unwrap();
            browser.read_to_end(&mut Vec::new()).ok();
        });
        browser.join().unwrap();
        self.until(cx, |fixture, cx| {
            fixture.page.read_with(cx, |page, _| {
                matches!(
                    page.activities.get(name),
                    Some(Activity::Checked(Outcome::Works { .. }))
                )
            })
        });
    }

    /// The browser's way back is a real socket, which GPUI's clock knows
    /// nothing of.
    fn until(
        &self,
        cx: &mut VisualTestContext,
        is_so: impl Fn(&Self, &mut VisualTestContext) -> bool,
    ) {
        for _ in 0..500 {
            cx.run_until_parked();
            if is_so(self, cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let problem = self.page.read_with(cx, |page, _| page.problem.clone());
        panic!("it did not come to that: {problem:?}");
    }
}

#[gpui::test]
fn a_sign_in_is_offered_done_and_forgotten(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (fixture, cx) = Fixture::new(cx);
    fixture.add(ADDRESS, cx);
    let name = fixture.only_name(cx);
    fixture.page.read_with(cx, |page, _| {
        assert!(matches!(
            page.activities.get(&name),
            Some(Activity::Checked(Outcome::SignInNeeded(_)))
        ));
    });
    assert_eq!(cx.opened_url(), None, "only the button opens the browser");

    fixture.sign_in(&name, cx);
    fixture.page.read_with(cx, |page, _| {
        assert!(page.servers[0].signed_in);
        assert!(matches!(
            page.activities.get(&name),
            Some(Activity::Checked(Outcome::Works { tools: 2 }))
        ));
    });
    assert!(fixture.store.holds(TOKEN));
    assert!(fixture.list().contains("signed_in"));
    assert!(!fixture.list().contains("made-up"), "{}", fixture.list());

    fixture
        .page
        .update(cx, |page, cx| page.sign_out(name.clone(), cx));
    cx.run_until_parked();
    assert!(!fixture.store.holds("made-up"));
    assert!(!fixture.list().contains("signed_in"));
}

/// Another address that is given the same name as [`ADDRESS`].
const SAME_NAME_ADDRESS: &str = "https://mcp.example.org/mcp";

fn is_signing_in(fixture: &Fixture, name: &str, cx: &mut VisualTestContext) -> bool {
    fixture.page.read_with(cx, |page, _| {
        matches!(page.activities.get(name), Some(Activity::SigningIn(_)))
    })
}

fn start_sign_in(fixture: &Fixture, name: &str, cx: &mut VisualTestContext) {
    fixture
        .page
        .update(cx, |page, cx| page.sign_in(name.to_string(), cx));
    cx.run_until_parked();
    assert!(is_signing_in(fixture, name, cx));
}

#[gpui::test]
fn adding_a_server_leaves_the_sign_ins_of_the_others_under_way(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (fixture, cx) = Fixture::new(cx);
    fixture.add(ADDRESS, cx);
    let name = fixture.only_name(cx);
    start_sign_in(&fixture, &name, cx);

    fixture.add(SAME_NAME_ADDRESS, cx);
    let numbered = format!("{name}-2");
    assert_eq!(fixture.names(cx), [name.clone(), numbered.clone()]);
    assert!(is_signing_in(&fixture, &name, cx), "a numbered server");
    fixture.page.read_with(cx, |page, _| {
        assert!(page.activities.contains_key(&numbered), "it is checked");
    });

    fixture.add(ADDRESS, cx);
    assert!(is_signing_in(&fixture, &name, cx), "the same server again");

    fixture.add(
        &format!(r#"{{"mcpServers": {{"mine": {{"url": "{ADDRESS}"}}}}}}"#),
        cx,
    );
    assert!(is_signing_in(&fixture, &name, cx), "another at its address");
    fixture.page.read_with(cx, |page, _| {
        assert!(page.activities.contains_key("mine"), "it is checked");
    });

    // Replaced, it is another server than the one being signed in to.
    fixture.add(
        &format!(r#"{{"mcpServers": {{"{name}": {{"url": "{SAME_NAME_ADDRESS}"}}}}}}"#),
        cx,
    );
    assert!(!is_signing_in(&fixture, &name, cx));
    fixture.page.read_with(cx, |page, _| {
        assert!(page.activities.contains_key(&name), "it is checked");
    });
}

#[gpui::test]
fn copying_a_server_leaves_the_sign_in_of_the_one_that_has_its_name(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (fixture, cx) = Fixture::new(cx);
    fixture.add(ADDRESS, cx);
    let name = fixture.only_name(cx);
    start_sign_in(&fixture, &name, cx);

    let project = fixture.directory.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join(".mcp.json"),
        json!({ "mcpServers": { &name: { "command": "local" } } }).to_string(),
    )
    .unwrap();
    let sources: Vec<_> = mcp_import::sources(Some(&project))
        .into_iter()
        .filter(|source| source.file.starts_with(&project))
        .collect();
    let discovered = mcp_import::discover(&sources, Some(&project));
    fixture.page.update(cx, |page, cx| {
        page.show_discovered(discovered);
        page.pick(0, true, cx);
        page.copy_picked(cx);
    });
    cx.run_until_parked();

    assert_eq!(fixture.names(cx), [name.clone(), format!("{name}-2")]);
    assert!(is_signing_in(&fixture, &name, cx));
}

#[gpui::test]
fn removing_a_server_forgets_its_sign_in(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (fixture, cx) = Fixture::new(cx);
    fixture.add(ADDRESS, cx);
    let name = fixture.only_name(cx);
    fixture.sign_in(&name, cx);
    fixture
        .page
        .update_in(cx, |page, window, cx| page.remove(name, window, cx));
    cx.run_until_parked();
    assert!(fixture.store.holds(TOKEN), "nothing is removed unasked");
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(fixture.names(cx).is_empty());
    assert!(!fixture.store.holds("made-up"));
}

#[test]
fn a_sign_in_is_kept_while_a_server_uses_it() {
    let server = |name: &str, url: &str, signed_in| {
        let mut server = mcp_servers::parse(url).unwrap().remove(0);
        server.name = name.to_string();
        server.signed_in = signed_in;
        server
    };
    let before = [server("a", ADDRESS, true), server("b", ADDRESS, true)];
    assert!(no_longer_signed_in(&before, &before[..1]).is_empty());
    assert_eq!(no_longer_signed_in(&before, &[]).len(), 2);
    let moved = [server("a", "https://other.example.com/mcp", true)];
    assert_eq!(
        no_longer_signed_in(&before[..1], &moved),
        [Url::parse(ADDRESS).unwrap()]
    );
}

#[cfg(unix)]
#[gpui::test]
fn no_program_is_started_until_it_is_checked(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (fixture, cx) = Fixture::new(cx);
    let started = fixture.directory.path().join("started");
    fixture.add(
        &format!("claude mcp add local -- touch '{}'", started.display()),
        cx,
    );
    assert_eq!(fixture.only_name(cx), "local");
    fixture.page.read_with(cx, |page, _| {
        assert!(page.activities.is_empty());
    });
    assert!(!started.exists());

    fixture
        .page
        .update(cx, |page, cx| page.check("local".to_string(), cx));
    fixture.until(cx, |_, _| started.exists());
}

#[gpui::test]
fn only_what_is_ticked_is_copied(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(cx);
    let project = fixture.directory.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join(".mcp.json"),
        r#"{"mcpServers": {"one": {"command": "one"}, "two": {"command": "two"}}}"#,
    )
    .unwrap();
    let sources: Vec<_> = mcp_import::sources(Some(&project))
        .into_iter()
        .filter(|source| source.file.starts_with(&project))
        .collect();
    let discovered = mcp_import::discover(&sources, Some(&project));
    assert_eq!(discovered.found.len(), 2);

    fixture.page.update(cx, |page, cx| {
        page.show_discovered(discovered);
        assert!(page.picked.is_empty());
        page.pick(0, true, cx);
        page.pick(1, true, cx);
        page.pick(0, false, cx);
    });
    cx.run_until_parked();
    fixture.page.update(cx, |page, cx| page.copy_picked(cx));
    cx.run_until_parked();
    assert_eq!(fixture.names(cx), ["two"]);
    fixture.page.read_with(cx, |page, _| {
        assert!(matches!(
            page.servers[0].transport,
            McpTransport::Stdio { .. }
        ));
        assert!(page.activities.is_empty(), "nothing is started");
        assert!(page.discovered.is_none());
    });
}
