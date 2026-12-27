//! Drawing the add-connection dialog.
//!
//! Split from its state so neither file has to be read to change the other:
//! which fields this form shows is decided by whichever driver was chosen, and
//! none of that decision is here.

use crate::connection_modal::{ConnectionModal, Step, TestState};
use crate::driver_registry::{self, CatalogueEntry};
use gpui::{ClickEvent, Entity, Focusable as _, FontWeight, Render, Window};
use i18n::{t, tr};
use ui::{
    Chip, CommonAnimationExt as _, KeyBinding, ListItem, ListSubHeader, Modal, ModalFooter,
    ModalHeader, ProgressBar, Section, Tooltip, brand_text_secondary, prelude::*,
};
use ui_input::InputField;

/// Wide enough for a description to sit on one line beside its name, which is
/// the whole reason the descriptions are there.
const DIALOG_WIDTH: f32 = 600.;
const TITLE_BAR_HEIGHT: f32 = 38.;
const TITLE_BAR_PADDING_X: f32 = 14.;
const ENGINE_ROW_HEIGHT: f32 = 44.;
const ENGINE_ROW_RADIUS: f32 = 9.;
const ENGINE_TILE_SIZE: f32 = 30.;
const ENGINE_TILE_RADIUS: f32 = 8.;
const OTHER_WAYS_HEIGHT: Rems = rems(2.5);
const DIALOG_MAX_HEIGHT: Rems = rems(40.);
/// About seven rows. Past that the list scrolls rather than the dialog growing
/// until it outruns a laptop screen.
/// What the engine list keeps of the dialog's height once the title bar and
/// the other-ways row have theirs. The list is the one part that scrolls, so it
/// is the part that gives way: taking the room from the ceiling instead let the
/// dialog outgrow a short window and clip the footer, its only way forward.
const LIST_HEIGHT: Rems = rems(22.5 - 2.25 - 2.5);

impl Render for ConnectionModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("DatabaseConnectionModal")
            .track_focus(&self.focus_handle)
            .debug_selector(|| "database-dialog".into())
            .elevation_3(cx)
            .occlude()
            .w(rems_from_px(DIALOG_WIDTH))
            .max_h(DIALOG_MAX_HEIGHT)
            .on_action(cx.listener(|this, _: &menu::Cancel, _window, cx| this.cancel(cx)))
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| match this.step {
                    Step::PickEngine => this.advance(window, cx),
                    _ => this.save(true, window, cx),
                }),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, _window, cx| this.select_next(true, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _window, cx| {
                this.select_next(false, cx)
            }))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.render_title_bar(cx))
            // `Modal` is `size_full`: drawn straight under the title bar it
            // would take the whole dialog's height again and push its own
            // footer out of the bottom by exactly the title bar's height. In a
            // box that takes what the title bar leaves, it fits.
            .child(div().flex_1().min_h_0().child(match &self.step {
                Step::PickEngine => self.render_picker(cx).into_any_element(),
                _ => self.render_form(cx).into_any_element(),
            }))
    }
}

impl ConnectionModal {
    /// The bar over the dialog: the step's name in muted type on the editor fill,
    /// and the close button at the right.
    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title: SharedString = match self.engine() {
            Some(engine) => tr!("New {name} Connection", name = engine.name).into(),
            None => t("New Connection").into(),
        };
        let colors = cx.theme().colors();
        h_flex()
            .debug_selector(|| "database-title-bar".into())
            .h(rems_from_px(TITLE_BAR_HEIGHT))
            .flex_none()
            .px(rems_from_px(TITLE_BAR_PADDING_X))
            .bg(colors.editor_background)
            .border_b_1()
            .border_color(colors.border)
            .child(
                Label::new(title)
                    .size(LabelSize::Small)
                    .weight(FontWeight::MEDIUM)
                    .color(Color::Muted)
                    .truncate(),
            )
            .child(
                div().ml_auto().child(
                    IconButton::new("database-dialog-close", IconName::Close)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text(t("Cancel")))
                        .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| this.cancel(cx))),
                ),
            )
    }
}

/// A failure in the words the driver or the form used, with the glyph that says
/// it is one.
pub(crate) fn inline_error(message: impl Into<SharedString>) -> impl IntoElement {
    h_flex()
        .gap_1p5()
        .items_center()
        .child(
            Icon::new(IconName::XCircle)
                .size(IconSize::XSmall)
                .color(Color::Error),
        )
        .child(
            div().min_w_0().child(
                Label::new(message)
                    .size(LabelSize::Small)
                    .color(Color::Error),
            ),
        )
}

