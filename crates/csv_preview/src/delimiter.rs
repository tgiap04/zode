/// How much of a file is read to guess its delimiter.
use i18n::t;
const SAMPLE_BYTES: usize = 64 * 1024;
const SAMPLE_RECORDS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Delimiter {
    #[default]
    Comma,
    Semicolon,
    Tab,
    Pipe,
}

impl Delimiter {
    pub(crate) const PICKABLE: [Delimiter; 4] = [
        Delimiter::Comma,
        Delimiter::Semicolon,
        Delimiter::Tab,
        Delimiter::Pipe,
    ];
    /// Those a file is checked for. A pipe is common in ordinary text, so it is only ever
    /// picked by hand.
    const ALL: [Delimiter; 3] = [Delimiter::Comma, Delimiter::Semicolon, Delimiter::Tab];

    pub(crate) fn as_char(self) -> char {
        match self {
            Delimiter::Comma => ',',
            Delimiter::Semicolon => ';',
            Delimiter::Tab => '\t',
            Delimiter::Pipe => '|',
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Delimiter::Comma => t("Comma"),
            Delimiter::Semicolon => t("Semicolon"),
            Delimiter::Tab => t("Tab"),
            Delimiter::Pipe => t("Pipe"),
        }
    }

    pub(crate) fn is_candidate(character: char) -> bool {
        Self::ALL
            .iter()
            .any(|delimiter| delimiter.as_char() == character)
    }
}

pub(crate) fn is_tsv(extension: Option<&str>) -> bool {
    extension.is_some_and(|extension| extension.eq_ignore_ascii_case("tsv"))
}

/// A `.tsv` file is always tab. Otherwise the candidate that splits the first records into the
/// same number of columns wins, then the one that appears most; a tie or no evidence is comma.
pub(crate) fn detect_delimiter(text: &str, extension: Option<&str>) -> Delimiter {
    if is_tsv(extension) {
        return Delimiter::Tab;
    }

    let records = count_delimiters(text);
    let score = |candidate: usize| {
        let counts = records
            .iter()
            .map(|record| record.get(candidate).copied().unwrap_or(0));
        let first = counts.clone().next().unwrap_or(0);
        let is_consistent = first > 0 && counts.clone().all(|count| count == first);
        (is_consistent, counts.sum::<usize>())
    };
    let scores: [(bool, usize); 3] = std::array::from_fn(score);
    let best = scores.iter().copied().max().unwrap_or_default();

    let mut winners = Delimiter::ALL
        .into_iter()
        .zip(scores)
        .filter(|(_, score)| *score == best);
    match (winners.next(), winners.next()) {
        (Some((delimiter, _)), None) => delimiter,
        _ => Delimiter::Comma,
    }
}

/// How often each of [`Delimiter::ALL`] appears outside quotes, in each of the first records.
fn count_delimiters(text: &str) -> Vec<[usize; 3]> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut sample_end = text.len().min(SAMPLE_BYTES);
    while !text.is_char_boundary(sample_end) {
        sample_end -= 1;
    }
    let is_cut = sample_end < text.len();

    let mut records = Vec::with_capacity(SAMPLE_RECORDS);
    let mut counts = [0; 3];
    let mut has_content = false;
    let mut at_field_start = true;
    let mut in_quotes = false;
    let mut characters = text.get(..sample_end).unwrap_or("").chars().peekable();

    while let Some(character) = characters.next() {
        if records.len() == SAMPLE_RECORDS {
            return records;
        }
        if in_quotes {
            if character == '"' && characters.next_if_eq(&'"').is_none() {
                in_quotes = false;
            }
            continue;
        }

        let candidate = Delimiter::ALL
            .iter()
            .position(|delimiter| delimiter.as_char() == character);
        if let Some(count) = candidate.and_then(|candidate| counts.get_mut(candidate)) {
            *count += 1;
            has_content = true;
            at_field_start = true;
        } else if character == '"' && at_field_start {
            in_quotes = true;
            has_content = true;
            at_field_start = false;
        } else if character == '\n' || character == '\r' {
            if has_content {
                records.push(counts);
            }
            counts = [0; 3];
            has_content = false;
            at_field_start = true;
        } else if !character.is_whitespace() {
            has_content = true;
            at_field_start = false;
        }
    }

    // The tail of a cut sample is only part of a record.
    if has_content && records.len() < SAMPLE_RECORDS && (!is_cut || records.is_empty()) {
        records.push(counts);
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(text: &str) -> Delimiter {
        detect_delimiter(text, Some("csv"))
    }

    #[test]
    fn tsv_is_always_tab() {
        assert_eq!(
            detect_delimiter("a,b,c\n1,2,3", Some("tsv")),
            Delimiter::Tab
        );
        assert_eq!(detect_delimiter("", Some("TSV")), Delimiter::Tab);
    }

    #[test]
    fn semicolon_and_tab_separated_csv_files_are_recognised() {
        assert_eq!(detect("name;age\nann;30\nbob;41"), Delimiter::Semicolon);
        assert_eq!(detect("name\tage\nann\t30"), Delimiter::Tab);
        assert_eq!(detect("name,age\nann,30"), Delimiter::Comma);
    }

    #[test]
    fn delimiters_inside_quotes_are_not_counted() {
        assert_eq!(
            detect("name;note\n\"a,b,c,d\";\"e,f,g,h\""),
            Delimiter::Semicolon
        );
    }

    #[test]
    fn decimal_commas_do_not_outvote_consistent_semicolons() {
        assert_eq!(
            detect("name;price;tax\na;1,25;0,10\nb;2,50;0,20\nc;3,75;0,30"),
            Delimiter::Semicolon
        );
    }

    #[test]
    fn a_list_in_one_column_does_not_outvote_the_commas() {
        assert_eq!(detect("id,tags\n1,a;b;c;d\n2,e"), Delimiter::Comma);
    }

    #[test]
    fn a_tie_or_no_evidence_is_comma() {
        assert_eq!(detect("a;b\tc"), Delimiter::Comma);
        assert_eq!(detect("a,b;c"), Delimiter::Comma);
        assert_eq!(detect("name\nann"), Delimiter::Comma);
        assert_eq!(detect(""), Delimiter::Comma);
    }

    #[test]
    fn only_the_first_records_are_read() {
        let mut text = "a;b\n".repeat(SAMPLE_RECORDS);
        text.push_str(&"1,2,3,4,5\n".repeat(50));
        assert_eq!(detect(&text), Delimiter::Semicolon);
    }

    #[test]
    fn a_long_multibyte_file_is_cut_on_a_character_boundary() {
        let text = format!("a;b\n{}", "é".repeat(SAMPLE_BYTES));
        assert_eq!(detect(&text), Delimiter::Semicolon);
    }
}
