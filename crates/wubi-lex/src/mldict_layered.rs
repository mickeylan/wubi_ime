//! Read-only memory mapping for `.mldict` v1 and layered exact lookup.
//!
//! On Windows the file is opened with `FILE_SHARE_READ | FILE_SHARE_DELETE`
//! and no `FILE_SHARE_WRITE`, then mapped `PAGE_READONLY`. Other processes
//! therefore cannot open the file for writing while the snapshot is live, but
//! they may still rename/replace it atomically; the mapping keeps pointing at
//! the old bytes until [`LayeredDictionary::reload`] succeeds.
//!
//! The mapping is never copied into a second dictionary. Validation reuses the
//! v1 header parser plus the metadata/body hashes and a zero-allocation body
//! scan; the resulting index stores only entry byte offsets. An entry is
//! decoded from the mapping when a query asks for it.
//!
//! Layers default to personal > industry > base and may be reordered or
//! disabled. A broken layer is quarantined with a diagnosable status and the
//! query falls through to the next layer. Reload is all-or-nothing: any load
//! failure keeps the old snapshot (including its mappings). Unloading a layer
//! drops its mapping and falls back immediately; the configured path stays
//! available for reload. Disabling a layer also retains its path, so enabling
//! it again restores the mapping without restarting the host.
//!
//! On macOS/Unix hosts the same API uses `mmap(PROT_READ, MAP_PRIVATE)`.
//! On other hosts it falls back to a bounded in-memory read and
//! `is_memory_mapped` reports false.

use std::path::{Path, PathBuf};

use crate::mldict::{
    body_headword, decode_entry_at, fnv1a64, parse_header, parse_metadata, scan_body, Coverage,
    Entry, HeaderInfo, Metadata, MldictError, HEADER_SIZE,
};

/// A fixed lookup layer. Earlier variants have higher priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LayerKind {
    Personal,
    Industry,
    Base,
}

impl LayerKind {
    /// Priority order, highest first.
    pub const ALL: [LayerKind; 3] = [LayerKind::Personal, LayerKind::Industry, LayerKind::Base];

    /// Stable CLI/log name.
    pub fn name(self) -> &'static str {
        match self {
            LayerKind::Personal => "personal",
            LayerKind::Industry => "industry",
            LayerKind::Base => "base",
        }
    }

    fn index(self) -> usize {
        match self {
            LayerKind::Personal => 0,
            LayerKind::Industry => 1,
            LayerKind::Base => 2,
        }
    }
}

/// The six possible lookup priorities. The first entry is tried first.
/// Unknown persisted codes fall back to the default order by the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LayerOrder {
    #[default]
    PersonalIndustryBase,
    PersonalBaseIndustry,
    IndustryPersonalBase,
    IndustryBasePersonal,
    BasePersonalIndustry,
    BaseIndustryPersonal,
}

impl LayerOrder {
    /// Stored codes, in the order shown by the settings app.
    pub const ALL: [LayerOrder; 6] = [
        LayerOrder::PersonalIndustryBase,
        LayerOrder::PersonalBaseIndustry,
        LayerOrder::IndustryPersonalBase,
        LayerOrder::IndustryBasePersonal,
        LayerOrder::BasePersonalIndustry,
        LayerOrder::BaseIndustryPersonal,
    ];

    pub fn code(self) -> u32 {
        self as u32
    }

    pub fn from_code(code: u32) -> Option<Self> {
        Self::ALL.get(code as usize).copied()
    }

    /// Layers in lookup priority, highest first.
    pub fn kinds(self) -> [LayerKind; 3] {
        match self {
            LayerOrder::PersonalIndustryBase => {
                [LayerKind::Personal, LayerKind::Industry, LayerKind::Base]
            }
            LayerOrder::PersonalBaseIndustry => {
                [LayerKind::Personal, LayerKind::Base, LayerKind::Industry]
            }
            LayerOrder::IndustryPersonalBase => {
                [LayerKind::Industry, LayerKind::Personal, LayerKind::Base]
            }
            LayerOrder::IndustryBasePersonal => {
                [LayerKind::Industry, LayerKind::Base, LayerKind::Personal]
            }
            LayerOrder::BasePersonalIndustry => {
                [LayerKind::Base, LayerKind::Personal, LayerKind::Industry]
            }
            LayerOrder::BaseIndustryPersonal => {
                [LayerKind::Base, LayerKind::Industry, LayerKind::Personal]
            }
        }
    }
}

