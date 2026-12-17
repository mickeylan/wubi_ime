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
/// Longest model file name a status snapshot may carry. It is a name only,
/// never a full path, so the management protocol cannot read arbitrary files.
pub const MAX_MODEL_NAME: usize = 1024;

/// Fixed synthetic samples used by the management "test" action. They are
/// compiled in, not sent by clients: no user text or file path crosses the
/// management request at all.
pub const TEST_TRANSLATION_TEXT: &str = "合成测试：你好";
/// The reverse direction for the fixed bidirectional translation check.
pub const TEST_TRANSLATION_TEXT_EN: &str = "Synthetic test: hello";
pub const TEST_GENERAL_INSTRUCTION: &str = "合成测试：只回复“好”。";

/// Default Hy-MT3 chat-template markers. They are the markers documented for
/// the shipped 1.8B model; none of them is assumed to fit another Hy-MT version.
pub const HY_MT_BOS: &str = "<｜hy_begin▁of▁sentence｜>";
pub const HY_MT_USER: &str = "<｜hy_User｜>";
pub const HY_MT_ASSISTANT: &str = "<｜hy_Assistant｜>";

const KIND_PING: u8 = 1;
const KIND_TRANSLATE: u8 = 2;
const KIND_RELEASE: u8 = 3;
const KIND_EXECUTE: u8 = 4;
const KIND_CANCEL: u8 = 5;
const KIND_OCR_QUESTION: u8 = 6;
const KIND_STATUS: u8 = 7;
const KIND_MANAGE: u8 = 8;
const KIND_PONG: u8 = 0x81;
const KIND_TEXT: u8 = 0x82;
const KIND_ERROR: u8 = 0x83;
const KIND_RELEASED: u8 = 0x84;
const KIND_STATUS_REPORT: u8 = 0x85;
const KIND_MANAGED: u8 = 0x86;

/// Name of the pipe for the user with this string SID, e.g. `S-1-5-21-...`.
pub fn pipe_name(user_sid: &str) -> String {
    format!(r"\\.\pipe\WubiIME.AI.{user_sid}")
}

/// One model use the management center can inspect. Image purposes are named
/// explicitly even when this text service does not host their cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Translation = 0,
    General = 1,
    Ocr = 2,
    Vision = 3,
}

impl Purpose {
    /// Canonical order used by status snapshots.
    pub const ALL: [Self; 4] = [Self::Translation, Self::General, Self::Ocr, Self::Vision];

    /// OCR and vision use a main model plus a projector; the text service
    /// reports those caches as not hosted rather than inventing a state.
    pub fn has_vision_files(self) -> bool {
        matches!(self, Self::Ocr | Self::Vision)
    }

    fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Translation,
            1 => Self::General,
            2 => Self::Ocr,
            3 => Self::Vision,
            _ => return None,
        })
    }
}

/// State of the real cache for one purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelState {
    NotLoaded = 0,
    Loading = 1,
    Ready = 2,
    Running = 3,
    Unloading = 4,
    Failed = 5,
}

impl ModelState {
    fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::NotLoaded,
            1 => Self::Loading,
            2 => Self::Ready,
            3 => Self::Running,
            4 => Self::Unloading,
            5 => Self::Failed,
            _ => return None,
        })
    }
}

/// Fixed context for a state, so a client never has to parse free-form server
/// text. Unknown or unhosted information stays explicit instead of being
/// presented as a successful model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusNote {
    None = 0,
    NoModelConfigured = 1,
    AiDisabled = 2,
    /// Legacy note from a service that did not ask the screenshot worker. It
    /// stays readable so an older server still shows an explicit fact rather
    /// than a false failure.
    ImageInScreenshotProcess = 3,
    /// The screenshot worker is not running, so its image cache is definitively
    /// absent. A manual load/test may start it; a status query never does.
    ScreenshotWorkerNotRunning = 4,
    /// The screenshot worker is running but busy with a screenshot, so its cache
    /// state could not be sampled without blocking that work.
    ScreenshotWorkerBusy = 5,
}

