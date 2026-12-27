use std::rc::Rc;

use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Hsla, IntoElement};
use i18n::t;
use ui::design_metrics::overlay;
use ui::{Tooltip, prelude::*};
use workspace::{ToastAction, ToastView};
use zode_actions::toast;

#[derive(RegisterComponent)]
pub struct StatusToast {
    icon: Option<Icon>,
    text: SharedString,
    subtitle: Option<SharedString>,
    action: Option<ToastAction>,
    show_dismiss: bool,
    auto_dismiss: bool,
    this_handle: Entity<Self>,
    focus_handle: FocusHandle,
}

impl StatusToast {
    pub fn new(
        text: impl Into<SharedString>,
        cx: &mut App,
        f: impl FnOnce(Self, &mut Context<Self>) -> Self,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let focus_handle = cx.focus_handle();

            f(
                Self {
                    text: text.into(),
                    subtitle: None,
                    icon: None,
                    action: None,
                    show_dismiss: false,
                    auto_dismiss: true,
                    this_handle: cx.entity(),
                    focus_handle,
                },
                cx,
            )
        })
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// A second, quieter line under the message.
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn auto_dismiss(mut self, auto_dismiss: bool) -> Self {
        self.auto_dismiss = auto_dismiss;
        self
    }

    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        f: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let this_handle = self.this_handle.clone();
        self.action = Some(ToastAction::new(
            label.into(),
            Some(Rc::new(move |window, cx| {
                this_handle.update(cx, |_, cx| {
                    cx.emit(DismissEvent);
                });
                f(window, cx);
            })),
        ));
        self
    }

    pub fn text(&self) -> &SharedString {
        &self.text
    }

    pub fn dismiss_button(mut self, show: bool) -> Self {
        self.show_dismiss = show;
        self
    }
}

impl Render for StatusToast {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tile = StatusTileColors::resolve(cx);

        h_flex()
            .id("status-toast")
            .debug_selector(|| "status-toast".into())
            .toast_surface(cx)
            .gap(rems_from_px(overlay::TOAST_GAP))
            .py(rems_from_px(overlay::TOAST_PADDING_Y))
            .pl(rems_from_px(overlay::TOAST_PADDING_LEFT))
            .pr(rems_from_px(overlay::TOAST_PADDING_RIGHT))
            .flex_none()
            .when_some(self.icon.clone(), |this, icon| {
                this.child(
                    h_flex()
                        .flex_none()
                        .debug_selector(|| "status-toast-tile".into())
                        .size(rems_from_px(overlay::TOAST_TILE))
                        .justify_center()
                        .rounded(px(overlay::TOAST_TILE_RADIUS))
                        .bg(tile.background)
                        .border_1()
                        .border_color(tile.border)
                        .child(icon),
                )
            })
            .child(
                v_flex()
                    .min_w_0()
                    .child(
                        div()
                            .debug_selector(|| "status-toast-title".into())
                            .child(Label::new(self.text.clone()).color(Color::Default)),
                    )
                    .when_some(self.subtitle.clone(), |this, subtitle| {
                        this.child(
                            div()
                                .debug_selector(|| "status-toast-subtitle".into())
                                .child(
                                    Label::new(subtitle)
                                        .size(LabelSize::Custom(rems_from_px(11.5)))
                                        .color(Color::Muted),
                                ),
                        )
                    }),
            )
            .when_some(self.action.as_ref(), |this, action| {
                this.child(
                    Button::new(action.id.clone(), action.label.clone())
                        .style(ButtonStyle::Outlined)
                        .size(ButtonSize::Compact)
                        .tooltip(Tooltip::for_action_title(
                            action.label.clone(),
                            &toast::RunAction,
                        ))
                        .when_some(action.on_click.clone(), |el, handler| {
                            el.on_click(move |_click_event, window, cx| handler(window, cx))
                        }),
                )
            })
            .when(self.show_dismiss, |this| {
                let handle = self.this_handle.clone();
                this.child(
                    IconButton::new("dismiss", IconName::Close)
                        .shape(ui::IconButtonShape::Square)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text(t("Dismiss")))
                        .on_click(move |_click_event, _window, cx| {
                            handle.update(cx, |_, cx| {
                                cx.emit(DismissEvent);
                            });
                        }),
                )
            })
    }
}

/// The tile behind a toast's status icon: the panel fill under a control-coloured
/// hairline, so the icon's own colour carries the status.
#[derive(Debug, Clone, Copy, PartialEq)]
struct StatusTileColors {
    background: Hsla,
    border: Hsla,
}

impl StatusTileColors {
    fn resolve(cx: &App) -> Self {
        let colors = cx.theme().colors();
        Self {
            background: colors.panel_background,
            border: colors.border_selected,
        }
    }
}

impl ToastView for StatusToast {
    fn action(&self) -> Option<ToastAction> {
        self.action.clone()
    }

    fn auto_dismiss(&self) -> bool {
        self.auto_dismiss
    }
}

