//! Bounded request/response framing for `wubi-lexd`.
//!
//! Every message is one little-endian `u32` payload length followed by the
//! payload. The payload starts with magic `WL`, the protocol version and a
//! message kind. Strings are a `u32` UTF-8 byte length followed by bytes.
//! Nothing here logs or retains the requested words.

use std::fmt;
use std::io::{self, Read, Write};

pub const MAGIC: [u8; 2] = *b"WL";
pub const VERSION: u8 = 3;
/// Largest accepted frame payload, including the four-byte header.
pub const MAX_FRAME: usize = 64 * 1024;
/// Largest number of words in either half of one batch query.
pub const MAX_WORDS: usize = 64;
/// Longest input word accepted in a batch query.
pub const MAX_WORD_BYTES: usize = 256;
/// Longest stored response string (a gloss can be longer than an input word).
pub const MAX_STRING_BYTES: usize = 4096;
/// Largest reverse-lookup limit per Chinese word.
pub const MAX_REVERSE_LIMIT: u32 = 8;

/// English annotation data for one exact word.
pub const CAP_ENGLISH: u32 = 1;
/// Chinese-to-English exact reverse lookup.
pub const CAP_REVERSE: u32 = 2;
/// Bounded Wubi/Pinyin/English/association query sessions.
pub const CAP_QUERY: u32 = 4;
pub const CAP_ASSOCIATION: u32 = 8;
pub const CAPABILITIES: u32 = CAP_ENGLISH | CAP_REVERSE | CAP_QUERY | CAP_ASSOCIATION;
/// Largest candidate window returned by one query page.
pub const MAX_QUERY_WINDOW: usize = 36;
/// Longest composition buffer accepted by a query.
pub const MAX_BUFFER_BYTES: usize = 256;
/// Largest personal English word list accepted in one query configuration.
pub const MAX_PERSONAL_WORDS: usize = 10_000;
/// Largest association suggestion limit.
pub const MAX_ASSOCIATION_LIMIT: u32 = 16;
/// Learning text is bounded by the frame plus this explicit field limit.
pub const MAX_LEARNING_BYTES: usize = 48 * 1024;

