//! What the account looks like: the sign-in window, and the actions the rail
//! dispatches.
//!
//! The rail button itself lives in `sidebar`, beside the other rail items, and
//! reaches this crate only through [`zode_actions::account`] — so the sidebar
//! does not depend on the account's UI, and this crate does not depend on the
//! sidebar.

mod account_menu_header;
mod diff_modal;
mod plan_badge;
mod recovery_key_modal;
mod sign_in_modal;
mod sync_modal;
#[cfg(test)]
mod test_support;

use gpui::{App, Window, actions};
use i18n::{mark, t, tr, translate};
use ui::prelude::*;
use workspace::Workspace;
use zode_account::{Account, AccountStatus, PlanLevel, PlanSource, PlanStatus, PlanSummary};
use zode_sync::{SyncSession, SyncStatus};

pub use account_menu_header::{AccountHeaderText, account_header_text, account_menu_header};
pub use diff_modal::DiffModal;
pub use plan_badge::{PlanBadge, PlanBadgeKind, plan_badge};
pub use recovery_key_modal::{RecoveryKeyModal, RecoveryKeyMode};
pub use sign_in_modal::SignInModal;
pub use sync_modal::SyncModal;

/// Where a signed-in user goes to manage their account.
///
/// Points straight at the device list rather than a landing page: the reason
/// someone opens this from the editor is to see, rename, or remove a machine.
const ACCOUNT_WEB_PATH: &str = "/account/devices";

actions!(
    zode_account,
    [
        /// Opens the plans page on the web. Paying happens there, never in the
        /// editor.
        UpgradePlan,
        /// Opens the billing page on the web.
        ManagePlan
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace
            .register_action(sign_in)
            .register_action(sign_out)
            .register_action(open_account_on_web)
            .register_action(sync_settings)
            .register_action(show_recovery_key)
            .register_action(enter_recovery_key)
            .register_action(rotate_recovery_key)
            .register_action(|_, _: &UpgradePlan, _window, cx| {
                cx.open_url(&zode_account::pricing_url())
            })
            .register_action(|_, _: &ManagePlan, _window, cx| {
                cx.open_url(&zode_account::billing_url())
            });
    })
    .detach();
}

/// Reads the plan, if someone is signed in. For the moments the README names:
/// the account menu or a sync window opening.
pub fn refresh_plan(cx: &mut App) {
    if let Some(account) = Account::global(cx) {
        account.update(cx, |account, cx| account.refresh_plan(cx));
    }
}

fn sign_in(
    workspace: &mut Workspace,
    _: &zode_actions::account::SignIn,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(account) = Account::global(cx) else {
        return;
    };
    if account.read(cx).status().is_signed_in() {
        return;
    }

    // Started before the modal opens so the modal has a code to show as soon
    // as one arrives, rather than opening onto an empty box.
    account.update(cx, |account, cx| account.sign_in(cx));
    workspace.toggle_modal(window, cx, |_window, cx| SignInModal::new(account, cx));
}

fn sign_out(
    _: &mut Workspace,
    _: &zode_actions::account::SignOut,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(account) = Account::global(cx) else {
        return;
    };
    account
        .update(cx, |account, cx| account.sign_out(cx))
        .detach();
}

fn open_account_on_web(
    _: &mut Workspace,
    _: &zode_actions::account::OpenAccountOnWeb,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // `web_url`, not `api_url`. Stripping `/api` off the API base was right
    // only while the API answered on the site's own host; once it moved to
    // `api.zodekit.com` this opened a link to a host that serves no pages.
    cx.open_url(&format!("{}{ACCOUNT_WEB_PATH}", zode_account::web_url()));
}