impl ConnectionModal {
    /// What Enter will do, shown on the button that does it.
    ///
    /// Looked up from wherever focus really is: in the first step that is the
    /// search field, in the second the name field, and a binding resolved from
    /// the dialog's own handle would find none of them.
    fn confirm_hint(&self, cx: &App) -> KeyBinding {
        KeyBinding::for_action_in(&menu::Confirm, &self.focus_handle(cx), cx)
            .size(rems_from_px(12.))
    }

    // ---- First screen: choose an engine -------------------------------------

    fn render_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.matches(cx);
        let mut groups: Vec<(SharedString, Vec<(usize, CatalogueEntry)>)> = Vec::new();
        for (index, engine) in rows {
            let entry = (index, engine.clone());
            match groups.last_mut() {
                Some((name, members)) if *name == engine.group => members.push(entry),
                _ => groups.push((engine.group.clone(), vec![entry])),
            }
        }

        // Built eagerly into owned elements rather than inside `.children(..)`:
        // a closure there would have to hold `self` and `cx` while returning
        // something that borrows them, which is exactly what it cannot do.
        let mut list: Vec<AnyElement> = Vec::new();
        for (group, members) in groups.iter() {
            list.push(
                ListSubHeader::new(group.clone())
                    .inset(true)
                    .into_any_element(),
            );
            for (index, engine) in members {
                list.push(self.render_engine(*index, engine, cx));
            }
        }

