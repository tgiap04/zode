//! The right-click menu for rows and columns.

use gpui::{
    AnyElement, Context, DismissEvent, Entity, Focusable as _, Pixels, Point, Subscription, Window,
    anchored, deferred,
};
use i18n::t;
use ui::{ContextMenu, div, prelude::*};
use util::ResultExt as _;

use crate::{
    CsvPreviewView, can_add_column,
    selection::CellPosition,
    table_writes::TableOperation,
    targets::RecordTarget,
    types::{AnyColumn, DisplayRow},
};

pub(crate) struct TableContextMenu {
    /// What the menu was opened on. The table can show a write of its own while it is open, and
    /// takes these along.
    pub target: RecordTarget,
    pub column: Option<AnyColumn>,
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

impl TableOperation {
    fn label(self) -> &'static str {
        match self {
            TableOperation::InsertRowAbove => t("Insert Row Above"),
            TableOperation::InsertRowBelow => t("Insert Row Below"),
            TableOperation::DeleteRow => t("Delete Row"),
            TableOperation::InsertColumnLeft => t("Insert Column Left"),
            TableOperation::InsertColumnRight => t("Insert Column Right"),
            TableOperation::DeleteColumn => t("Delete Column"),
            TableOperation::MoveRowUp => t("Move Row Up"),
            TableOperation::MoveRowDown => t("Move Row Down"),
            TableOperation::MoveColumnLeft => t("Move Column Left"),
            TableOperation::MoveColumnRight => t("Move Column Right"),
        }
    }
}

/// The menu for a header (`row` is `None`), a row number (`column` is `None`) or a cell.
/// `None` entries are separators. `moves` are the moves there is room for.
fn menu_operations(
    row: Option<DisplayRow>,
    column: Option<AnyColumn>,
    column_count: usize,
    moves: &[TableOperation],
) -> Vec<Option<TableOperation>> {
    let offered = move |candidates: [TableOperation; 2]| {
        candidates
            .into_iter()
            .filter(move |operation| moves.contains(operation))
            .map(Some)
    };
    let mut operations = vec![
        Some(TableOperation::InsertRowAbove),
        Some(TableOperation::InsertRowBelow),
    ];
    operations.extend(offered([
        TableOperation::MoveRowUp,
        TableOperation::MoveRowDown,
    ]));
    if row.is_some() {
        operations.push(Some(TableOperation::DeleteRow));
    }
    if column.is_some() {
        operations.push(None);
        operations.extend(offered([
            TableOperation::MoveColumnLeft,
            TableOperation::MoveColumnRight,
        ]));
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
        let record_index = match self.find_record(&aimed.record) {
            Ok(record_index) => record_index,
            Err(failure) => {
                self.report_unwritten(failure, None, cx);
                return;
            }
        };
        let column = column.map(|_| aimed.column);
        let target = aimed.record;

        let moves = [
            TableOperation::MoveRowUp,
            TableOperation::MoveRowDown,
            TableOperation::MoveColumnLeft,
            TableOperation::MoveColumnRight,
        ]
        .into_iter()
        .filter(|operation| {
            let column = column.map_or(0, |column| column.0);
            self.move_destination(*operation, record_index, column)
                .is_some()
        })
        .collect::<Vec<_>>();
        let column_count = self.engine.contents.number_of_cols;
        let operations = menu_operations(row, column, column_count, &moves);
        let view = cx.entity().downgrade();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for operation in operations {
                let Some(operation) = operation else {
                    menu = menu.separator();
                    continue;
                };
                let view = view.clone();
                menu = menu.entry(operation.label(), None, move |window, cx| {
                    view.update(cx, |this, cx| {
                        let Some(context_menu) = this.context_menu.as_ref() else {
                            return;
                        };
                        let (target, column) = (context_menu.target.clone(), context_menu.column);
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
            target,
            column,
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
            menu_operations(row, column, columns, &[]).contains(&Some(operation))
        };

        assert!(offers(row, column, 2, TableOperation::DeleteRow));
        assert!(offers(row, column, 2, TableOperation::DeleteColumn));
        assert!(!offers(None, column, 2, TableOperation::DeleteRow));
        assert!(offers(None, column, 2, TableOperation::InsertColumnRight));
        assert!(!offers(row, None, 2, TableOperation::InsertColumnLeft));
        assert!(!offers(row, column, 1, TableOperation::DeleteColumn));
    }

    #[test]
    fn only_the_moves_there_is_room_for_are_offered() {
        let moves = [TableOperation::MoveRowDown, TableOperation::MoveColumnRight];
        let cell = menu_operations(Some(DisplayRow(0)), Some(AnyColumn(0)), 2, &moves);
        let row_number = menu_operations(Some(DisplayRow(0)), None, 2, &moves);

        assert!(cell.contains(&Some(TableOperation::MoveRowDown)));
        assert!(cell.contains(&Some(TableOperation::MoveColumnRight)));
        assert!(!cell.contains(&Some(TableOperation::MoveRowUp)));
        assert!(!cell.contains(&Some(TableOperation::MoveColumnLeft)));
        assert!(row_number.contains(&Some(TableOperation::MoveRowDown)));
        assert!(!row_number.contains(&Some(TableOperation::MoveColumnRight)));
    }

    #[test]
    fn no_column_is_offered_that_would_not_be_shown() {
        let offered = |column, columns, operation| {
            menu_operations(None, Some(AnyColumn(column)), columns, &[]).contains(&Some(operation))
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
