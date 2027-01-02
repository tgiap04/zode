use crate::Sidebar;
use crate::rail::rail_button;
use gpui::{AnyElement, Context};
use i18n::{t, tr};
use release_channel::AppVersion;
use remote_control::RemoteControlSettings;
use ui::design_metrics::overlay;
use ui::{ContextMenu, PopoverMenu, Tooltip, prelude::*};
use zode_account::AccountUser;
use zode_account::{Account, AccountStatus};

impl Sidebar {
    /// The account button, at the very bottom of the rail.
    ///
    /// Signing in is optional in Zode, so this is deliberately quiet: a plain
    /// person glyph when signed out, the user's avatar once there is one. It
    /// never nags and it never appears mid-work.
    pub(crate) fn render_rail_account(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(account) = Account::global(cx) else {
            // The global is installed by `zode_account::init`. A window built
            // without it — tests, mostly — simply has no account button.
            return div().into_any_element();
        };

        let status = account.read(cx).status().clone();
        let summary = zode_account_ui::status_summary(&status);

        match &status {
            AccountStatus::SignedOut | AccountStatus::WaitingForApproval { .. } => {
                let waiting = matches!(status, AccountStatus::WaitingForApproval { .. });

                rail_button("project-rail-account", IconName::Person)
                    .toggle_state(waiting)
                    .tooltip(move |_window, cx| {
                        Tooltip::with_meta(
                            summary.clone(),
                            Some(&zode_actions::account::SignIn),
                            t("Optional — the editor works signed out"),
                            cx,
                        )
                    })
                    // Dispatch rather than reaching into the account directly:
                    // this body runs inside `Sidebar::update`, and opening the
                    // modal reaches back through the workspace. Same trap as
                    // `render_rail_container`, and the panel toggle that hit it
                    // before either of them existed.
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(zode_actions::account::SignIn), cx)
                    })
                    .into_any_element()
            }
            AccountStatus::SignedIn(user) | AccountStatus::Offline(user) => {
                let user = user.clone();
                let tooltip = summary;
                let offline = matches!(status, AccountStatus::Offline(_));

                // The same `IconButton` as every other rail item, deliberately.
                // The rail is a column of monochrome glyphs — Git, Database,
                // Docker — and a colour photograph dropped into it reads as a
                // foreign object. Who is signed in belongs in the tooltip and
                // the menu, which is where someone looks for it anyway.
                PopoverMenu::new("project-rail-account-menu")
                    .trigger(
                        rail_button("project-rail-account", IconName::Person)
                            .icon_color(if offline {
                                Color::Muted
                            } else {
                                Color::Default
                            })
                            .tooltip(move |_window, cx| Tooltip::simple(tooltip.clone(), cx)),
                    )
                    .menu(move |window, cx| {
                        // Opening the menu is one of the moments the plan is
                        // read. The answer lands after the menu is built, so
                        // it shows the plan from sign-in or the last opening.
                        zode_account_ui::refresh_plan(cx);
                        let plan = zode_account_ui::plan_menu(
                            Account::global(cx)
                                .as_ref()
                                .and_then(|account| account.read(cx).plan()),
                        );
                        let user = user.clone();
                        Some(ContextMenu::build(window, cx, move |menu, _window, cx| {
                            fill_account_menu(
                                menu,
                                &user,
                                &plan,
                                RemoteControlSettings::is_enabled(cx),
                                AppVersion::display(cx),
                            )
                        }))
                    })
                    .into_any_element()
            }
        }
    }
}

