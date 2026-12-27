use std::time::SystemTime;

use agent_toolkit::token_stats::{self, Cache, Report, Spent};
use chrono::{Local, Utc};
use gpui::{AppContext as _, Context, Entity, Render, SharedString, Window};
use i18n::{t, tr};
use ui::{ProgressBar, prelude::*};
use util::ResultExt as _;

use super::{
    parts::{Fallible, card, empty, muted, page, section},
    quota_history::QuotaHistory,
};

const RANGES: [i64; 3] = [7, 30, 90];

/// What Claude and Codex sessions on this machine used, read from their
/// transcripts.
pub(super) struct UsagePage {
    days: i64,
    cache: Option<Cache>,
    report: Option<Report>,
    problem: Option<SharedString>,
    history: Entity<QuotaHistory>,
}

impl Fallible for UsagePage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl UsagePage {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        Self::work(
            cx,
            || {
                let file = token_stats::cache_file();
                // Only a shortcut: an unreadable one is made again.
                let mut cache: Cache = agent_toolkit::store::load(&file).unwrap_or_default();
                cache.refresh(&token_stats::default_roots(), SystemTime::now());
                agent_toolkit::store::save(&file, &cache).log_err();
                Ok(cache)
            },
            |this, cache, cx| {
                this.cache = Some(cache);
                this.sum(cx);
            },
        );
        Self {
            days: 30,
            cache: None,
            report: None,
            problem: None,
            history: cx.new(QuotaHistory::new),
        }
    }

    fn sum(&mut self, cx: &mut Context<Self>) {
        let since = Utc::now() - chrono::Duration::days(self.days);
        self.report = self
            .cache
            .as_ref()
            .map(|cache| cache.report(since, |at| at.with_timezone(&Local).date_naive()));
        cx.notify();
    }
}

/// `1234567` as `1.2M`.
fn short(count: u64) -> String {
    for (size, unit) in [(1e9, "B"), (1e6, "M"), (1e3, "K")] {
        let scaled = count as f64 / size;
        // 999,950 would otherwise read as 1000.0K.
        if scaled >= 0.99995 {
            return format!("{scaled:.1}{unit}");
        }
    }
    count.to_string()
}

fn cost(spent: &Spent) -> String {
    if spent.cost == 0. && spent.unpriced > 0 {
        return t("price unknown").into();
    }
    let more = if spent.unpriced > 0 { "+" } else { "" };
    format!("${:.2}{more}", spent.cost)
}

fn detail(spent: &Spent) -> SharedString {
    tr!("{input} in · {output} out · {cache_read} cache read · {cache_write} cache write · {requests} requests", input = short(spent.tokens.input), output = short(spent.tokens.output), cache_read = short(spent.tokens.cache_read), cache_write = short(spent.tokens.cache_write + spent.tokens.cache_write_1h), requests = spent.requests)
    .into()
}

/// The dearest first, and by tokens where there is no price.
fn by_cost(mut list: Vec<(String, Spent)>) -> Vec<(String, Spent)> {
    list.sort_by(|(_, a), (_, b)| {
        b.cost
            .total_cmp(&a.cost)
            .then_with(|| b.tokens.total().cmp(&a.tokens.total()))
    });
    list
}

impl Render for UsagePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = page(
            t("Tokens & Cost"),
            t("From the Claude and Codex transcripts on this machine. The cost is what the tokens \
             would come to at API prices; a subscription is not billed this way."),
            self.problem.as_ref(),
        )
        .action(h_flex().gap_1().children(RANGES.map(|days| {
            Button::new(
                SharedString::from(format!("days-{days}")),
                tr!("{days} days", days),
            )
            .toggle_state(self.days == days)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.days = days;
                this.sum(cx);
            }))
        })));
        body.children(self.tokens(cx)).child(self.history.clone())
    }
}

