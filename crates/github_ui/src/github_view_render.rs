use std::time::{SystemTime, UNIX_EPOCH};

use github::{GithubError, RateLimit, RateLimits, TokenSource, revoke_page, token_source_label};
use gpui::{Context, IntoElement, Render, Window, px};
use i18n::{t, tr};
use ui::{
    Callout, CommonAnimationExt, CopyButton, brand_sunken, design_metrics::github as metrics,
    prelude::*, rems_from_px,
};

use crate::device_flow::is_github_page;
use crate::github_view::{AuthState, DeviceFlowStep, GithubSection, GithubView};

const OAUTH_RESTRICTIONS_HELP: &str = "https://docs.github.com/en/organizations/managing-oauth-access-to-your-organizations-data/about-oauth-app-access-restrictions";

/// What to do about a token GitHub refused, by where it came from.
pub fn revoked_advice(source: TokenSource) -> String {
    match source {
        TokenSource::Keychain => t("GitHub no longer accepts the token Zode signed in with. It may have been revoked, or replaced by a newer sign-in on another machine.").to_string(),
        TokenSource::GhCli => t("GitHub no longer accepts the GitHub CLI's token. Run `gh auth login`, then check again.").to_string(),
        // `gh auth login` cannot help: `gh` hands back the variable first.
        TokenSource::GhEnvironment(variable) => tr!("GitHub no longer accepts the token in the {variable} variable. Update the GH_TOKEN/GITHUB_TOKEN variable (or unset it to use the account `gh` is signed in with), restart Zode, then check again.", variable = variable.name()),
    }
}

/// `REST 4980/5000 · GraphQL 4990/5000 · resets in 12 min` for whichever
/// buckets GitHub has reported; the reset shown is the soonest.
pub fn rate_limit_summary(rate_limits: &RateLimits, now_unix: u64) -> Option<String> {
    let buckets = [
        ("REST", &rate_limits.rest),
        ("GraphQL", &rate_limits.graphql),
    ]
    .into_iter()
    .filter_map(|(name, bucket)| bucket.as_ref().map(|bucket| (name, bucket)))
    .collect::<Vec<(&str, &RateLimit)>>();
    let soonest = buckets.iter().map(|(_, bucket)| bucket.reset_at).min()?;
    let counts = buckets
        .iter()
        .map(|(name, bucket)| format!("{name} {}/{}", bucket.remaining, bucket.limit))
        .collect::<Vec<_>>()
        .join(" · ");
    let minutes = soonest.saturating_sub(now_unix).div_ceil(60);
    Some(tr!("{counts} · resets in {minutes} min", counts, minutes))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

impl GithubView {
    fn render_contents(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let signed_in = matches!(self.auth, AuthState::SignedIn(_));
        v_flex()
            .key_context("GithubView")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(
                v_flex()
                    .flex_none()
                    .gap_2()
                    .px(px(metrics::PAGE_PADDING_X))
                    .pt(px(metrics::HEADER_PADDING_TOP))
                    .pb(px(metrics::HEADER_PADDING_BOTTOM))
                    .bg(cx.theme().colors().panel_background)
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(self.render_header(cx))
                    .when(!self.access.allows_local_writes(), |column| {
                        column.child(
                            Callout::new()
                                .severity(Severity::Info)
                                .title(t("Shared project"))
                                .description(
                                    t("This project belongs to a collaborator, so nothing here changes its files."),
                                ),
                        )
                    })
                    .when_some(self.notice.clone(), |column, notice| {
                        column.child(
                            Label::new(notice)
                                .size(LabelSize::Small)
                                .color(Color::Warning),
                        )
                    })
                    .when(!signed_in, |column| column.child(self.render_account(cx)))
                    .when(signed_in, |column| {
                        column
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(self.render_repository_picker(cx))
                                    .when_some(self.account_hint(), |row, hint| {
                                        row.child(
                                            Label::new(hint)
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        )
                                    }),
                            )
                            .when_some(self.repository_error.clone(), |column, error| {
                                column.child(self.render_error(&error, cx))
                            })
                    }),
            )
            .when(signed_in, |column| {
                column.child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .gap_2()
                        .px(px(metrics::PAGE_PADDING_X))
                        .pt(px(metrics::TABS_PADDING_Y))
                        .pb(px(metrics::WELL_MARGIN_BOTTOM))
                        .child(self.render_tab_row(cx))
                        .child(self.render_section_body()),
                )
            })
    }
}

/// The list's well: one step below the page, under a hairline, so rows read as a table set into it.
pub(crate) fn well(cx: &App) -> Div {
    div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .rounded(px(metrics::WELL_RADIUS))
        .border_1()
        .border_color(cx.theme().colors().border)
        .bg(brand_sunken(cx))
}

