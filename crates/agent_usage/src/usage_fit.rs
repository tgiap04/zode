//! Which form the bar item takes in the room it is given: full chips, chips
//! without bars, one percentage each, and then chips folded into `+N`. Ported
//! from Orca's `status-bar-usage-collapse.ts` (MIT).

use crate::usage_chips::ChipWidth;

/// The forms a row is tried in, roomiest first.
pub(crate) const LEVELS: [ChipWidth; 3] = [ChipWidth::Full, ChipWidth::NoBar, ChipWidth::Headline];

/// What one chip takes in each form, in the order of [`LEVELS`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChipSize {
    pub(crate) widths: [f32; 3],
    /// Whether it shows a percentage there, which the unit word then names.
    pub(crate) percentage: [bool; 3],
    /// Folded only after every calm chip.
    pub(crate) urgent: bool,
}

/// What the row takes besides its chips.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RowSizes {
    pub(crate) gap: f32,
    pub(crate) unit_word: f32,
    /// The `+N` pill, reserved for the widest count.
    pub(crate) more: f32,
}

/// The form chosen, and the chips it keeps and folds, by their place in the
/// list given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fit {
    pub(crate) level: ChipWidth,
    pub(crate) shown: Vec<usize>,
    pub(crate) folded: Vec<usize>,
}

/// The width of a row of `widths`, with the unit word before them where
/// `named` says one of them shows a percentage.
fn spaced(widths: impl Iterator<Item = f32>, named: bool, sizes: &RowSizes) -> f32 {
    let unit_word = named.then_some(sizes.unit_word);
    let (count, total) = widths
        .chain(unit_word)
        .fold((0_u16, 0.), |(count, total), width| {
            (count.saturating_add(1), total + width)
        });
    total + sizes.gap * f32::from(count.saturating_sub(1))
}

/// The width of a row of every chip at `LEVELS[level]`.
pub(crate) fn row_width(chips: &[ChipSize], sizes: &RowSizes, level: usize) -> f32 {
    spaced(
        chips.iter().map(|chip| chip.widths[level]),
        chips.iter().any(|chip| chip.percentage[level]),
        sizes,
    )
}

/// The chips folded out of a row of one percentage each: calm ones from the end
/// of the list backwards, then urgent ones, until what they free holds the
/// overflow and the pill that stands for them.
fn fold(chips: &[ChipSize], sizes: &RowSizes, overflow: f32) -> Vec<bool> {
    const HEADLINE: usize = 2;
    let mut folded = vec![false; chips.len()];
    let needed = overflow + sizes.more + sizes.gap;
    let mut freed = 0.;
    let mut percentages = chips
        .iter()
        .filter(|chip| chip.percentage[HEADLINE])
        .count();
    let from_the_end = |urgent: bool| {
        chips
            .iter()
            .enumerate()
            .rev()
            .filter(move |(_, chip)| chip.urgent == urgent)
    };
    for (index, chip) in from_the_end(false).chain(from_the_end(true)) {
        if freed >= needed {
            break;
        }
        folded[index] = true;
        freed += chip.widths[HEADLINE] + sizes.gap;
        if chip.percentage[HEADLINE] {
            percentages -= 1;
            if percentages == 0 {
                freed += sizes.unit_word + sizes.gap;
            }
        }
    }
    folded
}

/// The roomiest form whose whole row fits in `room`; else one percentage each,
/// with what does not fit folded away.
pub(crate) fn fit(chips: &[ChipSize], sizes: &RowSizes, room: f32) -> Fit {
    let whole = LEVELS
        .iter()
        .enumerate()
        .find(|(level, _)| row_width(chips, sizes, *level) <= room);
    if let Some((_, &level)) = whole {
        return Fit {
            level,
            shown: (0..chips.len()).collect(),
            folded: Vec::new(),
        };
    }
    let folded = fold(chips, sizes, row_width(chips, sizes, 2) - room);
    let (folded, shown) = (0..chips.len()).partition(|index| folded[*index]);
    Fit {
        level: ChipWidth::Headline,
        shown,
        folded,
    }
}

#[cfg(test)]
#[path = "usage_fit_tests.rs"]
mod tests;
