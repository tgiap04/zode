use gpui::{Action, Entity, OwnedMenu, OwnedMenuItem, actions, img};
use i18n::t;
use settings::Settings;

use schemars::JsonSchema;
use serde::Deserialize;

use smallvec::SmallVec;
use ui::{
    ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip, design_metrics::overlay, prelude::*,
};

use crate::title_bar_settings::TitleBarSettings;

/// Height of one line of the 12px menu label; the button adds
/// `TITLE_BAR_MENU_PADDING_Y` above and below it. The compact button already
/// supplies `TITLE_BAR_MENU_PADDING_X` (8) and `TITLE_BAR_MENU_RADIUS` (6), so
/// only the height is set here.
const MENU_LABEL_HEIGHT: f32 = 16.;

/// The app's logo ahead of the menus. Windows and Linux draw their own title
/// bar, which otherwise carries no sign of which app it is.
const APP_LOGO_SIZE: f32 = 20.;

/// The logo drawn at `APP_LOGO_SIZE`, prescaled to twice that. Images are
/// sampled without mipmaps, so the 1024px app icon shrunk this far keeps only
/// a few of its pixels and comes out jagged; this one is averaged down ahead
/// of time, and twice the size stays sharp up to a 2x display.
const APP_LOGO: &str = "images/zode_app_icon_title_bar.png";

actions!(
    app_menu,
    [
        /// Activates the menu on the right in the client-side application menu.
        ///
        /// Does not apply to platform menu bars (e.g. on macOS).
        ActivateMenuRight,
        /// Activates the menu on the left in the client-side application menu.
        ///
        /// Does not apply to platform menu bars (e.g. on macOS).
        ActivateMenuLeft
    ]
);

/// Opens the named menu in the client-side application menu.
///
/// Does not apply to platform menu bars (e.g. on macOS).
#[derive(Clone, Deserialize, JsonSchema, PartialEq, Default, Action)]
#[action(namespace = app_menu)]
pub struct OpenApplicationMenu(String);

#[cfg(not(target_os = "macos"))]
pub enum ActivateDirection {
    Left,
    Right,
}

#[derive(Clone)]
struct MenuEntry {
    menu: OwnedMenu,
    handle: PopoverMenuHandle<ContextMenu>,
}

pub struct ApplicationMenu {
    entries: SmallVec<[MenuEntry; 8]>,
    pending_menu_open: Option<String>,
    always_inline: bool,
}

