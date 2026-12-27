use crate::focus_follows_mouse::FocusFollowsMouse as _;
use crate::pane_group::element::pane_axis;
use crate::pane_group::{SURFACE_MARGIN, SURFACE_ROUNDING};
use crate::panel_size_key::PROJECT_PANEL_SIZE_STATE_KEY;
use crate::persistence::model::DockData;
use crate::{DraggedDock, Event, FocusFollowsMouse, ModalLayer, Pane, WorkspaceSettings};
use crate::{Workspace, status_bar::StatusItemView};
use anyhow::Context as _;
use client::proto;
use db::kvp::KeyValueStore;

use gpui::{
    Action, Anchor, AnyView, App, Axis, Context, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, IntoElement, KeyContext, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement,
    Render, SharedString, StyleRefinement, Styled, Subscription, WeakEntity, Window, div, px,
};
use gpui::{Bounds, Pixels};
use i18n::t;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use settings::{Settings, SettingsStore};
use std::sync::Arc;
use ui::{
    ContextMenu, CountBadge, Divider, DividerColor, IconButton, SplitGrip, Tab, Tooltip,
    prelude::*, right_click_menu,
};
use util::ResultExt as _;

pub(crate) const RESIZE_HANDLE_SIZE: Pixels = px(6.);

/// Whether the drag a resize handle started is still going.
///
/// The strip is 6px wide, so the pointer is off it within a frame of the drag
/// starting and hover cannot say the drag is on. The drag's own view lives
/// exactly as long as the drag does, which is what this watches.
#[derive(Default)]
pub(crate) struct HandleDrag(Option<gpui::AnyWeakEntity>);

impl HandleDrag {
    pub(crate) fn begin<T: 'static>(&mut self, view: &Entity<T>) {
        self.0 = Some(view.downgrade().into());
    }

    pub(crate) fn is_active(&self) -> bool {
        self.0.as_ref().is_some_and(|view| view.is_upgradable())
    }
}

/// Element-id space for a dock's stack, kept clear of the centre pane group's
/// bases (which start at 0 and grow by `(basis + ix) * 10` as it nests).
const STACK_ELEMENT_BASIS: usize = 1_000_000;

pub enum PanelEvent {
    ZoomIn,
    ZoomOut,
    Activate,
    Close,
}

pub use proto::PanelId;

pub trait Panel: Focusable + EventEmitter<PanelEvent> + Render + Sized {
    fn persistent_name() -> &'static str;
    fn panel_key() -> &'static str;
    fn position(&self, window: &Window, cx: &App) -> DockPosition;
    fn position_is_valid(&self, position: DockPosition) -> bool;
    fn set_position(&mut self, position: DockPosition, window: &mut Window, cx: &mut Context<Self>);
    fn default_size(&self, window: &Window, cx: &App) -> Pixels;
    fn min_size(&self, _window: &Window, _cx: &App) -> Option<Pixels> {
        None
    }
    fn initial_size_state(&self, _window: &Window, _cx: &App) -> PanelSizeState {
        PanelSizeState::default()
    }
    fn size_state_changed(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn supports_flexible_size(&self) -> bool {
        false
    }
    fn has_flexible_size(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    fn set_flexible_size(
        &mut self,
        _flexible: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    fn icon(&self, window: &Window, cx: &App) -> Option<ui::IconName>;
    fn icon_tooltip(&self, window: &Window, cx: &App) -> Option<&'static str>;
    /// The name the dock's header strip writes beside its panel buttons while this
    /// panel is the one showing. `None` writes nothing.
    fn header_title(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        None
    }
    fn toggle_action(&self) -> Box<dyn Action>;
    fn icon_label(&self, _window: &Window, _: &App) -> Option<String> {
        None
    }
    fn is_zoomed(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    /// Whether this panel wants the whole window: the centre, the docks, and
    /// the rail beside them.
    ///
    /// Not `is_zoomed`: that drives an overlay whose bookkeeping is keyed by
    /// `DockPosition`, which an own column shares with the tool dock beside it,
    /// and it draws inside the `Workspace` element -- so it could not cover the
    /// rail, which `MultiWorkspace` draws as its sibling.
    ///
    /// Read only, never written to, so a panel answering it cannot reach back
    /// into the workspace mid-update.
    fn fills_the_window(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    fn starts_open(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    fn set_zoomed(&mut self, _zoomed: bool, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn set_active(&mut self, _active: bool, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn pane(&self) -> Option<Entity<Pane>> {
        None
    }
    fn remote_id() -> Option<proto::PanelId> {
        None
    }
    fn activation_priority(&self) -> u32;
    fn enabled(&self, _cx: &App) -> bool {
        true
    }
    /// Which column of its own this panel asks for, if any.
    ///
    /// `None` -- the default -- puts the panel in the tool dock named by
    /// `position`. Anything else routes it to the workspace's column for that
    /// variant, where it never shares vertical space with a tool panel.
    fn own_column(&self) -> Option<DockColumn> {
        None
    }
}

pub trait PanelHandle: Send + Sync {
    fn panel_id(&self) -> EntityId;
    fn persistent_name(&self) -> &'static str;
    fn panel_key(&self) -> &'static str;
    fn position(&self, window: &Window, cx: &App) -> DockPosition;
    fn position_is_valid(&self, position: DockPosition, cx: &App) -> bool;
    fn set_position(&self, position: DockPosition, window: &mut Window, cx: &mut App);
    fn is_zoomed(&self, window: &Window, cx: &App) -> bool;
    fn fills_the_window(&self, window: &Window, cx: &App) -> bool;
    fn set_zoomed(&self, zoomed: bool, window: &mut Window, cx: &mut App);
    fn set_active(&self, active: bool, window: &mut Window, cx: &mut App);
    fn remote_id(&self) -> Option<proto::PanelId>;
    fn pane(&self, cx: &App) -> Option<Entity<Pane>>;
    fn default_size(&self, window: &Window, cx: &App) -> Pixels;
    fn min_size(&self, window: &Window, cx: &App) -> Option<Pixels>;
    fn initial_size_state(&self, window: &Window, cx: &App) -> PanelSizeState;
    fn size_state_changed(&self, window: &mut Window, cx: &mut App);
    fn supports_flexible_size(&self, cx: &App) -> bool;
    fn has_flexible_size(&self, window: &Window, cx: &App) -> bool;
    fn set_flexible_size(&self, flexible: bool, window: &mut Window, cx: &mut App);
    fn icon(&self, window: &Window, cx: &App) -> Option<ui::IconName>;
    fn icon_tooltip(&self, window: &Window, cx: &App) -> Option<&'static str>;
    fn header_title(&self, window: &Window, cx: &App) -> Option<&'static str>;
    fn toggle_action(&self, window: &Window, cx: &App) -> Box<dyn Action>;
    fn icon_label(&self, window: &Window, cx: &App) -> Option<String>;
    fn panel_focus_handle(&self, cx: &App) -> FocusHandle;
    fn to_any(&self) -> AnyView;
    fn activation_priority(&self, cx: &App) -> u32;
    fn enabled(&self, cx: &App) -> bool;
    fn own_column(&self, cx: &App) -> Option<DockColumn>;
    /// Cycles the panel to its next valid edge, wrapping at the end.
    ///
    /// Wrapping happens WITHIN the valid edges. The earlier form filtered the
    /// edges but then answered the end of the list with a literal
    /// `DockPosition::Left`, which is the right answer only because `Left`
    /// happens to be first: a panel whose only valid edge is `Right` was moved
    /// to an edge it had just refused, and `MoveFocusedPanelToNextPosition`
    /// carries a keybinding, so that was reachable. Indexing the valid list
    /// keeps the wrap for a panel that can move and leaves a one-edge panel
    /// exactly where it is.
    fn move_to_next_position(&self, window: &mut Window, cx: &mut App) {
        let current_position = self.position(window, cx);
        let valid: Vec<DockPosition> = [
            DockPosition::Left,
            DockPosition::Bottom,
            DockPosition::Right,
        ]
        .into_iter()
        .filter(|position| self.position_is_valid(*position, cx))
        .collect();

        let next_position = valid
            .iter()
            .position(|position| *position == current_position)
            .map(|index| valid[(index + 1) % valid.len()])
            .unwrap_or(current_position);

        self.set_position(next_position, window, cx);
    }
}

impl<T> PanelHandle for Entity<T>
where
    T: Panel,
{
    fn panel_id(&self) -> EntityId {
        Entity::entity_id(self)
    }

    fn persistent_name(&self) -> &'static str {
        T::persistent_name()
    }

    fn panel_key(&self) -> &'static str {
        T::panel_key()
    }

    fn position(&self, window: &Window, cx: &App) -> DockPosition {
        self.read(cx).position(window, cx)
    }

    fn position_is_valid(&self, position: DockPosition, cx: &App) -> bool {
        self.read(cx).position_is_valid(position)
    }

    fn set_position(&self, position: DockPosition, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.set_position(position, window, cx))
    }

    fn is_zoomed(&self, window: &Window, cx: &App) -> bool {
        self.read(cx).is_zoomed(window, cx)
    }

    fn fills_the_window(&self, window: &Window, cx: &App) -> bool {
        self.read(cx).fills_the_window(window, cx)
    }

    fn set_zoomed(&self, zoomed: bool, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.set_zoomed(zoomed, window, cx))
    }

    fn set_active(&self, active: bool, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.set_active(active, window, cx))
    }

    fn pane(&self, cx: &App) -> Option<Entity<Pane>> {
        self.read(cx).pane()
    }

    fn remote_id(&self) -> Option<PanelId> {
        T::remote_id()
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        self.read(cx).default_size(window, cx)
    }

    fn min_size(&self, window: &Window, cx: &App) -> Option<Pixels> {
        self.read(cx).min_size(window, cx)
    }

    fn initial_size_state(&self, window: &Window, cx: &App) -> PanelSizeState {
        self.read(cx).initial_size_state(window, cx)
    }

    fn size_state_changed(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.size_state_changed(window, cx))
    }

    fn supports_flexible_size(&self, cx: &App) -> bool {
        self.read(cx).supports_flexible_size()
    }

    fn has_flexible_size(&self, window: &Window, cx: &App) -> bool {
        self.read(cx).has_flexible_size(window, cx)
    }

    fn set_flexible_size(&self, flexible: bool, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.set_flexible_size(flexible, window, cx))
    }

    fn icon(&self, window: &Window, cx: &App) -> Option<ui::IconName> {
        self.read(cx).icon(window, cx)
    }

    fn icon_tooltip(&self, window: &Window, cx: &App) -> Option<&'static str> {
        self.read(cx).icon_tooltip(window, cx)
    }

    fn header_title(&self, window: &Window, cx: &App) -> Option<&'static str> {
        self.read(cx).header_title(window, cx)
    }

    fn toggle_action(&self, _: &Window, cx: &App) -> Box<dyn Action> {
        self.read(cx).toggle_action()
    }

    fn icon_label(&self, window: &Window, cx: &App) -> Option<String> {
        self.read(cx).icon_label(window, cx)
    }

    fn to_any(&self) -> AnyView {
        self.clone().into()
    }

    fn panel_focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }

    fn activation_priority(&self, cx: &App) -> u32 {
        self.read(cx).activation_priority()
    }

    fn enabled(&self, cx: &App) -> bool {
        self.read(cx).enabled(cx)
    }

    fn own_column(&self, cx: &App) -> Option<DockColumn> {
        self.read(cx).own_column()
    }
}

impl From<&dyn PanelHandle> for AnyView {
    fn from(val: &dyn PanelHandle) -> Self {
        val.to_any()
    }
}

/// A container with a fixed [`DockPosition`] adjacent to a certain widown edge.
/// Can contain multiple panels and show/hide itself with all contents.
pub struct Dock {
    position: DockPosition,
    panel_entries: Vec<PanelEntry>,
    /// The order the stacked sections are drawn in.
    ///
    /// Held apart from `panel_entries`, which stays in `activation_priority`
    /// order because the project rail and the status bar draw their buttons
    /// from it -- the user arranges the sections inside the dock, not the
    /// buttons outside it.
    ///
    /// Identities, not indices. `add_panel` and `remove_panel` shift entry
    /// indices, and an index list here would be the bug `PanelEntry::visible`
    /// warns about; an `EntityId` moves with nothing and cannot go stale.
    ///
    /// Holds *every* panel in the dock, not only the showing ones, so
    /// `show_panel` and `hide_panel_by_id` never have to touch it and a panel
    /// put away comes back where the user left it.
    stack_order: Vec<EntityId>,
    workspace: WeakEntity<Workspace>,
    is_open: bool,
    active_panel_index: Option<usize>,
    focus_handle: FocusHandle,
    focus_follows_mouse: FocusFollowsMouse,
    pub(crate) serialized_dock: Option<DockData>,
    /// The stack recorded for this dock, pushed in by the workspace.
    ///
    /// Handed over rather than fetched, for the same reason `serialized_dock`
    /// is: `restore_state` runs from `add_panel`, which itself runs inside a
    /// `Workspace` update, so reading the workspace back through its handle
    /// there aborts the process.
    pub(crate) serialized_stack: Option<DockStackState>,
    /// Which column this dock is, when its `DockPosition` alone cannot say.
    ///
    /// An own column carries a `DockPosition` so resizing knows which way it
    /// grows, and shares that position with the tool dock beside it. Storage
    /// keys, element id space and resize-handle routing all read this instead.
    column: DockColumn,
    resize_drag: HandleDrag,
    /// How the panels showing at once divide the dock's *length*.
    ///
    /// A second axis from `PanelEntry::size_state`, which measures the dock's
    /// *width* (one value for the whole dock, dragged at its outer edge). This
    /// one splits what is left between stacked panels — never confuse the two:
    /// writing a stack proportion through `resize_active_panel` would resize
    /// the dock instead.
    stack_flexes: Arc<Mutex<Vec<f32>>>,
    stack_bounding_boxes: Arc<Mutex<Vec<Option<Bounds<Pixels>>>>>,
    /// Which gap a section released right now would fall into, in drawn index
    /// space. Only ever set while a drag is in flight.
    stack_drop_gap: Option<usize>,
    /// The stack as last written down, so an unchanged one is not written again.
    ///
    /// `serialize_workspace` fires on every kind of workspace change, throttled
    /// to 200ms — including all through a divider drag. Without this each of
    /// those ticks cost a JSON encode and an `INSERT OR REPLACE` per dock,
    /// whether or not that dock's stack had moved at all.
    last_persisted_stack: Option<DockStackState>,
    zoom_layer_open: bool,
    modal_layer: Entity<ModalLayer>,
    _subscriptions: [Subscription; 2],
}

