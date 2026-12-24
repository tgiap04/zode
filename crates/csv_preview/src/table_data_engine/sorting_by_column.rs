use ui::table_row::TableRow;

use crate::{
    table_data_engine::comparing_values::SortKey,
    types::{AnyColumn, DataRow, TableCell},
};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum SortDirection {
    Asc,
    Desc,
}

/// Config or currently active sorting
#[derive(Debug, Clone, Copy)]
pub struct AppliedSorting {
    /// 0-based column index
    pub col_idx: AnyColumn,
    /// Direction of sorting (asc/desc)
    pub direction: SortDirection,
}

pub fn sort_data_rows(
    content_rows: &[TableRow<TableCell>],
    data_row_ids: Vec<DataRow>,
    sorting: AppliedSorting,
) -> Vec<DataRow> {
    let mut keyed_rows = data_row_ids
        .into_iter()
        .map(|data_row| {
            let value = content_rows
                .get(*data_row)
                .and_then(|row| row.get(sorting.col_idx))
                .and_then(|cell| cell.display_value())
                .map_or("", |value| value.as_str());
            (SortKey::of(value), data_row)
        })
        .collect::<Vec<_>>();

    keyed_rows.sort_by(|(first, _), (second, _)| {
        let ordering = first.compare(second);
        match sorting.direction {
            SortDirection::Asc => ordering,
            SortDirection::Desc => ordering.reverse(),
        }
    });

    keyed_rows
        .into_iter()
        .map(|(_, data_row)| data_row)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The column as it sorts ascending from the order it is given in.
    fn sorted(values: &[String]) -> Vec<String> {
        let rows = values
            .iter()
            .map(|value| {
                let cell = TableCell::Real {
                    cached_value: value.clone().into(),
                };
                TableRow::from_vec(vec![cell], 1)
            })
            .collect::<Vec<_>>();
        let sorting = AppliedSorting {
            col_idx: AnyColumn(0),
            direction: SortDirection::Asc,
        };
        sort_data_rows(&rows, (0..rows.len()).map(DataRow).collect(), sorting)
            .into_iter()
            .filter_map(|data_row| values.get(*data_row).cloned())
            .collect()
    }

    #[test]
    fn a_digit_run_of_any_length_sorts_by_its_value() {
        let (small, large) = ("x9".to_string(), "x10".to_string());
        let huge = format!("x{}", "5".repeat(40));
        let expected = [small.clone(), large.clone(), huge.clone()];

        for values in [
            [&small, &large, &huge],
            [&small, &huge, &large],
            [&large, &small, &huge],
            [&large, &huge, &small],
            [&huge, &small, &large],
            [&huge, &large, &small],
        ] {
            assert_eq!(sorted(&values.map(String::clone)), expected, "{values:?}");
        }
    }
}
