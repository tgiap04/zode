#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

use agent_toolkit::skills::{
    self, Candidate, Listing, Records, Replacement, SKILL_FOLDERS, Skill, UpdatePlan,
};
use anyhow::{Context as _, Result};
use editor::{Editor, MultiBuffer};
use gpui::{AnyElement, Context, Entity, Global, PromptLevel, Render, SharedString, Window};
use i18n::{mark, t, tr, tr_message};
use ui::{Checkbox, prelude::*};
use ui_input::InputField;
use util::{ResultExt as _, size::format_file_size};
use workspace::Workspace;

use super::parts::{
    Fallible, agent_glyph, card, empty, form, glyph, muted, page, redraw_on_edit, remove_button,
    row, section,
};
use crate::skill_sources::{self, Fetched};

/// Where the page reads and writes.
#[derive(Clone)]
struct Places {
    home: PathBuf,
    records: PathBuf,
    /// What is cloned for a source that is not a folder.
    url_of: Arc<dyn Fn(&str) -> Result<String> + Send + Sync>,
}

/// What was fetched, and what is being looked at or asked about. Kept for the
/// app as well: opening a file closes the window the page is in, and what is
/// installed afterwards has to be the checkout that was read.
#[derive(Clone, Default)]
struct Draft {
    fetched: Option<Arc<Fetched>>,
    /// The files of the candidates that show them, by subpath.
    shown: BTreeMap<String, Arc<Listing>>,
    /// The [`Listing::hash`] of what was last listed of each, by subpath. Kept
    /// when the files are put away: it is still what the user has read.
    seen: BTreeMap<String, String>,
    update: Option<Arc<PendingUpdate>>,
}

impl Global for Draft {}

/// An update that waits for the user's yes.
struct PendingUpdate {
    /// Of the row it was asked for on.
    path: PathBuf,
    title: String,
    fetched: Arc<Fetched>,
    plan: UpdatePlan,
}

pub(super) struct SkillsPage {
    places: Places,
    installed: Vec<Skill>,
    source: Entity<InputField>,
    filter: Entity<InputField>,
    /// The agents a new skill goes to.
    agents: BTreeSet<String>,
    draft: Draft,
    /// What is being fetched, if anything is.
    fetching: Option<SharedString>,
    /// Said under the installed skill at this path.
    notice: Option<(PathBuf, SharedString)>,
    problem: Option<SharedString>,
}

impl Fallible for SkillsPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

fn read(places: &Places) -> Result<Vec<Skill>> {
    let records: Records = agent_toolkit::store::load(&places.records)?;
    Ok(skills::installed(&places.home, &records))
}

fn change(places: &Places, change: impl FnOnce(&mut Records) -> Result<()>) -> Result<Vec<Skill>> {
    let mut changed = Ok(());
    // Locked over the copying too: a record and its files go together.
    let records = agent_toolkit::store::update(&places.records, |records: &mut Records| {
        // Saved also after a failure part of the way: what was installed before
        // it is there, and has to be known to be removable.
        changed = change(records);
        Ok(())
    })?;
    changed?;
    Ok(skills::installed(&places.home, &records))
}

fn show(page: &mut SkillsPage, installed: Vec<Skill>, _: &mut Context<SkillsPage>) {
    page.installed = installed;
}

fn agent_name(id: &str) -> &str {
    SKILL_FOLDERS
        .iter()
        .find(|(known, _, _)| *known == id)
        .map_or(id, |(_, name, _)| name)
}

/// Which version an update goes from and to. A skill installed from a folder,
/// or by an earlier Zode, has no commit to go from.
fn versions(from: Option<&str>, to: Option<&str>) -> String {
    let short = |commit: &str| commit.get(..12).unwrap_or(commit).to_string();
    match (from, to) {
        (Some(from), Some(to)) => tr!(
            "From commit {from} to commit {to}",
            from = short(from),
            to = short(to)
        ),
        (None, Some(to)) => tr!(
            "The installed version is unknown. New commit: {to}",
            to = short(to)
        ),
        (_, None) => t("The installed version is unknown").to_string(),
    }
}

/// The agents whose copies the same is done to, together.
fn alike(copies: &[Replacement]) -> Vec<(Vec<&str>, &Replacement)> {
    let mut groups: Vec<(Vec<&str>, &Replacement)> = Vec::new();
    for copy in copies {
        let agent = agent_name(&copy.agent);
        match groups
            .iter_mut()
            .find(|(_, other)| other.commit == copy.commit && other.changes == copy.changes)
        {
            Some((agents, _)) => agents.push(agent),
            None => groups.push((vec![agent], copy)),
        }
    }
    groups
}