impl Focusable for Dock {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Which column of the window a dock is, as distinct from which side it is on.
///
/// `Tool` is one of the three ordinary docks, named by its `DockPosition`.
/// Every other variant is a column of its own drawn beside the centre group:
/// it still carries a `DockPosition` so resizing knows which way it grows, but
/// it shares that position with the tool dock on the same side. Anywhere the
/// two must be told apart -- storage keys, element id space, which resize
/// handle the pointer is on -- reads this rather than the position.
///
/// Adding a variant means giving it a distinct `stack_key` and a distinct
/// `stack_element_basis` offset; both are derived here so they cannot drift.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DockColumn {
    Tool,
    Database,
}

impl DockColumn {
    /// Whether this dock is a column of its own rather than one of the three
    /// tool docks. Chrome, position-following and panel migration all branch on
    /// this and never on the specific variant -- own columns behave alike.
    pub fn is_own_column(self) -> bool {
        !matches!(self, DockColumn::Tool)
    }

    /// What an own column's stack is recorded under. `None` for `Tool`, which
    /// keys by its position instead.
    fn storage_key(self) -> Option<&'static str> {
        match self {
            DockColumn::Tool => None,
            DockColumn::Database => Some("database"),
        }
    }

    /// Distinct slot in the stack element id space, past the three positions.
    /// `None` for `Tool`, which uses its position as the offset.
    fn element_basis_offset(self) -> Option<usize> {
        match self {
            DockColumn::Tool => None,
            DockColumn::Database => Some(DockPosition::COUNT),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DockPosition {
    Left,
    Bottom,
    Right,
}

impl From<settings::DockPosition> for DockPosition {
    fn from(value: settings::DockPosition) -> Self {
        match value {
            settings::DockPosition::Left => Self::Left,
            settings::DockPosition::Bottom => Self::Bottom,
            settings::DockPosition::Right => Self::Right,
        }
    }
}

impl Into<settings::DockPosition> for DockPosition {
    fn into(self) -> settings::DockPosition {
        match self {
            Self::Left => settings::DockPosition::Left,
            Self::Bottom => settings::DockPosition::Bottom,
            Self::Right => settings::DockPosition::Right,
        }
    }
}

impl DockPosition {
    /// How many positions there are, so a fourth dock can take an id space
    /// past all of them rather than sharing one. See `stack_element_basis`.
    const COUNT: usize = 3;

    /// Also the key a dock's stack is recorded under, so these strings are
    /// persisted: renaming one orphans what users had open.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Bottom => "Bottom",
            Self::Right => "Right",
        }
    }

    pub fn axis(&self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Horizontal,
            Self::Bottom => Axis::Vertical,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PanelSizeState {
    pub size: Option<Pixels>,
    #[serde(default)]
    pub flex: Option<f32>,
}

struct PanelEntry {
    panel: Arc<dyn PanelHandle>,
    size_state: PanelSizeState,
    /// Whether this panel is one of the ones the dock is showing.
    ///
    /// A dock shows exactly one at a time today, so exactly one entry carries
    /// this while the dock is open — a stack of several is what this flag is
    /// here to make possible.
    ///
    /// Deliberately a flag on the entry rather than a set of indices held by
    /// the dock: `add_panel` and `remove_panel` shift entry indices, and the
    /// fiddly `+= 1` / `-= 1` fixups that already exist for `active_panel_index`
    /// are exactly the bug this would multiply. A flag moves with the entry it
    /// belongs to and cannot go stale.
    visible: bool,
    _subscriptions: [Subscription; 3],
}

pub struct PanelButtons {
    dock: Entity<Dock>,
    _settings_subscription: Subscription,
}

pub(crate) const PANEL_SIZE_STATE_KEY: &str = "dock_panel_size";

/// Which panels a dock was showing, and how they divided it.
///
/// Kept in the key-value store beside the panel sizes rather than in a column
/// on `workspaces`: that table is read positionally (`impl Column for
/// DockData`), so a new column has to be threaded through every SELECT in the
/// right place or every field after it shifts, silently, on real user data. A
/// key that is simply absent on an older install reads as "no stack recorded"
/// and falls back to the single active panel — which is the behaviour wanted
/// anyway.
pub(crate) const DOCK_STACK_KEY: &str = "dock_stack";

/// Panels are recorded by `persistent_name`, the same handle the serialized
/// `active_panel` uses, so one that has since been removed from the app is
/// skipped on the way back in rather than shifting everything after it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DockStackState {
    pub showing: Vec<String>,
    #[serde(default)]
    pub flexes: Vec<f32>,
}

fn panel_uses_flexible_width(
    position: DockPosition,
    panel: &dyn PanelHandle,
    window: &Window,
    cx: &App,
) -> bool {
    position.axis() == Axis::Horizontal && panel.has_flexible_size(window, cx)
}

fn resize_panel_entry(
    position: DockPosition,
    entry: &mut PanelEntry,
    size: Option<Pixels>,
    flex: Option<f32>,
    window: &mut Window,
    cx: &mut App,
) -> (&'static str, PanelSizeState) {
    let size = size.map(|size| size.max(RESIZE_HANDLE_SIZE).round());
    let uses_flexible_width = panel_uses_flexible_width(position, entry.panel.as_ref(), window, cx);
    // The axis not in use is cleared, not merely left alone. A record now
    // outlives the workspace it was made in, so a pixel width written while
    // the panel was fixed would otherwise still be sitting there the day the
    // panel is fixed again -- in a dock that may well measure the other way.
    // Held together the two fields describe one drag, never two.
    if uses_flexible_width {
        entry.size_state.flex = flex;
        entry.size_state.size = None;
    } else {
        entry.size_state.size = size;
        entry.size_state.flex = None;
    }
    entry.panel.size_state_changed(window, cx);
    (entry.panel.panel_key(), entry.size_state)
}

impl Dock {
    pub fn new(
        position: DockPosition,
        modal_layer: Entity<ModalLayer>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let focus_handle = cx.focus_handle();
        let workspace = cx.entity();
        let dock = cx.new(|cx| {
            let focus_subscription =
                cx.on_focus(&focus_handle, window, |dock: &mut Dock, window, cx| {
                    if let Some(active_entry) = dock.active_panel_entry() {
                        active_entry.panel.panel_focus_handle(cx).focus(window, cx)
                    }
                });
            let zoom_subscription = cx.subscribe(&workspace, |dock, workspace, e: &Event, cx| {
                if matches!(e, Event::ZoomChanged) {
                    let is_zoomed = workspace.read(cx).zoomed.is_some();
                    dock.zoom_layer_open = is_zoomed;
                }
            });
            Self {
                position,
                workspace: workspace.downgrade(),
                panel_entries: Default::default(),
                stack_order: Default::default(),
                active_panel_index: None,
                serialized_stack: None,
                column: DockColumn::Tool,
                resize_drag: HandleDrag::default(),
                stack_flexes: Default::default(),
                stack_bounding_boxes: Default::default(),
                stack_drop_gap: None,
                last_persisted_stack: None,
                is_open: false,
                focus_handle: focus_handle.clone(),
                focus_follows_mouse: WorkspaceSettings::get_global(cx).focus_follows_mouse,
                _subscriptions: [focus_subscription, zoom_subscription],
                serialized_dock: None,
                zoom_layer_open: false,
                modal_layer,
            }
        });

        cx.on_focus_in(&focus_handle, window, {
            let dock = dock.downgrade();
            move |workspace, window, cx| {
                let Some(dock) = dock.upgrade() else {
                    return;
                };
                let Some(panel) = dock.read(cx).active_panel() else {
                    return;
                };
                if panel.is_zoomed(window, cx) {
                    workspace.zoomed = Some(panel.to_any().downgrade());
                    workspace.zoomed_position = Some(position);
                } else {
                    workspace.zoomed = None;
                    workspace.zoomed_position = None;
                }
                cx.emit(Event::ZoomChanged);
                workspace.dismiss_zoomed_items_to_reveal(Some(position), window, cx);
                workspace.update_active_view_for_followers(window, cx)
            }
        })
        .detach();

        cx.observe_in(&dock, window, move |workspace, dock, window, cx| {
            if dock.read(cx).is_open()
                && let Some(panel) = dock.read(cx).active_panel()
                && panel.is_zoomed(window, cx)
            {
                workspace.zoomed = Some(panel.to_any().downgrade());
                workspace.zoomed_position = Some(position);
                cx.emit(Event::ZoomChanged);
                return;
            }
            if workspace.zoomed_position == Some(position) {
                workspace.zoomed = None;
                workspace.zoomed_position = None;
                cx.emit(Event::ZoomChanged);
            }
        })
        .detach();

        dock
    }

    pub fn position(&self) -> DockPosition {
        self.position
    }

    /// Moves an own column to the other side of the editor.
    ///
    /// Only own columns move this way — the three ordinary docks are defined by
    /// their side and never change it, while these follow the rail. The side
    /// decides which edge carries the border and the resize handle, so it has
    /// to change with it rather than only at construction.
    pub fn set_own_column_position(&mut self, position: DockPosition, cx: &mut Context<Self>) {
        if !self.column.is_own_column() || self.position == position {
            return;
        }
        self.position = position;
        cx.notify();
    }

    pub fn is_open(&self) -> bool {
        self.is_open
    }

    fn resizable(&self, cx: &App) -> bool {
        !(self.zoom_layer_open || self.modal_layer.read(cx).has_active_modal())
    }

    pub fn panel<T: Panel>(&self) -> Option<Entity<T>> {
        self.panel_entries
            .iter()
            .find_map(|entry| entry.panel.to_any().downcast().ok())
    }

    pub fn panel_index_for_type<T: Panel>(&self) -> Option<usize> {
        self.panel_entries
            .iter()
            .position(|entry| entry.panel.to_any().downcast::<T>().is_ok())
    }

    pub fn panel_index_for_persistent_name(&self, ui_name: &str, _cx: &App) -> Option<usize> {
        self.panel_entries
            .iter()
            .position(|entry| entry.panel.persistent_name() == ui_name)
    }

    pub fn panel_index_for_proto_id(&self, panel_id: PanelId) -> Option<usize> {
        self.panel_entries
            .iter()
            .position(|entry| entry.panel.remote_id() == Some(panel_id))
    }

    pub fn panel_for_id(&self, panel_id: EntityId) -> Option<&Arc<dyn PanelHandle>> {
        self.panel_entries
            .iter()
            .find(|entry| entry.panel.panel_id() == panel_id)
            .map(|entry| &entry.panel)
    }

    pub fn first_enabled_panel_idx(&mut self, cx: &mut Context<Self>) -> anyhow::Result<usize> {
        self.panel_entries
            .iter()
            .position(|entry| entry.panel.enabled(cx))
            .with_context(|| {
                format!(
                    "Couldn't find any enabled panel for the {} dock.",
                    self.position.label()
                )
            })
    }

    fn active_panel_entry(&self) -> Option<&PanelEntry> {
        self.active_panel_index
            .and_then(|index| self.panel_entries.get(index))
    }

    pub fn active_panel_index(&self) -> Option<usize> {
        self.active_panel_index
    }

    /// The entry whose stored size decides how wide -- or, at the bottom, how
    /// tall -- the dock is.
    ///
    /// A dock is *one column* to the eye however it draws its panels, so it
    /// holds one extent. Taking that extent from whichever panel happens to be
    /// up is what made the column change width every time you switched -- the
    /// git panel defaulted to 360px and the branch panel beside it in the left
    /// dock to 280px, and a drag on the column's edge only ever wrote to the
    /// panel showing at the time. Two panels, two widths, one column: the
    /// width had to move. (Both default to 360 since 2026-09-12, so the left
    /// dock no longer demonstrates it -- any two panels with unequal defaults
    /// still would.)
    ///
    /// This held for a dock that stacks too, which is what took a while to
    /// see. A stack divides the column along the *other* axis -- `stack_flexes`
    /// says how the sections share its height -- so its sections were never
    /// describing their own width to begin with. Reading a width off the
    /// active section was reading the wrong axis, and it moved the column for
    /// the same reason a tab switch did.
    ///
    /// Entries are held in `activation_priority` order, so the first is the
    /// column's primary panel. It owns the extent and every other panel reads
    /// it.
    fn size_governing_index(&self) -> Option<usize> {
        (!self.panel_entries.is_empty()).then_some(0)
    }

    fn size_governing_entry(&self) -> Option<&PanelEntry> {
        self.size_governing_index()
            .and_then(|index| self.panel_entries.get(index))
    }

    /// The panel whose size, default size and flexibility describe the dock.
    ///
    /// For `render_dock`, which needs all three from the same place -- reading
    /// the width off one panel and the fixed-or-flexible mode off another would
    /// be a third way for the column to move.
    pub fn size_governing_panel(&self) -> Option<&Arc<dyn PanelHandle>> {
        self.size_governing_entry().map(|entry| &entry.panel)
    }

    pub fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open != self.is_open {
            self.is_open = open;
            if let Some(active_panel) = self.active_panel_entry() {
                active_panel.panel.set_active(open, window, cx);
            }

            cx.notify();
        }
    }

    pub fn set_panel_zoomed(
        &mut self,
        panel: &AnyView,
        zoomed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for entry in &mut self.panel_entries {
            if entry.panel.panel_id() == panel.entity_id() {
                if zoomed != entry.panel.is_zoomed(window, cx) {
                    entry.panel.set_zoomed(zoomed, window, cx);
                }
            } else if entry.panel.is_zoomed(window, cx) {
                entry.panel.set_zoomed(false, window, cx);
            }
        }

        self.workspace
            .update(cx, |workspace, cx| {
                workspace.serialize_workspace(window, cx);
            })
            .ok();
        cx.notify();
    }

    pub fn zoom_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for entry in &mut self.panel_entries {
            if entry.panel.is_zoomed(window, cx) {
                entry.panel.set_zoomed(false, window, cx);
            }
        }
    }

    pub(crate) fn add_panel<T: Panel>(
        &mut self,
        panel: Entity<T>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let subscriptions = [
            cx.observe(&panel, |_, _, cx| cx.notify()),
            cx.observe_global_in::<SettingsStore>(window, {
                let workspace = workspace.clone();
                let panel = panel.clone();

                move |this, window, cx| {
                    // An own column is the panel's home at either rail side:
                    // the column itself moves (`set_own_column_position`), so
                    // there is no dock to migrate to. Without this the panel is
                    // hauled into a tool dock the moment the rail flips, and
                    // whether that happens comes down to which of the two
                    // settings observers fires first.
                    if this.column.is_own_column() {
                        return;
                    }

                    let new_position = panel.read(cx).position(window, cx);
                    if new_position == this.position {
                        return;
                    }

                    let Ok(new_dock) = workspace.update(cx, |workspace, cx| {
                        if panel.is_zoomed(window, cx) {
                            workspace.zoomed_position = Some(new_position);
                        }
                        match new_position {
                            DockPosition::Left => &workspace.left_dock,
                            DockPosition::Bottom => &workspace.bottom_dock,
                            DockPosition::Right => &workspace.right_dock,
                        }
                        .clone()
                    }) else {
                        return;
                    };

                    let panel_id = Entity::entity_id(&panel);
                    let was_visible = this.is_open()
                        && this
                            .visible_panel()
                            .is_some_and(|active_panel| active_panel.panel_id() == panel_id);
                    let size_state = this
                        .panel_entries
                        .iter()
                        .find(|entry| entry.panel.panel_id() == panel_id)
                        .map(|entry| entry.size_state)
                        .unwrap_or_default();

                    let previous_axis = this.position.axis();
                    let next_axis = new_position.axis();
                    let size_state = if previous_axis == next_axis {
                        size_state
                    } else {
                        PanelSizeState::default()
                    };

                    if !this.remove_panel(&panel, window, cx) {
                        // Panel was already moved from this dock
                        return;
                    }

                    new_dock.update(cx, |new_dock, cx| {
                        let index =
                            new_dock.add_panel(panel.clone(), workspace.clone(), window, cx);
                        if let Some(added_panel) = new_dock.panel_for_id(panel_id).cloned() {
                            new_dock.set_panel_size_state(added_panel.as_ref(), size_state, cx);
                        }
                        if was_visible {
                            new_dock.set_open(true, window, cx);
                            new_dock.activate_panel(index, window, cx);
                        }
                    });

                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.serialize_workspace(window, cx);
                        })
                        .ok();
                }
            }),
            cx.subscribe_in(
                &panel,
                window,
                move |this, panel, event, window, cx| match event {
                    PanelEvent::ZoomIn => {
                        this.set_panel_zoomed(&panel.to_any(), true, window, cx);
                        if !PanelHandle::panel_focus_handle(panel, cx).contains_focused(window, cx)
                        {
                            window.focus(&panel.focus_handle(cx), cx);
                        }
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.zoomed = Some(panel.downgrade().into());
                                workspace.zoomed_position =
                                    Some(panel.read(cx).position(window, cx));
                                cx.emit(Event::ZoomChanged);
                            })
                            .ok();
                    }
                    PanelEvent::ZoomOut => {
                        this.set_panel_zoomed(&panel.to_any(), false, window, cx);
                        workspace
                            .update(cx, |workspace, cx| {
                                if workspace.zoomed_position == Some(this.position) {
                                    workspace.zoomed = None;
                                    workspace.zoomed_position = None;
                                    cx.emit(Event::ZoomChanged);
                                }
                                cx.notify();
                            })
                            .ok();
                    }
                    PanelEvent::Activate => {
                        if let Some(ix) = this
                            .panel_entries
                            .iter()
                            .position(|entry| entry.panel.panel_id() == Entity::entity_id(panel))
                        {
                            this.set_open(true, window, cx);
                            this.activate_panel(ix, window, cx);
                            window.focus(&panel.read(cx).focus_handle(cx), cx);
                        }
                    }
                    PanelEvent::Close => {
                        if this
                            .visible_panel()
                            .is_some_and(|p| p.panel_id() == Entity::entity_id(panel))
                        {
                            this.set_open(false, window, cx);
                        }
                    }
                },
            ),
        ];

        let index = match self
            .panel_entries
            .binary_search_by_key(&panel.read(cx).activation_priority(), |entry| {
                entry.panel.activation_priority(cx)
            }) {
            Ok(ix) => {
                if cfg!(debug_assertions) {
                    panic!(
                        "Panels `{}` and `{}` have the same activation priority. Each panel must have a unique priority so the status bar order is deterministic.",
                        T::panel_key(),
                        self.panel_entries[ix].panel.panel_key()
                    );
                }
                ix
            }
            Err(ix) => ix,
        };
        if let Some(active_index) = self.active_panel_index.as_mut()
            && *active_index >= index
        {
            *active_index += 1;
        }
        let size_state = panel.read(cx).initial_size_state(window, cx);

        self.panel_entries.insert(
            index,
            PanelEntry {
                panel: Arc::new(panel.clone()),
                size_state,
                // Added put away: `restore_state` and `starts_open` below are
                // what decide to show it -- and a restore that already found a
                // record now wins over `starts_open` unconditionally forcing
                // it open.
                visible: false,
                _subscriptions: subscriptions,
            },
        );
        // Slotted among its priority neighbours rather than appended: `zed::init`
        // registers panels in its own order and the insert above sorts them into
        // priority position, so appending would hand every user registration
        // order for a stack they never touched. Counted after that insert, so
        // "sits before `index`" is well defined.
        let slot = self
            .stack_order
            .iter()
            .filter(|id| {
                self.panel_entries
                    .iter()
                    .position(|entry| entry.panel.panel_id() == **id)
                    .is_some_and(|entry_index| entry_index < index)
            })
            .count();
        self.stack_order.insert(slot, Entity::entity_id(&panel));
        self.debug_assert_stack_order_matches_entries();

        // `restore_state` already reports whether it found a record; the value
        // was being discarded, so the panel below could force itself open on
        // top of a dock that had already restored the record's own choice.
        let restored = self.restore_state(window, cx);

        // "Starts open" means "when nothing else has said otherwise" -- a dock
        // with a record of its own has already said otherwise. Without this
        // gate, `activate_panel`'s exclusive `visible = ix == panel_ix` (below)
        // hides every entry a restore had just brought back, and because the
        // left dock stacks, that collapses the whole column to this one panel
        // rather than the one section `starts_open` is meant to open.
        //
        // This is a user-visible behaviour change, worth its own release note:
        // a panel the user had closed now stays closed across restarts, where
        // it previously reopened whenever `starts_open` was true.
        if !restored && panel.read(cx).starts_open(window, cx) {
            self.activate_panel(index, window, cx);
            self.set_open(true, window, cx);
        }

        cx.notify();
        index
    }

    pub fn restore_state(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(serialized) = self.serialized_dock.clone() {
            if let Some(active_panel) = serialized.active_panel.filter(|_| serialized.visible)
                && let Some(idx) = self.panel_index_for_persistent_name(active_panel.as_str(), cx)
            {
                self.activate_panel(idx, window, cx);
            }

            // Layered over the single active panel rather than replacing it: an
            // install from before stacks has no record here, and one whose
            // recorded panels have all been removed must still come back to the
            // panel above rather than to nothing.
            if serialized.visible
                && let Some(stack) = self.serialized_stack.clone()
            {
                self.apply_stack_state(&stack, window, cx);
            }

            if serialized.zoom
                && let Some(panel) = self.active_panel()
            {
                panel.set_zoomed(true, window, cx)
            }
            self.set_open(serialized.visible, window, cx);
            return true;
        }
        false
    }

    pub fn remove_panel<T: Panel>(
        &mut self,
        panel: &Entity<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(panel_ix) = self
            .panel_entries
            .iter()
            .position(|entry| entry.panel.panel_id() == Entity::entity_id(panel))
        {
            if let Some(active_panel_index) = self.active_panel_index.as_mut() {
                match panel_ix.cmp(active_panel_index) {
                    std::cmp::Ordering::Less => {
                        *active_panel_index -= 1;
                    }
                    std::cmp::Ordering::Equal => {
                        self.active_panel_index = None;
                        self.set_open(false, window, cx);
                    }
                    std::cmp::Ordering::Greater => {}
                }
            }

            let removed = self.panel_entries.remove(panel_ix).panel.panel_id();
            self.stack_order.retain(|id| *id != removed);
            self.debug_assert_stack_order_matches_entries();
            self.reset_stack_flexes();
            cx.notify();

            true
        } else {
            false
        }
    }

    pub fn panels_len(&self) -> usize {
        self.panel_entries.len()
    }

    /// The panels docked here, in the order they are shown. `panel_entries` is
    /// private to this module, so anything outside it that wants to draw its own
    /// list of panels — the project rail's panel switcher — goes through here.
    pub fn panels(&self) -> impl Iterator<Item = &Arc<dyn PanelHandle>> {
        self.panel_entries.iter().map(|entry| &entry.panel)
    }

    /// Shows `panel_ix` and puts every other panel in this dock away.
    ///
    /// One panel at a time is what a dock does today, and this is the single
    /// place that decides it — so it is also the single place a stack would
    /// later stop being exclusive.
    pub fn activate_panel(&mut self, panel_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if Some(panel_ix) != self.active_panel_index {
            if let Some(active_panel) = self.active_panel_entry() {
                active_panel.panel.set_active(false, window, cx);
            }

            self.active_panel_index = Some(panel_ix);
            for (ix, entry) in self.panel_entries.iter_mut().enumerate() {
                entry.visible = ix == panel_ix;
            }
            self.reset_stack_flexes();

            if let Some(active_panel) = self.active_panel_entry() {
                active_panel.panel.set_active(true, window, cx);
            }

            self.persist_stack(cx);
            cx.notify();
        }
    }

    pub fn visible_panel(&self) -> Option<&Arc<dyn PanelHandle>> {
        let entry = self.visible_entry()?;
        Some(&entry.panel)
    }

    pub fn active_panel(&self) -> Option<&Arc<dyn PanelHandle>> {
        let panel_entry = self.active_panel_entry()?;
        Some(&panel_entry.panel)
    }

    /// The panel the dock is drawing, if it is drawing one.
    ///
    /// Reads the entries' own `visible` flags rather than `active_panel_index`,
    /// so what renders and what is marked visible cannot disagree. While a dock
    /// shows one panel the two answers are the same panel; when a stack becomes
    /// possible this is the first of them, and callers wanting all of them want
    /// `visible_entries`.
    fn visible_entry(&self) -> Option<&PanelEntry> {
        self.visible_entries().next()
    }

    fn visible_entries(&self) -> impl Iterator<Item = &PanelEntry> {
        let is_open = self.is_open;
        self.panel_entries
            .iter()
            .filter(move |entry| is_open && entry.visible)
    }

    /// Every panel the dock is showing, in the order they are drawn.
    ///
    /// The point of it is that asking "is this panel up?" does not have to go
    /// through `active_panel_index`, which answers a different question.
    pub fn visible_panels(&self) -> impl Iterator<Item = &Arc<dyn PanelHandle>> {
        self.visible_entries().map(|entry| &entry.panel)
    }

    pub fn is_panel_visible(&self, panel_id: EntityId) -> bool {
        self.visible_panels()
            .any(|panel| panel.panel_id() == panel_id)
    }

    fn stacked_entries(&self) -> impl Iterator<Item = &PanelEntry> {
        let is_open = self.is_open;
        self.stack_order.iter().filter_map(move |id| {
            self.panel_entries
                .iter()
                .find(|entry| entry.panel.panel_id() == *id)
                .filter(|entry| is_open && entry.visible)
        })
    }

    /// Moves a showing section to `to_gap` in the drawn order, carrying its
    /// height share with it.
    ///
    /// Deliberately touches nothing but `stack_order` and `stack_flexes`. It
    /// does NOT move `panel_entries`, `active_panel_index` or any size state,
    /// and that is the whole reason the column cannot change width and the
    /// rail and status bar cannot change order when the user drags a section:
    /// all three read `panel_entries`, which stays in `activation_priority`
    /// order. Do not "tidy" any of that back in.
    ///
    /// Keyed by `EntityId` rather than by index for the reason written on
    /// `hide_panel_by_id`: the call arrives from a header drawn frames earlier.
    ///
    /// Returns whether anything actually moved, so a drop on a section's own
    /// edge can be told from a real move.
    pub fn move_stacked_panel(
        &mut self,
        panel_id: EntityId,
        to_gap: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let drawn: Vec<EntityId> = self
            .stacked_entries()
            .map(|entry| entry.panel.panel_id())
            .collect();
        let Some(from) = drawn.iter().position(|id| *id == panel_id) else {
            return false;
        };
        // The gaps either side of a section both name where it already is.
        if to_gap == from || to_gap == from + 1 {
            return false;
        }
        // Removing before inserting shifts everything after it down by one, so
        // a gap below the section it came from names a lower index -- the same
        // rule as `Sidebar::drop_project_at_gap`.
        let to = if from < to_gap {
            to_gap.saturating_sub(1)
        } else {
            to_gap
        };

        // Which section the moved one should come to rest before, named by
        // identity: `stack_order` holds the hidden panels too, so a drawn index
        // is not an absolute one. `to_gap` indexes `drawn`, which is the order
        // BEFORE the removal below -- mixing it with the post-removal `to` is
        // what silently turned every downward drag into a one-slot-short move.
        //
        // `None` is the gap past the last section, the one no section index can
        // name; it becomes an append after whichever section is last.
        let anchor = drawn.get(to_gap).copied();

        self.stack_order.retain(|id| *id != panel_id);
        // Resolved AFTER the removal, so there is no shift to correct for.
        let insert_at = match anchor {
            Some(anchor) => self
                .stack_order
                .iter()
                .position(|id| *id == anchor)
                .unwrap_or(self.stack_order.len()),
            None => drawn
                .last()
                .and_then(|last| self.stack_order.iter().position(|id| id == last))
                .map_or(self.stack_order.len(), |last| last + 1),
        };
        self.stack_order
            .insert(insert_at.min(self.stack_order.len()), panel_id);

        // Permuted, never rebuilt: `PaneAxisElement::prepaint` indexes
        // `flexes[ix]` raw and asserts its length against the child count, so a
        // length change is an out-of-bounds in release, not just in debug.
        // `remove` + `insert` preserves both the length and the sum, and the
        // dragged section keeps the height the user gave it.
        {
            let mut flexes = self.stack_flexes.lock();
            // Asserted rather than guarded: skipping the permutation would leave
            // the shares describing the order the sections used to be in, which
            // is the very desync the paragraph above says cannot happen.
            debug_assert_eq!(
                flexes.len(),
                drawn.len(),
                "stack_flexes must hold one share per showing section"
            );
            if from < flexes.len() && to < flexes.len() {
                let share = flexes.remove(from);
                flexes.insert(to, share);
            }
        }
        self.debug_assert_stack_order_matches_entries();

        self.persist_stack(cx);
        cx.notify();
        true
    }

    /// Every panel the dock is showing, in the order the user arranged them.
    ///
    /// The same set as `visible_panels`, walked in `stack_order` instead of in
    /// `activation_priority` order. Only the stacked sections read this: the
    /// rail and the status bar draw from `panels()` so their buttons keep a
    /// fixed order, which is what the user asked for.
    ///
    /// A `find` per id makes this O(n^2), left as a linear scan deliberately --
    /// panels per dock are single digits, and the stack branch already collects
    /// a `Vec` per frame.
    pub fn stacked_panels(&self) -> impl Iterator<Item = &Arc<dyn PanelHandle>> {
        self.stacked_entries().map(|entry| &entry.panel)
    }

    /// Whether this dock shows one panel at a time.
    ///
    /// A dock that draws a header draws a *switcher*: its buttons are a tab
    /// strip, and a tab strip means one tab. A dock without a header has no way
    /// to switch, so there stacking is the only route to a second panel and the
    /// stack stays. That is the whole of the rule, and it is asked in one place
    /// — `show_panel` — so every route in (button, keybinding, palette,
    /// `open_panel`) lands on the same answer. Two routes disagreeing is exactly
    /// the defect this replaced: the header's own two buttons behaved
    /// differently, one taking the column and one splitting it.
    pub fn takes_turns(&self) -> bool {
        dock_header_draws_panel(self.position)
    }

    /// Brings a panel up: alone in a dock that takes turns, alongside whatever
    /// is already there in one that stacks.
    ///
    /// The counterpart to `activate_panel`, which is always exclusive.
    pub fn show_panel(&mut self, panel_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if panel_ix >= self.panel_entries.len() {
            return;
        }
        let mut displaced_any = false;
        if self.takes_turns() {
            // Collected first: `set_active` reaches back into the app and cannot
            // run while the entries are borrowed.
            let displaced: Vec<usize> = self
                .panel_entries
                .iter()
                .enumerate()
                .filter(|(ix, entry)| *ix != panel_ix && entry.visible)
                .map(|(ix, _)| ix)
                .collect();
            displaced_any = !displaced.is_empty();
            for ix in displaced {
                self.panel_entries[ix].visible = false;
                let panel = self.panel_entries[ix].panel.clone();
                panel.set_active(false, window, cx);
            }
        }
        let Some(entry) = self.panel_entries.get_mut(panel_ix) else {
            return;
        };
        // The flag outlives a closed dock, so a panel can be marked showing
        // while nothing is drawn. Asking for it again then means "open the dock
        // back onto it", not "nothing to do".
        let was_showing = entry.visible;
        entry.visible = true;
        // Displacing a neighbour matters even when this panel was already up: the
        // flexes still describe a split column, and the survivor would keep half
        // the height with nothing beside it.
        if !was_showing || displaced_any {
            self.reset_stack_flexes();
        }
        self.active_panel_index = Some(panel_ix);
        if !was_showing && let Some(entry) = self.panel_entries.get(panel_ix) {
            entry.panel.set_active(true, window, cx);
        }
        self.set_open(true, window, cx);
        self.persist_stack(cx);
        cx.notify();
    }

    /// Takes a panel out of the stack, closing the dock if it was the last.
    ///
    /// Keyed by id rather than index because indices shift under `add_panel`
    /// and `remove_panel`, and this is reached from a click on a header drawn
    /// some frames earlier.
    pub fn hide_panel_by_id(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel_ix) = self
            .panel_entries
            .iter()
            .position(|entry| entry.panel.panel_id() == panel_id)
        else {
            return;
        };
        let Some(entry) = self.panel_entries.get_mut(panel_ix) else {
            return;
        };
        if !entry.visible {
            return;
        }
        entry.visible = false;
        self.reset_stack_flexes();
        if let Some(entry) = self.panel_entries.get(panel_ix) {
            entry.panel.set_active(false, window, cx);
        }

        // Whatever is left takes over as the focused one; nothing left means
        // the dock has no reason to hold width.
        //
        // Asked of the stack alone. Folding `is_open` into the predicate — as
        // this did — makes a closed dock report nothing remaining however many
        // panels are still flagged, so hiding one through `close_panel` cleared
        // `active_panel_index` outright and the dock reopened onto a stack with
        // no active panel in it.
        let remaining = self.panel_entries.iter().position(|entry| entry.visible);
        self.active_panel_index = remaining;
        if remaining.is_none() {
            self.set_open(false, window, cx);
        }
        self.persist_stack(cx);
        cx.notify();
    }

    /// Shares the dock's length evenly whenever the stack gains or loses a
    /// panel. `PaneAxis::insert_pane` does the same on a split — a stack that
    /// silently kept a departed panel's share would leave a gap.
    /// `stack_order` must stay a permutation of `panel_entries`' ids.
    ///
    /// Called directly from every site that writes `stack_order`, rather than
    /// relying on `reset_stack_flexes` to catch it: two of the four write sites
    /// do not reach that function on their normal path -- `add_panel` only does
    /// when a later show happens to run it, and `apply_stack_state` only does
    /// when the recorded flexes fail validation, which is the uncommon case. An
    /// assertion that is skipped on the path that matters in production is not
    /// an assertion.
    fn debug_assert_stack_order_matches_entries(&self) {
        #[cfg(debug_assertions)]
        {
            let mut ordered: Vec<EntityId> = self.stack_order.clone();
            let mut entries: Vec<EntityId> = self
                .panel_entries
                .iter()
                .map(|entry| entry.panel.panel_id())
                .collect();
            ordered.sort();
            entries.sort();
            debug_assert_eq!(
                ordered, entries,
                "stack_order must stay a permutation of panel_entries"
            );
        }
    }

    fn reset_stack_flexes(&mut self) {
        self.debug_assert_stack_order_matches_entries();

        let showing = self.panel_entries.iter().filter(|e| e.visible).count();
        *self.stack_flexes.lock() = vec![1.; showing];
    }

    /// Writes the stack down so a restart comes back to it.
    ///
    /// Deferred rather than written inline: this runs from the middle of the
    /// dock's own update, and the workspace is what holds the key-value store.
    /// `resize_active_panel` persists the other axis the same way.
    fn persist_stack(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.stack_state_if_changed() else {
            return;
        };
        let workspace = self.workspace.clone();
        let key = self.stack_key();
        cx.defer(move |cx| {
            if let Some(workspace) = workspace.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    workspace.persist_dock_stack(key, state, cx);
                });
            }
        });
    }

    /// Marks this dock as a column of its own rather than a tool dock.
    ///
    /// Set once, at construction, by the workspace that owns it.
    pub fn mark_as_own_column(&mut self, column: DockColumn) {
        self.column = column;
    }

    /// Which column this dock is. `DockColumn::Tool` for the three ordinary
    /// docks, which are told apart by their position alone.
    pub fn column(&self) -> DockColumn {
        self.column
    }

    /// Where this dock's stack puts its element ids.
    ///
    /// Keyed the same way `stack_key` is, and for the same reason: an own
    /// column shares a `DockPosition` with the dock beside it, so a basis of
    /// `BASIS + position` had the two drawing their handles into one id space.
    /// Out of reach today — the columns hold a single panel, so they never draw
    /// a stack — but the collision would land silently the day one holds two.
    pub(crate) fn stack_element_basis(&self) -> usize {
        let offset = self
            .column
            .element_basis_offset()
            .unwrap_or(self.position as usize);
        STACK_ELEMENT_BASIS + offset
    }

    /// What this dock's stack is recorded under.
    ///
    /// NOT the position: an own column shares a `DockPosition` with whichever
    /// side dock it stands next to, so keying by position would have the two
    /// writing over each other -- an own column, usually empty, blanking the
    /// record of a dock that had panels in it.
    pub fn stack_key(&self) -> &'static str {
        self.column
            .storage_key()
            .unwrap_or_else(|| self.position.label())
    }

    /// The proportions the stack's dividers write into.
    ///
    /// The very handle `render_stack` gives `pane_axis`, so a test can move a
    /// divider the way a drag does. That matters because a drag is the one
    /// change that reaches nothing but the serialize pass — every other one
    /// goes through `persist_stack` on its way past.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stack_flexes(&self) -> Arc<Mutex<Vec<f32>>> {
        self.stack_flexes.clone()
    }

    /// The stack, but only if it differs from the one last written down.
    ///
    /// Both writers go through here — the dock itself when panels come and go,
    /// and `serialize_workspace` when a divider moves — so neither can rewrite
    /// what the other has just stored.
    pub fn stack_state_if_changed(&mut self) -> Option<DockStackState> {
        let state = self.stack_state();
        if self.last_persisted_stack.as_ref() == Some(&state) {
            return None;
        }
        self.last_persisted_stack = Some(state.clone());
        Some(state)
    }

    /// What this dock is showing, in a form that survives a restart.
    ///
    /// `showing` carries the ORDER as well as the membership -- the order the
    /// user arranged, not `activation_priority`. `flexes` is indexed by drawn
    /// position, so the two have to be written from the same walk or a restart
    /// hands each section the height of whichever one used to sit there.
    pub fn stack_state(&self) -> DockStackState {
        DockStackState {
            showing: self
                .stacked_entries()
                .map(|entry| entry.panel.persistent_name().to_string())
                .collect(),
            flexes: self.stack_flexes.lock().clone(),
        }
    }

    /// Puts back a stack recorded by `stack_state`, in the order it was recorded.
    ///
    /// The order matters as much as the membership: `flexes` are indexed by
    /// drawn position, so restoring the sections in a different order than they
    /// were written in gives each one the height of whichever section used to
    /// occupy its slot.
    ///
    /// Panels named in the record but no longer in this dock are skipped, and a
    /// record naming none of them leaves the dock untouched for `restore_state`
    /// to handle the old way — an install that predates stacks, or a dock whose
    /// panels have all been removed, must not end up showing nothing.
    pub fn apply_stack_state(
        &mut self,
        state: &DockStackState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // `persistent_name` names a panel *type*, so a record can only ever
        // resolve to distinct entries — but it arrives from disk, and a
        // repeated name would otherwise yield an index twice and leave the
        // proportions describing more sections than there are.
        let mut indices: Vec<usize> = Vec::with_capacity(state.showing.len());
        for name in &state.showing {
            if let Some(ix) = self
                .panel_entries
                .iter()
                .position(|entry| entry.panel.persistent_name() == name)
                && !indices.contains(&ix)
            {
                indices.push(ix);
            }
        }
        if indices.is_empty() {
            return false;
        }
        // A dock that takes turns shows one panel, and a record written before it
        // did — or by hand — must not be the way a stack comes back. Restoring
        // two here would put the split back on the next launch, with nothing the
        // user did to explain it.
        if self.takes_turns() {
            indices.truncate(1);
        }

        // The record's order IS the drawn order, so putting the sections back
        // in it is what makes `state.flexes` -- indexed by drawn position --
        // land on the sections it was recorded against. The named panels first,
        // in record order, then everything else in `panel_entries` order, so
        // every panel still appears exactly once and Phase 1's permutation
        // invariant holds.
        let mut restored: Vec<EntityId> = indices
            .iter()
            .filter_map(|ix| self.panel_entries.get(*ix))
            .map(|entry| entry.panel.panel_id())
            .collect();
        for entry in self.panel_entries.iter() {
            let id = entry.panel.panel_id();
            if !restored.contains(&id) {
                restored.push(id);
            }
        }
        self.stack_order = restored;
        self.debug_assert_stack_order_matches_entries();

        for (ix, entry) in self.panel_entries.iter_mut().enumerate() {
            entry.visible = indices.contains(&ix);
        }
        self.active_panel_index = indices.first().copied();

        // Only honour recorded proportions that still describe this many
        // sections; `pane_axis` asserts the two agree, so a stale record has to
        // fall back to an even share rather than reach layout.
        //
        // Each share is checked as well as the sum: these arrive from the
        // key-value store, and `[3.0, -1.0]` sums to exactly the section count
        // while asking layout for a negative height. The sum alone says nothing
        // about the parts.
        if state.flexes.len() == indices.len()
            && state
                .flexes
                .iter()
                .all(|flex| flex.is_finite() && *flex > 0.)
            && (state.flexes.iter().sum::<f32>() - indices.len() as f32).abs() < 0.001
        {
            *self.stack_flexes.lock() = state.flexes.clone();
        } else {
            self.reset_stack_flexes();
        }

        for ix in &indices {
            if let Some(entry) = self.panel_entries.get(*ix) {
                entry.panel.set_active(true, window, cx);
            }
        }
        cx.notify();
        true
    }

    pub fn zoomed_panel(&self, window: &Window, cx: &App) -> Option<Arc<dyn PanelHandle>> {
        let entry = self.visible_entry()?;
        if entry.panel.is_zoomed(window, cx) {
            Some(entry.panel.clone())
        } else {
            None
        }
    }

    pub fn active_panel_size(&self) -> Option<PanelSizeState> {
        if self.is_open {
            self.size_governing_entry().map(|entry| entry.size_state)
        } else {
            None
        }
    }

    pub fn stored_panel_size(
        &self,
        panel: &dyn PanelHandle,
        window: &Window,
        cx: &App,
    ) -> Option<Pixels> {
        self.panel_entries
            .iter()
            .find(|entry| entry.panel.panel_id() == panel.panel_id())
            .map(|entry| {
                entry
                    .size_state
                    .size
                    .unwrap_or_else(|| entry.panel.default_size(window, cx))
            })
    }

    pub fn stored_panel_size_state(&self, panel: &dyn PanelHandle) -> Option<PanelSizeState> {
        self.panel_entries
            .iter()
            .find(|entry| entry.panel.panel_id() == panel.panel_id())
            .map(|entry| entry.size_state)
    }

    pub fn stored_active_panel_size(&self, window: &Window, cx: &App) -> Option<Pixels> {
        if self.is_open {
            self.size_governing_entry().map(|entry| {
                entry
                    .size_state
                    .size
                    .unwrap_or_else(|| entry.panel.default_size(window, cx))
            })
        } else {
            None
        }
    }

    pub fn set_panel_size_state(
        &mut self,
        panel: &dyn PanelHandle,
        size_state: PanelSizeState,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(entry) = self
            .panel_entries
            .iter_mut()
            .find(|entry| entry.panel.panel_id() == panel.panel_id())
        {
            entry.size_state = size_state;
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn toggle_panel_flexible_size(
        &mut self,
        panel: &dyn PanelHandle,
        current_size: Option<Pixels>,
        current_flex: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .panel_entries
            .iter_mut()
            .find(|entry| entry.panel.panel_id() == panel.panel_id())
        else {
            return;
        };
        let currently_flexible = entry.panel.has_flexible_size(window, cx);
        if currently_flexible {
            entry.size_state.size = current_size;
        } else {
            entry.size_state.flex = current_flex;
        }
        let panel_key = entry.panel.panel_key();
        let size_state = entry.size_state;
        let workspace = self.workspace.clone();
        entry
            .panel
            .set_flexible_size(!currently_flexible, window, cx);
        entry.panel.size_state_changed(window, cx);
        cx.defer(move |cx| {
            if let Some(workspace) = workspace.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    workspace.persist_panel_size_state(panel_key, size_state, cx);
                });
            }
        });
        cx.notify();
    }

    pub fn resize_active_panel(
        &mut self,
        size: Option<Pixels>,
        flex: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The governing entry, not the active one: in a dock that takes turns
        // the column has a single width, and writing a drag to whichever tab
        // was up meant the next tab ignored it.
        if let Some(index) = self.size_governing_index()
            && let Some(entry) = self.panel_entries.get_mut(index)
        {
            let (panel_key, size_state) =
                resize_panel_entry(self.position, entry, size, flex, window, cx);

            let workspace = self.workspace.clone();
            cx.defer(move |cx| {
                if let Some(workspace) = workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.persist_panel_size_state(panel_key, size_state, cx);
                    });
                }
            });
            cx.notify();
        }
    }

    pub fn resize_all_panels(
        &mut self,
        size: Option<Pixels>,
        flex: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_panel_index) = self.active_panel_index else {
            return;
        };

        let active_panel_uses_flexible_width = {
            let Some(active_entry) = self.panel_entries.get(active_panel_index) else {
                return;
            };
            panel_uses_flexible_width(self.position, active_entry.panel.as_ref(), window, cx)
        };
        // The mode filter keeps a drag off panels that measure the other way.
        // The governing entry is exempt from it: that is the one the column's
        // extent is read back from, so leaving it out means a drag that moves
        // nothing at all -- the very complaint this sizing works to remove.
        // Including it is safe because `resize_panel_entry` picks fixed or
        // flexible from the entry's own mode, never from the active panel's.
        let governing_index = self.size_governing_index();
        let mut size_states_to_persist = Vec::new();
        for (index, entry) in self.panel_entries.iter_mut().enumerate() {
            let matches_active_mode =
                panel_uses_flexible_width(self.position, entry.panel.as_ref(), window, cx)
                    == active_panel_uses_flexible_width;
            if matches_active_mode || Some(index) == governing_index {
                size_states_to_persist.push(resize_panel_entry(
                    self.position,
                    entry,
                    size,
                    flex,
                    window,
                    cx,
                ));
            }
        }

        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            if let Some(workspace) = workspace.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    for (panel_key, size_state) in size_states_to_persist {
                        workspace.persist_panel_size_state(panel_key, size_state, cx);
                    }
                });
            }
        });

        cx.notify();
    }

    pub fn toggle_action(&self) -> Box<dyn Action> {
        match self.position {
            DockPosition::Left => crate::ToggleLeftDock.boxed_clone(),
            DockPosition::Bottom => crate::ToggleBottomDock.boxed_clone(),
            DockPosition::Right => crate::ToggleRightDock.boxed_clone(),
        }
    }

    fn dispatch_context() -> KeyContext {
        let mut dispatch_context = KeyContext::new_with_defaults();
        dispatch_context.add("Dock");

        dispatch_context
    }

    pub fn clamp_panel_size(&mut self, max_size: Pixels, window: &Window, cx: &mut App) {
        let max_size = (max_size - RESIZE_HANDLE_SIZE).abs();
        for entry in &mut self.panel_entries {
            let use_flexible = entry.panel.has_flexible_size(window, cx);
            if use_flexible {
                continue;
            }

            let size = entry
                .size_state
                .size
                .unwrap_or_else(|| entry.panel.default_size(window, cx));
            if size > max_size {
                entry.size_state.size = Some(max_size.max(RESIZE_HANDLE_SIZE));
            }
        }
    }

    /// Draws whatever the dock is showing: one panel, or a stack of them.
    ///
    /// A single panel is drawn exactly as it always was — no header, no axis
    /// element — so the case every dock is in most of the time pays nothing
    /// for the case that is new.
    fn render_showing(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Counted before collecting, so the one-panel case — which is every
        // dock nearly all of the time — really does pay nothing for the case
        // that is new. Collecting first meant a `Vec` and an `Arc` clone per
        // dock per frame to reach a branch that wanted neither.
        let (first, has_more) = {
            let mut showing = self.visible_panels();
            let first = showing.next().cloned();
            (first, showing.next().is_some())
        };
        match first {
            Some(only) if !has_more => only
                .to_any()
                .cached(StyleRefinement::default().v_flex().size_full())
                .into_any_element(),
            Some(_) => {
                let showing: Vec<Arc<dyn PanelHandle>> = self.stacked_panels().cloned().collect();
                self.render_stack(showing, window, cx)
            }
            None => div().into_any_element(),
        }
    }

    fn render_stack(
        &mut self,
        showing: Vec<Arc<dyn PanelHandle>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if showing.is_empty() {
            return div().into_any_element();
        }

        // Panels stack across the dock's own extent: a side dock is a column,
        // the bottom dock a row.
        let axis = match self.position.axis() {
            Axis::Horizontal => Axis::Vertical,
            Axis::Vertical => Axis::Horizontal,
        };

        let showing_count = showing.len();
        let children: Vec<AnyElement> = showing
            .iter()
            .enumerate()
            .map(|(ix, panel)| self.render_stacked_panel(ix, showing_count, panel, window, cx))
            .collect();

        let stack = pane_axis(
            axis,
            self.stack_element_basis(),
            self.stack_flexes.clone(),
            self.stack_bounding_boxes.clone(),
            self.workspace.clone(),
        )
        // Every child reports as not-a-leaf-pane, which is what switches off
        // the inactive-pane dimming and the active-pane border. Those speak
        // about editor panes; fading whichever panel is unfocused would be a
        // surprise nobody asked this dock for.
        .with_is_leaf_pane_mask(vec![false; children.len()])
        .children(children);

        // Wrapped rather than handled on `pane_axis` itself, which takes no
        // event handlers -- and the wrapper must stay a plain full-size box so
        // the stack still measures against the dock rather than against it.
        div()
            .size_full()
            // Only ever *clears*, never claims -- every header claims solely
            // while the pointer is inside its own bounds, and those do not
            // overlap, so the order these fire in stops mattering. Same rule as
            // `rail.rs`.
            .on_drag_move(cx.listener(
                |dock, event: &gpui::DragMoveEvent<stack_drag::DraggedPanel>, _window, cx| {
                    if !event.bounds.contains(&event.event.position) {
                        dock.set_stack_drop_gap(None, cx);
                    }
                },
            ))
            .child(stack)
            .into_any_element()
    }

    /// One panel in a stack: a header naming it, then the panel.
    ///
    /// The header exists only here. A dock showing one panel has the rail or
    /// the status bar to say which it is, but a stack has to name its own
    /// sections and give each a way out.
    fn render_stacked_panel(
        &self,
        ix: usize,
        showing_count: usize,
        panel: &Arc<dyn PanelHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel_id = panel.panel_id();
        let colors = cx.theme().colors();

        let section = v_flex()
            .id(("dock-stacked-panel", panel_id))
            // Keyed by position in the stack rather than by name: two panels of
            // one kind can stack, and a test asserting how they divide the dock
            // is asking about first and second, not about which is which.
            .debug_selector(move || format!("dock-stacked-panel:{ix}"))
            .size_full()
            // The drop indicator is absolutely positioned inside the section, so
            // the section has to be the thing it positions against.
            .relative()
            .bg(colors.panel_background)
            .child(self.render_stack_section_header(ix, panel, window, cx))
            // `flex_1` with a floor of zero in a column, so the panel sizes
            // against a definite height instead of running past the header.
            .child(
                div().flex_1().min_h_0().child(
                    panel
                        .to_any()
                        .cached(StyleRefinement::default().v_flex().size_full()),
                ),
            );

        // The whole section accepts the drop, not just the header strip -- see
        // `with_stack_drop_target`.
        self.with_stack_drop_target(ix, showing_count, section, cx)
            .into_any_element()
    }

    /// The dock's own panels, named in a strip along its top edge.
    ///
    /// Only the column facing the rail draws one -- see `dock_header_draws_panel`
    /// for why that column and no other. These are the status bar's buttons,
    /// moved rather than reimplemented: `DockButton` builds both, so the menu
    /// that re-docks a panel and switches it between flexible and fixed width
    /// comes along with them. Nothing about them changes except that they now
    /// stand on top of what they open instead of a window's width away from it.
    fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !dock_header_draws_panel(self.position) {
            return None;
        }
        // An own column has affordances of its own beside the rail; it is not the
        // tool column this rule is about. Enforced here rather than left to the
        // fact that no own column contributes an icon today.
        if self.column.is_own_column() {
            return None;
        }

        // The handle, for the menu's deferred closures only. Never read back --
        // this dock is leased for the duration of its own render.
        let dock_entity = cx.entity();
        // Left to right in registration order. `PanelButtons` reverses this for
        // the right dock so its buttons read inward from the window edge; a strip
        // that starts at the panel's own left edge has nothing to read inward
        // from.
        let buttons: Vec<AnyElement> = self
            .panel_entries
            .iter()
            .filter_map(|entry| {
                Some(
                    DockButton::for_entry(
                        self,
                        &dock_entity,
                        entry,
                        PanelButtonPlacement::DockHeader,
                        window,
                        cx,
                    )?
                    .render(window, cx),
                )
            })
            .collect();

        // No strip at all rather than an empty one: an empty header still costs
        // its padding and its border, which reads as a stray rule above the
        // panel.
        if buttons.is_empty() {
            return None;
        }

        let title = self
            .visible_entry()
            .and_then(|entry| entry.panel.header_title(window, cx));

        Some(
            h_flex()
                .id("dock-header")
                .debug_selector(|| "dock-header".into())
                .flex_none()
                .w_full()
                .h(Tab::container_height(cx))
                .px_1()
                .gap_1()
                // A dock narrower than its own buttons clips them rather than
                // pushing the panel below out of the card.
                .overflow_x_hidden()
                .border_b_1()
                .border_color(cx.theme().colors().border)
                .children(buttons)
                .children(title.map(|title| {
                    div()
                        .id("dock-header-title")
                        .debug_selector(|| "dock-header-title".into())
                        .flex_none()
                        .ml_auto()
                        .px_2()
                        .child(Label::panel_title(title))
                }))
                .into_any_element(),
        )
    }

    /// The width this project last recorded for a panel.
    ///
    /// The record every read starts from, and the only one that separates one
    /// project from another. `key` comes from
    /// [`Workspace::project_panel_size_key`], the single place the shape is
    /// decided, so a read and the write that follows it cannot disagree about
    /// which project they mean.
    pub(crate) fn load_project_size_state(key: &str, cx: &App) -> Option<PanelSizeState> {
        Self::read_size_state(PROJECT_PANEL_SIZE_STATE_KEY, key, cx)
    }

    /// The width a project with no record of its own starts at.
    ///
    /// One row per panel, shared by every project. It is still written on every
    /// drag, so a project opened for the first time begins at the width last
    /// chosen rather than at one frozen on the day records became per-project.
    /// Once that project has dragged a dock itself, its own record answers and
    /// this one stops mattering to it.
    pub(crate) fn load_persisted_size_state(
        panel_key: &'static str,
        cx: &App,
    ) -> Option<PanelSizeState> {
        Self::read_size_state(PANEL_SIZE_STATE_KEY, panel_key, cx)
    }

    /// The width a workspace of its own recorded, from before records were
    /// shared.
    ///
    /// Only ever read as a fallback, and only until this project has a record.
    /// Two workspaces opening together can both find it absent and both write,
    /// and the one that lands last is the width that project then gets -- the
    /// write is a background task, so this is settled by completion order
    /// rather than by which window opened first. A one-off wrong starting
    /// width, correctable by one drag; not worth a compare-and-swap the
    /// key-value store does not have.
    ///
    /// Left in place rather than deleted, unlike `load_legacy_panel_size`: the
    /// rows are bounded and frozen, and a build from before this change still
    /// reads them.
    pub(crate) fn load_workspace_scoped_size_state(
        workspace: &Workspace,
        panel_key: &'static str,
        cx: &App,
    ) -> Option<PanelSizeState> {
        let workspace_id = workspace
            .database_id()
            .map(|id| i64::from(id).to_string())
            .or(workspace.session_id())?;
        Self::read_size_state(
            PANEL_SIZE_STATE_KEY,
            &format!("{workspace_id}:{panel_key}"),
            cx,
        )
    }

    fn read_size_state(namespace: &str, key: &str, cx: &App) -> Option<PanelSizeState> {
        let kvp = KeyValueStore::global(cx);
        let scope = kvp.scoped(namespace);
        scope
            .read(key)
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str::<PanelSizeState>(&json).log_err())
    }
}

