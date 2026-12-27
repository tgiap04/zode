//! Choosing a project's colour, with the avatar itself as the preview.
//!
//! The picker is `ui::ColorPicker`; this is only the box around it and the
//! bookkeeping that lets Cancel really cancel. Nothing is written to the project
//! until Confirm, and the avatar shows the candidate colour the whole time —
//! people pick a colour to look at the avatar, not to look at a swatch.

use crate::{Sidebar, initials_modal::tile_initials};
use gpui::{DismissEvent, Entity, EventEmitter, Focusable, Hsla, SharedString, WeakEntity};
use i18n::{t, tr};
use project::ProjectGroupKey;
use ui::design_metrics::dialog;
use ui::{
    COLOR_PICKER_KEY_STEP, ColorChanged, ColorPicker, ColorSwatches, KeyBinding, Modal,
    ModalFooter, ModalHeader, Section, prelude::*, preview_tile,
};
use workspace::{ModalView, MultiWorkspace, project_appearance::label_colour_for};

pub struct ColourModal {
    multi_workspace: WeakEntity<MultiWorkspace>,
    sidebar: WeakEntity<Sidebar>,
    key: ProjectGroupKey,
    label: SharedString,
    picker: Entity<ColorPicker>,
    focus_handle: gpui::FocusHandle,
    _subscription: gpui::Subscription,
}

impl EventEmitter<DismissEvent> for ColourModal {}

impl ModalView for ColourModal {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> workspace::DismissDecision {
        // Dismissing by any route — Escape, another modal replacing this one, the
        // modal layer closing — is a cancel, so the preview has to come off here rather than
        // only in the Cancel handler.
        self.clear_preview(cx);
        workspace::DismissDecision::Dismiss(true)
    }
}

impl Focusable for ColourModal {
    fn focus_handle(&self, _cx: &App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl ColourModal {
    pub fn new(
        multi_workspace: WeakEntity<MultiWorkspace>,
        sidebar: WeakEntity<Sidebar>,
        key: ProjectGroupKey,
        label: SharedString,
        current: Option<Hsla>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let picker = cx.new(|_| ColorPicker::new(current));
        let subscription = cx.subscribe(&picker, |this, _picker, event: &ColorChanged, cx| {
            this.preview(event.0, cx);
        });

        Self {
            multi_workspace,
            sidebar,
            key,
            label,
            picker,
            focus_handle: cx.focus_handle(),
            _subscription: subscription,
        }
    }

    /// The initials the project's rail tile draws, which the header's tile shows
    /// under the colour being picked.
    pub(crate) fn preview_initials(&self, cx: &App) -> SharedString {
        let custom = self
            .multi_workspace
            .read_with(cx, |multi_workspace, _| {
                multi_workspace.project_presentation(&self.key).initials
            })
            .ok()
            .flatten();
        tile_initials(custom.as_ref().map(SharedString::as_ref), &self.label)
    }

    fn preview(&mut self, colour: Hsla, cx: &mut Context<Self>) {
        let key = self.key.clone();
        self.sidebar
            .update(cx, |sidebar, cx| {
                sidebar.colour_preview = Some((key, colour));
                cx.notify();
            })
            .ok();
    }

    fn clear_preview(&mut self, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| {
                sidebar.colour_preview = None;
                cx.notify();
            })
            .ok();
    }

    /// Writes the colour once, at the end. A preview that wrote on every frame
    /// of a drag would spend a disk write per pixel.
    ///
    /// If the project left this window while the picker was open — removed from
    /// another surface, or dragged out — the write finds no such project and
    /// does nothing. That is the right outcome (a colour for a project this
    /// window no longer shows would be a phantom), and it is silent: the modal
    /// closes as though it worked. Worth knowing rather than worth guarding,
    /// since the alternative is an error box for a project that is already gone.
    fn commit(&mut self, colour: Option<Hsla>, cx: &mut Context<Self>) {
        let key = self.key.clone();
        self.multi_workspace
            .update(cx, |multi_workspace, cx| {
                multi_workspace.set_project_colour(&key, colour, cx);
            })
            .ok();
        self.clear_preview(cx);
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        let colour = self.picker.read(cx).colour();
        self.commit(Some(colour), cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        self.clear_preview(cx);
        cx.emit(DismissEvent);
    }

    /// Arrow keys drive the picker.
    ///
    /// Handled here rather than inside the picker because key events travel the
    /// focus path, and this modal is what holds focus — the same handler on the
    /// picker's own root would never fire. A colour control that only answers a
    /// dragged mouse answers no one who does not use one.
    fn key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let step = COLOR_PICKER_KEY_STEP;
        let (dx, dy, hue) = match event.keystroke.key.as_str() {
            "left" => (-step, 0., 0.),
            "right" => (step, 0., 0.),
            "up" => (0., step, 0.),
            "down" => (0., -step, 0.),
            "[" => (0., 0., -step),
            "]" => (0., 0., step),
            _ => return,
        };
        self.picker.update(cx, |picker, cx| {
            if hue != 0. {
                picker.nudge_hue(hue, cx);
            } else {
                picker.nudge(dx, dy, cx);
            }
        });
        cx.stop_propagation();
    }
}

impl Render for ColourModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colour = self.picker.read(cx).colour();
        let initial = self.preview_initials(cx);
        div()
            .key_context("ColourModal")
            .debug_selector(|| "colour-modal".into())
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_key_down(cx.listener(Self::key_down))
            .elevation_3(cx)
            .occlude()
            .w(rems_from_px(dialog::PROJECT_FORM_WIDTH))
            .max_h(rems(40.))
            .child(
                Modal::new("colour-modal-body", None)
                    .header(
                        ModalHeader::new()
                            .tile(
                                preview_tile(initial, cx)
                                    .bg(colour)
                                    .text_color(label_colour_for(colour)),
                            )
                            .headline(tr!("Colour for {label}", label = self.label)),
                    )
                    .section(
                        Section::new().child(
                            v_flex()
                                .gap_3()
                                // Most people want "a blue", and a swatch gets them
                                // there without finding a point in a gradient. Picking
                                // one moves the picker, so the preview, the hex field
                                // and Set Colour all follow it.
                                .child(
                                    ColorSwatches::new("colour-swatches")
                                        .selected(Some(colour))
                                        .on_select({
                                            let picker = self.picker.clone();
                                            move |swatch, _window, cx| {
                                                picker.update(cx, |picker, cx| {
                                                    picker.set_colour(swatch, cx)
                                                });
                                            }
                                        }),
                                )
                                .child(self.picker.clone()),
                        ),
                    )
                    .footer(
                        ModalFooter::new()
                            .start_slot(
                                // Without a way back, a colour someone regrets is
                                // permanent by omission.
                                Button::new("colour-use-default", t("Use Default")).on_click(
                                    cx.listener(|this, _, _window, cx| this.commit(None, cx)),
                                ),
                            )
                            .end_slot(
                                h_flex()
                                    .gap_1()
                                    .child(Button::new("colour-cancel", t("Cancel")).on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.cancel(&menu::Cancel, window, cx)
                                        }),
                                    ))
                                    .child(
                                        Button::new("colour-confirm", t("Set Colour"))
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
