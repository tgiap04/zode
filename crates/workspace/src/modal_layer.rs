use gpui::{
    AnyView, DismissEvent, Entity, EntityId, EventEmitter, FocusHandle, Focusable as _,
    ManagedView, Subscription, WeakEntity,
};
use i18n::t;
pub use ui::MODAL_CLOSE_BUTTON_GUTTER;
use ui::prelude::*;

#[derive(Debug)]
pub enum DismissDecision {
    Dismiss(bool),
    Pending,
}

pub trait ModalView: ManagedView {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) -> DismissDecision {
        DismissDecision::Dismiss(true)
    }

    fn fade_out_background(&self) -> bool {
        false
    }

    fn render_bare(&self) -> bool {
        false
    }

    /// Whether the layer leaves its close button out: the modal draws one
    /// itself, or has no query row or header for it to float over without
    /// covering content.
    fn has_own_close_button(&self) -> bool {
        false
    }

    /// Returns whether this [`ModalView`] is the command palette.
    ///
    /// This breaks the encapsulation of the [`ModalView`] trait a little bit, but there doesn't seem to be an
    /// immediate, more elegant way to have the workspace know about the command palette (due to dependency arrow
    /// directions).
    fn is_command_palette(&self) -> bool {
        false
    }
}

trait ModalViewHandle {
    fn on_before_dismiss(&mut self, window: &mut Window, cx: &mut App) -> DismissDecision;
    fn view(&self) -> AnyView;
    fn modal_focus_handle(&self, cx: &App) -> FocusHandle;
    fn fade_out_background(&self, cx: &mut App) -> bool;
    fn render_bare(&self, cx: &mut App) -> bool;
    fn has_own_close_button(&self, cx: &App) -> bool;
    fn is_command_palette(&self, cx: &App) -> bool;
}

impl<V: ModalView> ModalViewHandle for Entity<V> {
    fn on_before_dismiss(&mut self, window: &mut Window, cx: &mut App) -> DismissDecision {
        self.update(cx, |this, cx| this.on_before_dismiss(window, cx))
    }

    fn view(&self) -> AnyView {
        self.clone().into()
    }

    fn modal_focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }

    fn fade_out_background(&self, cx: &mut App) -> bool {
        self.read(cx).fade_out_background()
    }

    fn render_bare(&self, cx: &mut App) -> bool {
        self.read(cx).render_bare()
    }

    fn has_own_close_button(&self, cx: &App) -> bool {
        self.read(cx).has_own_close_button()
    }

    fn is_command_palette(&self, cx: &App) -> bool {
        self.read(cx).is_command_palette()
    }
}

pub struct ActiveModal {
    modal: Box<dyn ModalViewHandle>,
    _subscriptions: [Subscription; 2],
    previous_focus_handle: Option<FocusHandle>,
    focus_handle: FocusHandle,
}

pub struct ModalLayer {
    active_modal: Option<ActiveModal>,
    dismiss_on_focus_lost: bool,
    /// Set while the close button's `menu::Cancel` travels up from the modal, so
    /// the layer closes the modal only when nothing inside it took the action.
    close_button_cancel: Option<EntityId>,
}

pub(crate) struct ModalOpenedEvent;

impl EventEmitter<ModalOpenedEvent> for ModalLayer {}

impl Default for ModalLayer {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalLayer {
    pub fn new() -> Self {
        Self {
            active_modal: None,
            dismiss_on_focus_lost: false,
            close_button_cancel: None,
        }
    }