/// Current state of one layer in a snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayerState {
    /// No path was configured for this layer.
    Unconfigured,
    /// A validated mapping is active.
    Active {
        entries: usize,
        senses: usize,
        memory_mapped: bool,
    },
    /// Loading failed; the layer is quarantined and queries fall through.
    Failed { reason: String },
    /// The layer was explicitly unloaded or disabled; queries fall through.
    Unloaded,
}

/// Path and state of one layer, kept for diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerStatus {
    pub layer: LayerKind,
    pub path: Option<PathBuf>,
    pub state: LayerState,
}

/// One successful exact match and the layer that supplied it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerMatch {
    pub layer: LayerKind,
    pub entry: Entry,
}

/// Why a reload was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerReloadError {
    pub layer: LayerKind,
    pub path: PathBuf,
    pub reason: String,
}

/// Result of [`LayeredDictionary::reload`]. `applied == false` means the old
/// snapshot is still active and `errors` explains each rejected layer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReloadReport {
    pub applied: bool,
    pub errors: Vec<LayerReloadError>,
}

/// Read-only mapped `.mldict` view backed by a validated offset index.
pub struct MappedDictionary {
    file: mapped_file::MappedFile,
    metadata: Metadata,
    header: HeaderInfo,
    index: Vec<u32>,
    path: PathBuf,
    body_start: usize,
    body_end: usize,
}

impl std::fmt::Debug for MappedDictionary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MappedDictionary")
            .field("path", &self.path)
            .field("entries", &self.entry_count())
            .field("senses", &self.sense_count())
            .field("memory_mapped", &self.is_memory_mapped())
            .finish()
    }
}

impl MappedDictionary {
    /// Open and fully validate one `.mldict` v1 file without copying its body.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, MldictError> {
        let path = path.as_ref();
        let file = mapped_file::MappedFile::open(path)?;
        let bytes = file.bytes();
        let header = parse_header(bytes, bytes.len() as u64)?;

        let meta_start = HEADER_SIZE;
        let meta_end = meta_start
            .checked_add(header.metadata_len as usize)
            .ok_or(MldictError::Truncated { what: "metadata" })?;
        let body_start = header.body_offset as usize;
        let body_end = body_start
            .checked_add(header.body_len as usize)
            .ok_or(MldictError::Truncated { what: "body" })?;
        let metadata_bytes = bytes
            .get(meta_start..meta_end)
            .ok_or(MldictError::Truncated { what: "metadata" })?;
        let body = bytes
            .get(body_start..body_end)
            .ok_or(MldictError::Truncated { what: "body" })?;

        if fnv1a64(metadata_bytes) != header.metadata_hash {
            return Err(MldictError::HashMismatch { what: "metadata" });
        }
        if fnv1a64(body) != header.body_hash {
            return Err(MldictError::HashMismatch { what: "body" });
        }
        let metadata_text =
            std::str::from_utf8(metadata_bytes).map_err(|_| MldictError::InvalidText {
                field: "metadata (not UTF-8)",
            })?;
        let metadata = parse_metadata(metadata_text)?;

        let mut index = scan_body(body, &header)?;
        index.sort_unstable_by(|&left, &right| {
            match (
                body_headword(body, left as usize),
                body_headword(body, right as usize),
            ) {
                (Ok(left), Ok(right)) => left.as_bytes().cmp(right.as_bytes()),
                // scan_body validated every offset, so this is unreachable.
                _ => left.cmp(&right),
            }
        });

        Ok(Self {
            file,
            metadata,
            header,
            index,
            path: path.to_path_buf(),
            body_start,
            body_end,
        })
    }

    /// Path this snapshot was opened from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True when the data is served from a real read-only memory mapping.
    pub fn is_memory_mapped(&self) -> bool {
        self.file.is_memory_mapped()
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn coverage(&self) -> Coverage {
        self.header.coverage
    }

    pub fn entry_count(&self) -> usize {
        self.index.len()
    }

    pub fn sense_count(&self) -> usize {
        self.header.sense_count as usize
    }

    pub fn body_hash(&self) -> u64 {
        self.header.body_hash
    }

    pub fn metadata_hash(&self) -> u64 {
        self.header.metadata_hash
    }

    fn body(&self) -> &[u8] {
        &self.file.bytes()[self.body_start..self.body_end]
    }

    /// Exact match on the Chinese headword. The entry is decoded from the
    /// mapping on demand; other entries are not materialized.
    pub fn query_exact(&self, zh: &str) -> Result<Option<Entry>, MldictError> {
        let body = self.body();
        let mut low = 0usize;
        let mut high = self.index.len();
        while low < high {
            let middle = low + (high - low) / 2;
            let candidate = body_headword(body, self.index[middle] as usize)?;
            match candidate.as_bytes().cmp(zh.as_bytes()) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => {
                    let mut position = self.index[middle] as usize;
                    return Ok(Some(decode_entry_at(body, &mut position)?));
                }
            }
        }
        Ok(None)
    }
}

