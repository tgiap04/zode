mod application_menu;
mod onboarding_banner;
mod title_bar_settings;

use crate::application_menu::{ApplicationMenu, show_menus};
use arrayvec::ArrayVec;
use git_ui::worktree_picker::WorktreePicker;
use i18n::{t, tr};
pub use platform_title_bar::{
    self, DraggedWindowTab, MergeAllWindows, MoveTabToNewWindow, PlatformTitleBar,
    ShowNextWindowTab, ShowPreviousWindowTab,
};
use project::linked_worktree_short_name;

#[cfg(not(target_os = "macos"))]
use crate::application_menu::{
    ActivateDirection, ActivateMenuLeft, ActivateMenuRight, OpenApplicationMenu,
};

use client::UserStore;

use gpui::{
    Action, AnyElement, App, Context, Entity, Focusable, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, Styled, Subscription, WeakEntity, Window, actions, div,
};
use onboarding_banner::OnboardingBanner;
use project::{Project, git_store::GitStoreEvent, trusted_worktrees::TrustedWorktrees};
use remote::RemoteConnectionOptions;
use settings::Settings;

use theme::ActiveTheme;
use title_bar_settings::TitleBarSettings;
use ui::{
    ButtonLike, IconWithIndicator, Indicator, KeyBinding, KeybindingHint, PopoverMenu, TintColor,
    Tooltip, design_metrics::overlay, prelude::*, utils::platform_title_bar_height,
};
use util::ResultExt;
use workspace::{MultiWorkspace, ToggleWorktreeSecurity, Workspace, dock::DockPosition};

use zode_actions::OpenRemote;

pub use onboarding_banner::restore_banner;

const MAX_PROJECT_NAME_LENGTH: usize = 40;
const MAX_BRANCH_NAME_LENGTH: usize = 40;
const MAX_SHORT_SHA_LENGTH: usize = 8;

actions!(
    collab,
    [
        /// Toggles the project menu dropdown.
        ToggleProjectMenu,
        /// Switches to a different git branch.
        SwitchBranch
    ]
);

pub fn init(cx: &mut App) {
    platform_title_bar::PlatformTitleBar::init(cx);

    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let multi_workspace = workspace.multi_workspace().cloned();
        let item = cx.new(|cx| TitleBar::new("title-bar", workspace, multi_workspace, window, cx));
        workspace.set_titlebar_item(item.into(), window, cx);

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, action: &OpenApplicationMenu, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| menu.open_menu(action, window, cx));
                    }
                });
            }
        });

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, _: &ActivateMenuRight, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| {
                            menu.navigate_menus_in_direction(ActivateDirection::Right, window, cx)
                        });
                    }
                });
            }
        });

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, _: &ActivateMenuLeft, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| {
                            menu.navigate_menus_in_direction(ActivateDirection::Left, window, cx)
                        });
                    }
                });
            }
        });
    })
    .detach();
}

pub struct TitleBar {
    platform_titlebar: Entity<PlatformTitleBar>,
    project: Entity<Project>,
    user_store: Entity<UserStore>,
    workspace: WeakEntity<Workspace>,
    multi_workspace: Option<WeakEntity<MultiWorkspace>>,
    application_menu: Option<Entity<ApplicationMenu>>,
    _subscriptions: Vec<Subscription>,
    banner: Option<Entity<OnboardingBanner>>,
}