impl Focusable for StatusToast {
    fn focus_handle(&self, _cx: &App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for StatusToast {}

impl Component for StatusToast {
    fn scope() -> ComponentScope {
        ComponentScope::Notification
    }

    fn preview(_window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let text_example = StatusToast::new("Operation completed", cx, |this, _| this);

        let action_example = StatusToast::new("Update ready to install", cx, |this, _cx| {
            this.action("Restart", |_, _| {})
        });

        let dismiss_button_example =
            StatusToast::new("Dismiss Button", cx, |this, _| this.dismiss_button(true));

        let icon_example = StatusToast::new(
            "Nathan Sobo accepted your contact request",
            cx,
            |this, _| {
                this.icon(
                    Icon::new(IconName::Check)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
            },
        );

        let success_example = StatusToast::new("Pushed 4 changes to `zed/main`", cx, |this, _| {
            this.icon(
                Icon::new(IconName::Check)
                    .size(IconSize::Small)
                    .color(Color::Success),
            )
        });

        let error_example = StatusToast::new(
            "git push: Couldn't find remote origin `iamnbutler/zed`",
            cx,
            |this, _cx| {
                this.icon(
                    Icon::new(IconName::XCircle)
                        .size(IconSize::Small)
                        .color(Color::Error),
                )
                .action("More Info", |_, _| {})
            },
        );

        let warning_example = StatusToast::new("You have outdated settings", cx, |this, _cx| {
            this.icon(
                Icon::new(IconName::Warning)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .action("More Info", |_, _| {})
        });

        let pr_example =
            StatusToast::new("`zed/new-notification-system` created!", cx, |this, _cx| {
                this.icon(
                    Icon::new(IconName::GitBranch)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .action("Open Pull Request", |_, cx| {
                    cx.open_url("https://github.com/")
                })
            });

        Some(
            v_flex()
                .gap_6()
                .p_4()
                .children(vec![
                    example_group_with_title(
                        "Basic Toast",
                        vec![
                            single_example("Text", div().child(text_example).into_any_element()),
                            single_example(
                                "Action",
                                div().child(action_example).into_any_element(),
                            ),
                            single_example("Icon", div().child(icon_example).into_any_element()),
                            single_example(
                                "Dismiss Button",
                                div().child(dismiss_button_example).into_any_element(),
                            ),
                        ],
                    ),
                    example_group_with_title(
                        "Examples",
                        vec![
                            single_example(
                                "Success",
                                div().child(success_example).into_any_element(),
                            ),
                            single_example("Error", div().child(error_example).into_any_element()),
                            single_example(
                                "Warning",
                                div().child(warning_example).into_any_element(),
                            ),
                            single_example("Create PR", div().child(pr_example).into_any_element()),
                        ],
                    )
                    .vertical(),
                ])
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AvailableSpace, TestAppContext, point, size};
    use theme::{DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME, GlobalTheme, ThemeRegistry};
    use ui::prelude::*;

    use super::*;

    #[gpui::test]
    fn the_status_tile_is_a_panel_fill_with_a_control_hairline(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            for name in [DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME] {
                let theme = ThemeRegistry::global(cx)
                    .get(name)
                    .expect("the base themes are registered");
                GlobalTheme::update_theme(cx, std::sync::Arc::new((*theme).clone()));
                let colors = cx.theme().colors().clone();
                let tile = StatusTileColors::resolve(cx);
                assert_eq!(tile.background, colors.panel_background, "{name}");
                assert_eq!(tile.border, colors.border_selected, "{name}");
                assert_ne!(
                    tile.background, colors.element_background,
                    "{name}: the tile must be distinguishable from the toast's own fill"
                );
            }
        });
    }

    #[gpui::test]
    fn a_subtitle_sits_under_the_message_and_makes_the_toast_taller(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let cx = cx.add_empty_window();
        let plain =
            cx.update(|_, cx| StatusToast::new("Synchronized with remotes", cx, |this, _| this));
        let detailed = cx.update(|_, cx| {
            StatusToast::new("Synchronized with remotes", cx, |this, _| {
                this.subtitle("main <- origin/main - 2 new branches")
            })
        });
        let available = size(
            AvailableSpace::Definite(px(600.)),
            AvailableSpace::Definite(px(200.)),
        );

        cx.draw(point(px(0.), px(0.)), available, |_, _| div().child(plain));
        let plain_height = cx.debug_bounds("status-toast").expect("drawn").size.height;
        assert!(
            cx.debug_bounds("status-toast-subtitle").is_none(),
            "a toast without a subtitle draws no second line"
        );

        cx.draw(point(px(0.), px(0.)), available, |_, _| {
            div().child(detailed)
        });
        let title = cx
            .debug_bounds("status-toast-title")
            .expect("the message is drawn");
        let subtitle = cx
            .debug_bounds("status-toast-subtitle")
            .expect("the subtitle is drawn");
        assert!(
            subtitle.origin.y >= title.origin.y + title.size.height,
            "subtitle {subtitle:?} must start below the message {title:?}"
        );
        let detailed_height = cx.debug_bounds("status-toast").expect("drawn").size.height;
        assert!(detailed_height > plain_height);
    }

    #[gpui::test]
    fn a_toast_holds_its_icon_in_a_22_tile_12_in_from_the_left(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let cx = cx.add_empty_window();
        let toast = cx.update(|_, cx| {
            StatusToast::new("Saved", cx, |this, _| {
                this.icon(Icon::new(IconName::Check).color(Color::Success))
            })
        });
        cx.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(600.)),
                AvailableSpace::Definite(px(200.)),
            ),
            |_, _| div().child(toast),
        );

        let toast = cx.debug_bounds("status-toast").expect("the toast is drawn");
        let tile = cx
            .debug_bounds("status-toast-tile")
            .expect("and so is the tile behind its icon");
        assert_eq!(tile.size, size(px(22.), px(22.)));
        // The toast's own 1px border, then the design's 12px of left padding.
        assert_eq!(tile.origin.x - toast.origin.x, px(13.));
        // 10px of padding above and below, inside the same border.
        assert_eq!(toast.size.height, px(1. + 10. + 22. + 10. + 1.));
    }
}
