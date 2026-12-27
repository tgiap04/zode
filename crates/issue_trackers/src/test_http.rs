//! A scripted HTTP server: no test reaches a real one.

use std::collections::VecDeque;
use std::sync::Arc;

use credentials_provider::CredentialsProvider;
use futures::AsyncReadExt as _;
use gpui::AsyncApp;
#[cfg(test)]
use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, HttpClient, Response};
use parking_lot::Mutex;
use serde_json::Value;

#[cfg(test)]
use crate::connection::{Connection, Secret, TrackerKind};
#[cfg(test)]
use crate::tracker::IssueTracker;

pub const SECRET: &str = "s3cr3t-t0ken-value";

pub enum Reply {
    Answer {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: String,
    },
    /// The request fails after it may have been sent.
    Lost(&'static str),
    /// The connection is never made.
    Refused,
}

#[derive(Clone, Debug)]
pub struct Sent {
    pub method: String,
    pub url: String,
    pub authorization: String,
    /// Every header, names in lowercase.
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

#[derive(Clone, Default)]
pub struct Server {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl Server {
    pub fn answer(&self, status: u16, body: Value) -> &Self {
        self.answer_text(status, Vec::new(), body.to_string())
    }

    pub fn answer_text(
        &self,
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: impl Into<String>,
    ) -> &Self {
        self.replies.lock().push_back(Reply::Answer {
            status,
            headers,
            body: body.into(),
        });
        self
    }

    pub fn reply(&self, reply: Reply) -> &Self {
        self.replies.lock().push_back(reply);
        self
    }

    pub fn sent(&self) -> Vec<Sent> {
        self.sent.lock().clone()
    }

    /// The only request sent so far.
    pub fn only(&self) -> Sent {
        let sent = self.sent();
        assert_eq!(sent.len(), 1, "one request: {sent:?}");
        sent.into_iter().next().expect("one request")
    }

    pub fn client(&self) -> Arc<dyn HttpClient> {
        let replies = self.replies.clone();
        let sent = self.sent.clone();
        FakeHttpClient::create(move |request| {
            let replies = replies.clone();
            let sent = sent.clone();
            async move {
                let method = request.method().to_string();
                let url = request.uri().to_string();
                let authorization = request
                    .headers()
                    .get("Authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let headers = request
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| {
                        Some((name.to_string(), value.to_str().ok()?.to_string()))
                    })
                    .collect();
                let mut body = String::new();
                request.into_body().read_to_string(&mut body).await?;
                sent.lock().push(Sent {
                    method,
                    url,
                    authorization,
                    headers,
                    body: serde_json::from_str(&body).unwrap_or(Value::Null),
                });
                match replies.lock().pop_front() {
                    Some(Reply::Answer {
                        status,
                        headers,
                        body,
                    }) => {
                        let mut response = Response::builder().status(status);
                        for (name, value) in headers {
                            response = response.header(name, value);
                        }
                        Ok(response.body(AsyncBody::from(body))?)
                    }
                    Some(Reply::Lost(why)) => Err(anyhow::anyhow!(why)),
                    Some(Reply::Refused) => Err(anyhow::Error::new(std::io::Error::from(
                        std::io::ErrorKind::ConnectionRefused,
                    ))),
                    None => Err(anyhow::anyhow!("no answer scripted")),
                }
            }
        })
    }
}

#[cfg(test)]
pub fn connection(kind: TrackerKind) -> Connection {
    Connection {
        id: "one".to_string(),
        name: "Work".to_string(),
        kind,
        site: match kind {
            TrackerKind::JiraCloud => "https://acme.atlassian.net".to_string(),
            TrackerKind::JiraServer => "https://jira.acme.test/jira".to_string(),
            TrackerKind::Linear => crate::LINEAR_API.to_string(),
        },
        email: (kind == TrackerKind::JiraCloud).then(|| "me@acme.test".to_string()),
        account: "Dana".to_string(),
    }
}

#[cfg(test)]
pub fn tracker(
    kind: TrackerKind,
    server: &Server,
    cx: &mut TestAppContext,
) -> Arc<dyn IssueTracker> {
    let secret = Secret::new(SECRET).expect("a secret");
    crate::http_tracker(&connection(kind), secret, server.client(), cx.executor())
        .expect("a tracker")
}

/// A keychain kept in memory.
#[derive(Default)]
pub struct Keychain(pub Mutex<std::collections::HashMap<String, (String, Vec<u8>)>>);

impl CredentialsProvider for Keychain {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> std::pin::Pin<Box<dyn Future<Output = anyhow::Result<Option<(String, Vec<u8>)>>> + 'a>>
    {
        let entry = self.0.lock().get(url).cloned();
        Box::pin(async move { Ok(entry) })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> std::pin::Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
        self.0
            .lock()
            .insert(url.to_string(), (username.to_string(), password.to_vec()));
        Box::pin(async { Ok(()) })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> std::pin::Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>> {
        self.0.lock().remove(url);
        Box::pin(async { Ok(()) })
    }
}