fn as_text(contents: Vec<u8>, path: &str) -> Result<String> {
    String::from_utf8(contents)
        .ok()
        .filter(|text| !text.contains('\0'))
        .with_context(|| tr_message!("{path} is not a text file, so it cannot be shown", path))
}

/// Shows `text` in a tab of the project window, and closes the window over it.
/// The tab holds a copy in memory that belongs to no project and has no path,
/// so no language server or other tool is started for a stranger's file.
fn view_read_only(text: String, title: String, window: &mut Window, cx: &mut App) -> Result<()> {
    let workspace = Workspace::for_window(window, cx)
        .context(mark("There is no project window to show the file in"))?;
    let scratch = cx.new(|cx| Editor::multi_line(window, cx));
    let buffer = scratch
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
        .context(mark("There is no project window to show the file in"))?;
    buffer.update(cx, |buffer, cx| {
        buffer.set_text(text, cx);
        // So that closing the tab does not ask to save a copy that was only read.
        let version = buffer.version();
        buffer.did_save(version, None, cx);
    });
    let editor = cx.new(|cx| {
        let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx).with_title(title));
        let mut editor = Editor::for_multibuffer(buffer, None, window, cx);
        editor.set_read_only(true);
        editor
    });
    workspace.update(cx, |workspace, cx| {
        workspace.hide_modal(window, cx);
        workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
    });
    Ok(())
}

