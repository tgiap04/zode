//! What every page is made of.

use gpui::{AnyElement, AppContext as _, Context, IntoElement, SharedString, Window};
use ui::{Callout, SwitchField, Tooltip, prelude::*};

/// A page that reads and writes files, and shows it when that fails.
pub(super) trait Fallible: Sized + 'static {
    fn problem(&mut self) -> &mut Option<SharedString>;

    /// Does `job` off the main thread, then `then` with what it gave.
    fn work<R: Send + 'static>(
        cx: &mut Context<Self>,
        job: impl FnOnce() -> anyhow::Result<R> + Send + 'static,
        then: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        Self::work_async(cx, async move { job() }, then)
    }

    fn work_async<R: Send + 'static>(
        cx: &mut Context<Self>,
        job: impl Future<Output = anyhow::Result<R>> + Send + 'static,
        then: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let job = cx.background_spawn(job);
        cx.spawn(async move |this, cx| {
            let done = job.await;
            this.update(cx, |this, cx| {
                match done {
                    Ok(done) => {
                        *this.problem() = None;
                        then(this, done, cx);
                    }
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn fail(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        log::warn!("agent manager: {error:#}");
        *self.problem() = Some(format!("{error:#}").into());
        cx.notify();
    }
}

/// A page: what it is for and what can be done to all of it at the top, where
/// it stays, and the rest scrolling below.
#[derive(IntoElement)]
pub(super) struct Page {
    title: &'static str,
    about: &'static str,
    actions: Vec<AnyElement>,
    problem: Option<SharedString>,
    children: Vec<AnyElement>,
}

pub(super) fn page(
    title: &'static str,
    about: &'static str,
    problem: Option<&SharedString>,
) -> Page {
    Page {
        title,
        about,
        actions: Vec::new(),
        problem: problem.cloned(),
        children: Vec::new(),
    }
}

impl Page {
    pub(super) fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
}

impl ParentElement for Page {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Page {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .items_start()
                    .gap_3()
                    .pl_6()
                    // The window's close button sits in this corner.
                    .pr_12()
                    .pt_5()
                    .pb_4()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(Headline::new(self.title).size(HeadlineSize::Small))
                            .child(muted(self.about)),
                    )
                    .children(self.actions),
            )
            .child(
                v_flex()
                    .id(self.title)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .flex_none()
                            .w_full()
                            .px_6()
                            .py_5()
                            .gap_5()
                            .when_some(self.problem, |body, problem| {
                                body.child(
                                    Callout::new()
                                        .severity(Severity::Error)
                                        .icon(IconName::Warning)
                                        .title("That did not work")
                                        .description(problem),
                                )
                            })
                            .children(self.children),
                    ),
            )
    }
}

pub(super) fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

/// A titled part of a page.
pub(super) fn section(title: impl Into<SharedString>) -> gpui::Div {
    v_flex()
        .w_full()
        .gap_2()
        .child(Label::new(title).weight(gpui::FontWeight::MEDIUM))
}

/// Rows that belong together, in one frame with a line between them.
pub(super) fn card(rows: impl IntoIterator<Item = impl IntoElement>, cx: &App) -> gpui::Div {
    let line = cx.theme().colors().border_variant;
    v_flex()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(line)
        .bg(cx.theme().colors().editor_background)
        .overflow_hidden()
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .w_full()
                .when(index > 0, |row| row.border_t_1().border_color(line))
                .child(row)
        }))
}

/// The form a card holds.
pub(super) fn form() -> gpui::Div {
    v_flex().w_full().gap_3().p_4()
}

/// Where a list has nothing in it yet: what would be there and how to get it.
pub(super) fn empty(
    icon: IconName,
    title: &'static str,
    hint: impl Into<SharedString>,
    cx: &App,
) -> gpui::Div {
    v_flex()
        .w_full()
        .items_center()
        .gap_1()
        .py_8()
        .px_6()
        .rounded_lg()
        .border_1()
        .border_dashed()
        .border_color(cx.theme().colors().border_variant)
        .child(Icon::new(icon).size(IconSize::Medium).color(Color::Muted))
        .child(div().pt_1().child(Label::new(title)))
        .child(div().max_w(rems(30.)).text_center().child(muted(hint)))
}

/// One entry of a list: what it is on the left, what can be done on the right.
pub(super) fn row(
    icon: impl IntoElement,
    title: impl IntoElement,
    detail: Option<SharedString>,
    actions: impl IntoElement,
) -> gpui::Div {
    h_flex()
        .w_full()
        .gap_3()
        .px_4()
        .py_2p5()
        .child(div().flex_none().child(icon))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(title)
                .when_some(detail, |row, detail| row.child(muted(detail).truncate())),
        )
        .child(h_flex().flex_none().gap_1p5().child(actions))
}

pub(super) fn glyph(icon: IconName) -> Icon {
    Icon::new(icon).size(IconSize::Small).color(Color::Muted)
}

/// An agent's own mark in its own colour.
pub(super) fn agent_glyph(agent: &str) -> Icon {
    Icon::new(crate::agent_icon(agent))
        .size(IconSize::Small)
        .color(Color::Custom(crate::agent_color(agent)))
}

pub(super) fn remove_button(key: &str) -> IconButton {
    IconButton::new(SharedString::from(format!("remove-{key}")), IconName::Trash)
        .icon_size(IconSize::Small)
        .icon_color(Color::Muted)
        .tooltip(Tooltip::text("Remove"))
}

/// Has a page drawn again as `field` is typed in, for a list it filters.
pub(super) fn redraw_on_edit<T: 'static>(
    field: &gpui::Entity<ui_input::InputField>,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let page = cx.weak_entity();
    let editor = field.read(cx).editor().clone();
    editor
        .subscribe(
            Box::new(move |_, _, cx| {
                // Fails once the page is gone.
                page.update(cx, |_, cx| cx.notify()).ok();
            }),
            window,
            cx,
        )
        .detach();
}

/// A switch for one of the `agents` settings, written to the user's file.
pub(super) fn setting_switch(
    id: &'static str,
    title: &'static str,
    about: &'static str,
    on: bool,
    write: fn(&mut settings::AgentsContent, bool),
) -> SwitchField {
    SwitchField::new(
        id,
        Some(title),
        Some(about.into()),
        on,
        move |state, _, cx| {
            let on = state.selected();
            settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
                write(content.agents.get_or_insert_default(), on)
            });
        },
    )
}
