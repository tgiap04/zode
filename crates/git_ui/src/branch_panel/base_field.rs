//! What a new branch of the "Create worktree" form starts from: HEAD, a branch
//! or tag from the list, or a commit typed in.

use git::repository::Branch;
use gpui::{Entity, FontWeight, Subscription, Window, prelude::*};
use i18n::{t, tr};
use ui::{FieldColors, Tooltip, prelude::*};
use ui_input::{ErasedEditorEvent, InputField};

use crate::worktree_names::validate_base;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BaseRef {
    /// What the form shows: `main`, `origin/main`, `v1`.
    pub label: SharedString,
    /// What Git is given, which no other ref can be taken for.
    pub full_name: SharedString,
}

impl BaseRef {
    pub(crate) fn branch(branch: &Branch) -> Self {
        Self {
            label: branch.name().to_string().into(),
            full_name: branch.ref_name.clone(),
        }
    }

    pub(crate) fn tag(name: &str) -> Self {
        Self {
            label: name.to_string().into(),
            full_name: format!("refs/tags/{name}").into(),
        }
    }

    fn icon(&self) -> IconName {
        if self.full_name.starts_with("refs/tags/") {
            IconName::Hash
        } else {
            IconName::GitBranch
        }
    }
}

/// How many refs the list draws; the rest are reached by typing.
const LISTED_REFS: usize = 50;

pub(crate) struct BaseField {
    pub(crate) input: Entity<InputField>,
    branches: Vec<BaseRef>,
    tags: Vec<BaseRef>,
    picked: Option<BaseRef>,
    list_open: bool,
    _subscription: Subscription,
}

impl BaseField {
    pub(crate) fn new(branches: Vec<BaseRef>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputField::new(window, cx, t("HEAD \u{2014} or a branch, tag or commit"))
                .label(t("Base"))
                .label_size(LabelSize::Small)
        });
        let this = cx.entity().downgrade();
        let subscription = input.read(cx).editor().clone().subscribe(
            Box::new(move |event, _window, cx| {
                if event == ErasedEditorEvent::BufferEdited {
                    this.update(cx, |_, cx| cx.notify()).ok();
                }
            }),
            window,
            cx,
        );
        Self {
            input,
            branches,
            tags: Vec::new(),
            picked: None,
            list_open: false,
            _subscription: subscription,
        }
    }

    pub(crate) fn add_branches(&mut self, branches: Vec<BaseRef>, cx: &mut Context<Self>) {
        self.branches.extend(branches);
        cx.notify();
    }

    pub(crate) fn set_tags(&mut self, tags: Vec<BaseRef>, cx: &mut Context<Self>) {
        self.tags = tags;
        cx.notify();
    }

    fn typed(&self, cx: &App) -> String {
        self.input.read(cx).text(cx).trim().to_string()
    }

    /// The ref picked, as long as the field still shows it.
    pub(crate) fn picked(&self, cx: &App) -> Option<&BaseRef> {
        let typed = self.typed(cx);
        self.picked
            .as_ref()
            .filter(|picked| picked.label.as_ref() == typed)
    }

    /// What Git is to be given; `None` for HEAD.
    pub(crate) fn base(&self, cx: &App) -> Option<String> {
        if let Some(picked) = self.picked(cx) {
            return Some(picked.full_name.to_string());
        }
        let typed = self.typed(cx);
        (!typed.is_empty()).then_some(typed)
    }

    /// Why the base cannot be used, when the form can tell before asking Git.
    pub(crate) fn problem(&self, cx: &App) -> Option<&'static str> {
        validate_base(&self.base(cx)?).err().map(i18n::translate)
    }

    pub(crate) fn pick(&mut self, base: BaseRef, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.input.read(cx).editor().clone();
        editor.set_text(&base.label, window, cx);
        self.picked = Some(base);
        self.list_open = false;
        cx.notify();
    }

    fn matches(&self, cx: &App) -> Vec<BaseRef> {
        let query = match self.picked(cx) {
            // Picking and then opening the list again is to pick another.
            Some(_) => String::new(),
            None => self.typed(cx).to_lowercase(),
        };
        self.branches
            .iter()
            .chain(&self.tags)
            .filter(|base| base.label.to_lowercase().contains(&query))
            .take(LISTED_REFS)
            .cloned()
            .collect()
    }

    fn hint(&self, cx: &App) -> String {
        let named = self
            .picked(cx)
            .map(|picked| picked.label.to_string())
            .or_else(|| self.base(cx))
            .unwrap_or_else(|| "HEAD".to_string());
        tr!("A new branch starts from {named}", named)
    }
}

impl Render for BaseField {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list_shown =
            self.list_open || (self.picked(cx).is_none() && !self.typed(cx).is_empty());
        let matches = if list_shown {
            self.matches(cx)
        } else {
            Vec::new()
        };
        let colors = cx.theme().colors().clone();
        let field = FieldColors::resolve(false, cx);
        let problem = self.problem(cx);

        v_flex()
            .w_full()
            .gap_1()
            .debug_selector(|| "create-worktree-base".into())
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .items_end()
                    .child(div().flex_1().min_w_0().child(self.input.clone()))
                    .child(
                        div()
                            .debug_selector(|| "create-worktree-base-list-toggle".into())
                            .child(
                                IconButton::new("base-list", IconName::ChevronDown)
                                    .toggle_state(self.list_open)
                                    .tooltip(Tooltip::text(t("Branches and Tags")))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.list_open = !this.list_open;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when(!matches.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("base-matches")
                        .debug_selector(|| "create-worktree-base-matches".into())
                        .w_full()
                        .max_h(rems(7.))
                        .overflow_y_scroll()
                        .p_1()
                        .rounded_md()
                        .border_1()
                        .border_color(field.border)
                        .bg(field.background)
                        .children(matches.into_iter().enumerate().map(|(index, base)| {
                            let label = base.label.clone();
                            h_flex()
                                .id(("base-match", index))
                                .debug_selector(move || format!("create-worktree-base-{label}"))
                                .w_full()
                                .flex_none()
                                .gap_2()
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|style| style.bg(colors.element_hover))
                                .child(
                                    Icon::new(base.icon())
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(Label::new(base.label.clone()))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.pick(base.clone(), window, cx)
                                }))
                        })),
                )
            })
            .child(match problem {
                Some(problem) => Label::new(problem)
                    .size(LabelSize::Small)
                    .color(Color::Error),
                None => Label::new(self.hint(cx))
                    .size(LabelSize::Custom(rems_from_px(11.5)))
                    .weight(FontWeight::NORMAL)
                    .color(Color::Muted),
            })
    }
}
