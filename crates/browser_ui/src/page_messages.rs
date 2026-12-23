//! What the scripts Zode puts in a page post back to it, whichever engine the
//! page runs on.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    browser_passwords,
    design_mode::picked_element::is_design_message,
    devtools::devtools_protocol,
    page_view::{PageEvent, PageEvents, PageOptions},
};

const CAPTURE_SCRIPT: &str = include_str!("devtools/capture.js");

/// Reads one page's messages. Any script of a page can post, so only messages
/// signed with a token its own script was given mean anything.
pub(crate) struct PageMessages {
    events: PageEvents,
    devtools_token: Option<String>,
    /// Its own, so that no script but the one that reads passwords has it.
    sign_in_token: Option<String>,
    reported_bad_batch: AtomicBool,
}

impl PageMessages {
    pub(crate) fn new(options: &PageOptions) -> Self {
        let token = |wanted: bool| wanted.then(devtools_protocol::new_page_token);
        Self {
            events: options.events.clone(),
            devtools_token: token(options.devtools_capture),
            sign_in_token: token(options.sign_in_capture),
            reported_bad_batch: AtomicBool::new(false),
        }
    }

    /// The scripts to run in every document of the page before its own.
    pub(crate) fn scripts(&self) -> Vec<String> {
        let devtools = self
            .devtools_token
            .as_ref()
            .map(|token| devtools_protocol::capture_script(CAPTURE_SCRIPT, token));
        let sign_in = self
            .sign_in_token
            .as_ref()
            .map(|token| browser_passwords::capture_script(token));
        devtools.into_iter().chain(sign_in).collect()
    }

    /// `page_url` is where the message came from as the browser itself says.
    pub(crate) fn receive(&self, message: &str, page_url: &str) {
        if devtools_protocol::is_devtools_message(message) {
            // Read only while capturing, and only with this page's token: with
            // capture off nothing of ours posts these, and no other frame may
            // make us parse.
            let Some(batch) = self
                .devtools_token
                .as_ref()
                .and_then(|token| devtools_protocol::batch_text(message, token))
            else {
                return;
            };
            if let Err(error) = self.events.receive_devtools_batch(batch)
                // Once per page: a page can post these forever.
                && !self.reported_bad_batch.swap(true, Ordering::Relaxed)
            {
                log::warn!("ignoring the page's devtools messages: {error:#}");
            }
        } else if is_design_message(message) {
            self.events.send(PageEvent::Design(message.to_string()));
        } else if let Some(token) = &self.sign_in_token
            && let Some(sign_in) = browser_passwords::read_sign_in(message, token, page_url)
        {
            self.events.send(PageEvent::SignedIn(sign_in));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_data::profiles::ProfileId;

    fn options(
        on: bool,
    ) -> (
        PageOptions,
        futures::channel::mpsc::UnboundedReceiver<PageEvent>,
    ) {
        let (events, receiver) = PageEvents::channel();
        let options = PageOptions {
            url: "https://a.test".into(),
            bounds: gpui::Bounds::default(),
            user_agent: None,
            profile: ProfileId::default(),
            extensions: None,
            events,
            devtools_capture: on,
            sign_in_capture: on,
        };
        (options, receiver)
    }

    #[test]
    fn a_sign_in_needs_the_token_only_its_own_script_was_given() {
        let (options, mut received) = options(true);
        let messages = PageMessages::new(&options);
        let scripts = messages.scripts();
        assert_eq!(scripts.len(), 2);
        let token = messages.sign_in_token.clone().unwrap();
        assert!(!scripts[0].contains(&token) && scripts[1].contains(&token));

        let told =
            |token: &str| format!(r#"zode:sign-in:{token}:{{"username":"me","password":"pw"}}"#);
        messages.receive(&told("guess"), "https://a.test/login");
        messages.receive(
            &told(messages.devtools_token.as_deref().unwrap()),
            "https://a.test/login",
        );
        assert!(received.try_recv().is_err());
        messages.receive(&told(&token), "https://a.test/login");
        assert!(matches!(
            received.try_recv(),
            Ok(PageEvent::SignedIn(sign_in)) if sign_in.origin == "https://a.test"
        ));
    }

    #[test]
    fn with_everything_off_nothing_is_put_in_the_page_or_read_from_it() {
        let (options, mut received) = options(false);
        let messages = PageMessages::new(&options);
        assert!(messages.scripts().is_empty());
        messages.receive(
            r#"zode:sign-in::{"username":"me","password":"pw"}"#,
            "https://a.test",
        );
        assert!(received.try_recv().is_err());
    }
}
