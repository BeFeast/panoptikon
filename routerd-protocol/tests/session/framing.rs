use routerd_protocol::common::FrameLimit;
use routerd_protocol::framing::{encode_frame, FrameDecoder, HEADER_BYTES};
use routerd_protocol::{CoreFrame, ErrorCode, ProtocolError, RouterdFrame};

use crate::support::*;

/// Payloads found before the first error, and how the stream ended.
fn decode_all(chunks: &[&[u8]], limit: FrameLimit) -> (Vec<Vec<u8>>, Result<(), ProtocolError>) {
    let mut decoder = FrameDecoder::new(limit);
    let mut payloads = Vec::new();
    for chunk in chunks {
        let mut input = *chunk;
        loop {
            match decoder.decode(&mut input) {
                Ok(Some(payload)) => payloads.push(payload),
                Ok(None) => break,
                Err(error) => {
                    assert_eq!(decoder.finish(), Err(error.clone()));
                    return (payloads, Err(error));
                }
            }
        }
        assert!(input.is_empty());
    }
    (payloads, decoder.finish())
}

#[test]
fn a_frame_is_a_big_endian_length_and_the_payload() {
    assert_eq!(encode_frame(b"{}", LIMIT).unwrap(), b"\0\0\0\x02{}");
    let long = encode_frame(&[b' '; 0x0102], LIMIT).unwrap();
    assert_eq!(long[..HEADER_BYTES], [0, 0, 1, 2]);
}

#[test]
fn encoding_refuses_empty_and_oversized_payloads() {
    let max = FrameLimit::MIN.get() as usize;
    assert!(encode_frame(&vec![b' '; max], FrameLimit::MIN).is_ok());
    let error = encode_frame(&vec![b' '; max + 1], FrameLimit::MIN).unwrap_err();
    assert_eq!(error.code, ErrorCode::TooLarge);
    let error = encode_frame(b"", LIMIT).unwrap_err();
    assert_eq!(error.code, ErrorCode::BadFrame);
}

#[test]
fn chunk_boundaries_do_not_matter() {
    let mut expected: Vec<Vec<u8>> = fixtures("valid/core")
        .into_iter()
        .map(|(_, value)| value.to_string().into_bytes())
        .collect();
    expected.push(vec![b' '; FrameLimit::MIN.get() as usize]);
    expected.push(b"1".to_vec());
    let stream: Vec<u8> = expected
        .iter()
        .flat_map(|payload| encode_frame(payload, FrameLimit::MIN).unwrap())
        .collect();

    let check = |chunks: &[&[u8]], case: &str| {
        let (payloads, end) = decode_all(chunks, FrameLimit::MIN);
        assert!(payloads == expected, "{case}");
        assert_eq!(end, Ok(()), "{case}");
    };
    check(&[&stream], "one buffer");
    check(&stream.chunks(1).collect::<Vec<_>>(), "single bytes");
    for size in 2..=9 {
        let chunks: Vec<_> = stream.chunks(size).collect();
        check(&chunks, &format!("chunks of {size}"));
    }
    for seed in 0..200 {
        let mut rng = Rng(seed);
        let max = [3, 50, 5000][seed as usize % 3];
        check(&rng.chunks(&stream, max), &format!("seed {seed}"));
    }
}

#[test]
fn every_two_part_split_of_two_frames_decodes() {
    let stream = [wire("{\"a\":1}"), wire("[]")].concat();
    for at in 0..=stream.len() {
        let (payloads, end) = decode_all(&[&stream[..at], &stream[at..]], LIMIT);
        assert_eq!(payloads, [&b"{\"a\":1}"[..], b"[]"], "split at {at}");
        assert_eq!(end, Ok(()));
    }
}

#[test]
fn a_bad_length_is_refused_at_the_header() {
    let min = FrameLimit::MIN.get();
    for (length, limit) in [
        (0, LIMIT),
        (min + 1, FrameLimit::MIN),
        (LIMIT.get() + 1, LIMIT),
        (u32::MAX, LIMIT),
    ] {
        // A good frame in front shows that the decoder keeps what was complete.
        let stream = [wire("{}"), length.to_be_bytes().to_vec()].concat();
        for chunks in [vec![&stream[..]], stream.chunks(1).collect()] {
            let (payloads, end) = decode_all(&chunks, limit);
            assert_eq!(payloads, [b"{}"], "{length}");
            assert_eq!(end.unwrap_err().code, ErrorCode::BadFrame, "{length}");
        }
    }
}

#[test]
fn the_decoder_does_not_resume_after_an_error() {
    let mut decoder = FrameDecoder::new(LIMIT);
    let error = decoder.decode(&mut &[0; 4][..]).unwrap_err();
    let good = wire("{}");
    assert_eq!(decoder.decode(&mut &good[..]), Err(error));
}

#[test]
fn a_truncated_stream_is_noticed_at_every_position() {
    let frame = wire("{\"a\":1}");
    for at in 0..=frame.len() {
        let (payloads, end) = decode_all(&[&frame[..at]], LIMIT);
        let whole = at == frame.len();
        assert_eq!(payloads.len(), usize::from(whole), "{at}");
        assert_eq!(end.is_ok(), whole || at == 0, "{at}");
    }
}

#[test]
fn payloads_that_are_not_strict_json_objects_are_bad_frames() {
    for payload in [
        &b"\xff\xfe"[..],
        b"{\"kind\":\"ping\",\"nonce\":1,\"\xc3\x28\":1}",
        b"{\"kind\":\"close\",\"code\":\"shutdown\",\"message\":\"\xc0\xaf\"}",
        b"\xef\xbb\xbf{\"kind\":\"ping\",\"nonce\":1}",
        br#"{"kind":"ping","nonce":1,"nonce":1}"#,
        br#"{"kind":"ping","kind":"ping","nonce":1}"#,
        br#"{"kind":"ping","nonce":1}{}"#,
        br#"{"kind":"ping","nonce":1"#,
        br#"{"kind":"ping","nonce":9007199254740992}"#,
        br#"{"nonce":1}"#,
        br#"{"kind":1}"#,
        b"[]",
        b"null",
        b" ",
    ] {
        let stream = encode_frame(payload, LIMIT).unwrap();
        let (payloads, end) = decode_all(&[&stream], LIMIT);
        assert_eq!((payloads.len(), end), (1, Ok(())));
        let text = String::from_utf8_lossy(payload);
        let error = CoreFrame::decode(&payloads[0], LIMIT).unwrap_err();
        assert_eq!(error.code, ErrorCode::BadFrame, "{text}");
        let error = RouterdFrame::decode(&payloads[0], LIMIT).unwrap_err();
        assert_eq!(error.code, ErrorCode::BadFrame, "{text}");
    }
}
