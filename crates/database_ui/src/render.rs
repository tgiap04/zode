use crate::database_panel::DatabasePanel;
use crate::panel_layout::{DraggedSplit, Split};
use crate::panel_queries::RunScope;
use crate::query::QueryState;
use gpui::{Context, DragMoveEvent, FontWeight, Window, uniform_list};
use i18n::t;
use ui::design_metrics::database as database_metrics;
use ui::design_metrics::empty_state as metrics;
use ui::{ContextMenu, PopoverMenu, Tooltip, icon_tile, prelude::*};
use zode_actions::database as actions;

/// The SQL box's text, from the design.
const SQL_FONT_SIZE: f32 = 12.5;
const SQL_LINE_HEIGHT: f32 = 1.6;

impl DatabasePanel {
    fn render_contents(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_result_columns(cx);
        self.sync_sql_editor_font(cx);
        // No surface card here. `Dock::render` draws one -- the inset, the
        // rounding, the border and the background -- around *every* dock,
        // own columns included, and full screen still goes through it
        // (`render_window_filling_column` calls `render_dock`). This drew a
        // second one inside it, which is the two borders you could count on the
        // column's edge. The comment that used to sit here claimed the dock left
        // its chrome off for an own column; that stopped being true when the
        // card moved into `Dock::render`, and the claim outlived it.
        v_flex()
            .key_context("DatabasePanel")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &actions::RunQuery, window, cx| {
                this.run_query(RunScope::Statement, window, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::RunAll, window, cx| {
                this.run_query(RunScope::All, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &actions::ShowQueryHistory, window, cx| {
                    this.show_query_history(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::CancelQuery, _window, cx| this.cancel_query(cx)),
            )
            .on_action(
                cx.listener(|this, _: &actions::NextPage, window, cx| this.page(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &actions::PreviousPage, window, cx| {
                this.page(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &actions::CopyResultsAsCsv, _window, cx| {
                    this.copy_page_as_csv(cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ShareResultAsLink, window, cx| {
                    this.share_result_as_link(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::RefreshDatabase, _window, cx| {
                    this.refresh_active(cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::CopySelection, _window, cx| {
                    this.copy_selection(cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::SelectAllRows, _window, cx| {
                    this.select_all_rows(cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ToggleFilterBar, window, cx| {
                    this.toggle_filter_bar(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, _window, cx| this.move_selection(1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _window, cx| {
                this.move_selection(-1, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::SaveChanges, window, cx| {
                this.request_save(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &actions::DiscardChanges, window, cx| {
                    this.discard_changes(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &actions::EditCell, window, cx| {
                this.edit_selected_cell(window, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::SetCellNull, _window, cx| {
                this.set_selected_cell_null(cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                if this.close_row_detail(cx) {
                    return;
                }
                // Escape on a grid with edits waiting asks before it throws
                // them away. Only there: in the statement box, the tree or the
                // filter bar it is about what is being typed in them.
                if this.results_focus.contains_focused(window, cx) && this.has_unsaved_edits(cx) {
                    this.confirm_discard(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .size_full()
            .min_h_0()
            // For the measuring canvas below, which is positioned against this.
            .relative()
            .overflow_hidden()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DraggedSplit>, _window, cx| {
                    this.on_split_dragged(event, cx);
                }),
            )
            // Standing on its own, the view has to know how wide it is before it
            // can decide how to lay itself out, and nothing tells it -- a tab is
            // as wide as its pane and a window as wide as it was dragged. A
            // `canvas` is the only place a real width can be read, so it is read
            // there and used on the next frame.
            .child({
                let this = cx.entity().downgrade();
                gpui::canvas(
                    move |bounds: gpui::Bounds<Pixels>, _window, cx: &mut App| {
                        let width = bounds.size.width;
                        // Deferred rather than applied here: this runs inside the
                        // prepaint of the very view it would update, and the width
                        // is wanted for the *next* frame anyway.
                        cx.defer(move |cx| {
                            this.update(cx, |this, cx| {
                                this.note_measured_width(width, cx);
                            })
                            .ok();
                        });
                    },
                    |_, _, _, _| {},
                )
                // Absolute and full size, so it measures the container it
                // overlays and claims no room. Drawn first, so it paints under
                // everything and cannot come between the pointer and a button.
                .absolute()
                .size_full()
            })
            .child(self.render_header(cx))
            .map(|element| {
                if self.connections.is_empty() {
                    element.child(self.render_empty(cx))
                } else if self.side_by_side() {
                    element.child(self.render_side_by_side(window, cx))
                } else {
                    element
                        .child(self.render_tree(cx))
                        // The SQL buffer and the grid appear only once there is a
                        // connection to run against: two empty boxes above an
                        // unconfigured tree read as broken rather than as waiting.
                        .when(self.active.is_some(), |element| {
                            element
                                .child(self.render_split_handle(Split::TreeAndSql, cx))
                                .child(self.render_sql(window, cx))
                                .child(self.render_split_handle(Split::SqlAndResults, cx))
                                .child(self.render_result_area(true, window, cx))
                        })
                }
            })
            .children(self.render_history_popover(cx))
            // Deferred and anchored at the pointer, so the menu is not clipped by
            // the tree's own scroll area.
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                gpui::deferred(
                    gpui::anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl DatabasePanel {
    /// The table list on the left; the rows above the statement on the right.
    ///
    /// Deliberately not the column's own order. Stacked in a column, the tree
    /// reads first because it is what you act on; given the window, the rows are
    /// what you came to read, so they take the top and the height nobody has to
    /// drag back. The statement sits under them, where it is typed into.
    ///
    /// The wide layout: the table list beside the data rather than above it.
    ///
    /// Everything on the right is drawn whether or not a connection is open. At
    /// this width they are the layout that was asked for, and the data view says
    /// in words that it is waiting for a table.
    fn render_side_by_side(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(self.render_tree(cx))
            .child(self.render_split_handle(Split::TreeAndBody, cx))
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .child(self.render_result_area(false, window, cx))
                    .child(self.render_split_handle(Split::SqlAndResults, cx))
                    .child(self.render_sql(window, cx)),
            )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_run = self.active.is_some();
        let running = matches!(self.query, QueryState::Running { .. });
        // Where the reader is, on the left, the way a macOS toolbar names its
        // document: the connection with a dot for its state, then the table
        // open in it. The tab above already says "Database", so this does not.
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        let location = self
            .active
            .and_then(|index| self.connections.get(index))
            .map(|node| {
                let dot = match node.state {
                    crate::database_panel::NodeState::Connected(_) => status.success,
                    crate::database_panel::NodeState::Connecting => status.warning,
                    crate::database_panel::NodeState::Failed(_) => status.error,
                    crate::database_panel::NodeState::Idle => colors.icon_muted,
                };
                // The table whose rows are on screen, else the one described
                // in the tree: a table opened for its data has no `open_table`.
                let place = match &self.query {
                    QueryState::Done(page) => page
                        .browse
                        .as_ref()
                        .map(|browse| (Some(browse.schema.clone()), browse.table.clone())),
                    _ => None,
                }
                .or_else(|| {
                    self.open_table
                        .as_ref()
                        .map(|open| (None, open.table.clone()))
                });
                let slash = || {
                    Label::new("/")
                        .size(LabelSize::Small)
                        .color(Color::Disabled)
                };
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .child(div().flex_none().size(px(7.)).rounded_full().bg(dot))
                    .child(
                        Label::new(node.config.name.clone())
                            .size(LabelSize::Small)
                            .weight(FontWeight::MEDIUM)
                            .truncate(),
                    )
                    .when_some(place, |location, (schema, table)| {
                        location
                            .when_some(
                                schema.filter(|schema| !schema.is_empty()),
                                |location, schema| {
                                    location.child(slash()).child(
                                        Label::new(schema)
                                            .size(LabelSize::Small)
                                            .color(Color::Custom(ui::brand_text_secondary(cx)))
                                            .truncate(),
                                    )
                                },
                            )
                            .child(slash())
                            .child(
                                Label::new(table)
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::MEDIUM)
                                    .truncate(),
                            )
                    })
            });
        h_flex()
            .flex_none()
            .w_full()
            .h(rems_from_px(database_metrics::TOOLBAR_HEIGHT))
            .px(rems_from_px(database_metrics::STATUS_BAR_PADDING_X))
            .gap_2()
            .justify_between()
            .bg(colors.panel_background)
            .border_b_1()
            .border_color(colors.border)
            .child(h_flex().flex_1().min_w_0().children(location))
            .child(
                h_flex()
                    .flex_none()
                    .gap_0p5()
                    // The one action this toolbar exists for, so it is the one
                    // control drawn as a button with words and the brand fill.
                    .when(can_run, |element| {
                        element
                            .child(
                                Button::new("database-run", t("Run"))
                                    .style(ButtonStyle::Brand)
                                    .label_size(LabelSize::Small)
                                    .start_icon(
                                        Icon::new(IconName::PlayFilled).size(IconSize::XSmall),
                                    )
                                    .key_binding(ui::KeyBinding::for_action_in(
                                        &actions::RunQuery,
                                        &self.focus_handle,
                                        cx,
                                    ))
                                    .loading(running)
                                    .tooltip(|_window, cx| {
                                        Tooltip::for_action(
                                            t("Run Statement"),
                                            &actions::RunQuery,
                                            cx,
                                        )
                                    })
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.run_query(RunScope::Statement, window, cx);
                                    })),
                            )
                            .child(div().w_px().h_4().mx_1().bg(colors.border))
                    })
                    .when(can_run, |element| {
                        element.child(
                            IconButton::new("database-history", IconName::Clock)
                                .icon_size(IconSize::Small)
                                .toggle_state(self.history_popover.is_some())
                                // Bordered while its popover is open, so the
                                // popover reads as coming from this button.
                                .when(self.history_popover.is_some(), |button| {
                                    button.style(ButtonStyle::Outlined)
                                })
                                .tooltip(|_window, cx| {
                                    Tooltip::for_action(
                                        t("Query History"),
                                        &actions::ShowQueryHistory,
                                        cx,
                                    )
                                })
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.show_query_history(window, cx);
                                })),
                        )
                    })
                    // Called directly rather than dispatched, like Run above:
                    // a click does not move focus into the panel, and an action
                    // dispatched from here would never reach its handler.
                    .child(
                        IconButton::new("database-refresh", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            // A schema read still out for the open connection.
                            .loading(
                                self.active
                                    .and_then(|index| self.connections.get(index))
                                    .is_some_and(|node| node.schemas_load != 0),
                            )
                            .disabled(!can_run)
                            .tooltip(|_window, cx| {
                                Tooltip::for_action(t("Refresh"), &actions::RefreshDatabase, cx)
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.refresh_active(cx);
                            })),
                    )
                    // The one place left to go: a window of its own. There is
                    // no full-screen button (a tab already fills its pane, and
                    // the pane has its own zoom) and no open-in-a-tab button
                    // (this *is* the tab).
                    //
                    // Dispatched rather than called, for the reason spelled out
                    // on the add-connection button below: the workspace action is
                    // the one road, so the button and a keybinding cannot drift
                    // apart.
                    .child(
                        IconButton::new("database-open-in-window", IconName::OpenNewWindow)
                            .icon_size(IconSize::Small)
                            .tooltip(|_window, cx| {
                                Tooltip::for_action(
                                    t("Open in a Floating Window"),
                                    &actions::OpenInFloatingWindow,
                                    cx,
                                )
                            })
                            .on_click(|_event, window, cx| {
                                window.dispatch_action(Box::new(actions::OpenInFloatingWindow), cx)
                            }),
                    )
                    // One `+` for every way a connection arrives: typed into
                    // the dialog, or picked from disk. Each entry dispatches
                    // the workspace action, the one road to it.
                    .child(
                        PopoverMenu::new("database-add-menu")
                            .trigger_with_tooltip(
                                IconButton::new("database-add-connection", IconName::Plus)
                                    .icon_size(IconSize::Small),
                                Tooltip::text(t("Add Connection")),
                            )
                            .anchor(gpui::Anchor::TopRight)
                            .menu(|window, cx| {
                                Some(ContextMenu::build(window, cx, |menu, _, _| {
                                    menu.action(
                                        t("Add Connection…"),
                                        Box::new(actions::AddConnection),
                                    )
                                    .separator()
                                    .action(
                                        t("Open Database File…"),
                                        Box::new(actions::OpenDatabaseFile),
                                    )
                                    .action(
                                        t("Open Folder…"),
                                        Box::new(actions::OpenDatabaseFolder),
                                    )
                                }))
                            }),
                    ),
            )
    }

    fn render_empty(&self, cx: &App) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "database-empty".into())
            .size_full()
            .items_center()
            .justify_center()
            .p_4()
            .gap(px(metrics::GAP))
            .child(
                icon_tile(
                    IconName::Database,
                    px(metrics::TILE),
                    px(metrics::TILE_RADIUS),
                    metrics::TILE_ICON,
                    cx,
                )
                .debug_selector(|| "database-empty-tile".into()),
            )
            .child(
                v_flex()
                    .items_center()
                    .gap(px(metrics::TEXT_GAP))
                    .child(
                        Label::new(t("No database connections"))
                            .size(LabelSize::Custom(rems_from_px(metrics::TITLE_SIZE)))
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(t(
                            "Connect a database to browse its tables and run queries.",
                        ))
                        .size(LabelSize::Custom(rems_from_px(metrics::BODY_SIZE)))
                        .color(Color::Muted),
                    ),
            )
            .child(
                Button::new("database-empty-add", t("Add a Connection"))
                    .style(ButtonStyle::Brand)
                    .size(ButtonSize::Large)
                    .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                    .on_click(|_event, window, cx| {
                        window.dispatch_action(Box::new(actions::AddConnection), cx)
                    }),
            )
            .child(
                h_flex()
                    .gap(px(metrics::BUTTON_GAP))
                    .child(
                        Button::new("database-empty-open-file", t("Open File…"))
                            .style(ButtonStyle::Outlined)
                            .size(ButtonSize::Medium)
                            .start_icon(Icon::new(IconName::File).size(IconSize::Small))
                            .on_click(|_event, window, cx| {
                                window.dispatch_action(Box::new(actions::OpenDatabaseFile), cx)
                            }),
                    )
                    .child(
                        Button::new("database-empty-open-folder", t("Open Folder…"))
                            .style(ButtonStyle::Outlined)
                            .size(ButtonSize::Medium)
                            .start_icon(Icon::new(IconName::Folder).size(IconSize::Small))
                            .on_click(|_event, window, cx| {
                                window.dispatch_action(Box::new(actions::OpenDatabaseFolder), cx)
                            }),
                    ),
            )
    }

    /// Virtualised: a Postgres with a few thousand tables is one connection
    /// away, and drawing every row of it each frame is not an option.
    ///
    /// The parent is a `v_flex` with `min_h_0`, not a bare `div()`: `div()` lays
    /// out as a row, and `uniform_list` has no intrinsic height -- under one it
    /// draws full width and zero rows, silently and without a panic.
    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.side_by_side() || self.active.is_none() {
            self.drawn_tree_height.clear();
        }
        let rows = self.rows();
        let count = rows.len();
        let rows = std::rc::Rc::new(rows);

        // Fixed once there is something below it, flexible when there is not:
        // the results are the only region that should absorb a resized window,
        // and a tree sharing that job would move every time the grid did.
        //
        // `h(..)` without `flex_none`, so a panel too short for both still
        // shrinks the tree rather than pushing the grid out of sight.
        //
        // Full screen turns that on its side -- a fixed width, the full height,
        // and `flex_none` because a row would otherwise squeeze it to fit the
        // grid beside it. It stays a `v_flex` with `min_h_0` in both: the list
        // inside has no intrinsic height, and under a row parent it would draw
        // full width and zero rows, silently and without a panic.
        v_flex()
            .map(|tree| {
                // `side_by_side()` and not `full_screen`: the question here is
                // which way this region is laid out, and full screen is only one
                // of the two ways to arrive at the sideways answer -- a tab and a
                // window of their own get there by being wide. Reading the flag
                // instead sent every standalone view down the column's branch,
                // where `flex_1` under the row parent above did exactly what the
                // comment warns of: full width, zero rows, no panic.
                if self.side_by_side() {
                    tree.w(crate::panel_layout::fitted_tree_width(
                        self.tree_width,
                        self.measured_width,
                    ))
                    .h_full()
                    .flex_none()
                    .bg(cx.theme().colors().panel_background)
                    .border_r_1()
                    .border_color(cx.theme().colors().border)
                } else if self.active.is_some() {
                    tree.h(self.tree_height)
                        .child(self.drawn_tree_height.measure())
                } else {
                    tree.flex_1()
                }
            })
            .min_h_0()
            .debug_selector(|| "database-tree-column".into())
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .p_1()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    // The editor propagates `Cancel` when it has nothing of its
                    // own to dismiss, so a bubbled one means escape was pressed
                    // in this box. Cleared only if there is something to clear:
                    // otherwise escape belongs to whatever is above the panel.
                    .on_action(
                        cx.listener(|this, _: &editor::actions::Cancel, window, cx| {
                            if this.tree_filter.is_active() {
                                this.tree_filter_input
                                    .update(cx, |input, cx| input.clear(window, cx));
                            } else {
                                cx.propagate();
                            }
                        }),
                    )
                    .child(self.tree_filter_input.clone()),
            )
            .child(
                div().flex_1().min_h_0().w_full().child(
                    uniform_list(
                        "database-tree",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                            range
                                .filter_map(|index| {
                                    rows.get(index)
                                        .map(|row| this.render_row(index, row, window, cx))
                                })
                                .collect()
                        }),
                    )
                    .size_full(),
                ),
            )
    }

    fn render_sql(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // `h(..)` without `flex_none`, the way the tree is: a statement dragged
        // taller than the panel has room for gives way instead of running past
        // its bottom edge, where the editor's last lines could never be
        // scrolled into view. Not below the height a drag stops at, though:
        // shorter is a box with no line left to type in.
        v_flex()
            .h(self.sql_height)
            .w_full()
            .min_h(crate::panel_layout::MIN_REGION_HEIGHT)
            // Measured here, and the border drawn inside: a canvas measures
            // within its parent's border, and `h(..)` is to its outer edge.
            .child(self.drawn_sql_height.measure())
            .debug_selector(|| "database-query-input".into())
            .child(
                div()
                    .size_full()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .pt_1()
                    .overflow_hidden()
                    .child(self.sql_editor.clone()),
            )
    }

    /// Draws the statement in the data font at the design's 12.5px, following
    /// the setting when it changes: an embedded editor otherwise takes the
    /// buffer font.
    fn sync_sql_editor_font(&mut self, cx: &mut Context<Self>) {
        let style = ui::data_font_text_style(px(SQL_FONT_SIZE), SQL_LINE_HEIGHT, cx);
        if self.sql_editor_style.as_ref() == Some(&style) {
            return;
        }
        self.sql_editor_style = Some(style.clone());
        self.sql_editor.update(cx, |editor, cx| {
            editor.set_text_style_refinement(style);
            cx.notify();
        });
    }

    /// `divider_above` because the same region sits under the scratch buffer in
    /// the column and above it in full screen, and the line belongs between them
    /// once rather than on both sides of it.
    fn render_result_area(
        &self,
        divider_above: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_h(crate::panel_layout::MIN_RESULTS_HEIGHT)
            .w_full()
            .when(divider_above, |element| {
                element
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
            })
            .debug_selector(|| "database-data-view".into())
            .child(self.render_results(window, cx))
    }
}

impl Render for DatabasePanel {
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
