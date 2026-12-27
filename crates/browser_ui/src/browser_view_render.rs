use crate::browser_manager::{self, Page};
use crate::browser_profiles;
use crate::browser_view::{BLANK_URL, BrowserView};
use crate::browser_viewport::{ViewportPreset, viewport_bounds};
use crate::devtools::devtools_panels::PanelKind;
use crate::devtools::floating_panel::badge_label;
use crate::page_view::page_view_factory;
use browser_data::{Extension, profiles::ProfileId};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable as _, FontWeight, IntoElement, Render, WeakEntity,
    Window, canvas,
};
use i18n::{t, tr, translate};
use ui::design_metrics::{browser as metrics, input};
use ui::{
    ContextMenu, Disableable as _, FieldColors, IconButton, IconButtonShape, PopoverMenu, Tooltip,
    icon_tile, prelude::*,
};
use workspace::Workspace;
use zode_actions::browser::{
    ClearBrowsingData, FindInPage, FindNext, FindPrevious, FocusAddressBar, GoBack, GoForward,
    OpenInFloatingWindow, OpenInSystemBrowser, Print, Reload, ResetZoom, RotateViewport, Stop,
    ToggleConsole, ToggleDesignMode, ToggleDevTools, ToggleDevToolsOnTop, ToggleNetwork,
    TogglePerformance, ToggleStorage, ZoomIn, ZoomOut,
};
use zode_actions::editor::{MoveDown, MoveUp};