        let results = if groups.is_empty() {
            v_flex()
                .h(LIST_HEIGHT)
                .items_center()
                .justify_center()
                .child(
                    Label::new(t("No database matches that search"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element()
        } else {
            // `overflow_y_scroll` needs the element to carry an id: the
            // scroll offset is state, and state needs somewhere to live
            // across frames.
            v_flex()
                .id("database-engine-list")
                .debug_selector(|| "database-engine-list".into())
                .h(LIST_HEIGHT)
                .min_h_0()
                .overflow_y_scroll()
                .children(list)
                .into_any_element()
        };

        // Said in a remote window because everything below is about that host:
        // which drivers it has, and where a download lands.
        let (headline, description) = match self.drivers.host_name() {
            Some(host_name) => (
                tr!("Choose a Database on {host_name}", host_name),
                tr!(
                    "Drivers run on {host_name}, so localhost, sockets and files are its own.",
                    host_name
                ),
            ),
            None => (
                t("Choose a Database").to_string(),
                t("Pick the type of database you want to connect to.").to_string(),
            ),
        };
        Modal::new("database-picker", None)
            .header(
                ModalHeader::new()
                    .child(Headline::new(headline).size(HeadlineSize::Medium))
                    .description(description),
            )
            .section(Section::new().child(self.search_editor.clone()))
            .section(Section::new().padded(false).child(results))
            .when_some(self.error.clone(), |modal, error| {
                modal.section(Section::new().child(inline_error(error)))
            })
            .section(
                Section::new()
                    .padded(false)
                    .child(self.render_other_ways(cx)),
            )
            .footer(self.render_picker_footer(cx))
    }

    fn render_engine(
        &self,
        index: usize,
        engine: &CatalogueEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = index == self.selected;
        let installed = engine.installed;
        // Dimmed rather than hidden or unclickable: it can still be selected
        // and read, and the Continue button is where it says why not.
        let text = if installed {
            Color::Default
        } else {
            Color::Muted
        };

        let tile = h_flex()
            .size(rems_from_px(ENGINE_TILE_SIZE))
            .flex_none()
            .justify_center()
            .rounded(px(ENGINE_TILE_RADIUS))
            .bg(cx.theme().colors().element_background)
            .border_1()
            .border_color(cx.theme().colors().border_selected)
            .child(
                Icon::new(IconName::Database)
                    .size(IconSize::Small)
                    .color(if installed {
                        Color::Accent
                    } else {
                        Color::Muted
                    }),
            );

        ListItem::new(("database-engine", index))
            .inset(true)
            .menu_entry(ENGINE_ROW_HEIGHT, ENGINE_ROW_RADIUS)
            .toggle_state(selected)
            .start_slot(tile)
            .child(
                v_flex()
                    .when(index == 0, |column| {
                        column.debug_selector(|| "database-engine-text".into())
                    })
                    // A truncating label asks for no width of its own, so
                    // without a share of the row the column measures as just
                    // its ellipsis.
                    .flex_1()
                    .min_w_0()
                    .child(
                        Label::new(engine.name.clone())
                            .weight(FontWeight::MEDIUM)
                            .color(text)
                            .truncate(),
                    )
                    .child(
                        Label::new(engine.description.clone())
                            .size(LabelSize::Custom(rems_from_px(11.5)))
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .end_slot(
                h_flex()
                    .gap_0p5()
                    .when(engine.downloaded, |element| {
                        let engine = engine.clone();
                        element.child(
                            IconButton::new(
                                ("database-engine-remove-driver", index),
                                IconName::Trash,
                            )
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text(if engine.hand_placed {
                                t("Remove the driver")
                            } else {
                                t("Remove the downloaded driver")
                            }))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    // The row underneath selects on click; this one only
                                    // removes.
                                    cx.stop_propagation();
                                    this.remove_driver(engine.clone(), window, cx);
                                },
                            )),
                        )
                    })
                    .when(!installed, |element| {
                        // Zode bundles no drivers, so "not installed" is the ordinary
                        // state of an engine nobody has used yet -- and for the ones
                        // Zode publishes it is one button away from being untrue.
                        let text = if driver_registry::is_publishable(&engine.driver) {
                            t("Not Downloaded")
                        } else {
                            t("No Driver")
                        };
                        element.child(Chip::new(text))
                    }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select(index, cx);
                // A double click is the same decision made twice, so it may as
                // well be the one that moves on.
                if event.click_count() > 1 {
                    this.advance(window, cx);
                }
            }))
            .into_any_element()
    }

    /// The ways in that skip the engine list: a URL, a database file, or a
    /// folder of them. A row of their own above the footer, so the footer keeps
    /// only what ends the dialog.
    fn render_other_ways(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .h(OTHER_WAYS_HEIGHT)
            .px(DynamicSpacing::Base12.rems(cx))
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                Label::new(t("Or connect from"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("database-import-url", t("Import from URL…"))
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Compact)
                            .label_size(LabelSize::Small)
                            .color(Color::Custom(brand_text_secondary(cx)))
                            .start_icon(Icon::new(IconName::Link).size(IconSize::Small))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.import_from_url(window, cx);
                            })),
                    )
                    // Closes the dialog first: the file picker and anything it
                    // opens take over from here, and a dialog left behind would
                    // be one more thing to dismiss.
                    .child(
                        Button::new("database-open-file", t("Open File…"))
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Compact)
                            .label_size(LabelSize::Small)
                            .color(Color::Custom(brand_text_secondary(cx)))
                            .start_icon(Icon::new(IconName::File).size(IconSize::Small))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.cancel(cx);
                                window.dispatch_action(
                                    Box::new(zode_actions::database::OpenDatabaseFile),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("database-open-folder", t("Open Folder…"))
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Compact)
                            .label_size(LabelSize::Small)
                            .color(Color::Custom(brand_text_secondary(cx)))
                            .start_icon(Icon::new(IconName::Folder).size(IconSize::Small))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.cancel(cx);
                                window.dispatch_action(
                                    Box::new(zode_actions::database::OpenDatabaseFolder),
                                    cx,
                                );
                            })),
                    ),
            )
    }

    fn render_picker_footer(&self, cx: &mut Context<Self>) -> ModalFooter {
        let selected = self.selected_engine();
        let installed = selected.is_some_and(|engine| engine.installed);
        // A driver Zode publishes is one it can go and get, so the button says
        // what pressing it will do rather than refusing to be pressed.
        let downloadable = selected.is_some_and(|engine| {
            !engine.installed && driver_registry::is_publishable(&engine.driver)
        });
        let can_continue = installed || downloadable;
        let (label, icon) = if downloadable {
            (t("Download Driver"), Some(IconName::Download))
        } else {
            (t("Continue"), None)
        };

        ModalFooter::new().end_slot(
            h_flex()
                .gap_1()
                .debug_selector(|| "database-modal-actions".into())
                .child(
                    Button::new("database-picker-cancel", t("Cancel"))
                        .on_click(cx.listener(|this, _event, _window, cx| this.cancel(cx))),
                )
                .child(
                    Button::new("database-picker-continue", label)
                        .style(ButtonStyle::Brand)
                        .when_some(icon, |button, icon| {
                            button.start_icon(Icon::new(icon).size(IconSize::Small))
                        })
                        .disabled(!can_continue)
                        .key_binding(self.confirm_hint(cx))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.advance(window, cx);
                        })),
                ),
        )
    }

    // ---- Second screen: fill the driver's form ------------------------------

    fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .engine()
            .map(|engine| tr!("New {name} Connection", name = engine.name))
            .unwrap_or_else(|| t("New Connection").to_string());
        let filling = matches!(self.step, Step::Filling { .. });

        Modal::new("database-form", None)
            .header(
                ModalHeader::new()
                    .child(
                        IconButton::new("database-form-back", IconName::ArrowLeft)
                            .icon_size(IconSize::Small)
                            .tooltip(|_window, cx| {
                                Tooltip::simple(t("Choose another database"), cx)
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| this.back(cx))),
                    )
                    .child(Headline::new(title).size(HeadlineSize::Small)),
            )
            .section(
                Section::new().child(
                    v_flex()
                        .id("database-form-body")
                        .debug_selector(|| "database-form-body".into())
                        .gap_3()
                        .max_h(LIST_HEIGHT)
                        .overflow_y_scroll()
                        .child(self.render_group(
                            0,
                            None,
                            vec![(t("Name"), self.name_editor.clone())],
                        ))
                        .children(self.render_url_import(cx))
                        .children(self.render_driver_groups(cx))
                        .children(self.render_status(cx)),
                ),
            )
            .when_some(self.error.clone(), |modal, error| {
                modal.section(Section::new().child(inline_error(error)))
            })
            .footer(
                ModalFooter::new().end_slot(
                    h_flex()
                        .gap_1()
                        .debug_selector(|| "database-modal-actions".into())
                        .child(
                            Button::new("database-form-cancel", t("Cancel"))
                                .on_click(cx.listener(|this, _event, _window, cx| this.cancel(cx))),
                        )
                        .child(
                            Button::new("database-form-save", t("Save"))
                                .disabled(!filling)
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.save(false, window, cx);
                                })),
                        )
                        .child(
                            Button::new("database-form-save-connect", t("Save & Connect"))
                                .style(ButtonStyle::Brand)
                                .disabled(!filling)
                                .key_binding(self.confirm_hint(cx))
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.save(true, window, cx);
                                })),
                        ),
                ),
            )
    }

    /// The driver's own fields, under the headings the driver chose.
    ///
    /// Grouped in declaration order rather than sorted: the driver decided what
    /// order to ask in, and reordering its form here would be this crate having
    /// an opinion about a engine it is not allowed to know.
    fn render_driver_groups(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match &self.step {
            Step::Asking { engine } => vec![
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Icon::new(IconName::LoadCircle)
                            .size(IconSize::XSmall)
                            .color(Color::Muted)
                            .with_keyed_rotate_animation("database-asking-driver", 2),
                    )
                    .child(
                        Label::new(tr!("Asking {name}…", name = engine.name))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            ],
            Step::Downloading { engine, progress } => {
                // A remote host reports no progress, only the outcome: a bar
                // that moved would be one this machine made up.
                let (heading, status, fraction) = match self.drivers.host_name() {
                    Some(host_name) => (
                        tr!(
                            "Getting the {name} driver on {host_name}",
                            name = engine.name,
                            host_name
                        ),
                        tr!("Downloading and checking it on {host_name}…", host_name).into(),
                        None,
                    ),
                    None => {
                        let (status, fraction) = ConnectionModal::download_status(progress);
                        (
                            tr!("Getting the {name} driver", name = engine.name),
                            status,
                            fraction,
                        )
                    }
                };
                vec![
                    v_flex()
                        .gap_2()
                        .child(Label::new(heading).size(LabelSize::Small))
                        .children(Self::render_progress_bar(fraction, cx))
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .gap_2()
                                .child(
                                    Label::new(status)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Button::new("database-download-cancel", t("Cancel")).on_click(
                                        cx.listener(|this, _event, _window, cx| {
                                            this.cancel_download(cx)
                                        }),
                                    ),
                                ),
                        )
                        .into_any_element(),
                ]
            }
            Step::Unreachable { engine, message } => {
                // A driver that failed to *download* and one that failed to
                // *start* are different failures with different remedies, and
                // only the first is worth offering to try again.
                let retryable =
                    !engine.installed && driver_registry::is_publishable(&engine.driver);
                let heading = if retryable {
                    t("That driver could not be downloaded.")
                } else {
                    t("That driver did not answer.")
                };
                vec![
                    v_flex()
                        .gap_1()
                        .child(inline_error(heading))
                        .child(
                            Label::new(message.clone())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .when(retryable, |element| {
                            element.child(
                                div().pt_1().child(
                                    Button::new("database-download-retry", t("Try Again"))
                                        .start_icon(
                                            Icon::new(IconName::RotateCw).size(IconSize::Small),
                                        )
                                        .on_click(cx.listener(|this, _event, window, cx| {
                                            this.retry_download(window, cx)
                                        })),
                                ),
                            )
                        })
                        .into_any_element(),
                ]
            }
            Step::Filling { form, inputs, .. } => {
                let mut groups: Vec<(Option<SharedString>, Vec<(&str, Entity<InputField>)>)> =
                    Vec::new();
                for (field, input) in form.fields.iter().zip(inputs) {
                    let heading = field.group.clone().map(SharedString::from);
                    let row = (field.label.as_str(), input.clone());
                    match groups.last_mut() {
                        Some((name, rows)) if *name == heading => rows.push(row),
                        _ => groups.push((heading, vec![row])),
                    }
                }
                groups
                    .into_iter()
                    .enumerate()
                    // One past the name group, which is drawn above these and
                    // has the first number.
                    .map(|(position, (heading, rows))| {
                        self.render_group(position + 1, heading, rows)
                            .into_any_element()
                    })
                    .collect()
            }
            Step::PickEngine => Vec::new(),
        }
    }

    /// Nothing, rather than a bar that invents a position.
    ///
    /// `ProgressBar` documents itself as not for indeterminate progress, and a
    /// bar sitting at zero while bytes are plainly arriving reads as stuck. The
    /// status line beside it still says how much has come.
    fn render_progress_bar(fraction: Option<f32>, cx: &App) -> Option<AnyElement> {
        let fraction = fraction?;
        Some(ProgressBar::new("database-download-progress", fraction, 1., cx).into_any_element())
    }

    /// One headed block of fields, each with its label above it.
    ///
    /// `group_index` and the field's place in it are the element ids: two fields
    /// can share a label or a placeholder, and an id shared between siblings
    /// would make them share state.
    fn render_group(
        &self,
        group_index: usize,
        heading: Option<SharedString>,
        rows: Vec<(&str, Entity<InputField>)>,
    ) -> impl IntoElement {
        v_flex()
            .id(("database-form-group", group_index))
            .gap_1p5()
            .when_some(heading, |element, heading| {
                element.child(Label::new(heading).size(LabelSize::Small))
            })
            .child(
                v_flex().gap_3().children(rows.into_iter().enumerate().map(
                    |(position, (label, input))| {
                        // The label is drawn here rather than by `InputField`,
                        // which would set it in the default colour.
                        v_flex()
                            .id(("database-form-field", position))
                            .gap_1()
                            .child(
                                Label::new(label.to_string())
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::MEDIUM)
                                    .color(Color::Muted),
                            )
                            .child(input)
                    },
                )),
            )
    }

    /// Status, and the button that fills it in.
    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !matches!(self.step, Step::Filling { .. }) {
            return None;
        }
        let (message, colour, leading) = match &self.test {
            TestState::Untested => (
                SharedString::new_static(t("Not tested")),
                Color::Muted,
                None,
            ),
            TestState::Running => (
                SharedString::new_static(t("Connecting…")),
                Color::Muted,
                Some(
                    Icon::new(IconName::LoadCircle)
                        .size(IconSize::XSmall)
                        .color(Color::Muted)
                        .with_keyed_rotate_animation("database-testing-connection", 2)
                        .into_any_element(),
                ),
            ),
            TestState::Reached(driver) => (
                tr!("Reached · {driver}", driver).into(),
                Color::Success,
                Some(
                    Icon::new(IconName::Check)
                        .size(IconSize::XSmall)
                        .color(Color::Success)
                        .into_any_element(),
                ),
            ),
            TestState::Refused(error) => (
                error.clone(),
                Color::Error,
                Some(
                    Icon::new(IconName::XCircle)
                        .size(IconSize::XSmall)
                        .color(Color::Error)
                        .into_any_element(),
                ),
            ),
        };

        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_3()
                .justify_between()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().colors().border)
                .child(
                    v_flex()
                        .min_w_0()
                        .gap_1()
                        .child(
                            Label::new(t("Status"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .child(
                            h_flex().gap_1p5().items_center().children(leading).child(
                                div().min_w_0().child(
                                    Label::new(message).size(LabelSize::Small).color(colour),
                                ),
                            ),
                        ),
                )
                .child(
                    Button::new("database-test-connection", t("Test Connection"))
                        .start_icon(Icon::new(IconName::PlayFilled).size(IconSize::Small))
                        .disabled(matches!(self.test, TestState::Running))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.test_connection(window, cx);
                        })),
                )
                .into_any_element(),
        )
    }
}
