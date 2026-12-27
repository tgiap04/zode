mod history;

use std::path::PathBuf;

use agent_toolkit::automations::{Automation, Cron, DEFAULT_GRACE_MINUTES, Trigger, check_repo};
use anyhow::{Result, ensure};
use chrono::{DateTime, Local, Utc};
use collections::HashMap;
use editor::Editor;
use gpui::{Context, Entity, PromptLevel, Render, SharedString, Subscription, WeakEntity, Window};
use i18n::{mark, t, tr};
use ui::{Callout, ContextMenu, DropdownMenu, Switch, SwitchField, prelude::*};
use ui_input::InputField;
use workspace::Workspace;

use super::parts::{
    Fallible, agent_glyph, card, empty, form, muted, page, remove_button, row, section,
};
use crate::{automations::AutomationRunner, orchestration::ModelChoice};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Schedule,
    Issue,
    PullRequest,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Schedule, Self::Issue, Self::PullRequest];

    fn label(self) -> &'static str {
        match self {
            Self::Schedule => t("On a schedule"),
            Self::Issue => t("New GitHub issue"),
            Self::PullRequest => t("New pull request"),
        }
    }

    fn of(trigger: &Trigger) -> Self {
        match trigger {
            Trigger::Schedule { .. } => Self::Schedule,
            Trigger::NewIssue { .. } => Self::Issue,
            Trigger::NewPullRequest { .. } => Self::PullRequest,
        }
    }

    /// `when` is a cron line or a repository, by kind.
    fn trigger(self, when: &str) -> Result<Trigger> {
        let when = when.trim();
        if self == Self::Schedule {
            return Ok(Trigger::Schedule {
                cron: when.parse::<Cron>()?,
            });
        }
        check_repo(when)?;
        let repo = when.to_string();
        Ok(match self {
            Self::PullRequest => Trigger::NewPullRequest { repo },
            _ => Trigger::NewIssue { repo },
        })
    }
}

pub(super) struct AutomationsPage {
    workspace: WeakEntity<Workspace>,
    runner: Option<Entity<AutomationRunner>>,
    /// The automation being changed; `None` for a new one.
    editing: Option<Automation>,
    kind: Kind,
    agent: SharedString,
    name: Entity<InputField>,
    when: Entity<InputField>,
    precheck: Entity<InputField>,
    model: Entity<InputField>,
    effort: Entity<InputField>,
    own_worktree: bool,
    base: Entity<InputField>,
    prompt: Entity<Editor>,
    /// How many runs are shown of each automation whose history is open.
    history: HashMap<String, usize>,
    problem: Option<SharedString>,
    _changes: Option<Subscription>,
}

impl Fallible for AutomationsPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl AutomationsPage {
    pub(super) fn new(
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let runner = crate::automations::runner(cx);
        Self {
            workspace,
            _changes: runner
                .as_ref()
                .map(|runner| cx.observe(runner, |_, _, cx| cx.notify())),
            runner,
            editing: None,
            kind: Kind::Schedule,
            agent: project::CLAUDE_CODE_AGENT_ID.into(),
            name: cx.new(|cx| InputField::new(window, cx, t("Morning review")).label(t("Name"))),
            when: cx.new(|cx| {
                InputField::new(window, cx, t("0 9 * * 1-5, @daily, or owner/repository"))
                    .label(t("When"))
            }),
            precheck: cx.new(|cx| {
                InputField::new(window, cx, t("Optional; the run is skipped if it fails"))
                    .label(t("Command to run first"))
            }),
            model: cx.new(|cx| {
                InputField::new(window, cx, t("Optional; the agent's own setting"))
                    .label(t("Model"))
            }),
            effort: cx.new(|cx| {
                InputField::new(window, cx, t("Optional, such as low or high")).label(t("Effort"))
            }),
            own_worktree: false,
            base: cx.new(|cx| {
                InputField::new(window, cx, t("Optional; the project's current commit"))
                    .label(t("Base branch"))
            }),
            history: HashMap::default(),
            prompt: cx.new(|cx| {
                let mut editor = Editor::auto_height(3, 12, window, cx);
                editor.set_translated_placeholder_text(mark("What the agent is to do"), window, cx);
                editor
            }),
            problem: None,
        }
    }

