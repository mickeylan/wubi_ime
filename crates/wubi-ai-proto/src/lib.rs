//! Message framing between the IME (`wubi_tsf.dll`, client) and the local AI
//! process (`wubi-ai.exe`, server) over a per-user named pipe.
//!
//! Every message is one frame: a little-endian `u32` payload length followed by
//! the payload. The payload starts with [`MAGIC`], [`VERSION`] and a kind byte;
//! strings are a `u32` byte length plus UTF-8. Nothing here logs or keeps text.

use std::io::{self, Read, Write};

pub mod commands;

#[cfg(windows)]
pub mod win;

pub const MAGIC: [u8; 2] = *b"WA";
pub const VERSION: u8 = 1;
/// Largest accepted payload. Selections beyond this are refused, not truncated.
pub const MAX_FRAME: usize = 256 * 1024;
/// Largest source text the client may send (bytes of UTF-8).
pub const MAX_TEXT: usize = 32 * 1024;
/// OCR question input is bounded separately from the recognized source text.
pub const MAX_QUESTION: usize = 2048;

const KIND_PING: u8 = 1;
const KIND_TRANSLATE: u8 = 2;
const KIND_RELEASE: u8 = 3;
const KIND_EXECUTE: u8 = 4;
const KIND_CANCEL: u8 = 5;
const KIND_OCR_QUESTION: u8 = 6;
const KIND_PONG: u8 = 0x81;
const KIND_TEXT: u8 = 0x82;
const KIND_ERROR: u8 = 0x83;
const KIND_RELEASED: u8 = 0x84;

/// Name of the pipe for the user with this string SID, e.g. `S-1-5-21-...`.
pub fn pipe_name(user_sid: &str) -> String {
    format!(r"\\.\pipe\WubiIME.AI.{user_sid}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Chinese text goes to English, everything else to Chinese.
    Auto,
    /// A language name as the model prompt expects it, e.g. `英语`.
    Lang(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Ping,
    Translate {
        id: u32,
        target: Target,
        text: String,
    },
    /// Execute the catalog entry identified by `command` against source text.
    Execute {
        id: u32,
        command: String,
        text: String,
    },
    /// Text-only question answering; never contains image pixels or a file path.
    OcrQuestion {
        id: u32,
        text: String,
        question: String,
    },
    /// Cancel the in-flight request with this ID. Acknowledged with `Released`.
    Cancel {
        id: u32,
    },
    /// Free the loaded model now and do not preload it again until the next
    /// translation. Only the settings app sends this.
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// No model configured, or the file failed to load.
    NoModel = 1,
    /// Another request is running; the client should not queue behind it.
    Busy = 2,
    TooLong = 3,
    Failed = 4,
    BadRequest = 5,
    /// The model is still loading; try again shortly.
    Loading = 6,
}

impl ErrorCode {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::NoModel,
            2 => Self::Busy,
            3 => Self::TooLong,
            4 => Self::Failed,
            5 => Self::BadRequest,
            6 => Self::Loading,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Pong { model_ready: bool },
    Text { id: u32, text: String },
    Error { id: u32, code: ErrorCode },
    Released { model_ready: bool },
}

#[derive(Debug)]
pub enum ProtoError {
    Io(io::Error),
    /// The frame is larger than [`MAX_FRAME`].
    TooLarge(usize),
    /// Wrong magic or version, unknown kind, bad UTF-8, or trailing bytes.
    Malformed(&'static str),
}

impl From<io::Error> for ProtoError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "pipe I/O: {e}"),
            Self::TooLarge(n) => write!(f, "frame of {n} bytes exceeds {MAX_FRAME}"),
            Self::Malformed(why) => write!(f, "malformed frame: {why}"),
        }
    }
}

impl std::error::Error for ProtoError {}

pub fn write_request(w: &mut impl Write, req: &Request) -> Result<(), ProtoError> {
    let mut p = header(match req {
        Request::Ping => KIND_PING,
        Request::Translate { .. } => KIND_TRANSLATE,
        Request::Execute { .. } => KIND_EXECUTE,
        Request::Cancel { .. } => KIND_CANCEL,
        Request::OcrQuestion { .. } => KIND_OCR_QUESTION,
        Request::Release => KIND_RELEASE,
    });
    match req {
        Request::Translate { id, target, text } => {
            validate_text(text)?;
            p.extend_from_slice(&id.to_le_bytes());
            put_str(
                &mut p,
                match target {
                    Target::Auto => "",
                    Target::Lang(lang) => lang,
                },
            );
            put_str(&mut p, text);
        }
        Request::Execute { id, command, text } => {
            validate_command(command)?;
            validate_text(text)?;
            p.extend_from_slice(&id.to_le_bytes());
            put_str(&mut p, command);
            put_str(&mut p, text);
        }
        Request::OcrQuestion { id, text, question } => {
            validate_ocr_question(text, question)?;
            p.extend_from_slice(&id.to_le_bytes());
            put_str(&mut p, text);
            put_str(&mut p, question);
        }
        Request::Cancel { id } => p.extend_from_slice(&id.to_le_bytes()),
        Request::Ping | Request::Release => {}
    }
    write_frame(w, &p)
}

