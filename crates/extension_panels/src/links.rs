use github_ui::{LinkTarget, classify_link, shown_host_mismatch};
use gpui::{App, PromptLevel, Window};
use i18n::{t, tr};
use url::Url;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::clean_text::clean_line;

struct RefusedLink;

pub(crate) type LinkTexts = std::collections::HashMap<String, Vec<String>>;

/// What has to happen before a link of an extension opens.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LinkCheck {
    /// Not a web address.
    Refused,
    Ask {
        url: Url,
        message: String,
        detail: String,
    },
    Open(Url),
}

/// `texts` holds what the links to each destination read.
pub(crate) fn check_link(texts: &LinkTexts, destination: &str) -> LinkCheck {
    let url = match classify_link(destination) {
        LinkTarget::Refused => None,
        LinkTarget::Web(url) => Some(url),
        LinkTarget::Issue(_) | LinkTarget::PullRequest(_) => Url::parse(destination.trim()).ok(),
    };
    let Some(url) = url else {
        return LinkCheck::Refused;
    };
    let other_host = texts
        .get(destination)
        .into_iter()
        .flatten()
        .find_map(|shown| shown_host_mismatch(shown, &url).map(|host| (shown, host)));
    if let Some((shown, host)) = other_host {
        return LinkCheck::Ask {
            message: tr!("This link leads to {host}", host),
            detail: tr!(
                "Its text reads “{shown}”, but it opens {url}. Open it anyway?",
                shown = clean_line(shown),
                url
            ),
            url,
        };
    }
    if url.scheme() == "http" {
        return LinkCheck::Ask {
            message: t("This link is not encrypted").to_string(),
            detail: tr!("It opens {url} over plain http. Open it anyway?", url),
            url,
        };
    }
    LinkCheck::Open(url)
}

pub(crate) fn open_link(texts: &LinkTexts, destination: &str, window: &mut Window, cx: &mut App) {
    match check_link(texts, destination) {
        LinkCheck::Open(url) => cx.open_url(url.as_str()),
        LinkCheck::Refused => {
            log::warn!("not opening an extension's link that is not http(s)");
            let Some(workspace) = Workspace::for_window(window, cx) else {
                return;
            };
            window.defer(cx, move |_, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<RefusedLink>(),
                            t("Zode only opens http and https links, so this one was not opened."),
                        )
                        .autohide(),
                        cx,
                    );
                });
            });
        }
        LinkCheck::Ask {
            url,
            message,
            detail,
        } => {
            let answer = window.prompt(
                PromptLevel::Warning,
                &message,
                Some(&detail),
                &[
                    gpui::PromptButton::new(t("Open")),
                    gpui::PromptButton::cancel(t("Cancel")),
                ],
                cx,
            );
            cx.spawn(async move |cx| {
                if answer.await == Ok(0) {
                    cx.update(|cx| cx.open_url(url.as_str()));
                }
            })
            .detach();
        }
    }
}