/// What an empty list says, centred in its well.
pub(crate) fn empty_state(
    icon: IconName,
    headline: String,
    hint: &'static str,
    action: Option<AnyElement>,
) -> AnyElement {
    v_flex()
        .debug_selector(|| "github-empty-state".into())
        .size_full()
        .justify_center()
        .py_8()
        .px_4()
        .gap_2()
        .items_center()
        .child(Icon::new(icon).size(IconSize::Medium).color(Color::Muted))
        .child(Label::new(headline))
        .child(Label::new(hint).size(LabelSize::Small).color(Color::Muted))
        .children(action)
        .into_any_element()
}

impl GithubView {
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let summary = rate_limit_summary(&self.rate_limits, now_unix());
        let session = match &self.auth {
            AuthState::SignedIn(session) => Some(session.clone()),
            _ => None,
        };
        let disconnect = session
            .as_ref()
            .is_some_and(|session| session.token_source == TokenSource::Keychain);
        h_flex()
            .debug_selector(|| "github-header".into())
            .flex_wrap()
            .gap_x_2()
            .gap_y_1()
            .child(Icon::new(IconName::Github))
            .child(
                Label::new("GitHub")
                    .size(LabelSize::Custom(rems_from_px(metrics::TITLE_SIZE)))
                    .weight(gpui::FontWeight::SEMIBOLD),
            )
            .when_some(session, |row, session| {
                row.child(Label::new("·").color(Color::Muted))
                    .child(
                        div().min_w_0().child(
                            Label::new(format!("@{}", session.login))
                                .weight(gpui::FontWeight::MEDIUM)
                                .single_line()
                                .truncate(),
                        ),
                    )
                    .child(
                        Label::new(tr!(
                            "via {token_source}",
                            token_source = token_source_label(session.token_source)
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
            })
            .child(div().flex_1())
            .when_some(summary, |row, summary| {
                row.child(
                    Label::new(summary)
                        .size(LabelSize::Custom(rems_from_px(11.5)))
                        .buffer_font(cx)
                        .color(Color::Muted),
                )
            })
            .when(disconnect, |row| {
                row.child(
                    Button::new("github-disconnect", t("Disconnect"))
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, _window, cx| this.disconnect(cx))),
                )
            })
            // Offered while a check is still waiting, too: a check that never
            // ends would otherwise leave nothing on screen to try again with.
            // Not while signing in, which has its own Cancel.
            .when(!matches!(self.auth, AuthState::SigningIn(_)), |row| {
                row.child(
                    div().debug_selector(|| "github-reload".into()).child(
                        IconButton::new("github-reload", IconName::RotateCw)
                            .loading(matches!(self.auth, AuthState::Checking))
                            .tooltip(ui::Tooltip::text(t("Reload")))
                            .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
                    ),
                )
            })
    }