const KIND_HELLO: u8 = 1;
const KIND_PING: u8 = 2;
const KIND_BATCH: u8 = 3;
const KIND_QUERY_CONFIGURE: u8 = 4;
const KIND_QUERY_REFRESH: u8 = 5;
const KIND_QUERY_PROBE: u8 = 6;
const KIND_ASSOCIATE: u8 = 7;
const KIND_QUERY_CLOSE: u8 = 8;
const KIND_HELLO_OK: u8 = 0x81;
const KIND_PONG: u8 = 0x82;
const KIND_BATCH_OK: u8 = 0x83;
const KIND_QUERY_CONFIGURED: u8 = 0x84;
const KIND_QUERY_PAGE: u8 = 0x85;
const KIND_QUERY_PROBED: u8 = 0x86;
const KIND_ASSOCIATIONS: u8 = 0x87;
const KIND_CLOSED: u8 = 0x88;
const KIND_ERROR: u8 = 0x8f;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnglishInfo {
    pub ipa: Option<String>,
    pub gloss: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReverseHit {
    pub spelling: String,
    pub pos: Option<String>,
    pub ipa: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatchResult {
    pub english: Vec<EnglishInfo>,
    pub reverse: Vec<Vec<ReverseHit>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    VersionMismatch,
    BadRequest,
    TooLarge,
    Internal,
    SessionUnknown,
}

impl ErrorCode {
    fn as_u8(self) -> u8 {
        match self {
            Self::VersionMismatch => 1,
            Self::BadRequest => 2,
            Self::TooLarge => 3,
            Self::Internal => 4,
            Self::SessionUnknown => 5,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::VersionMismatch,
            2 => Self::BadRequest,
            3 => Self::TooLarge,
            4 => Self::Internal,
            5 => Self::SessionUnknown,
            _ => return None,
        })
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::VersionMismatch => "protocol version mismatch",
            Self::BadRequest => "bad request",
            Self::TooLarge => "request or response too large",
            Self::Internal => "internal error",
            Self::SessionUnknown => "query session is unknown",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuerySettings {
    pub pinyin_mix: bool,
    pub max_candidates: u32,
    pub candidate_order: u8,
    pub candidate_encoding: bool,
    pub pinyin_hint: bool,
    pub dedup_candidates: bool,
    pub group_candidates: bool,
}

impl Default for QuerySettings {
    fn default() -> Self {
        Self {
            pinyin_mix: true,
            max_candidates: 5,
            candidate_order: 0,
            candidate_encoding: true,
            pinyin_hint: true,
            dedup_candidates: true,
            group_candidates: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryEnglish {
    pub enabled: bool,
    pub raw: bool,
    pub candidates: bool,
    pub protect: bool,
    pub learn: bool,
    pub space: bool,
    pub customary_case: bool,
    pub mode: u32,
    pub mixed_raw: bool,
    pub personal: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryCandidate {
    pub word: String,
    pub code: String,
    pub weight: u32,
    pub exact: bool,
    pub pinyin: bool,
    pub english: bool,
    pub initials: String,
    pub hint: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryPage {
    pub total: u32,
    pub start: u32,
    pub candidates: Vec<QueryCandidate>,
    pub exact_count: u32,
    pub exact_top: Option<String>,
    pub has_wubi: bool,
    pub top_pinyin: bool,
    pub mix_available: bool,
    pub english_prefix: bool,
    pub generation: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryProbeResult {
    pub pinyin_prefix: bool,
    pub english_prefix: bool,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Hello {
        version: u8,
    },
    Ping,
    Batch {
        english: Vec<String>,
        reverse: Vec<String>,
        reverse_limit: u32,
    },
    QueryConfigure {
        session: u64,
        settings: QuerySettings,
        english: Option<QueryEnglish>,
        learning: String,
    },
    QueryRefresh {
        session: u64,
        buffer: String,
        staged_nonempty: bool,
        start: u32,
        limit: u32,
    },
    QueryProbe {
        session: u64,
        buffer: String,
    },
    Associate {
        session: u64,
        prefix: String,
        allow_single: bool,
        limit: u32,
    },
    QueryClose {
        session: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    Hello {
        version: u8,
        capabilities: u32,
    },
    Pong,
    Batch(BatchResult),
    QueryConfigured {
        generation: u64,
    },
    QueryPage(QueryPage),
    QueryProbed(QueryProbeResult),
    Associations(Vec<String>),
    Closed,
    Error(ErrorCode),
}

#[derive(Debug)]
pub enum ProtoError {
    Io(io::Error),
    Malformed,
    BadMagic,
    UnsupportedVersion(u8),
    TooLarge(usize),
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "pipe I/O: {error}"),
            Self::Malformed => f.write_str("malformed protocol message"),
            Self::BadMagic => f.write_str("bad protocol magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported protocol version {version}")
            }
            Self::TooLarge(size) => write!(f, "protocol message too large ({size} bytes)"),
        }
    }
}

impl std::error::Error for ProtoError {}

impl From<io::Error> for ProtoError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), ProtoError> {
    if payload.len() > MAX_FRAME {
        return Err(ProtoError::TooLarge(payload.len()));
    }
    let len = u32::try_from(payload.len()).map_err(|_| ProtoError::TooLarge(payload.len()))?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(payload)?;
    Ok(())
}

fn read_frame<R: Read>(reader: &mut R) -> Result<Vec<u8>, ProtoError> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME {
        return Err(ProtoError::TooLarge(len));
    }
    if len < 4 {
        return Err(ProtoError::Malformed);
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(payload)
}

fn frame_header(payload: &[u8]) -> Result<(u8, &[u8]), ProtoError> {
    if payload.len() < 4 {
        return Err(ProtoError::Malformed);
    }
    if payload[0..2] != MAGIC {
        return Err(ProtoError::BadMagic);
    }
    if payload[2] != VERSION {
        return Err(ProtoError::UnsupportedVersion(payload[2]));
    }
    Ok((payload[3], &payload[4..]))
}

struct Encoder {
    buf: Vec<u8>,
}

impl Encoder {
    fn new(kind: u8) -> Self {
        let mut buf = Vec::new();
        buf.extend_from_slice(&MAGIC);
        buf.push(VERSION);
        buf.push(kind);
        Self { buf }
    }

    fn put_u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    fn put_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn put_bool(&mut self, value: bool) {
        self.buf.push(u8::from(value));
    }

    fn put_str(&mut self, value: &str, max: usize) -> Result<(), ProtoError> {
        if value.len() > max {
            return Err(ProtoError::TooLarge(value.len()));
        }
        self.put_u32(value.len() as u32);
        self.buf.extend_from_slice(value.as_bytes());
        Ok(())
    }

    fn put_opt_str(&mut self, value: Option<&str>) -> Result<(), ProtoError> {
        match value {
            Some(value) => {
                self.put_u8(1);
                self.put_str(value, MAX_STRING_BYTES)?;
            }
            None => self.put_u8(0),
        }
        Ok(())
    }

    fn finish(self) -> Result<Vec<u8>, ProtoError> {
        if self.buf.len() > MAX_FRAME {
            return Err(ProtoError::TooLarge(self.buf.len()));
        }
        Ok(self.buf)
    }
}

struct Decoder<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ProtoError> {
        let end = self.pos.checked_add(len).ok_or(ProtoError::Malformed)?;
        let slice = self.bytes.get(self.pos..end).ok_or(ProtoError::Malformed)?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, ProtoError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, ProtoError> {
        let bytes: [u8; 4] = self.take(4)?.try_into().map_err(|_| ProtoError::Malformed)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64, ProtoError> {
        let bytes: [u8; 8] = self.take(8)?.try_into().map_err(|_| ProtoError::Malformed)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn bool(&mut self) -> Result<bool, ProtoError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ProtoError::Malformed),
        }
    }

    fn string(&mut self, max: usize) -> Result<String, ProtoError> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(ProtoError::TooLarge(len));
        }
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| ProtoError::Malformed)
    }

    fn opt_string(&mut self) -> Result<Option<String>, ProtoError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.string(MAX_STRING_BYTES)?)),
            _ => Err(ProtoError::Malformed),
        }
    }

    fn finish(&self) -> Result<(), ProtoError> {
        if self.pos == self.bytes.len() {
            Ok(())
        } else {
            Err(ProtoError::Malformed)
        }
    }
}

