//! The Kitty graphics protocol, for images sent in the escape sequence
//! itself.

use super::image_decoding::{DecodedImage, decode_base64, decode_image_file, inflate, pixel_count};

/// The most base64 text one image may take: the largest image allowed, raw.
pub const MAX_TRANSMISSION_BYTES: usize = 48 * 1024 * 1024;
const MAX_INFLATED_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KittyAction {
    Transmit,
    TransmitAndShow,
    Query,
    Show,
    Delete,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KittyCommand {
    pub action: KittyAction,
    /// 24 and 32 for raw pixels, 100 for a PNG file.
    pub format: u32,
    /// `d` for data in the sequence itself, the only medium accepted.
    pub medium: u8,
    pub width: u32,
    pub height: u32,
    pub image_id: u32,
    pub image_number: u32,
    pub placement_id: u32,
    pub compressed: bool,
    pub more: bool,
    pub quiet: u32,
    pub columns: u32,
    pub rows: u32,
    pub keep_cursor: bool,
    /// What to delete, as the protocol letters it. Upper case also frees the
    /// image's data.
    pub delete: u8,
    /// Shown by placeholder characters the program prints itself.
    pub virtual_placement: bool,
    /// Whether it says anything but whether more chunks follow and how quiet
    /// to be, which is all a later chunk of a transfer says.
    pub starts_anew: bool,
}

impl KittyCommand {
    /// `body` is the sequence from after its `G`; the second value is the
    /// payload, still base64.
    pub fn parse(body: &[u8]) -> (Self, &[u8]) {
        let (control, payload) = match body.iter().position(|byte| *byte == b';') {
            Some(separator) => (&body[..separator], &body[separator + 1..]),
            None => (body, &body[body.len()..]),
        };
        let mut command = Self {
            action: KittyAction::Transmit,
            format: 32,
            medium: b'd',
            width: 0,
            height: 0,
            image_id: 0,
            image_number: 0,
            placement_id: 0,
            compressed: false,
            more: false,
            quiet: 0,
            columns: 0,
            rows: 0,
            keep_cursor: false,
            delete: b'a',
            virtual_placement: false,
            starts_anew: false,
        };
        for pair in control.split(|byte| *byte == b',') {
            let [key, b'=', value @ ..] = pair else {
                continue;
            };
            command.starts_anew |= !matches!(key, b'm' | b'q');
            let letter = value.first().copied().unwrap_or(0);
            let number = std::str::from_utf8(value)
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(0);
            match key {
                b'a' => {
                    command.action = match letter {
                        b't' => KittyAction::Transmit,
                        b'T' => KittyAction::TransmitAndShow,
                        b'q' => KittyAction::Query,
                        b'p' => KittyAction::Show,
                        b'd' => KittyAction::Delete,
                        _ => KittyAction::Other,
                    }
                }
                b'f' => command.format = number,
                b't' => command.medium = letter,
                b's' => command.width = number,
                b'v' => command.height = number,
                b'i' => command.image_id = number,
                b'I' => command.image_number = number,
                b'p' => command.placement_id = number,
                b'o' => command.compressed = letter == b'z',
                b'm' => command.more = number == 1,
                b'q' => command.quiet = number,
                b'c' => command.columns = number,
                b'r' => command.rows = number,
                b'C' => command.keep_cursor = number == 1,
                b'd' => command.delete = letter,
                b'U' => command.virtual_placement = number == 1,
                _ => {}
            }
        }
        (command, payload)
    }

    fn carries_data(&self) -> bool {
        matches!(
            self.action,
            KittyAction::Transmit | KittyAction::TransmitAndShow | KittyAction::Query
        )
    }

    /// The pixels `payload` holds, or the error to answer with.
    pub fn decode(&self, payload: &[u8]) -> Result<DecodedImage, &'static str> {
        if self.medium != b'd' {
            return Err("EINVAL:only data sent in the sequence is supported");
        }
        let data = decode_base64(payload).ok_or("EINVAL:the payload is not base64")?;
        match self.format {
            100 => {
                let data = if self.compressed {
                    inflate(&data, MAX_INFLATED_FILE_BYTES)
                        .ok_or("EINVAL:the payload does not inflate")?
                } else {
                    data
                };
                decode_image_file(&data).ok_or("EBADPNG:the image cannot be decoded")
            }
            24 | 32 => {
                let pixels = pixel_count(self.width, self.height)
                    .ok_or("EINVAL:the image has no size or is too large")?;
                let bytes_per_pixel = u64::from(self.format / 8);
                let data = if self.compressed {
                    inflate(&data, pixels * bytes_per_pixel)
                        .ok_or("EINVAL:the payload does not inflate to the image's size")?
                } else {
                    data
                };
                let image = if self.format == 24 {
                    DecodedImage::from_rgb(self.width, self.height, &data)
                } else {
                    DecodedImage::from_rgba(self.width, self.height, data)
                };
                image.ok_or("ENODATA:the payload does not match the image's size")
            }
            _ => Err("EINVAL:unknown image format"),
        }
    }

    /// The answer the program is waiting for, if it asked for one.
    pub fn reply(&self, result: Result<(), &str>) -> Option<Vec<u8>> {
        let wanted = match (self.quiet, result) {
            (0, _) | (1, Err(_)) => true,
            _ => false,
        };
        if !wanted || (self.image_id == 0 && self.image_number == 0) {
            return None;
        }
        let mut keys = Vec::new();
        if self.image_id != 0 {
            keys.push(format!("i={}", self.image_id));
        }
        if self.image_number != 0 {
            keys.push(format!("I={}", self.image_number));
        }
        if self.placement_id != 0 {
            keys.push(format!("p={}", self.placement_id));
        }
        let message = match result {
            Ok(()) => "OK",
            Err(message) => message,
        };
        Some(format!("\x1b_G{};{message}\x1b\\", keys.join(",")).into_bytes())
    }
}

