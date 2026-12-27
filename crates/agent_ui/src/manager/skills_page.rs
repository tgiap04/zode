use std::{collections::BTreeSet, path::PathBuf};

use agent_toolkit::skills::{self, Candidate, Records, SKILL_FOLDERS, Skill};
use anyhow::{Context as _, Result};
use gpui::{Context, Entity, PromptLevel, Render, SharedString, Window};
use i18n::{mark, t, tr};
use ui::{Checkbox, prelude::*};
use ui_input::InputField;

use super::parts::{
    Fallible, agent_glyph, card, empty, form, glyph, muted, page, redraw_on_edit, remove_button,
    row, section,
};
use crate::skill_sources::{self, Fetched};

pub(super) struct SkillsPage {
    installed: Vec<Skill>,
    source: Entity<InputField>,
    filter: Entity<InputField>,
    /// The agents a new skill goes to.
    agents: BTreeSet<String>,
    fetched: Option<Fetched>,
    /// What is being fetched, if anything is.
    fetching: Option<SharedString>,
    problem: Option<SharedString>,
}

impl Fallible for SkillsPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

fn home() -> PathBuf {
    paths::home_dir().clone()
}

fn read() -> Result<Vec<Skill>> {
    let records: Records = agent_toolkit::store::load(&skills::file())?;
    Ok(skills::installed(&home(), &records))
}

fn change(change: impl FnOnce(&mut Records) -> Result<()>) -> Result<Vec<Skill>> {
    // Over the copying too: a record and its files go together.
    let _exclusive = agent_toolkit::store::exclusive();
    let mut records: Records = agent_toolkit::store::load(&skills::file())?;
    let changed = change(&mut records);
    // Also after a failure part of the way: what was installed before it is
    // there, and has to be known to be removable.
    agent_toolkit::store::save(&skills::file(), &records)?;
    changed?;
    Ok(skills::installed(&home(), &records))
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

impl SkillsPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::work(cx, read, show);
        let mut page = Self {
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
            fetched: None,
            fetching: None,
            problem: None,
        };
        page.redraw_as_filtered(window, cx);
        page
    }

    fn redraw_as_filtered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        redraw_on_edit(&self.filter, window, cx);
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        // The button is off then, and Enter is not.
        if self.fetching.is_some() {
            return;
        }
        let source = self.source.read(cx).text(cx);
        self.problem = None;
        self.fetched = None;
        self.fetching = Some(source.trim().to_string().into());
        cx.notify();
        let executor = cx.background_executor().clone();
        Self::work_async(
            cx,
            skill_sources::fetch(source, executor),
            |this, fetched, _| {
                this.fetching = None;
                this.fetched = Some(fetched);
            },
        );
    }

    fn install(&mut self, candidate: Candidate, cx: &mut Context<Self>) {
        let Some(fetched) = &self.fetched else {
            return;
        };
        let root = fetched.root().to_path_buf();
        let source = fetched.source.clone();
        let agents = self.agents.clone();
        Self::work(
            cx,
            move || {
                change(|records| {
                    skills::install(&home(), &root, &source, &candidate, &agents, records)
                })
            },
            show,
        );
    }

    /// Fetches where a skill came from again and puts it in place anew.
    fn update_skill(&mut self, skill: Skill, cx: &mut Context<Self>) {
        let Some(source) = skill.source.clone() else {
            return;
        };
        self.problem = None;
        self.fetching = Some(source.clone().into());
        cx.notify();
        let executor = cx.background_executor().clone();
        Self::work_async(
            cx,
            async move {
                let fetched = skill_sources::fetch(source, executor).await?;
                let folder = folder_of(&skill)?;
                change(|records| {
                    skills::update(&home(), fetched.root(), skill.agent, &folder, records)
                })
            },
            |this, installed, _| {
                this.fetching = None;
                this.installed = installed;
            },
        );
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
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |_, cx| {
                Self::work(
                    cx,
                    move || {
                        let folder = folder_of(&skill)?;
                        change(|records| skills::remove(&home(), skill.agent, &folder, records))
                    },
                    show,
                );
            })
            .ok();
        })
        .detach();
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
                    .child(
                        remove_button(&key).on_click(cx.listener(move |this, _, window, cx| {
                            this.remove(to_remove.clone(), window, cx)
                        })),
                    )
            }),
        )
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
        let candidates = self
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
                .map(|candidate| {
                    let description = candidate.description.clone();
                    row(
                        glyph(IconName::Book),
                        Label::new(candidate.name.clone()),
                        Some(description.into()),
                        Button::new(
                            SharedString::from(format!("install-{}", candidate.subpath)),
                            t("Install"),
                        )
                        .style(ButtonStyle::Filled)
                        .disabled(self.agents.is_empty())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.install(candidate.clone(), cx)),
                        ),
                    )
                })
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
