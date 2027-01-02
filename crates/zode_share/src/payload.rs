//! What a shared query result holds, as the web viewer reads it.

use std::borrow::Cow;

use serde::Serialize;
use zeroize::Zeroizing;

use crate::{ShareError, check_size, unencodable};

/// The most rows one link carries, on every plan: more than this and the
/// viewer's page stops responding. It is not a plan limit, which only the
/// server can hold.
pub const MAX_QUERY_ROWS: usize = 10_000;

/// The most bytes of one cell's text before it is cut.
pub const MAX_CELL_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QueryColumn {
    pub name: String,
    /// The engine's own name for the type; may be empty.
    #[serde(rename = "type")]
    pub type_name: String,
}

/// A query result ready to be shared, short of the statement. Every cell is
/// text or null: a number keeps the digits the driver gave.
pub struct QueryPayload {
    columns: Vec<QueryColumn>,
    rows: Vec<Vec<Option<String>>>,
    ran_at: String,
    /// The reader sees fewer rows than the result had.
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Encoded<'a> {
    v: u8,
    columns: &'a [QueryColumn],
    rows: &'a [Vec<Option<String>>],
    #[serde(skip_serializing_if = "Option::is_none")]
    sql: Option<&'a str>,
    ran_at: &'a str,
    truncated: bool,
}

impl QueryPayload {
    /// Copies at most [`MAX_QUERY_ROWS`] rows, cutting long cells as it goes,
    /// and gives up once what it holds is already more than a link can carry.
    /// `truncated` says the rows handed in were already not all of them.
    pub fn new<'a>(
        columns: Vec<QueryColumn>,
        rows: impl IntoIterator<Item = Vec<Option<Cow<'a, str>>>>,
        ran_at: String,
        truncated: bool,
    ) -> Result<Self, ShareError> {
        let mut rows = rows.into_iter();
        let mut kept = Vec::new();
        let mut text_bytes = 0;
        for row in rows.by_ref().take(MAX_QUERY_ROWS) {
            let row: Vec<Option<String>> = row
                .into_iter()
                .map(|cell| cell.map(cut_long_cell))
                .collect();
            text_bytes += row.iter().flatten().map(String::len).sum::<usize>();
            // JSON only adds to the text, so there is no point in going on.
            check_size(text_bytes)?;
            kept.push(row);
        }
        let truncated = truncated || rows.next().is_some();
        Ok(Self {
            columns,
            rows: kept,
            ran_at,
            truncated,
        })
    }

    /// The JSON that is encrypted.
    pub fn encode(&self, sql: Option<&str>) -> Result<Zeroizing<Vec<u8>>, ShareError> {
        let encoded = Encoded {
            v: 1,
            columns: &self.columns,
            rows: &self.rows,
            sql,
            ran_at: &self.ran_at,
            truncated: self.truncated,
        };
        // Measured first: a buffer that grows leaves copies of the rows behind
        // where nothing wipes them.
        let mut length = ByteCount(0);
        serde_json::to_writer(&mut length, &encoded).map_err(|_| unencodable())?;
        check_size(length.0)?;
        let mut json = Zeroizing::new(Vec::with_capacity(length.0));
        serde_json::to_writer(&mut *json, &encoded).map_err(|_| unencodable())?;
        Ok(json)
    }
}

/// A writer that only counts.
struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Copies only what is kept, however long the cell is.
fn cut_long_cell(text: Cow<'_, str>) -> String {
    let size = text.len();
    if size <= MAX_CELL_BYTES {
        return text.into_owned();
    }
    let mut end = MAX_CELL_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = text.get(..end).unwrap_or_default().to_string();
    cut.push_str(&format!("… [cut, {size} bytes]"));
    cut
}

