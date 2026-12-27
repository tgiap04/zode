//! One key or cookie: whether it is saved, the masked field a new one is typed
//! in, and the way to forget it. The saved value is never asked for, so it can
//! never be shown.

use agent_usage::{SavedSecret, SecretState};
use anyhow::Result;
use editor::actions::{Copy, CopyAndTrim, CopyHighlightJson, Cut, CutToEndOfLine, KillRingCut};
use gpui::{
    ClickEvent, Context, Entity, Focusable as _, Render, SharedString, Subscription, Task, Window,
};
use i18n::{t, tr};
use ui::{Chip, prelude::*};
use ui_input::InputField;
use zeroize::Zeroizing;

use super::super::parts::muted;

#[derive(Clone, Copy)]
pub(super) struct Words {
    pub(super) title: &'static str,
    pub(super) placeholder: &'static str,
    /// What the button that deletes it says.
    pub(super) forget: &'static str,
}

pub(super) struct SecretField {
    secret: SavedSecret,
    words: Words,
    pub(super) input: Entity<InputField>,
    /// `None` where Zode's note of what was saved cannot be read.
    pub(super) state: Option<SecretState>,
    pub(super) problem: Option<SharedString>,
    busy: bool,
    /// How many changes of the saved secrets `state` goes by.
    seen_changes: usize,
    _saved_elsewhere: Subscription,
}

fn empty_input(placeholder: &'static str, window: &mut Window, cx: &mut App) -> Entity<InputField> {
    cx.new(|cx| InputField::new(window, cx, placeholder).masked(true))
}

fn state_of(secret: SavedSecret, cx: &App) -> Option<SecretState> {
    agent_usage::saved_usage_secret(secret, cx)
        .inspect_err(|error| log::warn!("agent usage: {error:#}"))
        .ok()
}

