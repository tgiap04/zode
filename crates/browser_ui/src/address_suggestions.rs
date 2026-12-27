//! The pages suggested under the address bar as it is typed in, from the
//! history of the tab's profile.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{AnyElement, Context, Focusable as _, MouseButton, Task, Window, deferred};
use ui::prelude::*;
use util::ResultExt as _;

use crate::{
    BrowserView,
    browser_history::{History, NewVisit, Visit},
    browser_profiles,
    browser_url::is_web_url,
};

/// How long a tab has to stay at an address for it to count as visited, which
/// leaves out what a redirect or a script only passes through.
const COUNT_AFTER: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct AddressSuggestions {
    /// The profile's history, read when the address bar is first typed in.
    history: Option<History>,
    reading: Option<Task<()>>,
    pub(crate) listed: Vec<Visit>,
    /// `None` leaves Enter to what was typed.
    pub(crate) selected: Option<usize>,
    /// The address counted last, so that loading it again is no new visit.
    counted: Option<String>,
    /// Whether a page was loaded since then. Without one, a new address is the
    /// same page's, and takes over its visit.
    loaded_since_counted: bool,
    /// The address last counted was loaded, not set by the page.
    counted_was_loaded: bool,
    counting: Option<Task<()>>,
}

impl BrowserView {
    pub(crate) fn address_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The tab writes the address there as well.
        if !self.address_bar.focus_handle(cx).is_focused(window) {
            return;
        }
        if self.suggestions.history.is_some() {
            self.list_suggestions(cx);
        } else if self.suggestions.reading.is_none() {
            let history = browser_profiles::global(cx)
                .read(cx)
                .history
                .read(&self.profile, cx);
            self.suggestions.reading = Some(cx.spawn(async move |this, cx| {
                let history = history.await;
                this.update(cx, |this, cx| {
                    this.suggestions.reading = None;
                    this.suggestions.history = Some(history);
                    this.list_suggestions(cx);
                })
                .log_err();
            }));
        }
    }

    fn list_suggestions(&mut self, cx: &mut Context<Self>) {
        let typed = self.address_bar.read(cx).text(cx);
        let suggestions = &mut self.suggestions;
        suggestions.selected = None;
        suggestions.listed = match &suggestions.history {
            Some(history) if typed != self.url => history.suggest(&typed, now()),
            _ => Vec::new(),
        };
        cx.notify();
    }

    /// Closes the list, and answers whether it was open. What is typed next
    /// reads the history afresh.
    pub(crate) fn dismiss_suggestions(&mut self, cx: &mut Context<Self>) -> bool {
        let suggestions = &mut self.suggestions;
        suggestions.history = None;
        suggestions.reading = None;
        suggestions.selected = None;
        let was_open = !suggestions.listed.is_empty();
        if was_open {
            suggestions.listed.clear();
            cx.notify();
        }
        was_open
    }

    /// Moves to the next or the previous suggestion, or back to what was
    /// typed past either end. False when there is no list.
    pub(crate) fn select_suggestion(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let count = self.suggestions.listed.len();
        if count == 0 {
            return false;
        }
        self.suggestions.selected = match (self.suggestions.selected, forward) {
            (None, true) => Some(0),
            (None, false) => Some(count - 1),
            (Some(selected), true) => Some(selected + 1).filter(|next| *next < count),
            (Some(selected), false) => selected.checked_sub(1),
        };
        cx.notify();
        true
    }

    fn open_suggestion(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self
            .suggestions
            .listed
            .get(index)
            .map(|visit| visit.url.clone())
        else {
            return;
        };
        self.dismiss_suggestions(cx);
        self.navigate(url, window, cx);
    }

    /// Enter in the address bar: the picked suggestion, or else what was typed.
    pub(crate) fn enter_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.suggestions.selected {
            Some(index) => self.open_suggestion(index, window, cx),
            None => {
                self.dismiss_suggestions(cx);
                self.confirm_address(window, cx);
            }
        }
    }

    pub(crate) fn page_load_started(&mut self) {
        self.suggestions.loaded_since_counted = true;
        // Counted once it has loaded.
        self.suggestions.counting = None;
    }

    /// The tab is at an address whose page is there to be seen.
    pub(crate) fn address_reached(&mut self, cx: &mut Context<Self>) {
        let url = self.url.clone();
        // What an agent went to is not where the person has been.
        if self.opened_by_agent || !is_web_url(&url) {
            self.suggestions.counting = None;
            return;
        }
        if self.suggestions.counted.as_ref() == Some(&url) {
            self.suggestions.loaded_since_counted = false;
            self.suggestions.counting = None;
            return;
        }
        self.suggestions.counting = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COUNT_AFTER).await;
            this.update(cx, |this, cx| this.count_visit(url, cx))
                .log_err();
        }));
    }

    fn count_visit(&mut self, url: String, cx: &mut Context<Self>) {
        if url != self.url {
            return;
        }
        let loaded = std::mem::take(&mut self.suggestions.loaded_since_counted);
        let previous = self.suggestions.counted.replace(url.clone());
        // The page that was loaded stays; only the addresses it then gives
        // itself take each other's place.
        let previous_was_loaded = std::mem::replace(
            &mut self.suggestions.counted_was_loaded,
            loaded || previous.is_none(),
        );
        let visit = NewVisit {
            url,
            title: self.title.clone().unwrap_or_default(),
            at: now(),
            replaces: previous.filter(|_| !loaded && !previous_was_loaded),
        };
        browser_profiles::global(cx).update(cx, |profiles, cx| {
            profiles.history.record(&self.profile, visit, cx)
        });
    }

    /// The next address counts afresh, taking over no earlier visit.
    pub(crate) fn forget_counted_address(&mut self) {
        self.suggestions.counting = None;
        self.suggestions.counted = None;
    }

    pub(crate) fn clear_history(&mut self, cx: &mut Context<Self>) {
        self.dismiss_suggestions(cx);
        self.forget_counted_address();
        browser_profiles::global(cx).update(cx, |profiles, cx| {
            profiles
                .history
                .clear(&self.profile, cx)
                .detach_and_log_err(cx)
        });
    }

    pub(crate) fn render_suggestions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.suggestions.listed.is_empty() {
            return None;
        }
        let colors = cx.theme().colors();
        let (hovered, selected) = (colors.element_hover, colors.element_selected);
        let rows = self
            .suggestions
            .listed
            .iter()
            .enumerate()
            .map(|(index, visit)| {
                let title = (!visit.title.is_empty()).then(|| {
                    Label::new(visit.title.replace(['\n', '\r'], " "))
                        .size(LabelSize::Small)
                        .truncate()
                });
                h_flex()
                    .id(("browser-suggestion", index))
                    .debug_selector(move || format!("browser-suggestion-{index}"))
                    .w_full()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .cursor_pointer()
                    .when(self.suggestions.selected == Some(index), |row| {
                        row.bg(selected)
                    })
                    .hover(move |row| row.bg(hovered))
                    // On the press: a click would first take the focus from
                    // the address bar, which closes the list.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.open_suggestion(index, window, cx);
                        }),
                    )
                    .children(title)
                    .child(
                        Label::new(visit.url.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
            })
            .collect::<Vec<_>>();
        let list = v_flex()
            .id("browser-address-suggestions")
            .absolute()
            .top_full()
            .left_0()
            .right_0()
            .mt_1()
            .py_1()
            .overflow_hidden()
            .elevation_2(cx)
            // Keeps the mouse from the page the list is drawn over.
            .occlude()
            .children(rows);
        Some(deferred(list).with_priority(1).into_any_element())
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, time::Duration};

    use browser_data::profiles::ProfileId;
    use gpui::{Entity, Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use zode_actions::browser::ClearBrowsingData;

    use crate::{
        BrowserView,
        browser_view_tests::{add_tab, init_test, test_workspace},
        page_view::{PageEvent, fake::FakePageLog},
    };

    const GUIDE: &str = "https://docs.test/guide";

    fn send(log: &Rc<RefCell<FakePageLog>>, event: PageEvent, cx: &mut VisualTestContext) {
        let events = log.borrow().events.clone().expect("a page was made");
        events.send(event);
        cx.run_until_parked();
    }

    fn settle(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
    }

    /// A tab that has stayed on the guide long enough for it to count.
    async fn visited_tab(
        cx: &mut TestAppContext,
    ) -> (
        Rc<RefCell<FakePageLog>>,
        Entity<BrowserView>,
        &mut VisualTestContext,
    ) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, GUIDE, cx);
        send(&log, PageEvent::TitleChanged("Rust Guide".into()), cx);
        send(&log, PageEvent::LoadFinished, cx);
        settle(cx);
        view.update_in(cx, |view, window, cx| {
            view.navigate("https://other.test/".into(), window, cx)
        });
        cx.run_until_parked();
        (log, view, cx)
    }

    fn type_address(view: &Entity<BrowserView>, text: &str, cx: &mut VisualTestContext) {
        view.update_in(cx, |view, window, cx| {
            window.focus(&view.address_bar.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        view.update_in(cx, |view, window, cx| {
            view.address_bar
                .update(cx, |editor, cx| editor.set_text(text, window, cx));
        });
        cx.run_until_parked();
    }

    fn listed(view: &Entity<BrowserView>, cx: &mut VisualTestContext) -> Vec<String> {
        view.read_with(cx, |view, _| {
            view.suggestions
                .listed
                .iter()
                .map(|visit| visit.url.clone())
                .collect()
        })
    }

    fn url(view: &Entity<BrowserView>, cx: &mut VisualTestContext) -> String {
        view.read_with(cx, |view, _| view.url().to_string())
    }

    #[gpui::test]
    async fn a_suggestion_is_picked_with_the_arrows_and_enter(cx: &mut TestAppContext) {
        let (log, view, cx) = visited_tab(cx).await;
        type_address(&view, "rust", cx);
        assert_eq!(listed(&view, cx), [GUIDE]);

        cx.dispatch_action(zode_actions::editor::MoveDown);
        assert_eq!(
            view.read_with(cx, |view, _| view.suggestions.selected),
            Some(0)
        );
        cx.dispatch_action(zode_actions::editor::MoveDown);
        assert_eq!(
            view.read_with(cx, |view, _| view.suggestions.selected),
            None
        );
        cx.dispatch_action(zode_actions::editor::MoveUp);
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();

        assert_eq!(url(&view, cx), GUIDE);
        assert_eq!(log.borrow().loaded.last().map(String::as_str), Some(GUIDE));
        assert!(listed(&view, cx).is_empty());
    }

    #[gpui::test]
    async fn a_suggestion_is_picked_with_the_mouse(cx: &mut TestAppContext) {
        let (_, view, cx) = visited_tab(cx).await;
        type_address(&view, "guide", cx);
        let row = cx
            .debug_bounds("browser-suggestion-0")
            .expect("the suggestion is drawn");

        cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();

        assert_eq!(url(&view, cx), GUIDE);
    }

    #[gpui::test]
    async fn enter_with_nothing_picked_goes_by_what_was_typed(cx: &mut TestAppContext) {
        let (_, view, cx) = visited_tab(cx).await;
        type_address(&view, "guide", cx);
        assert_eq!(listed(&view, cx), [GUIDE]);

        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();

        assert!(url(&view, cx).contains("q=guide"), "{}", url(&view, cx));
    }

    #[gpui::test]
    async fn escape_closes_the_list_before_it_leaves_the_address_bar(cx: &mut TestAppContext) {
        let (_, view, cx) = visited_tab(cx).await;
        type_address(&view, "guide", cx);
        let typing = |cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| {
                view.address_bar.focus_handle(cx).is_focused(window)
            })
        };

        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
        assert!(listed(&view, cx).is_empty());
        assert!(typing(cx));

        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
        assert!(!typing(cx));
    }

    #[gpui::test]
    async fn cleared_browsing_data_is_not_suggested(cx: &mut TestAppContext) {
        let (_, view, cx) = visited_tab(cx).await;
        view.update_in(cx, |view, window, cx| {
            window.focus(&view.focus_handle(cx), cx)
        });
        cx.run_until_parked();
        cx.dispatch_action(ClearBrowsingData);
        cx.run_until_parked();

        type_address(&view, "guide", cx);

        assert!(listed(&view, cx).is_empty());
    }

    #[gpui::test]
    async fn another_profile_is_suggested_nothing(cx: &mut TestAppContext) {
        let (_, view, cx) = visited_tab(cx).await;
        view.update(cx, |view, _| {
            view.profile = ProfileId::parse("0123456789abcdef").unwrap()
        });

        type_address(&view, "guide", cx);

        assert!(listed(&view, cx).is_empty());
    }

    /// The address and visit count of each page of the profile.
    fn kept(view: &Entity<BrowserView>, cx: &mut VisualTestContext) -> Vec<(String, u32)> {
        type_address(view, "test", cx);
        let mut visits: Vec<_> = view.read_with(cx, |view, _| {
            view.suggestions
                .listed
                .iter()
                .map(|visit| (visit.url.clone(), visit.visits))
                .collect()
        });
        visits.sort();
        view.update(cx, |view, cx| view.dismiss_suggestions(cx));
        visits
    }

    #[gpui::test]
    async fn an_address_changed_without_a_load_updates_the_pages_entry(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://a.test/start", cx);
        send(&log, PageEvent::LoadFinished, cx);
        settle(cx);
        for number in 0..5 {
            let url = format!("https://a.test/{number}");
            send(&log, PageEvent::UrlChanged(url), cx);
            settle(cx);
        }
        assert_eq!(
            kept(&view, cx),
            [
                ("https://a.test/4".to_string(), 1),
                ("https://a.test/start".to_string(), 1),
            ]
        );

        // A page that loads is one of its own.
        send(&log, PageEvent::LoadStarted, cx);
        send(
            &log,
            PageEvent::UrlChanged("https://a.test/next".into()),
            cx,
        );
        settle(cx);
        send(&log, PageEvent::LoadFinished, cx);
        settle(cx);
        send(&log, PageEvent::UrlChanged("https://a.test/4".into()), cx);
        settle(cx);
        assert_eq!(
            kept(&view, cx),
            [
                ("https://a.test/4".to_string(), 2),
                ("https://a.test/next".to_string(), 1),
                ("https://a.test/start".to_string(), 1),
            ]
        );
    }

    #[gpui::test]
    async fn only_the_page_a_tab_stays_on_is_counted_and_a_reload_is_no_visit(
        cx: &mut TestAppContext,
    ) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://a.test/start", cx);
        send(&log, PageEvent::LoadFinished, cx);
        send(&log, PageEvent::UrlChanged("https://a.test/end".into()), cx);
        settle(cx);
        send(&log, PageEvent::LoadStarted, cx);
        send(&log, PageEvent::LoadFinished, cx);
        settle(cx);

        type_address(&view, "a.test", cx);

        let visits = view.read_with(cx, |view, _| {
            view.suggestions
                .listed
                .iter()
                .map(|visit| (visit.url.clone(), visit.visits))
                .collect::<Vec<_>>()
        });
        assert_eq!(visits, [("https://a.test/end".to_string(), 1)]);
    }
}