impl UsagePage {
    /// What the transcripts say, or why they say nothing yet.
    fn tokens(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut parts = Vec::new();
        let Some(report) = &self.report else {
            if self.problem.is_none() {
                parts.push(muted(t("Reading transcripts…")).into_any_element());
            }
            return parts;
        };
        if report.total.requests == 0 {
            parts.push(
                empty(
                    IconName::HistoryRerun,
                    t("Nothing used in this time"),
                    t("Choose a longer time, or come back after working with Claude Code or Codex"),
                    cx,
                )
                .into_any_element(),
            );
            return parts;
        }
        let total = &report.total;
        parts.push(
            h_flex()
                .gap_3()
                .children([
                    tile(t("Cost"), cost(total), cx),
                    tile(t("Input"), short(total.tokens.input), cx),
                    tile(t("Output"), short(total.tokens.output), cx),
                    tile(t("Cache read"), short(total.tokens.cache_read), cx),
                    tile(t("Requests"), short(total.requests), cx),
                ])
                .into_any_element(),
        );
        if total.unpriced > 0 {
            parts.push(
                muted(tr!("{count} tokens are from models whose price Zode does not know, and are left out \
                     of the cost.", count = short(total.unpriced)))
                .into_any_element(),
            );
        }
        let models = by_cost(
            report
                .by_model
                .iter()
                .map(|((_, model), spent)| (model.clone(), spent.clone()))
                .collect(),
        );
        let projects = by_cost(
            report
                .by_project
                .iter()
                .map(|(project, spent)| (project.clone(), spent.clone()))
                .collect(),
        );
        let days = report
            .by_day
            .iter()
            .rev()
            .map(|(day, spent)| (day.format("%a %d %b %Y").to_string(), spent.clone()))
            .collect();
        for (title, list) in [
            (t("By model"), models),
            (t("By project"), projects.into_iter().take(20).collect()),
            (t("By day"), days),
        ] {
            let rows = card(lines(title, list, cx), cx);
            parts.push(section(title).child(rows).into_any_element());
        }
        parts
    }
}

/// One figure of the summary.
fn tile(name: &'static str, figure: String, cx: &App) -> impl IntoElement + use<> {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .px_4()
        .py_3()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().colors().border_variant)
        .bg(cx.theme().colors().editor_background)
        .child(muted(name))
        .child(Headline::new(figure).size(HeadlineSize::Small))
}

/// A bar for each, as long as its share of the largest one.
fn lines(
    list_name: &'static str,
    list: Vec<(String, Spent)>,
    cx: &App,
) -> Vec<impl IntoElement + use<>> {
    let priced = list.iter().any(|(_, spent)| spent.cost > 0.);
    let weight = |spent: &Spent| {
        if priced {
            spent.cost as f32
        } else {
            spent.tokens.total() as f32
        }
    };
    let largest = list
        .iter()
        .map(|(_, spent)| weight(spent))
        .fold(f32::MIN_POSITIVE, f32::max);
    list.iter()
        .enumerate()
        .map(|(index, (name, spent))| {
            v_flex()
                .w_full()
                .px_4()
                .py_2p5()
                .gap_1()
                .child(
                    h_flex()
                        .gap_3()
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(name.clone()).truncate()),
                        )
                        .child(Label::new(cost(spent))),
                )
                .child(ProgressBar::new(
                    SharedString::from(format!("{list_name}-{index}")),
                    weight(spent),
                    largest,
                    cx,
                ))
                .child(muted(detail(spent)).truncate())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_short_and_never_read_as_a_thousand_of_a_unit() {
        for (count, text) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1.0K"),
            (999_960, "1.0M"),
            (1_234_567, "1.2M"),
            (2_500_000_000, "2.5B"),
        ] {
            assert_eq!(short(count), text);
        }
    }

    #[test]
    fn a_cost_says_when_it_is_not_the_whole() {
        let mut spent = Spent {
            cost: 1.5,
            ..Spent::default()
        };
        assert_eq!(cost(&spent), "$1.50");
        spent.unpriced = 10;
        assert_eq!(cost(&spent), "$1.50+");
        spent.cost = 0.;
        assert_eq!(cost(&spent), "price unknown");
    }
}
