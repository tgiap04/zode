use std::sync::Arc;

use futures::AsyncReadExt as _;
use http_client::{AsyncBody, HttpClient, Request};
use i18n::{Message, mark, tr_message};
use serde::{Deserialize, Serialize};
use zode_account::PlanLimit;

use crate::envelope::Resource;

/// One stored artifact as the server describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteDocument {
    /// Base64 of the envelope. Still encrypted at this layer.
    pub blob: String,
    pub revision: String,
}

/// What went wrong talking to the sync store.
///
/// `Unreachable` and `Rejected` are kept apart for the same reason
/// `DeviceFlowError` keeps them apart: one means try again later, the other
/// means something is actually wrong, and a UI that conflates them tells a
/// user on a train that their account is broken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientError {
    Unreachable(Message),
    /// The session was refused. The caller should stop rather than retry.
    Unauthorized,
    Rejected(Message),
    /// The account's plan does not cover this request (HTTP 402).
    ///
    /// Kept apart from `Unauthorized` on purpose: that one means "sign in
    /// again", and sending someone to sign in because their plan is Free would
    /// be both wrong and useless — they would come back to the same answer.
    PlanLimit(PlanLimit),
}

impl ClientError {
    pub fn message(&self) -> Message {
        match self {
            Self::Unreachable(detail) => {
                tr_message!("the sync service is unreachable: {detail}", detail)
            }
            Self::Unauthorized => mark("the sync service refused this session").into(),
            Self::Rejected(detail) => {
                tr_message!("the sync service rejected the request: {detail}", detail)
            }
            Self::PlanLimit(limit) => limit.message(),
        }
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message().fmt(formatter)
    }
}

/// What a conditional write can come back as.
pub enum WriteOutcome {
    Stored {
        revision: String,
    },
    /// Someone else wrote first. The current document travels with the answer
    /// so a diff can be built without a second request — and without a second
    /// window in which a third write could land.
    Conflict(RemoteDocument),
    /// `If-Match` named a document the server no longer has.
    Gone,
}

/// The precondition the caller asserts, mirroring the two HTTP headers.
pub enum Precondition<'a> {
    Create,
    Replace(&'a str),
}

#[derive(Serialize)]
struct PutBody<'a> {
    blob: &'a str,
}

#[derive(Deserialize)]
struct DocumentResponse {
    blob: String,
    revision: String,
}

#[derive(Deserialize)]
struct StoredResponse {
    revision: String,
}

/// Fetches one artifact. `Ok(None)` means the user has never pushed this kind.
pub async fn fetch(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    resource: &Resource,
) -> Result<Option<RemoteDocument>, ClientError> {
    let Some(body) = fetch_body(http_client, api_url, access_token, resource).await? else {
        return Ok(None);
    };

    let parsed: DocumentResponse = serde_json::from_str(&body).map_err(|_| {
        ClientError::Rejected(mark("the sync service answered with unusable JSON").into())
    })?;
    Ok(Some(RemoteDocument {
        blob: parsed.blob,
        revision: parsed.revision,
    }))
}

/// GETs a resource and hands back the raw body.
///
/// Split out of [`fetch`] because not every addressable resource is a
/// document: the env listing answers with a collection, and the caller that
/// understands that shape lives in another crate. What does NOT move with it
/// is the error classification — a 401 must mean the same thing on every
/// route, and a second copy of `classify` is a second chance to disagree.
pub async fn fetch_body(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    resource: &Resource,
) -> Result<Option<String>, ClientError> {
    let request = build(api_url, access_token, resource, "GET")?
        .body(AsyncBody::default())
        .map_err(|_| ClientError::Unreachable(mark("the request could not be built").into()))?;

    let (status, body) = send(http_client, request).await?;

    if status == 404 {
        return Ok(None);
    }
    classify(status, &body)?;
    Ok(Some(body))
}

/// Stores one artifact, conditional on what the caller believes is there.
///
/// There is no unconditional variant, and there must never be one: the server
/// cannot merge two versions because it cannot read them, so an unconditional
/// write is just a silent way to destroy the other machine's work.
pub async fn store(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    resource: &Resource,
    blob: &str,
    precondition: Precondition<'_>,
) -> Result<WriteOutcome, ClientError> {
    let payload = serde_json::to_string(&PutBody { blob })
        .map_err(|_| ClientError::Unreachable(mark("the request could not be built").into()))?;

    let builder =
        build(api_url, access_token, resource, "PUT")?.header("Content-Type", "application/json");
    let builder = match precondition {
        Precondition::Create => builder.header("If-None-Match", "*"),
        Precondition::Replace(revision) => builder.header("If-Match", revision),
    };

    let request = builder
        .body(AsyncBody::from(payload))
        .map_err(|_| ClientError::Unreachable(mark("the request could not be built").into()))?;

    let (status, body) = send(http_client, request).await?;

    if status == 409 {
        let parsed: DocumentResponse = serde_json::from_str(&body).map_err(|_| {
            ClientError::Rejected(
                mark("the sync service answered a conflict without a document").into(),
            )
        })?;
        return Ok(WriteOutcome::Conflict(RemoteDocument {
            blob: parsed.blob,
            revision: parsed.revision,
        }));
    }
    if status == 404 {
        return Ok(WriteOutcome::Gone);
    }
    classify(status, &body)?;

    let parsed: StoredResponse = serde_json::from_str(&body).map_err(|_| {
        ClientError::Rejected(mark("the sync service answered with unusable JSON").into())
    })?;
    Ok(WriteOutcome::Stored {
        revision: parsed.revision,
    })
}

