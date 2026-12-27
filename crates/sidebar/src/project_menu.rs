//! The list of things a project's avatar offers.
//!
//! Split from the item that draws it: the drawing and the offering change for
//! different reasons, and `rail_item.rs` was already carrying two features.

use crate::{project_actions, project_appearance_actions};
use gpui::{App, Entity, SharedString, WeakEntity, Window};
use i18n::t;
use project::ProjectGroupKey;
use ui::design_metrics::overlay;
use ui::{ContextMenu, ContextMenuEntry, prelude::*};
use workspace::MultiWorkspace;

/// The project's own menu.
///
/// Five entries, every one of which does something today. The sixth — the
/// colour — arrives with the picker that makes it work; a disabled entry
/// promising "soon" would be the same dead label this feature keeps refusing.
///
/// `ContextMenu` rather than a view of our own: it brings its own background and
/// its own dismissal on an outside click.
pub(crate) fn build_project_menu(
    multi_workspace: WeakEntity<MultiWorkspace>,
    sidebar: WeakEntity<crate::Sidebar>,
    key: ProjectGroupKey,
    label: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let can_move = multi_workspace
        .read_with(cx, |multi_workspace, _| {
            key.host().is_none() && multi_workspace.project_group_keys().len() >= 2
        })
        .unwrap_or(false);
    let path_exists = project_actions::project_path_exists(&key);
    let has_logo = multi_workspace
        .read_with(cx, |multi_workspace, _| {
            multi_workspace.project_logo(&key).is_some()
        })
        .unwrap_or(false);

    ContextMenu::build(window, cx, move |menu, _window, _cx| {
        fill_project_menu(
            menu,
            &multi_workspace,
            &sidebar,
            &key,
            &label,
            ProjectMenuFacts {
                can_move,
                path_exists,
                has_logo,
            },
        )
    })
}

/// What decides which entries the project menu offers.
#[derive(Clone, Copy)]
struct ProjectMenuFacts {
    can_move: bool,
    path_exists: bool,
    has_logo: bool,
}