    fn fill(
        &mut self,
        automation: Option<Automation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (name, when, precheck, prompt) = match &automation {
            None => Default::default(),
            Some(automation) => (
                automation.name.clone(),
                match &automation.trigger {
                    Trigger::Schedule { cron } => cron.to_string(),
                    Trigger::NewIssue { repo } | Trigger::NewPullRequest { repo } => repo.clone(),
                },
                automation.precheck.clone().unwrap_or_default(),
                automation.prompt.clone(),
            ),
        };
        let typed = |text: fn(&Automation) -> &Option<String>| {
            automation
                .as_ref()
                .and_then(|automation| text(automation).clone())
                .unwrap_or_default()
        };
        let model = typed(|automation| &automation.model);
        let effort = typed(|automation| &automation.effort);
        let base = typed(|automation| &automation.base);
        self.own_worktree = automation
            .as_ref()
            .is_some_and(|automation| automation.own_worktree);
        for (field, text) in [
            (&self.name, name),
            (&self.when, when),
            (&self.precheck, precheck),
            (&self.model, model),
            (&self.effort, effort),
            (&self.base, base),
        ] {
            field.update(cx, |field, cx| field.set_text(&text, window, cx));
        }
        self.prompt
            .update(cx, |editor, cx| editor.set_text(prompt, window, cx));
        if let Some(automation) = &automation {
            self.kind = Kind::of(&automation.trigger);
            self.agent = automation.agent.clone().into();
        }
        self.editing = automation;
        self.problem = None;
        cx.notify();
    }

    fn project(&self, cx: &App) -> Option<PathBuf> {
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        if !workspace.project().read(cx).is_local() {
            return None;
        }
        workspace
            .root_paths(cx)
            .first()
            .map(|root| root.to_path_buf())
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.try_save(cx) {
            Ok(()) => self.fill(None, window, cx),
            Err(error) => self.fail(error, cx),
        }
    }

    fn try_save(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let runner = self
            .runner
            .clone()
            .ok_or_else(|| anyhow::anyhow!(mark("Automations are not running")))?;
        let name = self.name.read(cx).text(cx).trim().to_string();
        let prompt = self.prompt.read(cx).text(cx).trim().to_string();
        ensure!(!name.is_empty(), mark("Give the automation a name"));
        ensure!(!prompt.is_empty(), mark("Say what the agent is to do"));
        let trigger = self.kind.trigger(&self.when.read(cx).text(cx))?;
        let precheck = Some(self.precheck.read(cx).text(cx).trim().to_string())
            .filter(|command| !command.is_empty());
        let agent = self.agent.to_string();
        let (model, effort) = model_choice(
            &agent,
            &self.model.read(cx).text(cx),
            &self.effort.read(cx).text(cx),
        )?;
        let own_worktree = self.own_worktree;
        let base = typed(&self.base.read(cx).text(cx)).filter(|_| own_worktree);
        match self
            .editing
            .as_ref()
            .map(|automation| automation.id.clone())
        {
            Some(id) => runner.update(cx, |runner, cx| {
                let now = Utc::now();
                runner.change(
                    move |saved| {
                        let Some(automation) = saved.get_mut(&id) else {
                            return;
                        };
                        // What was counted against the old trigger says
                        // nothing about the new one.
                        if automation.trigger != trigger {
                            automation.last_slot = Some(now);
                            automation.last_number = None;
                        }
                        automation.name = name.clone();
                        automation.prompt = prompt.clone();
                        automation.agent = agent.clone();
                        automation.trigger = trigger.clone();
                        automation.precheck = precheck.clone();
                        automation.own_worktree = own_worktree;
                        automation.base = base.clone();
                        automation.model = model.clone();
                        automation.effort = effort.clone();
                    },
                    cx,
                )
            }),
            None => {
                let project = self
                    .project(cx)
                    .ok_or_else(|| anyhow::anyhow!(mark("Open a project on this machine first")))?;
                let automation = Automation {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    agent,
                    project,
                    prompt,
                    trigger,
                    precheck,
                    own_worktree,
                    base,
                    model,
                    effort,
                    enabled: true,
                    grace_minutes: DEFAULT_GRACE_MINUTES,
                    created_at: Utc::now(),
                    last_slot: None,
                    last_number: None,
                };
                runner.update(cx, |runner, cx| {
                    runner.change(move |saved| saved.automations.push(automation.clone()), cx)
                })
            }
        }
    }

    fn with_runner(
        &mut self,
        act: impl FnOnce(&mut AutomationRunner, &mut Context<AutomationRunner>) -> Result<()>,
        cx: &mut Context<Self>,
    ) {
        let Some(runner) = self.runner.clone() else {
            return;
        };
        if let Err(error) = runner.update(cx, act) {
            self.fail(error, cx);
        }
    }

