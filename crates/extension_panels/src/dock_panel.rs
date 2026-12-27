//! The place in a dock where extensions' panels are shown. A dock knows its
//! panels by type and before any extension is loaded, so each side has one of
//! these, with a tab for every panel on that side.

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use extension::PanelSide;
use gpui::{
    Action, App, AppContext as _, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    Render, Subscription, Task, WeakEntity,
};
use i18n::{t, tr};
use project::Project;
use ui::{Tooltip, prelude::*};
use workspace::Panel;
use workspace::dock::{DockPosition, PanelEvent};

use crate::registry::{PanelInfo, Registry};
use crate::surface::{Source, Surface};
use crate::{ToggleBottomExtensionPanels, ToggleLeftExtensionPanels, ToggleRightExtensionPanels};

/// How long an empty panel stays open: replacing an extension takes it away
/// for a moment.
pub(crate) const CLOSE_WHEN_EMPTY_AFTER: Duration = Duration::from_secs(10);

pub trait Side: 'static {
    const SIDE: PanelSide;
    const POSITION: DockPosition;
    const NAME: &'static str;
    const SIZE: Pixels;
    fn toggle_action() -> Box<dyn Action>;
}

pub struct Left;
pub struct Right;
pub struct Bottom;

impl Side for Left {
    const SIDE: PanelSide = PanelSide::Left;
    const POSITION: DockPosition = DockPosition::Left;
    const NAME: &'static str = "ExtensionPanelsLeft";
    const SIZE: Pixels = px(320.);
    fn toggle_action() -> Box<dyn Action> {
        Box::new(ToggleLeftExtensionPanels)
    }
}

impl Side for Right {
    const SIDE: PanelSide = PanelSide::Right;
    const POSITION: DockPosition = DockPosition::Right;
    const NAME: &'static str = "ExtensionPanelsRight";
    const SIZE: Pixels = px(320.);
    fn toggle_action() -> Box<dyn Action> {
        Box::new(ToggleRightExtensionPanels)
    }
}

impl Side for Bottom {
    const SIDE: PanelSide = PanelSide::Bottom;
    const POSITION: DockPosition = DockPosition::Bottom;
    const NAME: &'static str = "ExtensionPanelsBottom";
    const SIZE: Pixels = px(240.);
    fn toggle_action() -> Box<dyn Action> {
        Box::new(ToggleBottomExtensionPanels)
    }
}

pub(crate) struct Tab {
    pub info: PanelInfo,
    pub surface: Entity<Surface>,
}

impl Tab {
    fn key(&self) -> (&Arc<str>, &Arc<str>) {
        (&self.info.extension_id, &self.info.id)
    }
}

pub struct ExtensionPanels<S: Side> {
    project: WeakEntity<Project>,
    focus_handle: FocusHandle,
    pub(crate) tabs: Vec<Tab>,
    /// The panel chosen last: its extension and its own ID. Kept while the
    /// extension is away, so that replacing it brings the same panel back.
    chosen: Option<(Arc<str>, Arc<str>)>,
    closing: Option<Task<()>>,
    _subscription: Subscription,
    side: PhantomData<S>,
}

impl<S: Side> ExtensionPanels<S> {
    pub(crate) fn new(project: WeakEntity<Project>, cx: &mut Context<Self>) -> Self {
        let registry = Registry::global(cx);
        let subscription = cx.observe(&registry, |this, _, cx| this.update_tabs(cx));
        let mut this = Self {
            project,
            focus_handle: cx.focus_handle(),
            tabs: Vec::new(),
            chosen: None,
            closing: None,
            _subscription: subscription,
            side: PhantomData,
        };
        this.update_tabs(cx);
        this
    }

    fn update_tabs(&mut self, cx: &mut Context<Self>) {
        let mut previous = std::mem::take(&mut self.tabs);
        let had_tabs = !previous.is_empty();
        for info in Registry::global(cx).read(cx).panels(S::SIDE) {
            let kept = previous
                .iter()
                .position(|tab| tab.key() == (&info.extension_id, &info.id));
            let surface = match kept {
                Some(index) => previous.swap_remove(index).surface,
                None => cx.new(|cx| {
                    Surface::new(
                        self.project.clone(),
                        info.extension_id.clone(),
                        info.id.clone(),
                        Source::Panel,
                        cx,
                    )
                }),
            };
            self.tabs.push(Tab { info, surface });
        }
        if !self.tabs.is_empty() {
            self.closing = None;
        } else if had_tabs {
            self.closing = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CLOSE_WHEN_EMPTY_AFTER).await;
                this.update(cx, |_, cx| cx.emit(PanelEvent::Close)).ok();
            }));
        }
        cx.notify();
    }

    pub(crate) fn shown(&self) -> Option<&Tab> {
        self.chosen
            .as_ref()
            .and_then(|(extension_id, id)| {
                self.tabs.iter().find(|tab| tab.key() == (extension_id, id))
            })
            .or_else(|| self.tabs.first())
    }

    pub(crate) fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(index) {
            self.chosen = Some((tab.info.extension_id.clone(), tab.info.id.clone()));
            cx.notify();
        }
    }

    fn render_header(&self, shown: &Tab, cx: &mut Context<Self>) -> impl IntoElement + use<S> {
        let shown_key = shown.key();
        let surface = shown.surface.clone();
        h_flex()
            .w_full()
            .flex_none()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(h_flex().flex_1().min_w_0().flex_wrap().gap_1().children(
                self.tabs.iter().enumerate().map(|(index, tab)| {
                    let origin = tr!(
                        "From the extension {extension_name}",
                        extension_name = tab.info.extension_name
                    );
                    Button::new(("extension-panel-tab", index), tab.info.name.clone())
                        .start_icon(Icon::new(tab.info.icon).size(IconSize::Small))
                        .toggle_state(self.tabs.len() > 1 && tab.key() == shown_key)
                        .tooltip(Tooltip::text(origin))
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
                }),
            ))
            .child(
                IconButton::new("refresh-extension-panel", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text(t("Refresh")))
                    .on_click(move |_, window, cx| {
                        surface.update(cx, |surface, cx| surface.refresh(window, cx))
                    }),
            )
    }
}

impl<S: Side> Render for ExtensionPanels<S> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .key_context("ExtensionPanels")
            .track_focus(&self.focus_handle)
            .size_full();
        match self.shown() {
            Some(shown) => root.child(self.render_header(shown, cx)).child(
                // Each panel keeps its own scroll position and focus.
                div()
                    .id(("extension-panel", shown.surface.entity_id()))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(shown.surface.clone()),
            ),
            None => root
                .p_3()
                .child(Label::new(t("No extension adds a panel here.")).color(Color::Muted)),
        }
    }
}

impl<S: Side> Focusable for ExtensionPanels<S> {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl<S: Side> EventEmitter<PanelEvent> for ExtensionPanels<S> {}

impl<S: Side> Panel for ExtensionPanels<S> {
    fn persistent_name() -> &'static str {
        S::NAME
    }

    fn panel_key() -> &'static str {
        S::NAME
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        S::POSITION
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == S::POSITION
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        S::SIZE
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        self.shown().map(|tab| tab.info.icon)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("Extension Panels")
    }

    fn header_title(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some(t("Extension Panels"))
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        S::toggle_action()
    }

    /// After every panel of Zode's own.
    fn activation_priority(&self) -> u32 {
        20
    }
}
