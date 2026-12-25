//! The requests of the readers of saved keys, and of what uses a reset: to a
//! fixed HTTPS host, redirects refused, the body capped and a deadline over the
//! whole of it.

use std::{sync::Arc, time::Duration};

use futures::AsyncReadExt as _;
use gpui::BackgroundExecutor;
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request, StatusCode,
    http::{HeaderName, HeaderValue},
};

pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    /// The `Retry-After` header as it was written.
    pub(crate) retry_after: Option<String>,
    /// Whether a web page came back, as a sign-in page does.
    pub(crate) is_html: bool,
    pub(crate) body: Vec<u8>,
}

/// Why there is no reply. It carries none of the transport's words, which could
/// quote what was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoReply {
    TimedOut,
    Unreachable,
    TooLarge,
}

/// A header holding a key or a cookie, marked so that nothing prints it.
pub(crate) fn secret_header(value: &str) -> Option<HeaderValue> {
    let mut value = HeaderValue::from_str(value).ok()?;
    value.set_sensitive(true);
    Some(value)
}

pub(crate) async fn get(
    http_client: &Arc<dyn HttpClient>,
    executor: &BackgroundExecutor,
    url: &str,
    headers: Vec<(HeaderName, HeaderValue)>,
    limit: usize,
    deadline: Duration,
) -> Result<Reply, NoReply> {
    let request = request("GET", url, headers, AsyncBody::default())?;
    exchange(http_client, executor, request, limit, deadline).await
}

/// Sends `body` once. It is never sent again from here, whatever comes back.
pub(crate) async fn post_json(
    http_client: &Arc<dyn HttpClient>,
    executor: &BackgroundExecutor,
    url: &str,
    mut headers: Vec<(HeaderName, HeaderValue)>,
    body: &serde_json::Value,
    limit: usize,
    deadline: Duration,
) -> Result<Reply, NoReply> {
    headers.push((
        HeaderName::from_static("content-type"),
        HeaderValue::from_static("application/json"),
    ));
    let request = request("POST", url, headers, AsyncBody::from(body.to_string()))?;
    exchange(http_client, executor, request, limit, deadline).await
}

fn request(
    method: &str,
    url: &str,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: AsyncBody,
) -> Result<Request<AsyncBody>, NoReply> {
    // A key is never sent in the clear.
    if !url.starts_with("https://") {
        return Err(NoReply::Unreachable);
    }
    let mut builder = Request::builder()
        .method(method)
        .uri(url)
        // A redirect would carry the key somewhere else.
        .follow_redirects(RedirectPolicy::NoFollow);
    if let Some(sent) = builder.headers_mut() {
        sent.insert("user-agent", HeaderValue::from_static("Zode"));
        for (name, value) in headers {
            sent.insert(name, value);
        }
    }
    builder.body(body).map_err(|_| NoReply::Unreachable)
}

/// `body`, of which no more is taken than tells that it is over `limit`.
pub(crate) async fn capped_body(body: &mut AsyncBody, limit: usize) -> Result<Vec<u8>, NoReply> {
    let mut content = Vec::new();
    body.take(limit as u64 + 1)
        .read_to_end(&mut content)
        .await
        .map_err(|_| NoReply::Unreachable)?;
    if content.len() > limit {
        return Err(NoReply::TooLarge);
    }
    Ok(content)
}

async fn exchange(
    http_client: &Arc<dyn HttpClient>,
    executor: &BackgroundExecutor,
    request: Request<AsyncBody>,
    limit: usize,
    deadline: Duration,
) -> Result<Reply, NoReply> {
    let exchange = async {
        let mut response = http_client
            .send(request)
            .await
            .map_err(|_| NoReply::Unreachable)?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let is_html = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/html"));
        let body = capped_body(response.body_mut(), limit).await?;
        Ok(Reply {
            status,
            retry_after,
            is_html,
            body,
        })
    };
    let timeout = async {
        executor.timer(deadline).await;
        Err(NoReply::TimedOut)
    };
    smol::future::or(exchange, timeout).await
}

#[cfg(test)]
#[path = "usage_http_tests.rs"]
mod tests;