impl StatusNote {
    fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::None,
            1 => Self::NoModelConfigured,
            2 => Self::AiDisabled,
            3 => Self::ImageInScreenshotProcess,
            4 => Self::ScreenshotWorkerNotRunning,
            5 => Self::ScreenshotWorkerBusy,
            _ => return None,
        })
    }
}

/// How the reported memory numbers were obtained. `ProcessLocal` means DXGI's
/// local video-memory usage for this AI service process; `Unavailable` means
/// the value could not be measured and must be shown as unknown, never as 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryBasis {
    ProcessLocal = 0,
    Unavailable = 1,
}

impl MemoryBasis {
    fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::ProcessLocal,
            1 => Self::Unavailable,
            _ => return None,
        })
    }
}

/// Manual operations available from the management center. None carries a path
/// or source text; the server reads only its configured settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManageAction {
    Load = 0,
    Unload = 1,
    Test = 2,
}

impl ManageAction {
    fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Load,
            1 => Self::Unload,
            2 => Self::Test,
            _ => return None,
        })
    }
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
    /// Read the real cache state and measured memory for every purpose. No
    /// source text or file path is part of this exchange.
    Status,
    /// Load, unload, or run a fixed synthetic test. The server resolves the
    /// configured model itself; the request carries no path or user text.
    Manage {
        id: u32,
        purpose: Purpose,
        action: ManageAction,
    },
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
    /// This purpose is not hosted by the AI service process (for example the
    /// OCR and vision caches live in the screenshot worker).
    Unsupported = 7,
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
            7 => Self::Unsupported,
            _ => return None,
        })
    }
}

