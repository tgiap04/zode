//! The board's columns and the table's row order, worked out from the items,
//! the view and the project's fields. Sorting and grouping every item costs
//! far more than drawing a frame should, so the result is kept until
//! something it depends on changes.
//!
//! Everything that changes `items`, `details` or the picked view calls
//! [`ProjectsSection::layout_changed`]; in tests every read also checks the
//! kept layout against a fresh one, so a missed call fails the test that
//! drew it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{ListAlignment, ListState, px};
use time::{Duration, OffsetDateTime};

use crate::projects::project_filter::{FilterScope, ViewFilter, filtered};
use crate::projects::project_layout::{
    BoardColumn, ColumnKey, board_columns_in_order, sorted_items,
};
use crate::projects::projects_section::ProjectsSection;
use crate::projects::table_groups::{TableLine, table_lines};

struct CachedScope {
    scope: FilterScope,
    valid_until: OffsetDateTime,
}

/// One column's scrolling list of cards.
struct ColumnList {
    state: ListState,
    /// The [`LayoutCache::revision`] the list's item count was set for.
    revision: u64,
}

#[derive(Default)]
pub(super) struct LayoutCache {
    order: RefCell<Option<Rc<Vec<usize>>>>,
    lines: RefCell<Option<Rc<Vec<TableLine>>>>,
    /// The day the kept layout was filtered for: `@today` and `@current`
    /// mean another day after midnight.
    filtered_on: Cell<Option<time::Date>>,
    columns: RefCell<Option<Rc<Vec<BoardColumn>>>>,
    /// The scope the filters were last worked out for, kept until the day
    /// it names ends, so a frame does not ask the system for the time zone.
    scope: RefCell<Option<CachedScope>>,
    /// The terms of the view's filter this app cannot apply, for the view
    /// and filter text they were read from.
    ignored_terms: RefCell<Option<(Option<u64>, String, Rc<Vec<String>>)>>,
    /// Bumped by every [`ProjectsSection::layout_changed`].
    revision: u64,
    column_lists: RefCell<HashMap<ColumnKey, ColumnList>>,
    /// How many times a layout was worked out, for tests.
    pub(super) builds: Cell<usize>,
}

impl LayoutCache {
    /// Another project's columns share nothing with the last one's.
    pub(super) fn forget_column_lists(&mut self) {
        self.column_lists.get_mut().clear();
    }

    fn clear(&mut self) {
        *self.order.get_mut() = None;
        *self.lines.get_mut() = None;
        *self.columns.get_mut() = None;
        *self.ignored_terms.get_mut() = None;
        self.revision += 1;
    }

    #[cfg(test)]
    pub(super) fn column_list_keys(&self) -> Vec<ColumnKey> {
        self.column_lists.borrow().keys().cloned().collect()
    }
}

impl ProjectsSection {
    /// The items, the view or the fields changed: the kept layout is stale.
    pub(super) fn layout_changed(&mut self) {
        self.layout.clear();
    }

    /// The list that draws `key`'s `count` cards, only the ones in view.
    /// Cards differ in height, so the list measures them as they come into
    /// view; when the layout changed the count is set again and what was
    /// measured is dropped, but the place scrolled to is kept.
    pub(super) fn column_list(&self, key: &ColumnKey, count: usize) -> ListState {
        let mut lists = self.layout.column_lists.borrow_mut();
        let revision = self.layout.revision;
        let list = lists.entry(key.clone()).or_insert_with(|| ColumnList {
            state: ListState::new(count, ListAlignment::Top, px(400.)),
            revision,
        });
        if list.revision != revision {
            list.state.splice(0..list.state.item_count(), count);
            list.revision = revision;
        }
        list.state.clone()
    }

    /// Scrolls the column holding `item_id` to show its card.
    pub(super) fn reveal_card(&self, item_id: &str) {
        let Some(columns) = self.columns() else {
            return;
        };
        let lists = self.layout.column_lists.borrow();
        for column in columns.iter() {
            let position = column.items.iter().position(|index| {
                self.items
                    .get(*index)
                    .is_some_and(|item| item.id == item_id)
            });
            if let (Some(position), Some(list)) = (position, lists.get(&column.key)) {
                list.state.scroll_to_reveal_item(position);
                return;
            }
        }
    }