impl SkillsPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let places = Places {
            home: paths::home_dir().clone(),
            records: skills::file(),
            url_of: Arc::new(skills::clone_url),
        };
        Self::over(places, window, cx)
    }

    fn over(places: Places, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let to_read = places.clone();
        Self::work(cx, move || read(&to_read), show);
        let mut page = Self {
            places,
            installed: Vec::new(),
            source: cx.new(|cx| {
                InputField::new(
                    window,
                    cx,
                    t("owner/repository, an address, or a folder on this machine"),
                )
            }),
            filter: cx.new(|cx| {
                InputField::new(window, cx, t("Filter")).start_icon(IconName::MagnifyingGlass)
            }),
            agents: SKILL_FOLDERS
                .iter()
                .take(1)
                .map(|(id, _, _)| id.to_string())
                .collect(),
            draft: cx.try_global::<Draft>().cloned().unwrap_or_default(),
            fetching: None,
            notice: None,
            problem: None,
        };
        page.redraw_as_filtered(window, cx);
        page
    }

    fn redraw_as_filtered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        redraw_on_edit(&self.filter, window, cx);
    }

    /// To be called after every change to the draft.
    fn keep(&self, cx: &mut App) {
        if !cx.has_global::<Draft>() {
            // So that a checkout does not outlive the app in the temporary folder.
            cx.on_app_quit(|cx| {
                if cx.has_global::<Draft>() {
                    cx.remove_global::<Draft>();
                }
                async {}
            })
            .detach();
        }
        cx.set_global(self.draft.clone());
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        // The button is off then, and Enter is not.
        if self.fetching.is_some() {
            return;
        }
        let source = self.source.read(cx).text(cx);
        self.problem = None;
        self.draft.fetched = None;
        self.draft.shown.clear();
        self.draft.seen.clear();
        self.keep(cx);
        self.fetching = Some(source.trim().to_string().into());
        cx.notify();
        let executor = cx.background_executor().clone();
        let url_of = self.places.url_of.clone();
        Self::work_async(
            cx,
            skill_sources::fetch(source, move |source| url_of(source), executor),
            |this, fetched, cx| {
                this.fetching = None;
                this.draft.fetched = Some(Arc::new(fetched));
                this.keep(cx);
            },
        );
    }

    /// Lists the files installing `subpath` would write, or puts the list away.
    fn toggle_files(&mut self, subpath: String, cx: &mut Context<Self>) {
        if self.draft.shown.remove(&subpath).is_some() {
            self.keep(cx);
            cx.notify();
            return;
        }
        let Some(fetched) = self.draft.fetched.clone() else {
            return;
        };
        let listed = fetched.clone();
        let of = subpath.clone();
        Self::work(
            cx,
            move || skills::list(listed.root(), &of),
            move |this, listing, cx| {
                // Something else may have been fetched meanwhile.
                if this
                    .draft
                    .fetched
                    .as_ref()
                    .is_some_and(|now| Arc::ptr_eq(now, &fetched))
                {
                    this.draft
                        .seen
                        .insert(subpath.clone(), listing.hash.clone());
                    this.draft.shown.insert(subpath, Arc::new(listing));
                    this.keep(cx);
                }
            },
        );
    }

    fn open_file(
        &mut self,
        fetched: Arc<Fetched>,
        subpath: String,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.problem = None;
        let folder = match subpath.rsplit('/').next() {
            Some(folder) if !folder.is_empty() => folder,
            _ => fetched.source.as_str(),
        };
        let title = format!("{path} · {folder}");
        let text = cx.background_spawn(async move {
            as_text(skills::read_file(fetched.root(), &subpath, &path)?, &path)
        });
        cx.spawn_in(window, async move |this, cx| {
            let text = text.await;
            this.update_in(cx, |this, window, cx| {
                if let Err(error) = text.and_then(|text| view_read_only(text, title, window, cx)) {
                    this.fail(error, cx);
                }
            })
            .log_err();
        })
        .detach();
    }

    fn install(&mut self, candidate: Candidate, cx: &mut Context<Self>) {
        let Some(fetched) = self.draft.fetched.clone() else {
            return;
        };
        let shown = self.draft.seen.get(&candidate.subpath).cloned();
        let agents = self.agents.clone();
        let places = self.places.clone();
        Self::work(
            cx,
            move || {
                change(&places, |records| {
                    skills::install(
                        &places.home,
                        fetched.origin(),
                        &candidate,
                        shown.as_deref(),
                        &agents,
                        records,
                    )
                })
            },
            show,
        );
    }

    /// Fetches where a skill came from again and works out what would change.
    /// Nothing is replaced before [`Self::confirm_update`].
    fn update_skill(&mut self, skill: Skill, cx: &mut Context<Self>) {
        let Some(source) = skill.source.clone() else {
            return;
        };
        if self.fetching.is_some() {
            return;
        }
        self.problem = None;
        self.notice = None;
        self.draft.update = None;
        self.keep(cx);
        self.fetching = Some(source.clone().into());
        cx.notify();
        let executor = cx.background_executor().clone();
        let places = self.places.clone();
        Self::work_async(
            cx,
            async move {
                let url_of = places.url_of.clone();
                let fetched =
                    skill_sources::fetch(source, move |source| url_of(source), executor).await?;
                let records: Records = agent_toolkit::store::load(&places.records)?;
                let plan = skills::plan_update(
                    &places.home,
                    fetched.origin(),
                    skill.agent,
                    &folder_of(&skill)?,
                    &records,
                )?;
                Ok(PendingUpdate {
                    path: skill.path,
                    title: skill.name,
                    fetched: Arc::new(fetched),
                    plan,
                })
            },
            |this, pending, cx| {
                this.fetching = None;
                if pending.plan.is_up_to_date() {
                    let said = tr!("{name} is up to date.", name = pending.title);
                    this.notice = Some((pending.path, said.into()));
                } else {
                    this.draft.update = Some(Arc::new(pending));
                    this.keep(cx);
                }
            },
        );
    }

    fn confirm_update(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.draft.update.take() else {
            return;
        };
        self.keep(cx);
        self.notice = None;
        cx.notify();
        let places = self.places.clone();
        let (path, name) = (pending.path.clone(), pending.title.clone());
        Self::work(
            cx,
            move || {
                let mut removed = Vec::new();
                let installed = change(&places, |records| {
                    removed = skills::update(
                        &places.home,
                        pending.fetched.root(),
                        &pending.plan,
                        records,
                    )?;
                    Ok(())
                })?;
                Ok((installed, removed))
            },
            move |this, (installed, removed), _| {
                this.installed = installed;
                if !removed.is_empty() {
                    let agents = removed
                        .iter()
                        .map(|agent| agent_name(agent))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let said = tr!(
                        "{name} was removed from {agents} after the question, so it was not put \
                         back there.",
                        name,
                        agents
                    );
                    this.notice = Some((path, said.into()));
                }
            },
        );
    }

    fn cancel_update(&mut self, cx: &mut Context<Self>) {
        self.draft.update = None;
        self.keep(cx);
        cx.notify();
    }

    fn remove(&mut self, skill: Skill, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr!(
                "Remove {name} from {agent}?",
                name = skill.name,
                agent = agent_name(skill.agent)
            ),
            Some(&tr!("{path} is deleted.", path = skill.path.display())),
            &[
                gpui::PromptButton::new(t("Remove")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        let places = self.places.clone();
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |page, cx| {
                page.notice = None;
                Self::work(
                    cx,
                    move || {
                        let folder = folder_of(&skill)?;
                        change(&places, |records| {
                            skills::remove(&places.home, skill.agent, &folder, records)
                        })
                    },
                    show,
                );
            })
            .ok();
        })
        .detach();
    }

    /// A file of what was fetched, to be opened and read.
    fn file_button(
        &self,
        id: String,
        fetched: &Arc<Fetched>,
        subpath: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Button {
        let (fetched, subpath, path) = (fetched.clone(), subpath.to_string(), path.to_string());
        Button::new(SharedString::from(id), path.clone())
            .label_size(LabelSize::Small)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_file(fetched.clone(), subpath.clone(), path.clone(), window, cx)
            }))
    }

    fn render_candidate(&self, candidate: Candidate, cx: &mut Context<Self>) -> AnyElement {
        let subpath = candidate.subpath.clone();
        let listing = self.draft.shown.get(&subpath).cloned();
        let files = listing
            .zip(self.draft.fetched.clone())
            .map(|(listing, fetched)| {
                v_flex()
                    .pl_11()
                    .pr_4()
                    .pb_3()
                    .children(listing.files.iter().map(|file| {
                        let id = format!("file-{}/{}", candidate.subpath, file.path);
                        h_flex()
                            .justify_between()
                            .gap_2()
                            .child(self.file_button(
                                id,
                                &fetched,
                                &candidate.subpath,
                                &file.path,
                                cx,
                            ))
                            .child(muted(format_file_size(file.bytes, true)))
                    }))
            });
        let description = candidate.description.clone();
        let actions = h_flex()
            .gap_1()
            .child(
                Button::new(
                    SharedString::from(format!("files-{subpath}")),
                    if files.is_some() {
                        t("Hide Files")
                    } else {
                        t("Show Files")
                    },
                )
                .on_click(
                    cx.listener(move |this, _, _, cx| this.toggle_files(subpath.clone(), cx)),
                ),
            )
            .child(
                Button::new(
                    SharedString::from(format!("install-{}", candidate.subpath)),
                    t("Install"),
                )
                .style(ButtonStyle::Filled)
                .disabled(self.agents.is_empty())
                .on_click({
                    let candidate = candidate.clone();
                    cx.listener(move |this, _, _, cx| this.install(candidate.clone(), cx))
                }),
            );
        v_flex()
            .w_full()
            .child(row(
                glyph(IconName::Book),
                Label::new(candidate.name),
                Some(description.into()),
                actions,
            ))
            .children(files)
            .into_any_element()
    }

    /// What an update would change, and the question whether to.
    fn render_update(&self, pending: &PendingUpdate, cx: &mut Context<Self>) -> AnyElement {
        let PendingUpdate { fetched, plan, .. } = pending;
        let mut shown = v_flex()
            .pl_11()
            .pr_4()
            .pb_3()
            .gap_1()
            .child(Label::new(tr!("Update {name}?", name = pending.title)));
        for (group, (agents, copy)) in alike(&plan.copies).into_iter().enumerate() {
            shown = shown.child(muted(format!(
                "{} · {}",
                agents.join(", "),
                versions(copy.commit.as_deref(), plan.commit.as_deref())
            )));
            // With no commit to compare with, all that would be there is listed.
            let lists = match copy.commit {
                Some(_) => vec![
                    (t("Added"), &copy.changes.added, true),
                    (t("Changed"), &copy.changes.changed, true),
                    (t("Removed"), &copy.changes.removed, false),
                ],
                None => vec![
                    (t("Files that would be installed"), &plan.files, true),
                    (t("Removed"), &copy.changes.removed, false),
                ],
            };
            for (list, (heading, files, can_be_read)) in lists.into_iter().enumerate() {
                if files.is_empty() {
                    continue;
                }
                shown = shown
                    .child(Label::new(heading).size(LabelSize::Small))
                    .child(v_flex().items_start().children(files.iter().map(|path| {
                        if can_be_read {
                            let id = format!("new-{group}-{list}-{path}");
                            self.file_button(id, fetched, &plan.subpath, path, cx)
                                .into_any_element()
                        } else {
                            muted(path.clone()).into_any_element()
                        }
                    })));
            }
        }
        shown
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("confirm-update", t("Replace"))
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_update(cx))),
                    )
                    .child(
                        Button::new("cancel-update", t("Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_update(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_installed(&self, skill: &Skill, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let key = format!("{}-{}", skill.agent, skill.path.display());
        let detail = match &skill.source {
            Some(source) => format!("{} · {source}", agent_name(skill.agent)),
            None => tr!(
                "{agent} · not installed by Zode",
                agent = agent_name(skill.agent)
            ),
        };
        let (to_update, to_remove) = (skill.clone(), skill.clone());
        let row =
            row(
                agent_glyph(skill.agent),
                Label::new(skill.name.clone()),
                Some(detail.into()),
                h_flex().gap_1().when(skill.source.is_some(), |actions| {
                    actions
                        .child(
                            Button::new(SharedString::from(format!("update-{key}")), t("Update"))
                                .disabled(self.fetching.is_some())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_skill(to_update.clone(), cx)
                                })),
                        )
                        .child(remove_button(&key).on_click(cx.listener(
                            move |this, _, window, cx| this.remove(to_remove.clone(), window, cx),
                        )))
                }),
            );
        let notice = self
            .notice
            .as_ref()
            .filter(|(path, _)| *path == skill.path)
            .map(|(_, said)| div().pl_11().pr_4().pb_2().child(muted(said.clone())));
        let update = self
            .draft
            .update
            .as_ref()
            .filter(|pending| pending.path == skill.path)
            .map(|pending| self.render_update(pending, cx));
        v_flex()
            .w_full()
            .child(row)
            .children(notice)
            .children(update)
    }
}

