//! Bounded GGUF metadata inspection for the AI management center.
//!
//! The settings process never loads a model here and never runs inference.
//! Only the GGUF header and metadata section are read, with fixed size and
//! entry limits. Fields that the file does not declare stay explicitly
//! unknown. File names are never inspected to guess a model's role.

use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};

/// Little-endian `GGUF` magic.
const GGUF_MAGIC: u32 = 0x4655_4747;
const MAX_METADATA_ENTRIES: u64 = 16_384;
const MAX_KEY_BYTES: u64 = 1_024;
const MAX_TEXT_BYTES: u64 = 1 << 20;
const MAX_STRING_BYTES: u64 = 64 << 20;
const MAX_ARRAY_ELEMENTS: u64 = 8_000_000;
const MAX_TRAVERSED_BYTES: u64 = 128 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    BadMagic,
    UnsupportedVersion(u32),
    Truncated,
    InvalidKey,
    BadValueType(u32),
    NestedArray,
    InvalidUtf8,
    TooLarge(&'static str),
    Io(String),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => write!(f, "不是 GGUF 文件（文件头不匹配）"),
            Self::UnsupportedVersion(version) => {
                write!(f, "不支持的 GGUF 版本 {version}（仅支持 2、3）")
            }
            Self::Truncated => write!(f, "文件在元数据结束前截断"),
            Self::InvalidKey => write!(f, "元数据包含空键名"),
            Self::BadValueType(kind) => write!(f, "未知的元数据值类型 {kind}"),
            Self::NestedArray => write!(f, "元数据包含不支持的嵌套数组"),
            Self::InvalidUtf8 => write!(f, "元数据字符串不是有效 UTF-8"),
            Self::TooLarge(what) => write!(f, "元数据超出安全上限：{what}"),
            Self::Io(error) => write!(f, "读取失败：{error}"),
        }
    }
}

/// Reads from a slice of the file, enforcing every bound before seeking or
/// allocating. `traversed` counts both bytes read and bytes skipped.
struct Reader<R> {
    inner: R,
    pos: u64,
    len: u64,
    traversed: u64,
}

impl<R: Read + Seek> Reader<R> {
    fn new(inner: R, len: u64) -> Self {
        Self {
            inner,
            pos: 0,
            len,
            traversed: 0,
        }
    }

    fn take(&mut self, bytes: u64) -> Result<(), ReadError> {
        let end = self
            .pos
            .checked_add(bytes)
            .ok_or(ReadError::TooLarge("偏移溢出"))?;
        if end > self.len {
            return Err(ReadError::Truncated);
        }
        self.traversed = self
            .traversed
            .checked_add(bytes)
            .ok_or(ReadError::TooLarge("元数据长度溢出"))?;
        if self.traversed > MAX_TRAVERSED_BYTES {
            return Err(ReadError::TooLarge("元数据遍历超过 128 MiB"));
        }
        self.pos = end;
        Ok(())
    }

    fn read_exact(&mut self, bytes: &mut [u8]) -> Result<(), ReadError> {
        self.take(bytes.len() as u64)?;
        self.inner
            .read_exact(bytes)
            .map_err(|error| ReadError::Io(error.to_string()))
    }

    fn skip(&mut self, bytes: u64) -> Result<(), ReadError> {
        self.take(bytes)?;
        if bytes == 0 {
            return Ok(());
        }
        self.inner
            .seek(SeekFrom::Start(self.pos))
            .map_err(|error| ReadError::Io(error.to_string()))?;
        Ok(())
    }

    fn u8(&mut self) -> Result<u8, ReadError> {
        let mut bytes = [0; 1];
        self.read_exact(&mut bytes)?;
        Ok(bytes[0])
    }