impl Dock {
    /// The strip on the dock's inner edge that resizes it, or `None` while
    /// there is nothing open to resize.
    ///
    /// Drawn by the workspace beside the dock rather than by the dock itself,
    /// and in line rather than `deferred`. The right and bottom strips straddle
    /// the seam, so they have to escape the dock's clip; `deferred` did that by
    /// painting them after everything else in the window -- over the floating
    /// window, the zoomed pane and the notifications too, and taking their
    /// presses. Next to the dock's clipped box a strip escapes the clip and
    /// still paints in the dock's own place in the stack, so whatever floats
    /// over the dock floats over it as well.
    ///
    /// The left strip stays wholly inside the dock instead: whatever is drawn
    /// to its right -- the centre, or a column of its own -- is drawn after it
    /// and would take a press on any part past the seam. Only its grip is
    /// shifted onto the seam, which needs no press.
    pub(crate) fn render_resize_handle(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.visible_entry().is_none() || !self.resizable(cx) {
            return None;
        }
        let position = self.position;
        let column = self.column;
        let resize_dragging = self.resize_drag.is_active();
        // Bar only: the left dock's strip lies over the card's right border and
        // corners, which a painted strip would hide.
        let grip = |axis| {
            SplitGrip::new(axis)
                .highlighted(resize_dragging)
                .without_strip()
        };
        let weak_dock = cx.weak_entity();
        // Keyed by dock: the workspace draws every strip under the same
        // parent, and strips sharing an id share their press state, so a
        // press on one would start a drag on whichever was drawn last.
        let handle = div()
            .id(SharedString::from(format!(
                "resize-handle:{position:?}:{column:?}"
            )))
            .debug_selector(move || format!("dock-resize-handle:{position:?}"))
            .on_drag(DraggedDock { position, column }, move |dock, _, _, cx| {
                cx.stop_propagation();
                let view = cx.new(|_| *dock);
                weak_dock
                    .update(cx, |dock, _| dock.resize_drag.begin(&view))
                    .log_err();
                view
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|dock, e: &MouseUpEvent, window, cx| {
                    if e.click_count == 2 {
                        dock.resize_active_panel(None, None, window, cx);
                        dock.workspace
                            .update(cx, |workspace, cx| {
                                workspace.serialize_workspace(window, cx);
                            })
                            .ok();
                        cx.stop_propagation();
                    }
                }),
            )
            .occlude()
            .absolute();
        let handle = match position {
            // The grip is shifted out by half the strip so it sits on the seam,
            // centred in the gap, while the strip itself stays inside the dock.
            DockPosition::Left => handle
                .right_0()
                .top(px(0.))
                .h_full()
                .w(RESIZE_HANDLE_SIZE)
                .cursor_col_resize()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(RESIZE_HANDLE_SIZE / 2.)
                        .child(grip(Axis::Horizontal)),
                ),
            DockPosition::Bottom => handle
                .top(-RESIZE_HANDLE_SIZE / 2.)
                .left(px(0.))
                .w_full()
                .h(RESIZE_HANDLE_SIZE)
                .cursor_row_resize()
                .child(grip(Axis::Vertical)),
            DockPosition::Right => handle
                .top(px(0.))
                .left(-RESIZE_HANDLE_SIZE / 2.)
                .h_full()
                .w(RESIZE_HANDLE_SIZE)
                .cursor_col_resize()
                .child(grip(Axis::Horizontal)),
        };
        Some(handle.into_any_element())
    }
}