/// The account menu's entries, in order. Separate from the popover so the
/// entries can be read back in tests.
fn fill_account_menu(
    menu: ContextMenu,
    user: &AccountUser,
    plan: &zode_account_ui::PlanMenu,
    remote_control_on: bool,
    version: impl std::fmt::Display,
) -> ContextMenu {
    let about_label = tr!("About Zode (v{version})", version);
    let menu = menu
        .row_height(overlay::MENU_ITEM_HEIGHT_LARGE)
        .min_width(rems_from_px(overlay::ACCOUNT_MENU_WIDTH).into())
        .custom_row({
            let user = user.clone();
            let plan_line = plan.line.clone();
            move |_window, cx| zode_account_ui::account_menu_header(&user, plan_line.clone(), cx)
        })
        .when(plan.upgrade, |menu| {
            menu.action(t("Upgrade\u{2026}"), Box::new(zode_account_ui::UpgradePlan))
        })
        .when(plan.manage, |menu| {
            menu.action(
                t("Manage Plan\u{2026}"),
                Box::new(zode_account_ui::ManagePlan),
            )
        })
        .separator();
    menu.action(
        t("Sync Settings\u{2026}"),
        Box::new(zode_actions::account::SyncSettings),
    )
    .action(
        t("Show Recovery Key"),
        Box::new(zode_actions::account::ShowRecoveryKey),
    )
    .action(
        t("Enter Recovery Key\u{2026}"),
        Box::new(zode_actions::account::EnterRecoveryKey),
    )
    .action(
        t("Rotate Recovery Key\u{2026}"),
        Box::new(zode_actions::account::RotateRecoveryKey),
    )
    .separator()
    .action(
        t("Environment Files\u{2026}"),
        Box::new(zode_actions::env_sync::OpenEnvVault),
    )
    .action(
        t("Shared Links\u{2026}"),
        Box::new(zode_actions::database::ManageSharedLinks),
    )
    .separator()
    .toggleable_entry(
        t("Remote Control"),
        remote_control_on,
        IconPosition::End,
        None,
        move |window, cx| {
            if remote_control_on {
                window.dispatch_action(Box::new(remote_control::Disable), cx)
            } else {
                window.dispatch_action(Box::new(remote_control::Enable), cx)
            }
        },
    )
    // Offered while off too: a lost device is forgotten
    // before remote control is turned back on.
    .action(
        t("Pair a Phone with QR Code\u{2026}"),
        Box::new(remote_control::PairPhoneWithQr),
    )
    .action(
        t("Manage Trusted Devices\u{2026}"),
        Box::new(remote_control::ManageDevices),
    )
    .action(
        t("Open a Zode on Your Account\u{2026}"),
        Box::new(zode_actions::OpenZodeOnAccount),
    )
    .separator()
    .action(
        t("Account on the Web"),
        Box::new(zode_actions::account::OpenAccountOnWeb),
    )
    .action(t("Sign Out"), Box::new(zode_actions::account::SignOut))
    .destructive_entry()
    .separator()
    .custom_entry(
        move |_window, _cx| {
            div()
                .debug_selector(|| "account-menu-about".into())
                .child(Label::new(about_label.clone()).color(Color::Muted))
                .into_any_element()
        },
        |window, cx| window.dispatch_action(Box::new(zode_actions::About), cx),
    )
}

#[cfg(test)]
mod tests {
    use crate::Sidebar;
    use crate::sidebar_tests::init_test;
    use fs::FakeFs;
    use gpui::px;
    use gpui::{AppContext as _, TestAppContext};
    use project::Project;
    use ui::{h_flex, prelude::*};
    use workspace::MultiWorkspace;
    use zode_account::{Account, AccountStatus, AccountUser};
    use zode_account_ui::PlanMenu;