impl BrowserView {
    fn render_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let loading = self.loading;
        let has_devtools = page_view_factory(cx).is_none_or(|factory| factory.supports_devtools());
        let zoom_label = (self.zoom - 1.0).abs() > f64::EPSILON;
        let address_focused = self
            .address_bar
            .focus_handle(cx)
            .contains_focused(window, cx);
        let address_field = FieldColors::resolve(address_focused, cx);
        h_flex()
            .debug_selector(|| "browser-toolbar".into())
            .flex_none()
            .h(px(metrics::TOOLBAR_HEIGHT))
            .px(px(metrics::TOOLBAR_PADDING_X))
            .gap(px(metrics::TOOLBAR_GAP))
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().panel_background)
            .child(self.toolbar_button("browser-back", IconName::ArrowLeft, t("Back"), &GoBack))
            .child(self.toolbar_button(
                "browser-forward",
                IconName::ArrowRight,
                t("Forward"),
                &GoForward,
            ))
            .child(if loading {
                self.toolbar_button("browser-stop", IconName::Close, t("Stop"), &Stop)
            } else {
                self.toolbar_button("browser-reload", IconName::RotateCw, t("Reload"), &Reload)
            })
            .child(
                h_flex()
                    .debug_selector(|| "browser-address".into())
                    .flex_1()
                    .min_w_0()
                    .h(rems_from_px(metrics::ADDRESS_HEIGHT))
                    .mx(px(metrics::ADDRESS_MARGIN_X))
                    .px(px(input::PADDING_X))
                    .gap_2()
                    .rounded(px(metrics::ADDRESS_RADIUS))
                    .bg(address_field.background)
                    .border_1()
                    .border_color(address_field.border)
                    .shadow(address_field.ring_shadow())
                    .key_context("BrowserAddressBar")
                    .relative()
                    .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                        this.enter_address(window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                        if !this.dismiss_suggestions(cx) {
                            window.focus(&this.page_focus, cx)
                        }
                    }))
                    // A one-line editor leaves the arrows to what holds it.
                    .on_action(cx.listener(|this, _: &MoveDown, _window, cx| {
                        if !this.select_suggestion(true, cx) {
                            cx.propagate()
                        }
                    }))
                    .on_action(cx.listener(|this, _: &MoveUp, _window, cx| {
                        if !this.select_suggestion(false, cx) {
                            cx.propagate()
                        }
                    }))
                    .on_action(cx.listener(|this, _: &menu::SelectNext, _window, cx| {
                        if !this.select_suggestion(true, cx) {
                            cx.propagate()
                        }
                    }))
                    .on_action(cx.listener(|this, _: &menu::SelectPrevious, _window, cx| {
                        if !this.select_suggestion(false, cx) {
                            cx.propagate()
                        }
                    }))
                    .child(
                        Icon::new(IconName::MagnifyingGlass)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1().min_w_0().child(self.address_bar.clone()))
                    .children(self.render_suggestions(cx)),
            )
            .when(zoom_label, |this| {
                this.child(
                    Button::new("browser-zoom", format!("{:.0}%", self.zoom * 100.))
                        .label_size(LabelSize::Small)
                        .tooltip(Tooltip::text(t("Reset Zoom")))
                        .on_click({
                            let tab = self.focus_handle.clone();
                            move |_, window, cx| act_on_tab(&tab, &ResetZoom, window, cx)
                        }),
                )
            })
            .children(self.render_passwords_button(cx))
            .children(self.render_extensions_button(cx))
            .children(self.render_profile_button(cx))
            .child(self.render_viewport_menu(cx))
            .when(self.viewport != ViewportPreset::Responsive, |this| {
                this.child(self.toolbar_button(
                    "browser-rotate",
                    IconName::RotateCcw,
                    t("Rotate"),
                    &RotateViewport,
                ))
            })
            .child(self.render_panel_buttons(cx))
            .when(has_devtools, |this| {
                this.child(self.toolbar_button(
                    "browser-devtools",
                    IconName::Code,
                    t("Developer Tools"),
                    &ToggleDevTools,
                ))
                .child(
                    self.toolbar_button(
                        "browser-devtools-on-top",
                        IconName::Pin,
                        t("Keep Developer Tools on Top"),
                        &ToggleDevToolsOnTop,
                    )
                    .toggle_state(self.devtools_on_top(cx)),
                )
            })
            .child(self.toolbar_button(
                "browser-open-in-window",
                IconName::OpenNewWindow,
                t("Open in a Floating Window"),
                &OpenInFloatingWindow,
            ))
            .child(self.toolbar_button(
                "browser-open-external",
                IconName::ArrowUpRight,
                t("Open in Default Browser"),
                &OpenInSystemBrowser,
            ))
    }

    /// One button per panel; Console and Network count what went
    /// wrong.
    fn render_panel_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.devtools.read(cx);
        let errors = badge_label(store.error_count());
        let failed = badge_label(store.failed_request_count());
        h_flex()
            .gap(px(metrics::TOOLBAR_GAP))
            .children(PanelKind::ALL.iter().map(|kind| {
                let (id, icon, tooltip, action, badge): (_, _, _, &dyn gpui::Action, _) = match kind
                {
                    PanelKind::Console => (
                        "browser-console",
                        IconName::Terminal,
                        t("Console"),
                        &ToggleConsole,
                        errors.clone(),
                    ),
                    PanelKind::Network => (
                        "browser-network",
                        IconName::Server,
                        t("Network"),
                        &ToggleNetwork,
                        failed.clone(),
                    ),
                    PanelKind::Storage => (
                        "browser-storage",
                        IconName::Database,
                        t("Storage"),
                        &ToggleStorage,
                        None,
                    ),
                    PanelKind::Performance => (
                        "browser-performance",
                        IconName::Clock,
                        t("Performance"),
                        &TogglePerformance,
                        None,
                    ),
                    PanelKind::Notes => (
                        "browser-design-mode",
                        IconName::Crosshair,
                        t("Design Mode"),
                        &ToggleDesignMode,
                        None,
                    ),
                };
                let is_notes = *kind == PanelKind::Notes;
                let on = if is_notes {
                    self.picking.is_some()
                } else {
                    self.devtools_panels.is_open(*kind)
                };
                h_flex()
                    .relative()
                    .debug_selector(move || format!("{id}-button"))
                    .child(
                        self.toolbar_button(id, icon, tooltip, action)
                            .toggle_state(on)
                            .disabled(is_notes && !self.has_live_page()),
                    )
                    .when_some(badge, |this, badge| {
                        this.child(
                            div()
                                .debug_selector(move || format!("{id}-badge"))
                                .absolute()
                                .top(px(-2.))
                                .right(px(-4.))
                                .px(px(3.))
                                .rounded_full()
                                .bg(cx.theme().status().error)
                                .child(
                                    Label::new(badge)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Custom(gpui::white())),
                                ),
                        )
                    })
            }))
    }

    /// Whose accounts the tab is signed in to, and the menu that changes it.
    fn render_profile_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let profiles = browser_profiles::global(cx).read(cx);
        let supported = page_view_factory(cx).is_some_and(|factory| factory.supports_profiles());
        if !supported {
            return None;
        }
        // Named only where it matters: most people never make another.
        let name = (!self.profile.is_default()).then(|| profiles.name(&self.profile));
        let tab = cx.weak_entity();
        let current = self.profile.clone();
        let tooltip = tr!("Profile: {profile}", profile = profiles.name(&self.profile));
        Some(
            PopoverMenu::new("browser-profile-menu")
                .trigger_with_tooltip(
                    Button::new("browser-profile", name.unwrap_or_default())
                        .start_icon(
                            Icon::new(IconName::Person)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .label_size(LabelSize::Small),
                    Tooltip::text(tooltip),
                )
                .anchor(gpui::Anchor::TopRight)
                .menu(move |window, cx| {
                    Some(profile_menu(tab.clone(), current.clone(), window, cx))
                }),
        )
    }

    /// The extensions with a page of their own to open. A webview has no
    /// toolbar for them, so this is where they are.
    fn render_extensions_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let extensions = browser_profiles::global(cx)
            .read(cx)
            .extensions(&self.profile)
            .to_vec();
        if extensions.is_empty() {
            return None;
        }
        let profile = self.profile.clone();
        Some(
            PopoverMenu::new("browser-extensions-menu")
                .trigger_with_tooltip(
                    IconButton::new("browser-extensions", IconName::Blocks)
                        .shape(IconButtonShape::Square)
                        .icon_size(IconSize::Small),
                    Tooltip::text(t("Extensions")),
                )
                .anchor(gpui::Anchor::TopRight)
                .menu(move |window, cx| {
                    let (profile, extensions) = (profile.clone(), extensions.clone());
                    let workspace = Workspace::for_window(window, cx)?.downgrade();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        for extension in &extensions {
                            let Some(page) =
                                extension.popup.as_ref().or(extension.options.as_ref())
                            else {
                                menu = menu.label(extension.name.clone());
                                continue;
                            };
                            let url = extension_page(extension, page);
                            let (workspace, profile) = (workspace.clone(), profile.clone());
                            menu = menu.entry(extension.name.clone(), None, move |window, cx| {
                                let (url, profile) = (url.clone(), profile.clone());
                                workspace
                                    .update(cx, |workspace, cx| {
                                        crate::open_tab_in(profile, workspace, url, window, cx)
                                    })
                                    .ok();
                            });
                        }
                        menu.separator()
                            .entry(t("Manage Extensions…"), None, |window, cx| {
                                browser_manager::open_page(Page::Extensions, window, cx)
                            })
                    }))
                }),
        )
    }

    /// What did not work, until it is dismissed.
    fn render_notice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let notice = self.notice.clone()?;
        Some(
            page_bar(cx)
                .child(Label::new(notice).size(LabelSize::Small).truncate())
                .child(div().flex_1())
                .child(
                    IconButton::new("browser-notice-dismiss", IconName::Close)
                        .icon_size(IconSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.notice = None;
                            cx.notify();
                        })),
                ),
        )
    }

    fn render_viewport_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let current = self.viewport;
        PopoverMenu::new("browser-viewport-menu")
            .trigger_with_tooltip(
                Button::new("browser-viewport", translate(current.label()))
                    .style(ButtonStyle::Filled)
                    .label_size(LabelSize::Small),
                Tooltip::text(t("Preview Size")),
            )
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for preset in ViewportPreset::ALL {
                        let this = this.clone();
                        menu = menu.toggleable_entry(
                            translate(preset.label()),
                            preset == current,
                            ui::IconPosition::Start,
                            None,
                            move |window, cx| {
                                this.update(cx, |view, cx| view.set_viewport(preset, window, cx))
                                    .ok();
                            },
                        );
                    }
                    menu
                }))
            })
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let find_bar = self.find_bar.clone()?;
        Some(
            h_flex()
                .flex_none()
                .h_8()
                .px_2()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().colors().border)
                .bg(cx.theme().colors().toolbar_background)
                .key_context("BrowserFindBar")
                .on_action(cx.listener(|this, _: &menu::Confirm, _window, cx| this.find(false, cx)))
                .on_action(
                    cx.listener(|this, _: &menu::Cancel, window, cx| {
                        this.close_find_bar(window, cx)
                    }),
                )
                .child(div().flex_1().child(find_bar))
                .child(self.toolbar_button(
                    "browser-find-previous",
                    IconName::ArrowLeft,
                    t("Previous Match"),
                    &FindPrevious,
                ))
                .child(self.toolbar_button(
                    "browser-find-next",
                    IconName::ArrowRight,
                    t("Next Match"),
                    &FindNext,
                ))
                .child(
                    IconButton::new("browser-find-close", IconName::Close)
                        .icon_size(IconSize::Small)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_find_bar(window, cx)),
                        ),
                ),
        )
    }

    fn render_download_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let download = self.download.clone()?;
        let name = download
            .path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string());
        let (message, color) = match download.succeeded {
            None => (tr!("Downloading {name}…", name), Color::Muted),
            Some(true) => (tr!("Downloaded {name}", name), Color::Default),
            Some(false) => (tr!("Download of {name} failed", name), Color::Error),
        };
        let reveal_path = download.path.filter(|_| download.succeeded == Some(true));
        Some(
            h_flex()
                .flex_none()
                .h_8()
                .px_2()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().colors().border)
                .bg(cx.theme().colors().toolbar_background)
                .child(Label::new(message).size(LabelSize::Small).color(color))
                .child(div().flex_1())
                .when_some(reveal_path, |this, path| {
                    this.child(
                        Button::new("browser-download-reveal", t("Show in Folder"))
                            .label_size(LabelSize::Small)
                            .on_click(move |_, _window, cx| cx.reveal_path(&path)),
                    )
                })
                .child(
                    IconButton::new("browser-download-dismiss", IconName::Close)
                        .icon_size(IconSize::Small)
                        .on_click(cx.listener(|this, _, _window, cx| this.dismiss_download(cx))),
                ),
        )
    }

    fn render_page_area(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.native_view_id();
        let listener = self.native_view_listener(cx);
        let shows_page = self.shows_page();
        // A page drawn here has nothing beneath the window to let through.
        let is_painted = self.page().is_some_and(|page| page.painted().is_some());
        let hole = self.page_hole().filter(|_| !is_painted);
        let (viewport, rotated) = (self.viewport, self.rotated);
        let page_area = self.page_area.clone();
        let has_panels = !self.devtools_panels.open_panels().is_empty();
        let this = cx.weak_entity();
        div()
            .id("browser-page")
            .debug_selector(|| "browser-page-area".into())
            .track_focus(&self.page_focus)
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(cx.theme().colors().editor_background)
            .when(is_painted, |this| {
                this.on_key_down(
                    cx.listener(|this, event, window, cx| this.key_down(event, window, cx)),
                )
                .on_key_up(cx.listener(|this, event, window, _| this.key_up(event, window)))
                .on_action(cx.listener(
                    |this, _: &workspace::Unfollow, window, cx| this.escape_pressed(window, cx),
                ))
            })
            .child(
                canvas(
                    move |bounds, window, cx| {
                        window.insert_native_view(id, bounds, listener);
                        // Panels were placed against the area as last laid out;
                        // when it changed, place them again once this frame is
                        // drawn.
                        if page_area.replace(Some(bounds)) != Some(bounds) && has_panels {
                            cx.defer(move |cx| {
                                this.update(cx, |_, cx| cx.notify()).ok();
                            });
                        }
                    },
                    // Menus, modals and toasts drawn later are drawn over the
                    // page. While the page moves to a new layout, which it does
                    // after this frame, only where it is both before and after.
                    move |bounds, _, window, _cx| {
                        if let Some(hole) = hole {
                            let moving_to = viewport_bounds(bounds, viewport, rotated);
                            window.paint_native_view_hole(hole.intersect(&moving_to));
                        }
                    },
                )
                .size_full(),
            )
            .children(self.render_painted_page(cx))
            .when(!shows_page, |this| this.child(self.render_placeholder(cx)))
            .on_drag_move(cx.listener(|this, event, _window, cx| this.follow_panel_drag(event, cx)))
            .children(self.render_devtools_panels(cx))
    }

    /// What GPUI draws where the page is when the page cannot be shown: before
    /// it loads, or when it failed.
    fn render_placeholder(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if let Some(error) = &self.error {
            v_flex()
                .gap_2()
                .items_center()
                .child(Label::new(error.clone()).color(Color::Error))
                // The system's browser is handed web addresses only.
                .when(crate::browser_url::is_web_url(&self.url), |this| {
                    this.child(
                        div()
                            .debug_selector(|| "browser-error-open-external".into())
                            .child(
                                Button::new(
                                    "browser-error-open-external",
                                    t("Open in Default Browser"),
                                )
                                .start_icon(Icon::new(IconName::ArrowUpRight))
                                .on_click({
                                    let tab = self.focus_handle.clone();
                                    move |_, window, cx| {
                                        act_on_tab(&tab, &OpenInSystemBrowser, window, cx)
                                    }
                                }),
                            ),
                    )
                })
                .into_any_element()
        } else if self.url == BLANK_URL {
            v_flex()
                .gap(px(metrics::NEW_TAB_GAP))
                .items_center()
                .child(
                    icon_tile(
                        IconName::ToolWeb,
                        px(metrics::NEW_TAB_TILE),
                        px(metrics::NEW_TAB_TILE_RADIUS),
                        metrics::NEW_TAB_ICON,
                        cx,
                    )
                    .debug_selector(|| "browser-new-tab-tile".into()),
                )
                .child(Label::new(self.tab_label()).weight(FontWeight::SEMIBOLD))
                .into_any_element()
        } else {
            Label::new(self.tab_label())
                .color(Color::Muted)
                .into_any_element()
        };
        div()
            .debug_selector(|| "browser-page-placeholder".into())
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(cx.theme().colors().editor_background)
            .child(content)
    }
}