    /// Who is signed in and the day, which `@me` and `@today` stand for.
    pub(crate) fn filter_scope(&self) -> FilterScope {
        let now = OffsetDateTime::now_utc();
        let mut cached = self.layout.scope.borrow_mut();
        if let Some(kept) = cached.as_ref()
            && now < kept.valid_until
            && kept.scope.login == self.context.login.as_ref()
        {
            return kept.scope.clone();
        }
        let scope = FilterScope::now(self.context.login.to_string());
        // The offset is read again within the hour: it can change under a
        // running app, with daylight saving or a trip.
        let an_hour_on = now + Duration::hours(1);
        let valid_until = scope
            .today
            .next_day()
            .map(|day| day.midnight().assume_offset(scope.offset))
            .map_or(an_hour_on, |midnight| midnight.min(an_hour_on));
        *cached = Some(CachedScope {
            scope: scope.clone(),
            valid_until,
        });
        scope
    }

    /// The parts of the view's filter that are not applied, read once per
    /// view and filter text rather than every frame.
    pub(crate) fn ignored_filter_terms(&self) -> Rc<Vec<String>> {
        let (Some(details), Some(view)) = (self.details(), self.view()) else {
            return Rc::default();
        };
        let filter = view.filter.as_deref().unwrap_or_default();
        let mut cached = self.layout.ignored_terms.borrow_mut();
        if let Some((number, text, terms)) = cached.as_ref()
            && *number == Some(view.number)
            && text == filter
        {
            return terms.clone();
        }
        let terms = Rc::new(ViewFilter::parse(filter, details).ignored);
        *cached = Some((Some(view.number), filter.to_string(), terms.clone()));
        terms
    }

    /// Drops a layout filtered on an earlier day.
    pub(super) fn forget_another_days_layout(&self, today: time::Date) {
        if self.layout.filtered_on.replace(Some(today)) != Some(today) {
            *self.layout.order.borrow_mut() = None;
            *self.layout.lines.borrow_mut() = None;
            *self.layout.columns.borrow_mut() = None;
        }
    }

    fn shown_items(&self) -> Option<Vec<usize>> {
        let details = self.details()?;
        let view = self.view();
        Some(filtered(
            view.and_then(|view| view.filter.as_deref()),
            details,
            self.items(),
            sorted_items(view, details, self.items()),
            &self.filter_scope(),
        ))
    }

    /// Indices of the items the view's filter lets by, in the view's order.
    pub(crate) fn sorted_order(&self) -> Option<Rc<Vec<usize>>> {
        self.forget_another_days_layout(self.filter_scope().today);
        let kept = self.layout.order.borrow().clone();
        if let Some(kept) = kept {
            #[cfg(test)]
            assert_eq!(
                Some(&*kept),
                self.shown_items().as_ref(),
                "the layout changed without `layout_changed`"
            );
            return Some(kept);
        }
        self.layout.builds.set(self.layout.builds.get() + 1);
        let order = Rc::new(self.shown_items()?);
        *self.layout.order.borrow_mut() = Some(order.clone());
        Some(order)
    }

    /// The table's lines: the shown items, under a heading per group when
    /// the view groups them.
    pub(crate) fn table_lines(&self) -> Option<Rc<Vec<TableLine>>> {
        let order = self.sorted_order()?;
        let details = self.details()?;
        let kept = self.layout.lines.borrow().clone();
        if let Some(kept) = kept {
            #[cfg(test)]
            assert_eq!(
                *kept,
                table_lines(self.view(), details, self.items(), &order),
                "the layout changed without `layout_changed`"
            );
            return Some(kept);
        }
        let lines = Rc::new(table_lines(self.view(), details, self.items(), &order));
        *self.layout.lines.borrow_mut() = Some(lines.clone());
        Some(lines)
    }

    /// The board's columns, items in the view's order.
    pub(crate) fn columns(&self) -> Option<Rc<Vec<BoardColumn>>> {
        let details = self.details()?;
        self.forget_another_days_layout(self.filter_scope().today);
        let kept = self.layout.columns.borrow().clone();
        if let Some(kept) = kept {
            #[cfg(test)]
            assert_eq!(
                *kept,
                board_columns_in_order(
                    self.view(),
                    details,
                    self.items(),
                    self.shown_items().unwrap_or_default()
                ),
                "the layout changed without `layout_changed`"
            );
            return Some(kept);
        }
        let order = self.sorted_order()?;
        self.layout.builds.set(self.layout.builds.get() + 1);
        let columns = Rc::new(board_columns_in_order(
            self.view(),
            details,
            self.items(),
            order.to_vec(),
        ));
        // Lists of columns the view no longer has would stay for good.
        self.layout
            .column_lists
            .borrow_mut()
            .retain(|key, _| columns.iter().any(|column| &column.key == key));
        *self.layout.columns.borrow_mut() = Some(columns.clone());
        Some(columns)
    }
}
