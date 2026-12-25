use super::*;

const SIZES: RowSizes = RowSizes {
    gap: 10.,
    unit_word: 30.,
    more: 20.,
};

/// A chip 100 wide in full, 80 without its bar and 40 as one percentage.
fn chip(urgent: bool) -> ChipSize {
    ChipSize {
        widths: [100., 80., 40.],
        percentage: [true; 3],
        urgent,
    }
}

/// A chip that shows no percentage: `--`, an alert or today's spend.
fn wordless() -> ChipSize {
    ChipSize {
        percentage: [false; 3],
        ..chip(false)
    }
}

fn fitted(level: ChipWidth, shown: &[usize], folded: &[usize]) -> Fit {
    Fit {
        level,
        shown: shown.to_vec(),
        folded: folded.to_vec(),
    }
}

#[test]
fn a_row_is_its_chips_the_unit_word_and_one_gap_between_each() {
    let chips = [chip(false), chip(false), chip(false)];
    // 3 chips and the unit word: four items, three gaps.
    assert_eq!(row_width(&chips, &SIZES, 0), 360.);
    assert_eq!(row_width(&chips, &SIZES, 1), 300.);
    assert_eq!(row_width(&chips, &SIZES, 2), 180.);
    assert_eq!(row_width(&[wordless(), wordless()], &SIZES, 0), 210.);
    assert_eq!(row_width(&[], &SIZES, 0), 0.);
}

#[test]
fn each_form_is_taken_at_its_exact_width_and_left_one_pixel_short_of_it() {
    let chips = [chip(false), chip(false), chip(false)];
    let all = [0, 1, 2];
    for (room, expected) in [
        (1_000., fitted(ChipWidth::Full, &all, &[])),
        (361., fitted(ChipWidth::Full, &all, &[])),
        (360., fitted(ChipWidth::Full, &all, &[])),
        (359., fitted(ChipWidth::NoBar, &all, &[])),
        (301., fitted(ChipWidth::NoBar, &all, &[])),
        (300., fitted(ChipWidth::NoBar, &all, &[])),
        (299., fitted(ChipWidth::Headline, &all, &[])),
        (181., fitted(ChipWidth::Headline, &all, &[])),
        (180., fitted(ChipWidth::Headline, &all, &[])),
        // One pixel short: a chip and its gap go, and `+N` and its gap come.
        (179., fitted(ChipWidth::Headline, &[0, 1], &[2])),
    ] {
        assert_eq!(fit(&chips, &SIZES, room), expected, "room {room}");
    }
}

#[test]
fn folding_counts_the_pill_and_its_gap_before_it_stops() {
    let chips = [chip(false), chip(false), chip(false)];
    // Without the last chip: unit, two chips and the pill are 160 wide.
    assert_eq!(
        fit(&chips, &SIZES, 160.),
        fitted(ChipWidth::Headline, &[0, 1], &[2])
    );
    assert_eq!(
        fit(&chips, &SIZES, 159.),
        fitted(ChipWidth::Headline, &[0], &[1, 2])
    );
}

#[test]
fn calm_chips_fold_from_the_end_before_any_urgent_one() {
    let chips = [chip(true), chip(false), chip(true), chip(false)];
    for (room, shown, folded) in [
        (229., &[0, 1, 2][..], &[3][..]),
        (160., &[0, 2], &[1, 3]),
        // Then the urgent ones, the last of them first.
        (159., &[0], &[1, 2, 3]),
        (109., &[], &[0, 1, 2, 3]),
    ] {
        assert_eq!(
            fit(&chips, &SIZES, room),
            fitted(ChipWidth::Headline, shown, folded),
            "room {room}"
        );
    }
}

#[test]
fn the_unit_word_is_freed_with_the_last_percentage_chip() {
    // Unit 30, percentage chip 40, wordless chip 40: 130 wide as one row.
    let chips = [wordless(), chip(false)];
    assert_eq!(row_width(&chips, &SIZES, 2), 130.);
    // Folding the percentage chip frees 50 and the unit word's 40: the other
    // chip and the pill, 70 wide, stay.
    assert_eq!(
        fit(&chips, &SIZES, 70.),
        fitted(ChipWidth::Headline, &[0], &[1])
    );
    assert_eq!(
        fit(&chips, &SIZES, 69.),
        fitted(ChipWidth::Headline, &[], &[0, 1])
    );
}

#[test]
fn the_pill_takes_the_width_reserved_for_the_widest_count() {
    let chips = [chip(false), chip(false), chip(false)];
    let wide_pill = RowSizes { more: 21., ..SIZES };
    // A pill one pixel wider folds one more chip at the same room.
    assert_eq!(
        fit(&chips, &wide_pill, 160.),
        fitted(ChipWidth::Headline, &[0], &[1, 2])
    );
}

#[test]
fn with_no_room_every_chip_is_folded_so_the_pill_still_stands_for_them() {
    let chips = [chip(true), chip(false)];
    assert_eq!(
        fit(&chips, &SIZES, 0.),
        fitted(ChipWidth::Headline, &[], &[0, 1])
    );
    assert_eq!(
        fit(&chips, &SIZES, -40.),
        fitted(ChipWidth::Headline, &[], &[0, 1])
    );
    assert_eq!(fit(&[], &SIZES, 0.), fitted(ChipWidth::Full, &[], &[]));
}
