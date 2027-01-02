//! What the account's plan covers, as the server describes it.
//!
//! Read-only on this side. Nothing in the editor is gated by what is parsed
//! here: the server decides what an account may do and answers 402 when it
//! will not, so a plan that is stale or missing can only make a sentence less
//! precise, never lock somebody out of their own data.
//!
//! Every link the server sends is checked against [`crate::web_url`] before it
//! is kept. A response is not a reason to open an arbitrary page in someone's
//! browser.

use gpui::SharedString;
use i18n::{Message, mark, tr_message};
use serde::Deserialize;
use util::size::format_file_size;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanTier {
    Free,
    Pro,
    Team,
}

/// Which of the plans the account is on, for naming it and choosing words.
///
/// Never a permission, and nothing may turn it into one. The server decides
/// each request and answers 402, while this copy can be stale, missing, or
/// older than a plan sold after this build: a feature gated on it would be
/// locked for somebody the server would have served.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanLevel {
    Free,
    Pro,
    ProPlus,
    Team,
    Business,
    /// A plan added on the server after this build. Named by its [`PlanTier`].
    #[serde(other)]
    Unknown,
}

/// What a server that states only the tier means by it.
impl From<PlanTier> for PlanLevel {
    fn from(tier: PlanTier) -> Self {
        match tier {
            PlanTier::Free => Self::Free,
            PlanTier::Pro => Self::Pro,
            PlanTier::Team => Self::Team,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanSource {
    Free,
    Subscription,
    Lifetime,
    TeamSeat,
    Grandfather,
    /// A source added on the server after this build. Shown as nothing rather
    /// than refusing the whole plan.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Active,
    Grace,
    Canceling,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncDeviceUsage {
    pub used: u32,
    /// `None` on paid plans, which have no device limit.
    pub max: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct ShareLinkUsage {
    pub used: u32,
    /// `None` is no limit.
    pub max: Option<u32>,
}

/// What the plan allows of share links, to say so ahead of time.
///
/// For hints only. Nothing may refuse, disable or hide anything because of
/// these numbers: they are as old as the last time the plan was read, and the
/// server's answer to the request itself is the one that counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareLimits {
    pub active_links: ShareLinkUsage,
    /// `None` is no limit: a link may be kept for ever.
    pub max_expiry_days: Option<u32>,
    /// `None` is no limit.
    pub max_bytes: Option<u64>,
    /// Whether a link may ask for a password.
    pub password: bool,
    /// Whether a link may be for chosen people, and for teams. `None` when the
    /// server does not say, as one that cannot restrict links does not.
    #[serde(default)]
    pub people: Option<bool>,
    #[serde(default)]
    pub teams: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanLimits {
    pub sync_devices: SyncDeviceUsage,
    pub env_sync: bool,
    /// `None` is unlimited: paid plans, and everyone while the server
    /// enforces no plan.
    pub relay_daily_bytes: Option<u64>,
    pub team_vault: bool,
    /// Whether the plan includes pushes to paired devices. A server from
    /// before the field existed does not say, and is read as "yes": its 402
    /// stays the truth, and "no" is only ever believed when it is stated.
    pub push_notifications: bool,
    /// `None` when the server did not say, which is neither "no links" nor
    /// "not allowed".
    pub share: Option<ShareLimits>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamSummary {
    pub id: SharedString,
    pub name: SharedString,
    /// The team's username, without the `@`. `None` from a server that gives
    /// teams none.
    pub handle: Option<SharedString>,
    pub role: SharedString,
    pub key_version: u32,
}

/// The answer to `GET /api/account/plan`.
///
/// Held in memory only, never written to disk: it is the server's to state, and
/// a copy that outlived the session would be a copy that could be wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSummary {
    pub tier: PlanTier,
    /// Finer than `tier`; see [`PlanSummary::shown_level`].
    pub level: PlanLevel,
    /// The account has paid once to support Zode. It comes with no service.
    pub supporter: bool,
    pub source: PlanSource,
    pub status: PlanStatus,
    /// ISO-8601, as the server sent it.
    pub renews_at: Option<SharedString>,
    pub ends_at: Option<SharedString>,
    pub limits: PlanLimits,
    pub team: Option<TeamSummary>,
    pub grandfather_env_until: Option<SharedString>,
    /// Always on the web origin; see [`on_web_origin`].
    pub upgrade_url: String,
    pub manage_url: String,
}

impl PlanSummary {
    /// The plan to name: `level`, or what `tier` says when the server named one
    /// this build does not know.
    pub fn shown_level(&self) -> PlanLevel {
        match self.level {
            PlanLevel::Unknown => self.tier.into(),
            level => level,
        }
    }

    /// Parses the plan route's body. An unknown tier is an error rather than a
    /// guess: calling a plan "Free" that is not would tell a paying user they
    /// had lost what they paid for.
    pub fn parse(body: &str, web_url: &str) -> anyhow::Result<Self> {
        let wire: PlanResponse = serde_json::from_str(body)?;
        Ok(Self {
            tier: wire.tier,
            level: wire.plan.unwrap_or_else(|| wire.tier.into()),
            supporter: wire.supporter,
            source: wire.source,
            status: wire.status,
            renews_at: wire.renews_at.map(Into::into),
            ends_at: wire.ends_at.map(Into::into),
            limits: PlanLimits {
                sync_devices: SyncDeviceUsage {
                    used: wire.limits.sync_devices.used,
                    max: wire.limits.sync_devices.max,
                },
                env_sync: wire.limits.env_sync,
                relay_daily_bytes: wire.limits.relay_daily_bytes,
                team_vault: wire.limits.team_vault,
                push_notifications: wire.limits.push_notifications,
                share: wire.limits.share,
            },
            team: wire.team.map(|team| TeamSummary {
                id: team.id.into(),
                name: team.name.into(),
                handle: team.handle.map(Into::into),
                role: team.role.into(),
                key_version: team.key_version,
            }),
            grandfather_env_until: wire
                .grandfather
                .and_then(|grandfather| grandfather.env_sync_until)
                .map(Into::into),
            upgrade_url: web_link(wire.upgrade_url, web_url, crate::PRICING_PATH),
            manage_url: web_link(wire.manage_url, web_url, crate::BILLING_PATH),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanResponse {
    tier: PlanTier,
    #[serde(default)]
    plan: Option<PlanLevel>,
    #[serde(default)]
    supporter: bool,
    source: PlanSource,
    status: PlanStatus,
    #[serde(default)]
    renews_at: Option<String>,
    #[serde(default)]
    ends_at: Option<String>,
    limits: LimitsResponse,
    #[serde(default)]
    team: Option<TeamResponse>,
    #[serde(default)]
    grandfather: Option<GrandfatherResponse>,
    #[serde(default)]
    upgrade_url: Option<String>,
    #[serde(default)]
    manage_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LimitsResponse {
    sync_devices: SyncDevicesResponse,
    env_sync: bool,
    relay_daily_bytes: Option<u64>,
    team_vault: bool,
    #[serde(default = "pushes_unless_told_otherwise")]
    push_notifications: bool,
    #[serde(default, deserialize_with = "share_limits_if_readable")]
    share: Option<ShareLimits>,
}

/// These only word hints, so a shape this build does not know must not cost the
/// rest of the plan with them.
fn share_limits_if_readable<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ShareLimits>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_else(|error| {
        log::warn!("the plan's share limits could not be read: {error}");
        None
    }))
}

fn pushes_unless_told_otherwise() -> bool {
    true
}

#[derive(Deserialize)]
struct SyncDevicesResponse {
    used: u32,
    max: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeamResponse {
    id: String,
    name: String,
    #[serde(default)]
    handle: Option<String>,
    role: String,
    key_version: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrandfatherResponse {
    #[serde(default)]
    env_sync_until: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanLimitReason {
    SyncDeviceLimit,
    EnvSyncNotInPlan,
    TeamVaultNotInPlan,
    TeamInactive,
    /// A member past the paid seats of a team that is still live.
    TeamSeatUnavailable,
    /// As many share links are live as the plan allows.
    ShareQuotaExceeded,
    ShareTooLarge,
    /// The link was asked to last longer than the plan's links may.
    ShareExpiryNotInPlan,
    SharePasswordNotInPlan,
    /// The link was to be for chosen people only.
    SharePeopleNotInPlan,
    /// The link was to be for a team.
    ShareTeamsNotInPlan,
    SyncKindNotInPlan,
    FeatureNotInPlan,
    /// A reason added on the server after this build, carried as its slug.
    Other(String),
}

/// A 402 from the server: the plan does not cover what was just asked.
///
/// Not a failure of the session. A 403 means "sign in again" to this editor; a
/// 402 never does, and the two must never be routed to the same place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanLimit {
    pub reason: PlanLimitReason,
    pub limit: Option<u64>,
    pub used: Option<u64>,
    /// Always on the web origin; see [`on_web_origin`].
    pub upgrade_url: String,
}

impl PlanLimit {
    /// Reads a 402 body. Never fails: a body that cannot be read still says the
    /// plan refused the request, which is the part that matters.
    pub fn from_body(body: &str, web_url: &str) -> Self {
        // Only the fields named here are read. The slug fallback matches the
        // one `classify` uses for every other refusal.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RefusalBody {
            error: String,
            #[serde(default)]
            limit: Option<u64>,
            #[serde(default)]
            used: Option<u64>,
            #[serde(default)]
            upgrade_url: Option<String>,
        }

        let parsed = serde_json::from_str::<RefusalBody>(body).ok();
        let reason = match parsed.as_ref().map(|parsed| parsed.error.as_str()) {
            Some("sync_device_limit") => PlanLimitReason::SyncDeviceLimit,
            Some("env_sync_not_in_plan") => PlanLimitReason::EnvSyncNotInPlan,
            Some("team_vault_not_in_plan") => PlanLimitReason::TeamVaultNotInPlan,
            Some("team_inactive") => PlanLimitReason::TeamInactive,
            Some("team_seat_unavailable") => PlanLimitReason::TeamSeatUnavailable,
            Some("share_quota_exceeded") => PlanLimitReason::ShareQuotaExceeded,
            Some("share_too_large") => PlanLimitReason::ShareTooLarge,
            Some("share_expiry_not_in_plan") => PlanLimitReason::ShareExpiryNotInPlan,
            Some("share_password_not_in_plan") => PlanLimitReason::SharePasswordNotInPlan,
            Some("share_people_not_in_plan") => PlanLimitReason::SharePeopleNotInPlan,
            Some("share_teams_not_in_plan") => PlanLimitReason::ShareTeamsNotInPlan,
            Some("sync_kind_not_in_plan") => PlanLimitReason::SyncKindNotInPlan,
            Some("feature_not_in_plan") => PlanLimitReason::FeatureNotInPlan,
            Some(other) => PlanLimitReason::Other(other.to_string()),
            None => PlanLimitReason::Other("http_402".into()),
        };
        let (limit, used, upgrade_url) = match parsed {
            Some(parsed) => (parsed.limit, parsed.used, parsed.upgrade_url),
            None => (None, None, None),
        };
        Self {
            reason,
            limit,
            used,
            upgrade_url: web_link(upgrade_url, web_url, crate::PRICING_PATH),
        }
    }

    /// What happened and what to do about it, in one or two sentences.
    ///
    /// The device sentence names the limit and not "device N of M": whether
    /// the server's `used` counts this device is not part of the contract, and
    /// a sentence that is off by one about somebody's own machines reads as a
    /// bug in the count.
    pub fn message(&self) -> Message {
        match &self.reason {
            PlanLimitReason::SyncDeviceLimit => match self.limit {
                Some(limit) => tr_message!("The Free plan syncs {limit} devices and this one is past the limit, so it won't sync. Revoke a device on the web or upgrade.", limit),
                None => mark("This device is past the Free plan's device limit, so it won't sync. Revoke a device on the web or upgrade.").into(),
            },
            PlanLimitReason::EnvSyncNotInPlan => {
                mark(".env sync is part of Pro. Nothing was uploaded; your synced files are still readable.").into()
            }
            PlanLimitReason::TeamVaultNotInPlan => {
                mark("Shared team files are part of the Team plan. Nothing was uploaded.").into()
            }
            PlanLimitReason::TeamInactive => {
                mark("Your team's plan has ended. Shared files are read-only.").into()
            }
            PlanLimitReason::TeamSeatUnavailable => {
                mark("Your team has more members than paid seats, and you are past them. Ask the team owner to add a seat.").into()
            }
            PlanLimitReason::ShareQuotaExceeded => match (self.limit, self.used) {
                (Some(limit), Some(used)) => tr_message!("Your plan's limit of live share links is {limit} and you have {used}, so no link was created. Delete links you no longer need, or see plans on the web.", limit, used),
                (Some(limit), None) => tr_message!("You have reached your plan's limit of live share links ({limit}), so no link was created. Delete links you no longer need, or see plans on the web.", limit),
                (None, _) => mark("You have reached your plan's limit of live share links, so no link was created. Delete links you no longer need, or see plans on the web.").into(),
            },
            PlanLimitReason::ShareTooLarge => {
                let max = self.limit.map(|bytes| format_file_size(bytes, false));
                let size = self.used.map(|bytes| format_file_size(bytes, false));
                match (max, size) {
                    // What `used` counts is not spelled out by the server, so
                    // it is only shown when it can be the size refused.
                    (Some(max), Some(size)) if self.used > self.limit && size != max => {
                        tr_message!("This is {size}, and a shared link on your plan holds up to {max}, so no link was created. Share less, or see plans on the web.", size, max)
                    }
                    (Some(max), _) => tr_message!("A shared link on your plan holds up to {max} and this is larger, so no link was created. Share less, or see plans on the web.", max),
                    (None, _) => mark("This is larger than your plan allows for one shared link, so no link was created. Share less, or see plans on the web.").into(),
                }
            }
            PlanLimitReason::ShareExpiryNotInPlan => {
                // No days would be no limit, which is nothing to refuse for.
                match (self.limit.filter(|days| *days > 0), self.used) {
                    (Some(limit), Some(used)) if used > limit => tr_message!("Links on your plan can last {limit} days at most and this one asked for {used}, so it was not created. Choose a shorter expiry, or see plans on the web.", limit, used),
                    (Some(limit), _) => tr_message!("Links on your plan can last {limit} days at most, so no link was created. Choose a shorter expiry, or see plans on the web.", limit),
                    (None, _) => mark("Your plan does not allow a link that lasts this long, so none was created. Choose a shorter expiry, or see plans on the web.").into(),
                }
            }
            PlanLimitReason::SharePasswordNotInPlan => {
                mark("Password-protected links are part of Pro Plus, so no link was created. Remove the password, or see plans on the web.").into()
            }
            PlanLimitReason::SharePeopleNotInPlan => {
                mark("Choosing who can open a link is part of Pro and the plans above it, so nothing was saved. Let anyone with the link open it, or see plans on the web.").into()
            }
            PlanLimitReason::ShareTeamsNotInPlan => {
                mark("Sharing a link with a team is part of the Team plan, so nothing was saved. Remove the team, or see plans on the web.").into()
            }
            PlanLimitReason::SyncKindNotInPlan => {
                mark("Syncing this kind of data is part of Pro. Nothing was uploaded. See plans on the web.").into()
            }
            PlanLimitReason::FeatureNotInPlan => {
                mark("This feature is not part of your plan. See plans on the web.").into()
            }
            PlanLimitReason::Other(slug) => tr_message!("Your plan does not cover this ({slug}). See your plan on the web.", slug),
        }
    }

    /// The same sentence in the language of the interface.
    pub fn sentence(&self) -> String {
        self.message().shown().to_string()
    }
}

impl std::fmt::Display for PlanLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message().fmt(f)
    }
}

/// Whether `candidate` is a page on the web app at `web_url`.
///
/// A plain prefix test is not enough: `https://zodekit.com.example` starts
/// with `https://zodekit.com`. The origin must end where the candidate's path,
/// query or fragment begins.
pub fn on_web_origin(candidate: &str, web_url: &str) -> bool {
    let origin = web_url.trim_end_matches('/');
    if origin.is_empty() {
        return false;
    }
    match candidate.strip_prefix(origin) {
        Some(rest) => rest.is_empty() || rest.starts_with(['/', '?', '#']),
        None => false,
    }
}

/// A link from the server if it is on the web origin, the page at `path` there
/// otherwise.
fn web_link(candidate: Option<String>, web_url: &str, path: &str) -> String {
    candidate
        .filter(|candidate| on_web_origin(candidate, web_url))
        .unwrap_or_else(|| crate::web_page(web_url, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB: &str = "https://zodekit.com";

    fn full_plan() -> serde_json::Value {
        serde_json::json!({
            "tier": "team",
            "source": "team_seat",
            "status": "active",
            "renewsAt": "2026-12-03T10:00:00.000Z",
            "endsAt": null,
            "limits": {
                "syncDevices": { "used": 3, "max": null },
                "envSync": true,
                "relayDailyBytes": 21474836480u64,
                "teamVault": true
            },
            "team": { "id": "t1", "name": "Acme", "handle": "acme", "role": "admin", "keyVersion": 2 },
            "grandfather": null,
            "upgradeUrl": "https://zodekit.com/pricing",
            "manageUrl": "https://zodekit.com/account/billing"
        })
    }

    #[test]
    fn a_full_plan_parses_every_field() {
        let plan = PlanSummary::parse(&full_plan().to_string(), WEB).expect("a valid plan");
        assert_eq!(plan.tier, PlanTier::Team);
        assert_eq!(plan.source, PlanSource::TeamSeat);
        assert_eq!(plan.status, PlanStatus::Active);
        assert_eq!(
            plan.renews_at.as_ref().map(|at| at.as_ref()),
            Some("2026-12-03T10:00:00.000Z")
        );
        assert_eq!(plan.ends_at, None);
        assert_eq!(
            plan.limits,
            PlanLimits {
                sync_devices: SyncDeviceUsage { used: 3, max: None },
                env_sync: true,
                relay_daily_bytes: Some(21_474_836_480),
                team_vault: true,
                push_notifications: true,
                share: None,
            }
        );
        assert_eq!(
            plan.team,
            Some(TeamSummary {
                id: "t1".into(),
                name: "Acme".into(),
                handle: Some("acme".into()),
                role: "admin".into(),
                key_version: 2,
            })
        );
        assert_eq!(plan.upgrade_url, "https://zodekit.com/pricing");
        assert_eq!(plan.manage_url, "https://zodekit.com/account/billing");
    }

    #[test]
    fn a_minimal_free_plan_parses_and_falls_back_to_the_web_pages() {
        let body = serde_json::json!({
            "tier": "free",
            "source": "grandfather",
            "status": "active",
            "limits": {
                "syncDevices": { "used": 2, "max": 2 },
                "envSync": true,
                "relayDailyBytes": 2147483648u64,
                "teamVault": false
            },
            "grandfather": { "envSyncUntil": "2027-11-03T00:00:00.000Z" }
        });
        let plan = PlanSummary::parse(&body.to_string(), WEB).expect("a valid plan");
        assert_eq!(plan.tier, PlanTier::Free);
        assert_eq!(plan.limits.sync_devices.max, Some(2));
        assert_eq!(plan.team, None);
        assert_eq!(
            plan.grandfather_env_until.as_ref().map(|at| at.as_ref()),
            Some("2027-11-03T00:00:00.000Z")
        );
        assert_eq!(plan.upgrade_url, "https://zodekit.com/pricing");
        assert_eq!(plan.manage_url, "https://zodekit.com/account/billing");
    }

    /// Paid plans, and everyone while the server enforces no plan, have no
    /// relay cap; the server says so with `null`. Older servers send a number.
    #[test]
    fn an_unlimited_relay_is_null_and_does_not_lose_the_plan() {
        let mut body = full_plan();
        body["limits"]["relayDailyBytes"] = serde_json::Value::Null;
        let plan = PlanSummary::parse(&body.to_string(), WEB).expect("a valid plan");
        assert_eq!(plan.limits.relay_daily_bytes, None);
        assert!(plan.limits.env_sync, "the other limits are kept");

        body["limits"]["relayDailyBytes"] = 5_368_709_120u64.into();
        let plan = PlanSummary::parse(&body.to_string(), WEB).expect("a valid plan");
        assert_eq!(plan.limits.relay_daily_bytes, Some(5_368_709_120));
    }

    #[test]
    fn the_level_comes_from_plan_and_the_tier_is_kept() {
        let mut body = full_plan();
        for (plan_name, tier_name, level) in [
            ("free", "free", PlanLevel::Free),
            ("pro", "pro", PlanLevel::Pro),
            ("pro_plus", "pro", PlanLevel::ProPlus),
            ("team", "team", PlanLevel::Team),
            ("business", "team", PlanLevel::Business),
        ] {
            body["plan"] = plan_name.into();
            body["tier"] = tier_name.into();
            let plan = PlanSummary::parse(&body.to_string(), WEB).expect("a valid plan");
            assert_eq!(plan.level, level, "{plan_name}");
            assert_eq!(plan.shown_level(), level, "{plan_name}");
            assert_eq!(plan.tier, body_tier(tier_name), "{plan_name}");
        }
    }

    fn body_tier(name: &str) -> PlanTier {
        serde_json::from_value(name.into()).expect("a tier")
    }

    #[test]
    fn a_server_that_sends_no_plan_is_read_by_its_tier() {
        let mut body = full_plan();
        for (tier_name, level) in [
            ("free", PlanLevel::Free),
            ("pro", PlanLevel::Pro),
            ("team", PlanLevel::Team),
        ] {
            body["tier"] = tier_name.into();
            let plan = PlanSummary::parse(&body.to_string(), WEB).expect("a valid plan");
            assert_eq!(plan.level, level, "{tier_name}");

            let mut stated_as_nothing = body.clone();
            stated_as_nothing["plan"] = serde_json::Value::Null;
            let plan =
                PlanSummary::parse(&stated_as_nothing.to_string(), WEB).expect("a valid plan");
            assert_eq!(plan.level, level, "{tier_name} with a null plan");
        }
    }

    #[test]
    fn a_plan_sold_after_this_build_is_unknown_and_named_by_its_tier() {
        let mut body = full_plan();
        body["plan"] = "galaxy".into();
        let plan = PlanSummary::parse(&body.to_string(), WEB).expect("still a plan");
        assert_eq!(plan.level, PlanLevel::Unknown);
        assert_eq!(plan.shown_level(), PlanLevel::Team);
    }

    #[test]
    fn a_supporter_is_one_only_when_the_server_says_so() {
        let mut body = full_plan();
        let read = |body: &serde_json::Value| {
            PlanSummary::parse(&body.to_string(), WEB)
                .expect("a valid plan")
                .supporter
        };
        assert!(!read(&body));

        body["supporter"] = true.into();
        assert!(read(&body));
    }

    /// A released build outlives the server it was made for.
    #[test]
    fn share_limits_this_build_cannot_read_cost_nothing_but_themselves() {
        for share in [
            serde_json::json!({ "activeLinks": 5 }),
            serde_json::json!({ "activeLinks": { "used": 1, "max": 5 }, "password": "yes" }),
            serde_json::json!("unlimited"),
        ] {
            let mut body = full_plan();
            body["limits"]["share"] = share;
            let plan = PlanSummary::parse(&body.to_string(), WEB).expect("the plan is still read");
            assert_eq!(plan.tier, PlanTier::Team);
            assert_eq!(plan.limits.share, None);
        }
    }

    #[test]
    fn share_limits_are_read_when_stated_and_left_unsaid_when_not() {
        let mut body = full_plan();
        let read = |body: &serde_json::Value| {
            PlanSummary::parse(&body.to_string(), WEB)
                .expect("a valid plan")
                .limits
                .share
        };
        assert_eq!(read(&body), None, "a server that does not say");

        body["limits"]["share"] = serde_json::Value::Null;
        assert_eq!(read(&body), None);

        body["limits"]["share"] = serde_json::json!({
            "activeLinks": { "used": 3, "max": 100 },
            "maxExpiryDays": 90,
            "maxBytes": 5242880,
            "password": false
        });
        assert_eq!(
            read(&body),
            Some(ShareLimits {
                active_links: ShareLinkUsage {
                    used: 3,
                    max: Some(100)
                },
                max_expiry_days: Some(90),
                max_bytes: Some(5_242_880),
                password: false,
                people: None,
                teams: None,
            })
        );

        // No limit is `null` on the wire, for a plan without one and for
        // everyone while the server enforces no plan.
        body["limits"]["share"] = serde_json::json!({
            "activeLinks": { "used": 1200, "max": null },
            "maxExpiryDays": null,
            "maxBytes": null,
            "password": true,
            "people": true,
            "teams": false
        });
        assert_eq!(
            read(&body),
            Some(ShareLimits {
                active_links: ShareLinkUsage {
                    used: 1200,
                    max: None
                },
                max_expiry_days: None,
                max_bytes: None,
                password: true,
                people: Some(true),
                teams: Some(false),
            })
        );
    }

    fn refusal(slug: &str, limit: Option<u64>, used: Option<u64>) -> PlanLimit {
        let mut body = serde_json::json!({ "error": slug, "tier": "free", "plan": "free" });
        if let Some(limit) = limit {
            body["limit"] = limit.into();
        }
        if let Some(used) = used {
            body["used"] = used.into();
        }
        PlanLimit::from_body(&body.to_string(), WEB)
    }

    const NEW_REFUSALS: [(&str, PlanLimitReason); 8] = [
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
    ];

    #[test]
    fn each_sharing_and_sync_refusal_has_a_sentence_of_its_own() {
        let mut sentences = std::collections::HashSet::new();
        for (slug, reason) in NEW_REFUSALS {
            let limit = refusal(slug, None, None);
            assert_eq!(limit.reason, reason, "{slug}");
            let sentence = limit.sentence();
            assert!(sentence.contains("plan"), "{slug}: {sentence}");
            assert!(!sentence.contains(slug), "{slug}: {sentence}");
            assert!(!sentence.contains("None"), "{slug}: {sentence}");
            assert!(!sentence.contains('{'), "{slug}: {sentence}");
            assert!(sentences.insert(sentence), "{slug} shares a sentence");
        }
    }

    #[test]
    fn a_slug_that_only_resembles_a_known_one_is_still_unknown() {
        for slug in ["share_quota", "share_too_large_now", "feature_not_in_plans"] {
            let limit = refusal(slug, None, None);
            assert_eq!(limit.reason, PlanLimitReason::Other(slug.into()));
            assert!(limit.sentence().contains(slug));
        }
    }

    #[test]
    fn a_full_quota_of_links_is_told_with_its_numbers() {
        let sentence = refusal("share_quota_exceeded", Some(5), Some(7)).sentence();
        assert!(sentence.contains('5'), "{sentence}");
        assert!(sentence.contains('7'), "{sentence}");
        assert!(sentence.contains("Delete"), "{sentence}");

        let sentence = refusal("share_quota_exceeded", Some(5), None).sentence();
        assert!(sentence.contains('5'), "{sentence}");
    }

    #[test]
    fn a_share_too_large_names_both_sizes_in_words_people_read() {
        let sentence = refusal("share_too_large", Some(1_048_576), Some(2_097_152)).sentence();
        assert!(sentence.contains("1.0MiB"), "{sentence}");
        assert!(sentence.contains("2.0MiB"), "{sentence}");
        assert!(!sentence.contains("1048576"), "{sentence}");

        // A size the server did not send, one that rounds to the limit, and one
        // that is under it are all left out rather than shown.
        for used in [None, Some(1_048_577), Some(10)] {
            let sentence = refusal("share_too_large", Some(1_048_576), used).sentence();
            assert_eq!(sentence.matches("MiB").count(), 1, "{used:?}: {sentence}");
            assert!(!sentence.contains("10B"), "{used:?}: {sentence}");
        }
    }

    #[test]
    fn a_link_asked_to_last_too_long_is_told_how_long_it_may() {
        let sentence = refusal("share_expiry_not_in_plan", Some(30), Some(365)).sentence();
        assert!(sentence.contains("30 days"), "{sentence}");
        assert!(sentence.contains("365"), "{sentence}");

        for used in [None, Some(7)] {
            let sentence = refusal("share_expiry_not_in_plan", Some(30), used).sentence();
            assert!(sentence.contains("30 days"), "{used:?}: {sentence}");
            assert!(!sentence.contains('7'), "{used:?}: {sentence}");
        }

        let sentence = refusal("share_expiry_not_in_plan", Some(0), None).sentence();
        assert!(!sentence.contains('0'), "{sentence}");
    }

    /// A member past the paid seats of a team that is still active: the plan has
    /// not ended, and only the owner can fix it, by adding a seat.
    #[test]
    fn a_member_past_the_paid_seats_is_told_to_ask_the_owner() {
        let limit = PlanLimit::from_body(r#"{"error":"team_seat_unavailable"}"#, WEB);
        let sentence = limit.sentence();
        assert!(sentence.contains("owner"), "{sentence}");
        assert!(!sentence.contains("ended"), "{sentence}");
    }

    /// Pushes are in the plan unless the server says they are not: a server
    /// from before the field must not switch them off here.
    #[test]
    fn push_notifications_are_read_when_stated_and_assumed_when_not() {
        let mut body = full_plan();
        let read = |body: &serde_json::Value| {
            PlanSummary::parse(&body.to_string(), WEB)
                .expect("a valid plan")
                .limits
                .push_notifications
        };
        assert!(read(&body), "a server that does not say");

        body["limits"]["pushNotifications"] = false.into();
        assert!(!read(&body));

        body["limits"]["pushNotifications"] = true.into();
        assert!(read(&body));
    }

    #[test]
    fn an_unknown_tier_is_refused_rather_than_guessed() {
        let mut body = full_plan();
        body["tier"] = "enterprise".into();
        assert!(PlanSummary::parse(&body.to_string(), WEB).is_err());
    }

    #[test]
    fn an_unknown_source_or_status_does_not_lose_the_plan() {
        let mut body = full_plan();
        body["source"] = "gift".into();
        body["status"] = "paused_for_review".into();
        let plan = PlanSummary::parse(&body.to_string(), WEB).expect("still a plan");
        assert_eq!(plan.source, PlanSource::Unknown);
        assert_eq!(plan.status, PlanStatus::Unknown);
    }

    #[test]
    fn links_to_another_origin_are_replaced_with_the_web_pages() {
        let mut body = full_plan();
        body["upgradeUrl"] = "https://zodekit.com.evil.example/pricing".into();
        body["manageUrl"] = "javascript:alert(1)".into();
        let plan = PlanSummary::parse(&body.to_string(), WEB).expect("a valid plan");
        assert_eq!(plan.upgrade_url, "https://zodekit.com/pricing");
        assert_eq!(plan.manage_url, "https://zodekit.com/account/billing");
    }

    #[test]
    fn the_origin_check_ends_where_the_path_begins() {
        assert!(on_web_origin("https://zodekit.com", WEB));
        assert!(on_web_origin("https://zodekit.com/pricing", WEB));
        assert!(on_web_origin("https://zodekit.com/pricing?plan=pro", WEB));
        assert!(on_web_origin(
            "https://zodekit.com/pricing",
            "https://zodekit.com/"
        ));
        assert!(!on_web_origin(
            "https://zodekit.com.evil.example/pricing",
            WEB
        ));
        assert!(!on_web_origin("https://zodekit.comevil.example", WEB));
        assert!(!on_web_origin("http://zodekit.com/pricing", WEB));
        assert!(!on_web_origin(
            "https://evil.example/?https://zodekit.com",
            WEB
        ));
        assert!(!on_web_origin("", WEB));
    }

    #[test]
    fn each_refusal_reason_is_read_with_its_numbers() {
        for (slug, reason) in [
            ("sync_device_limit", PlanLimitReason::SyncDeviceLimit),
            ("env_sync_not_in_plan", PlanLimitReason::EnvSyncNotInPlan),
            (
                "team_vault_not_in_plan",
                PlanLimitReason::TeamVaultNotInPlan,
            ),
            ("team_inactive", PlanLimitReason::TeamInactive),
        ] {
            let body = serde_json::json!({
                "error": slug,
                "limit": 2,
                "used": 3,
                "tier": "free",
                "upgradeUrl": "https://zodekit.com/pricing?from=editor"
            });
            let limit = PlanLimit::from_body(&body.to_string(), WEB);
            assert_eq!(limit.reason, reason, "{slug}");
            assert_eq!(limit.limit, Some(2));
            assert_eq!(limit.used, Some(3));
            assert_eq!(limit.upgrade_url, "https://zodekit.com/pricing?from=editor");
            assert!(!limit.sentence().is_empty(), "{slug} has nothing to say");
        }
    }

    #[test]
    fn an_old_server_body_with_only_the_slug_still_reads() {
        let limit = PlanLimit::from_body(r#"{"error":"sync_device_limit"}"#, WEB);
        assert_eq!(limit.reason, PlanLimitReason::SyncDeviceLimit);
        assert_eq!(limit.limit, None);
        assert_eq!(limit.upgrade_url, "https://zodekit.com/pricing");
    }

    #[test]
    fn a_missing_or_garbled_body_is_still_a_plan_refusal() {
        for body in ["", "<html>Payment Required</html>", r#"{"error":7}"#] {
            let limit = PlanLimit::from_body(body, WEB);
            assert_eq!(
                limit.reason,
                PlanLimitReason::Other("http_402".into()),
                "{body:?}"
            );
            assert_eq!(limit.upgrade_url, "https://zodekit.com/pricing");
        }
    }

    #[test]
    fn an_unknown_reason_keeps_its_slug() {
        let limit = PlanLimit::from_body(r#"{"error":"seat_limit"}"#, WEB);
        assert_eq!(limit.reason, PlanLimitReason::Other("seat_limit".into()));
        assert!(limit.sentence().contains("seat_limit"));
    }

    #[test]
    fn a_refusal_link_to_another_origin_is_never_kept() {
        let limit = PlanLimit::from_body(
            r#"{"error":"env_sync_not_in_plan","upgradeUrl":"https://evil.example/pricing"}"#,
            WEB,
        );
        assert_eq!(limit.upgrade_url, "https://zodekit.com/pricing");
    }

    #[test]
    fn the_sentences_say_what_happened_and_what_to_do() {
        let limit = |reason| PlanLimit {
            reason,
            limit: Some(2),
            used: Some(3),
            upgrade_url: format!("{WEB}/pricing"),
        };
        let device = limit(PlanLimitReason::SyncDeviceLimit).sentence();
        assert!(device.contains("2"), "{device}");
        assert!(device.contains("Free"), "{device}");
        assert!(device.contains("won't sync"), "{device}");
        assert!(device.contains("Revoke a device on the web"), "{device}");

        let env = limit(PlanLimitReason::EnvSyncNotInPlan).sentence();
        assert_eq!(
            env,
            ".env sync is part of Pro. Nothing was uploaded; your synced files are still readable."
        );

        let team = limit(PlanLimitReason::TeamInactive).sentence();
        assert_eq!(
            team,
            "Your team's plan has ended. Shared files are read-only."
        );

        // A refusal that carries no number still makes a sentence, and does not
        // invent one.
        let unnumbered = PlanLimit {
            limit: None,
            used: None,
            ..limit(PlanLimitReason::SyncDeviceLimit)
        }
        .sentence();
        assert!(!unnumbered.contains("None"), "{unnumbered}");
        assert!(unnumbered.contains("won't sync"), "{unnumbered}");
    }
}