impl Render for TitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.multi_workspace.is_none() {
            if let Some(mw) = self
                .workspace
                .upgrade()
                .and_then(|ws| ws.read(cx).multi_workspace().cloned())
            {
                self.multi_workspace = Some(mw.clone());
                self.platform_titlebar.update(cx, |titlebar, _cx| {
                    titlebar.set_multi_workspace(mw);
                });
            }
        }

        let title_bar_settings = *TitleBarSettings::get_global(cx);
        let button_layout = title_bar_settings.button_layout;

        let show_menus = show_menus(cx);

        let mut children = <ArrayVec<_, 4>>::new();

        let mut project_name = None;
        let mut repository = None;
        let mut linked_worktree_name = None;
        if let Some(worktree) = self.effective_active_worktree(cx) {
            repository = self.get_repository_for_worktree(&worktree, cx);
            let worktree = worktree.read(cx);
            project_name = worktree
                .root_name()
                .file_name()
                .map(|name| SharedString::from(name.to_string()));
            if let Some(repo) = &repository {
                let repo = repo.read(cx);
                linked_worktree_name = linked_worktree_short_name(
                    repo.original_repo_abs_path.as_ref(),
                    repo.work_directory_abs_path.as_ref(),
                );
                if let Some(name) = repo
                    .original_repo_abs_path
                    .file_name()
                    .and_then(|name| name.to_str())
                {
                    project_name = Some(SharedString::from(name.to_string()));
                }
            }
        }

        let left_group = h_flex()
            .h_full()
            .gap_0p5()
            .map(|title_bar| {
                let mut render_project_items =
                    title_bar_settings.show_branch_name || title_bar_settings.show_project_items;
                title_bar
                    .when_some(
                        self.application_menu.clone().filter(|_| !show_menus),
                        |title_bar, menu| {
                            render_project_items &=
                                !menu.update(cx, |menu, cx| menu.hides_project_items(cx));
                            title_bar.child(menu)
                        },
                    )
                    .children(self.render_restricted_mode(cx))
                    .when(render_project_items, |title_bar| {
                        title_bar
                            .when(title_bar_settings.show_project_items, |title_bar| {
                                title_bar
                                    .children(self.render_project_host(cx))
                                    .child(self.render_project_name(project_name, window, cx))
                            })
                            .when_some(
                                repository.filter(|_| title_bar_settings.show_branch_name),
                                |title_bar, repository| {
                                    title_bar.children(self.render_project_branch(
                                        repository,
                                        linked_worktree_name,
                                        cx,
                                    ))
                                },
                            )
                    })
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        children.push(left_group.into_any_element());

        children.push(self.render_search_bar(window, cx));
        children.push(self.render_layout_controls(cx));

        if title_bar_settings.show_onboarding_banner {
            if let Some(banner) = &self.banner {
                children.push(banner.clone().into_any_element())
            }
        }

        if show_menus {
            self.platform_titlebar.update(cx, |this, _| {
                this.set_button_layout(button_layout);
                this.set_children(
                    self.application_menu
                        .clone()
                        .map(|menu| menu.into_any_element()),
                );
            });

            let height = platform_title_bar_height(window);
            let title_bar_color = self.platform_titlebar.update(cx, |platform_titlebar, cx| {
                platform_titlebar.title_bar_color(window, cx)
            });

            v_flex()
                .w_full()
                .child(self.platform_titlebar.clone().into_any_element())
                .child(
                    h_flex()
                        .bg(title_bar_color)
                        .h(height)
                        .pl_2()
                        // The layout controls end this row, and their own px_1 is
                        // not enough to keep them off the window edge.
                        .pr_2()
                        .justify_between()
                        .w_full()
                        .children(children),
                )
                .into_any_element()
        } else {
            self.platform_titlebar.update(cx, |this, _| {
                this.set_button_layout(button_layout);
                this.set_children(children);
            });
            self.platform_titlebar.clone().into_any_element()
        }
    }
}

impl TitleBar {
    pub fn new(
        id: impl Into<ElementId>,
        workspace: &Workspace,
        multi_workspace: Option<WeakEntity<MultiWorkspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let project = workspace.project().clone();
        let git_store = project.read(cx).git_store().clone();
        let user_store = workspace.app_state().user_store.clone();

        let platform_style = PlatformStyle::platform();
        let application_menu = match platform_style {
            PlatformStyle::Mac => {
                if option_env!("ZODE_USE_CROSS_PLATFORM_MENU").is_some() {
                    Some(cx.new(|cx| ApplicationMenu::new(false, window, cx)))
                } else {
                    None
                }
            }
            PlatformStyle::Linux | PlatformStyle::Windows => {
                Some(cx.new(|cx| ApplicationMenu::new(true, window, cx)))
            }
        };

        let mut subscriptions = Vec::new();
        subscriptions.push(
            cx.observe(&workspace.weak_handle().upgrade().unwrap(), |_, _, cx| {
                cx.notify()
            }),
        );
        for dock in [
            workspace.left_dock(),
            workspace.bottom_dock(),
            workspace.right_dock(),
        ] {
            subscriptions.push(cx.observe(dock, |_, _, cx| cx.notify()));
        }

        subscriptions.push(cx.observe_window_activation(window, Self::window_activation_changed));
        subscriptions.push(
            cx.subscribe(&git_store, move |_, _, event, cx| match event {
                GitStoreEvent::ActiveRepositoryChanged(_)
                | GitStoreEvent::RepositoryUpdated(_, _, true) => {
                    cx.notify();
                }
                _ => {}
            }),
        );
        subscriptions.push(cx.observe(&user_store, |_a, _, cx| cx.notify()));
        if let Some(workspace_entity) = workspace.weak_handle().upgrade() {
            subscriptions.push(cx.subscribe(
                &workspace_entity,
                |_, _, event: &workspace::Event, cx| {
                    if matches!(event, workspace::Event::WorktreeCreationChanged) {
                        cx.notify();
                    }
                },
            ));
        }
        subscriptions.push(cx.observe_button_layout_changed(window, |_, _, cx| cx.notify()));
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            subscriptions.push(cx.subscribe(&trusted_worktrees, |_, _, _, cx| {
                cx.notify();
            }));
        }

