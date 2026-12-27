use container::resource::row_key;
use container::{BackendKind, ContainerError, Resource, ResourceAction, ResourceKind, RunState};
use gpui::{
    AbsoluteLength, Anchor, AnyElement, App, Context, Entity, MouseButton, MouseDownEvent,
    PathPromptOptions, Window,
};
use i18n::{mark, t, t_context, tr, translate};
use ui::design_metrics::container as metrics;
use ui::{
    Banner, ColumnWidthConfig, CommonAnimationExt as _, ContextMenu, Indicator, PopoverMenu,
    ResizableColumnsState, Severity, Table, TableResizeBehavior, prelude::*,
};

use crate::compose_actions::{ComposeContext, is_service_row, with_services};
use crate::compose_render::render_compose_trailing;
use crate::container_panel::{Busy, ContainerPanel, ListState};
use crate::segments::{Segment, segmented_control};
use crate::terminal::TerminalIntent;

impl ContainerPanel {
    fn render_contents(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ContainerPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .child(self.render_header(cx))
            .when_some(self.last_error.clone(), |element, error| {
                element.child(self.render_error_banner(&error, cx))
            })
            // A file the user just picked and cannot be read is a failure of an
            // action they took deliberately, so it says so. Its own banner
            // rather than `last_error`: choosing an engine clears one and not
            // the other, and sharing the field would make each dismiss the
            // other's message.
            .when_some(self.config_error.clone(), |element, error| {
                element.child(self.render_config_error_banner(&error, cx))
            })
            .when(self.shows_search(cx), |element| {
                element.child(self.render_search(window, cx))
            })
            .children(self.render_selection_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    // Not over an open row: its log terminal has a right-click
                    // menu of its own.
                    .when(self.detail.is_none(), |element| {
                        element.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                this.deploy_panel_menu(event.position, window, cx)
                            }),
                        )
                    })
                    .child(self.render_body(window, cx)),
            )
            // Deferred and anchored at the pointer, so the list's own clipping
            // does not cut the menu off.
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                gpui::deferred(
                    gpui::anchored()
                        .position(*position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl ContainerPanel {
    /// One bar: which engine on the left, which kind in the middle, what can be
    /// done to the list on the right.
    ///
    /// A segmented control rather than three rows of look-alike buttons. The
    /// engine and the kind are different questions -- *which daemon* and *what
    /// am I looking at* -- and the previous header asked both with identical
    /// buttons sitting side by side, so neither read as a group. The engine is a
    /// menu button; the kind is the segmented control beside it.
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut bar = h_flex()
            .flex_none()
            .w_full()
            .h(rems_from_px(metrics::LIST_HEADER_HEIGHT))
            .px(rems_from_px(metrics::HEADER_PADDING_X))
            .gap(px(metrics::HEADER_GAP))
            .bg(cx.theme().colors().panel_background)
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(self.render_engine_picker(cx));
        // Said outright in a remote window: the same engine names mean a
        // different machine there, and nothing else on the bar says which.
        if let Some(host) = self.host_name() {
            bar = bar.child(
                Label::new(tr!("on {host}", host))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        }
        if let Some(picker) = self.render_config_picker(cx) {
            bar = bar.child(picker);
        }
        bar.child(self.render_kind_tabs(cx))
            .child(div().flex_1())
            .child(self.render_tools(cx))
            .into_any_element()
    }

    /// The engine, as one control that names the engine it is on.
    ///
    /// A menu rather than three buttons in a row: only one engine is ever in
    /// use, two of the three are usually not even installed, and three equal
    /// buttons spend a third of the bar saying so. The chosen one is named and
    /// the rest are one click away.
    fn render_engine_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self
            .backend()
            .map(|backend| backend.kind())
            .unwrap_or(BackendKind::Docker);
        let choices: Vec<(usize, BackendKind)> = self
            .backends
            .iter()
            .enumerate()
            .map(|(index, backend)| (index, backend.kind()))
            .collect();
        let handle = cx.entity().downgrade();
        let chosen = self.active_backend;

        PopoverMenu::new("container-engine-picker")
            .trigger_with_tooltip(
                Button::new("container-engine-trigger", active.label())
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .start_icon(
                        Icon::new(engine_icon(active))
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    ),
                ui::Tooltip::text(t("Choose an engine")),
            )
            .anchor(Anchor::TopLeft)
            .menu(move |window, cx| {
                let choices = choices.clone();
                let handle = handle.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for (index, kind) in choices.iter().copied() {
                        let handle = handle.clone();
                        menu = menu.toggleable_entry(
                            kind.label(),
                            index == chosen,
                            IconPosition::Start,
                            None,
                            move |_window, cx| {
                                handle
                                    .update(cx, |panel, cx| panel.choose_backend(index, cx))
                                    .ok();
                            },
                        );
                    }
                    menu
                }))
            })
            .into_any_element()
    }

    /// The engine's own config file, and a context inside it -- drawn only when
    /// the active engine has one to offer.
    ///
    /// A single menu for both, file first: choosing a file is what makes the
    /// contexts below it meaningful, and a context picked from the *previous*
    /// file would be a choice that no longer names anything.
    ///
    /// The file row's own callback stays three lines on purpose --
    /// `TestPlatform::prompt_for_paths` is `unimplemented!()`, so nothing a
    /// test could catch may live here. Every real decision is in
    /// `ContainerPanel::choose_config_file`.
    fn render_config_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let source = self.backend()?.config_source()?;
        // A remote view with no contexts read (yet) would open an empty menu.
        if !self.offers_config_picker() {
            return None;
        }
        let targets = self.config_targets.clone();
        let chosen = source.target.clone();
        let offers_file_picker = self.offers_local_config_file_picker();
        let file_handle = cx.entity().downgrade();
        let target_handle = file_handle.clone();

        Some(
            PopoverMenu::new("container-config-picker")
                .trigger_with_tooltip(
                    Button::new("container-config-trigger", source.label)
                        .style(ButtonStyle::Outlined)
                        .label_size(LabelSize::Small)
                        .start_icon(
                            Icon::new(IconName::Settings)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        ),
                    ui::Tooltip::text(t("Choose a kubeconfig")),
                )
                .anchor(Anchor::TopLeft)
                .menu(move |window, cx| {
                    let targets = targets.clone();
                    let chosen = chosen.clone();
                    let file_handle = file_handle.clone();
                    let target_handle = target_handle.clone();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        let file_handle = file_handle.clone();
                        if offers_file_picker {
                            menu = menu.entry(
                                t("Kubeconfig File\u{2026}"),
                                None,
                                move |window, cx| {
                                    let file_handle = file_handle.clone();
                                    let paths = cx.prompt_for_paths(PathPromptOptions {
                                        files: true,
                                        directories: false,
                                        multiple: false,
                                        // `~/.kube/config` sits in a dotdirectory, and a
                                        // picker that cannot see it cannot choose it.
                                        show_hidden: true,
                                        prompt: Some(t("Choose a kubeconfig file").into()),
                                    });
                                    window
                                        .spawn(cx, async move |cx| {
                                            let Ok(Ok(Some(mut chosen))) = paths.await else {
                                                return;
                                            };
                                            let Some(path) = chosen.pop() else {
                                                return;
                                            };
                                            file_handle
                                                .update(cx, |panel, cx| {
                                                    panel.choose_config_file(path, cx)
                                                })
                                                .ok();
                                        })
                                        .detach();
                                },
                            );
                        }
                        if !targets.is_empty() {
                            if offers_file_picker {
                                menu = menu.separator();
                            }
                            for target in targets.iter().cloned() {
                                let selected = chosen.as_deref() == Some(target.name.as_str());
                                let handle = target_handle.clone();
                                menu = menu.toggleable_entry(
                                    target.name.clone(),
                                    selected,
                                    IconPosition::Start,
                                    None,
                                    move |_window, cx| {
                                        let target = target.clone();
                                        handle
                                            .update(cx, |panel, cx| {
                                                panel.choose_config_target(target, cx)
                                            })
                                            .ok();
                                    },
                                );
                            }
                        }
                        menu
                    }))
                })
                .into_any_element(),
        )
    }

    /// One segment per kind the engine actually lists.
    fn render_kind_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let segments = self
            .available_kinds()
            .iter()
            .copied()
            .map(|kind| Segment {
                id: ("container-kind", kind as usize).into(),
                label: translate(kind.label()).into(),
                selected: kind == self.active_kind,
                disabled: false,
                on_click: Box::new(
                    cx.listener(move |this, _, _window, cx| this.choose_kind(kind, cx)),
                ),
            })
            .collect();
        div()
            .ml_2()
            .child(segmented_control(
                segments,
                metrics::LIST_SEGMENT_HEIGHT,
                cx,
            ))
            .into_any_element()
    }

    /// How many rows there are, and what can be done to all of them.
    ///
    /// The count is here rather than nowhere: "Images" over an unbounded list
    /// tells you less than "Images · 42", and it is the one number that answers
    /// "did the refresh do anything" without reading the table.
    fn render_tools(&self, cx: &mut Context<Self>) -> AnyElement {
        // "3/42" while a search narrows the list, so a short list is never
        // mistaken for everything there is.
        let count = match &self.state {
            ListState::Ready(resources) => {
                let total = resources.len();
                // The plain total while a row is open: the field is out of sight
                // then, and a count narrowed by a filter nobody can see reads
                // as missing rows.
                let narrowed = !(self.detail.is_some()
                    || (self.query(cx).is_empty() && !self.quick_filter_active()));
                let shown = narrowed.then(|| self.visible(resources, cx).len());
                let running = resources
                    .iter()
                    .filter(|resource| resource.state == RunState::Running)
                    .count();
                Some(count_label(self.active_kind, total, running, shown))
            }
            _ => None,
        };
        h_flex()
            .gap_0p5()
            .items_center()
            .when_some(count, |element, count| {
                let colors = cx.theme().colors();
                element.child(
                    div()
                        .mr_1()
                        .px(rems_from_px(metrics::COUNT_PADDING_X))
                        .py_px()
                        .rounded(px(ui::design_metrics::badge::COUNT_RADIUS))
                        .bg(colors.element_background)
                        .border_1()
                        .border_color(colors.border_selected)
                        .child(
                            Label::new(count)
                                .size(LabelSize::Small)
                                .color(Color::Custom(ui::brand_text_secondary(cx))),
                        ),
                )
            })
            .child(
                IconButton::new("container-reload", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .loading(self.reloading)
                    .tooltip(|_window, cx| ui::Tooltip::simple(t("Refresh"), cx))
                    .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
            )
            .when_some(self.creation(), |element, (_, label)| {
                element.child(
                    div().debug_selector(|| "container-create".into()).child(
                        IconButton::new("container-create", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .tooltip(move |_window, cx| ui::Tooltip::simple(label, cx))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start_creation(window, cx)),
                            ),
                    ),
                )
            })
            .when(self.prune_available(), |element| {
                element.child(
                    IconButton::new("container-prune", IconName::Trash)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Error)
                        .tooltip(|_window, cx| {
                            ui::Tooltip::simple(t("Remove Everything Unused\u{2026}"), cx)
                        })
                        .on_click(cx.listener(|this, _, window, cx| this.start_prune(window, cx))),
                )
            })
            // No "open in a tab" button: this *is* the tab. Only the window,
            // which is somewhere else to be.
            //
            // Dispatched rather than called directly, so the button and any
            // keybinding travel the one road and cannot drift apart.
            .child(
                IconButton::new("container-open-in-window", IconName::OpenNewWindow)
                    .icon_size(IconSize::Small)
                    .tooltip(|_window, cx| {
                        ui::Tooltip::for_action(
                            t("Open in a Floating Window"),
                            &zode_actions::container::OpenInFloatingWindow,
                            cx,
                        )
                    })
                    .on_click(|_event, window, cx| {
                        window.dispatch_action(
                            Box::new(zode_actions::container::OpenInFloatingWindow),
                            cx,
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // The open row wins over the list. Not beside it: a log line is long and
        // the table is wide, and a pane split between them gives each half of a
        // width neither can spare.
        if self.detail.is_some() {
            return self.render_detail(window, cx);
        }
        match &self.state {
            ListState::Loading => note(None, t("Asking the engine\u{2026}")),
            ListState::Failed(error) => self.render_unusable(error, cx),
            // Empty is not a fault: the engine answered, and the answer was
            // none. Names the kind, because "nothing here" beside an Images tab
            // and beside a Containers tab mean different things.
            ListState::Ready(resources) if resources.is_empty() => note(
                Some(kind_icon(self.active_kind)),
                no_resources(self.active_kind),
            ),
            ListState::Ready(resources) => {
                let visible: Vec<Resource> =
                    self.visible(resources, cx).into_iter().cloned().collect();
                if visible.is_empty() {
                    let kind = translate(self.active_kind.label()).to_lowercase();
                    let query = self.query(cx);
                    let message = if query.is_empty() {
                        tr!("No {kind} match the filters", kind)
                    } else {
                        tr!("No {kind} match \"{query}\"", kind, query)
                    };
                    return note(Some(IconName::MagnifyingGlass), message);
                }
                let columns = columns_for(self.active_kind);
                self.render_list(visible, columns, cx)
            }
        }
    }

    /// The engine cannot be used, and *why* decides the words.
    ///
    /// Never a dialog: on a machine without Docker this is the ordinary state of
    /// the panel, not an incident. Telling somebody to install what they already
    /// have -- which one error for both cases would do -- is the specific
    /// mistake these three branches exist to avoid.
    fn render_unusable(&self, error: &ContainerError, cx: &mut Context<Self>) -> AnyElement {
        let (headline, detail) = match error {
            ContainerError::EngineMissing { program } => (
                tr!("{program} is not installed", program),
                t("Install it, then refresh.").to_string(),
            ),
            ContainerError::EngineNotRunning { program } => (
                tr!("{program} is not running", program),
                t("Start it, then refresh.").to_string(),
            ),
            // Installed, reachable, and nothing chosen to look at. Its own
            // sentence because its cure is its own: with no kubeconfig context
            // `kubectl` reports a refused connection to localhost, and telling
            // somebody the cluster is down would send them after the wrong thing.
            ContainerError::NotConfigured { detail } => (
                t("Nothing selected").to_string(),
                if self.offers_config_picker() {
                    tr!(
                        "{detail}. Choose a context, then refresh.",
                        detail = detail.shown()
                    )
                } else {
                    // Nothing to choose from here: the menu is not drawn.
                    match self.host_name() {
                        Some(host) => tr!(
                            "{detail}. Add a context to the kubeconfig on {host}, then refresh.",
                            detail = detail.shown(),
                            host
                        ),
                        None => tr!(
                            "{detail}. Add a context to the kubeconfig, then refresh.",
                            detail = detail.shown()
                        ),
                    }
                },
            ),
            ContainerError::NotAuthorized { detail } => {
                (t("Not authorized").to_string(), detail.shown().to_string())
            }
            // Never answered with this machine's engines instead: those would
            // be a true list of the wrong machine's containers.
            ContainerError::HostUnavailable { detail } => (
                t("The project's host cannot be reached").to_string(),
                detail.shown().to_string(),
            ),
            // The engine's own words. Shown so a person can act on them, never
            // interpreted -- this text comes from outside.
            other => (t("The engine could not answer").to_string(), other.shown()),
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_1()
            .p_4()
            .debug_selector(|| "container-unusable".into())
            .child(
                Icon::new(
                    self.backend()
                        .map_or(IconName::Box, |backend| engine_icon(backend.kind())),
                )
                .size(IconSize::XLarge)
                .color(Color::Muted),
            )
            .child(Label::new(headline).color(Color::Default))
            .child(
                Label::new(detail)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div().pt_1().child(
                    Button::new("container-refresh-after-error", t("Refresh"))
                        .start_icon(Icon::new(IconName::RotateCw).size(IconSize::Small))
                        .loading(self.reloading)
                        .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
                ),
            )
            .into_any_element()
    }
}

/// The centred "there is nothing to draw" state, with an optional icon above it.
///
/// One function for both empty and loading so the two never drift into different
/// vertical positions -- a message that jumps when the list arrives reads as a
/// flicker rather than an answer.
pub(crate) fn note(icon: Option<IconName>, message: impl Into<SharedString>) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p_4()
        .gap_1()
        .when_some(icon, |element, icon| {
            element.child(Icon::new(icon).size(IconSize::XLarge).color(Color::Muted))
        })
        .child(Label::new(message).color(Color::Muted))
        .into_any_element()
}

/// The glyph for a kind, used on its tab and again on its empty state.
///
/// The same icon in both places on purpose: the empty state is answering a
/// question the tab asked, and repeating the glyph is what says so without a
/// sentence.
fn kind_icon(kind: ResourceKind) -> IconName {
    match kind {
        ResourceKind::Container => IconName::Box,
        // Layers, because that is what an image is.
        ResourceKind::Image => IconName::Blocks,
        ResourceKind::Volume => IconName::Database,
        ResourceKind::Network => IconName::Public,
        ResourceKind::ComposeProject => IconName::ListTree,
        ResourceKind::Pod => IconName::BoxOpen,
    }
}

/// The glyph for an engine.
///
/// Only Docker has a mark of its own here. Podman and Kubernetes fall back to
/// the generic box rather than borrowing Docker's whale, which would say the
/// wrong thing about which daemon is being talked to.
fn engine_icon(kind: BackendKind) -> IconName {
    match kind {
        BackendKind::Docker => IconName::Docker,
        BackendKind::Podman | BackendKind::Kubernetes => IconName::Box,
    }
}

/// Columns per kind, rather than derived from `detail`.
///
/// Per kind, because the kinds do not share columns -- an image wants its size,
/// a volume its mount point -- and a table whose columns move as rows arrive is
/// unreadable. Every column is always there: a pane too narrow for them
/// scrolls sideways rather than dropping the status and the ports.
///
/// `""` is the run-state dot; `"Name"` is the resource's own name; everything
/// else is looked up in the backend's `detail` pairs by that exact label, so a
/// field no column asks for is simply not shown.
fn columns_for(kind: ResourceKind) -> &'static [&'static str] {
    match kind {
        ResourceKind::Container => {
            const { &["", mark("Name"), "Image", mark("Status"), mark("Ports")] }
        }
        ResourceKind::Image => {
            const {
                &[
                    mark("Name"),
                    mark("Size"),
                    mark("Created"),
                    mark("Dangling"),
                ]
            }
        }
        ResourceKind::Volume => const { &[mark("Name"), mark("Driver"), mark("Mountpoint")] },
        ResourceKind::Network => const { &[mark("Name"), mark("Driver"), mark("Scope")] },
        ResourceKind::ComposeProject => {
            const { &["", mark("Name"), mark("Status"), mark("Config")] }
        }
        ResourceKind::Pod => {
            const {
                &[
                    "",
                    mark("Name"),
                    mark("Namespace"),
                    "Image",
                    mark("Status"),
                    mark("Controller"),
                ]
            }
        }
    }
}

/// The width a column starts at, in pixels, including the cell's 12px padding
/// on each side. The dot and the buttons are as wide as what they hold and are
/// not dragged; the rest can be.
fn starting_width(column: &str) -> (f32, TableResizeBehavior) {
    let draggable = |width| (width, TableResizeBehavior::MinSize(MIN_COLUMN_REMS));
    match column {
        "" => (36., TableResizeBehavior::None),
        "Name" => draggable(260.),
        "Image" => draggable(230.),
        "Status" => draggable(200.),
        "Ports" => draggable(220.),
        "Mountpoint" => draggable(320.),
        "Config" => draggable(280.),
        "Controller" | "Created" => draggable(170.),
        "Namespace" => draggable(160.),
        "Size" | "Driver" => draggable(120.),
        _ => draggable(110.),
    }
}

/// The trailing column of row buttons: six of them at 26px with their gaps.
const TRAILING_WIDTH: f32 = 190.;

/// A dragged column stops here, so it can never vanish under the next one.
const MIN_COLUMN_REMS: f32 = 3.;

impl ContainerPanel {
    /// The widths of `kind`'s list, made afresh only when the column count
    /// changed, which a trailing column coming or going does.
    pub(crate) fn column_widths(
        &mut self,
        kind: ResourceKind,
        column_count: usize,
        cx: &mut Context<Self>,
    ) -> Entity<ResizableColumnsState> {
        if let Some(existing) = self.column_widths.get(&kind)
            && existing.read(cx).cols() == column_count
        {
            return existing.clone();
        }
        let (widths, behaviour): (Vec<_>, Vec<_>) = columns_for(kind)
            .iter()
            .map(|column| starting_width(column))
            .chain(std::iter::repeat((
                TRAILING_WIDTH,
                TableResizeBehavior::None,
            )))
            .take(column_count)
            .map(|(width, behaviour)| (AbsoluteLength::Pixels(px(width)), behaviour))
            .unzip();
        let state = cx.new(|_| ResizableColumnsState::new(column_count, widths, behaviour));
        self.column_widths.insert(kind, state.clone());
        state
    }
}

impl ContainerPanel {
    /// The table, with a trailing column of action buttons when the kind has any.
    ///
    /// The buttons come from `supported_actions`, never from a list written here:
    /// a container starts and stops, an image does neither, a podman pod starts
    /// and stops, a Kubernetes pod does nothing at all. Written out here, that
    /// knowledge would be wrong for three of the four.
    fn render_list(
        &mut self,
        resources: Vec<Resource>,
        columns: &'static [&'static str],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let actions = self.available_actions();
        let logs = self.terminal_available(TerminalIntent::FollowLogs);
        let shell = self.terminal_available(TerminalIntent::Shell);
        // A trailing cell exists if there is anything at all to put in it.
        let removable = self.removable();
        // The Compose tab draws its own buttons, and its services under the
        // projects they belong to. Services are added here, after the rows the
        // selection and the filters know about were decided.
        let composing = self.active_kind == ResourceKind::ComposeProject;
        let resources = if composing {
            with_services(resources, &self.compose_members, &self.compose_expanded)
        } else {
            resources
        };
        let compose_contexts: Option<std::rc::Rc<Vec<ComposeContext>>> = composing.then(|| {
            std::rc::Rc::new(
                resources
                    .iter()
                    .map(|resource| self.compose_context(resource, None))
                    .collect(),
            )
        });
        let has_trailing = composing || !actions.is_empty() || logs || shell || removable;
        // Handed to the closure as *data*, not as elements: `AnyElement` is not
        // `Clone`, and `uniform_list` asks for a range again on every frame.
        let resources = std::rc::Rc::new(resources);
        let busy_rows = std::rc::Rc::new(self.busy_rows());
        let count = resources.len();
        // One extra column for the buttons, and only when there are buttons: a
        // `Table` is built with a column count, so an unused trailing column
        // would be a blank stripe down every row.
        let column_count = columns.len() + usize::from(has_trailing);
        let mut header: Vec<SharedString> = columns
            .iter()
            .map(|name| {
                let name = match *name {
                    "Image" => t_context("container", "Image"),
                    name => translate(name),
                };
                name.to_uppercase().into()
            })
            .collect();
        if has_trailing {
            header.push("".into());
        }
        let column_widths = self.column_widths(self.active_kind, column_count, cx);
        let handle = cx.entity().downgrade();
        // Every row answers a click now: it opens onto its logs where the kind
        // has them, and selects otherwise.
        let clickable = resources.clone();
        let row_handle = handle.clone();
        let selection = std::rc::Rc::new(self.selection.clone());

        div()
            .size_full()
            .key_context("ContainerResults")
            .track_focus(&self.results_focus)
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, _window, cx| this.move_cursor(1, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _window, cx| this.move_cursor(-1, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.open_cursor_row(window, cx)),
            )
            // Escape clears a selection and otherwise goes on to whatever is
            // above the panel.
            .on_action(cx.listener(|this, _: &menu::Cancel, _window, cx| this.clear_selection(cx)))
            .on_action(cx.listener(
                |this, _: &zode_actions::container::ToggleRowSelection, _window, cx| {
                    this.toggle_cursor_row(cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &zode_actions::container::SelectAllRows, _window, cx| {
                    this.select_all_rows(cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &zode_actions::container::RemoveSelectedRows, window, cx| {
                    this.remove_selected_rows(window, cx)
                },
            ))
            .child(
                Table::new(column_count)
                    .row_height(metrics::ROW_HEIGHT)
                    .width_config(ColumnWidthConfig::Resizable(column_widths))
                    .fill_last_column()
                    .interactable(&self.list_scroll)
                    .map_row(move |(index, row), _window, cx| {
                        let Some(resource) = clickable.get(index).cloned() else {
                            return row.into_any_element();
                        };
                        let key = row_key(&resource);
                        let selected = selection.contains(&key);
                        let on_cursor = selection.cursor() == Some(key.as_str());
                        let colors = cx.theme().colors();
                        let (selected_background, cursor_border) =
                            (colors.element_selected, colors.border_focused);
                        let click = row_handle.clone();
                        let menu = row_handle.clone();
                        let clicked = resource.clone();
                        let selector_id = key;
                        row.debug_selector(move || format!("container-row:{selector_id}"))
                            .cursor_pointer()
                            .relative()
                            // A ring drawn over the row rather than a border on
                            // it: a border takes layout space and would set the
                            // row's cells a pixel off the header's.
                            .when(on_cursor, |row| {
                                row.child(ui::inset_ring(cursor_border, px(0.)))
                            })
                            .when(selected, |row| row.bg(selected_background))
                            .on_click(move |event, window, cx| {
                                click
                                    .update(cx, |panel, cx| {
                                        panel.click_row(&clicked, event.modifiers(), window, cx)
                                    })
                                    .ok();
                            })
                            // `on_mouse_down(Right, ..)` rather than
                            // `on_right_click`, which only the buttons have.
                            // Stopped here so the empty-area menu behind the row
                            // does not open over this one.
                            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                                cx.stop_propagation();
                                menu.update(cx, |panel, cx| {
                                    panel.deploy_row_menu(
                                        resource.clone(),
                                        event.position,
                                        window,
                                        cx,
                                    )
                                })
                                .ok();
                            })
                            .into_any_element()
                    })
                    .header(header)
                    .uniform_list("container-list", count, move |range, _window, cx| {
                        range
                            .filter_map(|index| Some((index, resources.get(index)?)))
                            .map(|(index, resource)| {
                                let mut cells = render_row(resource, columns, cx);
                                let busy = busy_rows.get(&row_key(resource)).copied();
                                let compose = compose_contexts
                                    .as_ref()
                                    .and_then(|contexts| contexts.get(index));
                                if let Some(context) = compose {
                                    cells.push(render_compose_trailing(
                                        resource,
                                        context,
                                        busy,
                                        true,
                                        handle.clone(),
                                    ));
                                } else if has_trailing {
                                    cells.push(render_trailing(
                                        resource,
                                        actions,
                                        busy,
                                        logs,
                                        shell,
                                        removable,
                                        handle.clone(),
                                    ));
                                }
                                cells
                            })
                            .collect()
                    }),
            )
            .into_any_element()
    }

    /// What the engine said when it refused, and a way to dismiss it.
    ///
    /// A banner rather than a dialog: an action that failed has not broken
    /// anything, and a modal over a list somebody is reading is a worse
    /// interruption than the failure was. `stderr` is shown verbatim -- it comes
    /// from outside, so it is text and never interpreted.
    ///
    /// The shared `Banner` rather than a hand-drawn bar, so its severity colour,
    /// its icon and its padding come from the same place as every other banner
    /// in the app and cannot drift from them.
    fn render_error_banner(&self, error: &ContainerError, cx: &mut Context<Self>) -> AnyElement {
        error_banner("container-dismiss-error", error, cx, |this, cx| {
            this.dismiss_error(cx)
        })
    }

    fn render_config_error_banner(
        &self,
        error: &ContainerError,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        error_banner("container-dismiss-config-error", error, cx, |this, cx| {
            this.dismiss_config_error(cx)
        })
    }
}

/// The shared shape of both banners, so the two cannot drift apart in colour,
/// padding or the affordance that dismisses them.
fn error_banner(
    id: &'static str,
    error: &ContainerError,
    cx: &mut Context<ContainerPanel>,
    dismiss: impl Fn(&mut ContainerPanel, &mut Context<ContainerPanel>) + 'static,
) -> AnyElement {
    div()
        .flex_shrink_0()
        .p_1p5()
        .child(
            Banner::new()
                .severity(Severity::Error)
                .child(
                    Label::new(error.shown())
                        .size(LabelSize::Small)
                        .color(Color::Default),
                )
                .action_slot(
                    IconButton::new(id, IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .tooltip(|_window, cx| ui::Tooltip::simple(t("Dismiss"), cx))
                        .on_click(cx.listener(move |this, _, _window, cx| dismiss(this, cx))),
                ),
        )
        .into_any_element()
}

/// Empty is not a fault, and an empty list names what it would have held.
fn no_resources(kind: ResourceKind) -> &'static str {
    match kind {
        ResourceKind::Container => t("No containers"),
        ResourceKind::Image => t("No images"),
        ResourceKind::Volume => t("No volumes"),
        ResourceKind::Network => t("No networks"),
        ResourceKind::ComposeProject => t("No compose"),
        ResourceKind::Pod => t("No pods"),
    }
}

pub(crate) fn render_row(resource: &Resource, columns: &[&str], cx: &App) -> Vec<AnyElement> {
    let detail = |label: &str| {
        resource
            .detail
            .iter()
            .find(|(name, _)| *name == label)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    columns
        .iter()
        .map(|column| match *column {
            "" => state_dot(resource.state).into_any_element(),
            "Name" if is_service_row(resource) => div()
                .pl_4()
                .min_w_0()
                .overflow_hidden()
                .child(truncated_text(
                    cell_id(resource, column),
                    resource.name.clone(),
                    CellStyle::Name,
                    cx,
                ))
                .into_any_element(),
            "Name" => truncated_text(
                cell_id(resource, column),
                resource.name.clone(),
                CellStyle::Name,
                cx,
            ),
            // The columns that hold a reference or an address read as code.
            "Image" | "Ports" | "Mountpoint" => truncated_text(
                cell_id(resource, column),
                detail(column),
                CellStyle::Code,
                cx,
            ),
            "Status" => status_cell(cell_id(resource, column), detail(column), cx),
            "Dangling" => truncated_text(
                cell_id(resource, column),
                match detail(column).as_str() {
                    "yes" => t("yes").to_string(),
                    "no" => t("no").to_string(),
                    other => other.to_string(),
                },
                CellStyle::Plain,
                cx,
            ),
            other => truncated_text(
                cell_id(resource, column),
                detail(other),
                CellStyle::Plain,
                cx,
            ),
        })
        .collect()
}

/// The status, with its health word set apart in its own colour.
fn status_cell(id: SharedString, status: String, cx: &App) -> AnyElement {
    let (state, health) = split_health(&status);
    let Some((word, colour)) = health else {
        return truncated_text(id, status.clone(), CellStyle::Plain, cx);
    };
    let tooltip = SharedString::from(status.clone());
    h_flex()
        .id(id)
        .min_w_0()
        .overflow_hidden()
        .child(
            Label::new(state.to_string())
                .size(LabelSize::Small)
                .color(Color::Custom(ui::brand_text_secondary(cx)))
                .truncate(),
        )
        .child(
            div().flex_none().child(
                Label::new(format!(" \u{b7} {word}"))
                    .size(LabelSize::Small)
                    .color(colour),
            ),
        )
        .tooltip(move |_window, cx| ui::Tooltip::simple(tooltip.clone(), cx))
        .into_any_element()
}

fn cell_id(resource: &Resource, column: &str) -> SharedString {
    format!("container-cell-{}-{column}", row_key(resource)).into()
}

/// How a cell's text is set: the name stands out, a reference reads as code,
/// the rest is quiet.
#[derive(Clone, Copy)]
pub(crate) enum CellStyle {
    Name,
    Code,
    Plain,
}

/// Text that is cut with an ellipsis when its column is too narrow, and shows
/// all of itself on hover: container and image names are routinely longer than
/// the column, and the end is often the part that tells two of them apart.
pub(crate) fn truncated_text(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    style: CellStyle,
    cx: &App,
) -> AnyElement {
    let text = text.into();
    if text.is_empty() {
        return div().into_any_element();
    }
    let tooltip = text.clone();
    let label = Label::new(text).size(LabelSize::Small).truncate();
    let label = match style {
        CellStyle::Name => label.weight(gpui::FontWeight::MEDIUM),
        CellStyle::Code => label.data_font(cx).color(Color::Muted),
        CellStyle::Plain => label.color(Color::Custom(ui::brand_text_secondary(cx))),
    };
    div()
        .id(id)
        .min_w_0()
        .overflow_hidden()
        .child(label)
        .tooltip(move |_window, cx| ui::Tooltip::simple(tooltip.clone(), cx))
        .into_any_element()
}

/// Green for up, amber for frozen, muted for down, and nothing at all for
/// unknown.
///
/// A container whose state word this crate does not recognise gets no dot rather
/// than a grey one: a wrong dot beside a running container is worse than none.
pub(crate) fn state_dot(state: RunState) -> impl IntoElement {
    h_flex()
        .w_3()
        .justify_center()
        .when_some(state_dot_colour(state), |element, colour| {
            element.child(if state == RunState::Running {
                Indicator::dot().color(colour).glow()
            } else {
                Indicator::dot().color(colour)
            })
        })
}

/// The count beside the tabs: how many are running on the Containers tab,
/// where that is the number asked about, the plain total elsewhere, and
/// "shown/total" while a search narrows the list.
pub(crate) fn count_label(
    kind: ResourceKind,
    total: usize,
    running: usize,
    shown: Option<usize>,
) -> String {
    match shown {
        Some(shown) => format!("{shown}/{total}"),
        None if kind == ResourceKind::Container => tr!("{running} running", running),
        None => total.to_string(),
    }
}

/// The engine's status with its trailing health check taken off, and that
/// health word with the colour it is drawn in: docker prints
/// `Up 2 minutes (healthy)`, and the word is the part worth seeing at a glance.
pub(crate) fn split_health(status: &str) -> (&str, Option<(&str, Color)>) {
    let Some(inside) = status
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
    else {
        return (status, None);
    };
    let (state, word) = inside;
    let health = match word {
        "healthy" => ("healthy", Color::Success),
        "unhealthy" => ("unhealthy", Color::Error),
        "health: starting" => ("starting", Color::Warning),
        _ => return (status, None),
    };
    (state, Some(health))
}

fn state_dot_colour(state: RunState) -> Option<Color> {
    match state {
        RunState::Running => Some(Color::Success),
        // Not green: a paused container answers nothing, and a green dot beside
        // one would send somebody looking for the fault elsewhere.
        RunState::Paused => Some(Color::Warning),
        RunState::Stopped => Some(Color::Muted),
        RunState::Unknown => None,
    }
}

/// Everything the row can be asked to do: lifecycle buttons, then the two
/// terminals -- or, while something is running on it, a spinner saying what.
///
/// Busy replaces every button rather than only the lifecycle ones: `docker stop`
/// waits ten seconds before killing, and a removal leaves a row that is about to
/// be gone, so a terminal or a second remove aimed at it is a click that can only
/// fail.
///
/// Terminals last, and visually apart, because they are the two that open
/// something new rather than changing what is there.
pub(crate) fn render_trailing(
    resource: &Resource,
    actions: &'static [ResourceAction],
    busy: Option<Busy>,
    logs: bool,
    shell: bool,
    removable: bool,
    handle: gpui::WeakEntity<ContainerPanel>,
) -> AnyElement {
    if let Some(busy) = busy {
        return render_busy(&row_key(resource), busy);
    }
    let id_for_selector = row_key(resource);
    h_flex()
        .debug_selector(move || format!("container-row-buttons:{id_for_selector}"))
        .w_full()
        .justify_end()
        .gap_0p5()
        .child(render_actions(resource, actions, handle.clone()))
        .when(logs, |element| {
            let id = resource.id.clone();
            let name = resource.name.clone();
            let handle = handle.clone();
            element.child(
                IconButton::new(
                    SharedString::from(format!("logs-{}", resource.id)),
                    IconName::ListTree,
                )
                .icon_size(IconSize::Small)
                .tooltip(|_window, cx| ui::Tooltip::simple(t("Follow logs in a terminal"), cx))
                .on_click(move |_event, window, cx| {
                    handle
                        .update(cx, |panel, cx| {
                            panel.open_terminal(
                                TerminalIntent::FollowLogs,
                                id.clone(),
                                name.clone(),
                                window,
                                cx,
                            )
                        })
                        .ok();
                }),
            )
        })
        .when(shell, |element| {
            // Only where a shell can actually be entered: a stopped container has
            // no process to attach to, and offering it would be a button that
            // always fails.
            let enabled = resource.state != RunState::Stopped;
            let id = resource.id.clone();
            let name = resource.name.clone();
            let handle = handle.clone();
            element.when(enabled, |element| {
                element.child(
                    IconButton::new(
                        SharedString::from(format!("shell-{}", resource.id)),
                        IconName::Terminal,
                    )
                    .icon_size(IconSize::Small)
                    .tooltip(|_window, cx| ui::Tooltip::simple(t("Open a shell in a terminal"), cx))
                    .on_click(move |_event, window, cx| {
                        handle
                            .update(cx, |panel, cx| {
                                panel.open_terminal(
                                    TerminalIntent::Shell,
                                    id.clone(),
                                    name.clone(),
                                    window,
                                    cx,
                                )
                            })
                            .ok();
                    }),
                )
            })
        })
        .when(removable, |element| {
            let key = row_key(resource);
            let handle = handle.clone();
            element.child(
                IconButton::new(SharedString::from(format!("remove-{key}")), IconName::Trash)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Error)
                    .tooltip(|_window, cx| ui::Tooltip::simple(t("Remove\u{2026}"), cx))
                    // Opens the confirmation and nothing else. The button cannot
                    // remove anything; only a plan that got past the dialog can.
                    .on_click(move |_event, window, cx| {
                        handle
                            .update(cx, |panel, cx| panel.start_removal(&key, window, cx))
                            .ok();
                    }),
            )
        })
        .into_any_element()
}

/// The spinner and what it is doing, shared by the list row and the open row's
/// header so a start and a removal wait the same way.
pub(crate) fn render_busy(id: &str, busy: Busy) -> AnyElement {
    h_flex()
        .debug_selector({
            let id = id.to_string();
            move || format!("container-busy:{id}")
        })
        .gap_1()
        .items_center()
        .child(
            div()
                .debug_selector({
                    let id = id.to_string();
                    move || format!("container-busy-spinner:{id}")
                })
                .child(
                    Icon::new(IconName::LoadCircle)
                        .size(IconSize::Small)
                        .color(Color::Accent)
                        // Keyed by the resource, not by its position: a row above
                        // this one going away shifts every position, and a
                        // position-keyed animation would restart the rotation of
                        // rows still working.
                        .with_keyed_rotate_animation(
                            (
                                gpui::ElementId::from("container-busy-spinner"),
                                SharedString::from(id.to_string()),
                            ),
                            2,
                        ),
                ),
        )
        .child(
            Label::new(busy.progress_label())
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .into_any_element()
}

fn render_actions(
    resource: &Resource,
    actions: &'static [ResourceAction],
    handle: gpui::WeakEntity<ContainerPanel>,
) -> AnyElement {
    h_flex()
        .gap_0p5()
        .children(actions.iter().copied().filter_map(|action| {
            if !action_is_useful(action, resource.state) {
                return None;
            }
            let icon = action_icon(action);
            let id = resource.id.clone();
            let handle = handle.clone();
            Some(
                IconButton::new(
                    SharedString::from(format!("act-{}-{}", action.label(), resource.id)),
                    icon,
                )
                .icon_size(IconSize::Small)
                .tooltip(move |_window, cx| ui::Tooltip::simple(translate(action.label()), cx))
                .on_click(move |_event, _window, cx| {
                    handle
                        .update(cx, |panel, cx| panel.act(action, id.clone(), cx))
                        .ok();
                }),
            )
        }))
        .into_any_element()
}

/// The glyph for an action, on the row's buttons and in its menu alike.
pub(crate) fn action_icon(action: ResourceAction) -> IconName {
    match action {
        ResourceAction::Start => IconName::PlayFilled,
        // `Power` rather than a square: this crate's icon set has no stop glyph,
        // and a power symbol reads as "turn it off" without pretending to be a
        // media control.
        ResourceAction::Stop => IconName::Power,
        ResourceAction::Restart => IconName::RotateCw,
        ResourceAction::Pause => IconName::DebugPause,
        // The same glyph as Start, and deliberately: to a person both buttons
        // mean "make it run again". Which verb the engine wants is the backend's
        // business, and the tooltip says "Resume".
        ResourceAction::Unpause => IconName::PlayFilled,
    }
}

/// Whether an action is worth offering on a resource in this state.
///
/// Not cosmetics -- it is the engine's refusals written down. `docker start` on
/// a paused container, `docker pause` on a stopped one and `docker unpause` on a
/// running one are all errors, so a button drawn in those states is a button
/// that can only ever fail.
///
/// `Unknown` keeps the three that are merely pointless when wrong (Start, Stop,
/// Restart) and loses the two that are certain to fail: with the state unread,
/// guessing which way to freeze it is guessing, and guessing the pause pair
/// wrong is guaranteed rather than possible.
pub(crate) fn action_is_useful(action: ResourceAction, state: RunState) -> bool {
    match (action, state) {
        (ResourceAction::Start, RunState::Running | RunState::Paused) => false,
        (ResourceAction::Stop, RunState::Stopped) => false,
        (ResourceAction::Restart, RunState::Stopped) => false,
        (ResourceAction::Pause, state) => state == RunState::Running,
        (ResourceAction::Unpause, state) => state == RunState::Paused,
        _ => true,
    }
}

impl Render for ContainerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Scoped here rather than inherited from the workspace: the floating
        // window this panel can open in has no workspace root above it.
        let (ui_font, ui_font_size) = theme_settings::ui_font_and_size(cx);
        ui::utils::WithRemSize::new(ui_font_size)
            .font(ui_font)
            .size_full()
            .child(self.render_contents(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dot_is_green_for_running_amber_for_paused_muted_for_stopped_and_absent_otherwise() {
        assert_eq!(state_dot_colour(RunState::Running), Some(Color::Success));
        assert_eq!(state_dot_colour(RunState::Paused), Some(Color::Warning));
        assert_eq!(state_dot_colour(RunState::Stopped), Some(Color::Muted));
        assert_eq!(state_dot_colour(RunState::Unknown), None);
    }

    #[test]
    fn the_containers_tab_counts_what_is_running() {
        assert_eq!(
            count_label(ResourceKind::Container, 60, 42, None),
            "42 running"
        );
        assert_eq!(
            count_label(ResourceKind::Container, 60, 0, None),
            "0 running"
        );
        assert_eq!(count_label(ResourceKind::Image, 12, 0, None), "12");
        assert_eq!(
            count_label(ResourceKind::Container, 60, 42, Some(3)),
            "3/60"
        );
    }

    #[test]
    fn the_health_word_is_split_off_the_status_and_coloured() {
        assert_eq!(
            split_health("Up 2 minutes (healthy)"),
            ("Up 2 minutes", Some(("healthy", Color::Success)))
        );
        assert_eq!(
            split_health("Up 3 hours (unhealthy)"),
            ("Up 3 hours", Some(("unhealthy", Color::Error)))
        );
        assert_eq!(
            split_health("Up 5 seconds (health: starting)"),
            ("Up 5 seconds", Some(("starting", Color::Warning)))
        );
        assert_eq!(
            split_health("Exited (0) 3 hours ago"),
            ("Exited (0) 3 hours ago", None)
        );
        assert_eq!(split_health("Up 2 minutes"), ("Up 2 minutes", None));
        assert_eq!(split_health(""), ("", None));
    }
}
