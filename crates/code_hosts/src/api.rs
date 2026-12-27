//! What the four hosts share on top of the transport: building an address,
//! reading a status code, and the two kinds of request.

use std::sync::Arc;

use gpui::BackgroundExecutor;
use http_client::http::HeaderMap;
use http_client::{HttpClient, Method};
use issue_trackers::{Access, Answer, Secret, Transport, retry_after};
use serde_json::Value;
use url::Url;

use crate::connection::{Connection, HostKind, parse_site};
use crate::error::{HostError, HostResult, invalid};

/// How many reviews, comments or files are asked for at a time.
pub(crate) const PAGE_SIZE: usize = 30;

/// Bounds the reads that follow pages by themselves, so a server that never
/// says "last" cannot keep one going.
pub(crate) const MAX_PAGES: usize = 10;

pub(crate) struct Api {
    pub transport: Arc<Transport>,
    pub kind: HostKind,
    /// Where requests are built from.
    base: Url,
}

pub(crate) struct Credential {
    pub authorization: String,
    /// Forms of the secret, beside itself, that a server could echo.
    pub encoded: Option<String>,
}

impl Api {
    pub fn new(
        connection: &Connection,
        secret: &Secret,
        credential: Credential,
        api_path: &[&str],
        header: Option<(&'static str, &'static str)>,
        http_client: Arc<dyn HttpClient>,
        executor: BackgroundExecutor,
    ) -> HostResult<Self> {
        // Checked again here: the saved address is only as good as what saved
        // it.
        let site = parse_site(connection.kind, &connection.site)?;
        let mut base = Url::parse(&site).map_err(|error| invalid(error.to_string()))?;
        base.path_segments_mut()
            .map_err(|()| invalid("The saved address has no path."))?
            .pop_if_empty()
            .extend(api_path);
        let mut hidden = vec![secret.expose().to_string()];
        hidden.extend(credential.encoded);
        let mut transport = Transport::new(
            connection.kind.service(),
            http_client,
            credential.authorization,
            hidden,
            executor,
        )?;
        if let Some((name, value)) = header {
            transport = transport.with_header(name, value);
        }
        Ok(Self {
            transport: Arc::new(transport),
            kind: connection.kind,
            base,
        })
    }

    /// The API's address followed by `segments`.
    pub fn url(&self, segments: &[&str], query: &[(&str, &str)]) -> HostResult<Url> {
        // The url crate drops these instead of encoding them, so a name of
        // `..` would ask for something else.
        if segments
            .iter()
            .any(|segment| matches!(*segment, "" | "." | ".."))
        {
            return Err(invalid("That is not a project or a number."));
        }
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| invalid("The saved address has no path."))?
            .pop_if_empty()
            .extend(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    /// The address requests are built from.
    pub fn base(&self) -> &Url {
        &self.base
    }

    /// Turns a status code into an error, and passes a success on.
    pub fn check(&self, access: Access, answer: Answer) -> HostResult<Answer> {
        let service = self.transport.service;
        let retry = retry_after(&answer.headers);
        match answer.status {
            // Azure DevOps answers a token it no longer takes with its
            // sign-in page and this status.
            203 if self.kind == HostKind::AzureDevOps => Err(HostError::SecretRejected { service }),
            200..300 => Ok(answer),
            401 => Err(HostError::SecretRejected { service }),
            403 => Err(HostError::Forbidden {
                service,
                message: self.transport.message(error_text(&answer)),
            }),
            404 => Err(HostError::NotFound { service }),
            429 => Err(HostError::RateLimited {
                service,
                retry_after: retry,
            }),
            503 if retry.is_some() => Err(HostError::RateLimited {
                service,
                retry_after: retry,
            }),
            // A server error can come after the change was made.
            500.. => Err(self.transport.lost_answer(
                access,
                &format!("the server answered HTTP {}", answer.status),
                false,
            )),
            _ => Err(self.transport.rejected(error_text(&answer))),
        }
    }

    pub fn json(&self, body: &str) -> HostResult<Value> {
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(body).map_err(|error| self.transport.unexpected(error))
    }

    pub async fn get(&self, url: Url) -> HostResult<Value> {
        Ok(self.get_page(url).await?.0)
    }

    /// The headers too, for the hosts that page with them.
    pub async fn get_page(&self, url: Url) -> HostResult<(Value, HeaderMap)> {
        let answer = self
            .transport
            .send(Access::Read, Method::GET, &url, None)
            .await?;
        let answer = self.check(Access::Read, answer)?;
        Ok((self.json(&answer.body)?, answer.headers))
    }

    pub async fn get_text(&self, url: Url) -> HostResult<String> {
        let answer = self
            .transport
            .send(Access::Read, Method::GET, &url, None)
            .await?;
        Ok(self.check(Access::Read, answer)?.body)
    }

    /// One request that changes something. The caller puts it in the queue.
    pub async fn write(&self, method: Method, url: Url, body: Option<Value>) -> HostResult<Value> {
        let answer = self
            .transport
            .send(Access::Write, method, &url, body.as_ref())
            .await?;
        let answer = self.check(Access::Write, answer)?;
        // The status says it was done, so sending it again would do it twice.
        self.json(&answer.body).map_err(|error| {
            self.transport
                .lost_answer(Access::Write, &error.to_string(), false)
        })
    }

    pub fn items<'a>(&self, value: &'a Value) -> HostResult<&'a [Value]> {
        value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| self.transport.unexpected("a list was expected"))
    }

    pub fn number(&self, value: &Value) -> HostResult<u64> {
        value
            .as_u64()
            .ok_or_else(|| self.transport.unexpected("a number was expected"))
    }
}

/// The text of a JSON value, empty when it is not one.
pub(crate) fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// The text of a JSON value, when there is some.
pub(crate) fn optional(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// What the server said went wrong. The hosts put it in different fields, and
/// GitLab also sends lists and objects of it.
fn error_text(answer: &Answer) -> String {
    let status = || format!("HTTP {}", answer.status);
    let Ok(body) = serde_json::from_str::<Value>(&answer.body) else {
        let body = answer.body.trim();
        // A proxy's error page says nothing a user can act on.
        return if body.is_empty() || body.starts_with('<') {
            status()
        } else {
            body.to_string()
        };
    };
    [
        &body["message"],
        &body["error"]["message"],
        &body["error_description"],
        &body["error"],
        &body["errors"],
    ]
    .into_iter()
    .find(|value| !value.is_null())
    .map(|value| {
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string)
    })
    .unwrap_or_else(status)
}