    fn remove(&mut self, automation: Automation, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr!("Delete the automation {name}?", name = automation.name),
            None,
            &[
                gpui::PromptButton::new(t("Delete")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                let id = automation.id.clone();
                this.with_runner(
                    |runner, cx| runner.change(move |saved| saved.remove(&id), cx),
                    cx,
                );
                if this
                    .editing
                    .as_ref()
                    .is_some_and(|editing| editing.id == automation.id)
                {
                    this.fill(None, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn render_automation(
        &self,
        automation: &Automation,
        runner: &Entity<AutomationRunner>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = automation.id.clone();
        let history = self.render_history(automation, runner, cx);
        let starting = runner.read(cx).is_starting(&id);
        let when = match &automation.trigger {
            Trigger::Schedule { cron } => match automation.next_run(Utc::now(), &Local) {
                Some(next) if automation.enabled => {
                    tr!("{cron}, next {time}", cron, time = moment(next))
                }
                _ => cron.to_string(),
            },
            Trigger::NewIssue { repo } => tr!("new issues in {repo}", repo),
            Trigger::NewPullRequest { repo } => tr!("new pull requests in {repo}", repo),
        };
        let (run_id, switch_id) = (id.clone(), id.clone());
        let (to_edit, to_remove) = (automation.clone(), automation.clone());
        v_flex()
            .w_full()
            .child(row(
                agent_glyph(&automation.agent),
                Label::new(automation.name.clone()).truncate(),
                Some(format!("{when} · {}", automation.project.display()).into()),
                h_flex()
                    .gap_1()
                    // One that waits for an issue has none to run on.
                    .when(
                        matches!(automation.trigger, Trigger::Schedule { .. }),
                        |actions| {
                            actions.child(
                                Button::new(SharedString::from(format!("run-{id}")), t("Run Now"))
                                    .disabled(starting)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.with_runner(
                                            |runner, cx| {
                                                runner.run_now(&run_id, cx);
                                                Ok(())
                                            },
                                            cx,
                                        )
                                    })),
                            )
                        },
                    )
                    .child(
                        IconButton::new(SharedString::from(format!("edit-{id}")), IconName::Pencil)
                            .icon_size(IconSize::Small)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.fill(Some(to_edit.clone()), window, cx)
                            })),
                    )
                    .child(
                        remove_button(&id).on_click(cx.listener(move |this, _, window, cx| {
                            this.remove(to_remove.clone(), window, cx)
                        })),
                    )
                    .child(
                        Switch::new(
                            SharedString::from(format!("enabled-{id}")),
                            automation.enabled.into(),
                        )
                        .on_click(cx.listener(
                            move |this, state: &ToggleState, _, cx| {
                                let on = state.selected();
                                let id = switch_id.clone();
                                this.with_runner(
                                    |runner, cx| {
                                        runner.change(move |saved| switch(saved, &id, on), cx)
                                    },
                                    cx,
                                )
                            },
                        )),
                    ),
            ))
            .child(history)
    }

    fn render_form(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let agent_name = project::builtin_agent(&self.agent)
            .map_or(self.agent.clone(), |agent| agent.display_name.into());
        let agents = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for agent in project::offered_agents() {
                let this = this.clone();
                menu = menu.entry(agent.display_name, None, move |_, cx| {
                    this.update(cx, |this, cx| {
                        this.agent = agent.id.into();
                        cx.notify();
                    })
                    .ok();
                });
            }
            menu
        });
        let place = match &self.editing {
            Some(automation) => Some(automation.project.clone()),
            None => self.project(cx),
        };
        let title = match &self.editing {
            Some(automation) => tr!("Change {name}", name = automation.name),
            None => t("New automation").to_string(),
        };
        // On the fields of one line only: in the prompt Enter starts a new one.
        let save = cx.listener(|this, _: &menu::Confirm, window, cx| this.save(window, cx));
        let save = std::rc::Rc::new(save);
        let on_enter = move |row: gpui::Div| {
            let save = save.clone();
            row.on_action(move |action: &menu::Confirm, window, cx| save(action, window, cx))
        };
        let fields = form()
            .child(
                on_enter(h_flex())
                    .items_end()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.name.clone()))
                    .child(DropdownMenu::new("automation-agent", agent_name, agents)),
            )
            .child(h_flex().gap_1().children(Kind::ALL.map(|kind| {
                Button::new(kind.label(), kind.label())
                    .toggle_state(self.kind == kind)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.kind = kind;
                        cx.notify();
                    }))
            })))
            .child(on_enter(h_flex()).child(div().flex_1().child(self.when.clone())))
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new(t("Prompt")).size(LabelSize::Small))
                    .child(
                        div()
                            .p_2()
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .bg(cx.theme().colors().editor_background)
                            .rounded_md()
                            .child(self.prompt.clone()),
                    ),
            )
            .when(self.kind != Kind::Schedule, |form| {
                form.child(muted(
                    t("{{number}} and {{url}} stand for the issue or pull request. Anyone who can \
                     open one starts this, and the agent reads what they wrote."),
                ))
            })
            .child(on_enter(h_flex()).child(div().flex_1().child(self.precheck.clone())))
            .child(
                on_enter(h_flex())
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.model.clone()))
                    .child(div().flex_1().min_w_0().child(self.effort.clone())),
            )
            .child(SwitchField::new(
                "automation-own-worktree",
                Some(t("A worktree for each run")),
                Some(
                    t("A new branch in a folder of its own. Zode never removes it: delete it when \
                     you are done with it.")
                        .into(),
                ),
                self.own_worktree,
                cx.listener(|this, state: &ToggleState, _, cx| {
                    this.own_worktree = state.selected();
                    cx.notify();
                }),
            ))
            .when(self.own_worktree, |form| {
                form.child(on_enter(h_flex()).child(div().flex_1().child(self.base.clone())))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(
                            "save-automation",
                            if self.editing.is_some() {
                                t("Save")
                            } else {
                                t("Add")
                            },
                        )
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    )
                    .when(self.editing.is_some(), |buttons| {
                        buttons.child(Button::new("cancel-edit", t("Cancel")).on_click(
                            cx.listener(|this, _, window, cx| this.fill(None, window, cx)),
                        ))
                    })
                    .child(muted(match place {
                        Some(place) => tr!("Runs in {place}", place = place.display()),
                        None => t("Open a project on this machine to add one.").to_string(),
                    })),
            );
        section(title).child(card([fields], cx))
    }
}