/// Three layers with a replaceable snapshot.
pub struct LayeredDictionary {
    paths: [Option<PathBuf>; 3],
    layers: [Option<MappedDictionary>; 3],
    status: [LayerStatus; 3],
    order: LayerOrder,
    enabled: [bool; 3],
}

impl LayeredDictionary {
    /// Open the configured layers with the default priority and all enabled.
    /// Each layer is validated independently: a broken file is quarantined and
    /// never blocks the other layers.
    pub fn open(personal: Option<&Path>, industry: Option<&Path>, base: Option<&Path>) -> Self {
        Self::open_configured(
            personal,
            industry,
            base,
            LayerOrder::default(),
            [true; 3],
        )
    }

    /// Open with an explicit priority and per-layer enabled flags. Disabled
    /// layers keep their paths but are not opened and cannot match.
    pub fn open_configured(
        personal: Option<&Path>,
        industry: Option<&Path>,
        base: Option<&Path>,
        order: LayerOrder,
        enabled: [bool; 3],
    ) -> Self {
        let paths = [
            personal.map(Path::to_path_buf),
            industry.map(Path::to_path_buf),
            base.map(Path::to_path_buf),
        ];
        let mut snapshot = Self {
            status: std::array::from_fn(|index| LayerStatus {
                layer: LayerKind::ALL[index],
                path: paths[index].clone(),
                state: LayerState::Unconfigured,
            }),
            paths,
            layers: [None, None, None],
            order,
            enabled,
        };
        for layer in LayerKind::ALL {
            snapshot.load_layer(layer);
        }
        snapshot
    }

    fn load_layer(&mut self, layer: LayerKind) {
        let index = layer.index();
        let Some(path) = self.paths[index].clone() else {
            self.layers[index] = None;
            self.status[index].state = LayerState::Unconfigured;
            return;
        };
        if !self.enabled[index] {
            self.layers[index] = None;
            self.status[index].state = LayerState::Unloaded;
            return;
        }
        match MappedDictionary::open(&path) {
            Ok(dictionary) => {
                self.status[index].state = active_state(&dictionary);
                self.layers[index] = Some(dictionary);
            }
            Err(error) => {
                self.layers[index] = None;
                self.status[index].state = LayerState::Failed {
                    reason: error.to_string(),
                };
            }
        }
    }

    /// Status of all three layers, in stable `personal, industry, base`
    /// order. Use [`Self::order`] for the current query priority.
    pub fn statuses(&self) -> &[LayerStatus; 3] {
        &self.status
    }

    /// Current lookup priority.
    pub fn order(&self) -> LayerOrder {
        self.order
    }

    /// Change lookup priority immediately without reopening any mapping.
    /// Returns whether the order changed.
    pub fn set_order(&mut self, order: LayerOrder) -> bool {
        let changed = self.order != order;
        self.order = order;
        changed
    }

    /// Enable or disable one layer. Disabling drops its mapping immediately;
    /// enabling validates and maps the retained path again. A failed enable is
    /// quarantined and leaves queries falling through to other layers.
    pub fn set_enabled(&mut self, layer: LayerKind, enabled: bool) -> bool {
        let index = layer.index();
        if self.enabled[index] == enabled {
            return false;
        }
        self.enabled[index] = enabled;
        if enabled {
            self.load_layer(layer);
        } else {
            self.layers[index] = None;
            self.status[index].state = if self.paths[index].is_some() {
                LayerState::Unloaded
            } else {
                LayerState::Unconfigured
            };
        }
        true
    }

    pub fn status(&self, layer: LayerKind) -> &LayerStatus {
        &self.status[layer.index()]
    }

    /// Active mapping for a layer, if any.
    pub fn layer(&self, layer: LayerKind) -> Option<&MappedDictionary> {
        self.layers[layer.index()].as_ref()
    }

