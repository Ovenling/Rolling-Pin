//! Small, bounded messages over the private per-user control socket.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::path::PathBuf;

pub const MAX_FRAME_BYTES: usize = 64 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    Pin {
        path: PathBuf,
        #[cfg(windows)]
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clipboard: bool,
        output: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        width: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        height: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
    },
    Status {},
    Close {
        id: uuid::Uuid,
    },
    CloseAll {},
    PinClipboard {},
    Interactive {},
    CaptureHold {},
    ToggleVisibility {},
    Hide {},
    Show {},
    Reload {},
    Quit {},
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub result: Value,
    pub error: Option<String>,
}

impl Response {
    pub fn from_result(result: Result<Value, String>) -> Self {
        match result {
            Ok(result) => Self {
                ok: true,
                result,
                error: None,
            },
            Err(error) => Self {
                ok: false,
                result: Value::Null,
                error: Some(error),
            },
        }
    }
}

pub fn read_frame(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    read_frame_timeout(reader, std::time::Duration::from_secs(2))
}

pub fn read_frame_timeout(
    reader: &mut impl Read,
    timeout: std::time::Duration,
) -> io::Result<Vec<u8>> {
    let start = std::time::Instant::now();
    let mut bytes = Vec::new();
    for _ in 0..=MAX_FRAME_BYTES {
        if start.elapsed() >= timeout {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "control message deadline expired",
            ));
        }
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            return Ok(bytes);
        }
        bytes.push(byte[0]);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "control message exceeds 64 KiB",
    ))
}

pub fn write_frame(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "control message exceeds 64 KiB",
        ));
    }
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pin_geometry_is_optional_and_strict() {
        for input in [
            serde_json::json!({"command":"pin", "path":"/image.png", "output":null}),
            serde_json::json!({"command":"pin", "path":"/image.png", "output":"DP-1", "width":320.5, "height":200.0, "x":-1920.25, "y":40.0}),
        ] {
            let request: Request = serde_json::from_value(input.clone()).unwrap();
            assert_eq!(serde_json::to_value(request).unwrap(), input);
        }
        assert!(
            serde_json::from_value::<Request>(serde_json::json!({
                "command":"pin", "path":"/image.png", "width":"100"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<Request>(serde_json::json!({
                "command":"pin", "path":"/image.png", "position":100
            }))
            .is_err()
        );
    }

    #[test]
    fn capture_hold_is_a_strict_socket_scoped_request() {
        let request = serde_json::from_str::<Request>(r#"{"command":"capture-hold"}"#)
            .expect("capture exclusion must be supported");
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({"command":"capture-hold"})
        );
        assert!(
            serde_json::from_str::<Request>(r#"{"command":"capture-hold","hidden":true}"#).is_err()
        );
    }

    #[test]
    fn messages_must_be_complete_and_bounded() {
        assert_eq!(read_frame(&mut &b"hello\nignored"[..]).unwrap(), b"hello");
        assert!(read_frame(&mut &b"unterminated"[..]).is_err());
        assert!(read_frame(&mut &vec![b'x'; MAX_FRAME_BYTES + 1][..]).is_err());
        assert!(serde_json::from_slice::<Request>(b"{\"command\":\"capture\"}").is_err());
        assert!(
            serde_json::from_slice::<Request>(b"{\"command\":\"status\",\"extra\":true}").is_err()
        );
    }
}