/// Opens the push/pull window, asking for a recovery key first when this
/// machine has none.
///
/// The key is read from the OS keychain, which is not a network call — so
/// opening this window on a machine that has never synced still sends nothing.
fn sync_settings(
    // The window is opened from the spawned task below, once the keychain has
    // answered, so this borrow is not the one that opens it.
    _workspace: &mut Workspace,
    _: &zode_actions::account::SyncSettings,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = SyncSession::global(cx) else {
        return;
    };
    refresh_plan(cx);
    // Opens the diff window the moment there is something to decide. Attached
    // here rather than globally so a user who never opens sync never gets an
    // observer either.
    watch_for_divergence(&session, window, cx);

    let loading = session.update(cx, |session, cx| session.load_key(cx));
    let handle = cx.entity().downgrade();
    let session_for_task = session.clone();

    cx.spawn_in(window, async move |_, cx| {
        let loaded = loading.await;
        let needs_key = session_for_task.read_with(cx, |session, cx| !session.has_key(cx));

        _ = handle.update_in(cx, |workspace, window, cx| {
            if loaded.is_err() {
                // The keychain did not answer, which is not the same as having
                // no key: offering to create one here could strand the data
                // under a second key. The reveal window says what went wrong.
                workspace.toggle_modal(window, cx, |window, cx| {
                    RecoveryKeyModal::new(session_for_task, RecoveryKeyMode::Reveal, window, cx)
                });
            } else if needs_key {
                // First time on this machine. Which question to ask is the
                // user's to answer -- creating a key on a machine that should
                // have adopted an existing one is how synced data gets
                // stranded under a key nobody kept.
                workspace.toggle_modal(window, cx, |window, cx| {
                    RecoveryKeyModal::new(session_for_task, RecoveryKeyMode::Create, window, cx)
                });
            } else {
                workspace.toggle_modal(window, cx, |_window, cx| {
                    SyncModal::new(session_for_task, cx)
                });
            }
        });
    })
    .detach();
}

/// Opens the diff window the moment the session has something to decide.
///
/// `observe_in` rather than `observe`: opening a modal needs a `Window`, and
/// the plain observer does not carry one.
fn watch_for_divergence(
    session: &gpui::Entity<SyncSession>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    cx.observe_in(session, window, |workspace, session, window, cx| {
        if session.read(cx).pending().is_none() {
            return;
        }
        workspace.toggle_modal(window, cx, |_window, cx| DiffModal::new(session, cx));
    })
    .detach();
}

fn show_recovery_key(
    workspace: &mut Workspace,
    _: &zode_actions::account::ShowRecoveryKey,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = SyncSession::global(cx) else {
        return;
    };
    workspace.toggle_modal(window, cx, |window, cx| {
        RecoveryKeyModal::new(session, RecoveryKeyMode::Reveal, window, cx)
    });
}

fn enter_recovery_key(
    workspace: &mut Workspace,
    _: &zode_actions::account::EnterRecoveryKey,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = SyncSession::global(cx) else {
        return;
    };
    workspace.toggle_modal(window, cx, |window, cx| {
        RecoveryKeyModal::new(session, RecoveryKeyMode::Enter, window, cx)
    });
}

/// Replaces the recovery key and re-encrypts everything stored under it.
///
/// The only action that actually cuts a lost machine off from synced data —
/// revoking a device on the web ends its session but leaves it holding a key
/// that still opens whatever it already downloaded.
fn rotate_recovery_key(
    workspace: &mut Workspace,
    _: &zode_actions::account::RotateRecoveryKey,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = SyncSession::global(cx) else {
        return;
    };
    workspace.toggle_modal(window, cx, |window, cx| {
        RecoveryKeyModal::new(session, RecoveryKeyMode::Rotate, window, cx)
    });
}

/// One line describing what sync last did, for the account menu.
pub fn sync_summary(status: &SyncStatus) -> Option<SharedString> {
    match status {
        SyncStatus::Idle => None,
        SyncStatus::Working => Some(t("Syncing…").into()),
        SyncStatus::Done(text) => Some(text.clone()),
        SyncStatus::NeedsKey => Some(t("No recovery key on this machine").into()),
        SyncStatus::KeyMismatch => Some(t("Stored data needs a different recovery key").into()),
        SyncStatus::PlanLimited(limit) => Some(limit.sentence().into()),
        SyncStatus::Failed(text) => Some(text.clone()),
    }
}