/// One purpose's view of the AI service's real cache. `model` is a file name,
/// never a path. `model_bytes` is the file size when known. Memory fields are
/// optional so an unreadable counter cannot masquerade as zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusSnapshot {
    pub purpose: Purpose,
    pub state: ModelState,
    pub note: StatusNote,
    pub error: Option<ErrorCode>,
    pub memory_basis: MemoryBasis,
    pub model: Option<String>,
    pub model_bytes: Option<u64>,
    pub process_vram: Option<u64>,
    pub adapter_total: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Pong { model_ready: bool },
    Text { id: u32, text: String },
    Error { id: u32, code: ErrorCode },
    Released { model_ready: bool },
    Status { snapshots: [StatusSnapshot; 4] },
    Managed {
        id: u32,
        purpose: Purpose,
        state: ModelState,
        error: Option<ErrorCode>,
        elapsed_ms: u32,
    },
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
        Request::Status => KIND_STATUS,
        Request::Manage { .. } => KIND_MANAGE,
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
        Request::Manage {
            id,
            purpose,
            action,
        } => {
            p.extend_from_slice(&id.to_le_bytes());
            p.push(*purpose as u8);
            p.push(*action as u8);
        }
        Request::Ping | Request::Release | Request::Status => {}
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
        KIND_STATUS => Request::Status,
        KIND_MANAGE => {
            let id = c.u32()?;
            let purpose =
                Purpose::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown purpose"))?;
            let action =
                ManageAction::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown action"))?;
            Request::Manage {
                id,
                purpose,
                action,
            }
        }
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
        Response::Status { snapshots } => {
            let mut p = header(KIND_STATUS_REPORT);
            for (index, snapshot) in snapshots.iter().enumerate() {
                if snapshot.purpose != Purpose::ALL[index] {
                    return Err(ProtoError::Malformed("status snapshots out of order"));
                }
                put_snapshot(&mut p, snapshot)?;
            }
            p
        }
        Response::Managed {
            id,
            purpose,
            state,
            error,
            elapsed_ms,
        } => {
            if *state == ModelState::Failed && error.is_none() {
                return Err(ProtoError::Malformed("failed state without an error"));
            }
            let mut p = header(KIND_MANAGED);
            p.extend_from_slice(&id.to_le_bytes());
            p.push(*purpose as u8);
            p.push(*state as u8);
            p.push(error.map_or(0, |code| code as u8));
            p.extend_from_slice(&elapsed_ms.to_le_bytes());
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
        KIND_STATUS_REPORT => {
            let mut snapshots = Vec::with_capacity(Purpose::ALL.len());
            for purpose in Purpose::ALL {
                snapshots.push(read_snapshot(&mut c, purpose)?);
            }
            let snapshots: [StatusSnapshot; 4] = snapshots
                .try_into()
                .map_err(|_| ProtoError::Malformed("wrong status snapshot count"))?;
            Response::Status { snapshots }
        }
        KIND_MANAGED => {
            let id = c.u32()?;
            let purpose =
                Purpose::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown purpose"))?;
            let state =
                ModelState::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown model state"))?;
            let error = match c.u8()? {
                0 => None,
                value => Some(
                    ErrorCode::from_u8(value)
                        .ok_or(ProtoError::Malformed("unknown error code"))?,
                ),
            };
            let elapsed_ms = c.u32()?;
            if state == ModelState::Failed && error.is_none() {
                return Err(ProtoError::Malformed("failed state without an error"));
            }
            Response::Managed {
                id,
                purpose,
                state,
                error,
                elapsed_ms,
            }
        }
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

fn validate_model_name(name: &str) -> Result<(), ProtoError> {
    if name.trim().is_empty()
        || name.len() > MAX_MODEL_NAME
        || matches!(name, "." | "..")
        || name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\\' | '/'))
    {
        return Err(ProtoError::Malformed("invalid model name"));
    }
    Ok(())
}

fn put_optional_u64(p: &mut Vec<u8>, value: Option<u64>) {
    match value {
        None => p.push(0),
        Some(value) => {
            p.push(1);
            p.extend_from_slice(&value.to_le_bytes());
        }
    }
}

fn put_snapshot(p: &mut Vec<u8>, snapshot: &StatusSnapshot) -> Result<(), ProtoError> {
    if (snapshot.state == ModelState::Failed) != snapshot.error.is_some() {
        return Err(ProtoError::Malformed("state and error disagree"));
    }
    if snapshot.model.is_none() && snapshot.model_bytes.is_some() {
        return Err(ProtoError::Malformed("model size without a model"));
    }
    if (snapshot.memory_basis == MemoryBasis::ProcessLocal) != snapshot.process_vram.is_some() {
        return Err(ProtoError::Malformed("memory basis and usage disagree"));
    }
    p.push(snapshot.purpose as u8);
    p.push(snapshot.state as u8);
    p.push(snapshot.note as u8);
    p.push(snapshot.error.map_or(0, |code| code as u8));
    p.push(snapshot.memory_basis as u8);
    match &snapshot.model {
        None => p.push(0),
        Some(name) => {
            validate_model_name(name)?;
            p.push(1);
            put_str(p, name);
        }
    }
    put_optional_u64(p, snapshot.model_bytes);
    put_optional_u64(p, snapshot.process_vram);
    put_optional_u64(p, snapshot.adapter_total);
    Ok(())
}

fn read_snapshot(c: &mut Cursor<'_>, expected: Purpose) -> Result<StatusSnapshot, ProtoError> {
    let purpose = Purpose::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown purpose"))?;
    if purpose != expected {
        return Err(ProtoError::Malformed("status snapshots out of order"));
    }
    let state =
        ModelState::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown model state"))?;
    let note = StatusNote::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown status note"))?;
    let error = match c.u8()? {
        0 => None,
        value => Some(
            ErrorCode::from_u8(value).ok_or(ProtoError::Malformed("unknown error code"))?,
        ),
    };
    let memory_basis =
        MemoryBasis::from_u8(c.u8()?).ok_or(ProtoError::Malformed("unknown memory basis"))?;
    let model = match c.u8()? {
        0 => None,
        1 => {
            let name = c.str()?;
            validate_model_name(&name)?;
            Some(name)
        }
        _ => return Err(ProtoError::Malformed("bad model flag")),
    };
    let model_bytes = c.optional_u64()?;
    let process_vram = c.optional_u64()?;
    let adapter_total = c.optional_u64()?;
    if (state == ModelState::Failed) != error.is_some() {
        return Err(ProtoError::Malformed("state and error disagree"));
    }
    if model.is_none() && model_bytes.is_some() {
        return Err(ProtoError::Malformed("model size without a model"));
    }
    if (memory_basis == MemoryBasis::ProcessLocal) != process_vram.is_some() {
        return Err(ProtoError::Malformed("memory basis and usage disagree"));
    }
    Ok(StatusSnapshot {
        purpose,
        state,
        note,
        error,
        memory_basis,
        model,
        model_bytes,
        process_vram,
        adapter_total,
    })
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

    fn u64(&mut self) -> Result<u64, ProtoError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn optional_u64(&mut self) -> Result<Option<u64>, ProtoError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.u64()?)),
            _ => Err(ProtoError::Malformed("bad optional value")),
        }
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

    fn base_snapshot(purpose: Purpose) -> StatusSnapshot {
        StatusSnapshot {
            purpose,
            state: ModelState::NotLoaded,
            note: StatusNote::None,
            error: None,
            memory_basis: MemoryBasis::Unavailable,
            model: None,
            model_bytes: None,
            process_vram: None,
            adapter_total: None,
        }
    }

    fn status_array(
        mut make: impl FnMut(Purpose) -> StatusSnapshot,
    ) -> [StatusSnapshot; 4] {
        std::array::from_fn(|index| make(Purpose::ALL[index]))
    }

    #[test]
    fn management_requests_round_trip_without_paths_or_text() {
        round_trip_request(Request::Status);
        for purpose in Purpose::ALL {
            for action in [
                ManageAction::Load,
                ManageAction::Unload,
                ManageAction::Test,
            ] {
                round_trip_request(Request::Manage {
                    id: 17,
                    purpose,
                    action,
                });
            }
        }
        let mut status = Vec::new();
        write_request(&mut status, &Request::Status).unwrap();
        assert_eq!(
            status.len(),
            8,
            "a status request is one framed header and no fields"
        );
    }

    #[test]
    fn status_and_manage_responses_round_trip_with_unknown_memory() {
        let snapshots = status_array(|purpose| {
            let mut snapshot = base_snapshot(purpose);
            if purpose.has_vision_files() {
                snapshot.note = StatusNote::ImageInScreenshotProcess;
            } else {
                snapshot.state = ModelState::Ready;
                snapshot.model = Some(format!("{purpose:?}.gguf"));
                snapshot.model_bytes = Some(2 << 30);
                snapshot.memory_basis = MemoryBasis::ProcessLocal;
                snapshot.process_vram = Some(512 << 20);
                snapshot.adapter_total = Some(12 << 30);
            }
            snapshot
        });
        round_trip_response(Response::Status { snapshots });

        for state in [
            ModelState::NotLoaded,
            ModelState::Loading,
            ModelState::Ready,
            ModelState::Running,
            ModelState::Unloading,
            ModelState::Failed,
        ] {
            let error = (state == ModelState::Failed).then_some(ErrorCode::Failed);
            round_trip_response(Response::Managed {
                id: 3,
                purpose: Purpose::General,
                state,
                error,
                elapsed_ms: 42,
            });
        }
        round_trip_response(Response::Managed {
            id: 4,
            purpose: Purpose::Vision,
            state: ModelState::NotLoaded,
            error: Some(ErrorCode::Unsupported),
            elapsed_ms: 0,
        });
        round_trip_response(Response::Error {
            id: 5,
            code: ErrorCode::Unsupported,
        });
    }

    #[test]
    fn screenshot_worker_notes_round_trip_without_false_failures() {
        let mut snapshots = status_array(base_snapshot);
        snapshots[2].note = StatusNote::ScreenshotWorkerNotRunning;
        snapshots[3].note = StatusNote::ScreenshotWorkerBusy;
        snapshots[3].state = ModelState::Ready;
        snapshots[3].model = Some("vision.gguf".into());
        round_trip_response(Response::Status { snapshots });
    }

    #[test]
    fn management_frames_reject_unknown_fields_and_bad_invariants() {
        let malformed = |bytes: Vec<u8>| {
            matches!(
                read_request(&mut bytes.as_slice()),
                Err(ProtoError::Malformed(_))
            )
        };
        let mut p = header(KIND_STATUS);
        p.push(1);
        assert!(malformed(frame(&p)), "status has no body");

        for (purpose, action) in [(9, 0), (0, 9)] {
            let mut p = header(KIND_MANAGE);
            p.extend_from_slice(&1u32.to_le_bytes());
            p.push(purpose);
            p.push(action);
            assert!(malformed(frame(&p)), "unknown purpose or action");
        }

        // A client cannot smuggle a path or text into management.
        let mut p = header(KIND_MANAGE);
        p.extend_from_slice(&1u32.to_le_bytes());
        p.push(Purpose::General as u8);
        p.push(ManageAction::Load as u8);
        p.extend_from_slice(b"C:\\models\\x.gguf");
        assert!(malformed(frame(&p)), "trailing management payload");

        // Snapshots must be in canonical purpose order.
        let mut p = header(KIND_STATUS_REPORT);
        put_snapshot(&mut p, &base_snapshot(Purpose::General)).unwrap();
        for purpose in [Purpose::Translation, Purpose::Ocr, Purpose::Vision] {
            put_snapshot(&mut p, &base_snapshot(purpose)).unwrap();
        }
        assert!(matches!(
            read_response(&mut frame(&p).as_slice()),
            Err(ProtoError::Malformed(_))
        ));

        for snapshot in [
            StatusSnapshot {
                state: ModelState::Failed,
                error: None,
                ..base_snapshot(Purpose::Translation)
            },
            StatusSnapshot {
                state: ModelState::Ready,
                model: None,
                model_bytes: Some(1),
                ..base_snapshot(Purpose::Translation)
            },
            StatusSnapshot {
                state: ModelState::Ready,
                model: Some("C:\\models\\x.gguf".into()),
                ..base_snapshot(Purpose::Translation)
            },
            StatusSnapshot {
                state: ModelState::Ready,
                model: Some("   ".into()),
                ..base_snapshot(Purpose::Translation)
            },
            StatusSnapshot {
                state: ModelState::Ready,
                model: Some("a\tb.gguf".into()),
                ..base_snapshot(Purpose::Translation)
            },
            StatusSnapshot {
                memory_basis: MemoryBasis::ProcessLocal,
                process_vram: None,
                ..base_snapshot(Purpose::Translation)
            },
        ] {
            let purpose = snapshot.purpose;
            let snapshots = status_array(|role| {
                if role == purpose {
                    snapshot.clone()
                } else {
                    base_snapshot(role)
                }
            });
            assert!(
                write_response(&mut Vec::new(), &Response::Status { snapshots }).is_err(),
                "invalid snapshot must not be written"
            );
        }

        // A failed management result must name an error, both when written and
        // when read.
        assert!(write_response(
            &mut Vec::new(),
            &Response::Managed {
                id: 1,
                purpose: Purpose::General,
                state: ModelState::Failed,
                error: None,
                elapsed_ms: 1,
            }
        )
        .is_err());
        let mut p = header(KIND_MANAGED);
        p.extend_from_slice(&1u32.to_le_bytes());
        p.push(Purpose::General as u8);
        p.push(ModelState::Failed as u8);
        p.push(0);
        p.extend_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            read_response(&mut frame(&p).as_slice()),
            Err(ProtoError::Malformed(_))
        ));

        // An unknown error code on the wire is rejected even though the writer
        // never produces one.
        let mut p = header(KIND_MANAGED);
        p.extend_from_slice(&1u32.to_le_bytes());
        p.push(Purpose::General as u8);
        p.push(ModelState::NotLoaded as u8);
        p.push(99);
        p.extend_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            read_response(&mut frame(&p).as_slice()),
            Err(ProtoError::Malformed(_))
        ));
    }
}
