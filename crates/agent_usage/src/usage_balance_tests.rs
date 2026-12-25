use serde_json::json;

use super::*;

fn usd(minor: i64, exponent: u8) -> Money {
    Money {
        minor,
        exponent,
        currency: "USD".into(),
    }
}

#[test]
fn an_exponent_is_two_unless_the_reply_names_a_real_one() {
    for (value, expected) in [
        (None, Some(2)),
        (Some(json!(null)), Some(2)),
        (Some(json!("3")), Some(2)),
        (Some(json!(0)), Some(0)),
        (Some(json!(3)), Some(3)),
        (Some(json!(6)), Some(6)),
        (Some(json!(7)), None),
        (Some(json!(-1)), None),
        (Some(json!(2.5)), None),
    ] {
        assert_eq!(exponent(value.as_ref()), expected, "{value:?}");
    }
}

#[test]
fn a_count_of_minor_units_keeps_its_fraction_in_its_exponent() {
    for (value, exponent, expected) in [
        (json!(420), 2, Some((420, 2))),
        (json!(0), 2, Some((0, 2))),
        (json!(-5), 2, Some((-5, 2))),
        (json!(420.0), 2, Some((420, 2))),
        (json!(420.5), 2, Some((4205, 3))),
        (json!(-420.5), 2, Some((-4205, 3))),
        (json!(4.2), 0, Some((42, 1))),
        (json!(1e3), 0, Some((1000, 0))),
        (json!(0.123_456_7), 0, Some((123_457, 6))),
        // No room for a fraction past millionths.
        (json!(4.5), 6, Some((5, 6))),
        (json!(i64::MAX), 2, Some((i64::MAX, 2))),
        (json!(u64::MAX), 2, None),
        (json!(1e300), 2, None),
        (json!("420"), 2, None),
        (json!(null), 2, None),
        (json!({}), 2, None),
    ] {
        assert_eq!(
            minor_units(&value, exponent),
            expected,
            "{value} {exponent}"
        );
    }
}

#[test]
fn a_power_of_ten_is_written_out() {
    for (text, expected) in [
        ("12.50", Some("12.50")),
        ("lots", Some("lots")),
        ("1e3", Some("1000")),
        ("1.5E+2", Some("150")),
        ("-1.25e1", Some("-12.5")),
        ("1e-6", Some("0.000001")),
        ("2.5e-1", Some("0.25")),
        ("1e31", None),
        ("1e-31", None),
        ("e3", None),
        ("1ee3", None),
        ("1.x e3", None),
    ] {
        assert_eq!(written_out(text).as_deref(), expected, "{text}");
    }
}

#[test]
fn an_amount_in_whole_units_is_read_from_its_digits() {
    for (value, exponent, expected) in [
        (json!(12.5), 2, Some(1250)),
        (json!(0.29), 2, Some(29)),
        (json!(1.005), 2, Some(101)),
        (json!(12), 2, Some(1200)),
        (json!(12.5), 0, Some(13)),
        (json!(0), 2, Some(0)),
        (json!(-4.2), 2, Some(-420)),
        (json!(1e30), 2, None),
        (json!(i64::MAX), 2, None),
        (json!("12.5"), 2, None),
        (json!(null), 2, None),
    ] {
        assert_eq!(whole_units(&value, exponent), expected, "{value}");
    }
}

#[test]
fn another_exponent_rounds_half_away_from_zero() {
    for (minor, from, to, expected) in [
        (420, 2, 2, 420),
        (420, 2, 3, 4200),
        (5, 0, 2, 500),
        (4205, 3, 2, 421),
        (4204, 3, 2, 420),
        (-4205, 3, 2, -421),
        (i64::MAX, 0, 6, i64::MAX as i128 * 1_000_000),
    ] {
        assert_eq!(rescale(minor, from, to), expected, "{minor} {from} {to}");
    }
}

#[test]
fn a_percentage_of_a_limit_is_clamped_and_a_limit_of_nothing_has_none() {
    for (spent, limit, expected) in [
        (usd(0, 2), usd(5000, 2), Some(0)),
        (usd(1250, 2), usd(5000, 2), Some(25)),
        (usd(5000, 2), usd(5000, 2), Some(100)),
        (usd(9000, 2), usd(5000, 2), Some(100)),
        (usd(-10, 2), usd(5000, 2), Some(0)),
        (usd(125, 0), usd(50000, 2), Some(25)),
        (usd(1, 2), usd(200, 2), Some(1)),
        (usd(i64::MAX, 0), usd(i64::MAX, 6), Some(100)),
        (usd(i64::MAX, 6), usd(i64::MAX, 0), Some(0)),
        (usd(100, 2), usd(0, 2), None),
        (usd(100, 2), usd(-5, 2), None),
    ] {
        assert_eq!(percent_of(&spent, &limit), expected, "{spent:?} {limit:?}");
    }
}