/// The entries, in order. Separate from the popover so they can be read back in
/// tests.
fn fill_project_menu(
    menu: ContextMenu,
    multi_workspace: &WeakEntity<MultiWorkspace>,
    sidebar: &WeakEntity<crate::Sidebar>,
    key: &ProjectGroupKey,
    label: &SharedString,
    facts: ProjectMenuFacts,
) -> ContextMenu {
    let ProjectMenuFacts {
        can_move,
        path_exists,
        has_logo,
    } = facts;
    let mut menu = menu
        .row_height(overlay::MENU_ITEM_HEIGHT_PROJECT)
        .min_width(rems_from_px(overlay::PROJECT_MENU_WIDTH).into());
    let entry = |menu: ContextMenu,
                 text: &'static str,
                 icon: IconName,
                 enabled: bool,
                 handler: Box<dyn Fn(&mut Window, &mut App)>| {
        menu.item(
            ContextMenuEntry::new(text)
                .icon(icon)
                .disabled(!enabled)
                .handler(move |window, cx| handler(window, cx)),
        )
    };

    // Left out rather than drawn disabled, and the distinction is real: a
    // disabled entry says "not right now", but with one project open there
    // is no such action at all — the only window it could move to is this
    // one. Entries that exist and merely cannot act yet (`Reveal` on a path
    // that is gone) do get drawn disabled, just below.
    if can_move {
        menu = entry(
            menu,
            t("Open Project in New Window"),
            IconName::Plus,
            true,
            {
                let multi_workspace = multi_workspace.clone();
                let key = key.clone();
                let label = label.clone();
                Box::new(move |window, cx| {
                    project_actions::open_project_in_new_window(
                        &multi_workspace,
                        &key,
                        &label,
                        window,
                        cx,
                    );
                })
            },
        );
        menu = menu.separator();
    }
    menu = entry(
        menu,
        t("Reveal in Finder"),
        IconName::Folder,
        path_exists,
        {
            let key = key.clone();
            Box::new(move |_window, cx| project_actions::reveal_project(&key, cx))
        },
    );
    menu = entry(menu, t("Copy Project Path"), IconName::Copy, true, {
        let key = key.clone();
        Box::new(move |_window, cx| project_actions::copy_project_path(&key, cx))
    });
    menu = menu.separator();
    menu = entry(
        menu,
        t("Change Initials\u{2026}"),
        IconName::Pencil,
        true,
        {
            let multi_workspace = multi_workspace.clone();
            let key = key.clone();
            let label = label.clone();
            Box::new(move |window, cx| {
                project_appearance_actions::prompt_for_initials(
                    &multi_workspace,
                    &key,
                    &label,
                    window,
                    cx,
                );
            })
        },
    );
    menu = entry(menu, t("Change Colour\u{2026}"), IconName::Palette, true, {
        let multi_workspace = multi_workspace.clone();
        let sidebar = sidebar.clone();
        let key = key.clone();
        let label = label.clone();
        Box::new(move |window, cx| {
            project_appearance_actions::prompt_for_colour(
                &multi_workspace,
                &sidebar,
                &key,
                &label,
                window,
                cx,
            );
        })
    });
    menu = entry(menu, t("Change Logo\u{2026}"), IconName::Image, true, {
        let multi_workspace = multi_workspace.clone();
        let key = key.clone();
        Box::new(move |window, cx| {
            project_appearance_actions::prompt_for_logo(&multi_workspace, &key, window, cx);
        })
    });
    // Left out rather than drawn disabled, the same distinction `can_move`
    // draws above: with no logo set there is nothing for this entry to
    // undo, not merely something it cannot do right now.
    if has_logo {
        menu = entry(menu, t("Remove Logo"), IconName::Trash, true, {
            let multi_workspace = multi_workspace.clone();
            let key = key.clone();
            Box::new(move |_window, cx| {
                project_appearance_actions::remove_logo(&multi_workspace, &key, cx);
            })
        });
    }
    menu = menu.separator();
    let menu = entry(menu, t("Remove Project"), IconName::Trash, true, {
        let multi_workspace = multi_workspace.clone();
        let key = key.clone();
        let label = label.clone();
        Box::new(move |window, cx| {
            project_actions::remove_project(&multi_workspace, &key, &label, window, cx);
        })
    });
    menu.destructive_entry()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidebar_tests::init_test;
    use gpui::{AvailableSpace, TestAppContext, point, px, size};
    use project::ProjectGroupKey;
    use util::path_list::PathList;

    fn a_menu(
        facts: ProjectMenuFacts,
        cx: &mut gpui::VisualTestContext,
    ) -> gpui::Entity<ContextMenu> {
        cx.update(|window, cx| {
            ContextMenu::build(window, cx, move |menu, _, _| {
                fill_project_menu(
                    menu,
                    &WeakEntity::new_invalid(),
                    &WeakEntity::new_invalid(),
                    &ProjectGroupKey::new(
                        None,
                        PathList::new(&[std::path::PathBuf::from("/root")]),
                    ),
                    &"root".into(),
                    facts,
                )
            })
        })
    }

    fn all_entries() -> ProjectMenuFacts {
        ProjectMenuFacts {
            can_move: true,
            path_exists: true,
            has_logo: true,
        }
    }

    /// Only the entry that takes the project away is drawn in the error colour,
    /// whatever else the menu offers.
    #[gpui::test]
    async fn only_remove_project_is_destructive(cx: &mut TestAppContext) {
        init_test(cx);
        let cx = cx.add_empty_window();
        let menu = a_menu(all_entries(), cx);
        menu.update_in(cx, |menu, _, _| {
            assert_eq!(menu.entry_destructive("Remove Project"), Some(true));
            for label in [
                "Open Project in New Window",
                "Reveal in Finder",
                "Copy Project Path",
                "Change Initials\u{2026}",
                "Change Colour\u{2026}",
                "Change Logo\u{2026}",
                "Remove Logo",
            ] {
                assert_eq!(menu.entry_destructive(label), Some(false), "{label}");
            }
        });
    }

    /// The design's menu: 240 wide, rows 29 high.
    #[gpui::test]
    async fn the_menu_is_at_least_240_wide_with_29px_rows(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            use gpui::UpdateGlobal as _;
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.ui_font_size = Some(settings::FontSize(16.));
                });
            });
        });
        let cx = cx.add_empty_window();
        let menu = a_menu(all_entries(), cx);
        cx.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(800.)),
                AvailableSpace::Definite(px(800.)),
            ),
            // A flex row, as a popover is: the menu is as wide as its labels and
            // its 240 floor, not as wide as the box it stands in.
            |_, _| div().flex().child(menu),
        );
        let row = cx
            .debug_bounds("MENU_ROW-Copy Project Path")
            .expect("the row is drawn");
        assert_eq!(row.size.height, px(29.));
        // 240 is the floor; the longest label decides past it, so none is cut.
        assert!(row.size.width >= px(240. - 2. * 6.), "{:?}", row.size.width);
        assert!(row.size.width < px(480.), "{:?}", row.size.width);
    }
}