pub fn read_request(r: &mut impl Read) -> Result<Request, ProtoError> {
    let payload = read_frame(r)?;
    let mut c = Cursor::open(&payload)?;
    let req = match c.kind {
        KIND_PING => Request::Ping,
        KIND_RELEASE => Request::Release,
        KIND_TRANSLATE => {
            let id = c.u32()?;
            let lang = c.str()?;
            let text = c.str()?;
            validate_text(&text)?;
            let target = if lang.is_empty() {
                Target::Auto
            } else {
                Target::Lang(lang)
            };
            Request::Translate { id, target, text }
        }
        KIND_EXECUTE => {
            let id = c.u32()?;
            let command = c.str()?;
            let text = c.str()?;
            validate_command(&command)?;
            validate_text(&text)?;
            Request::Execute { id, command, text }
        }
        KIND_OCR_QUESTION => {
            let id = c.u32()?;
            let text = c.str()?;
            let question = c.str()?;
            validate_ocr_question(&text, &question)?;
            Request::OcrQuestion { id, text, question }
        }
        KIND_CANCEL => Request::Cancel { id: c.u32()? },
        _ => return Err(ProtoError::Malformed("unknown request kind")),
    };
    c.finish()?;
    Ok(req)
}

pub fn write_response(w: &mut impl Write, resp: &Response) -> Result<(), ProtoError> {
    let p = match resp {
        Response::Pong { model_ready } => {
            let mut p = header(KIND_PONG);
            p.push(*model_ready as u8);
            p
        }
        Response::Text { id, text } => {
            let mut p = header(KIND_TEXT);
            p.extend_from_slice(&id.to_le_bytes());
            put_str(&mut p, text);
            p
        }
        Response::Error { id, code } => {
            let mut p = header(KIND_ERROR);
            p.extend_from_slice(&id.to_le_bytes());
            p.push(*code as u8);
            p
        }
        Response::Released { model_ready } => {
            let mut p = header(KIND_RELEASED);
            p.push(*model_ready as u8);
            p
        }
    };
    write_frame(w, &p)
}

pub fn read_response(r: &mut impl Read) -> Result<Response, ProtoError> {
    let payload = read_frame(r)?;
    let mut c = Cursor::open(&payload)?;
    let resp = match c.kind {
        KIND_PONG => Response::Pong {
            model_ready: c.u8()? != 0,
        },
        KIND_TEXT => Response::Text {
            id: c.u32()?,
            text: c.str()?,
        },
        KIND_ERROR => {
            let id = c.u32()?;
            let code =
                ErrorCode::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown error code"))?;
            Response::Error { id, code }
        }
        KIND_RELEASED => Response::Released {
            model_ready: c.u8()? != 0,
        },
        _ => return Err(ProtoError::Malformed("unknown response kind")),
    };
    c.finish()?;
    Ok(resp)
}

fn validate_text(text: &str) -> Result<(), ProtoError> {
    if text.len() > MAX_TEXT {
        Err(ProtoError::TooLarge(text.len()))
    } else {
        Ok(())
    }
}

pub fn validate_ocr_question(text: &str, question: &str) -> Result<(), ProtoError> {
    validate_text(text)?;
    if question.len() > MAX_QUESTION {
        return Err(ProtoError::TooLarge(question.len()));
    }
    if [text, question].iter().any(|v| v.trim().is_empty() || v.contains('\0')) {
        return Err(ProtoError::Malformed("invalid OCR question"));
    }
    Ok(())
}

fn validate_command(command: &str) -> Result<(), ProtoError> {
    if command.len() > commands::MAX_ID_BYTES {
        return Err(ProtoError::TooLarge(command.len()));
    }
    if !command
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_lowercase)
        || !command
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    {
        return Err(ProtoError::Malformed("invalid command ID"));
    }
    Ok(())
}

fn header(kind: u8) -> Vec<u8> {
    vec![MAGIC[0], MAGIC[1], VERSION, kind]
}

fn put_str(p: &mut Vec<u8>, s: &str) {
    p.extend_from_slice(&(s.len() as u32).to_le_bytes());
    p.extend_from_slice(s.as_bytes());
}