fn folder_of(skill: &Skill) -> Result<String> {
    Ok(skill
        .path
        .file_name()
        .context(mark("the skill has no folder"))?
        .to_string_lossy()
        .into_owned())
}

impl Render for SkillsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A failure ends a fetch without coming back here to say so.
        if self.problem.is_some() {
            self.fetching = None;
        }
        let installed = self.installed.clone();
        // What was said of a row that has since gone stands above the list.
        let unplaced = self
            .notice
            .as_ref()
            .filter(|(path, _)| !installed.iter().any(|skill| skill.path == *path))
            .map(|(_, said)| muted(said.clone()));
        let candidates = self
            .draft
            .fetched
            .as_ref()
            .map(|fetched| fetched.candidates.clone())
            .unwrap_or_default();
        let wanted = self.filter.read(cx).text(cx).trim().to_lowercase();
        let shown: Vec<Skill> = installed
            .iter()
            .filter(|skill| skill.name.to_lowercase().contains(&wanted))
            .cloned()
            .collect();
        let add = form()
            .child(
                h_flex()
                    .gap_2()
                    .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.fetch(cx)))
                    .child(div().flex_1().min_w_0().child(self.source.clone()))
                    .child(
                        Button::new("fetch", t("Find Skills"))
                            .style(ButtonStyle::Filled)
                            .disabled(self.fetching.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.fetch(cx))),
                    ),
            )
            .when_some(self.fetching.clone(), |form, source| {
                form.child(muted(tr!("Fetching {source}…", source)))
            })
            .when(!candidates.is_empty(), |form| {
                form.child(
                    h_flex()
                        .gap_x_4()
                        .gap_y_1()
                        .flex_wrap()
                        .child(muted(t("Install for")))
                        .children(SKILL_FOLDERS.iter().map(|(id, name, _)| {
                            Checkbox::new(
                                SharedString::from(format!("for-{id}")),
                                self.agents.contains(*id).into(),
                            )
                            .label(*name)
                            .on_click(cx.listener(
                                |this, state: &ToggleState, _, cx| {
                                    if state.selected() {
                                        this.agents.insert(id.to_string());
                                    } else {
                                        this.agents.remove(*id);
                                    }
                                    cx.notify();
                                },
                            ))
                        })),
                )
                .child(muted(t(
                    "A skill tells an agent what to do and can carry scripts it will run. Read \
                     one before you install it.",
                )))
            });
        page(
            t("Skills"),
            t(
                "Instructions agents read when a task calls for them, kept in each agent's own \
             skills folder.",
            ),
            self.problem.as_ref(),
        )
        .child(section(t("Add from a repository or a folder")).child(card([add], cx)))
        .when(!candidates.is_empty(), |page| {
            let rows: Vec<_> = candidates
                .into_iter()
                .map(|candidate| self.render_candidate(candidate, cx))
                .collect();
            page.child(section(tr!("Found ({count})", count = rows.len())).child(card(rows, cx)))
        })
        .child(
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            section(tr!("Installed ({count})", count = installed.len())).flex_1(),
                        )
                        .child(div().w(rems(14.)).child(self.filter.clone())),
                )
                .children(unplaced)
                .child(if shown.is_empty() {
                    let (title, hint) = if installed.is_empty() {
                        (
                            t("No skills yet"),
                            t("Find some above, for example in anthropics/skills"),
                        )
                    } else {
                        (
                            t("Nothing by that name"),
                            t("Change the filter to see the others"),
                        )
                    };
                    empty(IconName::Book, title, hint, cx)
                } else {
                    let rows: Vec<_> = shown
                        .iter()
                        .map(|skill| self.render_installed(skill, cx))
                        .collect();
                    card(rows, cx)
                }),
        )
    }
}
