//! The two letters drawn on a project's avatar.
//!
//! Called "initials" and not "name" throughout, including in what the user
//! reads: it changes the avatar and nothing else. The panel row still shows the
//! project's real name, the tooltip still shows its path, and the window title
//! never moves. A box labelled *Rename* that left all three alone would be
//! promising more than it does.

use editor::{Editor, EditorEvent};
use gpui::{DismissEvent, Entity, EventEmitter, Focusable, SharedString, Subscription, WeakEntity};
use i18n::{t, tr};
use project::ProjectGroupKey;
use ui::design_metrics::dialog;
use ui::{
    FieldColors, KeyBinding, Modal, ModalFooter, ModalHeader, Section, brand_on_solid,
    brand_primary_gradient, prelude::*, preview_tile,
};
use workspace::{
    ModalView, MultiWorkspace,
    project_appearance::{MAX_INITIALS, sanitize_initials},
};

/// The two letters the rail's tile draws for a project: the ones set on it, else the ones its
/// name gives. Both header previews show this, so a dialog never promises a tile it will not draw.
pub(crate) fn tile_initials(custom: Option<&str>, label: &str) -> SharedString {
    match custom {
        Some(initials) => initials.to_string().into(),
        None => crate::rail_item::project_initials(label),
    }
}

pub struct InitialsModal {
    multi_workspace: WeakEntity<MultiWorkspace>,
    key: ProjectGroupKey,
    label: SharedString,
    editor: Entity<Editor>,
    _subscription: Subscription,
}

impl EventEmitter<DismissEvent> for InitialsModal {}
impl ModalView for InitialsModal {}

impl Focusable for InitialsModal {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl InitialsModal {
    pub fn new(
        multi_workspace: WeakEntity<MultiWorkspace>,
        key: ProjectGroupKey,
        label: SharedString,
        current: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            // Pre-filled with what is there now, so editing two letters does not
            // start by clearing them.
            if let Some(current) = current.as_ref() {
                editor.set_text(current.clone(), window, cx);
                editor.select_all(&Default::default(), window, cx);
            }
            editor.set_placeholder_text(t("Two letters"), window, cx);
            editor
        });

        // The tile in the header shows what is typed as it is typed.
        let subscription = cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify();
            }
        });

        Self {
            multi_workspace,
            key,
            label,
            editor,
            _subscription: subscription,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text(cx);
        // An empty field is the way back to initials derived from the name --
        // without it there would be no undo for a choice someone regrets. The
        // trim and the cap live in `set_project_initials`, one door for all
        // callers.
        //
        // A project that left this window while the box was open takes the edit
        // with it, silently. See the same note on `ColourModal::commit`.
        self.multi_workspace
            .update(cx, |multi_workspace, cx| {
                multi_workspace.set_project_initials(&self.key, &text, cx);
            })
            .ok();
        cx.emit(DismissEvent);
    }

    fn clear(&mut self, _: &gpui::ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_text("", window, cx);
        });
        self.confirm(&menu::Confirm, window, cx);
    }
}

impl Render for InitialsModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let typed = self.editor.read(cx).text(cx);
        let preview = tile_initials(sanitize_initials(&typed).as_deref(), &self.label);
        let field = FieldColors::resolve(
            self.editor.focus_handle(cx).contains_focused(window, cx),
            cx,
        );

        v_flex()
            .key_context("InitialsModal")
            .debug_selector(|| "initials-modal".into())
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_3(cx)
            .occlude()
            .overflow_hidden()
            .w(rems_from_px(dialog::PROJECT_FORM_WIDTH))
            .max_h(rems(40.))
            .child(
                Modal::new("initials-modal-body", None)
                    .header(
                        ModalHeader::new()
                            .tile(
                                preview_tile(preview, cx)
                                    .bg(brand_primary_gradient(cx))
                                    .text_color(brand_on_solid(cx)),
                            )
                            .headline(tr!("Initials for {label}", label = self.label))
                            .description(tr!(
                                "The avatar draws at most {MAX_INITIALS}; the rest is cut.",
                                MAX_INITIALS = MAX_INITIALS
                            )),
                    )
                    .section(
                        Section::new().child(
                            h_flex()
                                .w_full()
                                .h(rems_from_px(dialog::INITIALS_INPUT_HEIGHT))
                                .px(px(ui::design_metrics::input::PADDING_X))
                                .items_center()
                                .rounded(px(ui::design_metrics::input::RADIUS))
                                .border_1()
                                .border_color(field.border)
                                .bg(field.background)
                                .shadow(field.ring_shadow())
                                .child(self.editor.clone()),
                        ),
                    ),
            )
            // Outside `Modal::footer`, which takes a bare `ModalFooter` and so has
            // nowhere to hang the probe the tests read the footer's bounds by.
            .child(
                div()
                    .debug_selector(|| "initials-modal-footer".into())
                    .bg(colors.editor_background)
                    .child(
                        ModalFooter::new()
                            .start_slot(
                                Button::new("initials-use-default", t("Use Default"))
                                    .on_click(cx.listener(Self::clear)),
                            )
                            .end_slot(
                                h_flex()
                                    .gap_1()
                                    .child(Button::new("initials-cancel", t("Cancel")).on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.cancel(&menu::Cancel, window, cx)
                                        }),
                                    ))
                                    .child(
                                        Button::new("initials-confirm", t("Save"))
                                            .style(ButtonStyle::Brand)
                                            .key_binding(
                                                KeyBinding::for_action(&menu::Confirm, cx)
                                                    .map(|binding| binding.size(rems_from_px(12.))),
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.confirm(&menu::Confirm, window, cx)
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::tile_initials;

    #[test]
    fn a_project_with_no_initials_of_its_own_previews_the_ones_its_name_gives() {
        assert_eq!(tile_initials(None, "my-cool-app").as_ref(), "MC");
        assert_eq!(tile_initials(None, "zode").as_ref(), "Z");
        assert_eq!(tile_initials(None, "").as_ref(), "");
    }

    #[test]
    fn initials_set_on_the_project_are_previewed_as_the_tile_draws_them() {
        assert_eq!(tile_initials(Some("ab"), "my-cool-app").as_ref(), "ab");
        assert_eq!(tile_initials(Some("Q"), "zode").as_ref(), "Q");
    }
}