fn put_query_settings(out: &mut Encoder, settings: &QuerySettings) {
    out.put_bool(settings.pinyin_mix);
    out.put_u32(settings.max_candidates);
    out.put_u8(settings.candidate_order);
    out.put_bool(settings.candidate_encoding);
    out.put_bool(settings.pinyin_hint);
    out.put_bool(settings.dedup_candidates);
    out.put_bool(settings.group_candidates);
}

fn get_query_settings(input: &mut Decoder<'_>) -> Result<QuerySettings, ProtoError> {
    Ok(QuerySettings {
        pinyin_mix: input.bool()?,
        max_candidates: input.u32()?,
        candidate_order: input.u8()?,
        candidate_encoding: input.bool()?,
        pinyin_hint: input.bool()?,
        dedup_candidates: input.bool()?,
        group_candidates: input.bool()?,
    })
}

fn put_query_english(out: &mut Encoder, english: &QueryEnglish) -> Result<(), ProtoError> {
    if english.personal.len() > MAX_PERSONAL_WORDS {
        return Err(ProtoError::TooLarge(english.personal.len()));
    }
    out.put_bool(english.enabled);
    out.put_bool(english.raw);
    out.put_bool(english.candidates);
    out.put_bool(english.protect);
    out.put_bool(english.learn);
    out.put_bool(english.space);
    out.put_bool(english.customary_case);
    out.put_u32(english.mode);
    out.put_bool(english.mixed_raw);
    out.put_u32(english.personal.len() as u32);
    for word in &english.personal {
        out.put_str(word, MAX_WORD_BYTES)?;
    }
    Ok(())
}

fn get_query_english(input: &mut Decoder<'_>) -> Result<QueryEnglish, ProtoError> {
    let enabled = input.bool()?;
    let raw = input.bool()?;
    let candidates = input.bool()?;
    let protect = input.bool()?;
    let learn = input.bool()?;
    let space = input.bool()?;
    let customary_case = input.bool()?;
    let mode = input.u32()?;
    let mixed_raw = input.bool()?;
    let count = input.u32()? as usize;
    if count > MAX_PERSONAL_WORDS {
        return Err(ProtoError::TooLarge(count));
    }
    let mut personal = Vec::with_capacity(count);
    for _ in 0..count {
        personal.push(input.string(MAX_WORD_BYTES)?);
    }
    Ok(QueryEnglish {
        enabled,
        raw,
        candidates,
        protect,
        learn,
        space,
        customary_case,
        mode,
        mixed_raw,
        personal,
    })
}

fn put_query_candidate(out: &mut Encoder, candidate: &QueryCandidate) -> Result<(), ProtoError> {
    out.put_str(&candidate.word, MAX_STRING_BYTES)?;
    out.put_str(&candidate.code, MAX_WORD_BYTES)?;
    out.put_u32(candidate.weight);
    out.put_bool(candidate.exact);
    out.put_bool(candidate.pinyin);
    out.put_bool(candidate.english);
    out.put_str(&candidate.initials, MAX_WORD_BYTES)?;
    out.put_opt_str(candidate.hint.as_deref())?;
    Ok(())
}

fn get_query_candidate(input: &mut Decoder<'_>) -> Result<QueryCandidate, ProtoError> {
    Ok(QueryCandidate {
        word: input.string(MAX_STRING_BYTES)?,
        code: input.string(MAX_WORD_BYTES)?,
        weight: input.u32()?,
        exact: input.bool()?,
        pinyin: input.bool()?,
        english: input.bool()?,
        initials: input.string(MAX_WORD_BYTES)?,
        hint: input.opt_string()?,
    })
}

