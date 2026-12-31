//! One native port carries one image. Acknowledge each offset before
//! accepting the next fixed-size base64 frame to bound browser buffering.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::io::{self, Read, Write};

const CHUNK: usize = 384 * 1024;
pub const LIMIT: usize = 64 * 1024 * 1024;

pub fn receive(
    mut reader: impl Read,
    mut writer: impl Write,
    size: usize,
    mut output: impl Write,
) -> io::Result<()> {
    if !(1..=LIMIT).contains(&size) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut offset = 0;
    let mut frame = Vec::new();
    let mut decoded = Vec::new();
    while offset < size {
        let ack = format!(r#"{{"offset":{offset}}}"#);
        writer.write_all(
            &u32::try_from(ack.len())
                .map_err(io::Error::other)?
                .to_ne_bytes(),
        )?;
        writer.write_all(ack.as_bytes())?;
        writer.flush()?;
        let mut header = [0; 4];
        reader.read_exact(&mut header)?;
        let expected = (size - offset).min(CHUNK);
        let len = u32::from_ne_bytes(header) as usize;
        // A JSON string with unescaped standard base64 characters.
        if len != expected.div_ceil(3) * 4 + 2 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        frame.resize(len, 0);
        reader.read_exact(&mut frame)?;
        decoded.clear();
        if frame[0] != b'"'
            || frame[len - 1] != b'"'
            || STANDARD
                .decode_vec(&frame[1..len - 1], &mut decoded)
                .is_err()
            || decoded.len() != expected
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        output.write_all(&decoded)?;
        offset += expected;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(data: &[u8]) -> Vec<u8> {
        let text = format!("\"{}\"", STANDARD.encode(data));
        let mut message = u32::try_from(text.len()).unwrap().to_ne_bytes().to_vec();
        message.extend_from_slice(text.as_bytes());
        message
    }

    #[test]
    fn binary_chunks_are_acknowledged_and_reassembled_exactly() {
        let bytes = vec![0xff; CHUNK + 2];
        let frames: Vec<u8> = bytes.chunks(CHUNK).flat_map(frame).collect();
        let mut replies = Vec::new();
        let mut image = Vec::new();
        receive(&frames[..], &mut replies, bytes.len(), &mut image).unwrap();
        assert_eq!(image, bytes);
        let mut remaining = replies.as_slice();
        for offset in [0, CHUNK] {
            let size = u32::from_ne_bytes(remaining[..4].try_into().unwrap()) as usize;
            assert_eq!(
                &remaining[4..4 + size],
                format!(r#"{{"offset":{offset}}}"#).as_bytes()
            );
            remaining = &remaining[4 + size..];
        }
        assert!(remaining.is_empty());
    }

    #[test]
    fn invalid_transfers_fail_closed() {
        let mut corrupt = frame(b"x");
        corrupt[5] = b'?';
        for (size, message) in [
            (0, vec![]),
            (LIMIT + 1, vec![]),
            (1, corrupt),
            (2, frame(b"x")),
            (1, frame(b"ab")),
            (1, u32::MAX.to_ne_bytes().to_vec()),
            (CHUNK + 1, frame(&vec![1; CHUNK])),
        ] {
            assert!(receive(&message[..], io::sink(), size, io::sink()).is_err());
        }
    }
}