/// Joins the chunks one image may be sent in.
#[derive(Default)]
pub struct KittyChunks {
    pending: Option<(KittyCommand, Vec<u8>)>,
    discarding: bool,
}

impl KittyChunks {
    /// Lets go of a transfer that no more chunks are coming for.
    pub fn abandon(&mut self) {
        self.pending = None;
        self.discarding = false;
    }

    /// The command and its whole payload, once its last chunk is in.
    pub fn receive(&mut self, body: &[u8]) -> Option<(KittyCommand, Vec<u8>)> {
        let (command, payload) = KittyCommand::parse(body);
        // The transfer before it was left unfinished, by a program stopped
        // half way. Taken for its next chunk, this command would be lost and
        // every one after it read as the wrong thing.
        if command.starts_anew {
            self.abandon();
        }
        if self.discarding {
            self.discarding = command.more;
            return None;
        }
        match self.pending.take() {
            // Only the first chunk says what the image is; the rest say just
            // whether more follow.
            Some((first, mut data)) => {
                if data.len() + payload.len() > MAX_TRANSMISSION_BYTES {
                    self.discarding = command.more;
                    return None;
                }
                data.extend_from_slice(payload);
                if command.more {
                    self.pending = Some((first, data));
                    None
                } else {
                    Some((first, data))
                }
            }
            None if command.more && command.carries_data() => {
                self.pending = Some((command, payload.to_vec()));
                None
            }
            None => Some((command, payload.to_vec())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::image_decoding::test_images::{base64, png};
    use super::*;

    fn parse(body: &str) -> KittyCommand {
        KittyCommand::parse(body.as_bytes()).0
    }

    #[test]
    fn a_command_without_keys_is_a_transmission_of_raw_pixels() {
        let (command, payload) = KittyCommand::parse(b"");
        assert_eq!(command.action, KittyAction::Transmit);
        assert_eq!(command.format, 32);
        assert_eq!(command.medium, b'd');
        assert_eq!(command.delete, b'a');
        assert!(!command.more && !command.compressed && !command.keep_cursor);
        assert_eq!(payload, b"");
    }

    #[test]
    fn control_keys_are_read_and_unknown_or_broken_ones_skipped() {
        let (command, payload) = KittyCommand::parse(
            b"a=T,f=100,t=d,s=3,v=4,i=7,I=8,p=9,o=z,m=1,q=2,c=10,r=5,C=1,U=1,z=-1,=,x,foo=1,;AB;CD",
        );
        assert_eq!(command.action, KittyAction::TransmitAndShow);
        assert_eq!((command.format, command.width, command.height), (100, 3, 4));
        assert_eq!(
            (command.image_id, command.image_number, command.placement_id),
            (7, 8, 9)
        );
        assert!(command.compressed && command.more && command.keep_cursor);
        assert!(command.virtual_placement);
        assert_eq!((command.quiet, command.columns, command.rows), (2, 10, 5));
        assert_eq!(payload, b"AB;CD");

        assert_eq!(parse("a=q").action, KittyAction::Query);
        assert_eq!(parse("a=p").action, KittyAction::Show);
        assert_eq!(parse("a=d,d=I").action, KittyAction::Delete);
        assert_eq!(parse("a=d,d=I").delete, b'I');
        assert_eq!(parse("a=f").action, KittyAction::Other);
        assert_eq!(parse("i=notanumber").image_id, 0);
    }

    #[test]
    fn a_png_and_raw_pixels_are_decoded() {
        let file = png(2, 1, [1, 2, 3, 255]);
        let image = parse("f=100")
            .decode(base64(&file).as_bytes())
            .expect("png");
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.rgba, [1, 2, 3, 255, 1, 2, 3, 255]);

        let image = parse("f=24,s=1,v=2")
            .decode(base64(&[1, 2, 3, 4, 5, 6]).as_bytes())
            .expect("rgb");
        assert_eq!(image.rgba, [1, 2, 3, 255, 4, 5, 6, 255]);

        let image = parse("s=1,v=1")
            .decode(base64(&[1, 2, 3, 4]).as_bytes())
            .expect("rgba");
        assert_eq!(image.rgba, [1, 2, 3, 4]);
    }

    fn deflate(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).expect("compress");
        encoder.finish().expect("compress")
    }

    #[test]
    fn compressed_pixels_and_files_are_inflated_first() {
        let pixels = [9u8; 4 * 6];
        let image = parse("s=2,v=3,o=z")
            .decode(base64(&deflate(&pixels)).as_bytes())
            .expect("inflated");
        assert_eq!(image.rgba, pixels);

        let file = png(1, 1, [5, 6, 7, 255]);
        let image = parse("f=100,o=z")
            .decode(base64(&deflate(&file)).as_bytes())
            .expect("inflated");
        assert_eq!(image.rgba, [5, 6, 7, 255]);

        // More pixels than the size allows for: refused, not truncated.
        assert!(
            parse("s=2,v=2,o=z")
                .decode(base64(&deflate(&pixels)).as_bytes())
                .is_err()
        );
        assert!(
            parse("s=2,v=3,o=z")
                .decode(base64(&pixels).as_bytes())
                .is_err()
        );
    }

    #[test]
    fn data_that_cannot_be_an_image_is_an_error_to_answer_with() {
        let four = base64(&[0; 4]);
        let error = |control: &str, payload: &str| {
            parse(control)
                .decode(payload.as_bytes())
                .expect_err("refused")
                .split(':')
                .next()
                .expect("an error code")
                .to_string()
        };
        assert_eq!(error("t=f,s=1,v=1", &four), "EINVAL");
        assert_eq!(error("t=s,s=1,v=1", &four), "EINVAL");
        assert_eq!(error("t=t,s=1,v=1", &four), "EINVAL");
        assert_eq!(error("s=1,v=1", "!!!"), "EINVAL");
        assert_eq!(error("s=1,v=2", &four), "ENODATA");
        assert_eq!(error("s=0,v=1", &four), "EINVAL");
        assert_eq!(error("", &four), "EINVAL");
        assert_eq!(error("s=4000,v=2001", &four), "EINVAL");
        assert_eq!(error("f=8,s=1,v=1", &four), "EINVAL");
        assert_eq!(error("f=100", &four), "EBADPNG");
    }

    #[test]
    fn an_answer_is_sent_only_to_a_program_that_named_its_image_and_wants_one() {
        let reply = |control: &str, result: Result<(), &str>| {
            parse(control)
                .reply(result)
                .map(|reply| String::from_utf8(reply).expect("ascii"))
        };
        assert_eq!(
            reply("i=31", Ok(())).as_deref(),
            Some("\x1b_Gi=31;OK\x1b\\")
        );
        assert_eq!(
            reply("i=3,I=4,p=5", Err("ENOENT:gone")).as_deref(),
            Some("\x1b_Gi=3,I=4,p=5;ENOENT:gone\x1b\\")
        );
        assert_eq!(reply("I=4", Ok(())).as_deref(), Some("\x1b_GI=4;OK\x1b\\"));
        assert_eq!(reply("", Ok(())), None);
        assert_eq!(reply("p=5", Err("EINVAL")), None);
        assert_eq!(reply("i=1,q=1", Ok(())), None);
        assert_eq!(
            reply("i=1,q=1", Err("EINVAL")).as_deref(),
            Some("\x1b_Gi=1;EINVAL\x1b\\")
        );
        assert_eq!(reply("i=1,q=2", Ok(())), None);
        assert_eq!(reply("i=1,q=2", Err("EINVAL")), None);
    }

    #[test]
    fn chunks_are_joined_under_the_keys_of_the_first() {
        let mut chunks = KittyChunks::default();
        assert_eq!(chunks.receive(b"a=T,f=100,i=5,m=1;AAAA"), None);
        assert_eq!(chunks.receive(b"m=1;BBBB"), None);
        let (command, payload) = chunks.receive(b"m=0;CC==").expect("complete");
        assert_eq!(command.action, KittyAction::TransmitAndShow);
        assert_eq!((command.format, command.image_id), (100, 5));
        assert_eq!(payload, b"AAAABBBBCC==");

        // The next command starts afresh.
        let (command, payload) = chunks.receive(b"a=q,i=1;AAAA").expect("complete");
        assert_eq!(command.action, KittyAction::Query);
        assert_eq!(payload, b"AAAA");
    }

    #[test]
    fn an_abandoned_transfer_is_let_go_of_whole() {
        let mut chunks = KittyChunks::default();
        assert_eq!(chunks.receive(b"a=T,i=1,m=1;AAAA"), None);
        chunks.abandon();
        assert!(chunks.pending.is_none());

        // One that was being thrown away no longer takes what follows it.
        chunks.discarding = true;
        chunks.abandon();
        let (_, payload) = chunks.receive(b"m=0;BBBB").expect("complete");
        assert_eq!(payload, b"BBBB");
    }

    #[test]
    fn a_command_that_carries_no_data_is_never_held_for_more() {
        let mut chunks = KittyChunks::default();
        let (command, _) = chunks.receive(b"a=d,m=1").expect("complete");
        assert_eq!(command.action, KittyAction::Delete);
        let (command, _) = chunks.receive(b"a=p,i=1,m=1").expect("complete");
        assert_eq!(command.action, KittyAction::Show);
    }

    #[test]
    fn an_image_sent_in_more_text_than_allowed_is_dropped_to_its_last_chunk() {
        let mut chunks = KittyChunks::default();
        let chunk = [&b"m=1;"[..], &vec![b'A'; MAX_TRANSMISSION_BYTES / 2]].concat();
        assert_eq!(chunks.receive(b"a=T,i=1,m=1;"), None);
        assert_eq!(chunks.receive(&chunk), None);
        assert_eq!(chunks.receive(&chunk), None);
        // This chunk goes past the limit, and the image is not over yet.
        assert_eq!(chunks.receive(b"m=1;AAAA"), None);
        assert_eq!(chunks.receive(b"m=1;AAAA"), None);
        assert_eq!(chunks.receive(b"m=0;AAAA"), None);

        let (command, _) = chunks.receive(b"a=q,i=2;AAAA").expect("complete");
        assert_eq!(command.image_id, 2);
    }
}
