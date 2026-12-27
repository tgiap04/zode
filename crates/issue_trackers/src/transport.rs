//! Sending one request to a service and reading the answer: the secret's
//! header, a timeout, a size cap, no redirects, and the queue for anything
//! that changes data. Code hosts are reached through it too.

use i18n::t;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{Either, select};
use futures::{AsyncReadExt as _, FutureExt as _};
use github::{RATE_LIMITED_PAUSE, WriteOutcome, WriteQueue};
use gpui::BackgroundExecutor;
use http_client::http::{HeaderMap, HeaderValue};
use http_client::{AsyncBody, HttpClient, Method, RedirectPolicy, Request};
use serde_json::Value;
use url::Url;

use crate::error::{Service, TrackerError, TrackerResult, shorten_message};

pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const ACCEPT_JSON: &str = "application/json";

/// Anything far bigger than a page of issues is not an answer worth holding.
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

/// Whether a request only reads. It decides what a lost answer means: a read
/// that got none can simply be asked again, a write may already be applied.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

pub struct Answer {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: String,
}

pub struct Transport {
    pub service: Service,
    http_client: Arc<dyn HttpClient>,
    authorization: HeaderValue,
    /// Sent with every request, beside the secret's header.
    headers: Vec<(&'static str, &'static str)>,
    /// Every form the secret could be echoed in.
    hidden: Vec<String>,
    executor: BackgroundExecutor,
    queue: WriteQueue,
}

impl Transport {
    pub fn new(
        service: Service,
        http_client: Arc<dyn HttpClient>,
        authorization: String,
        hidden: Vec<String>,
        executor: BackgroundExecutor,
    ) -> TrackerResult<Self> {
        let mut authorization =
            HeaderValue::from_str(&authorization).map_err(|_| TrackerError::InvalidInput {
                message: t("The secret holds characters a request cannot carry.").to_string(),
            })?;
        authorization.set_sensitive(true);
        Ok(Self {
            service,
            http_client,
            authorization,
            headers: Vec::new(),
            hidden,
            queue: WriteQueue::new(executor.clone()),
            executor,
        })
    }

    /// Adds a header every request carries.
    pub fn with_header(mut self, name: &'static str, value: &'static str) -> Self {
        self.headers.push((name, value));
        self
    }

    /// A message safe to show: without the secret, and cut short.
    pub fn message(&self, text: impl std::fmt::Display) -> String {
        let mut text = text.to_string();
        for hidden in &self.hidden {
            text = text.replace(hidden.as_str(), "…");
        }
        shorten_message(&text)
    }

    pub fn unexpected(&self, message: impl std::fmt::Display) -> TrackerError {
        TrackerError::UnexpectedResponse {
            service: self.service,
            message: self.message(message),
        }
    }

    pub fn rejected(&self, message: impl std::fmt::Display) -> TrackerError {
        TrackerError::Rejected {
            service: self.service,
            message: self.message(message),
        }
    }

    pub fn lost_answer(&self, access: Access, cause: &str, never_sent: bool) -> TrackerError {
        let cause = self.message(cause.trim_end_matches('.'));
        match access {
            Access::Write if !never_sent => TrackerError::OutcomeUnknown {
                service: self.service,
                message: cause,
            },
            Access::Read | Access::Write => TrackerError::Network {
                service: self.service,
                message: format!("{cause}."),
            },
        }
    }

