//! The plan Claude Code's own sign-in names.

use gpui::SharedString;

/// The plan of a sign-in with this `subscriptionType` and `rateLimitTier`.
/// Ported from Orca's `readClaudePlanType` (MIT).
pub(crate) fn plan(
    subscription_type: Option<&str>,
    rate_limit_tier: Option<&str>,
) -> Option<SharedString> {
    let plan = subscription_type?.trim();
    if plan.is_empty() {
        return None;
    }
    // The tier only refines Max; it never names a plan by itself. Other plans
    // keep the spelling Claude Code wrote.
    match rate_limit_tier.and_then(max_multiplier) {
        Some(multiplier) if plan.eq_ignore_ascii_case("max") => {
            Some(format!("max_{multiplier}").into())
        }
        _ => Some(plan.to_string().into()),
    }
}

/// `20x` of a tier such as `default_claude_max_20x`.
fn max_multiplier(tier: &str) -> Option<String> {
    let tier = tier.trim().to_ascii_lowercase();
    let counted = tier.strip_suffix('x')?;
    let before = counted.trim_end_matches(|character: char| character.is_ascii_digit());
    let digits = counted.get(before.len()..)?;
    let lead = before.strip_suffix("max_")?;
    (!digits.is_empty() && (lead.is_empty() || lead.ends_with('_'))).then(|| format!("{digits}x"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tier_only_refines_max_and_never_names_a_plan_alone() {
        for (subscription, tier, expected) in [
            (Some("max"), Some("default_claude_max_20x"), Some("max_20x")),
            (Some("max"), Some("default_claude_max_5x"), Some("max_5x")),
            (
                Some("Max"),
                Some(" DEFAULT_CLAUDE_MAX_20X "),
                Some("max_20x"),
            ),
            (Some("max"), Some("max_5x"), Some("max_5x")),
            (Some("max"), None, Some("max")),
            (Some("max"), Some("default_claude_max"), Some("max")),
            (Some("max"), Some("claude_maxx_5x"), Some("max")),
            (Some("max"), Some("climax_5x"), Some("max")),
            (Some("max"), Some("max_x"), Some("max")),
            (Some("max"), Some("max_5x_extra"), Some("max")),
            (Some("team"), Some("default_claude_max_5x"), Some("team")),
            (Some(" pro "), None, Some("pro")),
            (Some("Claude Enterprise"), None, Some("Claude Enterprise")),
            (Some(""), Some("default_claude_max_20x"), None),
            (Some("   "), None, None),
            (None, Some("default_claude_max_20x"), None),
        ] {
            assert_eq!(
                plan(subscription, tier).as_ref().map(AsRef::as_ref),
                expected,
                "{subscription:?} {tier:?}"
            );
        }
    }
}