impl Render for Dock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dispatch_context = Self::dispatch_context();
        let showing = self
            .visible_entry()
            .is_some()
            .then(|| self.render_showing(window, cx));
        if let Some(showing) = showing {
            let header = self.render_header(window, cx);

            div()
                .id("dock-panel")
                .debug_selector(|| "dock-panel".into())
                .key_context(dispatch_context)
                .track_focus(&self.focus_handle(cx))
                .focus_follows_mouse(self.focus_follows_mouse, cx)
                .flex()
                .overflow_hidden()
                .map(|this| match self.position().axis() {
                    // Width and height are always set on the workspace wrapper in
                    // render_dock, so fill whatever space the wrapper provides.
                    Axis::Horizontal => this.w_full().h_full().flex_row(),
                    Axis::Vertical => this.h_full().w_full().flex_col(),
                })
                // Every dock is a card, the way the centre group is: inset by
                // the same margin, rounded by the same radius. Drawn here
                // rather than in each panel so no panel can be the one that
                // forgets, and so no panel has to be an exception.
                //
                // The inset is padding on a `size_full` box, not a margin: a
                // 100% box plus a margin exceeds its parent and the parent
                // clips the overflow, silently eating the very seam the margin
                // exists to create. A percentage resolves against the content
                // box, so the padding *is* the gap.
                //
                // `overflow_hidden` on the rounded box is load-bearing: panels
                // paint their own square backgrounds inside it, and without the
                // clip those corners paint straight over the radius.
                .child(
                    div().size_full().p(SURFACE_MARGIN).child(
                        div()
                            .size_full()
                            .rounded(SURFACE_ROUNDING)
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .bg(cx.theme().colors().panel_background)
                            .overflow_hidden()
                            .child(match header {
                                // The panel gets `flex_1` with a floor of zero
                                // so it sizes against a definite height instead
                                // of running past the header -- the same shape
                                // `render_stacked_panel` uses for the same
                                // reason.
                                Some(header) => v_flex()
                                    .size_full()
                                    .child(header)
                                    .child(div().flex_1().min_h_0().child(showing))
                                    .into_any_element(),
                                // Handed through untouched with no header, which
                                // keeps every dock that has never had one on
                                // exactly the element tree it was laid out
                                // against.
                                None => showing,
                            }),
                    ),
                )
        } else {
            div()
                .id("dock-panel")
                .key_context(dispatch_context)
                .track_focus(&self.focus_handle(cx))
        }
    }
}

