//! The row under the page header: the sections, the state filters of the
//! section shown, and the button that makes a new issue or pull request.

use github::{IssueStateFilter, PullRequestStateFilter};
use gpui::{FontWeight, Window, px};
use i18n::{mark, t, translate};
use ui::{ToggleButtonGroup, ToggleButtonGroupStyle, ToggleButtonSimple, prelude::*};

use crate::github_view::{GithubSection, GithubView};
use crate::issues::IssueList;
use crate::pull_requests::{PullRequestList, PullRequestMine, open_form_for_checkout};

const ISSUE_STATES: [(IssueStateFilter, &str); 3] = [
    (IssueStateFilter::Open, mark("Open")),
    (IssueStateFilter::Closed, mark("Closed")),
    (IssueStateFilter::All, mark("All")),
];

const PULL_REQUEST_STATES: [(PullRequestStateFilter, &str); 4] = [
    (PullRequestStateFilter::Open, mark("Open")),
    (PullRequestStateFilter::Closed, mark("Closed")),
    (PullRequestStateFilter::Merged, mark("Merged")),
    (PullRequestStateFilter::All, mark("All")),
];

/// Where GitHub starts a new pull request for the repository.
pub(crate) fn compare_page(repository: &impl std::fmt::Display) -> String {
    format!("https://github.com/{repository}/compare")
}

/// A plain text chip of the filter group: raised and outlined while it is
/// the one chosen.
fn filter_chip(
    id: impl Into<ElementId>,
    label: &'static str,
    active: bool,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    h_flex()
        .id(id)
        .flex_none()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(7.))
        .border_1()
        .cursor_pointer()
        .border_color(if active {
            colors.border_selected
        } else {
            gpui::transparent_black()
        })
        .when(active, |chip| chip.bg(colors.element_background))
        .hover(|chip| chip.text_color(colors.text))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            Label::new(label)
                .size(LabelSize::Small)
                .weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .color(if active { Color::Default } else { Color::Muted }),
        )
        .into_any_element()
}

impl GithubView {
    fn issue_filter_chips(
        &self,
        list: &gpui::Entity<IssueList>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let current = list.read(cx).filters().state;
        let view = cx.entity().downgrade();
        ISSUE_STATES
            .into_iter()
            .enumerate()
            .map(|(index, (state, label))| {
                let list = list.downgrade();
                let view = view.clone();
                filter_chip(
                    ("github-issues-state", index),
                    translate(label),
                    current == state,
                    move |_, cx| {
                        list.update(cx, |list, cx| list.set_state(state, cx)).ok();
                        view.update(cx, |_, cx| cx.notify()).ok();
                    },
                    cx,
                )
            })
            .collect()
    }

    fn pull_request_filter_chips(
        &self,
        list: &gpui::Entity<PullRequestList>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let view = cx.entity().downgrade();
        let (state, mine) = {
            let list = list.read(cx);
            (list.state(), list.mine())
        };
        let states = PULL_REQUEST_STATES
            .into_iter()
            .enumerate()
            .map(|(index, (choice, label))| {
                let list = list.downgrade();
                let view = view.clone();
                filter_chip(
                    ("github-pr-state", index),
                    translate(label),
                    state == choice,
                    move |_, cx| {
                        list.update(cx, |list, cx| list.set_state(choice, cx)).ok();
                        view.update(cx, |_, cx| cx.notify()).ok();
                    },
                    cx,
                )
            });
        let whose = PullRequestMine::ALL
            .into_iter()
            .enumerate()
            .map(|(index, choice)| {
                let list = list.downgrade();
                let view = view.clone();
                let selected = mine == Some(choice);
                filter_chip(
                    ("github-pr-mine", index),
                    choice.label(),
                    selected,
                    move |_, cx| {
                        list.update(cx, |list, cx| {
                            list.set_mine((!selected).then_some(choice), cx)
                        })
                        .ok();
                        view.update(cx, |_, cx| cx.notify()).ok();
                    },
                    cx,
                )
            });
        states.chain(whose).collect()
    }

    /// The right end of the row: the one button the section offers.
    fn render_new_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let new_button = |id: &'static str, label: &'static str| {
            Button::new(id, label)
                .label_size(LabelSize::Small)
                .start_icon(Icon::new(IconName::Plus).size(IconSize::XSmall))
                .style(ButtonStyle::Brand)
                .height(px(30.).into())
        };
        match self.section {
            GithubSection::Issues => {
                let list = self.issue_list.as_ref()?.downgrade();
                Some(
                    new_button("github-issues-new", t("New issue"))
                        .on_click(move |_, window, cx| {
                            list.update(cx, |list, cx| list.new_issue(window, cx)).ok();
                        })
                        .into_any_element(),
                )
            }
            GithubSection::PullRequests => {
                let repository = self.active_repository.clone()?;
                Some(
                    new_button("github-pull-requests-new", t("New pull request"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let project = this.project.clone();
                            if !open_form_for_checkout(&project, &repository, window, cx) {
                                cx.open_url(&compare_page(&repository))
                            }
                        }))
                        .into_any_element(),
                )
            }
            GithubSection::Projects => None,
        }
    }

    /// Sections, the section's state filters, and its new button, on one row.
    pub(crate) fn render_tab_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = GithubSection::ALL
            .iter()
            .position(|section| *section == self.section)
            .unwrap_or(0);
        let buttons = GithubSection::ALL.map(|section| {
            ToggleButtonSimple::new(
                section.label(),
                cx.listener(move |this, _, _window, cx| this.select_section(section, cx)),
            )
        });
        let chips = match self.section {
            GithubSection::Issues => self
                .issue_list
                .as_ref()
                .map(|list| self.issue_filter_chips(list, cx)),
            GithubSection::PullRequests => self
                .pull_request_list
                .as_ref()
                .map(|list| self.pull_request_filter_chips(list, cx)),
            GithubSection::Projects => None,
        };
        h_flex()
            .debug_selector(|| "github-tab-row".into())
            .flex_none()
            .flex_wrap()
            .gap_x_3()
            .gap_y_2()
            .child(
                ToggleButtonGroup::single_row("github-sections", buttons)
                    .style(ToggleButtonGroupStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .selected_index(selected)
                    .auto_width(),
            )
            .child(
                h_flex()
                    .gap(px(2.))
                    .flex_wrap()
                    .children(chips.into_iter().flatten()),
            )
            .child(div().flex_1())
            .children(self.render_new_button(cx).map(|button| {
                div()
                    .debug_selector(|| "github-new-button".into())
                    .flex_none()
                    .child(button)
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use github::RepositoryId;

    use super::*;

    #[test]
    fn a_new_pull_request_starts_on_the_compare_page_of_the_repository() {
        let repository = RepositoryId::new("octo", "repo").expect("valid");
        assert_eq!(
            compare_page(&repository),
            "https://github.com/octo/repo/compare"
        );
    }
}
