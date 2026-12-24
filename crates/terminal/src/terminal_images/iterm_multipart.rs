//! An inline file of iTerm2 that arrives in parts: `MultipartFile` names it,
//! each `FilePart` carries some of it and `FileEnd` closes it.

use super::image_decoding::{ItermArguments, MAX_FILE_BYTES, parse_iterm_arguments};
use super::sequence_filter::MAX_SEQUENCE_BYTES;

/// A program that writes more than this between two parts, or before the end,
/// is no longer sending the file: the rest is some other program's output.
const MAX_OUTPUT_BETWEEN_PARTS: usize = 16 * 1024;

/// The transfer a terminal has open, if any.
#[derive(Default)]
pub struct ItermMultipart {
    open: Option<(ItermArguments, Vec<u8>)>,
    output_since_part: usize,
}

impl ItermMultipart {
    /// Opens a transfer in place of any that was never finished. None is
    /// opened for a file that would not be shown or is too large.
    pub fn begin(&mut self, arguments: &[u8]) {
        self.output_since_part = 0;
        self.open = parse_iterm_arguments(arguments)
            .filter(|arguments| {
                arguments.inline && arguments.size.is_none_or(|size| size <= MAX_FILE_BYTES)
            })
            .map(|arguments| (arguments, Vec::new()));
    }

    pub fn append(&mut self, part: &[u8]) {
        self.output_since_part = 0;
        let Some((_, data)) = self.open.as_mut() else {
            return;
        };
        // All the parts together are held to the bound of a single sequence,
        // whatever size was announced.
        if part.len() >= MAX_SEQUENCE_BYTES - data.len() {
            log::debug!("an iTerm2 image sent in parts is too large");
            self.open = None;
        } else {
            data.extend_from_slice(part);
        }
    }

    /// Counts output that is no part of the transfer.
    pub fn pass_output(&mut self, bytes: usize) {
        self.output_since_part = self.output_since_part.saturating_add(bytes);
        if self.output_since_part > MAX_OUTPUT_BETWEEN_PARTS {
            self.abandon();
        }
    }

    /// The file of the open transfer, as its arguments and base64 data.
    pub fn finish(&mut self) -> Option<(ItermArguments, Vec<u8>)> {
        self.open.take()
    }

    pub fn abandon(&mut self) {
        self.open = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::image_decoding::Dimension;
    use super::*;

    fn data(transfer: &mut ItermMultipart) -> Option<Vec<u8>> {
        transfer.finish().map(|(_, data)| data)
    }

    #[test]
    fn the_parts_of_a_file_are_put_together_in_order() {
        let mut transfer = ItermMultipart::default();
        transfer.begin(b"name=eA==;inline=1;width=5;size=9");
        transfer.append(b"abc");
        transfer.append(b"def");

        let (arguments, data) = transfer.finish().expect("a file");
        assert_eq!(arguments.width, Dimension::Cells(5));
        assert_eq!(data, b"abcdef");
        // It is handed out once.
        assert!(transfer.finish().is_none());
    }

    #[test]
    fn what_no_transfer_is_open_for_is_dropped() {
        let mut transfer = ItermMultipart::default();
        transfer.append(b"abc");
        assert!(data(&mut transfer).is_none());

        // A download is not held on to at all.
        transfer.begin(b"name=eA==");
        transfer.append(b"abc");
        assert!(transfer.open.is_none());
    }

    #[test]
    fn a_second_file_takes_the_place_of_one_never_finished() {
        let mut transfer = ItermMultipart::default();
        transfer.begin(b"inline=1");
        transfer.append(b"first");
        transfer.begin(b"inline=1");
        transfer.append(b"second");
        assert_eq!(data(&mut transfer), Some(b"second".to_vec()));
    }

    #[test]
    fn output_past_its_bound_since_the_last_part_ends_the_transfer() {
        let mut transfer = ItermMultipart::default();
        transfer.pass_output(usize::MAX);
        transfer.begin(b"inline=1");
        transfer.pass_output(MAX_OUTPUT_BETWEEN_PARTS);
        transfer.append(b"abc");
        transfer.pass_output(MAX_OUTPUT_BETWEEN_PARTS - 1);
        transfer.pass_output(1);
        assert!(transfer.open.is_some());

        transfer.pass_output(1);
        assert!(data(&mut transfer).is_none());
    }

    #[test]
    fn a_file_announced_as_too_large_is_refused_at_once() {
        for size in [
            (MAX_FILE_BYTES + 1).to_string(),
            u64::MAX.to_string(),
            "9".repeat(40),
        ] {
            let mut transfer = ItermMultipart::default();
            transfer.begin(format!("inline=1;size={size}").as_bytes());
            transfer.append(b"abc");
            assert!(transfer.open.is_none(), "{size}");
        }
        let mut transfer = ItermMultipart::default();
        transfer.begin(format!("inline=1;size={MAX_FILE_BYTES}").as_bytes());
        transfer.append(b"abc");
        assert_eq!(data(&mut transfer), Some(b"abc".to_vec()));
    }

    #[test]
    fn parts_past_the_limit_end_the_transfer_and_free_what_it_held() {
        let mut transfer = ItermMultipart::default();
        // Whatever size was announced.
        transfer.begin(b"inline=1;size=3");
        let half = vec![b'A'; MAX_SEQUENCE_BYTES / 2];
        transfer.append(&half);
        transfer.append(&half[1..]);
        assert_eq!(
            transfer.open.as_ref().map(|(_, data)| data.len()),
            Some(MAX_SEQUENCE_BYTES - 1)
        );

        transfer.append(b"A");
        assert!(transfer.open.is_none());
        transfer.append(b"A");
        assert!(data(&mut transfer).is_none());
    }
}
