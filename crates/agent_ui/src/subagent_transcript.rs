//! What the subagents of one agent session said and did, to read. Nothing here
//! writes to the store or speaks to the agent.

use crate::session_history::speaker;
use agent_sessions::{SessionProvider, SessionSummary, SubagentSummary, Utterance, Voice};
use gpui::{
    App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, Render, ScrollHandle, Task,
    Window,
};
use i18n::t;
use std::sync::Arc;
use ui::{ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::ModalView;

/// What is read in the background, or why there is nothing to show.
pub(crate) enum Loaded<T> {
    Loading,
    Read(T),
    Failed,
}

pub(crate) struct SubagentTranscripts {
    provider: Arc<dyn SessionProvider>,
    session: Option<SessionSummary>,
    pub(crate) subagents: Loaded<Vec<SubagentSummary>>,
    pub(crate) selected: Option<Arc<str>>,
    pub(crate) transcript: Loaded<Vec<Utterance>>,
    scroll: ScrollHandle,
    focus_handle: FocusHandle,
    /// The read in flight. Choosing another subagent drops it, so a slow read
    /// never lands under the wrong name.
    _read: Task<()>,
}

impl SubagentTranscripts {
    /// `known` is the session as the tab already has it, if it has; otherwise
    /// it is looked up by `session_id`.
    pub(crate) fn new(
        provider: Arc<dyn SessionProvider>,
        session_id: Arc<str>,
        known: Option<SessionSummary>,
        cx: &mut Context<Self>,
    ) -> Self {
        let listing = cx.background_spawn({
            let provider = provider.clone();
            async move {
                let session = match known {
                    Some(session) => Some(session),
                    None => provider.find(&session_id)?,
                };
                let subagents = match &session {
                    Some(session) => provider.all_subagents(session)?,
                    None => Vec::new(),
                };
                anyhow::Ok((session, subagents))
            }
        });
        let read = cx.spawn(async move |this, cx| {
            let listed = listing.await.log_err();
            this.update(cx, |this, cx| {
                match listed {
                    Some((session, subagents)) => {
                        this.session = session;
                        this.subagents = Loaded::Read(subagents);
                    }
                    None => this.subagents = Loaded::Failed,
                }
                cx.notify();
            })
            .log_err();
        });
        Self {
            provider,
            session: None,
            subagents: Loaded::Loading,
            selected: None,
            transcript: Loaded::Loading,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _read: read,
        }
    }

    pub(crate) fn choose(&mut self, subagent: Arc<str>, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.selected = Some(subagent.clone());
        self.transcript = Loaded::Loading;
        self.scroll = ScrollHandle::new();
        let provider = self.provider.clone();
        let reading =
            cx.background_spawn(async move { provider.subagent_transcript(&session, &subagent) });
        self._read = cx.spawn(async move |this, cx| {
            let said = reading.await.log_err();
            this.update(cx, |this, cx| {
                this.transcript = match said {
                    Some(said) => Loaded::Read(said.unwrap_or_default()),
                    None => Loaded::Failed,
                };
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let note = |text: &'static str| {
            div()
                .p_2()
                .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
                .into_any_element()
        };
        let subagents = match &self.subagents {
            Loaded::Loading => return note(t("Looking for subagents…")),
            Loaded::Failed => return note(t("The subagents could not be read")),
            Loaded::Read(subagents) if subagents.is_empty() => {
                return note(t("This session has started no subagent"));
            }
            Loaded::Read(subagents) => subagents,
        };
        v_flex()
            .id("subagent-list")
            .size_full()
            .overflow_y_scroll()
            .children(subagents.iter().enumerate().map(|(index, subagent)| {
                let id = subagent.id.clone();
                ListItem::new(("subagent", index))
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(self.selected.as_ref() == Some(&subagent.id))
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(Label::new(SharedString::new(subagent.kind.clone())).truncate())
                            .child(
                                Label::new(SharedString::new(subagent.description.clone()))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(id.clone(), cx)))
            }))
            .into_any_element()
    }

    fn render_transcript(&self) -> AnyElement {
        let note = |text: &'static str| {
            div()
                .p_3()
                .child(Label::new(text).color(Color::Muted))
                .into_any_element()
        };
        if self.selected.is_none() {
            return note(t("Choose a subagent to read what it said and did"));
        }
        let said = match &self.transcript {
            Loaded::Loading => return note(t("Reading the conversation…")),
            Loaded::Failed => return note(t("The conversation could not be read")),
            Loaded::Read(said) if said.is_empty() => {
                return note(t("Nothing of this subagent's conversation was kept"));
            }
            Loaded::Read(said) => said,
        };
        v_flex()
            .id("subagent-transcript")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p_3()
            .gap_2()
            .children(said.iter().map(|utterance| {
                let color = if utterance.voice == Voice::Tool {
                    Color::Muted
                } else {
                    Color::Default
                };
                v_flex()
                    .child(
                        Label::new(speaker(utterance.voice))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(utterance.text.clone())
                            .size(LabelSize::Small)
                            .color(color),
                    )
            }))
            .into_any_element()
    }
}

impl Focusable for SubagentTranscripts {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for SubagentTranscripts {}
impl ModalView for SubagentTranscripts {}

impl Render for SubagentTranscripts {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        v_flex()
            .key_context("SubagentTranscripts")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .elevation_3(cx)
            .w(rems(52.))
            .max_w(viewport.width * 0.9)
            .h(viewport.height * 0.7)
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .p_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(Label::new(t("Subagents")))
                    .child(
                        IconButton::new("close-subagents", IconName::Close)
                            .icon_size(IconSize::Small)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(
                        div()
                            .flex_none()
                            .w(rems(16.))
                            .h_full()
                            .border_r_1()
                            .border_color(cx.theme().colors().border_variant)
                            .child(self.render_list(cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_transcript()),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_sessions::{AgentKind, ClaudeProvider};
    use gpui::TestAppContext;
    use std::time::SystemTime;

    #[gpui::test]
    async fn a_subagent_is_listed_and_what_it_said_is_read(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("-repo");
        let subagents = project.join("one").join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(
            subagents.join("agent-a.meta.json"),
            r#"{"toolUseId":"call","agentType":"reviewer","description":"Read the diff"}"#,
        )
        .unwrap();
        std::fs::write(
            subagents.join("agent-a.jsonl"),
            "{\"type\":\"user\",\"isSidechain\":true,\"message\":{\"content\":\"review it\"}}\n",
        )
        .unwrap();
        let log = project.join("one.jsonl");
        std::fs::write(&log, "").unwrap();
        let session = SessionSummary {
            id: Arc::from("one"),
            agent: AgentKind::Claude,
            title: "one".into(),
            preview: String::new(),
            preview_speaker: None,
            cwd: "/repo".into(),
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: Some(log),
            log_bytes: 0,
        };
        let provider = Arc::new(ClaudeProvider::new(root.path().to_path_buf()));

        let view =
            cx.new(|cx| SubagentTranscripts::new(provider, Arc::from("one"), Some(session), cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let Loaded::Read(subagents) = &view.subagents else {
                panic!("the subagents were not listed");
            };
            assert_eq!(subagents.len(), 1);
            assert_eq!(&*subagents[0].kind, "reviewer");
        });

        view.update(cx, |view, cx| view.choose(Arc::from("agent-a"), cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let Loaded::Read(said) = &view.transcript else {
                panic!("the transcript was not read");
            };
            assert_eq!(
                said.iter()
                    .map(|utterance| (utterance.voice, utterance.text.as_str()))
                    .collect::<Vec<_>>(),
                vec![(Voice::User, "review it")]
            );
        });

        view.update(cx, |view, cx| view.choose(Arc::from("../one"), cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(matches!(view.transcript, Loaded::Failed));
        });
    }
}