        let platform_titlebar = cx.new(|cx| {
            let mut titlebar = PlatformTitleBar::new(id, cx);
            if let Some(mw) = multi_workspace.clone() {
                titlebar = titlebar.with_multi_workspace(mw);
            }
            titlebar
        });

        let this = Self {
            platform_titlebar,
            application_menu,
            workspace: workspace.weak_handle(),
            multi_workspace,
            project,
            user_store,
            _subscriptions: subscriptions,
            banner: None,
        };

        this
    }

    fn worktree_count(&self, cx: &App) -> usize {
        self.project.read(cx).visible_worktrees(cx).count()
    }

    /// A VS Code-style command centre: a click target in the middle of the
    /// title bar that opens the file finder. Wrapped in a flexible spacer so
    /// it stays centred as the project/branch group on its left changes
    /// width.
    fn render_search_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        // VS Code's command centre shows the folder name rather than a search
        // prompt, and opens quick-open on click -- which is what this does.
        let label = self
            .effective_active_worktree(cx)
            .and_then(|worktree| {
                worktree
                    .read(cx)
                    .root_name()
                    .file_name()
                    .map(|name| name.to_string())
            })
            .unwrap_or_else(|| t("Search").to_string());

        let search_hint = KeyBinding::for_action(&workspace::ToggleFileFinder::default(), cx);

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .px_2()
            .child(Self::render_action_button(
                "title-bar-go-back",
                IconName::ArrowLeft,
                t("Go Back"),
                workspace::GoBack,
            ))
            .child(Self::render_action_button(
                "title-bar-go-forward",
                IconName::ArrowRight,
                t("Go Forward"),
                workspace::GoForward,
            ))
            .child(
                h_flex()
                    .id("title-bar-search")
                    .debug_selector(|| "title-bar-search".into())
                    .h(rems_from_px(overlay::SEARCH_PILL_HEIGHT))
                    .w(rems_from_px(overlay::SEARCH_PILL_WIDTH))
                    .max_w_full()
                    .px_2()
                    .gap_1p5()
                    .rounded(px(overlay::SEARCH_PILL_RADIUS))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.panel_background)
                    .cursor_pointer()
                    .hover(|style| style.bg(colors.element_hover))
                    .child(
                        Icon::new(IconName::MagnifyingGlass)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(label)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                    )
                    .when(search_hint.has_binding(window), |this| {
                        this.child(KeybindingHint::new(search_hint, colors.panel_background))
                    })
                    .on_click(|_, window, cx| {
                        window
                            .dispatch_action(Box::new(workspace::ToggleFileFinder::default()), cx);
                    })
                    // Scoped to the search box itself, not the `flex_1` wrapper:
                    // that wrapper spans every remaining pixel of the title bar,
                    // and swallowing mouse-down there would also swallow the
                    // title bar's own double-click-to-zoom and drag-to-move.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .tooltip(move |_window, cx| {
                        Tooltip::for_action(
                            t("Search Files"),
                            &workspace::ToggleFileFinder::default(),
                            cx,
                        )
                    }),
            )
            .into_any_element()
    }

    /// An icon button that dispatches its action rather than reaching into an
    /// entity — the title bar sits inside `Sidebar`-adjacent render paths, and
    /// dispatching defers past whatever borrow is live when the click lands.
    fn render_action_button<A: Action + Clone>(
        id: &'static str,
        icon: IconName,
        tooltip: &'static str,
        action: A,
    ) -> IconButton {
        IconButton::new(id, icon)
            .icon_size(IconSize::Small)
            .icon_color(Color::Muted)
            .tooltip({
                let action = action.clone();
                move |_window, cx| Tooltip::for_action(tooltip, &action, cx)
            })
            .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
    }

    /// Left, bottom and right, in that order.
    ///
    /// Read from the docks themselves rather than remembered here: a dock can
    /// be opened by something other than these buttons, and the toggle should
    /// show it whichever way it happened. A dock behind another dock's zoomed
    /// panel is open but not on screen, so it stays unlit, the same call
    /// `Workspace::toggle_dock` makes when the button is pressed.
    fn lit_dock_toggles(&self, cx: &App) -> [bool; 3] {
        let Some(workspace) = self.workspace.upgrade() else {
            return [false; 3];
        };
        let workspace = workspace.read(cx);
        [
            DockPosition::Left,
            DockPosition::Bottom,
            DockPosition::Right,
        ]
        .map(|position| workspace.is_dock_visible(position, cx))
    }

    /// VS Code parks its layout toggles at the far right of the title bar.
    /// Its fourth button opens a "customize layout" menu that has no equivalent
    /// here, so only the three dock toggles are carried over.
    fn render_layout_controls(&self, cx: &App) -> AnyElement {
        let [left_lit, bottom_lit, right_lit] = self.lit_dock_toggles(cx);

        h_flex()
            .gap_0p5()
            .px_1()
            .child(
                Self::render_action_button(
                    "title-bar-toggle-left-dock",
                    IconName::PanelLeft,
                    t("Toggle Left Dock"),
                    workspace::ToggleLeftDock,
                )
                .toggle_state(left_lit),
            )
            .child(
                Self::render_action_button(
                    "title-bar-toggle-bottom-dock",
                    IconName::PanelBottom,
                    t("Toggle Bottom Dock"),
                    workspace::ToggleBottomDock,
                )
                .toggle_state(bottom_lit),
            )
            .child(
                Self::render_action_button(
                    "title-bar-toggle-right-dock",
                    IconName::PanelRight,
                    t("Toggle Right Dock"),
                    workspace::ToggleRightDock,
                )
                .toggle_state(right_lit),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .into_any_element()
    }

    /// Returns the worktree to display in the title bar.
    /// - Prefer the worktree owning the project's active repository
    /// - Fall back to the first visible worktree
    pub fn effective_active_worktree(&self, cx: &App) -> Option<Entity<project::Worktree>> {
        let project = self.project.read(cx);

        if let Some(repo) = project.active_repository(cx) {
            let repo = repo.read(cx);
            let repo_path = &repo.work_directory_abs_path;

            for worktree in project.visible_worktrees(cx) {
                let worktree_path = worktree.read(cx).abs_path();
                if worktree_path == *repo_path || worktree_path.starts_with(repo_path.as_ref()) {
                    return Some(worktree);
                }
            }
        }

        project.visible_worktrees(cx).next()
    }

    fn get_repository_for_worktree(
        &self,
        worktree: &Entity<project::Worktree>,
        cx: &App,
    ) -> Option<Entity<project::git_store::Repository>> {
        let project = self.project.read(cx);
        let git_store = project.git_store().read(cx);
        let worktree_path = worktree.read(cx).abs_path();

        git_store
            .repositories()
            .values()
            .filter(|repo| {
                let repo_path = &repo.read(cx).work_directory_abs_path;
                worktree_path == *repo_path || worktree_path.starts_with(repo_path.as_ref())
            })
            .max_by_key(|repo| repo.read(cx).work_directory_abs_path.as_os_str().len())
            .cloned()
    }

    fn render_remote_project_connection(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspace = self.workspace.clone();

        let options = self.project.read(cx).remote_connection_options(cx)?;
        let host: SharedString = options.display_name().into();

        let (nickname, tooltip_title, icon) = match options {
            RemoteConnectionOptions::Ssh(options) => (
                options.nickname.map(|nick| nick.into()),
                t("Remote Project"),
                IconName::Server,
            ),
            RemoteConnectionOptions::Wsl(_) => (None, t("Remote Project"), IconName::Linux),
            RemoteConnectionOptions::Docker(_dev_container_connection) => {
                (None, t("Dev Container"), IconName::Box)
            }
            RemoteConnectionOptions::Relay(_) => {
                (None, t("Project on another Zode"), IconName::Link)
            }
            #[cfg(any(test, feature = "test-support"))]
            RemoteConnectionOptions::Mock(_) => (None, "Mock Remote Project", IconName::Server),
        };

        let nickname = nickname.unwrap_or_else(|| host.clone());

        let (indicator_color, meta) = match self.project.read(cx).remote_connection_state(cx)? {
            remote::ConnectionState::Connecting => {
                (Color::Info, tr!("Connecting to: {host}", host))
            }
            remote::ConnectionState::Connected => {
                (Color::Success, tr!("Connected to: {host}", host))
            }
            remote::ConnectionState::HeartbeatMissed => (
                Color::Warning,
                tr!("Connection attempt to {host} missed. Retrying...", host),
            ),
            remote::ConnectionState::Reconnecting => (
                Color::Warning,
                tr!("Lost connection to {host}. Reconnecting...", host),
            ),
            remote::ConnectionState::Disconnected => {
                (Color::Error, tr!("Disconnected from {host}", host))
            }
        };

        let icon_color = match self.project.read(cx).remote_connection_state(cx)? {
            remote::ConnectionState::Connecting => Color::Info,
            remote::ConnectionState::Connected => Color::Default,
            remote::ConnectionState::HeartbeatMissed => Color::Warning,
            remote::ConnectionState::Reconnecting => Color::Warning,
            remote::ConnectionState::Disconnected => Color::Error,
        };

        let meta = SharedString::from(meta);

        Some(
            PopoverMenu::new("remote-project-menu")
                .menu(move |window, cx| {
                    let workspace_entity = workspace.upgrade()?;
                    let fs = workspace_entity.read(cx).project().read(cx).fs().clone();
                    Some(recent_projects::RemoteServerProjects::popover(
                        fs,
                        workspace.clone(),
                        false,
                        window,
                        cx,
                    ))
                })
                .trigger_with_tooltip(
                    ButtonLike::new("remote_project")
                        .selected_style(ButtonStyle::Selected)
                        .child(
                            h_flex()
                                .gap_2()
                                .max_w_32()
                                .child(
                                    IconWithIndicator::new(
                                        Icon::new(icon).size(IconSize::Small).color(icon_color),
                                        Some(Indicator::dot().color(indicator_color)),
                                    )
                                    .indicator_border_color(Some(
                                        cx.theme().colors().title_bar_background,
                                    ))
                                    .into_any_element(),
                                )
                                .child(Label::new(nickname).size(LabelSize::Small).truncate()),
                        ),
                    move |_window, cx| {
                        Tooltip::with_meta(
                            tooltip_title,
                            Some(&OpenRemote {
                                from_existing_connection: false,
                                create_new_window: false,
                            }),
                            meta.clone(),
                            cx,
                        )
                    },
                )
                .anchor(gpui::Anchor::TopLeft)
                .into_any_element(),
        )
    }

    pub fn render_restricted_mode(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has_restricted_worktrees = TrustedWorktrees::try_get_global(cx)
            .map(|trusted_worktrees| {
                trusted_worktrees
                    .read(cx)
                    .has_restricted_worktrees(&self.project.read(cx).worktree_store(), cx)
            })
            .unwrap_or(false);
        if !has_restricted_worktrees {
            return None;
        }

        let button = Button::new("restricted_mode_trigger", t("Restricted Mode"))
            .style(ButtonStyle::Tinted(TintColor::Warning))
            .label_size(LabelSize::Small)
            .color(Color::Warning)
            .start_icon(
                Icon::new(IconName::Warning)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .tooltip(|_, cx| {
                Tooltip::with_meta(
                    t("You're in Restricted Mode"),
                    Some(&ToggleWorktreeSecurity),
                    t("Mark this project as trusted and unlock all features"),
                    cx,
                )
            })
            .on_click({
                cx.listener(move |this, _, window, cx| {
                    this.workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_worktree_trust_security_modal(true, window, cx)
                        })
                        .log_err();
                })
            });

        if cfg!(macos_sdk_26) {
            // Make up for Tahoe's traffic light buttons having less spacing around them
            Some(div().child(button).ml_0p5().into_any_element())
        } else {
            Some(button.into_any_element())
        }
    }

    pub fn render_project_host(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.project.read(cx).is_via_remote_server() {
            return self.render_remote_project_connection(cx);
        }

        if self.project.read(cx).is_disconnected(cx) {
            return Some(
                Button::new("disconnected", t("Disconnected"))
                    .disabled(true)
                    .color(Color::Disabled)
                    .label_size(LabelSize::Small)
                    .into_any_element(),
            );
        }

        let host = self.project.read(cx).host()?;
        let host_user = self.user_store.read(cx).get_cached_user(host.user_id)?;
        let participant_index = self
            .user_store
            .read(cx)
            .participant_indices()
            .get(&host_user.id)?;

        Some(
            Button::new("project_owner_trigger", host_user.github_login.clone())
                .color(Color::Player(participant_index.0))
                .label_size(LabelSize::Small)
                .tooltip(move |_, cx| {
                    let tooltip_title = tr!(
                        "{github_login} is sharing this project. Click to follow.",
                        github_login = host_user.github_login
                    );

                    Tooltip::with_meta(tooltip_title, None, t("Click to Follow"), cx)
                })
                .on_click({
                    let host_peer_id = host.peer_id;
                    cx.listener(move |this, _, window, cx| {
                        this.workspace
                            .update(cx, |workspace, cx| {
                                workspace.follow(host_peer_id, window, cx);
                            })
                            .log_err();
                    })
                })
                .into_any_element(),
        )
    }

    fn render_project_name(
        &self,
        name: Option<SharedString>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let workspace = self.workspace.clone();

        let is_project_selected = name.is_some();

        let display_name = if let Some(ref name) = name {
            util::truncate_and_trailoff(name, MAX_PROJECT_NAME_LENGTH)
        } else {
            t("Open Recent Project").to_string()
        };

        let is_sidebar_open = self
            .multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| mw.read(cx).sidebar_open())
            .unwrap_or(false)
            && PlatformTitleBar::is_multi_workspace_enabled(cx);

        if is_sidebar_open {
            return self
                .render_recent_projects_popover(display_name, is_project_selected, cx)
                .into_any_element();
        }

        let focus_handle = workspace
            .upgrade()
            .map(|w| w.read(cx).focus_handle(cx))
            .unwrap_or_else(|| cx.focus_handle());

        let window_project_groups: Vec<_> = self
            .multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| mw.read(cx).project_group_keys())
            .unwrap_or_default();

        PopoverMenu::new("recent-projects-menu")
            .menu(move |window, cx| {
                Some(recent_projects::RecentProjects::popover(
                    workspace.clone(),
                    window_project_groups.clone(),
                    false,
                    focus_handle.clone(),
                    window,
                    cx,
                ))
            })
            .trigger_with_tooltip(
                Button::new("project_name_trigger", display_name)
                    .label_size(LabelSize::Small)
                    .when(self.worktree_count(cx) > 1, |this| {
                        this.end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .selected_style(ButtonStyle::Selected)
                    .when(!is_project_selected, |s| s.color(Color::Muted)),
                move |_window, cx| {
                    Tooltip::for_action(
                        t("Recent Projects"),
                        &zode_actions::OpenRecent {
                            create_new_window: false,
                        },
                        cx,
                    )
                },
            )
            .anchor(gpui::Anchor::TopLeft)
            .into_any_element()
    }

    fn render_recent_projects_popover(
        &self,
        display_name: String,
        is_project_selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let workspace = self.workspace.clone();

        let focus_handle = workspace
            .upgrade()
            .map(|w| w.read(cx).focus_handle(cx))
            .unwrap_or_else(|| cx.focus_handle());

        let window_project_groups: Vec<_> = self
            .multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| mw.read(cx).project_group_keys())
            .unwrap_or_default();

        PopoverMenu::new("sidebar-title-recent-projects-menu")
            .menu(move |window, cx| {
                Some(recent_projects::RecentProjects::popover(
                    workspace.clone(),
                    window_project_groups.clone(),
                    false,
                    focus_handle.clone(),
                    window,
                    cx,
                ))
            })
            .trigger_with_tooltip(
                Button::new("project_name_trigger", display_name)
                    .label_size(LabelSize::Small)
                    .when(self.worktree_count(cx) > 1, |this| {
                        this.end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .selected_style(ButtonStyle::Selected)
                    .when(!is_project_selected, |s| s.color(Color::Muted)),
                move |_window, cx| {
                    Tooltip::for_action(
                        t("Recent Projects"),
                        &zode_actions::OpenRecent {
                            create_new_window: false,
                        },
                        cx,
                    )
                },
            )
            .anchor(gpui::Anchor::TopLeft)
    }

    fn render_project_branch(
        &self,
        repository: Entity<project::git_store::Repository>,
        linked_worktree_name: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let workspace = self.workspace.upgrade()?;

        let (branch_name, icon_info, is_detached_head) = {
            let repo = repository.read(cx);

            let is_detached_head = repo.branch.is_none();

            let branch_name = repo
                .branch
                .as_ref()
                .map(|branch| branch.name())
                .map(|name| util::truncate_and_trailoff(name, MAX_BRANCH_NAME_LENGTH))
                .or_else(|| {
                    repo.head_commit.as_ref().map(|commit| {
                        commit
                            .sha
                            .chars()
                            .take(MAX_SHORT_SHA_LENGTH)
                            .collect::<String>()
                    })
                });

            let status = repo.status_summary();
            let tracked = status.index + status.worktree;
            let icon_info = if status.conflict > 0 {
                (IconName::Warning, Color::VersionControlConflict)
            } else if tracked.modified > 0 {
                (IconName::SquareDot, Color::VersionControlModified)
            } else if tracked.added > 0 || status.untracked > 0 {
                (IconName::SquarePlus, Color::VersionControlAdded)
            } else if tracked.deleted > 0 {
                (IconName::SquareMinus, Color::VersionControlDeleted)
            } else {
                (IconName::GitBranch, Color::Muted)
            };

            (branch_name, icon_info, is_detached_head)
        };

        let branch_name = branch_name?;
        let settings = TitleBarSettings::get_global(cx);
        let effective_repository = Some(repository);

        let worktree_label: SharedString = linked_worktree_name.unwrap_or_else(|| "main".into());

        let (creation_in_progress, is_switch) = self
            .workspace
            .upgrade()
            .map(|ws| {
                let creation = ws.read(cx).active_worktree_creation();
                (creation.label.clone(), creation.is_switch)
            })
            .unwrap_or((None, false));
        let is_creating = creation_in_progress.is_some();

        let display_label: SharedString = if let Some(ref name) = creation_in_progress {
            if is_switch {
                tr!("Loading {name}…", name).into()
            } else {
                tr!("Creating {name}…", name).into()
            }
        } else {
            worktree_label.clone()
        };

        let worktree_button = {
            let project = self.project.clone();
            let workspace_handle = workspace.downgrade();
            PopoverMenu::new("worktree-picker-menu")
                .menu(move |window, cx| {
                    // When opened from the title bar, focus is on the trigger
                    // button (not a dock), so `focused_dock` is `None`. That's
                    // fine — there's no prior dock focus to restore.
                    Some(cx.new(|cx| {
                        WorktreePicker::new(project.clone(), workspace_handle.clone(), window, cx)
                    }))
                })
                .trigger_with_tooltip(
                    Button::new("worktree_picker_trigger", display_label)
                        .selected_style(ButtonStyle::Selected)
                        .label_size(LabelSize::Small)
                        .color(Color::Muted)
                        .loading(is_creating)
                        .start_icon(
                            Icon::new(IconName::GitWorktree)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        ),
                    move |_window, cx| {
                        Tooltip::with_meta(
                            t("Worktree"),
                            Some(&zode_actions::git::Worktree),
                            tr!("Currently In Use: {worktree_label}", worktree_label),
                            cx,
                        )
                    },
                )
                .anchor(gpui::Anchor::TopLeft)
        };

        let branch_tooltip_label = branch_name.clone();
        let (branch_icon, branch_icon_color) = if settings.show_branch_status_icon {
            icon_info
        } else {
            (IconName::GitBranch, Color::Muted)
        };

        let trigger = if is_detached_head {
            Button::new("project_branch_trigger", t("Create Branch"))
                .selected_style(ButtonStyle::Selected)
                .label_size(LabelSize::Small)
                .start_icon(
                    Icon::new(IconName::GitBranchPlus)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
        } else {
            Button::new("project_branch_trigger", branch_name)
                .selected_style(ButtonStyle::Selected)
                .label_size(LabelSize::Small)
                .color(Color::Muted)
                .start_icon(
                    Icon::new(branch_icon)
                        .size(IconSize::XSmall)
                        .color(branch_icon_color),
                )
        };

        let git_picker_button = PopoverMenu::new("branch-menu")
            .menu(move |window, cx| {
                Some(git_ui::git_picker::popover(
                    workspace.downgrade(),
                    effective_repository.clone(),
                    git_ui::git_picker::GitPickerTab::Branches,
                    gpui::rems(34.),
                    window,
                    cx,
                ))
            })
            .trigger_with_tooltip(trigger, move |_window, cx| {
                let meta = if is_detached_head {
                    tr!(
                        "Detached HEAD: {branch_tooltip_label}",
                        branch_tooltip_label
                    )
                } else {
                    tr!(
                        "Currently Checked Out: {branch_tooltip_label}",
                        branch_tooltip_label
                    )
                };
                Tooltip::with_meta(
                    t("Branch & Stash"),
                    Some(&zode_actions::git::Branch),
                    meta,
                    cx,
                )
            })
            .anchor(gpui::Anchor::TopLeft);

        Some(
            h_flex()
                .gap_px()
                .child(worktree_button)
                .child(
                    Label::new("/")
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .alpha(0.25),
                )
                .child(git_picker_button)
                .into_any_element(),
        )
    }

    fn window_activation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.update_active_view_for_followers(window, cx);
            })
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
    use settings::SettingsStore;
    use std::{cell::Cell, rc::Rc};
    use workspace::{
        AppState,
        dock::{PanelEvent, test::TestPanel},
    };

    /// A workspace with the title bar standing in it the way `init` puts one
    /// there, so a real draw reaches the bar's own render.
    async fn workspace_with_title_bar(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, Entity<TitleBar>, &mut VisualTestContext) {
        let app_state = cx.update(AppState::test);
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let title_bar = workspace.update_in(cx, |workspace, window, cx| {
            let title_bar = cx.new(|cx| TitleBar::new("title-bar", workspace, None, window, cx));
            workspace.set_titlebar_item(title_bar.clone().into(), window, cx);
            title_bar
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        (workspace, title_bar, cx)
    }

    /// The toggles light up from the docks' own state, and `Dock::set_open`
    /// notifies only the dock itself, so the bar has to observe the docks to hear
    /// about one opening by a route other than its own buttons.
    #[gpui::test]
    async fn the_title_bar_redraws_when_any_dock_opens_or_closes(cx: &mut TestAppContext) {
        let (workspace, title_bar, cx) = workspace_with_title_bar(cx).await;

        let redraws = Rc::new(Cell::new(0usize));
        let _subscription = cx.update(|_, cx| {
            cx.observe(&title_bar, {
                let redraws = redraws.clone();
                move |_, _| redraws.set(redraws.get() + 1)
            })
        });

        for position in [
            DockPosition::Left,
            DockPosition::Bottom,
            DockPosition::Right,
        ] {
            let dock = workspace.read_with(cx, |workspace, _| {
                workspace.dock_at_position(position).clone()
            });
            for open in [true, false] {
                let before = redraws.get();
                dock.update_in(cx, |dock, window, cx| dock.set_open(open, window, cx));
                cx.run_until_parked();
                assert!(
                    redraws.get() > before,
                    "the {position:?} dock going to open={open} must redraw the title bar"
                );
            }
        }
    }

    /// A dock a zoomed panel is covering is still open, but its toggle must not
    /// read as showing something: pressing it brings the dock back rather than
    /// hiding it, which is what `toggle_dock` does with the same state.
    #[gpui::test]
    async fn a_dock_behind_a_zoomed_panel_does_not_light_its_toggle(cx: &mut TestAppContext) {
        let (workspace, title_bar, cx) = workspace_with_title_bar(cx).await;

        let left_panel = workspace.update_in(cx, |workspace, window, cx| {
            let left_panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
            workspace.add_panel(left_panel.clone(), window, cx);
            workspace.toggle_dock(DockPosition::Left, window, cx);
            let right_panel = cx.new(|cx| TestPanel::new(DockPosition::Right, 101, cx));
            workspace.add_panel(right_panel, window, cx);
            workspace.toggle_dock(DockPosition::Right, window, cx);
            left_panel
        });
        cx.run_until_parked();
        let lit = |cx: &mut VisualTestContext| {
            title_bar.read_with(cx, |title_bar, cx| title_bar.lit_dock_toggles(cx))
        };
        assert_eq!(lit(cx), [true, false, true]);

        let redraws = Rc::new(Cell::new(0usize));
        let _subscription = cx.update(|_, cx| {
            cx.observe(&title_bar, {
                let redraws = redraws.clone();
                move |_, _| redraws.set(redraws.get() + 1)
            })
        });

        left_panel.update(cx, |_, cx| cx.emit(PanelEvent::ZoomIn));
        cx.run_until_parked();
        assert!(
            workspace.read_with(cx, |workspace, cx| workspace
                .right_dock()
                .read(cx)
                .is_open()),
            "zooming the left panel covers the right dock without closing it"
        );
        assert_eq!(lit(cx), [true, false, false]);
        assert!(
            redraws.get() > 0,
            "the bar must redraw when a zoom changes what is covered"
        );

        left_panel.update(cx, |_, cx| cx.emit(PanelEvent::ZoomOut));
        cx.run_until_parked();
        assert_eq!(lit(cx), [true, false, true]);
    }

    /// The search field is the design's pill: 420 wide, 26 high, and no taller than
    /// the nav buttons beside it.
    #[gpui::test]
    async fn the_search_field_is_the_design_pill(cx: &mut TestAppContext) {
        let (_workspace, _title_bar, cx) = workspace_with_title_bar(cx).await;
        // The design's pixel sizes are written for the app's 16px UI size; the test
        // settings store starts at 14.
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

        let search = cx
            .debug_bounds("title-bar-search")
            .expect("the title bar must draw its search field");
        let go_back = cx
            .debug_bounds("ICON-ArrowLeft")
            .expect("and its back button");
        assert_eq!(search.size.height, px(26.));
        assert_eq!(search.size.width, px(420.));
        assert!(search.size.height <= go_back.size.height);
    }
}