/// A bar above the page, for something to answer or to know.
pub(crate) fn page_bar(cx: &App) -> gpui::Div {
    h_flex()
        .flex_none()
        .h_8()
        .px_2()
        .gap_2()
        .border_b_1()
        .border_color(cx.theme().colors().border)
        .bg(cx.theme().colors().toolbar_background)
}

pub(crate) fn extension_page(extension: &Extension, page: &str) -> String {
    format!("chrome-extension://{}/{page}", extension.id)
}

fn profile_menu(
    tab: WeakEntity<BrowserView>,
    current: ProfileId,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let store = browser_profiles::global(cx);
    let workspace = Workspace::for_window(window, cx);
    let project = workspace
        .as_ref()
        .and_then(|workspace| browser_profiles::project_folder(workspace.read(cx), cx));
    let profiles = store.read(cx).all();
    let chosen = project
        .as_ref()
        .and_then(|project| store.read(cx).list().project_choice(project));
    ContextMenu::build(window, cx, move |mut menu, _, _| {
        for profile in profiles {
            let (tab, id) = (tab.clone(), profile.id.clone());
            menu = menu.toggleable_entry(
                profile.name,
                profile.id == current,
                ui::IconPosition::Start,
                None,
                move |window, cx| {
                    tab.update(cx, |tab, cx| tab.set_profile(id.clone(), window, cx))
                        .ok();
                },
            );
        }
        if let Some(project) = project {
            let is_chosen = chosen.as_ref() == Some(&current);
            menu = menu.separator().toggleable_entry(
                t("Use for New Tabs in This Project"),
                is_chosen,
                ui::IconPosition::Start,
                None,
                move |_, cx| {
                    let choice = (!is_chosen).then(|| current.clone());
                    let project = project.clone();
                    store
                        .update(cx, |store, cx| {
                            store.change(
                                move |profiles| profiles.set_for_project(&project, choice.as_ref()),
                                cx,
                            )
                        })
                        .detach_and_log_err(cx);
                },
            );
        }
        menu.when(workspace.is_some(), |menu| {
            menu.separator()
                .entry(t("Manage Profiles…"), None, |window, cx| {
                    browser_manager::open_page(Page::Profiles, window, cx)
                })
        })
    })
}