/// What stands in for a binary value, whose bytes are not shared.
pub fn binary_label(byte_len: u64) -> String {
    format!("<binary {byte_len} bytes>")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAN_AT: &str = "2026-12-31T10:00:00.000Z";

    fn columns() -> Vec<QueryColumn> {
        vec![QueryColumn {
            name: "id".into(),
            type_name: "int8".into(),
        }]
    }

    fn numbered(count: usize) -> impl Iterator<Item = Vec<Option<Cow<'static, str>>>> {
        (0..count).map(|row| vec![Some(row.to_string().into())])
    }

    fn payload_of(count: usize, truncated: bool) -> QueryPayload {
        QueryPayload::new(columns(), numbered(count), RAN_AT.into(), truncated).expect("fits")
    }

    fn decoded(payload: &QueryPayload) -> serde_json::Value {
        serde_json::from_slice(&payload.encode(None).expect("encodes")).expect("is JSON")
    }

    fn only_cell(cell: String) -> String {
        let row = vec![Some(Cow::from(cell))];
        let payload = QueryPayload::new(columns(), [row], RAN_AT.into(), false).expect("fits");
        decoded(&payload)["rows"][0][0]
            .as_str()
            .expect("a string")
            .to_string()
    }

    #[test]
    fn exactly_the_cap_is_kept_whole_and_not_called_truncated() {
        let payload = payload_of(10_000, false);
        let json = decoded(&payload);
        assert_eq!(json["rows"].as_array().map(Vec::len), Some(10_000));
        assert_eq!(json["rows"][9_999][0], "9999");
        assert_eq!(json["truncated"], false);
    }

    #[test]
    fn one_row_past_the_cap_is_dropped_and_said() {
        let payload = payload_of(10_001, false);
        let json = decoded(&payload);
        assert_eq!(json["rows"].as_array().map(Vec::len), Some(10_000));
        assert_eq!(json["truncated"], true);
    }

    #[test]
    fn rows_already_left_out_stay_said() {
        let payload = payload_of(1, true);
        assert_eq!(decoded(&payload)["truncated"], true);
    }

    #[test]
    fn a_cell_at_the_limit_is_left_alone() {
        let cell = "a".repeat(MAX_CELL_BYTES);
        assert_eq!(only_cell(cell.clone()), cell);
    }

    #[test]
    fn a_long_cell_is_cut_on_a_character_boundary_with_its_size() {
        // One byte then three-byte characters, so the limit falls inside one.
        let cell = format!("a{}", "€".repeat(MAX_CELL_BYTES / 3 + 1));
        let size = cell.len();
        let cut = only_cell(cell.clone());
        let kept = cut
            .strip_suffix(&format!("… [cut, {size} bytes]"))
            .expect("says it was cut, and how long it was");
        assert!(cell.starts_with(kept));
        assert!(kept.len() <= MAX_CELL_BYTES && kept.len() > MAX_CELL_BYTES - 3);
    }

    #[test]
    fn a_binary_value_is_a_label_with_its_size() {
        assert_eq!(binary_label(12), "<binary 12 bytes>");
    }

    #[test]
    fn the_sql_is_absent_unless_given() {
        let payload = payload_of(1, false);
        assert!(decoded(&payload).get("sql").is_none());
        let with: serde_json::Value =
            serde_json::from_slice(&payload.encode(Some("select 1")).expect("encodes"))
                .expect("is JSON");
        assert_eq!(with["sql"], "select 1");
    }

    /// A buffer that grew would have left shorter copies of the rows behind,
    /// where nothing wipes them.
    #[test]
    fn the_plaintext_is_written_into_a_buffer_of_its_own_size() {
        let encoded = payload_of(300, false).encode(None).expect("encodes");
        assert_eq!(encoded.capacity(), encoded.len());
    }

    fn rows_of_long_cells(count: usize) -> impl Iterator<Item = Vec<Option<Cow<'static, str>>>> {
        static CELL: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| "a".repeat(MAX_CELL_BYTES));
        (0..count).map(|_| vec![Some(Cow::Borrowed(CELL.as_str()))])
    }

    #[test]
    fn copying_stops_once_the_rows_are_more_than_a_link_holds() {
        let fitting = crate::MAX_BLOB_BYTES / MAX_CELL_BYTES - 1;
        assert!(
            QueryPayload::new(columns(), rows_of_long_cells(fitting), RAN_AT.into(), false).is_ok()
        );
        let mut read = 0;
        let refused = QueryPayload::new(
            columns(),
            rows_of_long_cells(10_000).inspect(|_| read += 1),
            RAN_AT.into(),
            false,
        );
        assert_eq!(refused.err(), Some(ShareError::ServiceSizeLimit));
        assert!(read <= fitting + 2, "{read} rows were copied");
    }

    /// Under the limit as text, over it once written as JSON.
    #[test]
    fn what_grows_past_the_limit_as_json_is_refused() {
        static CELL: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| "\"".repeat(MAX_CELL_BYTES));
        let rows = (0..300).map(|_| vec![Some(Cow::Borrowed(CELL.as_str()))]);
        let payload =
            QueryPayload::new(columns(), rows, RAN_AT.into(), false).expect("under as text");
        assert_eq!(
            payload.encode(None).err(),
            Some(ShareError::ServiceSizeLimit)
        );
    }

    /// The exact bytes the web viewer's vector decrypts to.
    #[test]
    fn the_payload_is_byte_for_byte_the_shared_vectors() {
        let vector: serde_json::Value =
            serde_json::from_slice(include_bytes!("../tests/vectors/share-v1.json"))
                .expect("the vector is JSON");
        let column = |name: &str, type_name: &str| QueryColumn {
            name: name.into(),
            type_name: type_name.into(),
        };
        let cell = |text: &'static str| Some(Cow::Borrowed(text));
        let payload = QueryPayload::new(
            vec![
                column("id", "int8"),
                column("tên", "text"),
                column("note", "text"),
            ],
            [
                vec![cell("9007199254740993"), cell("Nguyễn Văn A"), None],
                vec![cell("2"), cell("<script>alert(1)</script>"), cell("")],
                vec![cell("3"), cell("=1+1"), cell("a,\"b\"\nc 🚀")],
            ],
            RAN_AT.into(),
            false,
        )
        .expect("fits");
        let encoded = payload
            .encode(Some("select * from people"))
            .expect("encodes");
        assert_eq!(
            std::str::from_utf8(&encoded).expect("UTF-8"),
            vector["plaintext"].as_str().expect("a plaintext"),
        );
    }
}