impl SecretField {
    pub(super) fn new(
        secret: SavedSecret,
        words: Words,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            secret,
            words,
            input: empty_input(words.placeholder, window, cx),
            state: state_of(secret, cx),
            problem: None,
            busy: false,
            seen_changes: agent_usage::usage_secret_changes(cx),
            // The page can be open in another window, whose field this one is
            // told of as the usage is read again.
            _saved_elsewhere: agent_usage::on_account_usage(cx, |this: &mut Self, cx| {
                let changes = agent_usage::usage_secret_changes(cx);
                if this.busy || this.seen_changes == changes {
                    return;
                }
                this.seen_changes = changes;
                let state = state_of(this.secret, cx);
                if this.state != state {
                    this.state = state;
                    cx.notify();
                }
            }),
        }
    }

    /// Whether the value in use is one saved here.
    pub(super) fn is_saved(&self) -> bool {
        matches!(
            self.state,
            Some(SecretState::Saved | SecretState::SavedOldKept)
        )
    }

    /// Saves what is typed and empties the field.
    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let value = Zeroizing::new(self.input.read(cx).text(cx));
        // A new editor rather than an emptied one, whose undo history would
        // give the value back.
        let focused = self.input.focus_handle(cx).contains_focused(window, cx);
        self.input = empty_input(self.words.placeholder, window, cx);
        if focused {
            window.focus(&self.input.focus_handle(cx), cx);
        }
        let saving = agent_usage::save_usage_secret(self.secret, value, cx);
        self.finish(saving, t("Paste it again to retry."), cx);
    }

    pub(super) fn forget(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let forgetting = agent_usage::delete_usage_secret(self.secret, cx);
        self.finish(forgetting, "", cx);
    }

    /// Shows what became of `job`, and after a failure what to do next.
    fn finish(&mut self, job: Task<Result<()>>, then: &'static str, cx: &mut Context<Self>) {
        self.busy = true;
        self.problem = None;
        cx.notify();
        let secret = self.secret;
        cx.spawn(async move |this, cx| {
            let done = job.await;
            // Gone with the page.
            this.update(cx, |this, cx| {
                this.busy = false;
                this.state = state_of(secret, cx);
                // The outermost words alone, which are Zode's own.
                this.problem = done.err().map(|error| sentence(&error.to_string(), then));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// `words` as a sentence of its own, followed by `then`.
fn sentence(words: &str, then: &str) -> SharedString {
    let mut letters = words.chars();
    let Some(first) = letters.next() else {
        return then.to_string().into();
    };
    let space = if then.is_empty() { "" } else { " " };
    format!("{}{}.{space}{then}", first.to_uppercase(), letters.as_str()).into()
}

impl Render for SecretField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let secret = self.secret;
        let forget = self.words.forget;
        let (state, color) = match self.state {
            Some(SecretState::Saved | SecretState::SavedOldKept) => (t("Saved"), Color::Success),
            Some(SecretState::NotSaved) => (t("Not saved"), Color::Muted),
            Some(SecretState::NotRemoved) => (t("Not removed"), Color::Warning),
            None => (t("Unknown"), Color::Warning),
        };
        let chip = {
            let selector = format!("usage-state-{secret:?}-{:?}", self.state);
            div()
                .debug_selector(move || selector)
                .child(Chip::new(state).label_color(color))
        };
        let note = match self.state {
            Some(SecretState::NotRemoved) => Some(tr!(
                "Zode no longer uses it, but the system's credential store still holds it. \
                 Unlock the store and press {forget} again.",
                forget
            )),
            Some(SecretState::SavedOldKept) => Some(tr!(
                "An older value is still in the system's credential store. Saving again or \
                 pressing {forget} deletes it.",
                forget
            )),
            Some(SecretState::Saved | SecretState::NotSaved) | None => None,
        };
        let save = {
            let selector = format!("usage-save-{secret:?}");
            let label = if self.is_saved() {
                t("Replace")
            } else {
                t("Save")
            };
            div().debug_selector(move || selector).child(
                Button::new(SharedString::from(format!("save-{secret:?}")), label)
                    .style(ButtonStyle::Filled)
                    .tab_index(0isize)
                    .disabled(self.busy)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)),
                    ),
            )
        };
        let forgettable = self.state != Some(SecretState::NotSaved);
        let forget = forgettable.then(|| {
            let selector = format!("usage-forget-{secret:?}");
            div().debug_selector(move || selector).child(
                Button::new(SharedString::from(format!("forget-{secret:?}")), forget)
                    .tab_index(0isize)
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.forget(cx))),
            )
        });
        let problem = self.problem.clone().map(|problem| {
            let selector = format!("usage-problem-{secret:?}");
            div().debug_selector(move || selector).child(
                Label::new(problem)
                    .size(LabelSize::Small)
                    .color(Color::Error),
            )
        });
        // No `w_full` on a field or its rows: where the words beside them wrap, a
        // share of the width comes out as the least the field takes. The column
        // stretches them by itself.
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .child(Label::new(self.words.title).size(LabelSize::Small))
                    .child(chip),
            )
            .child(
                h_flex()
                    .gap_2()
                    // Nothing typed here goes to the clipboard: these are
                    // stopped before the editor hears them.
                    .capture_action(|_: &Copy, _, cx| cx.stop_propagation())
                    .capture_action(|_: &Cut, _, cx| cx.stop_propagation())
                    .capture_action(|_: &CopyAndTrim, _, cx| cx.stop_propagation())
                    .capture_action(|_: &KillRingCut, _, cx| cx.stop_propagation())
                    .capture_action(|_: &CutToEndOfLine, _, cx| cx.stop_propagation())
                    .capture_action(|_: &CopyHighlightJson, _, cx| cx.stop_propagation())
                    // Enter saves from the field alone: on a button it is that
                    // button's own, and "forget" must not save.
                    .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                        if this.input.focus_handle(cx).contains_focused(window, cx) {
                            this.save(window, cx);
                        } else {
                            cx.propagate();
                        }
                    }))
                    .child(div().flex_1().min_w_0().child(self.input.clone()))
                    .child(save)
                    .children(forget),
            )
            .children(note.map(muted))
            .children(problem)
    }
}