impl PanelButtons {
    pub fn new(dock: Entity<Dock>, cx: &mut Context<Self>) -> Self {
        cx.observe(&dock, |_, _, cx| cx.notify()).detach();
        let settings_subscription = cx.observe_global::<SettingsStore>(|_, cx| cx.notify());
        Self {
            dock,
            _settings_subscription: settings_subscription,
        }
    }

    /// Whether the project rail already carries this dock's buttons.
    ///
    /// Deliberately reads settings only. The obvious check -- ask the workspace
    /// whether a sidebar is registered -- would borrow an entity that is mid-render
    /// around this call, which is the re-entrancy that aborts the process.
    ///
    /// That makes `disable_ai` a proxy for `MultiWorkspace::sidebar_render_state`'s
    /// `sidebar.is_some() && !disable_ai`, and the two part company while the
    /// sidebar is unregistered: `zed::init` registers it from a `cx.defer` during
    /// window construction, and skips it entirely for a windowless `MultiWorkspace`.
    /// Both are before or without a first paint, so no frame is drawn from the
    /// disagreement -- but a caller that starts registering the sidebar later, or
    /// conditionally, would silently strip these buttons with no rail to receive
    /// them. Keep registration unconditional and eager.
    fn rail_draws(&self, panel_name: &str, cx: &App) -> bool {
        rail_draws_panel(
            panel_name,
            self.dock.read(cx).position,
            !project::DisableAiSettings::get_global(cx).disable_ai,
        )
    }
}

