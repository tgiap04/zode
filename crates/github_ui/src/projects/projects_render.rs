use gpui::{Context, IntoElement, Render, Window};
use i18n::{mark, t, tr, translate};
use ui::{Callout, ContextMenu, DropdownMenu, IconPosition, prelude::*};
use workspace::notifications::DetachAndPromptErr as _;

use crate::projects::move_item::WRITE_SCOPE_GUIDANCE;
use crate::projects::project_layout::shows_board;
use crate::projects::projects_section::{
    PROJECT_ITEM_CAP, ProjectsLoad, ProjectsSection, ProjectsSectionEvent,
};
use crate::untrusted_text::reveal_hidden_characters;

pub const MISSING_SCOPE_GUIDANCE: &str = mark(
    "Projects need the `read:project` scope, which this token lacks. With the GitHub CLI, run `gh auth refresh -s project`, then check again; or sign in with GitHub, which asks for it.",
);

/// Said instead when the token is the GitHub CLI's: the account is signed in,
/// it only lacks a permission, and the CLI is where that is granted.
pub const CLI_SCOPE_GUIDANCE: &str = mark(
    "You are signed in through the GitHub CLI, but its token lacks the `read:project` permission Projects need. Grant it with the GitHub CLI, finish in the browser, then check again.",
);

/// What "Grant with GitHub CLI" runs. `project` covers reading and changing
/// projects, so changing one later asks for nothing more.
const GH_GRANT_PROJECT_COMMAND: &str = "gh auth refresh -h github.com -s project\n";

impl Render for ProjectsSection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.missing_scope() {
            return self.render_scope_guidance(
                "github-projects-guidance",
                t("Projects need another permission"),
                if self.grant_with_cli {
                    translate(CLI_SCOPE_GUIDANCE)
                } else {
                    translate(MISSING_SCOPE_GUIDANCE)
                },
                cx,
            );
        }
        let failed = match self.load_state() {
            ProjectsLoad::Failed(error) => Some(format!("{error:#}")),
            _ => None,
        };
        let filter = self.render_filter_note();
        let capped = self.has_more_items() && *self.load_state() == ProjectsLoad::Idle;
        let board = shows_board(self.view());
        let body = if self.details().is_none() {
            self.render_placeholder(cx)
        } else if board {
            self.render_board(cx)
        } else {
            self.render_table(window, cx)
        };
        let panel = board.then(|| self.render_item_panel(window, cx)).flatten();
        let stacked = self.card_panel_stacked();
        // A board draws a card's menu by the card; a table has no card.
        let row_menu = (!board)
            .then(|| {
                let item_id = self.card_menu_item()?.to_string();
                self.render_card_menu(&item_id)
            })
            .flatten();
        let add_item = self.render_add_item(window, cx);
        let removal = self.render_removal_confirmation(cx);
        v_flex()
            .size_full()
            .gap_2()
            .child(self.render_toolbar(window, cx))
            .children(filter)
            .when(self.write_scope_missing(), |column| {
                column.child(self.render_scope_guidance(
                    "github-projects-write-guidance",
                    t("Changing this project needs another permission"),
                    translate(WRITE_SCOPE_GUIDANCE),
                    cx,
                ))
            })
            .when_some(
                self.move_message().map(str::to_string),
                |column, message| {
                    column.child(
                        div()
                            .debug_selector(|| "github-project-move-message".to_string())
                            .child(
                                Callout::new()
                                    .severity(Severity::Warning)
                                    .description(reveal_hidden_characters(&message).into_owned()),
                            ),
                    )
                },
            )
            .when_some(
                self.field_message().map(str::to_string),
                |column, message| {
                    column.child(
                        div()
                            .debug_selector(|| "github-project-field-message".to_string())
                            .child(
                                Callout::new()
                                    .severity(Severity::Info)
                                    .description(reveal_hidden_characters(&message).into_owned()),
                            ),
                    )
                },
            )
            .children(add_item)
            .children(removal)
            .when_some(failed, |column, error| {
                column.child(
                    Callout::new()
                        .severity(Severity::Warning)
                        .description(error),
                )
            })
            .when(capped, |column| {
                column.child(
                    h_flex()
                        .debug_selector(|| "github-project-cap-notice".to_string())
                        .gap_2()
                        .child(
                            Label::new(tr!(
                                "Showing the first {count} items; the project has more.",
                                count = self.items().len()
                            ))
                            .size(LabelSize::Small)
                            .color(Color::Warning),
                        )
                        .child(
                            Button::new(
                                "github-project-load-more",
                                tr!("Load {count} more", count = PROJECT_ITEM_CAP),
                            )
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _, _window, cx| this.load_more(cx))),
                        ),
                )
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .map(|row| {
                        if stacked {
                            row.flex_col()
                        } else {
                            row.flex_row()
                        }
                    })
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .gap_2()
                    .child(self.body_width.probe())
                    .child(
                        div()
                            .debug_selector(|| "github-project-body".to_string())
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .map(|body| {
                                if stacked {
                                    body.w_full()
                                } else {
                                    body.h_full()
                                }
                            })
                            .child(body),
                    )
                    .children(panel),
            )
            .children(row_menu)
            .children(self.render_field_menu())
            .into_any_element()
    }
}

