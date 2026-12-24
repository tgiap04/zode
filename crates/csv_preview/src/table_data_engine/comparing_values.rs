//! The order of two values of a column. It has to be a total one: a sort given anything else
//! leaves rows out of order, and may panic.

use std::{borrow::Cow, cmp::Ordering};

/// What a value counts as when sorting: empty values first, then numbers, then text.
pub(crate) enum SortKey<'a> {
    Empty,
    Number {
        /// The nearest floating point number, which orders all numbers but the ones it cannot
        /// tell apart.
        rounded: f64,
        /// The digits of the whole number, without sign or leading zeros, which order those.
        digits: Cow<'a, str>,
    },
    Text(&'a str),
}

impl<'a> SortKey<'a> {
    pub(crate) fn of(value: &'a str) -> Self {
        if value.is_empty() {
            return SortKey::Empty;
        }
        let trimmed = value.trim();
        let Ok(rounded) = trimmed.parse::<f64>() else {
            return SortKey::Text(value);
        };
        let unsigned = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
        if unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
            return SortKey::Number {
                rounded,
                digits: Cow::Borrowed(unsigned.trim_start_matches('0')),
            };
        }
        // "nan" and "inf" parse too, and are words in a table.
        if !rounded.is_finite() {
            return SortKey::Text(value);
        }
        // A fraction is never what a whole number rounds to, so it needs no digits.
        let digits = if rounded.fract() == 0.0 {
            Cow::Owned(
                format!("{:.0}", rounded.abs())
                    .trim_start_matches('0')
                    .to_string(),
            )
        } else {
            Cow::Borrowed("")
        };
        SortKey::Number { rounded, digits }
    }

    pub(crate) fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (SortKey::Empty, SortKey::Empty) => Ordering::Equal,
            (SortKey::Empty, _) => Ordering::Less,
            (_, SortKey::Empty) => Ordering::Greater,
            (
                SortKey::Number { rounded, digits },
                SortKey::Number {
                    rounded: other_rounded,
                    digits: other_digits,
                },
            ) => rounded
                .partial_cmp(other_rounded)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    let magnitude = compare_digits(digits, other_digits);
                    if *rounded < 0.0 {
                        magnitude.reverse()
                    } else {
                        magnitude
                    }
                }),
            (SortKey::Number { .. }, SortKey::Text(_)) => Ordering::Less,
            (SortKey::Text(_), SortKey::Number { .. }) => Ordering::Greater,
            (SortKey::Text(first), SortKey::Text(second)) => compare_text(first, second),
        }
    }
}

/// Whole numbers written in digits, however long: none is parsed into a type it could overflow.
fn compare_digits(first: &str, second: &str) -> Ordering {
    let first = first.trim_start_matches('0');
    let second = second.trim_start_matches('0');
    first
        .len()
        .cmp(&second.len())
        .then_with(|| first.cmp(second))
}

/// The digits `text` starts with, and what follows them.
fn split_digits(text: &str) -> (&str, &str) {
    let rest = text.trim_start_matches(|character: char| character.is_ascii_digit());
    text.split_at(text.len() - rest.len())
}

/// Natural order: letters whatever their case, and each run of digits as the number it is.
fn compare_text(first: &str, second: &str) -> Ordering {
    let (mut first_rest, mut second_rest) = (first, second);
    loop {
        let mut first_characters = first_rest.chars();
        let mut second_characters = second_rest.chars();
        let (first_character, second_character) =
            match (first_characters.next(), second_characters.next()) {
                (Some(first_character), Some(second_character)) => {
                    (first_character, second_character)
                }
                (Some(_), None) => return Ordering::Greater,
                (None, Some(_)) => return Ordering::Less,
                // Alike but for case or leading zeros: lower case comes first.
                (None, None) => return second.cmp(first),
            };
        let ordering = if first_character.is_ascii_digit() && second_character.is_ascii_digit() {
            let (first_digits, after_first) = split_digits(first_rest);
            let (second_digits, after_second) = split_digits(second_rest);
            (first_rest, second_rest) = (after_first, after_second);
            compare_digits(first_digits, second_digits)
        } else {
            (first_rest, second_rest) = (first_characters.as_str(), second_characters.as_str());
            first_character
                .to_ascii_lowercase()
                .cmp(&second_character.to_ascii_lowercase())
        };
        if ordering.is_ne() {
            return ordering;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(first: &str, second: &str) -> Ordering {
        SortKey::of(first).compare(&SortKey::of(second))
    }

    /// A sort by a comparison that is not a total order gives a wrong order, and may panic.
    #[test]
    fn values_of_every_shape_are_in_one_total_order() {
        const PIECES: [&str; 18] = [
            "x",
            "X",
            "é",
            " ",
            "-",
            ".",
            "e",
            "0",
            "00",
            "5",
            "9",
            "10",
            "nan",
            "inf",
            "9007199254740992",
            "9007199254740993",
            "1234567890123456789012345678901234567890",
            "+",
        ];
        // A multiplicative generator, so that a failure comes back on the next run.
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut below = |bound: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % bound
        };
        let values = (0..400)
            .map(|_| {
                (0..below(4))
                    .filter_map(|_| PIECES.get(below(PIECES.len())).copied())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let orderings = values
            .iter()
            .map(|first| {
                values
                    .iter()
                    .map(|second| order(first, second))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();

        for (row, value) in orderings.iter().zip(&values) {
            for (column, (ordering, other)) in row.iter().zip(&values).enumerate() {
                let back = orderings.get(column).and_then(|row| {
                    let index = values.iter().position(|candidate| candidate == value)?;
                    row.get(index)
                });
                assert_eq!(back, Some(&ordering.reverse()), "{value:?} {other:?}");
            }
        }
        for (first_row, first) in orderings.iter().zip(&values) {
            for ((first_to_second, second_row), second) in
                first_row.iter().zip(&orderings).zip(&values)
            {
                if first_to_second.is_gt() {
                    continue;
                }
                for ((first_to_third, second_to_third), third) in
                    first_row.iter().zip(second_row).zip(&values)
                {
                    if second_to_third.is_gt() {
                        continue;
                    }
                    let expected = if first_to_second.is_eq() {
                        *second_to_third
                    } else {
                        Ordering::Less
                    };
                    assert_eq!(*first_to_third, expected, "{first:?} {second:?} {third:?}");
                }
            }
        }
    }
}