/// The project panel is the one panel the rail never adopts. Re-docking it should
/// slide its button along the status bar, not lift it into the rail -- the rail is
/// already the project-switching column, and a second project affordance in it
/// reads as a duplicate of what is right below.
const PANEL_ALWAYS_IN_STATUS_BAR: &str = "Project Panel";

/// Whether the project rail draws this panel's button -- and therefore whether the
/// status bar must not.
///
/// Per PANEL, not per dock: the earlier per-dock form swept every panel sharing the
/// rail's edge into it, so re-docking the project panel onto that edge teleported
/// its button out of the status bar.
///
/// Split out from the settings lookup so it can be tested without a window: the
/// rule is a name and three booleans, while reaching it needs a whole workspace.
pub fn rail_draws_panel(panel_name: &str, position: DockPosition, rail_drawn: bool) -> bool {
    rail_drawn
        && panel_name != PANEL_ALWAYS_IN_STATUS_BAR
        // The rail stands against one edge -- `Workspace::OWN_COLUMN_POSITION` --
        // and nothing represents the bottom, so those two docks are never drawn
        // by it.
        && position == Workspace::OWN_COLUMN_POSITION
}

/// Whether this dock names its own panels in a header along its top edge -- and
/// therefore whether the status bar must not.
///
/// One dock does: the column facing the rail. The rail draws the buttons for its
/// own side and nothing represents the bottom dock, which left this one column
/// with no surface of its own -- its buttons sat at the far end of the status
/// bar, a window's width away from the panel they open.
///
/// Derived from the rail's side rather than written down as an edge, so the two
/// cannot drift apart: move the rail and the header moves with it.
///
/// Split out of `render` for the same reason as `rail_draws_panel` above: the
/// rule is one enum, while reaching it needs a whole workspace.
pub fn dock_header_draws_panel(position: DockPosition) -> bool {
    matches!(position, DockPosition::Left | DockPosition::Right)
        && position != Workspace::OWN_COLUMN_POSITION
}

/// The edges the dock menu is allowed to offer for a panel.
///
/// A single edge is NOT a choice: drawing it yields one already-ticked entry that
/// does nothing when clicked. Anything with two or three gets the list unchanged,
/// so this is a no-op for every panel that really can move.
///
/// Split out of `render` so the rule can be tested without a window -- the same
/// reason `rail_draws_panel` above is split out.
pub fn dockable_positions(panel: &Arc<dyn PanelHandle>, cx: &App) -> Vec<DockPosition> {
    let valid: Vec<DockPosition> = [
        DockPosition::Left,
        DockPosition::Right,
        DockPosition::Bottom,
    ]
    .into_iter()
    .filter(|position| panel.position_is_valid(*position, cx))
    .collect();

    if valid.len() >= 2 { valid } else { Vec::new() }
}

/// The dock button itself, in one place.
///
/// A free function rather than a closure so the branch that attaches a
/// right-click menu can rebuild it on every trigger call while the branch
/// without one calls it directly -- two copies of this would drift on the
/// element id, and the id is what invalidates the cached tooltip.
#[allow(clippy::too_many_arguments)]
fn panel_button(
    name: &'static str,
    icon: IconName,
    is_active_button: bool,
    is_menu_open: bool,
    action: Box<dyn Action>,
    tooltip: SharedString,
    focus_handle: FocusHandle,
    icon_label: Option<String>,
) -> Div {
    // Include active state in element ID to invalidate the cached
    // tooltip when panel state changes (e.g., via keyboard shortcut)
    let button = IconButton::new((name, is_active_button as u64), icon)
        .icon_size(IconSize::Small)
        .toggle_state(is_active_button)
        .on_click({
            let action = action.boxed_clone();
            move |_, window, cx| {
                window.focus(&focus_handle, cx);
                window.dispatch_action(action.boxed_clone(), cx)
            }
        })
        .when(!is_menu_open, |this| {
            this.tooltip(move |_window, cx| Tooltip::for_action(tooltip.clone(), &*action, cx))
        });

    div().relative().child(button).when_some(
        icon_label
            .filter(|_| !is_active_button)
            .and_then(|label| label.parse::<usize>().ok()),
        |this, count| this.child(CountBadge::new(count)),
    )
}

/// Where a dock's buttons are drawn.
///
/// The two surfaces differ in less than they look: the menu hangs off a different
/// corner and the status bar carries a divider against its neighbours. What the
/// buttons dispatch, when they light, and what their menu offers is shared -- and
/// shared by construction, not by two copies kept in step by hand.
#[derive(Copy, Clone, PartialEq)]
enum PanelButtonPlacement {
    StatusBar,
    DockHeader,
}

impl PanelButtonPlacement {
    /// Which corner the right-click menu hangs from.
    fn menu_anchors(self, position: DockPosition) -> (Anchor, Anchor) {
        match self {
            // Downward, over the panel below. A header stands at the top of the
            // window, so a menu attached above it would open off screen.
            Self::DockHeader => (Anchor::TopLeft, Anchor::BottomLeft),
            Self::StatusBar => match position {
                DockPosition::Left => (Anchor::BottomLeft, Anchor::TopLeft),
                DockPosition::Bottom | DockPosition::Right => {
                    (Anchor::BottomRight, Anchor::TopRight)
                }
            },
        }
    }

    /// What a test looks this button up by. Named per surface rather than per
    /// panel: what a test needs to settle is which surface drew it, and a
    /// selector carrying only the panel's name cannot answer that.
    fn selector_prefix(self) -> &'static str {
        match self {
            Self::StatusBar => "status-bar-button",
            Self::DockHeader => "dock-header-button",
        }
    }
}

/// One dock button, with everything behind it.
///
/// Built here rather than at each surface because the right-click menu is the
/// only route to re-docking a panel and the only route at all to switching one
/// between flexible and fixed width -- `Workspace::toggle_dock_panel_flexible_size`
/// has no other caller in the tree, no action, no keybinding, no palette entry.
/// A surface that drew the button without the menu would take both away, and for
/// the flex toggle there would be no way back.
struct DockButton {
    /// Handed to the menu's click handlers, which run long after this render.
    /// Deliberately never read here: a dock building its own header is leased
    /// mid-render, and reading it back through the entity aborts the process.
    dock: Entity<Dock>,
    workspace: WeakEntity<Workspace>,
    panel: Arc<dyn PanelHandle>,
    position: DockPosition,
    placement: PanelButtonPlacement,
    name: &'static str,
    icon: IconName,
    is_active_button: bool,
    action: Box<dyn Action>,
    tooltip: SharedString,
    focus_handle: FocusHandle,
    icon_label: Option<String>,
}

impl DockButton {
    /// `None` for a panel that contributes no icon -- a panel whose button
    /// setting is off, which is how those settings take effect.
    ///
    /// The dock arrives as state (`dock`) *and* as a handle (`dock_entity`) for
    /// the reason on the `dock` field: only the deferred closures may hold the
    /// handle.
    fn for_entry(
        dock: &Dock,
        dock_entity: &Entity<Dock>,
        entry: &PanelEntry,
        placement: PanelButtonPlacement,
        window: &Window,
        cx: &App,
    ) -> Option<Self> {
        let icon = entry.panel.icon(window, cx)?;
        let icon_tooltip = entry
            .panel
            .icon_tooltip(window, cx)
            .ok_or_else(|| anyhow::anyhow!("can't render a panel button without an icon tooltip"))
            .log_err()?;

        // Lit per panel rather than per dock: a stacking dock can have several up
        // at once, so several of its buttons can be lit at once. A dock that
        // takes turns lights exactly one, which falls out of the same reading
        // rather than needing a second. The action for one that is up still
        // closes the dock — this button has no way to name a single panel, and
        // `Panel::toggle_action` respects `close_panel_on_toggle`, so it cannot
        // be relied on to hide.
        let is_active_button = dock.is_open && entry.visible;
        let (action, tooltip): (Box<dyn Action>, SharedString) = if is_active_button {
            (
                dock.toggle_action(),
                match dock.position {
                    DockPosition::Left => t("Close Left Dock"),
                    DockPosition::Bottom => t("Close Bottom Dock"),
                    DockPosition::Right => t("Close Right Dock"),
                }
                .into(),
            )
        } else {
            (entry.panel.toggle_action(window, cx), icon_tooltip.into())
        };

        Some(Self {
            dock: dock_entity.clone(),
            workspace: dock.workspace.clone(),
            panel: entry.panel.clone(),
            position: dock.position,
            placement,
            name: entry.panel.persistent_name(),
            icon,
            is_active_button,
            action,
            tooltip,
            focus_handle: dock.focus_handle(cx),
            icon_label: entry.panel.icon_label(window, cx),
        })
    }