/// Turning one on starts it from now: what came round while it was off is not
/// made up for.
fn switch(saved: &mut agent_toolkit::automations::Automations, id: &str, on: bool) {
    if let Some(automation) = saved.get_mut(id) {
        if on && !automation.enabled {
            automation.last_slot = Some(Utc::now());
            automation.last_number = None;
        }
        automation.enabled = on;
    }
}

fn typed(text: &str) -> Option<String> {
    Some(text.trim().to_string()).filter(|text| !text.is_empty())
}

/// The model and effort as written, refused when the agent's CLI cannot be
/// given them.
fn model_choice(
    agent: &str,
    model: &str,
    effort: &str,
) -> Result<(Option<String>, Option<String>)> {
    let (model, effort) = (typed(model), typed(effort));
    ModelChoice::new(agent, model.clone(), effort.clone())?;
    Ok((model, effort))
}

fn moment(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local)
        .format("%a %d %b, %H:%M")
        .to_string()
}

impl Render for AutomationsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let runner = self.runner.clone();
        let problem = runner
            .as_ref()
            .and_then(|runner| {
                let runner = runner.read(cx);
                runner
                    .unreadable()
                    .map(|why| why.shown().to_string().into())
                    .or_else(|| runner.save_failed())
            })
            .or_else(|| self.problem.clone());
        let automations = runner
            .as_ref()
            .map(|runner| runner.read(cx).saved().automations.clone())
            .unwrap_or_default();
        let idle = runner.as_ref().and_then(|runner| runner.read(cx).idle());
        let mut body = page(
            t("Automations"),
            t(
                "Start an agent on a prompt at set times, or when something is opened on GitHub, \
             while Zode is running. It asks for permission as usual, so it can stop and wait \
             for you.",
            ),
            problem.as_ref(),
        )
        .when_some(idle, |page, idle| {
            page.child(Callout::new().icon(IconName::Info).title(idle))
        });
        let rows: Vec<_> = runner
            .iter()
            .flat_map(|runner| {
                automations
                    .iter()
                    .map(|automation| {
                        self.render_automation(automation, runner, cx)
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        body = body.child(
            section(tr!("Automations ({count})", count = rows.len())).child(if rows.is_empty() {
                empty(
                    IconName::Clock,
                    t("No automations yet"),
                    t("Fill in the form below to have an agent start by itself"),
                    cx,
                )
            } else {
                card(rows, cx)
            }),
        );
        body.child(self.render_form(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_toolkit::automations::Automations;

    #[test]
    fn a_trigger_is_read_by_its_kind() {
        assert!(matches!(
            Kind::Schedule.trigger(" 0 9 * * 1-5 "),
            Ok(Trigger::Schedule { .. })
        ));
        assert!(Kind::Schedule.trigger("owner/name").is_err());
        assert_eq!(
            Kind::Issue.trigger("owner/name").unwrap(),
            Trigger::NewIssue {
                repo: "owner/name".into()
            }
        );
        assert_eq!(
            Kind::PullRequest.trigger("owner/name").unwrap(),
            Trigger::NewPullRequest {
                repo: "owner/name".into()
            }
        );
        assert!(Kind::Issue.trigger("0 9 * * *").is_err());
    }

    #[test]
    fn one_switched_on_again_does_not_make_up_for_lost_time() {
        let mut saved = Automations {
            automations: vec![Automation {
                id: "a".into(),
                name: "a".into(),
                agent: "claude-acp".into(),
                project: "/p".into(),
                prompt: "p".into(),
                trigger: Kind::Schedule.trigger("* * * * *").unwrap(),
                own_worktree: false,
                base: None,
                model: None,
                effort: None,
                precheck: None,
                enabled: false,
                grace_minutes: 60,
                created_at: Utc::now() - chrono::Duration::days(1),
                last_slot: None,
                last_number: Some(4),
            }],
            runs: Default::default(),
        };
        switch(&mut saved, "a", true);
        let automation = &saved.automations[0];
        assert!(automation.enabled);
        assert_eq!(automation.last_number, None);
        assert_eq!(
            automation.due(Utc::now(), &Utc),
            agent_toolkit::automations::Due::No
        );
    }

    #[gpui::test]
    async fn what_the_form_says_is_saved_and_a_refusal_shown(cx: &mut gpui::TestAppContext) {
        use agent_toolkit::automations::{Run, RunStatus};
        use workspace::MultiWorkspace;

        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            crate::init(cx);
            editor::init(cx);
        });
        cx.executor().allow_parking();
        let folder = tempfile::tempdir().unwrap();
        let fs = project::FakeFs::new(cx.executor());
        fs.insert_tree(folder.path(), serde_json::json!({})).await;
        let project = project::Project::test(fs, [folder.path()], cx).await;
        let runner = cx.update(|cx| {
            crate::automations::init_for_test(folder.path().join("automations.json"), cx)
        });
        let projects =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = projects
            .read_with(cx, |multi, _| multi.workspace().clone())
            .unwrap();
        let (page, cx) = cx
            .add_window_view(|window, cx| AutomationsPage::new(workspace.downgrade(), window, cx));
        cx.run_until_parked();

        let write = |field: &Entity<InputField>, text: &str, cx: &mut gpui::VisualTestContext| {
            field.update_in(cx, |field, window, cx| field.set_text(text, window, cx));
        };
        let (name, when, model, effort, base) = page.read_with(cx, |page, _| {
            (
                page.name.clone(),
                page.when.clone(),
                page.model.clone(),
                page.effort.clone(),
                page.base.clone(),
            )
        });
        write(&name, "Nightly", cx);
        write(&when, "@daily", cx);
        write(&model, " opus ", cx);
        write(&effort, "enormous", cx);
        write(&base, " main ", cx);
        page.update_in(cx, |page, window, cx| {
            page.prompt
                .update(cx, |editor, cx| editor.set_text("look", window, cx));
            page.own_worktree = true;
            page.save(window, cx);
        });
        cx.run_until_parked();
        page.read_with(cx, |page, _| {
            let problem = page.problem.as_ref().expect("a refusal");
            assert!(problem.contains("not an effort"), "{problem}");
        });
        runner.read_with(cx, |runner, _| {
            assert!(runner.saved().automations.is_empty())
        });

        write(&effort, "high", cx);
        page.update_in(cx, |page, window, cx| page.save(window, cx));
        cx.run_until_parked();
        let saved = runner.read_with(cx, |runner, _| runner.saved().automations[0].clone());
        assert_eq!(saved.model.as_deref(), Some("opus"));
        assert_eq!(saved.effort.as_deref(), Some("high"));
        assert!(saved.own_worktree);
        assert_eq!(saved.base.as_deref(), Some("main"));
        // The form is for a new one again, and an old one fills it.
        page.update_in(cx, |page, window, cx| {
            assert!(!page.own_worktree);
            page.fill(Some(saved.clone()), window, cx);
            assert!(page.own_worktree);
            assert_eq!(page.base.read(cx).text(cx), "main");
            assert_eq!(page.model.read(cx).text(cx), "opus");
            page.history.insert(saved.id.clone(), 20);
        });

        // A history longer than is shown at once draws.
        let id = saved.id.clone();
        runner.update(cx, |runner, cx| {
            runner
                .change(
                    move |list| {
                        for _ in 0..25 {
                            let status = RunStatus::SkippedByPrecheck;
                            list.record(Run::new(&id, Utc::now(), status));
                        }
                    },
                    cx,
                )
                .unwrap()
        });
        cx.run_until_parked();
    }
}