    /// Every active layer containing `zh`, in current priority order. The
    /// first entry is what [`Self::query_exact`] returns; later entries are the
    /// definitions it overrides. Active layers that lack the headword are not
    /// included. Errors from a damaged mapping are reported rather than hidden.
    pub fn matches(&self, zh: &str) -> Result<Vec<LayerMatch>, MldictError> {
        let mut matches = Vec::new();
        for layer in self.order.kinds() {
            if let Some(dictionary) = &self.layers[layer.index()] {
                if let Some(entry) = dictionary.query_exact(zh)? {
                    matches.push(LayerMatch { layer, entry });
                }
            }
        }
        Ok(matches)
    }

    /// Exact match in priority order; falls through failed/unloaded/disabled
    /// layers. A successful lower-priority hit is never hidden by a higher
    /// layer that simply lacks the headword.
    pub fn query_exact(&self, zh: &str) -> Result<Option<LayerMatch>, MldictError> {
        Ok(self.matches(zh)?.into_iter().next())
    }

    /// Drop one layer's mapping immediately; queries fall back to the next
    /// layer. The configured path is retained, so `reload` can restore it.
    pub fn unload(&mut self, layer: LayerKind) -> bool {
        let index = layer.index();
        if self.paths[index].is_none() {
            return false;
        }
        let had_mapping = self.layers[index].take().is_some();
        let was_failed = matches!(self.status[index].state, LayerState::Failed { .. });
        if !had_mapping && !was_failed {
            return false;
        }
        self.status[index].state = LayerState::Unloaded;
        true
    }

    /// Re-open every configured path. All-or-nothing: if any layer fails, the
    /// previous snapshot (mappings, statuses) is left untouched and the report
    /// lists every failure.
    pub fn reload(&mut self) -> ReloadReport {
        let mut new_layers: [Option<MappedDictionary>; 3] = [None, None, None];
        let mut new_states: [LayerState; 3] = std::array::from_fn(|_| LayerState::Unconfigured);
        let mut errors = Vec::new();

        for layer in LayerKind::ALL {
            let index = layer.index();
            if !self.enabled[index] {
                new_states[index] = if self.paths[index].is_some() {
                    LayerState::Unloaded
                } else {
                    LayerState::Unconfigured
                };
                continue;
            }
            let Some(path) = self.paths[index].clone() else {
                continue;
            };
            match MappedDictionary::open(&path) {
                Ok(dictionary) => {
                    new_states[index] = active_state(&dictionary);
                    new_layers[index] = Some(dictionary);
                }
                Err(error) => errors.push(LayerReloadError {
                    layer,
                    path,
                    reason: error.to_string(),
                }),
            }
        }

        if !errors.is_empty() {
            return ReloadReport {
                applied: false,
                errors,
            };
        }

        self.layers = new_layers;
        for index in 0..3 {
            self.status[index].state = new_states[index].clone();
        }
        ReloadReport {
            applied: true,
            errors,
        }
    }
}

fn active_state(dictionary: &MappedDictionary) -> LayerState {
    LayerState::Active {
        entries: dictionary.entry_count(),
        senses: dictionary.sense_count(),
        memory_mapped: dictionary.is_memory_mapped(),
    }
}

#[cfg(windows)]
mod mapped_file {
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use crate::mldict::{MldictError, HEADER_SIZE, MAX_FILE_BYTES};

    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const PAGE_READONLY: u32 = 0x0000_0002;
    const FILE_MAP_READ: u32 = 0x0000_0004;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileMappingW(
            file: *mut c_void,
            attributes: *mut c_void,
            protect: u32,
            maximum_size_high: u32,
            maximum_size_low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            mapping: *mut c_void,
            desired_access: u32,
            offset_high: u32,
            offset_low: u32,
            bytes_to_map: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(base: *const c_void) -> i32;
        fn CloseHandle(object: *mut c_void) -> i32;
    }

    pub(crate) struct MappedFile {
        // Kept open for the lifetime of the view: the share mode is what stops
        // other processes from opening this file for writing.
        _file: File,
        mapping: *mut c_void,
        view: *mut c_void,
        len: usize,
    }