    fn render(self, window: &Window, cx: &App) -> AnyElement {
        let Self {
            dock,
            workspace,
            panel,
            position,
            placement,
            name,
            icon,
            is_active_button,
            action,
            tooltip,
            focus_handle,
            icon_label,
        } = self;
        let selector = placement.selector_prefix();

        let supports_flexible = panel.supports_flexible_size(cx);
        let currently_flexible = panel.has_flexible_size(window, cx);

        // Nothing to offer and nothing to flex means no menu at all -- an
        // attached menu with zero entries draws an empty popover.
        let dockable = dockable_positions(&panel, cx);
        if dockable.is_empty() && !supports_flexible {
            return panel_button(
                name,
                icon,
                is_active_button,
                false,
                action,
                tooltip,
                focus_handle,
                icon_label,
            )
            .debug_selector(move || format!("{selector}:{name}"))
            .into_any_element();
        }

        let (menu_anchor, menu_attach) = placement.menu_anchors(position);
        right_click_menu(name)
            .menu(move |window, cx| {
                let dockable = dockable.clone();
                ContextMenu::build(window, cx, |mut menu, _, _cx| {
                    let has_position_entries = !dockable.is_empty();
                    for dock_position in dockable {
                        let is_current = dock_position == position;
                        let panel = panel.clone();
                        menu = menu.toggleable_entry(
                            match dock_position {
                                DockPosition::Left => t("Dock Left"),
                                DockPosition::Bottom => t("Dock Bottom"),
                                DockPosition::Right => t("Dock Right"),
                            },
                            is_current,
                            IconPosition::Start,
                            None,
                            move |window, cx| {
                                if !is_current {
                                    panel.set_position(dock_position, window, cx);
                                }
                            },
                        );
                    }
                    if supports_flexible {
                        if has_position_entries {
                            menu = menu.separator();
                        }
                        let panel_for_flex = panel.clone();
                        let dock_for_flex = dock.clone();
                        let workspace_for_flex = workspace.clone();
                        menu = menu.toggleable_entry(
                            t("Flex Width"),
                            currently_flexible,
                            IconPosition::Start,
                            None,
                            move |window, cx| {
                                if !currently_flexible {
                                    if let Some(ws) = workspace_for_flex.upgrade() {
                                        ws.update(cx, |workspace, cx| {
                                            workspace.toggle_dock_panel_flexible_size(
                                                &dock_for_flex,
                                                panel_for_flex.as_ref(),
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }
                            },
                        );
                        let panel_for_fixed = panel.clone();
                        let dock_for_fixed = dock.clone();
                        let workspace_for_fixed = workspace.clone();
                        menu = menu.toggleable_entry(
                            t("Fixed Width"),
                            !currently_flexible,
                            IconPosition::Start,
                            None,
                            move |window, cx| {
                                if currently_flexible {
                                    if let Some(ws) = workspace_for_fixed.upgrade() {
                                        ws.update(cx, |workspace, cx| {
                                            workspace.toggle_dock_panel_flexible_size(
                                                &dock_for_fixed,
                                                panel_for_fixed.as_ref(),
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }
                            },
                        );
                    }
                    menu
                })
            })
            .anchor(menu_anchor)
            .attach(menu_attach)
            .trigger(move |is_menu_open, _window, _cx| {
                panel_button(
                    name,
                    icon,
                    is_active_button,
                    is_menu_open,
                    action.boxed_clone(),
                    tooltip.clone(),
                    focus_handle.clone(),
                    icon_label.clone(),
                )
                .debug_selector(move || format!("{selector}:{name}"))
            })
            .into_any_element()
    }
}

impl Render for PanelButtons {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dock = self.dock.read(cx);
        let dock_position = dock.position;

        let dock_entity = self.dock.clone();
        let mut buttons: Vec<AnyElement> = dock
            .panel_entries
            .iter()
            .filter_map(|entry| {
                // Skip only what the rail is already drawing: clearing the whole
                // dock would take the project panel's button with it, and that one
                // belongs here whichever edge it is docked to.
                if self.rail_draws(entry.panel.persistent_name(), cx) {
                    return None;
                }
                // And skip the dock that names its panels itself. Both surfaces
                // read the one predicate, so neither can claim a panel the other
                // has already taken -- nor drop one both think the other has.
                if dock_header_draws_panel(dock_position) {
                    return None;
                }
                Some(
                    DockButton::for_entry(
                        dock,
                        &dock_entity,
                        entry,
                        PanelButtonPlacement::StatusBar,
                        window,
                        cx,
                    )?
                    .render(window, cx),
                )
            })
            .collect();

        if dock_position == DockPosition::Right {
            buttons.reverse();
        }

        let has_buttons = !buttons.is_empty();

        h_flex()
            .gap_1()
            .when(
                has_buttons
                    && (dock.position == DockPosition::Bottom
                        || dock.position == DockPosition::Right),
                |this| this.child(Divider::vertical().color(DividerColor::Border)),
            )
            .children(buttons)
            .when(has_buttons && dock.position == DockPosition::Left, |this| {
                this.child(Divider::vertical().color(DividerColor::Border))
            })
    }
}

impl StatusItemView for PanelButtons {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn crate::ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        // Nothing to do, panel buttons don't depend on the active center item
    }
}

mod stack_drag;
#[cfg(test)]
mod stack_reorder_tests;

pub use stack_drag::DraggedPanel;

#[cfg(any(test, feature = "test-support"))]
pub mod test {
    use super::*;
    use gpui::{App, Context, Window, actions, div};

    pub struct TestPanel {
        pub position: DockPosition,
        pub zoomed: bool,
        pub active: bool,
        pub focus_handle: FocusHandle,
        pub default_size: Pixels,
        pub flexible: bool,
        pub own_column: Option<DockColumn>,
        pub activation_priority: u32,
        /// Every edge, by default -- what `position_is_valid` used to answer
        /// unconditionally, so existing tests keep their behaviour. Narrow it to
        /// test a panel that cannot move.
        pub valid_positions: Vec<DockPosition>,
        /// Defaults to `None`, matching a panel that contributes no dock button.
        /// Set it when a test needs the panel to appear in an icon list.
        pub icon: Option<ui::IconName>,
        /// Defaults to `false`, matching `Panel::starts_open`'s own default --
        /// set it when a test needs a panel that asks to open itself on add.
        pub starts_open: bool,
    }
    actions!(test_only, [ToggleTestPanel]);

    impl EventEmitter<PanelEvent> for TestPanel {}

    impl TestPanel {
        pub fn new(position: DockPosition, activation_priority: u32, cx: &mut App) -> Self {
            Self {
                position,
                zoomed: false,
                active: false,
                focus_handle: cx.focus_handle(),
                default_size: px(300.),
                flexible: false,
                own_column: None,
                activation_priority,
                valid_positions: vec![
                    DockPosition::Left,
                    DockPosition::Right,
                    DockPosition::Bottom,
                ],
                icon: None,
                starts_open: false,
            }
        }

        pub fn new_flexible(
            position: DockPosition,
            activation_priority: u32,
            cx: &mut App,
        ) -> Self {
            Self {
                flexible: true,
                ..Self::new(position, activation_priority, cx)
            }
        }

        /// A panel the workspace routes into a column of its own rather than
        /// the dock named by `position`.
        pub fn new_in_column(
            column: DockColumn,
            position: DockPosition,
            activation_priority: u32,
            cx: &mut App,
        ) -> Self {
            Self {
                own_column: Some(column),
                ..Self::new(position, activation_priority, cx)
            }
        }

        pub fn new_database(
            position: DockPosition,
            activation_priority: u32,
            cx: &mut App,
        ) -> Self {
            Self::new_in_column(DockColumn::Database, position, activation_priority, cx)
        }
    }

    impl Render for TestPanel {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().id("test").track_focus(&self.focus_handle(cx))
        }
    }

    /// A second panel *type*, so a test can build a stack of two sections.
    ///
    /// `Panel::persistent_name` is a static method naming a type, so any number
    /// of `TestPanel`s resolve to one name in a record — which is why every
    /// stack test above collapses to a single section, and why the guard on
    /// stale proportions had nothing exercising it. Two sections need two types.
    pub struct OtherTestPanel(pub TestPanel);

    impl OtherTestPanel {
        pub fn new(position: DockPosition, activation_priority: u32, cx: &mut App) -> Self {
            Self(TestPanel::new(position, activation_priority, cx))
        }
    }

    impl EventEmitter<PanelEvent> for OtherTestPanel {}

    impl Render for OtherTestPanel {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().id("other-test-panel")
        }
    }

    impl Focusable for OtherTestPanel {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.0.focus_handle.clone()
        }
    }

    impl Panel for OtherTestPanel {
        fn persistent_name() -> &'static str {
            "OtherTestPanel"
        }

        fn panel_key() -> &'static str {
            "OtherTestPanel"
        }

        fn position(&self, _window: &Window, _: &App) -> DockPosition {
            self.0.position
        }

        fn position_is_valid(&self, _: DockPosition) -> bool {
            true
        }

        fn set_position(&mut self, position: DockPosition, _: &mut Window, _: &mut Context<Self>) {
            self.0.position = position;
        }

        fn default_size(&self, _window: &Window, _: &App) -> Pixels {
            self.0.default_size
        }

        fn toggle_action(&self) -> Box<dyn Action> {
            ToggleTestPanel.boxed_clone()
        }

        /// `None`, like `TestPanel`'s default: a panel with no icon draws no
        /// dock button, which keeps this out of the button-list assertions.
        /// Delegated to the wrapped panel, like everything else here: a stack
        /// test that needs two named sections has to be able to give each an
        /// icon, and an icon is what puts a panel in a dock's header. Still
        /// `None` by default -- `TestPanel::icon` is.
        fn icon(&self, window: &Window, cx: &App) -> Option<ui::IconName> {
            Panel::icon(&self.0, window, cx)
        }

        fn icon_tooltip(&self, window: &Window, cx: &App) -> Option<&'static str> {
            Panel::icon_tooltip(&self.0, window, cx)
        }

        fn set_active(&mut self, active: bool, _window: &mut Window, _cx: &mut Context<Self>) {
            self.0.active = active;
        }

        fn activation_priority(&self) -> u32 {
            self.0.activation_priority
        }

        fn starts_open(&self, window: &Window, cx: &App) -> bool {
            Panel::starts_open(&self.0, window, cx)
        }
    }

    impl Panel for TestPanel {
        fn persistent_name() -> &'static str {
            "TestPanel"
        }

        fn panel_key() -> &'static str {
            "TestPanel"
        }

        fn position(&self, _window: &Window, _: &App) -> super::DockPosition {
            self.position
        }

        fn position_is_valid(&self, position: super::DockPosition) -> bool {
            self.valid_positions.contains(&position)
        }

        fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
            self.position = position;
            cx.update_global::<SettingsStore, _>(|_, _| {});
        }

        fn default_size(&self, _window: &Window, _: &App) -> Pixels {
            self.default_size
        }

        fn initial_size_state(&self, _window: &Window, _: &App) -> PanelSizeState {
            PanelSizeState {
                size: None,
                flex: None,
            }
        }

        fn supports_flexible_size(&self) -> bool {
            self.flexible
        }

        fn has_flexible_size(&self, _window: &Window, _: &App) -> bool {
            self.flexible
        }

        fn set_flexible_size(
            &mut self,
            flexible: bool,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
            self.flexible = flexible;
        }

        fn icon(&self, _window: &Window, _: &App) -> Option<ui::IconName> {
            self.icon
        }

        fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
            self.icon.map(|_| "Test Panel")
        }

        fn toggle_action(&self) -> Box<dyn Action> {
            ToggleTestPanel.boxed_clone()
        }

        fn is_zoomed(&self, _window: &Window, _: &App) -> bool {
            self.zoomed
        }

        fn set_zoomed(&mut self, zoomed: bool, _window: &mut Window, _cx: &mut Context<Self>) {
            self.zoomed = zoomed;
        }

        fn set_active(&mut self, active: bool, _window: &mut Window, _cx: &mut Context<Self>) {
            self.active = active;
        }

        fn activation_priority(&self) -> u32 {
            self.activation_priority
        }

        fn own_column(&self) -> Option<DockColumn> {
            self.own_column
        }

        fn starts_open(&self, _window: &Window, _: &App) -> bool {
            self.starts_open
        }
    }

    impl Focusable for TestPanel {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }
}

#[cfg(test)]
mod rail_coverage_tests {
    use super::{
        DockPosition, PANEL_ALWAYS_IN_STATUS_BAR, Workspace, dock_header_draws_panel,
        rail_draws_panel,
    };

    const ORDINARY: &str = "Outline Panel";

    /// Get this backwards and the status bar either doubles every rail button or
    /// hides the one dock the rail cannot reach -- both silent, neither caught by
    /// anything that only checks the app still draws.
    #[test]
    fn the_rail_draws_the_panels_on_its_own_edge_and_nothing_else() {
        // The negative arms carry this test: only asserting that Left is drawn
        // would pass for a rule that adopts every dock.
        for position in [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Bottom,
        ] {
            assert_eq!(
                rail_draws_panel(ORDINARY, position, true),
                position == Workspace::OWN_COLUMN_POSITION,
                "the rail stands on {:?}, so it must draw a {position:?} dock only when they match",
                Workspace::OWN_COLUMN_POSITION
            );
        }

        // With no rail drawn, every panel keeps its status-bar button.
        for position in [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Bottom,
        ] {
            assert!(!rail_draws_panel(ORDINARY, position, false));
        }
    }

    /// The reported defect: the project panel began in the status bar, and
    /// right-click -> Dock Right (onto the rail's own edge) did not slide its
    /// button to the other end of the status bar -- it lifted the button into the
    /// rail, because the rule was per dock rather than per panel.
    #[test]
    fn re_docking_the_project_panel_never_lifts_it_into_the_rail() {
        for position in [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Bottom,
        ] {
            assert!(
                !rail_draws_panel(PANEL_ALWAYS_IN_STATUS_BAR, position, true),
                "the rail must leave the project panel in the status bar \
                 even when it is docked {position:?}"
            );
        }
    }