/// One line naming the plan, for the account menu.
pub fn plan_summary(plan: &PlanSummary) -> SharedString {
    match plan.shown_level() {
        PlanLevel::Free => match plan.limits.sync_devices.max {
            Some(max) => tr!(
                "Plan: Free · {used} of {max} synced devices",
                used = plan.limits.sync_devices.used,
                max
            )
            .into(),
            None => t("Plan: Free").into(),
        },
        // `shown_level` never gives `Unknown`.
        PlanLevel::Pro | PlanLevel::Unknown => match paid_period(plan) {
            Some(when) => tr!("Plan: Pro ({when})", when).into(),
            None => t("Plan: Pro").into(),
        },
        PlanLevel::ProPlus => match paid_period(plan) {
            Some(when) => tr!("Plan: Pro Plus ({when})", when).into(),
            None => t("Plan: Pro Plus").into(),
        },
        PlanLevel::Team => match &plan.team {
            Some(team) => tr!("Plan: Team \u{2014} {team}", team = team.name).into(),
            None => t("Plan: Team").into(),
        },
        PlanLevel::Business => match &plan.team {
            Some(team) => tr!("Plan: Business \u{2014} {team}", team = team.name).into(),
            None => t("Plan: Business").into(),
        },
    }
}

/// How long a personal plan is good for: for ever, until it renews, or until
/// it ends.
fn paid_period(plan: &PlanSummary) -> Option<String> {
    if plan.source == PlanSource::Lifetime {
        Some(t("lifetime").to_string())
    } else if plan.status == PlanStatus::Canceling {
        plan.ends_at
            .as_ref()
            .and_then(|at| short_date(at))
            .map(|date| tr!("ends {date}", date))
    } else {
        plan.renews_at
            .as_ref()
            .and_then(|at| short_date(at))
            .map(|date| tr!("renews {date}", date))
    }
}

/// "3 Dec" from an ISO-8601 timestamp, read from its date part only. Anything
/// that is not one gives `None` rather than a wrong date.
fn short_date(iso: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        mark("Jan"),
        mark("Feb"),
        mark("Mar"),
        mark("Apr"),
        mark("May"),
        mark("Jun"),
        mark("Jul"),
        mark("Aug"),
        mark("Sep"),
        mark("Oct"),
        mark("Nov"),
        mark("Dec"),
    ];
    let date = iso.get(..10)?;
    let mut parts = date.split('-');
    let (_year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    let month: usize = month.parse().ok()?;
    let day: u8 = day.parse().ok()?;
    let name = MONTHS.get(month.checked_sub(1)?)?;
    (1..=31)
        .contains(&day)
        .then(|| tr!("{day} {month}", day, month = translate(name)))
}

/// What the account menu offers about the plan.
#[derive(Debug, PartialEq, Eq)]
pub struct PlanMenu {
    pub line: Option<SharedString>,
    pub upgrade: bool,
    pub manage: bool,
}

/// Free is offered an upgrade, a paid plan its billing page, and an account
/// whose plan has not been read yet both, rather than a guess.
pub fn plan_menu(plan: Option<&PlanSummary>) -> PlanMenu {
    match plan {
        None => PlanMenu {
            line: None,
            upgrade: true,
            manage: true,
        },
        Some(plan) => {
            let free = plan.shown_level() == PlanLevel::Free;
            PlanMenu {
                line: Some(plan_summary(plan)),
                upgrade: free,
                manage: !free,
            }
        }
    }
}

