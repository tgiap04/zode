//! The right-click menu for rows and columns.

use gpui::{
    AnyElement, Context, DismissEvent, Entity, Focusable as _, Pixels, Point, Subscription, Window,
    anchored, deferred,
};
use ui::{ContextMenu, div, prelude::*};
use util::ResultExt as _;

use crate::{
    CsvPreviewView, can_add_column,
    selection::CellPosition,
    table_writes::TableOperation,
    types::{AnyColumn, DisplayRow},
};

pub(crate) struct TableContextMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

impl TableOperation {
    fn label(self) -> &'static str {
        match self {
            TableOperation::InsertRowAbove => "Insert Row Above",
            TableOperation::InsertRowBelow => "Insert Row Below",
            TableOperation::DeleteRow => "Delete Row",
            TableOperation::InsertColumnLeft => "Insert Column Left",
            TableOperation::InsertColumnRight => "Insert Column Right",
            TableOperation::DeleteColumn => "Delete Column",
        }
    }
}

/// The menu for a header (`row` is `None`), a row number (`column` is `None`) or a cell.
/// `None` entries are separators.
fn menu_operations(
    row: Option<DisplayRow>,
    column: Option<AnyColumn>,
    column_count: usize,
) -> Vec<Option<TableOperation>> {
    let mut operations = vec![
        Some(TableOperation::InsertRowAbove),
        Some(TableOperation::InsertRowBelow),
    ];
    if row.is_some() {
        operations.push(Some(TableOperation::DeleteRow));
    }
    if column.is_some() {
        operations.push(None);
        if can_add_column(column_count) {
            operations.extend([
                Some(TableOperation::InsertColumnLeft),
                Some(TableOperation::InsertColumnRight),
            ]);
        }
        if column_count > 1 {
            operations.push(Some(TableOperation::DeleteColumn));
        }
    }
    operations
}

impl CsvPreviewView {
    pub(crate) fn deploy_context_menu(
        &mut self,
        position: Point<Pixels>,
        row: Option<DisplayRow>,
        column: Option<AnyColumn>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Taken from what is on screen, before anything here reads the buffer again. A row number
        // stands for its row, whichever the column.
        self.take_aim(CellPosition::new(row, column.unwrap_or(AnyColumn(0))));
        self.commit_edit(window, cx);
        if column.is_some()
            && let Some(cell) = self.aimed_cell()
        {
            self.select_cell(cell, window, cx);
        }
        if !self.is_writable(cx) {
            return;
        }
        let Some(aimed) = self.resolve_aim(cx) else {
            return;
        };
        if let Err(failure) = self.find_record(&aimed.record) {
            self.report_unwritten(failure, None, cx);
            return;
        }
        let column = column.map(|_| aimed.column);
        let target = aimed.record;

        let operations = menu_operations(row, column, self.engine.contents.number_of_cols);
        let view = cx.entity().downgrade();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for operation in operations {
                let Some(operation) = operation else {
                    menu = menu.separator();
                    continue;
                };
                let view = view.clone();
                let target = target.clone();
                menu = menu.entry(operation.label(), None, move |window, cx| {
                    view.update(cx, |this, cx| {
                        this.perform(operation, &target, column, window, cx);
                    })
                    .log_err();
                });
            }
            menu
        });

        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    window.focus(&this.focus_handle, cx);
                }
                this.context_menu = None;
                cx.notify();
            });
        self.context_menu = Some(TableContextMenu {
            menu,
            position,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub(crate) fn render_context_menu(&self) -> Option<AnyElement> {
        let context_menu = self.context_menu.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(context_menu.position)
                    .anchor(gpui::Anchor::TopLeft)
                    .child(
                        div()
                            .debug_selector(|| "csv-context-menu".into())
                            .child(context_menu.menu.clone()),
                    ),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_place_offers_what_applies_to_it() {
        let row = Some(DisplayRow(0));
        let column = Some(AnyColumn(0));
        let offers = |row, column, columns, operation| {
            menu_operations(row, column, columns).contains(&Some(operation))
        };

        assert!(offers(row, column, 2, TableOperation::DeleteRow));
        assert!(offers(row, column, 2, TableOperation::DeleteColumn));
        assert!(!offers(None, column, 2, TableOperation::DeleteRow));
        assert!(offers(None, column, 2, TableOperation::InsertColumnRight));
        assert!(!offers(row, None, 2, TableOperation::InsertColumnLeft));
        assert!(!offers(row, column, 1, TableOperation::DeleteColumn));
    }

    #[test]
    fn no_column_is_offered_that_would_not_be_shown() {
        let offered = |column, columns, operation| {
            menu_operations(None, Some(AnyColumn(column)), columns).contains(&Some(operation))
        };

        for operation in [
            TableOperation::InsertColumnLeft,
            TableOperation::InsertColumnRight,
        ] {
            assert!(offered(498, 499, operation));
            for columns in [500, 520] {
                assert!(!offered(0, columns, operation), "{columns} columns");
                assert!(!offered(499, columns, operation), "{columns} columns");
            }
        }
        assert!(offered(499, 520, TableOperation::DeleteColumn));
    }
}