fn write_frame(w: &mut impl Write, payload: &[u8]) -> Result<(), ProtoError> {
    if payload.len() > MAX_FRAME {
        return Err(ProtoError::TooLarge(payload.len()));
    }
    // One write per frame: message-mode pipes deliver it as a single message.
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    w.write_all(&frame)?;
    w.flush()?;
    Ok(())
}

fn read_frame(r: &mut impl Read) -> Result<Vec<u8>, ProtoError> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(ProtoError::TooLarge(len));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(payload)
}

struct Cursor<'a> {
    rest: &'a [u8],
    kind: u8,
}

impl<'a> Cursor<'a> {
    fn open(payload: &'a [u8]) -> Result<Self, ProtoError> {
        match payload {
            [m0, m1, v, kind, rest @ ..] if [*m0, *m1] == MAGIC => {
                if *v != VERSION {
                    return Err(ProtoError::Malformed("unsupported version"));
                }
                Ok(Self { rest, kind: *kind })
            }
            _ => Err(ProtoError::Malformed("bad magic")),
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtoError> {
        if self.rest.len() < n {
            return Err(ProtoError::Malformed("truncated"));
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, ProtoError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, ProtoError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn str(&mut self) -> Result<String, ProtoError> {
        let n = self.u32()? as usize;
        let bytes = self.take(n)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| ProtoError::Malformed("bad UTF-8"))
    }

    fn finish(self) -> Result<(), ProtoError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(ProtoError::Malformed("trailing bytes"))
        }
    }
}

/// True when `text` reads as Chinese: CJK ideographs outnumber Latin letters.
pub fn is_mostly_chinese(text: &str) -> bool {
    let (mut han, mut latin) = (0usize, 0usize);
    for ch in text.chars() {
        if matches!(ch, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{2FA1F}')
        {
            han += 1;
        } else if ch.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    han > 0 && han * 2 >= latin
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip_request(req: Request) {
        let mut buf = Vec::new();
        write_request(&mut buf, &req).unwrap();
        assert_eq!(read_request(&mut buf.as_slice()).unwrap(), req);
    }

    fn round_trip_response(resp: Response) {
        let mut buf = Vec::new();
        write_response(&mut buf, &resp).unwrap();
        assert_eq!(read_response(&mut buf.as_slice()).unwrap(), resp);
    }

    #[test]
    fn requests_and_responses_round_trip() {
        round_trip_request(Request::Ping);
        round_trip_request(Request::Release);
        round_trip_request(Request::Cancel { id: 9 });
        round_trip_request(Request::Execute {
            id: 8,
            command: "builtin.polish".into(),
            text: "润色我".into(),
        });
        round_trip_request(Request::Translate {
            id: 7,
            target: Target::Auto,
            text: "你好，世界".into(),
        });
        round_trip_request(Request::Translate {
            id: u32::MAX,
            target: Target::Lang("英语".into()),
            text: String::new(),
        });
        round_trip_response(Response::Pong { model_ready: true });
        round_trip_response(Response::Pong { model_ready: false });
        round_trip_response(Response::Released { model_ready: false });
        round_trip_response(Response::Text {
            id: 7,
            text: "Hello, world 🌏".into(),
        });
        for code in [
            ErrorCode::NoModel,
            ErrorCode::Busy,
            ErrorCode::TooLong,
            ErrorCode::Failed,
            ErrorCode::BadRequest,
            ErrorCode::Loading,
        ] {
            round_trip_response(Response::Error { id: 3, code });
        }
    }

    #[test]
    fn ocr_question_round_trip_and_bounds() {
        round_trip_request(Request::OcrQuestion {
            id: 42, text: "合成 OCR 内容".into(), question: "要点是什么？".into(),
        });
        round_trip_request(Request::OcrQuestion {
            id: 43, text: "x".repeat(MAX_TEXT), question: "q".repeat(MAX_QUESTION),
        });
        for (text, question) in [
            ("".into(), "问题".into()),
            ("文字".into(), " \n".into()),
            ("文字\0".into(), "问题".into()),
            ("文字".into(), "问题\0".into()),
            ("x".repeat(MAX_TEXT + 1), "q".into()),
            ("x".into(), "q".repeat(MAX_QUESTION + 1)),
        ] {
            let req = Request::OcrQuestion { id: 1, text: text.clone(), question: question.clone() };
            assert!(write_request(&mut Vec::new(), &req).is_err());
            // A manually encoded frame must pass the same checks on receipt.
            let mut p = header(KIND_OCR_QUESTION);
            p.extend_from_slice(&1u32.to_le_bytes());
            put_str(&mut p, &text);
            put_str(&mut p, &question);
            assert!(read_request(&mut frame(&p).as_slice()).is_err());
        }
    }

    #[test]
    fn consecutive_frames_read_in_order() {
        let mut buf = Vec::new();
        write_response(
            &mut buf,
            &Response::Text {
                id: 1,
                text: "a".into(),
            },
        )
        .unwrap();
        write_response(
            &mut buf,
            &Response::Error {
                id: 2,
                code: ErrorCode::NoModel,
            },
        )
        .unwrap();
        let mut r = buf.as_slice();
        assert_eq!(
            read_response(&mut r).unwrap(),
            Response::Text {
                id: 1,
                text: "a".into()
            }
        );
        assert_eq!(
            read_response(&mut r).unwrap(),
            Response::Error {
                id: 2,
                code: ErrorCode::NoModel
            }
        );
        assert!(matches!(read_response(&mut r), Err(ProtoError::Io(_))));
    }

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut f = (payload.len() as u32).to_le_bytes().to_vec();
        f.extend_from_slice(payload);
        f
    }

    #[test]
    fn bad_input_is_rejected() {
        let malformed = |bytes: Vec<u8>| {
            matches!(
                read_request(&mut bytes.as_slice()),
                Err(ProtoError::Malformed(_))
            )
        };
        assert!(malformed(frame(b"XX\x01\x01")), "magic");
        assert!(malformed(frame(b"WA\x02\x01")), "version");
        assert!(malformed(frame(b"WA\x01\x09")), "kind");
        assert!(malformed(frame(b"WA\x01\x01extra")), "trailing");
        assert!(malformed(frame(b"WA")), "short header");
        // Translate whose text length points past the end of the frame.
        let mut p = b"WA\x01\x02".to_vec();
        p.extend_from_slice(&1u32.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p.extend_from_slice(&100u32.to_le_bytes());
        p.extend_from_slice(b"abc");
        assert!(malformed(frame(&p)), "truncated string");
        // Invalid UTF-8 in the text.
        let mut p = b"WA\x01\x02".to_vec();
        p.extend_from_slice(&1u32.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p.extend_from_slice(&2u32.to_le_bytes());
        p.extend_from_slice(&[0xFF, 0xFE]);
        assert!(malformed(frame(&p)), "utf-8");
        // Unknown error code in a response.
        let mut p = b"WA\x01\x83".to_vec();
        p.extend_from_slice(&1u32.to_le_bytes());
        p.push(99);
        assert!(matches!(
            read_response(&mut frame(&p).as_slice()),
            Err(ProtoError::Malformed(_))
        ));
    }

    #[test]
    fn oversized_frames_and_texts_are_refused() {
        let huge = ((MAX_FRAME + 1) as u32).to_le_bytes();
        assert!(matches!(
            read_request(&mut huge.as_slice()),
            Err(ProtoError::TooLarge(_))
        ));
        let text = "a".repeat(MAX_TEXT + 1);
        let req = Request::Translate {
            id: 1,
            target: Target::Auto,
            text,
        };
        assert!(matches!(
            write_request(&mut Vec::new(), &req),
            Err(ProtoError::TooLarge(_))
        ));
        let text = "字".repeat(MAX_TEXT / 3);
        round_trip_request(Request::Translate {
            id: 1,
            target: Target::Auto,
            text,
        });
        let execute = Request::Execute {
            id: 1,
            command: "Bad ID".into(),
            text: "text".into(),
        };
        assert!(matches!(
            write_request(&mut Vec::new(), &execute),
            Err(ProtoError::Malformed(_))
        ));
    }

    #[test]
    fn truncated_stream_is_an_io_error() {
        let mut buf = Vec::new();
        write_request(
            &mut buf,
            &Request::Translate {
                id: 1,
                target: Target::Auto,
                text: "hello".into(),
            },
        )
        .unwrap();
        buf.pop();
        assert!(matches!(
            read_request(&mut buf.as_slice()),
            Err(ProtoError::Io(_))
        ));
    }

    #[test]
    fn chinese_detection_picks_the_direction() {
        assert!(is_mostly_chinese("今天天气很好"));
        assert!(is_mostly_chinese("用 Rust 写输入法"));
        assert!(!is_mostly_chinese("It's on the house."));
        assert!(!is_mostly_chinese("12345"));
        assert!(!is_mostly_chinese("see the 例 below in this paragraph"));
    }

    #[test]
    fn pipe_name_is_per_user() {
        assert_eq!(
            pipe_name("S-1-5-21-1-2-3-1001"),
            r"\\.\pipe\WubiIME.AI.S-1-5-21-1-2-3-1001"
        );
    }
}