fn encode_request(request: &Request) -> Result<Vec<u8>, ProtoError> {
    match request {
        Request::Hello { version } => {
            let mut out = Encoder::new(KIND_HELLO);
            out.put_u8(*version);
            out.finish()
        }
        Request::Ping => Encoder::new(KIND_PING).finish(),
        Request::Batch {
            english,
            reverse,
            reverse_limit,
        } => {
            if english.len() > MAX_WORDS || reverse.len() > MAX_WORDS {
                return Err(ProtoError::TooLarge(english.len().max(reverse.len())));
            }
            if *reverse_limit > MAX_REVERSE_LIMIT {
                return Err(ProtoError::TooLarge(*reverse_limit as usize));
            }
            let mut out = Encoder::new(KIND_BATCH);
            out.put_u32(english.len() as u32);
            for word in english {
                out.put_str(word, MAX_WORD_BYTES)?;
            }
            out.put_u32(reverse.len() as u32);
            for word in reverse {
                out.put_str(word, MAX_WORD_BYTES)?;
            }
            out.put_u32(*reverse_limit);
            out.finish()
        }
        Request::QueryConfigure {
            session,
            settings,
            english,
            learning,
        } => {
            let mut out = Encoder::new(KIND_QUERY_CONFIGURE);
            out.put_u64(*session);
            put_query_settings(&mut out, settings);
            match english {
                Some(english) => {
                    out.put_u8(1);
                    put_query_english(&mut out, english)?;
                }
                None => out.put_u8(0),
            }
            out.put_str(learning, MAX_LEARNING_BYTES)?;
            out.finish()
        }
        Request::QueryRefresh {
            session,
            buffer,
            staged_nonempty,
            start,
            limit,
        } => {
            if *limit as usize > MAX_QUERY_WINDOW {
                return Err(ProtoError::TooLarge(*limit as usize));
            }
            let mut out = Encoder::new(KIND_QUERY_REFRESH);
            out.put_u64(*session);
            out.put_str(buffer, MAX_BUFFER_BYTES)?;
            out.put_bool(*staged_nonempty);
            out.put_u32(*start);
            out.put_u32(*limit);
            out.finish()
        }
        Request::QueryProbe { session, buffer } => {
            let mut out = Encoder::new(KIND_QUERY_PROBE);
            out.put_u64(*session);
            out.put_str(buffer, MAX_BUFFER_BYTES)?;
            out.finish()
        }
        Request::Associate {
            session,
            prefix,
            allow_single,
            limit,
        } => {
            if *limit > MAX_ASSOCIATION_LIMIT {
                return Err(ProtoError::TooLarge(*limit as usize));
            }
            let mut out = Encoder::new(KIND_ASSOCIATE);
            out.put_u64(*session);
            out.put_str(prefix, MAX_BUFFER_BYTES)?;
            out.put_bool(*allow_single);
            out.put_u32(*limit);
            out.finish()
        }
        Request::QueryClose { session } => {
            let mut out = Encoder::new(KIND_QUERY_CLOSE);
            out.put_u64(*session);
            out.finish()
        }
    }
}

fn decode_request(payload: &[u8]) -> Result<Request, ProtoError> {
    let (kind, body) = frame_header(payload)?;
    let mut input = Decoder::new(body);
    let request = match kind {
        KIND_HELLO => Request::Hello {
            version: input.u8()?,
        },
        KIND_PING => Request::Ping,
        KIND_BATCH => {
            let english_count = input.u32()? as usize;
            if english_count > MAX_WORDS {
                return Err(ProtoError::TooLarge(english_count));
            }
            let mut english = Vec::with_capacity(english_count);
            for _ in 0..english_count {
                english.push(input.string(MAX_WORD_BYTES)?);
            }
            let reverse_count = input.u32()? as usize;
            if reverse_count > MAX_WORDS {
                return Err(ProtoError::TooLarge(reverse_count));
            }
            let mut reverse = Vec::with_capacity(reverse_count);
            for _ in 0..reverse_count {
                reverse.push(input.string(MAX_WORD_BYTES)?);
            }
            let reverse_limit = input.u32()?;
            if reverse_limit > MAX_REVERSE_LIMIT {
                return Err(ProtoError::TooLarge(reverse_limit as usize));
            }
            Request::Batch {
                english,
                reverse,
                reverse_limit,
            }
        }
        KIND_QUERY_CONFIGURE => {
            let session = input.u64()?;
            let settings = get_query_settings(&mut input)?;
            let english = match input.u8()? {
                0 => None,
                1 => Some(get_query_english(&mut input)?),
                _ => return Err(ProtoError::Malformed),
            };
            let learning = input.string(MAX_LEARNING_BYTES)?;
            Request::QueryConfigure {
                session,
                settings,
                english,
                learning,
            }
        }
        KIND_QUERY_REFRESH => {
            let session = input.u64()?;
            let buffer = input.string(MAX_BUFFER_BYTES)?;
            let staged_nonempty = input.bool()?;
            let start = input.u32()?;
            let limit = input.u32()?;
            if limit as usize > MAX_QUERY_WINDOW {
                return Err(ProtoError::TooLarge(limit as usize));
            }
            Request::QueryRefresh {
                session,
                buffer,
                staged_nonempty,
                start,
                limit,
            }
        }
        KIND_QUERY_PROBE => Request::QueryProbe {
            session: input.u64()?,
            buffer: input.string(MAX_BUFFER_BYTES)?,
        },
        KIND_ASSOCIATE => {
            let session = input.u64()?;
            let prefix = input.string(MAX_BUFFER_BYTES)?;
            let allow_single = input.bool()?;
            let limit = input.u32()?;
            if limit > MAX_ASSOCIATION_LIMIT {
                return Err(ProtoError::TooLarge(limit as usize));
            }
            Request::Associate {
                session,
                prefix,
                allow_single,
                limit,
            }
        }
        KIND_QUERY_CLOSE => Request::QueryClose {
            session: input.u64()?,
        },
        _ => return Err(ProtoError::Malformed),
    };
    input.finish()?;
    Ok(request)
}