/// One line describing the account, for a tooltip or a menu header.
pub fn status_summary(status: &AccountStatus) -> SharedString {
    match status {
        AccountStatus::SignedOut => t("Sign in to Zode").into(),
        AccountStatus::WaitingForApproval { user_code, .. } => {
            tr!("Waiting for approval — {user_code}", user_code).into()
        }
        AccountStatus::SignedIn(user) => user.email.clone(),
        AccountStatus::Offline(user) => tr!("{email} (offline)", email = user.email).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zode_account::{PlanLimits, PlanTier, SyncDeviceUsage, TeamSummary};

    fn plan(tier: PlanTier, source: PlanSource) -> PlanSummary {
        PlanSummary {
            tier,
            level: tier.into(),
            supporter: false,
            source,
            status: PlanStatus::Active,
            renews_at: None,
            ends_at: None,
            limits: PlanLimits {
                sync_devices: SyncDeviceUsage {
                    used: 2,
                    max: Some(2),
                },
                env_sync: false,
                relay_daily_bytes: Some(5_368_709_120),
                team_vault: false,
                push_notifications: true,
                share: None,
            },
            team: None,
            grandfather_env_until: None,
            upgrade_url: "https://zodekit.com/pricing".into(),
            manage_url: "https://zodekit.com/account/billing".into(),
        }
    }

    fn user(name: Option<&str>) -> zode_account::AccountUser {
        zode_account::AccountUser {
            id: "1".into(),
            email: "jane@example.com".into(),
            name: name.map(|name| SharedString::from(name.to_string())),
            avatar_url: None,
        }
    }

    #[test]
    fn the_header_names_the_account_and_its_plan() {
        let text = account_header_text(&user(Some("jane")), Some("Plan: Pro".into()));
        assert_eq!(text.title, "jane");
        assert_eq!(
            text.subtitle.as_ref().map(|line| line.as_ref()),
            Some("Plan: Pro")
        );
        assert_eq!(text.initial, "J");
    }

    #[test]
    fn the_header_falls_back_to_the_email_and_never_disappears() {
        let unread = account_header_text(&user(Some("Jane")), None);
        assert_eq!(unread.title, "Jane");
        assert_eq!(
            unread.subtitle.as_ref().map(|line| line.as_ref()),
            Some("jane@example.com")
        );

        let nameless = account_header_text(&user(None), None);
        assert_eq!(nameless.title, "jane@example.com");
        assert_eq!(nameless.subtitle, None);
        assert_eq!(nameless.initial, "J");

        let blank = account_header_text(&user(Some("  ")), Some("Plan: Free".into()));
        assert_eq!(blank.title, "jane@example.com");
        assert_eq!(
            blank.subtitle.as_ref().map(|line| line.as_ref()),
            Some("Plan: Free")
        );

        let symbols = account_header_text(&user(Some("…")), None);
        assert_eq!(symbols.initial, "?");
    }

    #[test]
    fn free_counts_the_synced_devices() {
        assert_eq!(
            plan_summary(&plan(PlanTier::Free, PlanSource::Free)),
            "Plan: Free · 2 of 2 synced devices"
        );
    }

    #[test]
    fn pro_says_when_it_renews_or_ends() {
        let mut pro = plan(PlanTier::Pro, PlanSource::Subscription);
        pro.limits.sync_devices.max = None;
        pro.renews_at = Some("2026-12-03T10:00:00.000Z".into());
        assert_eq!(plan_summary(&pro), "Plan: Pro (renews 3 Dec)");

        pro.status = PlanStatus::Canceling;
        pro.renews_at = None;
        pro.ends_at = Some("2027-01-15T00:00:00.000Z".into());
        assert_eq!(plan_summary(&pro), "Plan: Pro (ends 15 Jan)");

        let lifetime = plan(PlanTier::Pro, PlanSource::Lifetime);
        assert_eq!(plan_summary(&lifetime), "Plan: Pro (lifetime)");

        // A date the server wrote some other way is left out, not misread.
        let mut odd = plan(PlanTier::Pro, PlanSource::Subscription);
        odd.renews_at = Some("next month".into());
        assert_eq!(plan_summary(&odd), "Plan: Pro");
    }

    #[test]
    fn team_names_the_team() {
        let mut team = plan(PlanTier::Team, PlanSource::TeamSeat);
        team.team = Some(TeamSummary {
            id: "t1".into(),
            name: "Acme".into(),
            handle: None,
            role: "member".into(),
            key_version: 1,
        });
        assert_eq!(plan_summary(&team), "Plan: Team — Acme");
    }

    #[test]
    fn the_menu_offers_what_fits_the_plan() {
        assert_eq!(
            plan_menu(None),
            PlanMenu {
                line: None,
                upgrade: true,
                manage: true,
            }
        );
        let free = plan_menu(Some(&plan(PlanTier::Free, PlanSource::Free)));
        assert_eq!(
            free.line.as_ref().map(|line| line.as_ref()),
            Some("Plan: Free · 2 of 2 synced devices")
        );
        assert!(free.upgrade && !free.manage);
        let pro = plan_menu(Some(&plan(PlanTier::Pro, PlanSource::Subscription)));
        assert!(!pro.upgrade && pro.manage);
    }

    fn at_level(tier: PlanTier, level: PlanLevel, source: PlanSource) -> PlanSummary {
        PlanSummary {
            level,
            ..plan(tier, source)
        }
    }

    #[test]
    fn pro_plus_is_named_as_itself() {
        let mut pro_plus = at_level(PlanTier::Pro, PlanLevel::ProPlus, PlanSource::Subscription);
        assert_eq!(plan_summary(&pro_plus), "Plan: Pro Plus");

        pro_plus.renews_at = Some("2026-12-03T10:00:00.000Z".into());
        assert_eq!(plan_summary(&pro_plus), "Plan: Pro Plus (renews 3 Dec)");

        pro_plus.status = PlanStatus::Canceling;
        pro_plus.ends_at = Some("2027-01-15T00:00:00.000Z".into());
        assert_eq!(plan_summary(&pro_plus), "Plan: Pro Plus (ends 15 Jan)");

        let lifetime = at_level(PlanTier::Pro, PlanLevel::ProPlus, PlanSource::Lifetime);
        assert_eq!(plan_summary(&lifetime), "Plan: Pro Plus (lifetime)");
    }

    #[test]
    fn business_names_the_team() {
        let mut business = at_level(PlanTier::Team, PlanLevel::Business, PlanSource::TeamSeat);
        assert_eq!(plan_summary(&business), "Plan: Business");
        business.team = Some(TeamSummary {
            id: "t1".into(),
            name: "Acme".into(),
            handle: None,
            role: "member".into(),
            key_version: 1,
        });
        assert_eq!(plan_summary(&business), "Plan: Business — Acme");
    }

    #[test]
    fn a_plan_this_build_does_not_know_reads_as_its_tier() {
        for (tier, source) in [
            (PlanTier::Free, PlanSource::Free),
            (PlanTier::Pro, PlanSource::Subscription),
            (PlanTier::Team, PlanSource::TeamSeat),
        ] {
            let unknown = at_level(tier, PlanLevel::Unknown, source);
            assert_eq!(
                plan_menu(Some(&unknown)),
                plan_menu(Some(&plan(tier, source))),
                "{tier:?}"
            );
        }
    }

    #[test]
    fn a_paying_account_is_offered_its_billing_page_and_never_an_upgrade() {
        for (tier, level) in [
            (PlanTier::Pro, PlanLevel::ProPlus),
            (PlanTier::Team, PlanLevel::Business),
        ] {
            let menu = plan_menu(Some(&at_level(tier, level, PlanSource::Subscription)));
            assert!(!menu.upgrade && menu.manage, "{level:?}");
        }

        // The buttons follow the plan named on the line above them.
        let menu = plan_menu(Some(&at_level(
            PlanTier::Free,
            PlanLevel::Pro,
            PlanSource::Subscription,
        )));
        assert!(!menu.upgrade && menu.manage);
    }

    #[test]
    fn the_plan_line_is_shown_in_the_language_of_the_interface() {
        let _language = i18n::set_language_for_test("vi");
        let mut pro_plus = at_level(PlanTier::Pro, PlanLevel::ProPlus, PlanSource::Subscription);
        assert_eq!(plan_summary(&pro_plus), "Gói: Pro Plus");
        pro_plus.source = PlanSource::Lifetime;
        assert!(plan_summary(&pro_plus).starts_with("Gói: Pro Plus ("));

        let mut business = at_level(PlanTier::Team, PlanLevel::Business, PlanSource::TeamSeat);
        assert_eq!(plan_summary(&business), "Gói: Business");
        business.team = Some(TeamSummary {
            id: "t1".into(),
            name: "Acme".into(),
            handle: None,
            role: "member".into(),
            key_version: 1,
        });
        assert_eq!(plan_summary(&business), "Gói: Business — Acme");
    }

    #[test]
    fn a_plan_refusal_is_summarised_by_its_sentence() {
        let limit = zode_account::PlanLimit::from_body(
            r#"{"error":"sync_device_limit","limit":2}"#,
            &zode_account::web_url(),
        );
        assert_eq!(
            sync_summary(&SyncStatus::PlanLimited(limit.clone())),
            Some(limit.sentence().into())
        );
    }
}
