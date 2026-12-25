//! The cards of the agents whose usage is read through the sign-in of their own
//! CLI. They only show: signing in is the CLI's, and Zode saves nothing for
//! them. The words are Orca's (MIT), fitted to what Zode reads.

use agent_usage::SourceStanding;
use gpui::{AnyElement, Context};
use project::{ANTIGRAVITY_AGENT_ID, COPILOT_AGENT_ID, CURSOR_AGENT_ID, GEMINI_AGENT_ID};
use ui::prelude::*;

use super::{
    super::parts::{card, form},
    UsageSources,
    cards::{header, link, refresh, standing, usage_row},
};

struct SignInCard {
    agent: &'static str,
    icon: IconName,
    title: &'static str,
    about: &'static str,
    /// A page about it: the button's label and where it leads.
    page: Option<(&'static str, &'static str)>,
    /// What is read, for one who is signed in.
    signed_in: &'static str,
    /// That nobody is, and what to do about it.
    signed_out: [&'static str; 2],
}

const CARDS: [SignInCard; 6] = [
    SignInCard {
        agent: GEMINI_AGENT_ID,
        icon: IconName::AiGemini,
        title: "Gemini",
        about: "Shows the quota of your Gemini CLI's Google sign-in.",
        page: None,
        signed_in: "Zode reads the Gemini CLI session stored on this computer.",
        signed_out: [
            "No Gemini CLI Google sign-in found on this computer",
            "Run gemini in a terminal and sign in with Google, then click Refresh usage here.",
        ],
    },
    SignInCard {
        agent: ANTIGRAVITY_AGENT_ID,
        icon: IconName::AiAntigravity,
        title: "Antigravity",
        about: "Shows the quota that agy reports for the account it is signed in to.",
        page: None,
        signed_in: "Zode asks agy, which keeps its own sign-in.",
        signed_out: [
            "Not signed in to Antigravity",
            "Run agy in a terminal and sign in, then click Refresh usage here.",
        ],
    },
    SignInCard {
        agent: "grok",
        icon: IconName::AiGrok,
        title: "Grok",
        about: "Shows weekly credit usage from your Grok CLI sign-in.",
        page: Some(("Grok CLI docs", "https://docs.x.ai/build/overview")),
        signed_in: "Zode reads the Grok CLI session stored on disk.",
        signed_out: [
            "Not signed in to Grok CLI",
            "In a terminal, run grok login, then click Refresh usage here.",
        ],
    },
    SignInCard {
        agent: CURSOR_AGENT_ID,
        icon: IconName::AiCursor,
        title: "Cursor",
        about: "Zode reads plan usage from your local Cursor login without changing it.",
        page: Some(("Cursor dashboard", "https://cursor.com/dashboard/spending")),
        signed_in: "Zode reads the cursor-agent session stored on this computer.",
        signed_out: [
            "No Cursor sign-in found on this computer",
            "Run cursor-agent login in a terminal, then click Refresh usage here.",
        ],
    },
    SignInCard {
        agent: COPILOT_AGENT_ID,
        icon: IconName::AiCopilot,
        title: "GitHub Copilot",
        about: "Read credits from your local Copilot CLI login. Zode never uses or stores your \
                GitHub token.",
        page: Some(("Copilot settings", "https://github.com/settings/copilot")),
        signed_in: "Zode asks through the GitHub CLI, or reads the Copilot CLI's own copy.",
        signed_out: [
            "No GitHub Copilot CLI sign-in found on this computer",
            "Run copilot login in a terminal, then click Refresh usage here.",
        ],
    },
    SignInCard {
        agent: "mistral-vibe",
        icon: IconName::AiMistralVibe,
        title: "Mistral Vibe",
        about: "Shows your monthly Vibe Code budget using the same sign-in as the vibe CLI.",
        page: Some(("Vibe CLI docs", "https://github.com/mistralai/mistral-vibe")),
        signed_in: "Zode uses the vibe CLI's own sign-in.",
        signed_out: [
            "Not signed in to Mistral Vibe",
            "Run vibe and sign in or set MISTRAL_API_KEY, then refresh usage.",
        ],
    },
];

impl SignInCard {
    /// What is said of the sign-in, `None` where the last read does not tell:
    /// the block below then says why.
    fn words(&self, standing: SourceStanding) -> Option<[&'static str; 2]> {
        match standing {
            SourceStanding::Unknown => None,
            SourceStanding::SignedOut => Some(self.signed_out),
            SourceStanding::SignedIn => Some(["Signed in", self.signed_in]),
        }
    }

    fn render(&self, cx: &App) -> AnyElement {
        let agent = self.agent;
        let usage = agent_usage::usage_source(agent, cx);
        let actions = self
            .page
            .map(|(label, url)| link(agent, label, url))
            .into_iter()
            .chain([refresh(agent, "Refresh usage", usage.as_ref())])
            .collect();
        let said = usage
            .as_ref()
            .and_then(|usage| self.words(usage.standing()))
            .map(|[title, detail]| form().child(standing(title, detail)));
        let rows = [header(self.icon, self.title, self.about, actions)]
            .into_iter()
            .chain(said)
            .chain(usage_row(usage.as_ref(), cx));
        div()
            .debug_selector(move || format!("usage-card-{agent}"))
            .child(card(rows, cx))
            .into_any_element()
    }
}

impl UsageSources {
    pub(super) fn sign_in_cards(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        CARDS.iter().map(|card| card.render(cx)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_says_who_is_signed_in_only_where_the_read_told() {
        for card in &CARDS {
            assert_eq!(card.words(SourceStanding::Unknown), None);
            assert_eq!(card.words(SourceStanding::SignedOut), Some(card.signed_out));
            assert_eq!(
                card.words(SourceStanding::SignedIn),
                Some(["Signed in", card.signed_in])
            );
        }
    }
}