impl ProjectsSection {
    /// The view's filter, how many items it lets by, and any part of it
    /// this app cannot apply.
    fn render_filter_note(&self) -> Option<AnyElement> {
        let filter = self.view()?.filter.clone()?;
        let shown = self.sorted_order().map_or(0, |order| order.len());
        let ignored = self.ignored_filter_terms();
        Some(
            v_flex()
                .debug_selector(|| "github-project-filter".to_string())
                .child(
                    Label::new({
                        let filter = reveal_hidden_characters(&filter);
                        let count = self.items().len();
                        if self.has_more_items() {
                            tr!(
                                "Filtered by {filter} · {shown} of {count} loaded items",
                                filter,
                                shown,
                                count
                            )
                        } else {
                            tr!(
                                "Filtered by {filter} · {shown} of {count} items",
                                filter,
                                shown,
                                count
                            )
                        }
                    })
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .when(!ignored.is_empty(), |note| {
                    note.child(
                        Label::new(tr!(
                            "Not applied here: {terms}",
                            terms = reveal_hidden_characters(&ignored.join(" "))
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Warning),
                    )
                })
                .into_any_element(),
        )
    }

    /// Which account the token is for and what it may do, and, after "Check
    /// again", that it still may not: without it a check that changed
    /// nothing looks like one that never ran.
    fn render_token_scopes(&self) -> Option<AnyElement> {
        let github::OAuthScopes::Granted(granted) = &self.scopes else {
            return None;
        };
        let mut granted = granted.clone();
        granted.sort();
        let listed = if granted.is_empty() {
            t("no scopes").to_string()
        } else {
            granted.join(", ")
        };
        let mut text = tr!(
            "@{login}'s token has: {listed}.",
            login = self.context.login,
            listed
        );
        if self.rechecked {
            text.insert(0, ' ');
            text.insert_str(0, t("Checked again — still no `read:project`."));
        }
        Some(
            div()
                .debug_selector(|| "github-projects-token-scopes".into())
                .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
                .into_any_element(),
        )
    }

    fn render_scope_guidance(
        &self,
        selector: &'static str,
        title: &'static str,
        guidance: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let can_sign_in = github::sign_in_with_github_available(cx);
        let grant_with_cli = self.grant_with_cli;
        v_flex()
            .debug_selector(move || selector.to_string())
            .gap_2()
            .child(
                Callout::new()
                    .severity(if self.rechecked {
                        Severity::Warning
                    } else {
                        Severity::Info
                    })
                    .title(title)
                    .description(guidance),
            )
            .children(self.render_token_scopes())
            .child(
                h_flex()
                    .gap_2()
                    .when(grant_with_cli, |row| {
                        row.child(
                            div()
                                .debug_selector(|| "github-projects-grant-cli".into())
                                .child(
                                    Button::new(
                                        "github-projects-grant-cli",
                                        t("Grant with GitHub CLI"),
                                    )
                                    .style(ButtonStyle::Filled)
                                    .start_icon(Icon::new(IconName::Terminal).size(IconSize::Small))
                                    .on_click(|_, window, cx| open_grant_terminal(window, cx)),
                                ),
                        )
                    })
                    .when(can_sign_in, |row| {
                        row.child(
                            Button::new("github-projects-sign-in", t("Sign in with GitHub"))
                                // Second to the CLI grant when the token is
                                // the CLI's: signing in again is the longer
                                // way to the same permission.
                                .when(!grant_with_cli, |button| button.style(ButtonStyle::Filled))
                                .on_click(cx.listener(|_, _, _window, cx| {
                                    cx.emit(ProjectsSectionEvent::SignInWithGithub)
                                })),
                        )
                    })
                    .child(
                        Button::new("github-projects-check-again", t("Check again")).on_click(
                            cx.listener(|_, _, _window, cx| {
                                cx.emit(ProjectsSectionEvent::CheckAgain)
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let selected = self.selected_project().map(|project| project.id.clone());
        let projects = self.projects().to_vec();
        let linked = self.linked_project_count();
        let shared_note = self.shared_note();
        let menu_is_empty = projects.is_empty();
        let project_label = self
            .selected_project()
            .map(|project| shortened(&reveal_hidden_characters(&project.title)))
            .unwrap_or_else(|| t("No project").to_string());
        let project_menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (position, project) in projects.into_iter().enumerate() {
                if position == linked {
                    if position > 0 {
                        menu = menu.separator();
                    }
                    menu = menu.header(t("Other projects you can edit"));
                }
                let this = this.clone();
                let mut shown = reveal_hidden_characters(&project.title).into_owned();
                if project.closed {
                    shown = tr!("{title} (closed)", title = shown);
                }
                let toggled = selected.as_deref() == Some(project.id.as_str());
                menu = menu.toggleable_entry(
                    shown,
                    toggled,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        let id = project.id.clone();
                        this.update(cx, |this, cx| this.select_project(id, cx)).ok();
                    },
                );
            }
            if let Some(note) = shared_note {
                if !menu_is_empty {
                    menu = menu.separator();
                }
                menu = menu.header(note.text());
            }
            menu
        });
        let current_view = self.view().map(|view| view.number);
        let views = self
            .details()
            .map(|details| details.views.clone())
            .unwrap_or_default();
        h_flex()
            .gap_2()
            .flex_wrap()
            .child(DropdownMenu::new(
                "github-project-picker",
                project_label,
                project_menu,
            ))
            .child(
                div()
                    .debug_selector(|| "github-project-new".to_string())
                    .child(
                        Button::new("github-project-new", t("New project"))
                            .label_size(LabelSize::Small)
                            .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_create_project(window, cx)
                            })),
                    ),
            )
            .children(views.into_iter().map(|view| {
                let number = view.number;
                Button::new(
                    ("github-project-view", number),
                    reveal_hidden_characters(&view.name).into_owned(),
                )
                .label_size(LabelSize::Small)
                .toggle_state(current_view == Some(number))
                .on_click(cx.listener(move |this, _, _window, cx| this.select_view(number, cx)))
            }))
            .child(div().flex_1())
            .when(self.selected_project().is_some(), |row| {
                row.child(
                    Button::new("github-project-add-item-open", t("Add item"))
                        .label_size(LabelSize::Small)
                        .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                        .on_click(cx.listener(|this, _, _window, cx| this.open_add_item(cx))),
                )
            })
            .when(*self.load_state() == ProjectsLoad::Loading, |row| {
                row.child(
                    Label::new(tr!("Loading… {count} items", count = self.items().len()))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .child(
                IconButton::new("github-projects-reload", IconName::RotateCw)
                    .loading(matches!(self.load_state(), ProjectsLoad::Loading))
                    .tooltip(ui::Tooltip::text(t("Reload projects")))
                    .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
            )
    }

    fn render_placeholder(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.load_state() {
            ProjectsLoad::Loading => Label::new(t("Reading projects…"))
                .color(Color::Muted)
                .into_any_element(),
            _ if self.projects().is_empty() => v_flex()
                .debug_selector(|| "github-projects-empty".to_string())
                .items_start()
                .gap_2()
                .child(Label::new(t("This repository has no projects yet.")).color(Color::Muted))
                .child(
                    Button::new("github-projects-create-first", t("Create project"))
                        .style(ButtonStyle::Filled)
                        .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_create_project(window, cx)),
                        ),
                )
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }
}

/// Opens a terminal in the editor and runs the CLI's permission grant in it.
///
/// The workspace is found from the window, since this section holds none of
/// its own; the click runs outside any workspace update, so updating it here
/// does not lease it twice.
fn open_grant_terminal(window: &mut Window, cx: &mut App) {
    let Some(workspace) = window
        .root::<workspace::MultiWorkspace>()
        .flatten()
        .map(|multi_workspace| multi_workspace.read(cx).workspace().clone())
    else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        let cwd = workspace
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
        let terminal = terminal_view::terminal_panel::TerminalPanel::add_center_terminal(
            workspace,
            window,
            cx,
            move |project, cx| project.create_terminal_shell(cwd, cx),
        );
        cx.spawn_in(window, async move |_, cx| {
            let terminal = terminal.await?;
            terminal.update(cx, |terminal, _| {
                terminal.input(GH_GRANT_PROJECT_COMMAND.as_bytes().to_vec());
            })?;
            anyhow::Ok(())
        })
        .detach_and_prompt_err(t("Failed to open a terminal"), window, cx, |_, _, _| None);
    });
}

/// The picker's trigger cannot cut its text short, so a long project title
/// is cut here; the menu still shows it whole.
fn shortened(title: &str) -> String {
    const LIMIT: usize = 40;
    if title.chars().count() <= LIMIT {
        return title.to_string();
    }
    let mut cut: String = title.chars().take(LIMIT - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::shortened;

    #[test]
    fn a_long_project_title_is_cut_at_forty_characters() {
        assert_eq!(shortened(""), "");
        let forty = "a".repeat(40);
        assert_eq!(shortened(&forty), forty, "forty fit");
        let cut = shortened(&"a".repeat(41));
        assert_eq!(cut.chars().count(), 40);
        assert!(cut.ends_with('…'));
        let wide = shortened(&"dự án ".repeat(10));
        assert_eq!(wide.chars().count(), 40, "counted in characters, not bytes");
    }
}