    /// The third surface. Get this wrong in one direction and the panel is named
    /// twice -- once over itself and once at the far end of the status bar; wrong
    /// in the other and a dock loses its buttons entirely.
    #[test]
    fn the_header_draws_the_column_facing_the_rail_and_nothing_else() {
        for position in [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Bottom,
        ] {
            let expected =
                position != DockPosition::Bottom && position != Workspace::OWN_COLUMN_POSITION;
            assert_eq!(
                dock_header_draws_panel(position),
                expected,
                "the rail stands on {:?}, so the header belongs to the other side \
                 and never to the bottom -- got {} for {position:?}",
                Workspace::OWN_COLUMN_POSITION,
                dock_header_draws_panel(position)
            );
        }
    }

    /// Exactly one surface per dock. The rail and the header both claiming the
    /// rail's own side is the doubling this pair of rules exists to prevent, and
    /// it would draw the same button twice in two places.
    #[test]
    fn no_dock_is_claimed_by_both_the_rail_and_a_header() {
        for position in [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Bottom,
        ] {
            assert!(
                !(rail_draws_panel(ORDINARY, position, true) && dock_header_draws_panel(position)),
                "the {position:?} dock is claimed by both the rail and its own header"
            );
        }
    }
}

#[cfg(test)]
mod dockable_position_tests {
    use super::{DockPosition, PanelHandle, dockable_positions, test::TestPanel};
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use settings::SettingsStore;
    use std::sync::Arc;

    /// `TestPanel::set_position` pokes the settings store on its way through, so
    /// the two tests that move a panel need one registered.
    fn init_settings(cx: &mut VisualTestContext) {
        cx.update(|_window, cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
    }

    fn panel(
        cx: &mut VisualTestContext,
        position: DockPosition,
        valid: Vec<DockPosition>,
    ) -> Arc<dyn PanelHandle> {
        let entity = cx.update(|_window, cx| {
            cx.new(|cx| {
                let mut panel = TestPanel::new(position, 0, cx);
                panel.valid_positions = valid;
                panel
            })
        });
        Arc::new(entity) as Arc<dyn PanelHandle>
    }

    /// One edge is not a choice. The two- and three-edge arms are the regression
    /// half: every panel that really can move must keep the list it has today.
    #[gpui::test]
    fn a_panel_with_one_valid_position_is_offered_none(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();

        let one = panel(cx, DockPosition::Right, vec![DockPosition::Right]);
        let two = panel(
            cx,
            DockPosition::Left,
            vec![DockPosition::Left, DockPosition::Right],
        );
        let three = panel(
            cx,
            DockPosition::Left,
            vec![
                DockPosition::Left,
                DockPosition::Right,
                DockPosition::Bottom,
            ],
        );

        cx.update(|_window, cx| {
            assert!(
                dockable_positions(&one, cx).is_empty(),
                "a single valid edge yields one ticked entry that does nothing -- offer none"
            );
            assert_eq!(
                dockable_positions(&two, cx),
                vec![DockPosition::Left, DockPosition::Right],
                "two edges is a real choice and must be offered unchanged"
            );
            assert_eq!(
                dockable_positions(&three, cx),
                vec![
                    DockPosition::Left,
                    DockPosition::Right,
                    DockPosition::Bottom
                ],
                "three edges must be offered unchanged"
            );
        });
    }

    /// Before the wrap was indexed into the valid list this landed on `Left` --
    /// an edge the panel had just refused.
    #[gpui::test]
    fn moving_a_one_position_panel_leaves_it_alone(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        init_settings(cx);
        let one = panel(cx, DockPosition::Right, vec![DockPosition::Right]);

        cx.update(|window, cx| one.move_to_next_position(window, cx));

        cx.update(|window, cx| {
            assert_eq!(
                one.position(window, cx),
                DockPosition::Right,
                "a panel with nowhere to go must stay where it is"
            );
        });
    }

    /// The wrap a three-edge panel depends on. The order is the iteration order
    /// inside `move_to_next_position`, which is not the menu's order.
    #[gpui::test]
    fn moving_a_three_position_panel_still_cycles(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        init_settings(cx);
        let three = panel(
            cx,
            DockPosition::Left,
            vec![
                DockPosition::Left,
                DockPosition::Right,
                DockPosition::Bottom,
            ],
        );

        for expected in [
            DockPosition::Bottom,
            DockPosition::Right,
            DockPosition::Left,
        ] {
            cx.update(|window, cx| three.move_to_next_position(window, cx));
            cx.update(|window, cx| {
                assert_eq!(
                    three.position(window, cx),
                    expected,
                    "cycling must reach {expected:?}"
                );
            });
        }
    }
}

#[cfg(test)]
mod resize_grip_tests {
    use super::*;
    use crate::{Workspace, dock::test::TestPanel};
    use gpui::{Modifiers, MouseButton, TestAppContext};
    use project::{FakeFs, Project};

    /// The grip's bar on `position`'s resize strip: its size, once the dock is
    /// open and drawn.
    async fn grip_bar_size(position: DockPosition, cx: &mut TestAppContext) -> gpui::Size<Pixels> {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(position, 100, cx));
            workspace.add_panel(panel, window, cx);
            workspace.dock_at_position(position).update(cx, |dock, cx| {
                dock.show_panel(0, window, cx);
                dock.set_open(true, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.debug_bounds("SPLIT_GRIP_BAR")
            .expect("the open dock's edge carries a grip")
            .size
    }

    /// Every edge that can be pulled shows the design's grip: a 36 by 2 bar,
    /// standing upright on the side docks' vertical seam.
    #[gpui::test]
    async fn the_side_docks_edge_carries_an_upright_grip(cx: &mut TestAppContext) {
        for position in [DockPosition::Left, DockPosition::Right] {
            let size = grip_bar_size(position, cx).await;
            assert_eq!(size, gpui::size(px(2.), px(36.)), "{position:?}");
        }
    }

    /// The grip stays lit for the whole drag, though the pointer leaves the
    /// 6px strip at once, and goes dark again when the button is released.
    #[gpui::test]
    async fn the_grip_is_lit_for_the_length_of_a_drag(cx: &mut TestAppContext) {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let dock = workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
            workspace.add_panel(panel, window, cx);
            let dock = workspace.dock_at_position(DockPosition::Left).clone();
            dock.update(cx, |dock, cx| {
                dock.show_panel(0, window, cx);
                dock.set_open(true, window, cx);
            });
            dock
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        // The strip, not the grip: the left grip is shifted onto the seam,
        // half past the strip it is drawn by.
        let strip = cx
            .debug_bounds("dock-resize-handle:Left")
            .expect("the open dock's edge carries a strip");
        assert!(!dock.read_with(cx, |dock, _| dock.resize_drag.is_active()));

        cx.simulate_mouse_down(strip.center(), MouseButton::Left, Modifiers::none());
        let away = gpui::point(strip.center().x + px(40.), strip.center().y);
        cx.simulate_mouse_move(away, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(
            dock.read_with(cx, |dock, _| dock.resize_drag.is_active()),
            "the drag is on while the button is held, wherever the pointer is"
        );

        cx.simulate_mouse_up(away, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(!dock.read_with(cx, |dock, _| dock.resize_drag.is_active()));
    }

    /// With both side docks open, pulling the left dock's edge resizes the
    /// left dock. Both strips are drawn by the workspace, so they must not
    /// share one element id: a shared id is shared press state, and the right
    /// strip, drawn later, took the drag as its own.
    #[gpui::test]
    async fn pulling_the_left_edge_resizes_the_left_dock_only(cx: &mut TestAppContext) {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let (left_dock, right_dock) = workspace.update_in(cx, |workspace, window, cx| {
            for position in [DockPosition::Left, DockPosition::Right] {
                let panel = cx.new(|cx| TestPanel::new(position, 100, cx));
                workspace.add_panel(panel, window, cx);
                workspace.dock_at_position(position).update(cx, |dock, cx| {
                    dock.show_panel(0, window, cx);
                    dock.set_open(true, window, cx);
                });
            }
            (
                workspace.dock_at_position(DockPosition::Left).clone(),
                workspace.dock_at_position(DockPosition::Right).clone(),
            )
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let right_size_before = right_dock.update_in(cx, |dock, window, cx| {
            dock.stored_active_panel_size(window, cx)
        });
        let strip = cx
            .debug_bounds("dock-resize-handle:Left")
            .expect("the open left dock's edge carries a strip");
        let press = strip.center();
        cx.simulate_mouse_move(press, None, Modifiers::none());
        cx.simulate_mouse_down(press, MouseButton::Left, Modifiers::none());
        let away = gpui::point(press.x + px(150.), press.y);
        cx.simulate_mouse_move(away, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert!(
            left_dock.read_with(cx, |dock, _| dock.resize_drag.is_active()),
            "the press on the left strip should drag the left dock"
        );
        assert!(
            !right_dock.read_with(cx, |dock, _| dock.resize_drag.is_active()),
            "the right dock took the left strip's drag"
        );
        cx.simulate_mouse_up(away, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            right_dock.update_in(cx, |dock, window, cx| dock
                .stored_active_panel_size(window, cx)),
            right_size_before,
            "the right dock's width changed"
        );
    }

    /// The strip lies wholly on the dock's side of the seam, because whatever
    /// is drawn to its right would take any part past it; its grip alone is
    /// centred on the seam, in the gap between the cards. A press right
    /// against the seam is the strip's.
    #[gpui::test]
    async fn the_left_docks_strip_takes_a_press_against_the_seam(cx: &mut TestAppContext) {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let dock = workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
            workspace.add_panel(panel, window, cx);
            let dock = workspace.dock_at_position(DockPosition::Left).clone();
            dock.update(cx, |dock, cx| {
                dock.show_panel(0, window, cx);
                dock.set_open(true, window, cx);
            });
            dock
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let seam = cx
            .debug_bounds("dock-panel")
            .expect("the left dock is open")
            .right();
        let strip = cx
            .debug_bounds("dock-resize-handle:Left")
            .expect("the open dock's edge carries a strip");
        assert_eq!(strip.right(), seam, "the strip ends on the seam");
        let grip = cx
            .debug_bounds("SPLIT_GRIP_BAR")
            .expect("the open dock's edge carries a grip");
        assert_eq!(grip.center().x, seam, "the grip sits on the seam");
        let press = gpui::point(seam - px(1.), px(200.));
        cx.simulate_mouse_move(press, None, Modifiers::none());
        cx.simulate_mouse_down(press, MouseButton::Left, Modifiers::none());
        let away = gpui::point(press.x + px(40.), press.y);
        cx.simulate_mouse_move(away, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(
            dock.read_with(cx, |dock, _| dock.resize_drag.is_active()),
            "a press 1px inside the dock's edge is on its resize strip"
        );
        cx.simulate_mouse_up(away, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_bottom_docks_edge_carries_a_wide_grip(cx: &mut TestAppContext) {
        let size = grip_bar_size(DockPosition::Bottom, cx).await;
        assert_eq!(size, gpui::size(px(36.), px(2.)));
    }

    /// Presses at `start`, moves the pointer down by `delta` in steps the way a
    /// hand does, and releases.
    fn drag_vertically(
        start: gpui::Point<Pixels>,
        delta: Pixels,
        cx: &mut gpui::VisualTestContext,
    ) {
        let modifiers = Modifiers::none();
        cx.simulate_mouse_move(start, None, modifiers);
        cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
        let mut end = start;
        for fraction in [0.25, 0.5, 0.75, 1.0] {
            end = gpui::point(start.x, start.y + delta * fraction);
            cx.simulate_mouse_move(end, MouseButton::Left, modifiers);
        }
        cx.simulate_mouse_up(end, MouseButton::Left, modifiers);
        cx.run_until_parked();
    }

    /// The bottom dock's handle is on its top edge, so pulling it up makes the
    /// dock taller and pushing it down makes it shorter.
    #[gpui::test]
    async fn the_bottom_dock_grows_when_its_top_edge_is_pulled_up(cx: &mut TestAppContext) {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Bottom, 100, cx));
            workspace.add_panel(panel, window, cx);
            workspace
                .dock_at_position(DockPosition::Bottom)
                .update(cx, |dock, cx| {
                    dock.show_panel(0, window, cx);
                    dock.set_open(true, window, cx);
                });
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let dock_height = |cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds("dock-panel")
                .expect("the open bottom dock is drawn")
                .size
                .height
        };
        let before = dock_height(cx);
        let strip = cx
            .debug_bounds("SPLIT_GRIP")
            .expect("the open dock's edge carries a grip");

        drag_vertically(strip.center(), px(-80.), cx);
        let pulled_up = dock_height(cx);
        assert!(
            pulled_up > before + px(70.),
            "pulling the top edge up by 80 grows the dock by about as much, \
             went from {before:?} to {pulled_up:?}"
        );

        let strip = cx
            .debug_bounds("SPLIT_GRIP")
            .expect("the open dock's edge carries a grip");
        drag_vertically(strip.center(), px(60.), cx);
        let pushed_down = dock_height(cx);
        assert!(
            pushed_down < pulled_up - px(50.),
            "pushing it down by 60 shrinks it by about as much, \
             went from {pulled_up:?} to {pushed_down:?}"
        );
    }

    /// Two sections stacked in a side dock: moving the seam between them down
    /// grows the upper one and shrinks the lower one. The same `pane_axis`
    /// handle splits panes, terminals and the debugger's views.
    #[gpui::test]
    async fn moving_a_stacked_seam_down_grows_the_section_above_it(cx: &mut TestAppContext) {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            for priority in [100, 101] {
                let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, priority, cx));
                workspace.add_panel(panel, window, cx);
            }
            workspace.left_dock().update(cx, |dock, cx| {
                dock.set_open(true, window, cx);
                dock.show_panel(0, window, cx);
                dock.show_panel(1, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        const UPPER: &str = "dock-stacked-panel:0";
        const LOWER: &str = "dock-stacked-panel:1";
        let section_height = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"))
                .size
                .height
        };
        let upper_before = section_height(UPPER, cx);
        let lower_before = section_height(LOWER, cx);
        let upper = cx.debug_bounds(UPPER).expect("the upper section is drawn");
        let lower = cx.debug_bounds(LOWER).expect("the lower section is drawn");
        // The strip fills the gap the two sections leave between them.
        let seam = gpui::point(upper.center().x, (upper.bottom() + lower.top()) / 2.);

        drag_vertically(seam, px(40.), cx);

        let upper_after = section_height(UPPER, cx);
        let lower_after = section_height(LOWER, cx);
        assert!(
            upper_after > upper_before + px(30.) && lower_after < lower_before - px(30.),
            "moving the seam down by 40 grows the upper section and shrinks the lower one, \
             went from {upper_before:?}/{lower_before:?} to {upper_after:?}/{lower_after:?}"
        );
    }
}