fn encode_response(response: &Response) -> Result<Vec<u8>, ProtoError> {
    match response {
        Response::Hello {
            version,
            capabilities,
        } => {
            let mut out = Encoder::new(KIND_HELLO_OK);
            out.put_u8(*version);
            out.put_u32(*capabilities);
            out.finish()
        }
        Response::Pong => Encoder::new(KIND_PONG).finish(),
        Response::Batch(batch) => {
            if batch.english.len() > MAX_WORDS || batch.reverse.len() > MAX_WORDS {
                return Err(ProtoError::TooLarge(batch.english.len().max(batch.reverse.len())));
            }
            let mut out = Encoder::new(KIND_BATCH_OK);
            out.put_u32(batch.english.len() as u32);
            for info in &batch.english {
                out.put_opt_str(info.ipa.as_deref())?;
                out.put_opt_str(info.gloss.as_deref())?;
            }
            out.put_u32(batch.reverse.len() as u32);
            for hits in &batch.reverse {
                if hits.len() > MAX_REVERSE_LIMIT as usize {
                    return Err(ProtoError::TooLarge(hits.len()));
                }
                out.put_u32(hits.len() as u32);
                for hit in hits {
                    out.put_str(&hit.spelling, MAX_STRING_BYTES)?;
                    out.put_opt_str(hit.pos.as_deref())?;
                    out.put_opt_str(hit.ipa.as_deref())?;
                }
            }
            out.finish()
        }
        Response::QueryConfigured { generation } => {
            let mut out = Encoder::new(KIND_QUERY_CONFIGURED);
            out.put_u64(*generation);
            out.finish()
        }
        Response::QueryPage(page) => {
            if page.candidates.len() > MAX_QUERY_WINDOW {
                return Err(ProtoError::TooLarge(page.candidates.len()));
            }
            let mut out = Encoder::new(KIND_QUERY_PAGE);
            out.put_u32(page.total);
            out.put_u32(page.start);
            out.put_u32(page.candidates.len() as u32);
            for candidate in &page.candidates {
                put_query_candidate(&mut out, candidate)?;
            }
            out.put_u32(page.exact_count);
            out.put_opt_str(page.exact_top.as_deref())?;
            out.put_bool(page.has_wubi);
            out.put_bool(page.top_pinyin);
            out.put_bool(page.mix_available);
            out.put_bool(page.english_prefix);
            out.put_u64(page.generation);
            out.finish()
        }
        Response::QueryProbed(result) => {
            let mut out = Encoder::new(KIND_QUERY_PROBED);
            out.put_bool(result.pinyin_prefix);
            out.put_bool(result.english_prefix);
            out.put_u64(result.generation);
            out.finish()
        }
        Response::Associations(hits) => {
            if hits.len() > MAX_ASSOCIATION_LIMIT as usize {
                return Err(ProtoError::TooLarge(hits.len()));
            }
            let mut out = Encoder::new(KIND_ASSOCIATIONS);
            out.put_u32(hits.len() as u32);
            for hit in hits {
                out.put_str(hit, MAX_STRING_BYTES)?;
            }
            out.finish()
        }
        Response::Closed => Encoder::new(KIND_CLOSED).finish(),
        Response::Error(code) => {
            let mut out = Encoder::new(KIND_ERROR);
            out.put_u8(code.as_u8());
            out.finish()
        }
    }
}

fn decode_response(payload: &[u8]) -> Result<Response, ProtoError> {
    let (kind, body) = frame_header(payload)?;
    let mut input = Decoder::new(body);
    let response = match kind {
        KIND_HELLO_OK => Response::Hello {
            version: input.u8()?,
            capabilities: input.u32()?,
        },
        KIND_PONG => Response::Pong,
        KIND_BATCH_OK => {
            let english_count = input.u32()? as usize;
            if english_count > MAX_WORDS {
                return Err(ProtoError::TooLarge(english_count));
            }
            let mut english = Vec::with_capacity(english_count);
            for _ in 0..english_count {
                let ipa = input.opt_string()?;
                let gloss = input.opt_string()?;
                english.push(EnglishInfo { ipa, gloss });
            }
            let reverse_count = input.u32()? as usize;
            if reverse_count > MAX_WORDS {
                return Err(ProtoError::TooLarge(reverse_count));
            }
            let mut reverse = Vec::with_capacity(reverse_count);
            for _ in 0..reverse_count {
                let hit_count = input.u32()? as usize;
                if hit_count > MAX_REVERSE_LIMIT as usize {
                    return Err(ProtoError::TooLarge(hit_count));
                }
                let mut hits = Vec::with_capacity(hit_count);
                for _ in 0..hit_count {
                    let spelling = input.string(MAX_STRING_BYTES)?;
                    let pos = input.opt_string()?;
                    let ipa = input.opt_string()?;
                    hits.push(ReverseHit { spelling, pos, ipa });
                }
                reverse.push(hits);
            }
            Response::Batch(BatchResult { english, reverse })
        }
        KIND_QUERY_CONFIGURED => Response::QueryConfigured {
            generation: input.u64()?,
        },
        KIND_QUERY_PAGE => {
            let total = input.u32()?;
            let start = input.u32()?;
            let count = input.u32()? as usize;
            if count > MAX_QUERY_WINDOW {
                return Err(ProtoError::TooLarge(count));
            }
            let mut candidates = Vec::with_capacity(count);
            for _ in 0..count {
                candidates.push(get_query_candidate(&mut input)?);
            }
            let exact_count = input.u32()?;
            let exact_top = input.opt_string()?;
            let has_wubi = input.bool()?;
            let top_pinyin = input.bool()?;
            let mix_available = input.bool()?;
            let english_prefix = input.bool()?;
            let generation = input.u64()?;
            Response::QueryPage(QueryPage {
                total,
                start,
                candidates,
                exact_count,
                exact_top,
                has_wubi,
                top_pinyin,
                mix_available,
                english_prefix,
                generation,
            })
        }
        KIND_QUERY_PROBED => Response::QueryProbed(QueryProbeResult {
            pinyin_prefix: input.bool()?,
            english_prefix: input.bool()?,
            generation: input.u64()?,
        }),
        KIND_ASSOCIATIONS => {
            let count = input.u32()? as usize;
            if count > MAX_ASSOCIATION_LIMIT as usize {
                return Err(ProtoError::TooLarge(count));
            }
            let mut hits = Vec::with_capacity(count);
            for _ in 0..count {
                hits.push(input.string(MAX_STRING_BYTES)?);
            }
            Response::Associations(hits)
        }
        KIND_CLOSED => Response::Closed,
        KIND_ERROR => Response::Error(
            ErrorCode::from_u8(input.u8()?).ok_or(ProtoError::Malformed)?,
        ),
        _ => return Err(ProtoError::Malformed),
    };
    input.finish()?;
    Ok(response)
}

