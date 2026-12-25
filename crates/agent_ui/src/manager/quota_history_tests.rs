use super::*;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 24 * 60 * 60;
/// Fourteen units a day wide and a hundred high, so that a day is 10 across and
/// a per cent is 1 down.
const WIDTH: f32 = 140.;
const HEIGHT: f32 = 100.;

fn point(days_ago: i64, used: u8, resets_in_days: Option<i64>) -> ReadingPoint {
    ReadingPoint(
        NOW - days_ago * DAY,
        used,
        resets_in_days.map(|days| NOW + days * DAY),
    )
}

#[test]
fn a_line_holds_each_value_until_the_next_one_or_the_reset() {
    type Stretches = Vec<Vec<(f32, f32)>>;
    let cases: [(&str, Vec<ReadingPoint>, Stretches); 7] = [
        ("nothing", vec![], vec![]),
        (
            "one point holds to now",
            vec![point(7, 40, Some(1))],
            vec![vec![(70., 60.), (140., 60.)]],
        ),
        (
            "a point read now is still seen",
            vec![point(0, 40, None)],
            vec![vec![(138., 60.), (140., 60.)]],
        ),
        (
            "flat",
            vec![point(14, 40, None), point(7, 40, None)],
            vec![vec![(0., 60.), (70., 60.), (70., 60.), (140., 60.)]],
        ),
        (
            "empty and full",
            vec![point(10, 0, None), point(5, 100, None)],
            vec![vec![(40., 100.), (90., 100.), (90., 0.), (140., 0.)]],
        ),
        (
            "a reset before the next reading leaves a gap",
            vec![point(10, 80, Some(-8)), point(5, 10, None)],
            vec![vec![(40., 20.), (60., 20.)], vec![(90., 90.), (140., 90.)]],
        ),
        (
            "a reset before now ends the line",
            vec![point(10, 80, Some(-3))],
            vec![vec![(40., 20.), (110., 20.)]],
        ),
    ];
    for (name, points, expected) in cases {
        assert_eq!(stretches(&points, NOW, WIDTH, HEIGHT), expected, "{name}");
    }
}

fn series(agent: &str, host: Option<&str>, account: &str, label: &str, tag: &str) -> ReadingSeries {
    ReadingSeries {
        agent: agent.to_string().into(),
        host: host.map(|host| host.to_string().into()),
        account: Some(label.to_string().into()),
        account_key: account.to_string().into(),
        window: tag.to_string().into(),
        points: vec![point(1, 10, None)],
    }
}

#[test]
fn each_account_of_each_host_has_a_chart_and_each_window_a_line() {
    let charts = charts(vec![
        series("Claude", None, "a", "System default", "5h"),
        series("Claude", None, "a", "System default", "wk"),
        series("Claude", None, "b", "work", "5h"),
        series("Claude", Some("box"), "default", "System default", "5h"),
        series("Cursor", None, "default", "System default", "pr"),
    ]);
    let seen: Vec<(String, Vec<String>)> = charts
        .iter()
        .map(|chart| {
            (
                chart.title.to_string(),
                chart
                    .lines
                    .iter()
                    .map(|line| line.tag.to_string())
                    .collect(),
            )
        })
        .collect();
    let tags = |tags: &[&str]| tags.iter().map(|tag| tag.to_string()).collect::<Vec<_>>();
    assert_eq!(
        seen,
        [
            ("Claude · System default".to_string(), tags(&["5h", "wk"])),
            ("Claude · work".to_string(), tags(&["5h"])),
            ("Claude · box".to_string(), tags(&["5h"])),
            ("Cursor".to_string(), tags(&["pr"])),
        ]
    );
}

/// The line has ended by then, and nothing is known of what came after.
#[test]
fn the_legend_gives_no_figure_once_its_window_has_reset() {
    let line = |points| Line {
        tag: "5h".into(),
        points,
    };
    for (points, expected) in [
        (vec![], None),
        (vec![point(1, 80, None)], Some("80% used")),
        (vec![point(1, 80, Some(1))], Some("80% used")),
        (vec![point(1, 80, Some(0))], None),
        (vec![point(9, 100, Some(-4))], None),
        (
            vec![point(9, 100, Some(-4)), point(1, 5, Some(4))],
            Some("5% used"),
        ),
    ] {
        assert_eq!(last_value(&line(points), NOW).as_deref(), expected);
    }
}
