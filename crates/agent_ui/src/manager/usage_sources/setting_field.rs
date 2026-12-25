//! A field for one setting that is not a secret: written when it is left or
//! confirmed, and not as it is typed, since each change reads the usage again.

use agent_usage::AgentUsageSettings;
use gpui::{Context, Entity, Render, Subscription, Window};
use settings::{AgentUsageSettingsContent, Settings as _, SettingsStore};
use ui::prelude::*;
use ui_input::{ErasedEditorEvent, InputField};

type Read = fn(&AgentUsageSettings) -> &String;
type Write = fn(&mut AgentUsageSettingsContent, String);

pub(super) struct SettingField {
    pub(super) input: Entity<InputField>,
    read: Read,
    write: Write,
    /// What the settings held when last seen.
    stored: String,
    _subscriptions: Vec<Subscription>,
}

impl SettingField {
    pub(super) fn new(
        placeholder: &'static str,
        read: Read,
        write: Write,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputField::new(window, cx, placeholder));
        let stored = read(AgentUsageSettings::get_global(cx)).clone();
        input.update(cx, |input, cx| input.set_text(&stored, window, cx));
        let editor = input.read(cx).editor().clone();
        let this = cx.weak_entity();
        let left = editor.subscribe(
            Box::new(move |event, _, cx| {
                if event != ErasedEditorEvent::Blurred {
                    return;
                }
                let this = this.clone();
                // A blur is reported from inside whatever moved the focus,
                // which may be an update of this field. Fails once it is gone.
                cx.defer(move |cx| {
                    this.update(cx, |this, cx| this.commit(cx)).ok();
                });
            }),
            window,
            cx,
        );
        let subscriptions = vec![
            left,
            cx.observe_global_in::<SettingsStore>(window, Self::take_up),
            // Closing the window ends the field with no blur to hear.
            cx.on_release(|this, cx| this.commit(cx)),
        ];
        Self {
            input,
            read,
            write,
            stored,
            _subscriptions: subscriptions,
        }
    }

    /// Shows a value changed elsewhere, in the settings file for one.
    fn take_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let held = (self.read)(AgentUsageSettings::get_global(cx));
        if *held == self.stored {
            return;
        }
        self.stored = held.clone();
        let stored = self.stored.clone();
        self.input
            .update(cx, |input, cx| input.set_text(&stored, window, cx));
    }

    /// Writes what is typed, where it differs from what the settings hold.
    pub(super) fn commit(&mut self, cx: &mut App) {
        let typed = self.input.read(cx).text(cx).trim().to_string();
        if typed == self.stored {
            return;
        }
        self.stored = typed.clone();
        let write = self.write;
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            write(content.agent_usage.get_or_insert_default(), typed);
        });
    }
}

impl Render for SettingField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.commit(cx)))
            .child(self.input.clone())
    }
}
