//! Takes the image escape sequences out of a terminal's output stream.
//!
//! The terminal's parser drops these sequences, so they are cut out before it
//! sees them and whatever the caller writes in their place goes on to the
//! parser instead, after a string terminator. Everything else passes through
//! byte for byte.

const ESCAPE: u8 = 0x1b;
const BELL: u8 = 0x07;
const CANCEL: u8 = 0x18;
const SUBSTITUTE: u8 = 0x1a;
/// `ST` in one byte.
const STRING_TERMINATOR: u8 = 0x9c;
/// What follows `ESC ]` in the operating system commands that are cut out.
const ITERM_PREFIXES: [(&[u8], Kind); 4] = [
    (b"1337;File=", Kind::ItermFile),
    (b"1337;MultipartFile=", Kind::ItermMultipartFile),
    (b"1337;FilePart=", Kind::ItermFilePart),
    (b"1337;FileEnd", Kind::ItermFileEnd),
];
const MAX_SIXEL_PARAMETER_BYTES: usize = 16;

/// A longer sequence is dropped whole instead of being held in memory.
pub const MAX_SEQUENCE_BYTES: usize = 8 * 1024 * 1024;
const RETAINED_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum ImageSequence<'a> {
    /// `OSC 1337 ; File = <arguments> : <base64>`, from after the `=`.
    ItermFile(&'a [u8]),
    /// `OSC 1337 ; MultipartFile = <arguments>`, from after the `=`.
    ItermMultipartFile(&'a [u8]),
    /// `OSC 1337 ; FilePart = <base64>`, from after the `=`.
    ItermFilePart(&'a [u8]),
    /// `OSC 1337 ; FileEnd`.
    ItermFileEnd,
    /// `DCS <parameters> q <data> ST`.
    Sixel {
        parameters: &'a [u8],
        data: &'a [u8],
    },
    /// `APC G <control data> ; <payload> ST`, from after the `G`.
    Kitty(&'a [u8]),
    /// `ESC c`, which resets the terminal. It is not cut out.
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    ItermFile,
    ItermMultipartFile,
    ItermFilePart,
    ItermFileEnd,
    Sixel,
    Kitty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    /// `ESC ]` and the start of one of `ITERM_PREFIXES`, held until it is
    /// known which operating system command this is.
    OscPrefix,
    /// `ESC P` and its parameters, held until the final byte says whether
    /// this is Sixel.
    DcsParameters,
    ApcStart,
    Body(Kind),
    BodyEscape(Kind),
    Discard(Kind),
    DiscardEscape,
}

pub struct SequenceFilter {
    state: State,
    held: Vec<u8>,
    sixel_parameter_bytes: usize,
    /// Whether the parser was handed any of the program's own bytes since it
    /// was last handed a string terminator, so that they may have left a
    /// sequence open.
    passed_through: bool,
}

impl Default for SequenceFilter {
    fn default() -> Self {
        Self {
            state: State::Ground,
            held: Vec::new(),
            sixel_parameter_bytes: 0,
            // What the parser was handed before there was a filter is unknown.
            passed_through: true,
        }
    }
}

impl SequenceFilter {
    /// Whether a sequence is open, so that the bytes to come belong to it.
    pub fn is_inside_sequence(&self) -> bool {
        self.state != State::Ground
    }

    /// Call when the parser was handed output without this filter.
    pub fn bypassed(&mut self) {
        self.passed_through = true;
    }

    /// Appends to `output` what the parser should see in place of `input`.
    /// `on_sequence` is called once for each complete image sequence and may
    /// append its replacement, and once for each reset.
    pub fn feed(
        &mut self,
        mut input: &[u8],
        output: &mut Vec<u8>,
        on_sequence: &mut dyn FnMut(ImageSequence<'_>, &mut Vec<u8>),
    ) {
        while let Some(&byte) = input.first() {
            match self.state {
                State::Ground => match input.iter().position(|byte| *byte == ESCAPE) {
                    Some(position) => {
                        self.pass(&input[..position], output);
                        input = &input[position + 1..];
                        self.state = State::Escape;
                    }
                    None => {
                        self.pass(input, output);
                        return;
                    }
                },
                State::Escape => match byte {
                    b']' => {
                        input = &input[1..];
                        self.held.clear();
                        self.state = State::OscPrefix;
                    }
                    b'P' => {
                        input = &input[1..];
                        self.held.clear();
                        self.state = State::DcsParameters;
                    }
                    b'_' => {
                        input = &input[1..];
                        self.state = State::ApcStart;
                    }
                    ESCAPE => {
                        input = &input[1..];
                        self.pass(&[ESCAPE], output);
                    }
                    b'c' => {
                        on_sequence(ImageSequence::Reset, output);
                        self.pass(&[ESCAPE], output);
                        self.state = State::Ground;
                    }
                    _ => {
                        self.pass(&[ESCAPE], output);
                        self.state = State::Ground;
                    }
                },
                State::OscPrefix => {
                    let matching = ITERM_PREFIXES.iter().find(|(prefix, _)| {
                        prefix.starts_with(&self.held) && prefix.get(self.held.len()) == Some(&byte)
                    });
                    if let Some(&(prefix, kind)) = matching {
                        input = &input[1..];
                        self.held.push(byte);
                        if self.held.len() == prefix.len() {
                            self.held.clear();
                            self.cut(kind, output);
                        }
                    } else {
                        self.pass(b"\x1b]", output);
                        self.release_held(output);
                    }
                }
                State::DcsParameters => match byte {
                    b'0'..=b'9' | b';' if self.held.len() < MAX_SIXEL_PARAMETER_BYTES => {
                        input = &input[1..];
                        self.held.push(byte);
                    }
                    b'q' => {
                        input = &input[1..];
                        self.sixel_parameter_bytes = self.held.len();
                        self.cut(Kind::Sixel, output);
                    }
                    _ => {
                        self.pass(b"\x1bP", output);
                        self.release_held(output);
                    }
                },
                State::ApcStart => {
                    if byte == b'G' {
                        input = &input[1..];
                        self.held.clear();
                        self.cut(Kind::Kitty, output);
                    } else {
                        self.pass(b"\x1b_", output);
                        self.state = State::Ground;
                    }
                }
                State::Body(kind) => {
                    let stop = input.iter().position(|byte| is_string_control(*byte, kind));
                    let body = &input[..stop.unwrap_or(input.len())];
                    if self.held.len() + body.len() >= MAX_SEQUENCE_BYTES {
                        self.held = Vec::new();
                        self.state = State::Discard(kind);
                        continue;
                    }
                    self.held.extend_from_slice(body);
                    let Some(stop) = stop else {
                        return;
                    };
                    let control = input[stop];
                    input = &input[stop + 1..];
                    match string_control(control, kind) {
                        Control::Escape => self.state = State::BodyEscape(kind),
                        Control::End => self.finish(kind, output, on_sequence),
                        Control::Data(byte) => self.held.push(byte),
                        Control::Abort => {
                            self.drop_held();
                            self.state = State::Ground;
                        }
                    }
                }
                State::BodyEscape(kind) => {
                    if byte == b'\\' {
                        input = &input[1..];
                        self.finish(kind, output, on_sequence);
                    } else {
                        // Any other escape sequence ends the string without
                        // completing it, and is itself still to be read.
                        self.drop_held();
                        self.state = State::Escape;
                    }
                }
                State::Discard(kind) => {
                    let Some(stop) = input.iter().position(|byte| is_string_control(*byte, kind))
                    else {
                        return;
                    };
                    let control = input[stop];
                    input = &input[stop + 1..];
                    match string_control(control, kind) {
                        Control::Escape => self.state = State::DiscardEscape,
                        Control::End | Control::Abort => self.state = State::Ground,
                        Control::Data(_) => {}
                    }
                }
                State::DiscardEscape => {
                    if byte == b'\\' {
                        input = &input[1..];
                        self.state = State::Ground;
                    } else {
                        self.state = State::Escape;
                    }
                }
            }
        }
    }

    fn pass(&mut self, bytes: &[u8], output: &mut Vec<u8>) {
        self.passed_through |= !bytes.is_empty();
        output.extend_from_slice(bytes);
    }

    /// Begins a sequence the parser is not to see. Its `ESC` would have ended
    /// one the program left unfinished, which without it would go on to
    /// swallow what follows, an image's anchor included.
    fn cut(&mut self, kind: Kind, output: &mut Vec<u8>) {
        if std::mem::take(&mut self.passed_through) {
            output.extend_from_slice(b"\x1b\\");
        }
        self.state = State::Body(kind);
    }

    fn release_held(&mut self, output: &mut Vec<u8>) {
        output.extend_from_slice(&self.held);
        self.held.clear();
        self.state = State::Ground;
    }

    fn finish(
        &mut self,
        kind: Kind,
        output: &mut Vec<u8>,
        on_sequence: &mut dyn FnMut(ImageSequence<'_>, &mut Vec<u8>),
    ) {
        let sequence = match kind {
            Kind::ItermFile => ImageSequence::ItermFile(&self.held),
            Kind::ItermMultipartFile => ImageSequence::ItermMultipartFile(&self.held),
            Kind::ItermFilePart => ImageSequence::ItermFilePart(&self.held),
            Kind::ItermFileEnd => ImageSequence::ItermFileEnd,
            Kind::Kitty => ImageSequence::Kitty(&self.held),
            Kind::Sixel => {
                let (parameters, data) = self.held.split_at(self.sixel_parameter_bytes);
                ImageSequence::Sixel { parameters, data }
            }
        };
        on_sequence(sequence, output);
        self.drop_held();
        self.state = State::Ground;
    }

    /// Empties the buffer, and gives it back when a large sequence grew it.
    fn drop_held(&mut self) {
        if self.held.capacity() > RETAINED_BUFFER_BYTES {
            self.held = Vec::new();
        } else {
            self.held.clear();
        }
    }
}

enum Control {
    Escape,
    End,
    Abort,
    Data(u8),
}

fn is_string_control(byte: u8, kind: Kind) -> bool {
    matches!(byte, ESCAPE | BELL | CANCEL | SUBSTITUTE)
        || (byte == STRING_TERMINATOR && kind == Kind::Sixel)
}

fn string_control(byte: u8, kind: Kind) -> Control {
    match byte {
        ESCAPE => Control::Escape,
        // A bell ends an operating system command, and neither of the others.
        BELL if !matches!(kind, Kind::Sixel | Kind::Kitty) => Control::End,
        BELL => Control::Data(byte),
        // The parser ends a device control string at it, and no other.
        STRING_TERMINATOR => Control::End,
        _ => Control::Abort,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum Seen {
        ItermFile(Vec<u8>),
        ItermMultipartFile(Vec<u8>),
        ItermFilePart(Vec<u8>),
        ItermFileEnd,
        Sixel(Vec<u8>, Vec<u8>),
        Kitty(Vec<u8>),
        Reset,
    }

    /// Feeds `chunks` in order, replacing every image sequence with `<image>`.
    fn filter(chunks: &[&[u8]]) -> (Vec<u8>, Vec<Seen>) {
        let mut filter = SequenceFilter::default();
        let mut output = Vec::new();
        let mut seen = Vec::new();
        for chunk in chunks {
            filter.feed(chunk, &mut output, &mut |sequence, output| {
                seen.push(match sequence {
                    ImageSequence::ItermFile(body) => Seen::ItermFile(body.to_vec()),
                    ImageSequence::ItermMultipartFile(body) => {
                        Seen::ItermMultipartFile(body.to_vec())
                    }
                    ImageSequence::ItermFilePart(body) => Seen::ItermFilePart(body.to_vec()),
                    ImageSequence::ItermFileEnd => Seen::ItermFileEnd,
                    ImageSequence::Sixel { parameters, data } => {
                        Seen::Sixel(parameters.to_vec(), data.to_vec())
                    }
                    ImageSequence::Kitty(body) => Seen::Kitty(body.to_vec()),
                    ImageSequence::Reset => Seen::Reset,
                });
                if seen.last() != Some(&Seen::Reset) {
                    output.extend_from_slice(b"<image>");
                }
            });
        }
        (output, seen)
    }

    /// Every way of cutting `stream` into two chunks, and into single bytes.
    fn for_every_split(stream: &[u8], mut check: impl FnMut(&[&[u8]])) {
        for split in 0..=stream.len() {
            check(&[&stream[..split], &stream[split..]]);
        }
        let bytes: Vec<&[u8]> = stream.chunks(1).collect();
        check(&bytes);
    }

    #[test]
    fn output_without_image_sequences_passes_through_unchanged_however_it_is_cut() {
        let stream: &[u8] = b"plain \x1b[31mred\x1b[0m\r\n\
            \x1b]0;title\x07\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\\
            \x1b]1337;SetUserVar=a=Yg==\x07\x1b]1337;CurrentDir=/tmp\x1b\\\
            \x1b]133;A\x07\x1b]1\x07\x1b]13\x07\
            \x1bP+q544e\x1b\\\x1bP$qm\x1b\\\x1bP1$r0m\x1b\\\x1bP=1s\x1b\\\x1bPq\
            \x1b_other application command\x1b\\\x1b^privacy\x1b\\\
            \x1b\x1b[A\x1b7\x1b8\x1bM tail \xf0\x9f\x98\x80 \x1b";
        // The stream above ends inside an escape, and one of its strings,
        // `ESC P q`, is Sixel: leave both out of the pass-through claim.
        let stream = &stream[..stream.len() - 1];
        let without_sixel: Vec<u8> = {
            let needle = b"\x1bPq";
            let position = stream
                .windows(needle.len())
                .position(|window| window == needle)
                .expect("the stream has the sixel opener");
            [&stream[..position], &stream[position + needle.len()..]].concat()
        };

        for_every_split(&without_sixel, |chunks| {
            let (output, seen) = filter(chunks);
            assert_eq!(output, without_sixel, "{chunks:?}");
            assert_eq!(seen, Vec::new(), "{chunks:?}");
        });
    }

    #[test]
    fn a_reset_is_told_of_and_passed_on_as_it_is() {
        let stream: &[u8] = b"a\x1bcb\x1b(c\x1b[c";
        for_every_split(stream, |chunks| {
            assert_eq!(
                filter(chunks),
                (stream.to_vec(), vec![Seen::Reset]),
                "{chunks:?}"
            );
        });
    }

    #[test]
    fn an_escape_at_the_end_of_the_output_is_held_until_the_next_byte() {
        let (output, _) = filter(&[b"a\x1b"]);
        assert_eq!(output, b"a");
        let (output, _) = filter(&[b"a\x1b", b"[m"]);
        assert_eq!(output, b"a\x1b[m");
    }

    #[test]
    fn an_iterm_file_is_cut_out_once_however_the_output_is_cut() {
        for terminator in [&b"\x07"[..], b"\x1b\\"] {
            let stream = [
                &b"before\x1b]1337;File=inline=1;size=3:QUJD"[..],
                terminator,
                b"after",
            ]
            .concat();
            for_every_split(&stream, |chunks| {
                let (output, seen) = filter(chunks);
                assert_eq!(output, b"before\x1b\\<image>after", "{chunks:?}");
                assert_eq!(
                    seen,
                    vec![Seen::ItermFile(b"inline=1;size=3:QUJD".to_vec())],
                    "{chunks:?}"
                );
            });
        }
    }

    #[test]
    fn the_sequences_of_a_multipart_iterm_file_are_cut_out_and_no_other_like_them() {
        let stream = b"a\x1b]1337;MultipartFile=inline=1\x07\x1b]1337;FilePart=QU\x1b\\\
            \x1b]1337;FilePart=JD\x07\x1b]1337;FileEnd\x07b";
        for_every_split(stream, |chunks| {
            let (output, seen) = filter(chunks);
            assert_eq!(
                output, b"a\x1b\\<image><image><image><image>b",
                "{chunks:?}"
            );
            assert_eq!(
                seen,
                vec![
                    Seen::ItermMultipartFile(b"inline=1".to_vec()),
                    Seen::ItermFilePart(b"QU".to_vec()),
                    Seen::ItermFilePart(b"JD".to_vec()),
                    Seen::ItermFileEnd,
                ],
                "{chunks:?}"
            );
        });

        let others: &[u8] =
            b"\x1b]1337;FileSize=1\x07\x1b]1337;Multipart\x07\x1b]1337;FilePart\x1b\\";
        for_every_split(others, |chunks| {
            assert_eq!(filter(chunks), (others.to_vec(), Vec::new()), "{chunks:?}");
        });
    }

    #[test]
    fn a_sixel_string_is_cut_out_with_its_parameters() {
        let stream = b"a\x1bP0;1;8q\"1;1;2;6#0;2;0;0;0#0~~-\x07!3?\x1b\\b";
        for_every_split(stream, |chunks| {
            let (output, seen) = filter(chunks);
            assert_eq!(output, b"a\x1b\\<image>b", "{chunks:?}");
            assert_eq!(
                seen,
                vec![Seen::Sixel(
                    b"0;1;8".to_vec(),
                    b"\"1;1;2;6#0;2;0;0;0#0~~-\x07!3?".to_vec()
                )],
                "{chunks:?}"
            );
        });

        let (output, seen) = filter(&[b"\x1bPq~\x1b\\"]);
        assert_eq!(output, b"\x1b\\<image>");
        assert_eq!(seen, vec![Seen::Sixel(Vec::new(), b"~".to_vec())]);
    }

    #[test]
    fn the_eight_bit_terminator_ends_a_sixel_string_and_no_other() {
        for_every_split(b"a\x1bPq~\xc2\x9cb", |chunks| {
            let (output, seen) = filter(chunks);
            assert_eq!(output, b"a\x1b\\<image>b", "{chunks:?}");
            assert_eq!(seen, vec![Seen::Sixel(Vec::new(), b"~\xc2".to_vec())]);
        });
        let mut too_long = b"\x1bPq".to_vec();
        too_long.resize(too_long.len() + MAX_SEQUENCE_BYTES, b'~');
        too_long.extend_from_slice(b"\x9cb");
        assert_eq!(filter(&[&too_long]), (b"\x1b\\b".to_vec(), Vec::new()));

        for_every_split(b"\x1b_Ga\x9cb\x1b\\\x1b]1337;File=a\x9cb\x07", |chunks| {
            let (_, seen) = filter(chunks);
            assert_eq!(
                seen,
                vec![
                    Seen::Kitty(b"a\x9cb".to_vec()),
                    Seen::ItermFile(b"a\x9cb".to_vec())
                ],
                "{chunks:?}"
            );
        });
    }

    #[test]
    fn a_kitty_command_is_cut_out() {
        let stream = b"a\x1b_Ga=T,f=100,m=1;iVBORw0K\x1b\\\x1b_Gm=0;Ggo=\x1b\\b";
        for_every_split(stream, |chunks| {
            let (output, seen) = filter(chunks);
            // Nothing the program sent lies between them to be ended.
            assert_eq!(output, b"a\x1b\\<image><image>b", "{chunks:?}");
            assert_eq!(
                seen,
                vec![
                    Seen::Kitty(b"a=T,f=100,m=1;iVBORw0K".to_vec()),
                    Seen::Kitty(b"m=0;Ggo=".to_vec()),
                ],
                "{chunks:?}"
            );
        });
    }

    #[test]
    fn a_cancelled_or_interrupted_string_is_dropped_and_what_follows_is_kept() {
        for cancel in [CANCEL, SUBSTITUTE] {
            let stream = [&b"a\x1b_Ga=T;AAAA"[..], &[cancel], b"b"].concat();
            for_every_split(&stream, |chunks| {
                let (output, seen) = filter(chunks);
                assert_eq!(output, b"a\x1b\\b", "{chunks:?}");
                assert_eq!(seen, Vec::new());
            });
        }

        // A new escape sequence inside the string ends it without an image,
        // and is itself read: here another, complete, image.
        let stream = b"a\x1bPq~~\x1b[31mb\x1b]1337;File=inline=1:QQ==\x1b_Gi=1;AA\x1b\\c";
        for_every_split(stream, |chunks| {
            let (output, seen) = filter(chunks);
            assert_eq!(output, b"a\x1b\\\x1b[31mb\x1b\\<image>c", "{chunks:?}");
            assert_eq!(seen, vec![Seen::Kitty(b"i=1;AA".to_vec())]);
        });
    }

    #[test]
    fn a_sequence_at_the_size_limit_is_dropped_whole_and_one_byte_under_is_kept() {
        let body_bytes = |total: usize| {
            let mut stream = b"a\x1b_G".to_vec();
            stream.resize(stream.len() + total, b'A');
            stream.extend_from_slice(b"\x1b\\b");
            stream
        };

        let at_the_limit = body_bytes(MAX_SEQUENCE_BYTES);
        let (output, seen) = filter(&[&at_the_limit]);
        assert_eq!(output, b"a\x1b\\b");
        assert_eq!(seen, Vec::new());

        // The same, arriving in pieces with the terminator cut in two.
        let (first, rest) = at_the_limit.split_at(MAX_SEQUENCE_BYTES / 2);
        let (second, third) = rest.split_at(rest.len() - 2);
        let (output, seen) = filter(&[first, second, third]);
        assert_eq!(output, b"a\x1b\\b");
        assert_eq!(seen, Vec::new());

        let under_the_limit = body_bytes(MAX_SEQUENCE_BYTES - 1);
        let (output, seen) = filter(&[&under_the_limit]);
        assert_eq!(output, b"a\x1b\\<image>b");
        assert_eq!(seen.len(), 1);
    }

    #[test]
    fn a_dropped_sequence_does_not_swallow_an_escape_sequence_that_interrupts_it() {
        let mut stream = b"a\x1b]1337;File=".to_vec();
        stream.resize(stream.len() + MAX_SEQUENCE_BYTES, b'A');
        stream.extend_from_slice(b"\x1b[31mb");
        let (output, seen) = filter(&[&stream]);
        assert_eq!(output, b"a\x1b\\\x1b[31mb");
        assert_eq!(seen, Vec::new());
    }

    #[test]
    fn the_buffer_of_a_large_sequence_is_released() {
        let mut filter = SequenceFilter::default();
        let mut stream = b"\x1b_G".to_vec();
        stream.resize(stream.len() + RETAINED_BUFFER_BYTES * 4, b'A');
        stream.extend_from_slice(b"\x1b\\");
        filter.feed(&stream, &mut Vec::new(), &mut |_, _| {});
        assert_eq!(filter.held.capacity(), 0);
        assert!(!filter.is_inside_sequence());
    }

    #[test]
    fn the_buffer_of_a_large_sequence_that_never_ended_is_released() {
        for end in [&b"\x18"[..], b"\x1b[0m"] {
            let mut filter = SequenceFilter::default();
            let mut stream = b"\x1b_G".to_vec();
            stream.resize(stream.len() + RETAINED_BUFFER_BYTES * 4, b'A');
            stream.extend_from_slice(end);
            let mut sequences = 0;
            filter.feed(&stream, &mut Vec::new(), &mut |_, _| sequences += 1);
            assert_eq!(sequences, 0);
            assert_eq!(filter.held.capacity(), 0);
            assert!(!filter.is_inside_sequence());
        }
    }
}