    /// Toggles a modal of type `V`. If a modal of the same type is currently active,
    /// it will be hidden. If a different modal is active, it will be replaced with the new one.
    /// If no modal is active, the new modal will be shown.
    ///
    /// If closing the current modal fails (e.g., due to `on_before_dismiss` returning
    /// `DismissDecision::Dismiss(false)` or `DismissDecision::Pending`), the new modal
    /// will not be shown.
    pub fn toggle_modal<V, B>(&mut self, window: &mut Window, cx: &mut Context<Self>, build_view: B)
    where
        V: ModalView,
        B: FnOnce(&mut Window, &mut Context<V>) -> V,
    {
        if let Some(active_modal) = &self.active_modal {
            let should_close = active_modal.modal.view().downcast::<V>().is_ok();
            let did_close = self.hide_modal(window, cx);
            if should_close || !did_close {
                return;
            }
        }
        let new_modal = cx.new(|cx| build_view(window, cx));
        self.show_modal(new_modal, window, cx);
        cx.emit(ModalOpenedEvent);
    }

    /// Shows a modal and sets up subscriptions for dismiss events and focus tracking.
    /// The modal is automatically focused after being shown.
    fn show_modal<V>(&mut self, new_modal: Entity<V>, window: &mut Window, cx: &mut Context<Self>)
    where
        V: ModalView,
    {
        let focus_handle = cx.focus_handle();
        self.active_modal = Some(ActiveModal {
            modal: Box::new(new_modal.clone()),
            _subscriptions: [
                cx.subscribe_in(
                    &new_modal,
                    window,
                    |this, _, _: &DismissEvent, window, cx| {
                        this.hide_modal(window, cx);
                    },
                ),
                cx.on_focus_out(&focus_handle, window, |this, _event, window, cx| {
                    if this.dismiss_on_focus_lost {
                        this.hide_modal(window, cx);
                    }
                }),
            ],
            previous_focus_handle: window.focused(cx),
            focus_handle,
        });
        cx.defer_in(window, move |_, window, cx| {
            window.focus(&new_modal.focus_handle(cx), cx);
        });
        cx.notify();
    }

    /// Attempts to hide the currently active modal.
    ///
    /// The modal's `on_before_dismiss` method is called to determine if dismissal should proceed.
    /// If dismissal is allowed, the modal is removed and focus is restored to the previously
    /// focused element.
    ///
    /// Returns `true` if the modal was successfully hidden, `false` otherwise.
    pub fn hide_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(active_modal) = self.active_modal.as_mut() else {
            self.dismiss_on_focus_lost = false;
            return false;
        };

        match active_modal.modal.on_before_dismiss(window, cx) {
            DismissDecision::Dismiss(should_dismiss) => {
                if !should_dismiss {
                    self.dismiss_on_focus_lost = !should_dismiss;
                    return false;
                }
            }
            DismissDecision::Pending => {
                self.dismiss_on_focus_lost = false;
                return false;
            }
        }

        if let Some(active_modal) = self.active_modal.take() {
            if let Some(previous_focus) = active_modal.previous_focus_handle
                && active_modal.focus_handle.contains_focused(window, cx)
            {
                previous_focus.focus(window, cx);
            }
            cx.notify();
        }
        self.dismiss_on_focus_lost = false;
        true
    }

    /// Returns the currently active modal if it is of type `V`.
    pub fn active_modal<V>(&self) -> Option<Entity<V>>
    where
        V: 'static,
    {
        let active_modal = self.active_modal.as_ref()?;
        active_modal.modal.view().downcast::<V>().ok()
    }

    pub fn has_active_modal(&self) -> bool {
        self.active_modal.is_some()
    }

    /// Where the close button of the modal with `modal_id` sends `menu::Cancel`:
    /// whatever inside the modal holds focus, as Escape would, so an inner
    /// handler (an in-progress rename) gets the first say. `None` when that
    /// modal is no longer the active one.
    pub fn close_button_cancel_target(
        &self,
        modal_id: EntityId,
        window: &Window,
        cx: &App,
    ) -> Option<FocusHandle> {
        let active_modal = self.active_modal.as_ref()?;
        if active_modal.modal.view().entity_id() != modal_id {
            return None;
        }
        Some(
            window
                .focused(cx)
                .filter(|focused| active_modal.focus_handle.contains(focused, window))
                .unwrap_or_else(|| active_modal.modal.modal_focus_handle(cx)),
        )
    }