    impl MappedFile {
        pub(crate) fn open(path: &Path) -> Result<Self, MldictError> {
            let file = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .open(path)?;
            let size = file.metadata()?.len();
            if size < HEADER_SIZE as u64 {
                return Err(MldictError::Truncated { what: "header" });
            }
            if size > MAX_FILE_BYTES {
                return Err(MldictError::TooLarge {
                    what: "file",
                    size,
                    limit: MAX_FILE_BYTES,
                });
            }
            let len = usize::try_from(size).map_err(|_| MldictError::TooLarge {
                what: "file",
                size,
                limit: MAX_FILE_BYTES,
            })?;

            let mapping = unsafe {
                CreateFileMappingW(
                    file.as_raw_handle() as *mut c_void,
                    std::ptr::null_mut(),
                    PAGE_READONLY,
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            if mapping.is_null() {
                return Err(MldictError::Io(io::Error::last_os_error()));
            }
            let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len) };
            if view.is_null() {
                let error = io::Error::last_os_error();
                unsafe {
                    CloseHandle(mapping);
                }
                return Err(MldictError::Io(error));
            }
            Ok(Self {
                _file: file,
                mapping,
                view,
                len,
            })
        }

        pub(crate) fn bytes(&self) -> &[u8] {
            // The view is valid for `len` bytes until Drop unmaps it.
            unsafe { std::slice::from_raw_parts(self.view as *const u8, self.len) }
        }

        pub(crate) fn is_memory_mapped(&self) -> bool {
            true
        }
    }

    impl Drop for MappedFile {
        fn drop(&mut self) {
            unsafe {
                if !self.view.is_null() {
                    UnmapViewOfFile(self.view);
                    self.view = std::ptr::null_mut();
                }
                if !self.mapping.is_null() {
                    CloseHandle(self.mapping);
                    self.mapping = std::ptr::null_mut();
                }
            }
        }
    }

    // The view is immutable and the owner keeps it alive while shared.
    unsafe impl Send for MappedFile {}
    unsafe impl Sync for MappedFile {}
}

#[cfg(unix)]
mod mapped_file {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;
    use std::path::Path;

    use crate::mldict::{MldictError, HEADER_SIZE, MAX_FILE_BYTES};

    const PROT_READ: i32 = 0x1;
    const MAP_PRIVATE: i32 = 0x2;

    extern "C" {
        fn mmap(
            address: *mut c_void,
            length: usize,
            protection: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        fn munmap(address: *mut c_void, length: usize) -> i32;
    }

    pub(crate) struct MappedFile {
        _file: File,
        view: *mut c_void,
        len: usize,
    }

    impl MappedFile {
        pub(crate) fn open(path: &Path) -> Result<Self, MldictError> {
            let file = File::open(path)?;
            let size = file.metadata()?.len();
            if size < HEADER_SIZE as u64 {
                return Err(MldictError::Truncated { what: "header" });
            }
            if size > MAX_FILE_BYTES {
                return Err(MldictError::TooLarge {
                    what: "file",
                    size,
                    limit: MAX_FILE_BYTES,
                });
            }
            let len = usize::try_from(size).map_err(|_| MldictError::TooLarge {
                what: "file",
                size,
                limit: MAX_FILE_BYTES,
            })?;
            // SAFETY: a read-only private mapping of an open regular file; the
            // length is validated above and the fd stays open in `Self`.
            let view = unsafe {
                mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, file.as_raw_fd(), 0)
            };
            if view == usize::MAX as *mut c_void || view.is_null() {
                return Err(MldictError::Io(io::Error::last_os_error()));
            }
            Ok(Self {
                _file: file,
                view,
                len,
            })
        }

        pub(crate) fn bytes(&self) -> &[u8] {
            // SAFETY: the view is valid for `len` bytes until Drop unmaps it.
            unsafe { std::slice::from_raw_parts(self.view as *const u8, self.len) }
        }

        pub(crate) fn is_memory_mapped(&self) -> bool {
            true
        }
    }

    impl Drop for MappedFile {
        fn drop(&mut self) {
            // SAFETY: `view` came from `mmap` with `self.len` and is unmapped once.
            unsafe {
                munmap(self.view, self.len);
            }
            self.view = std::ptr::null_mut();
        }
    }

    // The view is immutable and the owner keeps it alive while shared.
    unsafe impl Send for MappedFile {}
    unsafe impl Sync for MappedFile {}
}

#[cfg(not(any(windows, unix)))]
mod mapped_file {
    use std::path::Path;

    use crate::mldict::{
        read_file_limited, MldictError, HEADER_SIZE, MAX_FILE_BYTES,
    };