/// Forgets one artifact server-side. Idempotent, like the endpoint.
pub async fn forget(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    resource: &Resource,
) -> Result<(), ClientError> {
    let request = build(api_url, access_token, resource, "DELETE")?
        .body(AsyncBody::default())
        .map_err(|_| ClientError::Unreachable(mark("the request could not be built").into()))?;

    let (status, body) = send(http_client, request).await?;
    if status == 404 {
        return Ok(());
    }
    classify(status, &body)
}

/// Sends one request and hands back the status and body, unclassified.
///
/// For routes whose 404 or 409 carries a route-specific answer (`key_pending`,
/// `key_version_stale`) that the caller must read before anything else does.
/// Whatever the caller does not interpret itself goes through [`classify`], so
/// a 401 or a 402 still means the same thing on every route.
pub async fn request(
    http_client: &Arc<dyn HttpClient>,
    api_url: &str,
    access_token: &str,
    resource: &Resource,
    method: &str,
    json_body: Option<&str>,
    headers: &[(&str, &str)],
) -> Result<(u16, String), ClientError> {
    let mut builder = build(api_url, access_token, resource, method)?;
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match json_body {
        Some(json) => {
            builder = builder.header("Content-Type", "application/json");
            AsyncBody::from(json.to_string())
        }
        None => AsyncBody::default(),
    };
    let request = builder
        .body(body)
        .map_err(|_| ClientError::Unreachable(mark("the request could not be built").into()))?;
    send(http_client, request).await
}