/// Has `tab` take `action`. A press on a button leaves the keyboard where it
/// was, which may be in another tab, so the window is not asked who takes it.
pub(crate) fn act_on_tab(
    tab: &FocusHandle,
    action: &dyn gpui::Action,
    window: &mut Window,
    cx: &mut App,
) {
    tab.dispatch_action(action, window, cx)
}

impl BrowserView {
    fn toolbar_button(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        action: &dyn gpui::Action,
    ) -> IconButton {
        let action = action.boxed_clone();
        let tab = self.focus_handle.clone();
        IconButton::new(id, icon)
            .shape(IconButtonShape::Square)
            .icon_size(IconSize::Small)
            .tooltip({
                let (action, tab) = (action.boxed_clone(), tab.clone());
                move |_window, cx| Tooltip::for_action_in(label, action.as_ref(), &tab, cx)
            })
            .on_click(move |_, window, cx| act_on_tab(&tab, action.as_ref(), window, cx))
    }
}

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("BrowserView")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &Reload, window, cx| this.reload(window, cx)))
            .on_action(
                cx.listener(|this, _: &Stop, _window, _cx| this.with_page(|page| page.stop())),
            )
            .on_action(
                cx.listener(|this, _: &GoBack, _window, _cx| this.with_page(|page| page.go_back())),
            )
            .on_action(cx.listener(|this, _: &GoForward, _window, _cx| {
                this.with_page(|page| page.go_forward())
            }))
            .on_action(cx.listener(|this, _: &ToggleDevToolsOnTop, _window, cx| {
                this.toggle_devtools_on_top(cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleDevTools, _window, cx| this.toggle_devtools(cx)),
            )
            .on_action(cx.listener(|this, _: &OpenInFloatingWindow, _window, cx| {
                crate::browser_window::open_in_floating_window(
                    this.url.clone(),
                    this.zoom,
                    this.profile.clone(),
                    this.media_file.clone(),
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &OpenInSystemBrowser, _window, cx| {
                if crate::browser_url::is_web_url(&this.url) {
                    cx.open_url(&this.url);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusAddressBar, window, cx| {
                let address_bar = this.address_bar.clone();
                window.focus(&address_bar.focus_handle(cx), cx);
                address_bar.update(cx, |editor, cx| {
                    editor.select_all(&Default::default(), window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _window, cx| this.zoom_in(cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _window, cx| this.zoom_out(cx)))
            .on_action(cx.listener(|this, _: &ResetZoom, _window, cx| this.change_zoom(1.0, cx)))
            .on_action(
                cx.listener(|this, _: &FindInPage, window, cx| this.open_find_bar(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FindNext, _window, cx| this.find(false, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, _window, cx| this.find(true, cx)))
            .on_action(
                cx.listener(|this, _: &Print, _window, _cx| this.with_page(|page| page.print())),
            )
            .on_action(
                cx.listener(|this, _: &RotateViewport, _window, cx| this.rotate_viewport(cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleDesignMode, window, cx| {
                this.toggle_design_mode(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleConsole, window, cx| {
                this.toggle_devtools_panel(PanelKind::Console, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleNetwork, window, cx| {
                this.toggle_devtools_panel(PanelKind::Network, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleStorage, window, cx| {
                this.toggle_devtools_panel(PanelKind::Storage, window, cx)
            }))
            .on_action(cx.listener(|this, _: &TogglePerformance, window, cx| {
                this.toggle_devtools_panel(PanelKind::Performance, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ClearBrowsingData, _window, cx| {
                this.with_page(|page| page.clear_browsing_data());
                this.clear_history(cx);
            }))
            .child(self.render_toolbar(window, cx))
            .children(self.render_find_bar(cx))
            .children(self.render_save_offer(cx))
            .children(self.render_notice(cx))
            .children(self.render_page_dialog(cx))
            .child(self.render_page_area(cx))
            .children(self.render_download_bar(cx))
    }
}
