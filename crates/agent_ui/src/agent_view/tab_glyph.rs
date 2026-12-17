//! Which glyph leads an agent tab, in the order Orca's tab strip uses: a
//! question the agent is waiting on outranks the work it is doing, and a turn
//! that finished unseen outranks the plain vendor mark.

use ui::{Color, IconName};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentTabGlyph {
    /// A permission dialog is on the agent's screen.
    Approval,
    /// The agent is writing; `tab_content` draws the animated typing mark.
    Working,
    /// A turn ended while the tab was out of view.
    Unread,
    /// Nothing to report: the vendor's own mark.
    Agent,
}

impl AgentTabGlyph {
    pub(crate) fn for_state(responding: bool, awaiting_approval: bool, unread: bool) -> Self {
        if awaiting_approval {
            Self::Approval
        } else if responding {
            Self::Working
        } else if unread {
            Self::Unread
        } else {
            Self::Agent
        }
    }

    /// The status glyph, when the state has one of its own. `None` for
    /// `Working`, which is animated and so drawn as an element, and for `Agent`,
    /// whose glyph depends on the vendor.
    pub(crate) fn status_icon(self) -> Option<(IconName, Color)> {
        match self {
            Self::Approval => Some((IconName::CircleHelp, Color::Warning)),
            Self::Unread => Some((IconName::Check, Color::Success)),
            Self::Working | Self::Agent => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AgentTabGlyph;

    #[test]
    fn a_waiting_question_outranks_work_and_an_unread_end() {
        assert_eq!(
            AgentTabGlyph::for_state(true, true, true),
            AgentTabGlyph::Approval
        );
        assert_eq!(
            AgentTabGlyph::for_state(true, false, true),
            AgentTabGlyph::Working
        );
        assert_eq!(
            AgentTabGlyph::for_state(false, false, true),
            AgentTabGlyph::Unread
        );
        assert_eq!(
            AgentTabGlyph::for_state(false, false, false),
            AgentTabGlyph::Agent
        );
    }

    #[test]
    fn only_approval_and_unread_carry_a_status_icon_of_their_own() {
        assert!(AgentTabGlyph::Approval.status_icon().is_some());
        assert!(AgentTabGlyph::Unread.status_icon().is_some());
        assert!(AgentTabGlyph::Working.status_icon().is_none());
        assert!(AgentTabGlyph::Agent.status_icon().is_none());
    }
}