fn build(
    api_url: &str,
    access_token: &str,
    resource: &Resource,
    method: &str,
) -> Result<http_client::http::request::Builder, ClientError> {
    Ok(Request::builder()
        .method(method)
        // `Resource` already carries the `sync/` or `env/` prefix, and it is
        // the only thing that may build one — the segments are validated on
        // construction, so nothing reaches this line that could reshape the
        // URL.
        .uri(format!("{api_url}/{resource}"))
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {access_token}")))
}

async fn send(
    http_client: &Arc<dyn HttpClient>,
    request: http_client::http::Request<AsyncBody>,
) -> Result<(u16, String), ClientError> {
    let mut response = http_client
        .send(request)
        .await
        .map_err(|_| ClientError::Unreachable(mark("the endpoint could not be reached").into()))?;

    let status = response.status().as_u16();
    let mut body = String::new();
    if response.body_mut().read_to_string(&mut body).await.is_err() {
        return Err(ClientError::Unreachable(
            mark("the response could not be read").into(),
        ));
    }
    Ok((status, body))
}

/// The one mapping from an HTTP answer to a [`ClientError`].
pub fn classify(status: u16, body: &str) -> Result<(), ClientError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    if status == 401 || status == 403 {
        return Err(ClientError::Unauthorized);
    }
    if status == 402 {
        return Err(ClientError::PlanLimit(PlanLimit::from_body(
            body,
            &zode_account::web_url(),
        )));
    }
    if status >= 500 {
        return Err(ClientError::Unreachable(tr_message!(
            "the server answered {status}",
            status
        )));
    }

    // The error slug only, never the whole body: a body from an authenticated
    // endpoint is exactly the sort of thing that echoes a credential into a
    // log. Same rule as `device_flow::post_json`.
    #[derive(Deserialize)]
    struct ErrorBody {
        error: String,
    }
    let slug = serde_json::from_str::<ErrorBody>(body)
        .map(|parsed| parsed.error)
        .unwrap_or_else(|_| format!("http_{status}"));
    Err(ClientError::Rejected(slug.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zode_account::PlanLimitReason;

    fn plan_refusal(body: &str) -> PlanLimit {
        match classify(402, body) {
            Err(ClientError::PlanLimit(limit)) => limit,
            other => panic!("402 must be a plan refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_402_is_a_plan_refusal_with_its_reason_and_numbers() {
        for (slug, reason) in [
            ("sync_device_limit", PlanLimitReason::SyncDeviceLimit),
            ("env_sync_not_in_plan", PlanLimitReason::EnvSyncNotInPlan),
            (
                "team_vault_not_in_plan",
                PlanLimitReason::TeamVaultNotInPlan,
            ),
            ("team_inactive", PlanLimitReason::TeamInactive),
            (
                "team_seat_unavailable",
                PlanLimitReason::TeamSeatUnavailable,
            ),
            ("share_quota_exceeded", PlanLimitReason::ShareQuotaExceeded),
            ("share_too_large", PlanLimitReason::ShareTooLarge),
            (
                "share_expiry_not_in_plan",
                PlanLimitReason::ShareExpiryNotInPlan,
            ),
            (
                "share_password_not_in_plan",
                PlanLimitReason::SharePasswordNotInPlan,
            ),
            (
                "share_people_not_in_plan",
                PlanLimitReason::SharePeopleNotInPlan,
            ),
            (
                "share_teams_not_in_plan",
                PlanLimitReason::ShareTeamsNotInPlan,
            ),
            ("sync_kind_not_in_plan", PlanLimitReason::SyncKindNotInPlan),
            ("feature_not_in_plan", PlanLimitReason::FeatureNotInPlan),
        ] {
            let body = serde_json::json!({
                "error": slug,
                "limit": 2,
                "used": 3,
                "tier": "free",
                "upgradeUrl": zode_account::pricing_url(),
            });
            let limit = plan_refusal(&body.to_string());
            assert_eq!(limit.reason, reason, "{slug}");
            assert_eq!(limit.limit, Some(2), "{slug}");
            assert_eq!(limit.used, Some(3), "{slug}");
            assert_eq!(limit.upgrade_url, zode_account::pricing_url());
        }
    }

    #[test]
    fn a_402_from_an_older_server_or_with_no_body_is_still_a_plan_refusal() {
        assert_eq!(
            plan_refusal(r#"{"error":"sync_device_limit"}"#).reason,
            PlanLimitReason::SyncDeviceLimit
        );
        for garbled in ["", "<html>402</html>", "{"] {
            assert_eq!(
                plan_refusal(garbled).reason,
                PlanLimitReason::Other("http_402".into()),
                "{garbled:?}"
            );
        }
    }

    #[test]
    fn the_plan_refusal_displays_its_sentence_not_a_slug() {
        let limit = plan_refusal(r#"{"error":"env_sync_not_in_plan"}"#);
        assert_eq!(
            ClientError::PlanLimit(limit.clone()).to_string(),
            limit.sentence()
        );
    }

    /// Every other mapping is exactly what it was before 402 existed.
    #[test]
    fn every_other_status_keeps_its_meaning() {
        assert_eq!(classify(200, ""), Ok(()));
        assert_eq!(classify(204, ""), Ok(()));
        assert_eq!(classify(401, ""), Err(ClientError::Unauthorized));
        assert_eq!(
            classify(403, r#"{"error":"sync_device_limit"}"#),
            Err(ClientError::Unauthorized),
            "403 stays 'sign in again', whatever its body says"
        );
        assert_eq!(
            classify(404, r#"{"error":"not_found"}"#),
            Err(ClientError::Rejected("not_found".into()))
        );
        assert_eq!(
            classify(409, ""),
            Err(ClientError::Rejected("http_409".into()))
        );
        assert_eq!(
            classify(429, r#"{"error":"quota_exceeded","tier":"free"}"#),
            Err(ClientError::Rejected("quota_exceeded".into()))
        );
        assert_eq!(
            classify(500, ""),
            Err(ClientError::Unreachable("the server answered 500".into()))
        );
        assert_eq!(
            classify(503, r#"{"error":"sync_device_limit"}"#),
            Err(ClientError::Unreachable("the server answered 503".into()))
        );
    }

    /// Through the real request path, not just `classify`: a read and a write
    /// refused by the plan both come back as the plan refusal.
    #[test]
    fn requests_refused_by_the_plan_surface_the_refusal() {
        let client: Arc<dyn HttpClient> = http_client::FakeHttpClient::create(|_request| async {
            Ok(http_client::Response::builder()
                .status(402)
                .body(r#"{"error":"sync_device_limit","limit":2,"used":3}"#.into())
                .expect("a well-formed response"))
        });
        let resource = Resource::sync(crate::Kind::Settings);

        let read = futures::executor::block_on(fetch(
            &client,
            "https://zodekit.com/api",
            "token",
            &resource,
        ));
        assert!(
            matches!(&read, Err(ClientError::PlanLimit(limit)) if limit.reason == PlanLimitReason::SyncDeviceLimit),
            "{read:?}"
        );

        let write = futures::executor::block_on(store(
            &client,
            "https://zodekit.com/api",
            "token",
            &resource,
            "blob",
            Precondition::Create,
        ));
        assert!(
            matches!(write, Err(ClientError::PlanLimit(_))),
            "a refused write must not look stored"
        );
    }
}