    fn cancel_unhandled_by_modal(
        &mut self,
        _: &menu::Cancel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_modal_id = self
            .active_modal
            .as_ref()
            .map(|active_modal| active_modal.modal.view().entity_id());
        if self.close_button_cancel.is_some() && self.close_button_cancel == active_modal_id {
            self.close_button_cancel = None;
            self.hide_modal(window, cx);
        } else {
            cx.propagate();
        }
    }

    /// Returns whether the active modal is the command palette.
    pub fn is_active_modal_command_palette(&self, cx: &App) -> bool {
        self.active_modal
            .as_ref()
            .map_or(false, |modal| modal.modal.is_command_palette(cx))
    }
}

impl Render for ModalLayer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(active_modal) = &self.active_modal else {
            return div().into_any_element();
        };

        if active_modal.modal.render_bare(cx) {
            return active_modal.modal.view().into_any_element();
        }

        div()
            .absolute()
            .size_full()
            .inset_0()
            .occlude()
            .when(active_modal.modal.fade_out_background(cx), |this| {
                let mut background = cx.theme().colors().elevated_surface_background;
                background.fade_out(0.2);
                this.bg(background)
            })
            // A click on the empty area around the modal is swallowed by `occlude`
            // and deliberately does not dismiss it: modals close via Escape, their
            // own actions, or by finishing.
            .child(
                v_flex()
                    .h(px(0.0))
                    .top_20()
                    .items_center()
                    .track_focus(&active_modal.focus_handle)
                    .on_action(cx.listener(Self::cancel_unhandled_by_modal))
                    .child(
                        h_flex()
                            .relative()
                            .occlude()
                            .child(active_modal.modal.view())
                            .when(!active_modal.modal.has_own_close_button(cx), |this| {
                                this.child(render_close_button(
                                    active_modal.modal.view().entity_id(),
                                    cx.weak_entity(),
                                ))
                            }),
                    ),
            )
            .into_any_element()
    }
}

/// The close button of a modal that has none of its own, floating in the
/// modal's top right corner. It cancels the modal the way Escape does, so a
/// modal that steps back a screen or confirms first behaves the same either way.
fn render_close_button(
    modal_id: EntityId,
    modal_layer: WeakEntity<ModalLayer>,
) -> impl IntoElement {
    div()
        .debug_selector(|| "modal-close-button".into())
        .absolute()
        .top_1p5()
        .right_1p5()
        .child(
            IconButton::new("modal-close", IconName::Close)
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
                .tooltip(|_window, cx| ui::Tooltip::for_action(t("Close"), &menu::Cancel, cx))
                // Not a `cx.listener`: the modal's Cancel handler may reach back into
                // the layer (dismissing through the workspace), which must not be
                // leased while the action runs.
                .on_click(move |_, window, cx| {
                    cancel_modal_from_close_button(modal_id, &modal_layer, window, cx);
                }),
        )
}

fn cancel_modal_from_close_button(
    modal_id: EntityId,
    modal_layer: &WeakEntity<ModalLayer>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(modal_layer) = modal_layer.upgrade() else {
        return;
    };
    let Some(target) = modal_layer
        .read(cx)
        .close_button_cancel_target(modal_id, window, cx)
    else {
        return;
    };
    if !target.contains_focused(window, cx) {
        window.focus(&target, cx);
    }
    // A target missing from the last frame has nowhere to send the action from.
    if !window.is_action_available_in(&menu::Cancel, &target) {
        modal_layer.update(cx, |modal_layer, cx| modal_layer.hide_modal(window, cx));
        return;
    }
    modal_layer.update(cx, |modal_layer, _| {
        modal_layer.close_button_cancel = Some(modal_id);
    });
    target.dispatch_action(&menu::Cancel, window, cx);
    modal_layer.update(cx, |modal_layer, _| modal_layer.close_button_cancel = None);
}
