use super::*;

#[derive(Debug, PartialEq, Eq)]
enum Recorded {
    Print(char),
    Execute(u8),
    Escape(RecordedSequence),
    Csi(RecordedSequence),
    Osc(Vec<u8>, StringTerminator),
    Dcs(RecordedSequence, Vec<u8>),
}

#[derive(Debug, PartialEq, Eq)]
struct RecordedSequence {
    private: Option<u8>,
    parameters: Vec<(Option<u32>, Vec<Option<u32>>)>,
    intermediates: Vec<u8>,
    final_byte: u8,
}

impl From<Sequence<'_>> for RecordedSequence {
    fn from(sequence: Sequence<'_>) -> Self {
        Self {
            private: sequence.private,
            parameters: sequence
                .parameters
                .iter()
                .map(|parameter| (parameter.value, parameter.subparameters().to_vec()))
                .collect(),
            intermediates: sequence.intermediates.to_vec(),
            final_byte: sequence.final_byte,
        }
    }
}

impl From<Event<'_>> for Recorded {
    fn from(event: Event<'_>) -> Self {
        match event {
            Event::Print(ch) => Self::Print(ch),
            Event::Execute(byte) => Self::Execute(byte),
            Event::Escape(sequence) => Self::Escape(sequence.into()),
            Event::Csi(sequence) => Self::Csi(sequence.into()),
            Event::Osc {
                payload,
                terminator,
            } => Self::Osc(payload.to_vec(), terminator),
            Event::Dcs { sequence, payload } => Self::Dcs(sequence.into(), payload.to_vec()),
        }
    }
}

fn record<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> Vec<Recorded> {
    let mut events = Vec::<Recorded>::new();
    let mut parser = Parser::default();
    let mut emit = |event: Event<'_>| events.push(event.into());

    for bytes in chunks {
        parser.feed(bytes, &mut emit);
    }
    parser.finish(emit);
    events
}

#[test]
fn separates_print_execute_escape_and_csi_headers() {
    assert_eq!(
        record([b"A\x1b(0\x1b[?1006h\x1b[?25$p\x1b[38:2::10:20:30;1m\x1b[;0H\tZ".as_slice()]),
        [
            Recorded::Print('A'),
            Recorded::Escape(RecordedSequence {
                private: None,
                parameters: vec![],
                intermediates: vec![b'('],
                final_byte: b'0',
            }),
            Recorded::Csi(RecordedSequence {
                private: Some(b'?'),
                parameters: vec![(Some(1006), vec![])],
                intermediates: vec![],
                final_byte: b'h',
            }),
            Recorded::Csi(RecordedSequence {
                private: Some(b'?'),
                parameters: vec![(Some(25), vec![])],
                intermediates: vec![b'$'],
                final_byte: b'p',
            }),
            Recorded::Csi(RecordedSequence {
                private: None,
                parameters: vec![
                    (Some(38), vec![Some(2), None, Some(10), Some(20), Some(30)]),
                    (Some(1), vec![]),
                ],
                intermediates: vec![],
                final_byte: b'm',
            }),
            Recorded::Csi(RecordedSequence {
                private: None,
                parameters: vec![(None, vec![]), (Some(0), vec![])],
                intermediates: vec![],
                final_byte: b'H',
            }),
            Recorded::Execute(b'\t'),
            Recorded::Print('Z'),
        ]
    );
}

#[test]
fn dispatches_seven_bit_osc_and_dcs_with_their_own_payload_rules() {
    assert_eq!(
        record([
            b"\x1b]2;\xe7\xbb\x88\xe7\xab\xaf\x07\x1b]0;test\r\x1b\\\x1bP$qm\x1b\\\x1bP=1s\x1b\\"
                .as_slice()
        ]),
        [
            Recorded::Osc("2;终端".as_bytes().to_vec(), StringTerminator::Bell),
            Recorded::Osc(b"0;test".to_vec(), StringTerminator::St),
            Recorded::Dcs(
                RecordedSequence {
                    private: None,
                    parameters: vec![],
                    intermediates: vec![b'$'],
                    final_byte: b'q',
                },
                b"m".to_vec(),
            ),
            Recorded::Dcs(
                RecordedSequence {
                    private: Some(b'='),
                    parameters: vec![(Some(1), vec![])],
                    intermediates: vec![],
                    final_byte: b's',
                },
                vec![],
            ),
        ]
    );
}

#[test]
fn strips_embedded_c0_in_osc_preserves_c0_in_dcs_and_executes_c0_in_csi() {
    assert_eq!(
        record([b"\x1b]2;a\rb\x07\x1bPq\x07a\x7f\x1b\\\x1b[1\x07;2H".as_slice()]),
        [
            Recorded::Osc(b"2;ab".to_vec(), StringTerminator::Bell),
            Recorded::Dcs(
                RecordedSequence {
                    private: None,
                    parameters: vec![],
                    intermediates: vec![],
                    final_byte: b'q',
                },
                b"\x07a".to_vec(),
            ),
            Recorded::Execute(BEL),
            Recorded::Csi(RecordedSequence {
                private: None,
                parameters: vec![(Some(1), vec![]), (Some(2), vec![])],
                intermediates: vec![],
                final_byte: b'H',
            }),
        ]
    );
}

