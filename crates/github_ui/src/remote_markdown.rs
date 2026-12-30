//! Markdown that others wrote somewhere else (a code host, an issue tracker),
//! drawn the way the GitHub tab draws it: no HTML, no image fetched or decoded,
//! only http(s) links, and a question before a link whose text names another
//! host.

use std::collections::HashMap;

use gpui::{App, AppContext as _, Context, Entity, IntoElement, PromptLevel, Render, Window};
use i18n::{t, tr};
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use url::Url;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::github_markdown::{
    LinkTarget, classify_link, github_markdown_options, link_texts, shown_host_mismatch,
};
use crate::untrusted_text::reveal_hidden_characters;

pub struct RemoteMarkdown {
    markdown: Entity<Markdown>,
    link_texts: HashMap<String, Vec<String>>,
}

struct RefusedLink;

impl RemoteMarkdown {
    pub fn new(source: &str, cx: &mut Context<Self>) -> Self {
        let link_texts = link_texts(source);
        let source = source.to_string();
        let markdown = cx.new(|cx| {
            Markdown::new_with_options(source.into(), None, None, github_markdown_options(), cx)
        });
        Self {
            markdown,
            link_texts,
        }
    }

    pub fn open_link(&self, destination: &str, window: &mut Window, cx: &mut Context<Self>) {
        open_remote_link(&self.link_texts, destination, window, cx);
    }
}

/// Opens `destination` in the browser, unless it is not a web address or its
/// text in `texts` shows another one.
pub fn open_remote_link(
    texts: &HashMap<String, Vec<String>>,
    destination: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let url = match classify_link(destination) {
        LinkTarget::Refused => None,
        LinkTarget::Web(url) => Some(url),
        LinkTarget::Issue(_) | LinkTarget::PullRequest(_) => Url::parse(destination.trim()).ok(),
    };
    let Some(url) = url else {
        log::warn!("not opening a link in remote text that is not http(s)");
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
        return;
    };
    let other_host = texts
        .get(destination)
        .into_iter()
        .flatten()
        .find_map(|shown| shown_host_mismatch(shown, &url).map(|host| (shown.clone(), host)));
    let (message, detail) = match other_host {
        Some((shown, host)) => (
            tr!("This link leads to {host}", host),
            tr!(
                "Its text reads “{shown}”, but it opens {url}. Open it anyway?",
                shown = reveal_hidden_characters(&shown),
                url
            ),
        ),
        None if url.scheme() == "http" => (
            t("This link is not encrypted").to_string(),
            tr!("It opens {url} over plain http. Open it anyway?", url),
        ),
        None => {
            cx.open_url(url.as_str());
            return;
        }
    };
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

impl Render for RemoteMarkdown {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let style = MarkdownStyle::themed(MarkdownFont::Editor, window, cx);
        MarkdownElement::new(self.markdown.clone(), style).on_url_click(
            move |destination, window, cx| {
                this.update(cx, |this, cx| this.open_link(&destination, window, cx))
                    .ok();
            },
        )
    }
}
