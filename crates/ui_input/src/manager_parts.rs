//! What the windows for managing things are made of: a list of pages on the
//! left, the page that is open on the right, and what each page is built from.

use crate::InputField;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, ClickEvent, Context, IntoElement, SharedString,
    Window,
};
use i18n::t;
use ui::{Callout, ListItem, ListItemSpacing, Tooltip, prelude::*};

/// One entry of the list of pages.
pub struct ManagerEntry {
    pub title: &'static str,
    pub icon: IconName,
    pub selected: bool,
    /// Counted beside the title when there are any.
    pub count: usize,
    pub on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
}

/// The window itself, without what its owner hears: keys, focus, dismissal.
pub fn manager_window(
    title: &'static str,
    entries: impl IntoIterator<Item = ManagerEntry>,
    page: AnyView,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> gpui::Div {
    let viewport = window.viewport_size();
    let rem = window.rem_size();
    let height = (viewport.height * 0.8).min(rems(46.).to_pixels(rem));
    let width = (viewport.width * 0.9).min(rems(64.).to_pixels(rem));
    h_flex()
        .relative()
        .items_start()
        .w(width)
        .h(height)
        .elevation_3(cx)
        .overflow_hidden()
        .child(
            v_flex()
                .h_full()
                .w(rems(12.5))
                .flex_none()
                .px_2()
                .py_4()
                .gap_0p5()
                .rounded_l_lg()
                .border_r_1()
                .border_color(cx.theme().colors().border_variant)
                .bg(cx.theme().colors().panel_background)
                .child(div().px_2().pb_2().child(muted(title)))
                .children(entries.into_iter().map(|entry| {
                    let color = if entry.selected {
                        Color::Default
                    } else {
                        Color::Muted
                    };
                    ListItem::new(entry.title)
                        .spacing(ListItemSpacing::Sparse)
                        .rounded()
                        .toggle_state(entry.selected)
                        .start_slot(Icon::new(entry.icon).size(IconSize::Small).color(color))
                        .child(Label::new(entry.title).color(color))
                        .when(entry.count > 0, |item| {
                            item.end_slot(ui::CountBadge::new(entry.count))
                        })
                        .on_click(entry.on_click)
                })),
        )
        .child(div().h_full().flex_1().min_w_0().child(page))
        .child(
            div().absolute().top_4().right_4().child(
                IconButton::new("close-manager", IconName::Close)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text(t("Close")))
                    .on_click(on_close),
            ),
        )
}

/// A page that reads and writes files, and shows it when that fails.
pub trait Fallible: Sized + 'static {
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
        log::warn!("{error:#}");
        *self.problem() = Some(i18n::error_text(&error).into());
        cx.notify();
    }
}

/// A page: what it is for and what can be done to all of it at the top, where
/// it stays, and the rest scrolling below.
#[derive(IntoElement)]
pub struct Page {
    title: &'static str,
    about: &'static str,
    actions: Vec<AnyElement>,
    problem: Option<SharedString>,
    children: Vec<AnyElement>,
}

pub fn page(title: &'static str, about: &'static str, problem: Option<&SharedString>) -> Page {
    Page {
        title,
        about,
        actions: Vec::new(),
        problem: problem.cloned(),
        children: Vec::new(),
    }
}

impl Page {
    pub fn action(mut self, action: impl IntoElement) -> Self {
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
                                        .title(t("That did not work"))
                                        .description(problem),
                                )
                            })
                            .children(self.children),
                    ),
            )
    }
}

pub fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

/// A titled part of a page.
pub fn section(title: impl Into<SharedString>) -> gpui::Div {
    v_flex()
        .w_full()
        .gap_2()
        .child(Label::new(title).weight(gpui::FontWeight::MEDIUM))
}

/// Rows that belong together, in one frame with a line between them.
pub fn card(rows: impl IntoIterator<Item = impl IntoElement>, cx: &App) -> gpui::Div {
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
pub fn form() -> gpui::Div {
    v_flex().w_full().gap_3().p_4()
}

/// Where a list has nothing in it yet: what would be there and how to get it.
pub fn empty(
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
pub fn row(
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

pub fn glyph(icon: IconName) -> Icon {
    Icon::new(icon).size(IconSize::Small).color(Color::Muted)
}

pub fn remove_button(key: &str) -> IconButton {
    IconButton::new(SharedString::from(format!("remove-{key}")), IconName::Trash)
        .icon_size(IconSize::Small)
        .icon_color(Color::Muted)
        .tooltip(Tooltip::text(t("Remove")))
}

/// Has a page drawn again as `field` is typed in, for a list it filters.
pub fn redraw_on_edit<T: 'static>(
    field: &gpui::Entity<InputField>,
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