    /// Said beside the repository when the account is the GitHub CLI's.
    fn account_hint(&self) -> Option<&'static str> {
        match &self.auth {
            AuthState::SignedIn(session) if session.token_source != TokenSource::Keychain => {
                Some(t(
                    "Zode uses the account the GitHub CLI has active. With several accounts, change it with `gh auth switch`, then reload.",
                ))
            }
            _ => None,
        }
    }

    fn render_account(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.auth {
            // "Check again" lands here, so the spinner is what answers the click.
            AuthState::Checking => h_flex()
                .debug_selector(|| "github-checking".into())
                .gap_1p5()
                .child(
                    Icon::new(IconName::LoadCircle)
                        .size(IconSize::Small)
                        .color(Color::Muted)
                        .with_rotate_animation(1),
                )
                .child(Label::new(t("Checking GitHub…")).color(Color::Muted))
                .into_any_element(),
            AuthState::SignedIn(_) => div().into_any_element(),
            AuthState::SignedOut { notice } => self.render_signed_out(notice.clone(), cx),
            AuthState::SigningIn(step) => self.render_device_flow(step, cx),
            AuthState::Revoked { source } => self.render_revoked(*source, cx),
            AuthState::Failed(error) => v_flex()
                .gap_1()
                .child(self.render_error(error, cx))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("github-check-again", t("Check again"))
                                .on_click(cx.listener(|this, _, _window, cx| this.connect(cx))),
                        )
                        // Checking again reads the same entry; only deleting it
                        // gets past it.
                        .when(self.offers_disconnect(), |row| {
                            row.child(
                                Button::new("github-forget-keychain-token", t("Disconnect"))
                                    .on_click(
                                        cx.listener(|this, _, _window, cx| this.disconnect(cx)),
                                    ),
                            )
                        }),
                )
                .into_any_element(),
        }
    }

    fn render_signed_out(
        &self,
        notice: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = self.sign_in_options(cx);
        v_flex()
            .gap_2()
            .when_some(notice, |column, notice| {
                column.child(Label::new(notice).color(Color::Warning))
            })
            .when(options.device_flow, |column| {
                column.child(
                    Button::new("github-sign-in", t("Sign in with GitHub"))
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|this, _, _window, cx| this.sign_in_with_github(cx))),
                )
            })
            .child(Label::new(t(
                "Or use the GitHub CLI: run `gh auth login` in a terminal, then check again.",
            )))
            .child(
                Button::new("github-check-again", t("Check again"))
                    .on_click(cx.listener(|this, _, _window, cx| this.connect(cx))),
            )
            .into_any_element()
    }

    fn render_device_flow(&self, step: &DeviceFlowStep, cx: &mut Context<Self>) -> AnyElement {
        let cancel = Button::new("github-cancel-sign-in", t("Cancel"))
            .on_click(cx.listener(|this, _, _window, cx| this.cancel_sign_in(cx)));
        match step {
            DeviceFlowStep::RequestingCode => h_flex()
                .gap_2()
                .child(Label::new(t("Asking GitHub for a code…")).color(Color::Muted))
                .child(cancel)
                .into_any_element(),
            DeviceFlowStep::WaitingForUser {
                user_code,
                verification_uri,
            } => {
                let uri = verification_uri.clone();
                v_flex()
                    .gap_2()
                    .child(Label::new(tr!(
                        "Enter this code at {verification_uri}, then come back:",
                        verification_uri
                    )))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Headline::new(user_code.clone()).size(HeadlineSize::Medium))
                            .child(CopyButton::new("github-copy-code", user_code.clone())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("github-open-verification", t("Open GitHub"))
                                    .style(ButtonStyle::Filled)
                                    .on_click(move |_, _window, cx| cx.open_url(&uri)),
                            )
                            .child(cancel),
                    )
                    .child(
                        Label::new(t("Waiting for you to approve on GitHub…"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_revoked(&self, source: TokenSource, cx: &mut Context<Self>) -> AnyElement {
        let can_sign_in = self.sign_in_options(cx).device_flow;
        let from_zode = source == TokenSource::Keychain;
        v_flex()
            .gap_2()
            .child(Label::new(revoked_advice(source)))
            .child(
                h_flex()
                    .gap_2()
                    .when(can_sign_in, |row| {
                        row.child(
                            Button::new("github-sign-in-again", t("Sign in again"))
                                .style(ButtonStyle::Filled)
                                .on_click(
                                    cx.listener(|this, _, _window, cx| {
                                        this.sign_in_with_github(cx)
                                    }),
                                ),
                        )
                    })
                    .when(from_zode, |row| {
                        row.child(
                            Button::new("github-use-cli", t("Use the GitHub CLI instead"))
                                .on_click(
                                    cx.listener(|this, _, _window, cx| this.use_github_cli(cx)),
                                ),
                        )
                    })
                    .when(!from_zode, |row| {
                        row.child(
                            Button::new("github-check-again", t("Check again"))
                                .on_click(cx.listener(|this, _, _window, cx| this.connect(cx))),
                        )
                    }),
            )
            .into_any_element()
    }

    pub(crate) fn render_error(&self, error: &GithubError, cx: &mut Context<Self>) -> AnyElement {
        let link = match error {
            GithubError::SsoRequired { authorize_url } if is_github_page(authorize_url) => {
                Some((t("Authorize on GitHub"), authorize_url.clone()))
            }
            GithubError::OrgRestricted { .. } => {
                let page = revoke_page(cx)
                    .filter(|_| self.signed_in_through_zode())
                    .unwrap_or_else(|| OAUTH_RESTRICTIONS_HELP.to_string());
                Some((t("Request access"), page))
            }
            _ => None,
        };
        let callout = Callout::new()
            .severity(Severity::Warning)
            .description(format!("{error:#}"));
        match link {
            Some((label, url)) => callout
                .actions_slot(
                    Button::new("github-error-link", label)
                        .on_click(move |_, _window, cx| cx.open_url(&url)),
                )
                .into_any_element(),
            None => callout.into_any_element(),
        }
    }

    fn signed_in_through_zode(&self) -> bool {
        matches!(&self.auth, AuthState::SignedIn(session) if session.token_source == TokenSource::Keychain)
    }

    fn render_section_body(&self) -> AnyElement {
        if self.section == GithubSection::Issues
            && let Some(list) = &self.issue_list
        {
            return div()
                .flex_1()
                .min_h_0()
                .child(list.clone())
                .into_any_element();
        }
        if self.section == GithubSection::PullRequests
            && let Some(list) = &self.pull_request_list
        {
            return div()
                .flex_1()
                .min_h_0()
                .child(list.clone())
                .into_any_element();
        }
        if self.section == GithubSection::Projects
            && let Some(section) = &self.projects_section
        {
            return div()
                .flex_1()
                .min_h_0()
                .child(section.clone())
                .into_any_element();
        }
        let text = match &self.active_repository {
            Some(repository) => tr!(
                "{section} of {repository} are not shown yet.",
                section = self.section.label(),
                repository
            ),
            None => t("Pick a repository above.").to_string(),
        };
        div()
            .flex_1()
            .child(Label::new(text).color(Color::Muted))
            .into_any_element()
    }
}

impl Render for GithubView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.render_contents(window, cx))
    }
}