    /// Runs `write` in its turn, which is taken now rather than when the
    /// returned future is first polled. After a rate limit the next write
    /// waits as long as the tracker asked.
    pub fn queued<T: Send + 'static>(
        self: &Arc<Self>,
        write: impl Future<Output = TrackerResult<T>> + Send + 'static,
    ) -> impl Future<Output = TrackerResult<T>> + Send + 'static {
        let transport = self.clone();
        let ticket = transport.queue.ticket();
        async move {
            let queued = transport.queue.run(ticket, async {
                let result = write.await;
                let retry_after = match &result {
                    Err(TrackerError::RateLimited { retry_after, .. }) => {
                        Some(retry_after.unwrap_or(RATE_LIMITED_PAUSE))
                    }
                    _ => None,
                };
                WriteOutcome {
                    result: Ok(result),
                    retry_after,
                }
            });
            match queued.await {
                Ok(result) => result,
                Err(error) => Err(transport.lost_answer(Access::Write, &error.to_string(), false)),
            }
        }
    }

    /// Sends the request and reads the body. A redirect is refused rather
    /// than followed, so the secret only ever goes to the address it was
    /// saved for.
    pub async fn send(
        &self,
        access: Access,
        method: Method,
        url: &Url,
        body: Option<&Value>,
    ) -> TrackerResult<Answer> {
        let answer = self
            .exchange(access, method, url, body, ACCEPT_JSON)
            .await?;
        self.refuse_redirect(url, answer)
    }

    /// Reads text from an endpoint that answers with a redirect to another of
    /// the same server's addresses. That one step is taken by hand; a redirect
    /// to any other origin, or a second one, is refused.
    pub async fn read_through_own_redirect(&self, url: &Url) -> TrackerResult<Answer> {
        let answer = self
            .exchange(Access::Read, Method::GET, url, None, "*/*")
            .await?;
        if !(300..400).contains(&answer.status) {
            return Ok(answer);
        }
        let target = header(&answer.headers, "location")
            .and_then(|location| url.join(location).ok())
            .filter(|target| target.origin() == url.origin());
        let Some(target) = target else {
            return self.refuse_redirect(url, answer);
        };
        let answer = self
            .exchange(Access::Read, Method::GET, &target, None, "*/*")
            .await?;
        self.refuse_redirect(&target, answer)
    }

    fn refuse_redirect(&self, url: &Url, answer: Answer) -> TrackerResult<Answer> {
        if !(300..400).contains(&answer.status) {
            return Ok(answer);
        }
        // Only the origin: a path or query could carry anything.
        let location = header(&answer.headers, "location")
            .and_then(|location| url.join(location).ok())
            .and_then(|location| crate::connection::origin_of(location.as_str()))
            .unwrap_or_else(|| "another address".to_string());
        Err(TrackerError::Redirected {
            location: self.message(location),
        })
    }

    async fn exchange(
        &self,
        access: Access,
        method: Method,
        url: &Url,
        body: Option<&Value>,
        accept: &str,
    ) -> TrackerResult<Answer> {
        let mut builder = Request::builder()
            .method(method)
            .uri(url.as_str())
            .header("Authorization", self.authorization.clone())
            .header("Accept", accept)
            .header("User-Agent", "Zode");
        for (name, value) in &self.headers {
            builder = builder.header(*name, *value);
        }
        let body = match body {
            Some(body) => {
                builder = builder.header("Content-Type", "application/json");
                AsyncBody::from(serde_json::to_vec(body).map_err(|error| self.rejected(error))?)
            }
            None => AsyncBody::empty(),
        };
        let mut request = builder
            .body(body)
            .map_err(|error| TrackerError::InvalidInput {
                message: self.message(error),
            })?;
        request.extensions_mut().insert(RedirectPolicy::NoFollow);

        let exchange = async {
            let mut response = self.http_client.send(request).await.map_err(|error| {
                let never_sent = failed_before_the_request_was_sent(&error);
                self.lost_answer(access, &format!("{error:#}"), never_sent)
            })?;
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let mut bytes = Vec::new();
            response
                .body_mut()
                .take(MAX_RESPONSE_BYTES + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|error| self.lost_answer(access, &error.to_string(), false))?;
            if bytes.len() as u64 > MAX_RESPONSE_BYTES {
                return Err(self.unexpected("the answer is larger than Zode reads"));
            }
            Ok(Answer {
                status,
                headers,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            })
        };
        let timer = self.executor.timer(REQUEST_TIMEOUT);
        match select(exchange.boxed(), timer).await {
            Either::Left((answer, _)) => answer,
            Either::Right(_) => {
                Err(self.lost_answer(access, "no answer arrived within 30 seconds", false))
            }
        }
    }
}

pub fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// `Retry-After` in seconds.
pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    header(headers, "retry-after")?
        .trim()
        .parse()
        .ok()
        .map(Duration::from_secs)
}

/// Whether sending failed while still making the connection (DNS, refused,
/// unreachable, TLS handshake), before any byte of the request was written.
/// Whatever cannot be placed counts as possibly sent: it must not invite a
/// retry of a write that may have been applied.
fn failed_before_the_request_was_sent(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        if let Some(error) = cause.downcast_ref::<reqwest::Error>() {
            return error.is_connect();
        }
        cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::HostUnreachable
                    | std::io::ErrorKind::NetworkUnreachable
                    | std::io::ErrorKind::AddrNotAvailable
            )
        })
    })
}