    fn u16(&mut self) -> Result<u16, ReadError> {
        let mut bytes = [0; 2];
        self.read_exact(&mut bytes)?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> Result<u32, ReadError> {
        let mut bytes = [0; 4];
        self.read_exact(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64, ReadError> {
        let mut bytes = [0; 8];
        self.read_exact(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// A GGUF string is a `u64` byte length followed by UTF-8 bytes.
    fn string(&mut self, limit: u64) -> Result<String, ReadError> {
        let len = self.u64()?;
        if len > limit {
            return Err(ReadError::TooLarge("字符串字段过长"));
        }
        let len = usize::try_from(len).map_err(|_| ReadError::TooLarge("字符串字段过长"))?;
        let mut bytes = vec![0; len];
        self.read_exact(&mut bytes)?;
        String::from_utf8(bytes).map_err(|_| ReadError::InvalidUtf8)
    }

    fn skip_string(&mut self) -> Result<(), ReadError> {
        let len = self.u64()?;
        if len > MAX_STRING_BYTES {
            return Err(ReadError::TooLarge("字符串值超过 64 MiB"));
        }
        self.skip(len)
    }

    /// Reads an unsigned integer field. Other value types are skipped and
    /// reported as unknown instead of being coerced.
    fn number(&mut self, kind: u32) -> Result<Option<u64>, ReadError> {
        match kind {
            0 => Ok(Some(self.u8()? as u64)),
            2 => Ok(Some(self.u16()? as u64)),
            4 => Ok(Some(self.u32()? as u64)),
            10 => Ok(Some(self.u64()?)),
            1 => Ok(u64::try_from(self.u8()? as i8).ok()),
            3 => Ok(u64::try_from(self.u16()? as i16).ok()),
            5 => Ok(u64::try_from(self.u32()? as i32).ok()),
            11 => Ok(u64::try_from(self.u64()? as i64).ok()),
            _ => {
                self.skip_value(kind)?;
                Ok(None)
            }
        }
    }

    fn text(&mut self, kind: u32, limit: u64) -> Result<Option<String>, ReadError> {
        if kind == 8 {
            Ok(Some(self.string(limit)?))
        } else {
            self.skip_value(kind)?;
            Ok(None)
        }
    }

    fn boolean(&mut self, kind: u32) -> Result<Option<bool>, ReadError> {
        if kind == 7 {
            Ok(Some(self.u8()? != 0))
        } else {
            self.skip_value(kind)?;
            Ok(None)
        }
    }

    /// Scans a tokenizer vocabulary but retains only bounded, special-looking
    /// strings. The full array is still traversed within the file limits.
    fn token_strings(&mut self, kind: u32) -> Result<Option<Vec<String>>, ReadError> {
        if kind != 9 {
            self.skip_value(kind)?;
            return Ok(None);
        }
        let element = self.u32()?;
        let count = self.u64()?;
        if count > MAX_ARRAY_ELEMENTS {
            return Err(ReadError::TooLarge("数组元素过多"));
        }
        if element == 9 {
            return Err(ReadError::NestedArray);
        }
        if element != 8 {
            let size = scalar_size(element).ok_or(ReadError::BadValueType(element))?;
            let bytes = size
                .checked_mul(count)
                .ok_or(ReadError::TooLarge("数组长度溢出"))?;
            self.skip(bytes)?;
            return Ok(None);
        }
        let mut tokens = Vec::new();
        for _ in 0..count {
            let len = self.u64()?;
            if len > MAX_STRING_BYTES {
                return Err(ReadError::TooLarge("字符串值超过 64 MiB"));
            }
            let candidate = tokens.len() < 512 && len <= 512;
            if candidate {
                let len = usize::try_from(len).map_err(|_| ReadError::TooLarge("字符串字段过长"))?;
                let mut bytes = vec![0; len];
                self.read_exact(&mut bytes)?;
                let token = String::from_utf8_lossy(&bytes).into_owned();
                if token.starts_with('<') || token.contains('｜') {
                    tokens.push(token);
                }
            } else {
                self.skip(len)?;
            }
        }
        Ok(Some(tokens))
    }

    fn skip_value(&mut self, kind: u32) -> Result<(), ReadError> {
        match kind {
            0 | 1 | 7 => self.skip(1),
            2 | 3 => self.skip(2),
            4 | 5 | 6 => self.skip(4),
            10 | 11 | 12 => self.skip(8),
            8 => self.skip_string(),
            9 => {
                let element = self.u32()?;
                let count = self.u64()?;
                if count > MAX_ARRAY_ELEMENTS {
                    return Err(ReadError::TooLarge("数组元素过多"));
                }
                if element == 9 {
                    return Err(ReadError::NestedArray);
                }
                if element == 8 {
                    for _ in 0..count {
                        self.skip_string()?;
                    }
                    Ok(())
                } else {
                    let size = scalar_size(element).ok_or(ReadError::BadValueType(element))?;
                    let bytes = size
                        .checked_mul(count)
                        .ok_or(ReadError::TooLarge("数组长度溢出"))?;
                    self.skip(bytes)
                }
            }
            _ => Err(ReadError::BadValueType(kind)),
        }
    }
}

fn scalar_size(kind: u32) -> Option<u64> {
    match kind {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4 | 5 | 6 => Some(4),
        10 | 11 | 12 => Some(8),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Architecture,
    Name,
    FileType,
    QuantizationVersion,
    Alignment,
    ContextLength,
    EmbeddingLength,
    BlockCount,
    SplitCount,
    SplitNo,
    ProjectorType,
    ProjectionDim,
    VisionEmbedding,
    ImageSize,
    PatchSize,
    HasVisionEncoder,
    ChatTemplate,
    SpecialToken,
    Tokens,
    Other,
}

fn field(key: &str) -> Field {
    match key {
        "general.architecture" => Field::Architecture,
        "general.name" => Field::Name,
        "general.file_type" => Field::FileType,
        "general.quantization_version" => Field::QuantizationVersion,
        "general.alignment" => Field::Alignment,
        "split.count" => Field::SplitCount,
        "split.no" => Field::SplitNo,
        "clip.projector_type" | "clip.vision.projector_type" => Field::ProjectorType,
        "clip.vision.projection_dim" => Field::ProjectionDim,
        "clip.vision.embedding_length" => Field::VisionEmbedding,
        "clip.vision.image_size" => Field::ImageSize,
        "clip.vision.patch_size" => Field::PatchSize,
        "clip.has_vision_encoder" => Field::HasVisionEncoder,
        "tokenizer.chat_template" => Field::ChatTemplate,
        "tokenizer.ggml.bos_token"
        | "tokenizer.ggml.eos_token"
        | "tokenizer.ggml.unknown_token"
        | "tokenizer.ggml.padding_token" => Field::SpecialToken,
        "tokenizer.ggml.tokens" => Field::Tokens,
        _ if key.ends_with(".context_length") => Field::ContextLength,
        _ if key.ends_with(".embedding_length") => Field::EmbeddingLength,
        _ if key.ends_with(".block_count") => Field::BlockCount,
        _ => Field::Other,
    }
}

#[derive(Default)]
struct Raw {
    architecture: Option<String>,
    name: Option<String>,
    file_type: Option<u64>,
    quantization_version: Option<u64>,
    alignment: Option<u64>,
    context_length: Option<u64>,
    embedding_length: Option<u64>,
    block_count: Option<u64>,
    split_count: Option<u64>,
    split_no: Option<u64>,
    projector_type: Option<String>,
    projection_dim: Option<u64>,
    vision_embedding: Option<u64>,
    image_size: Option<u64>,
    patch_size: Option<u64>,
    has_vision_encoder: Option<bool>,
    chat_template: Option<String>,
    special_tokens: Vec<String>,
    clip_seen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Projector {
    pub projector_type: Option<String>,
    pub projection_dim: Option<u64>,
    pub vision_embedding_length: Option<u64>,
    pub image_size: Option<u64>,
    pub patch_size: Option<u64>,
    pub has_vision_encoder: Option<bool>,
}

impl Projector {
    pub fn summary(
        &self,
        file_size: u64,
        architecture: Option<&str>,
        quantization: &str,
    ) -> String {
        let architecture = architecture.unwrap_or("未知");
        let kind = self.projector_type.as_deref().unwrap_or("未知");
        let dimension = optional_number(self.projection_dim);
        let mut summary = format!(
            "架构 {architecture}；量化 {quantization}；投影类型 {kind}；投影维度 {dimension}；{}",
            human_size(file_size)
        );
        if let Some(embedding) = self.vision_embedding_length {
            summary.push_str(&format!("；视觉嵌入 {embedding}"));
        }
        if let Some(image) = self.image_size {
            summary.push_str(&format!("；图像 {image}"));
            if let Some(patch) = self.patch_size {
                summary.push_str(&format!(" / 切片 {patch}"));
            }
        }
        if let Some(vision) = self.has_vision_encoder {
            summary.push_str(if vision {
                "；视觉编码器 有"
            } else {
                "；视觉编码器 无"
            });
        }
        summary
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub version: u32,
    pub tensor_count: u64,
    pub metadata_count: u64,
    pub file_size: u64,
    pub architecture: Option<String>,
    pub name: Option<String>,
    pub file_type: Option<u64>,
    pub quantization: String,
    pub quantization_version: Option<u64>,
    pub context_length: Option<u64>,
    pub embedding_length: Option<u64>,
    pub block_count: Option<u64>,
    pub split_count: Option<u64>,
    pub split_no: Option<u64>,
    pub projector: Option<Projector>,
    /// The model's embedded chat template, when it declares one.
    pub chat_template: Option<String>,
    /// Literal special tokens that begin with `<` or use full-width bars. The
    /// tokens array is bounded so a huge vocabulary cannot be retained.
    pub special_tokens: Vec<String>,
}

impl Metadata {
    /// A projector is identified by explicit projection metadata, never by a
    /// file name. `clip.has_vision_encoder` alone is not enough: a multimodal
    /// main model may also carry it.
    pub fn looks_like_projector(&self) -> bool {
        self.architecture
            .as_deref()
            .is_some_and(|architecture| architecture.eq_ignore_ascii_case("clip"))
            || self.projector.as_ref().is_some_and(|projector| {
                projector.projector_type.is_some() || projector.projection_dim.is_some()
            })
    }

    /// Compares the model's embedded template and literal special tokens with
    /// the original Hy-MT3 markers. It never derives a new template from a file
    /// name or from another Hy-MT version.
    pub fn hy_mt_template_diagnosis(&self) -> String {
        if self.chat_template.is_none() && self.special_tokens.is_empty() {
            return "未内嵌可读的聊天模板或特殊标记，无法确认 Hy-MT3 模板兼容性；翻译前会按实际词表校验并阻止不匹配的标记，不猜测 7B 约定。".to_owned();
        }
        let markers = [
            ("BOS", wubi_ai_proto::HY_MT_BOS),
            ("用户", wubi_ai_proto::HY_MT_USER),
            ("助手", wubi_ai_proto::HY_MT_ASSISTANT),
        ];
        let mut missing = Vec::new();
        for (label, marker) in markers {
            let in_template = self
                .chat_template
                .as_deref()
                .is_some_and(|template| template.contains(marker));
            let in_tokens = self.special_tokens.iter().any(|token| token == marker);
            if !in_template && !in_tokens {
                missing.push(label);
            }
        }
        if missing.is_empty() {
            "内嵌模板或特殊标记包含内置 Hy-MT3 三个标记；未解析模板语法，加载后仍按实际词表和固定双向样例校验。".to_owned()
        } else {
            format!(
                "内嵌模板/特殊标记缺少内置标记（{}）；可能不是 Hy-MT3 1.8B 格式。不猜测定制，请恢复默认模板或选择匹配模型。",
                missing.join("、")
            )
        }
    }

    pub fn summary(&self) -> String {
        let mut summary = format!(
            "架构 {}；量化 {}；{}；张量 {}；GGUF v{}",
            self.architecture.as_deref().unwrap_or("未知（元数据未提供）"),
            self.quantization,
            human_size(self.file_size),
            self.tensor_count,
            self.version
        );
        if let Some(context) = self.context_length {
            summary.push_str(&format!("；上下文 {context}"));
        }
        if let Some(embedding) = self.embedding_length {
            summary.push_str(&format!("；嵌入 {embedding}"));
        }
        if let Some(version) = self.quantization_version {
            summary.push_str(&format!("；量化版本 {version}"));
        }
        summary
    }
}

fn optional_number(value: Option<u64>) -> String {
    value.map_or_else(|| "未知".to_owned(), |value| value.to_string())
}

/// GGML file type names used by `general.file_type`. Unknown values keep the
/// raw number so the interface never invents a quantization.
pub fn quantization_name(file_type: Option<u64>) -> String {
    let Some(file_type) = file_type else {
        return "未知（元数据未提供）".to_owned();
    };
    let name = match file_type {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        4 => "Q4_1（部分 F16）",
        7 => "Q8_0",
        8 => "Q5_0",
        9 => "Q5_1",
        10 => "Q2_K",
        11 => "Q3_K_S",
        12 => "Q3_K_M",
        13 => "Q3_K_L",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        19 => "IQ2_XXS",
        20 => "IQ2_XS",
        21 => "Q2_K_S",
        22 => "IQ3_XS",
        23 => "IQ3_XXS",
        24 => "IQ1_S",
        25 => "IQ4_NL",
        26 => "IQ3_S",
        27 => "IQ3_M",
        28 => "IQ2_S",
        29 => "IQ2_M",
        30 => "IQ4_XS",
        31 => "IQ1_M",
        32 => "BF16",
        33 => "Q4_0_4_4",
        34 => "Q4_0_4_8",
        35 => "Q4_0_8_8",
        36 => "TQ1_0",
        37 => "TQ2_0",
        38 => "MXFP4_MOE",
        _ => return format!("未知（file_type={file_type}）"),
    };
    name.to_owned()
}

pub fn human_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let bytes_f = bytes as f64;
    if bytes_f >= GIB {
        format!("{:.1} GiB", bytes_f / GIB)
    } else if bytes_f >= MIB {
        format!("{:.1} MiB", bytes_f / MIB)
    } else if bytes_f >= KIB {
        format!("{:.1} KiB", bytes_f / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Parses the GGUF header and metadata section from any bounded reader.
/// `file_size` must be the real length so every skip can be checked.
pub fn probe_reader<R: Read + Seek>(
    reader: R,
    file_size: u64,
) -> Result<Metadata, ReadError> {
    let mut reader = Reader::new(reader, file_size);
    if reader.u32()? != GGUF_MAGIC {
        return Err(ReadError::BadMagic);
    }
    let version = reader.u32()?;
    if !(2..=3).contains(&version) {
        return Err(ReadError::UnsupportedVersion(version));
    }
    let tensor_count = reader.u64()?;
    let metadata_count = reader.u64()?;
    if metadata_count > MAX_METADATA_ENTRIES {
        return Err(ReadError::TooLarge("元数据条目过多"));
    }

    let mut raw = Raw::default();
    for _ in 0..metadata_count {
        let key = reader.string(MAX_KEY_BYTES)?;
        if key.is_empty() {
            return Err(ReadError::InvalidKey);
        }
        if key.starts_with("clip.") {
            raw.clip_seen = true;
        }
        let kind = reader.u32()?;
        match field(&key) {
            Field::Architecture => raw.architecture = reader.text(kind, MAX_TEXT_BYTES)?,
            Field::Name => raw.name = reader.text(kind, MAX_TEXT_BYTES)?,
            Field::FileType => raw.file_type = reader.number(kind)?,
            Field::QuantizationVersion => raw.quantization_version = reader.number(kind)?,
            Field::Alignment => raw.alignment = reader.number(kind)?,
            Field::ContextLength => raw.context_length = reader.number(kind)?,
            Field::EmbeddingLength => raw.embedding_length = reader.number(kind)?,
            Field::BlockCount => raw.block_count = reader.number(kind)?,
            Field::SplitCount => raw.split_count = reader.number(kind)?,
            Field::SplitNo => raw.split_no = reader.number(kind)?,
            Field::ProjectorType => raw.projector_type = reader.text(kind, MAX_TEXT_BYTES)?,
            Field::ProjectionDim => raw.projection_dim = reader.number(kind)?,
            Field::VisionEmbedding => raw.vision_embedding = reader.number(kind)?,
            Field::ImageSize => raw.image_size = reader.number(kind)?,
            Field::PatchSize => raw.patch_size = reader.number(kind)?,
            Field::HasVisionEncoder => raw.has_vision_encoder = reader.boolean(kind)?,
            Field::ChatTemplate => raw.chat_template = reader.text(kind, MAX_TEXT_BYTES)?,
            Field::SpecialToken => {
                if let Some(token) = reader.text(kind, MAX_TEXT_BYTES)? {
                    raw.special_tokens.push(token);
                }
            }
            Field::Tokens => {
                if let Some(tokens) = reader.token_strings(kind)? {
                    raw.special_tokens.extend(tokens);
                }
            }
            Field::Other => reader.skip_value(kind)?,
        }
    }

    let projector = raw.clip_seen.then(|| Projector {
        projector_type: raw.projector_type,
        projection_dim: raw.projection_dim,
        vision_embedding_length: raw.vision_embedding,
        image_size: raw.image_size,
        patch_size: raw.patch_size,
        has_vision_encoder: raw.has_vision_encoder,
    });
    Ok(Metadata {
        version,
        tensor_count,
        metadata_count,
        file_size,
        architecture: raw.architecture,
        name: raw.name,
        file_type: raw.file_type,
        quantization: quantization_name(raw.file_type),
        quantization_version: raw.quantization_version,
        context_length: raw.context_length,
        embedding_length: raw.embedding_length,
        block_count: raw.block_count,
        split_count: raw.split_count,
        split_no: raw.split_no,
        projector,
        chat_template: raw.chat_template,
        special_tokens: raw.special_tokens,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    NotConfigured,
    Missing,
    NotAFile,
    Error(String),
    Ready(Metadata),
}

fn probe_optional(path: Option<&str>) -> FileState {
    let Some(path) = path.map(str::trim).filter(|path| !path.is_empty()) else {
        return FileState::NotConfigured;
    };
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return FileState::Missing,
        Err(error) => return FileState::Error(error.to_string()),
    };
    if !metadata.is_file() {
        return FileState::NotAFile;
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => return FileState::Error(error.to_string()),
    };
    match probe_reader(file, metadata.len()) {
        Ok(metadata) => FileState::Ready(metadata),
        Err(error) => FileState::Error(error.to_string()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Translation,
    General,
    Ocr,
    Vision,
}

impl Role {
    pub const ALL: [Self; 4] = [Self::Translation, Self::General, Self::Ocr, Self::Vision];

    pub fn has_projector(self) -> bool {
        matches!(self, Self::Ocr | Self::Vision)
    }

    fn model_label(self) -> &'static str {
        match self {
            Self::Translation => "翻译模型",
            Self::General | Self::Vision => "通用模型",
            Self::Ocr => "OCR 主模型",
        }
    }

    fn projector_label(self) -> &'static str {
        match self {
            Self::Ocr => "OCR 投影",
            Self::Vision => "视觉投影",
            _ => "投影",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Unconfigured,
    NeedsAttention,
    UnknownModel,
    ProjectorInModelSlot,
    NotProjector,
    ProjectorWithoutVision,
    TextModel,
    PairUnconfirmed,
    PairMatch(u64),
    PairMismatch { model: u64, projector: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotReport {
    pub model: FileState,
    pub projector: Option<FileState>,
    pub verdict: Verdict,
}

impl SlotReport {
    pub fn needs_attention(&self) -> bool {
        matches!(
            self.verdict,
            Verdict::NeedsAttention
                | Verdict::ProjectorInModelSlot
                | Verdict::NotProjector
                | Verdict::ProjectorWithoutVision
                | Verdict::PairMismatch { .. }
        )
    }

    pub fn verdict_text(&self, role: Role) -> String {
        match &self.verdict {
            Verdict::Unconfigured => {
                if role.has_projector() {
                    "尚未配置主模型或对应投影。".to_owned()
                } else {
                    "尚未配置模型文件。".to_owned()
                }
            }
            Verdict::NeedsAttention => "有文件缺失或无法读取，请先处理上面的提示。".to_owned(),
            Verdict::UnknownModel => {
                "元数据缺少架构字段，无法判断模型用途（未按文件名推断）。".to_owned()
            }
            Verdict::ProjectorInModelSlot => {
                "主模型位置的文件是投影文件，不能作为独立模型。".to_owned()
            }
            Verdict::NotProjector => {
                "投影位置的文件未发现可识别的视觉投影元数据；无法确认兼容性，请核对工具链要求或实际加载验证。".to_owned()
            }
            Verdict::ProjectorWithoutVision => {
                "投影元数据声明没有视觉编码器，不能用于当前视觉或 OCR 用途；请更换投影。"
                    .to_owned()
            }
            Verdict::TextModel if role == Role::Translation => {
                "文本模型元数据结构可读取；未加载模型，翻译模板兼容性需实际推理验证。"
                    .to_owned()
            }
            Verdict::TextModel => {
                "文本模型元数据结构可读取；未加载模型，指令能力需实际推理验证。".to_owned()
            }
            Verdict::PairUnconfirmed => {
                "模型嵌入维度或投影维度未知；无法确认匹配与兼容性，需实际推理验证。".to_owned()
            }
            Verdict::PairMatch(dimension) => format!(
                "模型嵌入维度与投影维度一致（{dimension}）；架构族匹配无法仅凭元数据确认，需实际推理验证。仅元数据初筛。"
            ),
            Verdict::PairMismatch { model, projector } => format!(
                "模型嵌入维度（{model}）与投影维度（{projector}）不一致，请更换匹配投影。"
            ),
        }
    }

    pub fn text(&self, role: Role) -> String {
        let mut lines = Vec::new();
        match &self.model {
            FileState::NotConfigured => {
                lines.push(format!("{}：未配置。", role.model_label()));
            }
            FileState::Missing => {
                lines.push(format!("{}：找不到文件，请重新选择。", role.model_label()));
            }
            FileState::NotAFile => {
                lines.push(format!("{}：路径不是文件。", role.model_label()));
            }
            FileState::Error(error) => {
                lines.push(format!("{}：无法读取元数据（{error}）。", role.model_label()));
            }
            FileState::Ready(metadata) => {
                lines.push(format!("{}：{}", role.model_label(), metadata.summary()));
                if role == Role::Translation {
                    lines.push(format!("Hy-MT3 模板：{}", metadata.hy_mt_template_diagnosis()));
                }
            }
        }
        if let Some(projector) = &self.projector {
            let label = role.projector_label();
            match projector {
                FileState::NotConfigured => lines.push(format!("{label}：未配置。")),
                FileState::Missing => {
                    lines.push(format!("{label}：找不到文件，请重新选择。"));
                }
                FileState::NotAFile => lines.push(format!("{label}：路径不是文件。")),
                FileState::Error(error) => {
                    lines.push(format!("{label}：无法读取元数据（{error}）。"));
                }
                FileState::Ready(metadata) => {
                    let summary = metadata.projector.as_ref().map_or_else(
                        || metadata.summary(),
                        |projector| {
                            projector.summary(
                                metadata.file_size,
                                metadata.architecture.as_deref(),
                                &metadata.quantization,
                            )
                        },
                    );
                    lines.push(format!("{label}：{summary}"));
                }
            }
        }
        lines.push(format!("初筛：{}", self.verdict_text(role)));
        lines.join("\n")
    }
}

fn is_file_error(state: &FileState) -> bool {
    matches!(
        state,
        FileState::Missing | FileState::NotAFile | FileState::Error(_)
    )
}

/// Pure screening of already-read states, so synthetic tests never touch a
/// file. The role always comes from the configured slot, not from a name.
pub fn screen_states(
    _role: Role,
    model: FileState,
    projector: Option<FileState>,
) -> SlotReport {
    let verdict = match &projector {
        None => match &model {
            FileState::NotConfigured => Verdict::Unconfigured,
            state if is_file_error(state) => Verdict::NeedsAttention,
            FileState::Ready(metadata) if metadata.looks_like_projector() => {
                Verdict::ProjectorInModelSlot
            }
            FileState::Ready(metadata) if metadata.architecture.is_none() => {
                Verdict::UnknownModel
            }
            FileState::Ready(_) => Verdict::TextModel,
            _ => Verdict::NeedsAttention,
        },
        Some(projector_state) => {
            if matches!(&model, FileState::NotConfigured)
                && matches!(&projector_state, FileState::NotConfigured)
            {
                Verdict::Unconfigured
            } else if matches!(&model, FileState::NotConfigured)
                || matches!(&projector_state, FileState::NotConfigured)
                || is_file_error(&model)
                || is_file_error(projector_state)
            {
                Verdict::NeedsAttention
            } else {
                match (&model, projector_state) {
                    (FileState::Ready(model), FileState::Ready(projector)) => {
                        if model.looks_like_projector() {
                            Verdict::ProjectorInModelSlot
                        } else if !projector.looks_like_projector() {
                            Verdict::NotProjector
                        } else if projector
                            .projector
                            .as_ref()
                            .and_then(|projector| projector.has_vision_encoder)
                            == Some(false)
                        {
                            Verdict::ProjectorWithoutVision
                        } else {
                            match (model.embedding_length, projector.projection_dim()) {
                                (Some(model), Some(projector)) if model == projector => {
                                    Verdict::PairMatch(model)
                                }
                                (Some(model), Some(projector)) => {
                                    Verdict::PairMismatch { model, projector }
                                }
                                _ => Verdict::PairUnconfirmed,
                            }
                        }
                    }
                    _ => Verdict::NeedsAttention,
                }
            }
        }
    };
    SlotReport {
        model,
        projector,
        verdict,
    }
}

impl Metadata {
    fn projection_dim(&self) -> Option<u64> {
        self.projector.as_ref().and_then(|p| p.projection_dim)
    }
}

pub struct Slots {
    pub translation: Option<String>,
    pub general: Option<String>,
    pub ocr_model: Option<String>,
    pub ocr_projector: Option<String>,
    pub vision_model: Option<String>,
    pub vision_projector: Option<String>,
}

impl Default for Slots {
    fn default() -> Self {
        Self {
            translation: None,
            general: None,
            ocr_model: None,
            ocr_projector: None,
            vision_model: None,
            vision_projector: None,
        }
    }
}

pub struct Report {
    pub translation: SlotReport,
    pub general: SlotReport,
    pub ocr: SlotReport,
    pub vision: SlotReport,
}

impl Report {
    /// Reads each explicitly configured path in the calling thread. Callers
    /// must run this off the UI thread.
    pub fn probe(slots: &Slots) -> Self {
        let translation = screen_states(
            Role::Translation,
            probe_optional(slots.translation.as_deref()),
            None,
        );
        let general =
            screen_states(Role::General, probe_optional(slots.general.as_deref()), None);
        let ocr = screen_states(
            Role::Ocr,
            probe_optional(slots.ocr_model.as_deref()),
            Some(probe_optional(slots.ocr_projector.as_deref())),
        );
        let vision = screen_states(
            Role::Vision,
            probe_optional(slots.vision_model.as_deref()),
            Some(probe_optional(slots.vision_projector.as_deref())),
        );
        Self {
            translation,
            general,
            ocr,
            vision,
        }
    }

    pub fn slot(&self, role: Role) -> &SlotReport {
        match role {
            Role::Translation => &self.translation,
            Role::General => &self.general,
            Role::Ocr => &self.ocr,
            Role::Vision => &self.vision,
        }
    }

    pub fn text(&self, role: Role) -> String {
        self.slot(role).text(role)
    }

    pub fn warning_count(&self) -> usize {
        Role::ALL
            .iter()
            .filter(|role| self.slot(**role).needs_attention())
            .count()
    }

    pub fn state(&self) -> String {
        let warnings = self.warning_count();
        if warnings == 0 {
            "检测完成：仅读取 GGUF 元数据，未加载模型，不代表推理通过。".to_owned()
        } else {
            format!(
                "检测完成：{warnings} 项有缺失、错误或不匹配，请查看下方说明。仅元数据初筛，不代表推理通过。"
            )
        }
    }
}

pub fn placeholder(role: Role) -> String {
    let detail = match role {
        Role::Translation => "翻译：尚未检测。",
        Role::General => "通用指令：尚未检测。",
        Role::Ocr => "OCR 识字：尚未检测（模型 + OCR 投影）。",
        Role::Vision => "视觉理解：尚未检测（通用模型 + 视觉投影）。",
    };
    format!("{detail}\n初筛：点击“检测模型元数据”后仅读取元数据，不加载模型。")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Builder {
        bytes: Vec<u8>,
        entries: u64,
    }

    impl Builder {
        fn new(tensor_count: u64, version: u32) -> Self {
            let mut bytes = Vec::new();
            bytes.extend(GGUF_MAGIC.to_le_bytes());
            bytes.extend(version.to_le_bytes());
            bytes.extend(tensor_count.to_le_bytes());
            bytes.extend(0u64.to_le_bytes());
            Self { bytes, entries: 0 }
        }

        fn key(&mut self, key: &str) {
            push_string(&mut self.bytes, key);
            self.entries += 1;
        }

        fn string(mut self, key: &str, value: &str) -> Self {
            self.key(key);
            self.bytes.extend(8u32.to_le_bytes());
            push_string(&mut self.bytes, value);
            self
        }

        fn u32(mut self, key: &str, value: u32) -> Self {
            self.key(key);
            self.bytes.extend(4u32.to_le_bytes());
            self.bytes.extend(value.to_le_bytes());
            self
        }

        fn bool(mut self, key: &str, value: bool) -> Self {
            self.key(key);
            self.bytes.extend(7u32.to_le_bytes());
            self.bytes.push(u8::from(value));
            self
        }

        fn string_array(mut self, key: &str, values: &[&str]) -> Self {
            self.key(key);
            self.bytes.extend(9u32.to_le_bytes());
            self.bytes.extend(8u32.to_le_bytes());
            self.bytes.extend((values.len() as u64).to_le_bytes());
            for value in values {
                push_string(&mut self.bytes, value);
            }
            self
        }

        fn raw_array_header(mut self, key: &str, element: u32, count: u64) -> Self {
            self.key(key);
            self.bytes.extend(9u32.to_le_bytes());
            self.bytes.extend(element.to_le_bytes());
            self.bytes.extend(count.to_le_bytes());
            self
        }

        fn finish(mut self) -> Vec<u8> {
            self.bytes[16..24].copy_from_slice(&self.entries.to_le_bytes());
            self.bytes
        }
    }

    fn push_string(bytes: &mut Vec<u8>, value: &str) {
        bytes.extend((value.len() as u64).to_le_bytes());
        bytes.extend(value.as_bytes());
    }

    fn parse(bytes: &[u8]) -> Result<Metadata, ReadError> {
        probe_reader(Cursor::new(bytes), bytes.len() as u64)
    }

    fn text_model(embedding: Option<u64>) -> Metadata {
        let mut builder = Builder::new(3, 3)
            .string("general.architecture", "qwen3")
            .u32("general.file_type", 15)
            .u32("qwen3.context_length", 32_768);
        if let Some(embedding) = embedding {
            builder = builder.u32("qwen3.embedding_length", embedding as u32);
        }
        parse(&builder.finish()).unwrap()
    }

    fn projector(dimension: Option<u64>) -> Metadata {
        let mut builder = Builder::new(2, 3)
            .string("general.architecture", "clip")
            .string("clip.projector_type", "qwen2vl_merger")
            .u32("clip.vision.embedding_length", 1_024)
            .bool("clip.has_vision_encoder", true);
        if let Some(dimension) = dimension {
            builder = builder.u32("clip.vision.projection_dim", dimension as u32);
        }
        parse(&builder.finish()).unwrap()
    }

    #[test]
    fn reads_architecture_quantization_and_file_facts() {
        let bytes = Builder::new(7, 3)
            .string("general.architecture", "qwen3")
            .string("general.name", "synthetic-demo")
            .u32("general.file_type", 15)
            .u32("general.quantization_version", 2)
            .u32("qwen3.context_length", 32_768)
            .u32("qwen3.embedding_length", 4_096)
            .u32("qwen3.block_count", 36)
            .string_array("tokenizer.ggml.tokens", &["a", "bc", "def"])
            .u32("split.count", 1)
            .finish();
        let metadata = parse(&bytes).unwrap();
        assert_eq!(metadata.version, 3);
        assert_eq!(metadata.tensor_count, 7);
        assert_eq!(metadata.metadata_count, 9);
        assert_eq!(metadata.file_size, bytes.len() as u64);
        assert_eq!(metadata.architecture.as_deref(), Some("qwen3"));
        assert_eq!(metadata.name.as_deref(), Some("synthetic-demo"));
        assert_eq!(metadata.quantization, "Q4_K_M");
        assert_eq!(metadata.context_length, Some(32_768));
        assert_eq!(metadata.embedding_length, Some(4_096));
        assert_eq!(metadata.block_count, Some(36));
        assert_eq!(metadata.split_count, Some(1));
        assert!(!metadata.looks_like_projector());
        let summary = metadata.summary();
        assert!(summary.contains("架构 qwen3"));
        assert!(summary.contains("量化 Q4_K_M"));
        assert!(summary.contains("张量 7"));
        assert!(summary.contains("GGUF v3"));
        assert!(metadata.projector.is_none());
    }

    #[test]
    fn unknown_fields_stay_unknown_instead_of_being_guessed() {
        let metadata = parse(
            &Builder::new(0, 3)
                .u32("general.file_type", 999)
                .finish(),
        )
        .unwrap();
        assert!(metadata.architecture.is_none());
        assert_eq!(metadata.quantization, "未知（file_type=999）");
        assert!(metadata.summary().contains("架构 未知（元数据未提供）"));

        let metadata = parse(&Builder::new(0, 3).finish()).unwrap();
        assert_eq!(metadata.quantization, "未知（元数据未提供）");
        assert!(metadata.summary().contains("量化 未知（元数据未提供）"));
    }

    #[test]
    fn quantization_names_cover_common_values_and_keep_raw_unknowns() {
        assert_eq!(quantization_name(Some(0)), "F32");
        assert_eq!(quantization_name(Some(7)), "Q8_0");
        assert_eq!(quantization_name(Some(18)), "Q6_K");
        assert_eq!(quantization_name(Some(32)), "BF16");
        assert_eq!(quantization_name(Some(12_345)), "未知（file_type=12345）");
        assert_eq!(quantization_name(None), "未知（元数据未提供）");
    }

    #[test]
    fn rejects_bad_headers_and_truncated_metadata() {
        let mut bytes = Builder::new(0, 3).finish();
        bytes[0] = 0;
        assert_eq!(parse(&bytes), Err(ReadError::BadMagic));

        let bytes = Builder::new(0, 1).finish();
        assert_eq!(parse(&bytes), Err(ReadError::UnsupportedVersion(1)));

        let mut bytes = Builder::new(0, 3)
            .string("general.architecture", "qwen3")
            .finish();
        bytes.pop();
        assert_eq!(parse(&bytes), Err(ReadError::Truncated));
    }

    #[test]
    fn oversized_array_is_rejected_before_allocating() {
        let bytes = Builder::new(0, 3)
            .raw_array_header("tokenizer.ggml.tokens", 8, MAX_ARRAY_ELEMENTS + 1)
            .finish();
        assert_eq!(
            parse(&bytes),
            Err(ReadError::TooLarge("数组元素过多"))
        );
    }

    #[test]
    fn reads_projector_metadata_without_using_file_names() {
        let metadata = projector(Some(2_048));
        assert!(metadata.looks_like_projector());
        let info = metadata.projector.as_ref().unwrap();
        assert_eq!(info.projector_type.as_deref(), Some("qwen2vl_merger"));
        assert_eq!(info.projection_dim, Some(2_048));
        assert_eq!(info.vision_embedding_length, Some(1_024));
        assert_eq!(info.has_vision_encoder, Some(true));
        let summary = info.summary(
            metadata.file_size,
            metadata.architecture.as_deref(),
            &metadata.quantization,
        );
        assert!(summary.contains("投影维度 2048"));
        assert!(summary.contains("量化 未知（元数据未提供）"));
        // A projection dimension is also an explicit projector marker, even
        // when the file omits `clip.projector_type`.
        let dimension_only = parse(
            &Builder::new(0, 3)
                .u32("clip.vision.projection_dim", 2_048)
                .finish(),
        )
        .unwrap();
        assert!(dimension_only.looks_like_projector());
    }

    #[test]
    fn matching_projection_dimensions_are_only_a_screening() {
        let report = screen_states(
            Role::Ocr,
            FileState::Ready(text_model(Some(2_048))),
            Some(FileState::Ready(projector(Some(2_048)))),
        );
        assert_eq!(report.verdict, Verdict::PairMatch(2_048));
        let text = report.text(Role::Ocr);
        assert!(text.contains("一致（2048）"));
        assert!(text.contains("仅元数据初筛"));
        assert!(!text.contains("推理通过"));
    }

    #[test]
    fn mismatched_and_unknown_projections_never_claim_a_match() {
        let mismatch = screen_states(
            Role::Vision,
            FileState::Ready(text_model(Some(4_096))),
            Some(FileState::Ready(projector(Some(2_048)))),
        );
        assert_eq!(
            mismatch.verdict,
            Verdict::PairMismatch {
                model: 4_096,
                projector: 2_048
            }
        );
        assert!(mismatch.text(Role::Vision).contains("不一致"));

        let unknown = screen_states(
            Role::Vision,
            FileState::Ready(text_model(None)),
            Some(FileState::Ready(projector(None))),
        );
        assert_eq!(unknown.verdict, Verdict::PairUnconfirmed);
        assert!(unknown.text(Role::Vision).contains("无法确认匹配"));
    }

    #[test]
    fn projector_in_the_model_slot_is_rejected() {
        let report = screen_states(
            Role::Translation,
            FileState::Ready(projector(Some(2_048))),
            None,
        );
        assert_eq!(report.verdict, Verdict::ProjectorInModelSlot);
        assert!(report.text(Role::Translation).contains("投影文件"));

        let pair = screen_states(
            Role::Ocr,
            FileState::Ready(projector(Some(2_048))),
            Some(FileState::Ready(projector(Some(2_048)))),
        );
        assert_eq!(pair.verdict, Verdict::ProjectorInModelSlot);
    }

    #[test]
    fn a_text_file_in_the_projector_slot_is_not_a_projector() {
        let report = screen_states(
            Role::Ocr,
            FileState::Ready(text_model(Some(2_048))),
            Some(FileState::Ready(text_model(Some(2_048)))),
        );
        assert_eq!(report.verdict, Verdict::NotProjector);
        assert!(report.text(Role::Ocr).contains("未发现可识别的视觉投影元数据"));
    }

    #[test]
    fn a_projector_without_a_vision_encoder_is_not_accepted() {
        let no_vision = parse(
            &Builder::new(0, 3)
                .string("general.architecture", "clip")
                .u32("clip.vision.projection_dim", 2_048)
                .bool("clip.has_vision_encoder", false)
                .finish(),
        )
        .unwrap();
        let report = screen_states(
            Role::Vision,
            FileState::Ready(text_model(Some(2_048))),
            Some(FileState::Ready(no_vision)),
        );
        assert_eq!(report.verdict, Verdict::ProjectorWithoutVision);
        assert!(report.text(Role::Vision).contains("没有视觉编码器"));
    }

    #[test]
    fn unconfigured_and_missing_slots_are_reported_as_such() {
        let unconfigured =
            screen_states(Role::General, FileState::NotConfigured, None);
        assert_eq!(unconfigured.verdict, Verdict::Unconfigured);
        assert!(!unconfigured.needs_attention());
        assert!(unconfigured.text(Role::General).contains("未配置"));

        let missing = screen_states(Role::Translation, FileState::Missing, None);
        assert_eq!(missing.verdict, Verdict::NeedsAttention);
        assert!(missing.needs_attention());
        assert!(missing.text(Role::Translation).contains("找不到文件"));

        let pair = screen_states(
            Role::Vision,
            FileState::Ready(text_model(Some(2_048))),
            Some(FileState::NotConfigured),
        );
        assert_eq!(pair.verdict, Verdict::NeedsAttention);
        assert!(pair.text(Role::Vision).contains("视觉投影：未配置"));
    }

    #[test]
    fn missing_architecture_is_unknown_not_a_positive_match() {
        let metadata = parse(&Builder::new(1, 3).finish()).unwrap();
        let report = screen_states(Role::Translation, FileState::Ready(metadata), None);
        assert_eq!(report.verdict, Verdict::UnknownModel);
        assert!(report.text(Role::Translation).contains("未按文件名推断"));
    }

    #[test]
    fn report_state_mentions_only_metadata_and_warnings() {
        let clean = Report {
            translation: screen_states(
                Role::Translation,
                FileState::Ready(text_model(Some(2_048))),
                None,
            ),
            general: screen_states(Role::General, FileState::NotConfigured, None),
            ocr: screen_states(Role::Ocr, FileState::NotConfigured, Some(FileState::NotConfigured)),
            vision: screen_states(
                Role::Vision,
                FileState::Ready(text_model(Some(2_048))),
                Some(FileState::Ready(projector(Some(2_048)))),
            ),
        };
        assert_eq!(clean.warning_count(), 0);
        assert!(clean.state().contains("未加载模型"));
        assert!(clean.state().contains("不代表推理通过"));

        let broken = Report {
            translation: screen_states(Role::Translation, FileState::Missing, None),
            ..clean
        };
        assert_eq!(broken.warning_count(), 1);
        assert!(broken.state().contains("1 项"));
    }

    #[test]
    fn hy_mt_template_is_checked_against_the_embedded_template_and_tokens() {
        let markers = [
            wubi_ai_proto::HY_MT_BOS,
            wubi_ai_proto::HY_MT_USER,
            wubi_ai_proto::HY_MT_ASSISTANT,
        ];
        let template = format!("{{{{ bos_token }}}}{}{}{{{{ eos_token }}}}", markers[1], markers[2]);
        let bytes = Builder::new(2, 3)
            .string("general.architecture", "hy_mt")
            .string("tokenizer.chat_template", &template)
            .string_array("tokenizer.ggml.tokens", &["hello", markers[0], markers[1], markers[2]])
            .finish();
        let metadata = parse(&bytes).unwrap();
        let text = screen_states(Role::Translation, FileState::Ready(metadata), None)
            .text(Role::Translation);
        assert!(text.contains("Hy-MT3 模板："));
        assert!(text.contains("包含内置 Hy-MT3 三个标记"));

        let bytes = Builder::new(2, 3)
            .string("general.architecture", "hy_mt")
            .string("tokenizer.chat_template", &template)
            .finish();
        let metadata = parse(&bytes).unwrap();
        let diagnosis = metadata.hy_mt_template_diagnosis();
        assert!(diagnosis.contains("缺少内置标记（BOS）"));
        assert!(diagnosis.contains("不猜测定制"));

        let metadata = parse(&Builder::new(1, 3).finish()).unwrap();
        assert!(metadata
            .hy_mt_template_diagnosis()
            .contains("无法确认 Hy-MT3 模板兼容性"));
    }

    #[test]
    fn human_sizes_are_explicit() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1_536), "1.5 KiB");
        assert_eq!(human_size(2 * 1024 * 1024), "2.0 MiB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }
}
