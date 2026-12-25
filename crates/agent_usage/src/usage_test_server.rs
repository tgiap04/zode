//! A made-up provider for the readers of saved keys: what it was sent, and what
//! it answers.

use std::sync::{Arc, Mutex};

use futures::AsyncReadExt as _;
use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, HttpClient, Request, Response};
use settings::{GlmPlanSite, MiniMaxEndpoint};

use crate::{
    AgentUsageSettings, MiniMaxOptions,
    usage_agents::Reach,
    usage_machine::{Handed, Machine, Saved},
    usage_secrets::Secret,
};

#[derive(Clone)]
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) body: String,
    pub(crate) retry_after: Option<&'static str>,
}

pub(crate) fn answer(status: u16, body: impl ToString) -> Answer {
    Answer {
        status,
        body: body.to_string(),
        retry_after: None,
    }
}

/// One request as the server got it.
#[derive(Clone)]
pub(crate) struct Sent {
    pub(crate) url: String,
    pub(crate) request: Arc<Request<()>>,
}

impl Sent {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    }

    /// Whether the header is marked so that nothing prints it.
    pub(crate) fn is_marked_secret(&self, name: &str) -> bool {
        self.request
            .headers()
            .get(name)
            .is_some_and(|value| value.is_sensitive())
    }
}

pub(crate) struct Server {
    pub(crate) client: Arc<dyn HttpClient>,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl Server {
    /// Answers each request with what `respond` makes of it.
    pub(crate) fn new(respond: impl Fn(&Sent) -> Answer + Send + Sync + 'static) -> Self {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let kept = sent.clone();
        let client = FakeHttpClient::create(move |request: Request<AsyncBody>| {
            let (parts, mut body) = request.into_parts();
            let received = Sent {
                url: parts.uri.to_string(),
                request: Arc::new(Request::from_parts(parts, ())),
            };
            let answer = respond(&received);
            kept.lock().unwrap().push(received);
            async move {
                body.read_to_end(&mut Vec::new()).await?;
                let mut response = Response::builder().status(answer.status);
                if let Some(wait) = answer.retry_after {
                    response = response.header("retry-after", wait);
                }
                Ok(response.body(AsyncBody::from(answer.body))?)
            }
        });
        Self { client, sent }
    }

    pub(crate) fn always(status: u16, body: impl ToString) -> Self {
        let answer = answer(status, body);
        Self::new(move |_| answer.clone())
    }

    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    pub(crate) fn reach(&self, cx: &TestAppContext) -> Reach {
        Reach {
            http_client: self.client.clone(),
            executor: cx.executor(),
            cursor_keychain: false,
        }
    }
}

pub(crate) fn options() -> AgentUsageSettings {
    AgentUsageSettings {
        minimax: MiniMaxOptions {
            endpoint: MiniMaxEndpoint::Overseas,
            group_id: String::new(),
            models: "general".to_string(),
        },
        glm_plan_site: GlmPlanSite::ZAi,
        opencode_go_workspace_id: String::new(),
    }
}

/// A machine with `secrets` saved for the agent being read.
pub(crate) fn handed(machine: Machine, secrets: &[(&'static str, &str)]) -> Handed {
    let saved = secrets
        .iter()
        .map(|(name, value)| (*name, Ok(Some(Secret::new(value.to_string())))))
        .collect();
    Handed {
        machine,
        saved: Saved(saved),
        options: options(),
        team: Default::default(),
        memory: Default::default(),
        prompts: Default::default(),
    }
}