#[test]
fn ignores_malformed_headers_unsupported_strings_and_raw_c1() {
    assert_eq!(
        record([b"\x1b[1?2HX\x1b[ 1AY\x1bP:1qignored\x1b\\Z\x1b_hidden\x1b\\\x9bM".as_slice()]),
        [
            Recorded::Print('X'),
            Recorded::Print('Y'),
            Recorded::Print('Z'),
            Recorded::Print('M'),
        ]
    );
}

#[test]
fn never_dispatches_cancelled_or_unfinished_strings() {
    assert_eq!(
        record([
            b"\x1b]52;c;ignored\x18X\x1bP$qm\x1aY\x1b]0;ignored\x1b[5nZ\x1b]2;unfinished\x1b"
                .as_slice()
        ]),
        [
            Recorded::Execute(CAN),
            Recorded::Print('X'),
            Recorded::Execute(SUB),
            Recorded::Print('Y'),
            Recorded::Csi(RecordedSequence {
                private: None,
                parameters: vec![(Some(5), vec![])],
                intermediates: vec![],
                final_byte: b'n',
            }),
            Recorded::Print('Z'),
        ]
    );
}

#[test]
fn rejects_numeric_overflow_and_excess_fields_without_truncating_sequences() {
    for header in [
        b"4294967296m".as_slice(),
        b"1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1m",
        b"1:::::::::::::::::m",
        b"?    p",
    ] {
        assert_eq!(record([b"\x1b[", header, b"X"]), [Recorded::Print('X')]);
    }

    assert_eq!(
        record([b"\x1b[4294967295m".as_slice()]),
        [Recorded::Csi(RecordedSequence {
            private: None,
            parameters: vec![(Some(u32::MAX), vec![])],
            intermediates: vec![],
            final_byte: b'm',
        })]
    );
}

#[test]
fn applies_payload_limits_without_committing_prefixes_or_swallowing_following_text() {
    for (header, bound, end) in [
        (
            b"\x1b]52;c;".as_slice(),
            MAX_OSC_BYTES - 5,
            b"\x07".as_slice(),
        ),
        (b"\x1bPq".as_slice(), MAX_DCS_BYTES, b"\x1b\\".as_slice()),
    ] {
        let max_payload = vec![b'A'; bound];
        let exact = record([header, &max_payload, end]);
        match exact.as_slice() {
            [Recorded::Osc(payload, _)] => assert_eq!(payload.len(), MAX_OSC_BYTES),
            [Recorded::Dcs(_, payload)] => assert_eq!(payload.len(), MAX_DCS_BYTES),
            _ => panic!("expected one complete control string"),
        }

        assert_eq!(
            record([header, &max_payload, b"A", end, b"X"]),
            [Recorded::Print('X')]
        );
    }
}

#[test]
fn replaces_invalid_utf8_and_reprocesses_the_interrupting_ascii_byte() {
    assert_eq!(
        record([b"\xe0\x80\x80\xed\xa0\x80\xf4\x90\x80\x80\xe7A\xf0\x9f".as_slice()]),
        [
            Recorded::Print('\u{fffd}'),
            Recorded::Print('\u{fffd}'),
            Recorded::Print('\u{fffd}'),
            Recorded::Print('\u{fffd}'),
            Recorded::Print('A'),
            Recorded::Print('\u{fffd}'),
        ]
    );
}

#[test]
fn finishes_each_stream_independently() {
    let mut parser = Parser::default();
    let mut events = Vec::<Recorded>::new();
    let mut emit = |event: Event<'_>| events.push(event.into());
    parser.feed(b"\x1b[1", &mut emit);
    parser.finish(&mut emit);
    parser.feed(b"m\xf0", &mut emit);
    parser.finish(&mut emit);
    parser.finish(&mut emit);
    assert_eq!(events, [Recorded::Print('m'), Recorded::Print('\u{fffd}')]);
}

#[test]
fn all_fragmentations_of_short_streams_produce_the_same_events() {
    for bytes in [
        "x终👩e\u{301}".as_bytes(),
        b"\x1b[38:2::1:2:3m",
        b"\x1b[?25$pA",
        b"\x1b]2;\xe7\xbb\x88\x1b\\",
        b"\x1bP$qm\x1b\\",
        b"\xe7\xbb\x1b[5n\x1b]2;!\x1aZ",
    ] {
        let expected = record([bytes]);
        for boundaries in 0..(1 << (bytes.len() - 1)) {
            let mut start = 0;
            let mut chunks = Vec::new();
            for end in 1..bytes.len() {
                if boundaries & (1 << (end - 1)) != 0 {
                    chunks.push(&bytes[start..end]);
                    start = end;
                }
            }
            chunks.push(&bytes[start..]);
            assert_eq!(
                record(chunks),
                expected,
                "bytes {bytes:?}, cuts {boundaries:b}"
            );
        }
    }
}

#[test]
fn arbitrary_byte_streams_are_fragmentation_invariant() {
    let mut seed = 0xc1a0_712e_u32;
    let mut bytes = [0_u8; 1024];
    for _ in 0..32 {
        for byte in &mut bytes {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *byte = seed as u8;
        }
        let expected = record([bytes.as_slice()]);
        for chunk_size in [1, 2, 3, 7, 64, 123] {
            assert_eq!(record(bytes.chunks(chunk_size)), expected);
        }
    }
}