    pub(crate) struct MappedFile {
        bytes: Vec<u8>,
    }

    impl MappedFile {
        pub(crate) fn open(path: &Path) -> Result<Self, MldictError> {
            let bytes = read_file_limited(path, MAX_FILE_BYTES, ".mldict file")?;
            if bytes.len() < HEADER_SIZE {
                return Err(MldictError::Truncated { what: "header" });
            }
            Ok(Self { bytes })
        }

        pub(crate) fn bytes(&self) -> &[u8] {
            &self.bytes
        }

        pub(crate) fn is_memory_mapped(&self) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mldict::{Dictionary, Metadata};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    const HEADER: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n";

    fn test_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") {
            PathBuf::from(dir).join("../../target/mldict-layered-tests")
        } else {
            PathBuf::from("target/mldict-layered-tests")
        }
    }

    fn unique(name: &str) -> PathBuf {
        let dir = test_dir();
        fs::create_dir_all(&dir).expect("create test dir");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        dir.join(format!("{name}-{}-{stamp}.mldict", std::process::id()))
    }

    fn write_dictionary(path: &Path, rows: &[(&str, &str)]) {
        let mut tsv = String::from(HEADER);
        for (zh, en) in rows {
            tsv.push_str(zh);
            tsv.push('\t');
            tsv.push_str(en);
            // pos, pinyin, wubi, frequency, ipa, example
            tsv.push_str("\t\t\t\t\t\t\n");
        }
        let dictionary =
            Dictionary::from_tsv_bytes(tsv.as_bytes(), Metadata::new("synthetic", "CC0-1.0", "1.0"))
                .expect("synthetic dictionary");
        fs::write(path, dictionary.to_bytes().expect("serialize")).expect("write dictionary");
    }

    fn replace(path: &Path, bytes: &[u8]) {
        let temporary = path.with_extension("replacement");
        fs::write(&temporary, bytes).expect("write replacement");
        fs::rename(&temporary, path).expect("atomic replace");
    }

    #[test]
    fn mapped_dictionary_serves_queries_from_the_mapping() {
        let path = unique("mapped");
        write_dictionary(&path, &[("词典", "dictionary"), ("学习", "study")]);

        let dictionary = MappedDictionary::open(&path).expect("open mapping");
        assert_eq!(dictionary.entry_count(), 2);
        assert_eq!(dictionary.sense_count(), 2);
        assert_eq!(
            dictionary.is_memory_mapped(),
            cfg!(any(windows, unix)),
            "Windows and Unix must use a real mapping"
        );
        assert_ne!(dictionary.body_hash(), 0);
        assert_eq!(dictionary.query_exact("词典").unwrap().unwrap().senses[0].en, "dictionary");
        assert_eq!(dictionary.query_exact("学习").unwrap().unwrap().senses[0].en, "study");
        assert!(dictionary.query_exact("词").unwrap().is_none());
        assert!(dictionary.query_exact("不存在").unwrap().is_none());

        let bad = unique("bad-magic");
        fs::write(&bad, vec![0u8; HEADER_SIZE + 8]).expect("write bad file");
        let error = MappedDictionary::open(&bad).unwrap_err();
        assert!(error.to_string().contains("bad magic"), "{error}");

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&bad);
    }

    #[test]
    fn layers_use_priority_unload_fallback_and_reload() {
        let personal = unique("personal");
        let industry = unique("industry");
        let base = unique("base");
        write_dictionary(&personal, &[("词典", "personal meaning")]);
        write_dictionary(
            &industry,
            &[("词典", "industry meaning"), ("学习", "industry study")],
        );
        write_dictionary(
            &base,
            &[("词典", "base meaning"), ("学习", "base study"), ("专业", "major")],
        );

        let mut layers =
            LayeredDictionary::open(Some(&personal), Some(&industry), Some(&base));
        assert_eq!(layers.query_exact("词典").unwrap().unwrap().layer, LayerKind::Personal);
        assert_eq!(layers.query_exact("学习").unwrap().unwrap().layer, LayerKind::Industry);
        assert_eq!(layers.query_exact("专业").unwrap().unwrap().layer, LayerKind::Base);
        assert!(layers.query_exact("缺失").unwrap().is_none());
        assert!(matches!(
            layers.status(LayerKind::Personal).state,
            LayerState::Active {
                memory_mapped: true,
                ..
            }
        ));

        assert!(layers.unload(LayerKind::Personal));
        assert_eq!(layers.query_exact("词典").unwrap().unwrap().layer, LayerKind::Industry);
        assert!(matches!(
            layers.status(LayerKind::Personal).state,
            LayerState::Unloaded
        ));

        assert!(layers.unload(LayerKind::Industry));
        assert_eq!(layers.query_exact("词典").unwrap().unwrap().layer, LayerKind::Base);
        assert!(layers.unload(LayerKind::Base));
        assert!(layers.query_exact("词典").unwrap().is_none());
        assert!(!layers.unload(LayerKind::Base), "second unload is a no-op");

        let report = layers.reload();
        assert!(report.applied, "{report:?}");
        assert!(report.errors.is_empty());
        assert_eq!(layers.query_exact("词典").unwrap().unwrap().layer, LayerKind::Personal);

        let _ = fs::remove_file(&personal);
        let _ = fs::remove_file(&industry);
        let _ = fs::remove_file(&base);
    }

    #[test]
    fn corrupt_layer_is_diagnosed_and_queries_fall_through() {
        let personal = unique("corrupt-personal");
        let base = unique("corrupt-base");
        fs::write(&personal, vec![0u8; HEADER_SIZE + 8]).expect("write corrupt layer");
        write_dictionary(&base, &[("词典", "base meaning")]);

        let layers = LayeredDictionary::open(Some(&personal), None, Some(&base));
        match &layers.status(LayerKind::Personal).state {
            LayerState::Failed { reason } => assert!(reason.contains("bad magic"), "{reason}"),
            other => panic!("corrupt layer must be quarantined, got {other:?}"),
        }
        let hit = layers.query_exact("词典").unwrap().expect("base hit");
        assert_eq!(hit.layer, LayerKind::Base);
        assert_eq!(hit.entry.senses[0].en, "base meaning");

        let _ = fs::remove_file(&personal);
        let _ = fs::remove_file(&base);
    }

    #[test]
    fn failed_reload_keeps_old_snapshot_and_read_only_handle_blocks_writes() {
        let base = unique("reload");
        write_dictionary(&base, &[("词典", "old meaning")]);
        let mut layers = LayeredDictionary::open(None, None, Some(&base));
        assert_eq!(
            layers.query_exact("词典").unwrap().unwrap().entry.senses[0].en,
            "old meaning"
        );

        #[cfg(windows)]
        assert!(
            fs::write(&base, b"x").is_err(),
            "the live read-only handle must deny another process's write"
        );

        // Atomic replacement is still allowed by FILE_SHARE_DELETE.
        let corrupt = vec![0u8; HEADER_SIZE + 8];
        replace(&base, &corrupt);
        let report = layers.reload();
        assert!(!report.applied, "corrupt reload must be rejected");
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].layer, LayerKind::Base);
        assert_eq!(
            layers.query_exact("词典").unwrap().unwrap().entry.senses[0].en,
            "old meaning",
            "old mapping must survive a failed reload"
        );

        let replacement = base.with_extension("new");
        write_dictionary(&replacement, &[("词典", "new meaning")]);
        let bytes = fs::read(&replacement).expect("read replacement");
        replace(&base, &bytes);
        let report = layers.reload();
        assert!(report.applied, "{report:?}");
        assert_eq!(
            layers.query_exact("词典").unwrap().unwrap().entry.senses[0].en,
            "new meaning"
        );

        let _ = fs::remove_file(&base);
        let _ = fs::remove_file(&replacement);
    }

    #[test]
    fn mapped_open_rejects_size_and_count_forgeries_before_querying() {
        let path = unique("forged");
        write_dictionary(&path, &[("词典", "dictionary")]);
        let mut bytes = fs::read(&path).expect("read image");

        let mut oversized = bytes.clone();
        oversized[24..32].copy_from_slice(&u64::MAX.to_le_bytes());
        let bad = path.with_extension("oversized");
        fs::write(&bad, &oversized).expect("write oversized header");
        let error = MappedDictionary::open(&bad).unwrap_err();
        assert!(error.to_string().contains("truncated"), "{error}");

        bytes[32..40].copy_from_slice(&(1_000_001u64).to_le_bytes());
        let bad_count = path.with_extension("count");
        fs::write(&bad_count, &bytes).expect("write bad count");
        let error = MappedDictionary::open(&bad_count).unwrap_err();
        assert!(error.to_string().contains("entry count too large"), "{error}");

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&bad);
        let _ = fs::remove_file(&bad_count);
    }

    #[test]
    fn configured_order_disable_restore_and_conflict_matches_are_explicit() {
        let personal = unique("ordered-personal");
        let industry = unique("ordered-industry");
        let base = unique("ordered-base");
        write_dictionary(&personal, &[("词典", "personal meaning"), ("个人", "personal only")]);
        write_dictionary(
            &industry,
            &[("词典", "industry meaning"), ("学习", "industry study")],
        );
        write_dictionary(
            &base,
            &[("词典", "base meaning"), ("学习", "base study")],
        );

        let mut layers = LayeredDictionary::open_configured(
            Some(&personal),
            Some(&industry),
            Some(&base),
            LayerOrder::BaseIndustryPersonal,
            [true, true, true],
        );
        assert_eq!(
            layers.query_exact("词典").unwrap().unwrap().layer,
            LayerKind::Base
        );
        let overridden = layers.matches("词典").unwrap();
        assert_eq!(
            overridden.iter().map(|hit| hit.layer).collect::<Vec<_>>(),
            vec![LayerKind::Base, LayerKind::Industry, LayerKind::Personal]
        );
        assert_eq!(overridden[0].entry.senses[0].en, "base meaning");
        assert_eq!(overridden[2].entry.senses[0].en, "personal meaning");
        let only_lower = layers.matches("个人").unwrap();
        assert_eq!(only_lower.len(), 1);
        assert_eq!(only_lower[0].layer, LayerKind::Personal);
        assert!(layers.matches("缺失").unwrap().is_empty());

        assert!(layers.set_enabled(LayerKind::Base, false));
        assert!(!layers.set_enabled(LayerKind::Base, false));
        assert!(matches!(
            layers.status(LayerKind::Base).state,
            LayerState::Unloaded
        ));
        assert_eq!(
            layers.query_exact("词典").unwrap().unwrap().layer,
            LayerKind::Industry
        );
        assert_eq!(layers.matches("学习").unwrap()[0].layer, LayerKind::Industry);
        assert_eq!(layers.matches("学习").unwrap().len(), 1);

        assert!(layers.set_order(LayerOrder::IndustryBasePersonal));
        assert!(layers.set_order(LayerOrder::PersonalBaseIndustry));
        assert_eq!(
            layers.query_exact("词典").unwrap().unwrap().layer,
            LayerKind::Personal
        );
        assert_eq!(
            layers.query_exact("学习").unwrap().unwrap().layer,
            LayerKind::Industry
        );

        let report = layers.reload();
        assert!(report.applied, "{report:?}");
        assert_eq!(
            layers.query_exact("学习").unwrap().unwrap().layer,
            LayerKind::Industry,
            "reload must keep a disabled layer disabled"
        );
        assert!(matches!(
            layers.status(LayerKind::Base).state,
            LayerState::Unloaded
        ));

        assert!(layers.set_enabled(LayerKind::Base, true));
        assert!(matches!(
            layers.status(LayerKind::Base).state,
            LayerState::Active { .. }
        ));
        assert_eq!(
            layers.query_exact("学习").unwrap().unwrap().layer,
            LayerKind::Base,
            "re-enabling base at higher priority makes it win conflicts again"
        );

        assert_eq!(LayerOrder::from_code(0), Some(LayerOrder::default()));
        assert_eq!(LayerOrder::from_code(5), Some(LayerOrder::BaseIndustryPersonal));
        assert_eq!(LayerOrder::from_code(6), None);
        assert_eq!(LayerOrder::from_code(u32::MAX), None);

        let _ = fs::remove_file(&personal);
        let _ = fs::remove_file(&industry);
        let _ = fs::remove_file(&base);
    }

    #[test]
    fn disabled_layer_path_is_retained_and_never_opened() {
        let base = unique("disabled-base");
        write_dictionary(&base, &[("词典", "base meaning")]);
        let layers = LayeredDictionary::open_configured(
            None,
            None,
            Some(&base),
            LayerOrder::default(),
            [true, false, false],
        );
        assert!(matches!(
            layers.status(LayerKind::Base).state,
            LayerState::Unloaded
        ));
        assert_eq!(layers.status(LayerKind::Base).path.as_deref(), Some(base.as_path()));
        assert!(layers.query_exact("词典").unwrap().is_none());
        let _ = fs::remove_file(&base);
    }
}
