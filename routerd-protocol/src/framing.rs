//! Length-prefixed frames on a byte stream.
//!
//! A frame is a 4-byte big-endian length followed by one UTF-8 JSON object. This
//! module only finds the payloads. [`CoreFrame::decode`] and [`RouterdFrame::decode`]
//! check what is in them, including the UTF-8.
//!
//! [`CoreFrame::decode`]: crate::CoreFrame::decode
//! [`RouterdFrame::decode`]: crate::RouterdFrame::decode

use std::fmt;

use crate::common::{ErrorCode, FrameLimit, ProtocolError};

/// Size of the length in front of each payload.
pub const HEADER_BYTES: usize = 4;

/// Put the length in front of a payload. `limit` is what the receiver accepts.
pub fn encode_frame(payload: &[u8], limit: FrameLimit) -> Result<Vec<u8>, ProtocolError> {
    if payload.is_empty() {
        return Err(ProtocolError::new(
            ErrorCode::BadFrame,
            "a frame cannot be empty",
        ));
    }
    let length = u32::try_from(payload.len())
        .ok()
        .filter(|length| *length <= limit.get())
        .ok_or_else(|| {
            ProtocolError::new(ErrorCode::TooLarge, "the frame is longer than the limit")
        })?;
    let mut frame = Vec::with_capacity(HEADER_BYTES + payload.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

/// Finds frames in a byte stream that arrives in pieces of any size.
///
/// It holds at most one incomplete frame. Memory grows with the bytes that arrived,
/// not with the length the peer announced.
pub struct FrameDecoder {
    limit: FrameLimit,
    header: [u8; HEADER_BYTES],
    header_len: usize,
    payload: Vec<u8>,
    failed: Option<ProtocolError>,
}

/// Leaves out the payload, which must not end up in a log.
impl fmt::Debug for FrameDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameDecoder")
            .field("limit", &self.limit)
            .field("buffered", &(self.header_len + self.payload.len()))
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

/// Split at most `max` bytes off the front of `input`.
fn take<'a>(input: &mut &'a [u8], max: usize) -> &'a [u8] {
    let (taken, rest) = input.split_at(max.min(input.len()));
    *input = rest;
    taken
}

impl FrameDecoder {
    /// `limit` is the frame size this side announced.
    pub fn new(limit: FrameLimit) -> Self {
        Self {
            limit,
            header: [0; HEADER_BYTES],
            header_len: 0,
            payload: Vec::new(),
            failed: None,
        }
    }

    /// Take bytes from the front of `input` until one payload is complete.
    ///
    /// Call it again while it returns a payload. `None` means that all of `input` is
    /// used and more is needed. After an error the position in the stream is lost, so
    /// every later call returns the same error.
    pub fn decode(&mut self, input: &mut &[u8]) -> Result<Option<Vec<u8>>, ProtocolError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let result = self.advance(input);
        self.failed = result.as_ref().err().cloned();
        result
    }

    fn advance(&mut self, input: &mut &[u8]) -> Result<Option<Vec<u8>>, ProtocolError> {
        if self.header_len < HEADER_BYTES {
            let part = take(input, HEADER_BYTES - self.header_len);
            self.header[self.header_len..][..part.len()].copy_from_slice(part);
            self.header_len += part.len();
            if self.header_len < HEADER_BYTES {
                return Ok(None);
            }
            self.check_length()?;
        }
        let length = u32::from_be_bytes(self.header) as usize;
        self.payload
            .extend_from_slice(take(input, length - self.payload.len()));
        if self.payload.len() < length {
            return Ok(None);
        }
        self.header_len = 0;
        Ok(Some(std::mem::take(&mut self.payload)))
    }

    /// Runs as soon as the header is complete, before any payload byte is stored.
    fn check_length(&self) -> Result<(), ProtocolError> {
        let bad = |message: &str| Err(ProtocolError::new(ErrorCode::BadFrame, message));
        match u32::from_be_bytes(self.header) {
            0 => bad("a frame cannot be empty"),
            length if length > self.limit.get() => bad("the frame is longer than the limit"),
            _ => Ok(()),
        }
    }

    /// Check that the stream may end here, which is only between two frames.
    pub fn finish(&self) -> Result<(), ProtocolError> {
        match &self.failed {
            Some(error) => Err(error.clone()),
            None if self.header_len > 0 => Err(ProtocolError::new(
                ErrorCode::BadFrame,
                "the stream ended inside a frame",
            )),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_announced_length_allocates_nothing() {
        let mut decoder = FrameDecoder::new(FrameLimit::MAX);
        let header = FrameLimit::MAX.get().to_be_bytes();
        assert_eq!(decoder.decode(&mut &header[..]), Ok(None));
        assert_eq!(decoder.payload.capacity(), 0);
        assert_eq!(decoder.decode(&mut &b"{"[..]), Ok(None));
        assert!(decoder.payload.capacity() < 1024);
    }

    #[test]
    fn an_oversized_length_is_refused_before_its_payload() {
        let mut decoder = FrameDecoder::new(FrameLimit::MIN);
        let mut bytes = (FrameLimit::MIN.get() + 1).to_be_bytes().to_vec();
        bytes.extend_from_slice(&[b' '; 100]);
        let mut input = &bytes[..];
        let error = decoder.decode(&mut input).unwrap_err();
        assert_eq!(error.code, ErrorCode::BadFrame);
        assert_eq!(input.len(), 100);
        assert_eq!(decoder.payload.capacity(), 0);
    }
}