impl ApplicationMenu {
    pub fn new(always_inline: bool, _: &mut Window, cx: &mut Context<Self>) -> Self {
        // Deferred, because the app translates its menus in an observer of its own.
        cx.observe_global::<workspace::ui_language::ActiveUiLanguage>(|_, cx| {
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                this.update(cx, |this, cx| {
                    this.entries = Self::entries(cx);
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();

        Self {
            entries: Self::entries(cx),
            pending_menu_open: None,
            always_inline,
        }
    }

    fn entries(cx: &App) -> SmallVec<[MenuEntry; 8]> {
        cx.get_menus()
            .unwrap_or_default()
            .into_iter()
            .map(|menu| MenuEntry {
                menu,
                handle: PopoverMenuHandle::default(),
            })
            .collect()
    }

    fn sanitize_menu_items(items: Vec<OwnedMenuItem>) -> Vec<OwnedMenuItem> {
        let mut cleaned = Vec::new();
        let mut last_was_separator = false;

        for item in items {
            match item {
                OwnedMenuItem::Separator => {
                    if !last_was_separator {
                        cleaned.push(item);
                        last_was_separator = true;
                    }
                }
                OwnedMenuItem::Submenu(submenu) => {
                    // Skip empty submenus
                    if !submenu.items.is_empty() {
                        cleaned.push(OwnedMenuItem::Submenu(submenu));
                        last_was_separator = false;
                    }
                }
                item => {
                    cleaned.push(item);
                    last_was_separator = false;
                }
            }
        }

        // Remove trailing separator
        if let Some(OwnedMenuItem::Separator) = cleaned.last() {
            cleaned.pop();
        }

        cleaned
    }

    fn build_menu_from_items(
        entry: MenuEntry,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ContextMenu> {
        ContextMenu::build(window, cx, |menu, window, cx| {
            // Grab current focus handle so menu can shown items in context with the focused element
            let menu = menu.when_some(window.focused(cx), |menu, focused| menu.context(focused));
            let sanitized_items = Self::sanitize_menu_items(entry.menu.items);

            sanitized_items
                .into_iter()
                .fold(menu, |menu, item| match item {
                    OwnedMenuItem::Separator => menu.separator(),
                    OwnedMenuItem::Action {
                        name,
                        action,
                        checked,
                        disabled,
                        ..
                    } => menu.action_checked_with_disabled(name, action, checked, disabled),
                    OwnedMenuItem::Submenu(submenu) => {
                        submenu
                            .items
                            .into_iter()
                            .fold(menu, |menu, item| match item {
                                OwnedMenuItem::Separator => menu.separator(),
                                OwnedMenuItem::Action {
                                    name,
                                    action,
                                    checked,
                                    disabled,
                                    ..
                                } => menu
                                    .action_checked_with_disabled(name, action, checked, disabled),
                                OwnedMenuItem::Submenu(_) => menu,
                                OwnedMenuItem::SystemMenu(_) => {
                                    // A system menu doesn't make sense in this context, so ignore it
                                    menu
                                }
                            })
                    }
                    OwnedMenuItem::SystemMenu(_) => {
                        // A system menu doesn't make sense in this context, so ignore it
                        menu
                    }
                })
        })
    }

    fn render_application_menu(&self, entry: &MenuEntry) -> impl IntoElement {
        let handle = entry.handle.clone();

        let menu_name = entry.menu.name.clone();
        let entry = entry.clone();

        // Application menu must have same ids as first menu item in standard menu
        div()
            .id(format!("{}-menu-item", menu_name))
            .occlude()
            .child(
                PopoverMenu::new(format!("{}-menu-popover", menu_name))
                    .menu(move |window, cx| {
                        Self::build_menu_from_items(entry.clone(), window, cx).into()
                    })
                    .trigger_with_tooltip(
                        IconButton::new(
                            SharedString::from(format!("{}-menu-trigger", menu_name)),
                            ui::IconName::Menu,
                        )
                        .style(ButtonStyle::Subtle)
                        .icon_size(IconSize::Small),
                        Tooltip::text(t("Open Application Menu")),
                    )
                    .with_handle(handle),
            )
    }

    fn render_standard_menu(&self, entry: &MenuEntry) -> impl IntoElement {
        let current_handle = entry.handle.clone();

        let menu_name = entry.menu.name.clone();
        let entry = entry.clone();

        let all_handles: Vec<_> = self
            .entries
            .iter()
            .map(|entry| entry.handle.clone())
            .collect();

        div()
            .id(format!("{}-menu-item", menu_name))
            .debug_selector({
                let selector = format!("{menu_name}-menu-item");
                move || selector
            })
            .occlude()
            .child(
                PopoverMenu::new(format!("{}-menu-popover", menu_name))
                    .menu(move |window, cx| {
                        Self::build_menu_from_items(entry.clone(), window, cx).into()
                    })
                    .trigger(
                        Button::new(
                            SharedString::from(format!("{}-menu-trigger", menu_name)),
                            menu_name,
                        )
                        .style(ButtonStyle::Subtle)
                        .size(ButtonSize::Compact)
                        .height(
                            rems_from_px(
                                MENU_LABEL_HEIGHT + 2. * overlay::TITLE_BAR_MENU_PADDING_Y,
                            )
                            .into(),
                        )
                        .color(Color::Muted)
                        .label_size(LabelSize::Small),
                    )
                    .with_handle(current_handle.clone()),
            )
            .on_hover(move |hover_enter, window, cx| {
                let any_menu_open = all_handles.iter().any(|handle| handle.is_deployed());
                if switches_menu_on_hover(*hover_enter, current_handle.is_deployed(), any_menu_open)
                {
                    all_handles.iter().for_each(|h| h.hide(cx));

                    // We need to defer this so that this menu handle can take focus from the previous menu
                    let handle = current_handle.clone();
                    window.defer(cx, move |window, cx| handle.show(window, cx));
                }
            })
    }

    #[cfg(not(target_os = "macos"))]
    pub fn open_menu(
        &mut self,
        action: &OpenApplicationMenu,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        // A keymap names the menu in English, whatever language the menus are in.
        let name = i18n::translated(&action.0).map_or_else(|| action.0.clone(), String::from);
        self.pending_menu_open = Some(name);
    }

    #[cfg(not(target_os = "macos"))]
    pub fn navigate_menus_in_direction(
        &mut self,
        direction: ActivateDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_index = self
            .entries
            .iter()
            .position(|entry| entry.handle.is_deployed());
        let Some(current_index) = current_index else {
            return;
        };

        let next_index = match direction {
            ActivateDirection::Left => {
                if current_index == 0 {
                    self.entries.len() - 1
                } else {
                    current_index - 1
                }
            }
            ActivateDirection::Right => {
                if current_index == self.entries.len() - 1 {
                    0
                } else {
                    current_index + 1
                }
            }
        };

        self.entries[current_index].handle.hide(cx);

        // We need to defer this so that this menu handle can take focus from the previous menu
        let next_handle = self.entries[next_index].handle.clone();
        cx.defer_in(window, move |_, window, cx| next_handle.show(window, cx));
    }

    /// Inline menus sit beside the project items; only the collapsible
    /// hamburger variant needs the room when it expands.
    pub fn hides_project_items(&self, cx: &mut Context<Self>) -> bool {
        !self.always_inline && self.all_menus_shown(cx)
    }

    pub fn all_menus_shown(&self, cx: &mut Context<Self>) -> bool {
        self.always_inline
            || show_menus(cx)
            || self.entries.iter().any(|entry| entry.handle.is_deployed())
            || self.pending_menu_open.is_some()
    }
}

/// Bare hover must not open a menu, or sweeping the pointer across an always
/// visible menu bar would pop them open; hover only moves between open menus.
fn switches_menu_on_hover(hover_enter: bool, this_menu_open: bool, any_menu_open: bool) -> bool {
    hover_enter && !this_menu_open && any_menu_open
}

pub(crate) fn show_menus(cx: &mut App) -> bool {
    TitleBarSettings::get_global(cx).show_menus
        && (cfg!(not(target_os = "macos")) || option_env!("ZODE_USE_CROSS_PLATFORM_MENU").is_some())
}

impl Render for ApplicationMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let all_menus_shown = self.all_menus_shown(cx);

        if let Some(pending_menu_open) = self.pending_menu_open.take()
            && let Some(entry) = self
                .entries
                .iter()
                .find(|entry| entry.menu.name == pending_menu_open && !entry.handle.is_deployed())
        {
            let handle_to_show = entry.handle.clone();
            let handles_to_hide: Vec<_> = self
                .entries
                .iter()
                .filter(|e| e.menu.name != pending_menu_open && e.handle.is_deployed())
                .map(|e| e.handle.clone())
                .collect();

            if handles_to_hide.is_empty() {
                // We need to wait for the next frame to show all menus first,
                // before we can handle show/hide operations
                window.on_next_frame(move |window, cx| {
                    handles_to_hide.iter().for_each(|handle| handle.hide(cx));
                    window.defer(cx, move |window, cx| handle_to_show.show(window, cx));
                });
            } else {
                // Since menus are already shown, we can directly handle show/hide operations
                handles_to_hide.iter().for_each(|handle| handle.hide(cx));
                cx.defer_in(window, move |_, window, cx| handle_to_show.show(window, cx));
            }
        }

        div()
            .key_context("ApplicationMenu")
            .flex()
            .flex_row()
            .items_center()
            .gap_x_1()
            .child(
                div()
                    .debug_selector(|| "title-bar-app-logo".into())
                    .flex_none()
                    .pl_1()
                    .child(img(APP_LOGO).size(px(APP_LOGO_SIZE))),
            )
            .when(!all_menus_shown && !self.entries.is_empty(), |this| {
                this.child(self.render_application_menu(&self.entries[0]))
            })
            .when(all_menus_shown, |this| {
                this.children(
                    self.entries
                        .iter()
                        .map(|entry| self.render_standard_menu(entry)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::SettingsStore;
    use workspace::AppState;

    fn push_entries(menu: &mut ApplicationMenu) {
        for name in ["File", "Edit"] {
            menu.entries.push(MenuEntry {
                menu: OwnedMenu {
                    name: name.into(),
                    items: Vec::new(),
                    disabled: false,
                },
                handle: PopoverMenuHandle::default(),
            });
        }
    }

    fn menu_window(
        always_inline: bool,
        cx: &mut TestAppContext,
    ) -> (Entity<ApplicationMenu>, &mut gpui::VisualTestContext) {
        cx.update(AppState::test);
        let (menu, cx) = cx.add_window_view(|window, cx| {
            let mut menu = ApplicationMenu::new(always_inline, window, cx);
            push_entries(&mut menu);
            menu
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        (menu, cx)
    }

    #[gpui::test]
    async fn inline_menus_draw_no_hamburger(cx: &mut TestAppContext) {
        let (menu, cx) = menu_window(true, cx);
        assert!(menu.update(cx, |menu, cx| menu.all_menus_shown(cx)));
        assert!(
            cx.debug_bounds("ICON-Menu").is_none(),
            "always-inline menus must not draw the hamburger"
        );
        let (_menu, cx) = menu_window(false, cx);
        assert!(
            cx.debug_bounds("ICON-Menu").is_some(),
            "a collapsible menu still draws the hamburger"
        );
    }

    /// Changing `APP_LOGO_SIZE` without making the image again would bring the
    /// jagged logo back, or blur it.
    #[test]
    fn the_logo_image_is_twice_the_size_it_is_drawn_at() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets")
            .join(APP_LOGO);
        let bytes = std::fs::read(&path).expect("the title bar logo is in assets/");
        // A PNG's width and height are the first fields of its IHDR chunk.
        assert_eq!(&bytes[1..4], b"PNG", "{path:?} is a PNG");
        let width = u32::from_be_bytes(bytes[16..20].try_into().expect("4 bytes"));
        let height = u32::from_be_bytes(bytes[20..24].try_into().expect("4 bytes"));
        let expected = (APP_LOGO_SIZE * 2.) as u32;
        assert_eq!((width, height), (expected, expected));
    }

    #[gpui::test]
    async fn the_app_logo_leads_the_menus_collapsed_or_not(cx: &mut TestAppContext) {
        for always_inline in [true, false] {
            let (_menu, cx) = menu_window(always_inline, cx);
            let logo = cx
                .debug_bounds("title-bar-app-logo")
                .expect("the logo is drawn");
            let first = cx
                .debug_bounds(if always_inline {
                    "File-menu-item"
                } else {
                    "ICON-Menu"
                })
                .expect("the first menu is drawn");
            assert!(logo.right() <= first.left(), "the logo comes first");
            assert_eq!(logo.size.height, px(APP_LOGO_SIZE));
        }
    }

    #[gpui::test]
    async fn inline_menus_never_hide_project_items(cx: &mut TestAppContext) {
        let (menu, cx) = menu_window(true, cx);
        menu.update(cx, |menu, cx| {
            assert!(!menu.hides_project_items(cx));
            menu.pending_menu_open = Some("File".into());
            assert!(!menu.hides_project_items(cx));
        });

        let (menu, cx) = menu_window(false, cx);
        menu.update(cx, |menu, cx| {
            assert!(!menu.hides_project_items(cx));
            menu.pending_menu_open = Some("File".into());
            assert!(menu.hides_project_items(cx));
        });
    }

    /// The trigger is the design's menu button: the label's line plus the vertical
    /// padding of `TITLE_BAR_MENU_PADDING_Y` on each side.
    #[gpui::test]
    async fn a_menu_trigger_is_padded_by_the_design_constant(cx: &mut TestAppContext) {
        let (_menu, cx) = menu_window(true, cx);
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.ui_font_size = Some(16.0.into());
                });
            })
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let trigger = cx
            .debug_bounds("File-menu-item")
            .expect("the File menu draws its trigger");
        assert_eq!(
            trigger.size.height,
            px(MENU_LABEL_HEIGHT + 2. * overlay::TITLE_BAR_MENU_PADDING_Y)
        );
    }

    #[test]
    fn switches_menu_on_hover_only_between_open_menus() {
        // (hover_enter, this_menu_open, any_menu_open) -> switches
        let cases = [
            ((false, false, false), false),
            ((false, false, true), false),
            ((false, true, true), false),
            // Sweeping across the bar with nothing open must not pop a menu.
            ((true, false, false), false),
            // Already showing this menu: nothing to switch to.
            ((true, true, true), false),
            // Another menu is open: hovering this one moves to it.
            ((true, false, true), true),
        ];
        for ((hover_enter, this_menu_open, any_menu_open), expected) in cases {
            assert_eq!(
                switches_menu_on_hover(hover_enter, this_menu_open, any_menu_open),
                expected,
                "hover_enter={hover_enter} this_menu_open={this_menu_open} any_menu_open={any_menu_open}"
            );
        }
    }
}