pub fn write_request<W: Write>(writer: &mut W, request: &Request) -> Result<(), ProtoError> {
    let payload = encode_request(request)?;
    write_frame(writer, &payload)
}

pub fn read_request<R: Read>(reader: &mut R) -> Result<Request, ProtoError> {
    let payload = read_frame(reader)?;
    decode_request(&payload)
}

pub fn write_response<W: Write>(writer: &mut W, response: &Response) -> Result<(), ProtoError> {
    let payload = encode_response(response)?;
    write_frame(writer, &payload)
}

pub fn read_response<R: Read>(reader: &mut R) -> Result<Response, ProtoError> {
    let payload = read_frame(reader)?;
    decode_response(&payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip_request(request: Request) {
        let mut bytes = Vec::new();
        write_request(&mut bytes, &request).unwrap();
        let decoded = read_request(&mut bytes.as_slice()).unwrap();
        assert_eq!(decoded, request);
    }

    fn roundtrip_response(response: Response) {
        let mut bytes = Vec::new();
        write_response(&mut bytes, &response).unwrap();
        let decoded = read_response(&mut bytes.as_slice()).unwrap();
        assert_eq!(decoded, response);
    }

    #[test]
    fn requests_round_trip_including_empty_and_batch_limits() {
        roundtrip_request(Request::Hello { version: VERSION });
        roundtrip_request(Request::Ping);
        roundtrip_request(Request::Batch {
            english: vec!["computer".into(), "COMPUTER".into()],
            reverse: vec!["电脑".into(), "不存在".into()],
            reverse_limit: 1,
        });
        roundtrip_request(Request::Batch {
            english: Vec::new(),
            reverse: Vec::new(),
            reverse_limit: 0,
        });
        // The exact limits are still accepted.
        roundtrip_request(Request::Batch {
            english: vec!["a".repeat(MAX_WORD_BYTES)],
            reverse: vec!["中".into(); MAX_WORDS],
            reverse_limit: MAX_REVERSE_LIMIT,
        });
    }

    #[test]
    fn responses_round_trip_with_optional_fields_and_hits() {
        roundtrip_response(Response::Hello {
            version: VERSION,
            capabilities: CAPABILITIES,
        });
        roundtrip_response(Response::Pong);
        roundtrip_response(Response::Error(ErrorCode::VersionMismatch));
        roundtrip_response(Response::Error(ErrorCode::BadRequest));
        roundtrip_response(Response::Error(ErrorCode::TooLarge));
        roundtrip_response(Response::Error(ErrorCode::Internal));
        roundtrip_response(Response::Batch(BatchResult {
            english: vec![
                EnglishInfo {
                    ipa: Some("/kəmˈpjutɚ/".into()),
                    gloss: Some("n. 电脑".into()),
                },
                EnglishInfo {
                    ipa: Some("/ˈsaɪnɔˌsɝ/".into()),
                    gloss: None,
                },
                EnglishInfo {
                    ipa: None,
                    gloss: None,
                },
            ],
            reverse: vec![
                vec![ReverseHit {
                    spelling: "computer".into(),
                    pos: Some("n.".into()),
                    ipa: Some("/kəmˈpjutɚ/".into()),
                }],
                Vec::new(),
            ],
        }));
    }

    #[test]
    fn bad_magic_version_and_truncated_frames_are_rejected() {
        let mut bytes = Vec::new();
        write_request(&mut bytes, &Request::Ping).unwrap();
        let mut bad_magic = bytes.clone();
        bad_magic[4] = b'X';
        assert!(matches!(read_request(&mut bad_magic.as_slice()), Err(ProtoError::BadMagic)));

        let mut bad_version = bytes.clone();
        bad_version[6] = VERSION + 1;
        assert!(matches!(
            read_request(&mut bad_version.as_slice()),
            Err(ProtoError::UnsupportedVersion(_))
        ));

        let truncated = &bytes[..bytes.len() - 1];
        assert!(matches!(read_request(&mut truncated.to_vec().as_slice()), Err(ProtoError::Io(_))));

        let short = vec![1, 0, 0, 0];
        assert!(matches!(read_request(&mut short.as_slice()), Err(ProtoError::Malformed)));

        let mut trailing = bytes.clone();
        trailing.extend_from_slice(&[0]);
        // A trailing byte inside the payload length is malformed, not ignored.
        let mut body = trailing[4..].to_vec();
        body.push(0);
        let mut framed = Vec::new();
        framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
        framed.extend_from_slice(&body);
        assert!(matches!(read_request(&mut framed.as_slice()), Err(ProtoError::Malformed)));
    }

    #[test]
    fn oversized_frames_and_fields_are_rejected_before_allocation() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&((MAX_FRAME + 1) as u32).to_le_bytes());
        assert!(matches!(
            read_request(&mut frame.as_slice()),
            Err(ProtoError::TooLarge(size)) if size == MAX_FRAME + 1
        ));

        let mut out = Vec::new();
        let too_long_word = Request::Batch {
            english: vec!["a".repeat(MAX_WORD_BYTES + 1)],
            reverse: Vec::new(),
            reverse_limit: 1,
        };
        assert!(matches!(write_request(&mut out, &too_long_word), Err(ProtoError::TooLarge(_))));

        let too_many = Request::Batch {
            english: vec!["a".into(); MAX_WORDS + 1],
            reverse: Vec::new(),
            reverse_limit: 1,
        };
        assert!(matches!(write_request(&mut Vec::new(), &too_many), Err(ProtoError::TooLarge(_))));

        let too_many_reverse = Request::Batch {
            english: Vec::new(),
            reverse: vec!["中".into(); MAX_WORDS + 1],
            reverse_limit: 1,
        };
        assert!(matches!(
            write_request(&mut Vec::new(), &too_many_reverse),
            Err(ProtoError::TooLarge(_))
        ));

        let bad_limit = Request::Batch {
            english: Vec::new(),
            reverse: Vec::new(),
            reverse_limit: MAX_REVERSE_LIMIT + 1,
        };
        assert!(matches!(write_request(&mut Vec::new(), &bad_limit), Err(ProtoError::TooLarge(_))));
    }

    #[test]
    fn invalid_utf8_and_unknown_kinds_are_rejected() {
        let payload = |kind: u8, body: &[u8]| {
            let mut buf = Vec::new();
            buf.extend_from_slice(&MAGIC);
            buf.push(VERSION);
            buf.push(kind);
            buf.extend_from_slice(body);
            let mut framed = Vec::new();
            framed.extend_from_slice(&(buf.len() as u32).to_le_bytes());
            framed.extend_from_slice(&buf);
            framed
        };

        let mut invalid_utf8 = Vec::new();
        invalid_utf8.extend_from_slice(&1u32.to_le_bytes());
        invalid_utf8.extend_from_slice(&[0xff]);
        let mut body = Vec::new();
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&invalid_utf8);
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        assert!(matches!(
            read_request(&mut payload(KIND_BATCH, &body).as_slice()),
            Err(ProtoError::Malformed)
        ));
        assert!(matches!(
            read_request(&mut payload(0x7f, &[]).as_slice()),
            Err(ProtoError::Malformed)
        ));
        assert!(matches!(
            read_response(&mut payload(0x7f, &[]).as_slice()),
            Err(ProtoError::Malformed)
        ));
    }

    #[test]
    fn query_requests_and_responses_round_trip() {
        let settings = QuerySettings {
            pinyin_mix: true,
            max_candidates: 5,
            candidate_order: 1,
            candidate_encoding: true,
            pinyin_hint: false,
            dedup_candidates: true,
            group_candidates: true,
        };
        let english = QueryEnglish {
            enabled: true,
            raw: false,
            candidates: true,
            protect: true,
            learn: false,
            space: true,
            customary_case: false,
            mode: 2,
            mixed_raw: true,
            personal: vec!["mesh".into(), "wubi".into()],
        };
        roundtrip_request(Request::QueryConfigure {
            session: 42,
            settings: settings.clone(),
            english: Some(english.clone()),
            learning: "ni hao".into(),
        });
        roundtrip_request(Request::QueryConfigure {
            session: 42,
            settings: settings.clone(),
            english: None,
            learning: String::new(),
        });
        roundtrip_request(Request::QueryRefresh {
            session: 42,
            buffer: "shanghai".into(),
            staged_nonempty: true,
            start: 5,
            limit: MAX_QUERY_WINDOW as u32,
        });
        roundtrip_request(Request::QueryProbe {
            session: 42,
            buffer: "shi".into(),
        });
        roundtrip_request(Request::Associate {
            session: 42,
            prefix: "中国".into(),
            allow_single: true,
            limit: MAX_ASSOCIATION_LIMIT,
        });
        roundtrip_request(Request::QueryClose { session: 42 });

        roundtrip_response(Response::QueryConfigured { generation: 7 });
        roundtrip_response(Response::QueryPage(QueryPage {
            total: 1234,
            start: 5,
            candidates: vec![
                QueryCandidate {
                    word: "上海".into(),
                    code: "hhit".into(),
                    weight: 100,
                    exact: true,
                    pinyin: false,
                    english: false,
                    initials: String::new(),
                    hint: Some("上海".into()),
                },
                QueryCandidate {
                    word: "shanghai".into(),
                    code: "s".into(),
                    weight: 1,
                    exact: false,
                    pinyin: true,
                    english: true,
                    initials: vec!['s', 'h'].into_iter().collect(),
                    hint: None,
                },
            ],
            exact_count: 1,
            exact_top: Some("上海".into()),
            has_wubi: true,
            top_pinyin: false,
            mix_available: true,
            english_prefix: true,
            generation: 8,
        }));
        roundtrip_response(Response::QueryProbed(QueryProbeResult {
            pinyin_prefix: true,
            english_prefix: false,
            generation: 8,
        }));
        roundtrip_response(Response::Associations(vec!["人民".into(), "中国".into()]));
        roundtrip_response(Response::Closed);
        roundtrip_response(Response::Error(ErrorCode::SessionUnknown));
    }

    #[test]
    fn query_bounds_are_enforced() {
        let settings = QuerySettings {
            pinyin_mix: false,
            max_candidates: 5,
            candidate_order: 0,
            candidate_encoding: false,
            pinyin_hint: false,
            dedup_candidates: false,
            group_candidates: false,
        };
        let too_wide_page = Request::QueryRefresh {
            session: 1,
            buffer: "a".into(),
            staged_nonempty: false,
            start: 0,
            limit: MAX_QUERY_WINDOW as u32 + 1,
        };
        assert!(matches!(write_request(&mut Vec::new(), &too_wide_page), Err(ProtoError::TooLarge(_))));
        let too_long_buffer = Request::QueryRefresh {
            session: 1,
            buffer: "a".repeat(MAX_BUFFER_BYTES + 1),
            staged_nonempty: false,
            start: 0,
            limit: 5,
        };
        assert!(matches!(
            write_request(&mut Vec::new(), &too_long_buffer),
            Err(ProtoError::TooLarge(_))
        ));
        let too_many_associations = Request::Associate {
            session: 1,
            prefix: "中".into(),
            allow_single: false,
            limit: MAX_ASSOCIATION_LIMIT + 1,
        };
        assert!(matches!(
            write_request(&mut Vec::new(), &too_many_associations),
            Err(ProtoError::TooLarge(_))
        ));
        let too_long_learning = Request::QueryConfigure {
            session: 1,
            settings: settings.clone(),
            english: None,
            learning: "x".repeat(MAX_LEARNING_BYTES + 1),
        };
        assert!(matches!(
            write_request(&mut Vec::new(), &too_long_learning),
            Err(ProtoError::TooLarge(_))
        ));
        let too_many_personal = Request::QueryConfigure {
            session: 1,
            settings,
            english: Some(QueryEnglish {
                enabled: true,
                raw: false,
                candidates: false,
                protect: false,
                learn: false,
                space: false,
                customary_case: false,
                mode: 0,
                mixed_raw: false,
                personal: vec!["a".into(); MAX_PERSONAL_WORDS + 1],
            }),
            learning: String::new(),
        };
        assert!(matches!(
            write_request(&mut Vec::new(), &too_many_personal),
            Err(ProtoError::TooLarge(_))
        ));
        let too_many_candidates = Response::QueryPage(QueryPage {
            total: 0,
            start: 0,
            candidates: Vec::new(),
            exact_count: 0,
            exact_top: None,
            has_wubi: false,
            top_pinyin: false,
            mix_available: false,
            english_prefix: false,
            generation: 0,
        });
        roundtrip_response(too_many_candidates);
        let oversized_page = Response::QueryPage(QueryPage {
            total: 0,
            start: 0,
            candidates: vec![
                QueryCandidate {
                    word: "中".into(),
                    code: "k".into(),
                    weight: 0,
                    exact: false,
                    pinyin: false,
                    english: false,
                    initials: String::new(),
                    hint: None,
                };
                MAX_QUERY_WINDOW + 1
            ],
            exact_count: 0,
            exact_top: None,
            has_wubi: false,
            top_pinyin: false,
            mix_available: false,
            english_prefix: false,
            generation: 0,
        });
        assert!(matches!(
            write_response(&mut Vec::new(), &oversized_page),
            Err(ProtoError::TooLarge(_))
        ));
    }

    #[test]
    fn response_string_bounds_are_enforced() {
        let response = Response::Batch(BatchResult {
            english: vec![EnglishInfo {
                ipa: None,
                gloss: Some("x".repeat(MAX_STRING_BYTES + 1)),
            }],
            reverse: Vec::new(),
        });
        assert!(matches!(write_response(&mut Vec::new(), &response), Err(ProtoError::TooLarge(_))));
    }
}
