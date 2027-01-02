use gpui::{App, Context, Entity, FontWeight, Hsla, IntoElement, Render, Subscription, Window};
use ui::{Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView};
use zode_account::{Account, PlanLevel, PlanSource, PlanSummary};

use crate::{ManagePlan, UpgradePlan, plan_summary};

const PADDING_X: f32 = 7.;
const PADDING_Y: f32 = 1.;
const RADIUS: f32 = 5.;
const LABEL_SIZE: f32 = 10.;

/// A tag at the right end of the status bar naming the account's plan: a quiet
/// outline for Free, a raised bold badge for a paid plan. Signed out, or a plan
/// not read yet, shows nothing: the tag only ever states what the server said, never a guess.
pub struct PlanBadge {
    account: Option<Entity<Account>>,
    _account_subscription: Option<Subscription>,
}

impl PlanBadge {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let account = Account::global(cx);
        let subscription = account
            .as_ref()
            .map(|account| cx.observe(account, |_, _, cx| cx.notify()));
        Self {
            account,
            _account_subscription: subscription,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanBadgeKind {
    pub label: &'static str,
    /// Paid plans are drawn raised and open billing; Free is a quiet outline and
    /// opens the plans page.
    pub paid: bool,
}

/// The tag for a plan, or `None` when there is no plan to name.
pub fn plan_badge(plan: Option<&PlanSummary>) -> Option<PlanBadgeKind> {
    let plan = plan?;
    let level = plan.shown_level();
    let label = if plan.source == PlanSource::Lifetime {
        "LIFETIME"
    } else {
        match level {
            PlanLevel::Free => "FREE",
            // `shown_level` never gives `Unknown`.
            PlanLevel::Pro | PlanLevel::Unknown => "PRO",
            PlanLevel::ProPlus => "PRO+",
            PlanLevel::Team => "TEAM",
            PlanLevel::Business => "BUSINESS",
        }
    };
    Some(PlanBadgeKind {
        label,
        paid: level != PlanLevel::Free,
    })
}

pub(crate) struct BadgeColors {
    pub label: Color,
    pub fill: Hsla,
    pub border: Hsla,
}

/// A paid plan is the one drawn raised and bold; Free stays a quiet outline.
pub(crate) fn badge_colors(paid: bool, cx: &App) -> BadgeColors {
    let colors = cx.theme().colors();
    if paid {
        BadgeColors {
            label: Color::Default,
            fill: colors.element_selected,
            border: colors.border_focused,
        }
    } else {
        BadgeColors {
            label: Color::Muted,
            fill: colors.element_background,
            border: colors.border_variant,
        }
    }
}

impl Render for PlanBadge {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let plan = self
            .account
            .as_ref()
            .and_then(|account| account.read(cx).plan());
        let Some((badge, summary)) =
            plan.and_then(|plan| Some((plan_badge(Some(plan))?, plan_summary(plan))))
        else {
            return div().into_any_element();
        };

        let BadgeColors {
            label: label_color,
            fill,
            border: border_color,
        } = badge_colors(badge.paid, cx);
        let hint = if badge.paid {
            "Manage your plan on the web"
        } else {
            "See plans on the web"
        };

        div()
            .id("plan-badge")
            .cursor_pointer()
            .child(
                div()
                    .px(px(PADDING_X))
                    .py(px(PADDING_Y))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(border_color)
                    .bg(fill)
                    .child(
                        Label::new(badge.label)
                            .size(LabelSize::Custom(rems_from_px(LABEL_SIZE)))
                            .weight(FontWeight::BOLD)
                            .color(label_color),
                    ),
            )
            .tooltip(move |_window, cx| Tooltip::with_meta(summary.clone(), None, hint, cx))
            .on_click(move |_, window, cx| {
                if badge.paid {
                    window.dispatch_action(Box::new(ManagePlan), cx)
                } else {
                    window.dispatch_action(Box::new(UpgradePlan), cx)
                }
            })
            .into_any_element()
    }
}

impl StatusItemView for PlanBadge {
    /// Nothing to follow: the plan is the same whichever tab is in front.
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_with_tier(tier: &str) -> PlanSummary {
        let source = if tier == "free" {
            "free"
        } else {
            "subscription"
        };
        let body = format!(
            r#"{{
                "tier": "{tier}",
                "source": "{source}",
                "status": "active",
                "limits": {{
                    "syncDevices": {{ "used": 1, "max": null }},
                    "envSync": true,
                    "relayDailyBytes": 0,
                    "teamVault": false
                }}
            }}"#
        );
        PlanSummary::parse(&body, "https://zodekit.com").expect("a plan the server could send")
    }

    #[gpui::test]
    fn a_paid_badge_is_raised_with_a_strong_border_and_free_is_a_quiet_outline(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            let colors = cx.theme().colors().clone();

            let paid = badge_colors(true, cx);
            assert_eq!(paid.fill, colors.element_selected);
            assert_eq!(paid.border, colors.border_focused);
            assert_eq!(paid.label, Color::Default);

            let free = badge_colors(false, cx);
            assert_eq!(free.fill, colors.element_background);
            assert_eq!(free.border, colors.border_variant);
            assert_eq!(free.label, Color::Muted);
        });
    }

    fn badge_for(tier: &str, plan: &str, source: &str) -> Option<PlanBadgeKind> {
        let body = format!(
            r#"{{
                "tier": "{tier}",
                "plan": "{plan}",
                "source": "{source}",
                "status": "active",
                "limits": {{
                    "syncDevices": {{ "used": 1, "max": null }},
                    "envSync": true,
                    "relayDailyBytes": null,
                    "teamVault": false
                }}
            }}"#
        );
        let summary =
            PlanSummary::parse(&body, "https://zodekit.com").expect("a plan the server could send");
        plan_badge(Some(&summary))
    }

    #[test]
    fn the_tag_names_the_plan_and_not_only_its_tier() {
        for (tier, plan, source, label, paid) in [
            ("free", "free", "free", "FREE", false),
            ("pro", "pro", "subscription", "PRO", true),
            ("pro", "pro_plus", "subscription", "PRO+", true),
            ("team", "team", "team_seat", "TEAM", true),
            ("team", "business", "team_seat", "BUSINESS", true),
            ("pro", "galaxy", "subscription", "PRO", true),
            ("free", "galaxy", "free", "FREE", false),
        ] {
            assert_eq!(
                badge_for(tier, plan, source),
                Some(PlanBadgeKind { label, paid }),
                "{plan} on {tier}"
            );
        }
    }

    #[test]
    fn a_lifetime_purchase_is_tagged_as_one() {
        for plan in ["pro", "pro_plus"] {
            assert_eq!(
                badge_for("pro", plan, "lifetime"),
                Some(PlanBadgeKind {
                    label: "LIFETIME",
                    paid: true
                }),
                "{plan}"
            );
        }
    }

    #[test]
    fn every_known_plan_gets_a_tag_and_only_paid_ones_are_branded() {
        assert_eq!(plan_badge(None), None, "a plan not read yet is not guessed");
        assert_eq!(
            plan_badge(Some(&plan_with_tier("free"))),
            Some(PlanBadgeKind {
                label: "FREE",
                paid: false
            })
        );
        assert_eq!(
            plan_badge(Some(&plan_with_tier("pro"))),
            Some(PlanBadgeKind {
                label: "PRO",
                paid: true
            })
        );
        assert_eq!(
            plan_badge(Some(&plan_with_tier("team"))),
            Some(PlanBadgeKind {
                label: "TEAM",
                paid: true
            })
        );
    }
}