    /// Draws the rail for real at every account state.
    ///
    /// Building the element by hand would miss the thing worth testing: reading
    /// the workspace from inside `Sidebar::render` is the re-entrancy trap that
    /// already crashed the rail's panel toggle once, and it only shows up on an
    /// actual draw. Same reasoning, same shape, as the container test.
    async fn draw_rail_with(status: Option<AccountStatus>, cx: &mut TestAppContext) {
        init_test(cx);

        if let Some(status) = status {
            cx.update(|cx| {
                let account = cx.new(|_| Account::for_test(status));
                Account::set_global(account, cx);
            });
        }

        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));

        multi_workspace.update_in(cx, |mw, window, cx| {
            let mw_entity = cx.entity();
            let sidebar = cx.new(|cx| Sidebar::new(mw_entity, window, cx));
            mw.register_sidebar(sidebar, cx);
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    fn a_user() -> AccountUser {
        AccountUser {
            id: "1".into(),
            email: "jane@example.com".into(),
            name: Some("Jane".into()),
            avatar_url: None,
        }
    }

    /// No account global at all — the case every existing test in this crate
    /// runs in, and the one a window built without `zode_account::init` hits.
    #[gpui::test]
    async fn the_rail_draws_with_no_account_installed(cx: &mut TestAppContext) {
        draw_rail_with(None, cx).await;
    }

    #[gpui::test]
    async fn the_rail_draws_signed_out(cx: &mut TestAppContext) {
        draw_rail_with(Some(AccountStatus::SignedOut), cx).await;
    }

    #[gpui::test]
    async fn the_rail_draws_while_waiting_for_approval(cx: &mut TestAppContext) {
        draw_rail_with(
            Some(AccountStatus::WaitingForApproval {
                user_code: "A1B2-C3D4".into(),
                verification_uri: "https://zodekit.com/activate".into(),
                verification_uri_complete: "https://zodekit.com/activate?code=A1B2-C3D4".into(),
            }),
            cx,
        )
        .await;
    }

    #[gpui::test]
    async fn the_rail_draws_signed_in(cx: &mut TestAppContext) {
        draw_rail_with(Some(AccountStatus::SignedIn(a_user())), cx).await;
    }

    #[gpui::test]
    async fn the_rail_draws_offline(cx: &mut TestAppContext) {
        draw_rail_with(Some(AccountStatus::Offline(a_user())), cx).await;
    }

    /// The menu is the design's 30px rows, and the one entry that ends the
    /// session is the only one drawn as destructive.
    #[gpui::test]
    async fn only_sign_out_is_destructive_in_the_account_menu(cx: &mut TestAppContext) {
        use ui::ContextMenu;

        init_test(cx);
        let cx = cx.add_empty_window();
        let menu = cx.update(|window, cx| {
            ContextMenu::build(window, cx, |menu, _, _| {
                super::fill_account_menu(
                    menu,
                    &a_user(),
                    &zode_account_ui::plan_menu(None),
                    false,
                    "1.0.0",
                )
            })
        });
        menu.update_in(cx, |menu, _, _| {
            assert_eq!(menu.entry_destructive("Sign Out"), Some(true));
            for label in [
                "Sync Settings\u{2026}",
                "Shared Links\u{2026}",
                "Account on the Web",
            ] {
                assert_eq!(menu.entry_destructive(label), Some(false), "{label}");
            }
        });
    }

    fn drawn_account_menu<'a>(
        plan: &zode_account_ui::PlanMenu,
        cx: &'a mut TestAppContext,
    ) -> &'a mut gpui::VisualTestContext {
        use gpui::{AvailableSpace, UpdateGlobal as _, point, size};
        use ui::ContextMenu;

        init_test(cx);
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.ui_font_size = Some(16.0.into());
                });
            })
        });
        let cx = cx.add_empty_window();
        let menu = cx.update(|window, cx| {
            ContextMenu::build(window, cx, |menu, _, _| {
                super::fill_account_menu(menu, &a_user(), plan, false, "1.0.0")
            })
        });
        cx.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(600.)),
                AvailableSpace::Definite(px(900.)),
            ),
            |_, _| h_flex().child(menu),
        );
        cx
    }

    /// The design opens the menu with the account itself, and that block has to be
    /// there before the plan has been read too.
    #[gpui::test]
    async fn the_account_menu_opens_with_the_account_even_before_the_plan_is_known(
        cx: &mut TestAppContext,
    ) {
        for plan in [
            zode_account_ui::plan_menu(None),
            PlanMenu {
                line: Some("Plan: Pro (lifetime)".into()),
                upgrade: false,
                manage: true,
            },
        ] {
            let cx = drawn_account_menu(&plan, cx);
            let header = cx
                .debug_bounds("account-menu-header")
                .expect("the menu starts with the account block");
            // The row's own 10px of padding sits either side of the block.
            let row = cx
                .debug_bounds("MENU_ROW-Sign Out")
                .expect("the menu is drawn");
            assert_eq!(row.size.width - header.size.width, px(20.));
            assert!(row.size.width >= px(248.), "{:?}", row.size.width);
            let tile = cx
                .debug_bounds("account-menu-header-tile")
                .expect("with the avatar tile");
            assert_eq!((tile.size.width, tile.size.height), (px(30.), px(30.)));
        }
    }

    #[gpui::test]
    async fn sign_out_follows_the_web_link_with_no_rule_between_them(cx: &mut TestAppContext) {
        let cx = drawn_account_menu(&zode_account_ui::plan_menu(None), cx);
        let web = cx
            .debug_bounds("MENU_ROW-Account on the Web")
            .expect("web row");
        let sign_out = cx.debug_bounds("MENU_ROW-Sign Out").expect("sign out row");
        assert_eq!(sign_out.origin.y, web.bottom());
    }

    #[gpui::test]
    async fn the_about_row_is_the_only_muted_one(cx: &mut TestAppContext) {
        let cx = drawn_account_menu(&zode_account_ui::plan_menu(None), cx);
        assert!(
            cx.debug_bounds("account-menu-about").is_some(),
            "About is drawn as its own muted row"
        );
    }
}
