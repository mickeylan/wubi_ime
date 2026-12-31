//! Per-user named-pipe lexicon server.
//!
//! One process serves only the current user's pipe. The embedded English
//! vocabulary is loaded on the first batch query, never by hello/ping. Each
//! connection answers one bounded request and closes; malformed requests get a
//! protocol error and never terminate the server.

use std::collections::HashMap;
use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::HSTRING;
use windows::Win32::Foundation::{LocalFree, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use wubi_ime_core::{config::Config, Learning, Mix, QueryCandidate as CoreQueryCandidate, Session, Settings};
use wubi_lex::english::EnglishLexicon;
use wubi_lex::user_table_store::{UserTableCache, UserTableStore};
use wubi_lex::{AssociationIndex, Lexicon, PinyinLexicon, ReverseIndex};

use crate::protocol::{
    read_request, write_response, BatchResult, EnglishInfo, ErrorCode, ProtoError, QueryCandidate,
    QueryEnglish, QueryPage, QueryProbeResult, QuerySettings, Request, Response, ReverseHit,
    CAPABILITIES, MAX_ASSOCIATION_LIMIT, MAX_QUERY_WINDOW, MAX_REVERSE_LIMIT, VERSION,
};
use crate::win::CurrentUser;

const MAX_INSTANCES: u32 = 8;
const BUFFER: u32 = 64 * 1024;
const USER_TABLE_POLL: Duration = Duration::from_secs(1);
const QUERY_IDLE: Duration = Duration::from_secs(600);
const MAX_QUERY_SESSIONS: usize = 64;
const PINYIN_FILE: &str = r"InputMethod\CHS\ChsPinyin.lex";

fn pipe_sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})(A;;GA;;;SY)")
}

/// Paths used by a query-capable service instance. Tests inject temporary
/// paths; the installed service discovers the installed code table and the
/// current user's files lazily.
#[derive(Clone, Debug)]
pub struct ServicePaths {
    pub base_yaml: PathBuf,
    pub user_table: PathBuf,
    pub pinyin: PathBuf,
}

impl ServicePaths {
    fn discover() -> Result<Self, String> {
        let mut base = None;
        for var in ["WUBI_YAML", "WUBI_TABLE"] {
            if let Some(value) = std::env::var_os(var) {
                if !value.is_empty() {
                    let path = PathBuf::from(value);
                    if path.is_file() {
                        base = Some(path);
                        break;
                    }
                }
            }
        }
        if base.is_none() {
            let mut dirs = Vec::new();
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    dirs.push(dir.to_path_buf());
                }
            }
            if let Ok(cwd) = std::env::current_dir() {
                dirs.push(cwd.join("data"));
                dirs.push(cwd);
            }
            for dir in dirs {
                for name in ["wubi.yaml", "wubi.yml"] {
                    let path = dir.join(name);
                    if path.is_file() {
                        base = Some(path);
                        break;
                    }
                }
                if base.is_some() {
                    break;
                }
            }
        }
        let base_yaml = base.ok_or_else(|| "no YAML code table found for lexicon service".to_string())?;
        let appdata = std::env::var_os("APPDATA")
            .ok_or_else(|| "APPDATA is not set for lexicon service".to_string())?;
        let user_table = PathBuf::from(appdata)
            .join("WubiIME")
            .join("user_dict.yaml");
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
        let pinyin = PathBuf::from(windir).join(PINYIN_FILE);
        Ok(Self {
            base_yaml,
            user_table,
            pinyin,
        })
    }
}

struct LexiconEngine {
    cache: UserTableCache,
    store: UserTableStore,
    lex: Arc<Lexicon>,
    mix: Option<Arc<Mix>>,
    association: Option<Arc<AssociationIndex>>,
    generation: u64,
    last_poll: Instant,
    pinyin_path: PathBuf,
}

impl LexiconEngine {
    fn open(paths: &ServicePaths) -> Result<Self, String> {
        let base = Arc::new(
            Lexicon::open_yaml(&paths.base_yaml)
                .map_err(|error| format!("load {}: {error}", paths.base_yaml.display()))?,
        );
        let store = UserTableStore::new(paths.user_table.clone());
        let mut cache = UserTableCache::new(base);
        let _ = cache.refresh(&store);
        let lex = cache.lexicon();
        Ok(Self {
            cache,
            store,
            lex,
            mix: None,
            association: None,
            generation: 1,
            last_poll: Instant::now(),
            pinyin_path: paths.pinyin.clone(),
        })
    }

    fn poll_user_table(&mut self) {
        if self.last_poll.elapsed() < USER_TABLE_POLL {
            return;
        }
        self.last_poll = Instant::now();
        match self.cache.refresh(&self.store) {
            Ok(true) => {
                self.lex = self.cache.lexicon();
                self.mix = None;
                self.association = None;
                self.generation = self.generation.wrapping_add(1);
            }
            Ok(false) => {}
            Err(_) => {}
        }
    }

    fn ensure_mix(&mut self) {
        if self.mix.is_some() {
            return;
        }
        let pinyin = match PinyinLexicon::open(&self.pinyin_path) {
            Ok(pinyin) => pinyin,
            Err(_) => return,
        };
        let codes = ReverseIndex::new(&self.lex);
        self.mix = Some(Arc::new(Mix { pinyin, codes }));
    }

    fn association(&mut self) -> Arc<AssociationIndex> {
        self.poll_user_table();
        if self.association.is_none() {
            self.ensure_mix();
            let index = AssociationIndex::new(
                &self.lex,
                self.mix.as_ref().map(|mix| &mix.pinyin),
            );
            self.association = Some(Arc::new(index));
        }
        Arc::clone(self.association.as_ref().expect("association built"))
    }
}

struct QueryCache {
    key: (String, bool, u64, bool),
    total: usize,
    exact_count: usize,
    exact_top: Option<String>,
    has_wubi: bool,
    top_pinyin: bool,
    english_prefix: bool,
}

struct EngineSession {
    engine: Session,
    settings: QuerySettings,
    generation: u64,
    cache: Option<QueryCache>,
    last_used: Instant,
}

/// Lazily owns the shared English vocabulary, code table/Mix snapshots and
/// bounded query sessions. It never logs query buffers or results.
pub struct Service {
    english: OnceLock<EnglishLexicon>,
    paths: Option<ServicePaths>,
    lexicon: Mutex<Option<LexiconEngine>>,
    queries: Mutex<HashMap<u64, EngineSession>>,
}

impl Service {
    pub fn new() -> Self {
        Self {
            english: OnceLock::new(),
            paths: None,
            lexicon: Mutex::new(None),
            queries: Mutex::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    fn with_paths(paths: ServicePaths) -> Self {
        Self {
            english: OnceLock::new(),
            paths: Some(paths),
            lexicon: Mutex::new(None),
            queries: Mutex::new(HashMap::new()),
        }
    }

    fn english(&self) -> &EnglishLexicon {
        self.english.get_or_init(EnglishLexicon::builtin)
    }

    fn service_paths(&self) -> Result<ServicePaths, String> {
        match &self.paths {
            Some(paths) => Ok(paths.clone()),
            None => ServicePaths::discover(),
        }
    }

    fn lexicon_snapshot(
        &self,
        want_mix: bool,
    ) -> Result<(Arc<Lexicon>, Option<Arc<Mix>>, u64), String> {
        let paths = self.service_paths()?;
        let mut guard = self.lexicon.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(LexiconEngine::open(&paths)?);
        }
        let engine = guard.as_mut().expect("lexicon engine opened");
        engine.poll_user_table();
        if want_mix {
            engine.ensure_mix();
        }
        Ok((Arc::clone(&engine.lex), engine.mix.clone(), engine.generation))
    }

    fn association_index(&self) -> Result<Arc<AssociationIndex>, String> {
        let paths = self.service_paths()?;
        let mut guard = self.lexicon.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(LexiconEngine::open(&paths)?);
        }
        Ok(guard.as_mut().expect("lexicon engine opened").association())
    }

    fn prune_queries(queries: &mut HashMap<u64, EngineSession>, keep: Option<u64>) {
        queries.retain(|id, session| {
            keep == Some(*id) || session.last_used.elapsed() < QUERY_IDLE
        });
        if queries.len() >= MAX_QUERY_SESSIONS {
            if let Some(oldest) = queries
                .iter()
                .filter(|(id, _)| keep != Some(**id))
                .min_by_key(|(_, session)| session.last_used)
                .map(|(id, _)| *id)
            {
                queries.remove(&oldest);
            }
        }
    }

    fn configure_query(
        &self,
        session_id: u64,
        settings: QuerySettings,
        english: Option<QueryEnglish>,
        learning: String,
    ) -> Response {
        if settings.max_candidates == 0
            || settings.max_candidates > 9
            || settings.candidate_order > 2
            || english.as_ref().is_some_and(|english| english.mode > 2)
        {
            return Response::Error(ErrorCode::BadRequest);
        }
        let (_lex, mix, generation) = match self.lexicon_snapshot(settings.pinyin_mix) {
            Ok(snapshot) => snapshot,
            Err(_) => return Response::Error(ErrorCode::Internal),
        };
        let mut core_settings = Settings::default();
        core_settings.pinyin_mix = settings.pinyin_mix;
        core_settings.max_candidates = settings.max_candidates as usize;
        core_settings.candidate_encoding = settings.candidate_encoding;
        core_settings.pinyin_hint = settings.pinyin_hint;
        core_settings.dedup_candidates = settings.dedup_candidates;
        core_settings.group_candidates = settings.group_candidates;
        core_settings.candidate_order = match settings.candidate_order {
            0 => wubi_ime_core::CandidateOrder::WubiFirst,
            1 => wubi_ime_core::CandidateOrder::PinyinFirst,
            _ => wubi_ime_core::CandidateOrder::Frequency,
        };
        let mut engine = Session::new(core_settings);
        *engine.learning_mut() = Learning::parse(&learning);
        let mut config = Config::default();
        let personal = match &english {
            Some(english) => {
                config.english_enabled = english.enabled;
                config.english_raw = english.raw;
                config.english_candidates = english.candidates;
                config.english_protect = english.protect;
                config.english_learn = english.learn;
                config.english_space = english.space;
                config.english_case = english.customary_case;
                config.english_mode = english.mode;
                config.english_mixed_raw = english.mixed_raw;
                english.personal.as_slice()
            }
            None => {
                config.english_enabled = false;
                &[]
            }
        };
        engine.configure_english(&config, personal);
        if settings.pinyin_mix && mix.is_some() {
            engine.set_mix(mix);
        } else {
            engine.set_mix(None);
        }
        let mut queries = self.queries.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune_queries(&mut queries, Some(session_id));
        queries.insert(
            session_id,
            EngineSession {
                engine,
                settings,
                generation,
                cache: None,
                last_used: Instant::now(),
            },
        );
        Response::QueryConfigured { generation }
    }

    fn refresh_query(
        &self,
        session_id: u64,
        buffer: String,
        staged_nonempty: bool,
        start: u32,
        limit: u32,
    ) -> Response {
        if limit == 0 || limit as usize > MAX_QUERY_WINDOW {
            return Response::Error(ErrorCode::BadRequest);
        }
        let settings = {
            let mut queries = self.queries.lock().unwrap_or_else(|e| e.into_inner());
            Self::prune_queries(&mut queries, Some(session_id));
            match queries.get_mut(&session_id) {
                Some(session) => {
                    session.last_used = Instant::now();
                    session.settings.clone()
                }
                None => return Response::Error(ErrorCode::SessionUnknown),
            }
        };
        let (lex, mix, generation) = match self.lexicon_snapshot(settings.pinyin_mix) {
            Ok(snapshot) => snapshot,
            Err(_) => return Response::Error(ErrorCode::Internal),
        };
        let mut queries = self.queries.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = queries.get_mut(&session_id) else {
            return Response::Error(ErrorCode::SessionUnknown);
        };
        session.last_used = Instant::now();
        if session.generation != generation {
            session.generation = generation;
            session.cache = None;
        }
        if session.settings.pinyin_mix {
            session.engine.set_mix(mix.clone());
        } else {
            session.engine.set_mix(None);
        }
        let mix_available = mix.is_some();
        let key = (buffer.clone(), staged_nonempty, generation, mix_available);
        if session.cache.as_ref().map(|cache| &cache.key) != Some(&key) {
            session.engine.query_build_window(
                &lex,
                &buffer,
                staged_nonempty,
                MAX_QUERY_WINDOW * 2,
            );
            let total = session.engine.query_total();
            let (exact_count, exact_top) = session.engine.query_exact(&lex, &buffer);
            let probe = session.engine.query_probe_local(&buffer);
            session.cache = Some(QueryCache {
                key,
                total,
                exact_count,
                exact_top,
                has_wubi: session.engine.query_has_wubi(),
                top_pinyin: session.engine.query_top_pinyin(),
                english_prefix: probe.english_prefix,
            });
        }
        let (total, exact_count, exact_top, has_wubi, top_pinyin, english_prefix) = {
            let cache = session.cache.as_ref().expect("query cache filled");
            (
                cache.total,
                cache.exact_count,
                cache.exact_top.clone(),
                cache.has_wubi,
                cache.top_pinyin,
                cache.english_prefix,
            )
        };
        let total_u32 = u32::try_from(total).unwrap_or(u32::MAX);
        let actual_start = (start as usize).min(total);
        let actual_start_u32 = u32::try_from(actual_start).unwrap_or(u32::MAX);
        let end = actual_start.saturating_add(limit as usize);
        if actual_start < total && session.engine.query_is_partial() && end > session.engine.query_window_len() {
            session.engine.query_build(&lex, &buffer, staged_nonempty);
        }
        let candidates = session
            .engine
            .query_candidates(actual_start, limit as usize)
            .into_iter()
            .map(wire_candidate)
            .collect();
        Response::QueryPage(QueryPage {
            total: total_u32,
            start: actual_start_u32,
            candidates,
            exact_count: u32::try_from(exact_count).unwrap_or(u32::MAX),
            exact_top,
            has_wubi,
            top_pinyin,
            mix_available: session.settings.pinyin_mix && mix_available,
            english_prefix,
            generation,
        })
    }

    fn probe_query(&self, session_id: u64, buffer: String) -> Response {
        let settings = {
            let mut queries = self.queries.lock().unwrap_or_else(|e| e.into_inner());
            Self::prune_queries(&mut queries, Some(session_id));
            match queries.get_mut(&session_id) {
                Some(session) => {
                    session.last_used = Instant::now();
                    session.settings.clone()
                }
                None => return Response::Error(ErrorCode::SessionUnknown),
            }
        };
        let (_lex, mix, generation) = match self.lexicon_snapshot(settings.pinyin_mix) {
            Ok(snapshot) => snapshot,
            Err(_) => return Response::Error(ErrorCode::Internal),
        };
        let mut queries = self.queries.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = queries.get_mut(&session_id) else {
            return Response::Error(ErrorCode::SessionUnknown);
        };
        session.last_used = Instant::now();
        if session.generation != generation {
            session.generation = generation;
            session.cache = None;
        }
        if session.settings.pinyin_mix {
            session.engine.set_mix(mix);
        } else {
            session.engine.set_mix(None);
        }
        let probe = session.engine.query_probe_local(&buffer);
        Response::QueryProbed(QueryProbeResult {
            pinyin_prefix: probe.pinyin_prefix,
            english_prefix: probe.english_prefix,
            generation,
        })
    }

    fn associate(&self, session_id: u64, prefix: &str, allow_single: bool, limit: u32) -> Response {
        if limit > MAX_ASSOCIATION_LIMIT {
            return Response::Error(ErrorCode::BadRequest);
        }
        {
            let mut queries = self.queries.lock().unwrap_or_else(|e| e.into_inner());
            Self::prune_queries(&mut queries, Some(session_id));
            let Some(session) = queries.get_mut(&session_id) else {
                return Response::Error(ErrorCode::SessionUnknown);
            };
            session.last_used = Instant::now();
        }
        let index = match self.association_index() {
            Ok(index) => index,
            Err(_) => return Response::Error(ErrorCode::Internal),
        };
        let hits = index
            .suggest(prefix, allow_single, limit as usize)
            .into_iter()
            .map(str::to_owned)
            .collect();
        Response::Associations(hits)
    }

    pub fn handle(&self, request: Request) -> Response {
        match request {
            Request::Hello { version } => {
                if version == VERSION {
                    Response::Hello {
                        version: VERSION,
                        capabilities: CAPABILITIES,
                    }
                } else {
                    Response::Error(ErrorCode::VersionMismatch)
                }
            }
            Request::Ping => Response::Pong,
            Request::Batch {
                english,
                reverse,
                reverse_limit,
            } => {
                if reverse_limit > MAX_REVERSE_LIMIT {
                    return Response::Error(ErrorCode::BadRequest);
                }
                if english.is_empty() && reverse.is_empty() {
                    return Response::Batch(BatchResult::default());
                }
                let lexicon = self.english();
                let english = english
                    .iter()
                    .map(|word| EnglishInfo {
                        ipa: lexicon.ipa(word).map(str::to_owned),
                        gloss: lexicon.gloss(word).map(str::to_owned),
                    })
                    .collect();
                let reverse = reverse
                    .iter()
                    .map(|word| {
                        lexicon
                            .reverse_lookup(word, reverse_limit as usize)
                            .into_iter()
                            .map(|hit| ReverseHit {
                                spelling: hit.spelling.to_owned(),
                                pos: hit.pos.map(str::to_owned),
                                ipa: hit.ipa.map(str::to_owned),
                            })
                            .collect()
                    })
                    .collect();
                Response::Batch(BatchResult { english, reverse })
            }
            Request::QueryConfigure {
                session,
                settings,
                english,
                learning,
            } => self.configure_query(session, settings, english, learning),
            Request::QueryRefresh {
                session,
                buffer,
                staged_nonempty,
                start,
                limit,
            } => self.refresh_query(session, buffer, staged_nonempty, start, limit),
            Request::QueryProbe { session, buffer } => self.probe_query(session, buffer),
            Request::Associate {
                session,
                prefix,
                allow_single,
                limit,
            } => self.associate(session, &prefix, allow_single, limit),
            Request::QueryClose { session } => {
                let mut queries = self.queries.lock().unwrap_or_else(|e| e.into_inner());
                queries.remove(&session);
                Response::Closed
            }
        }
    }
}

fn wire_candidate(candidate: CoreQueryCandidate) -> QueryCandidate {
    QueryCandidate {
        word: candidate.word,
        code: candidate.code,
        weight: candidate.weight,
        exact: candidate.exact,
        pinyin: candidate.pinyin,
        english: candidate.english,
        initials: candidate.initials,
        hint: candidate.hint,
    }
}

impl Default for Service {
    fn default() -> Self {
        Self::new()
    }
}

fn handle_client(mut pipe: File, service: &Service) {
    let response = match read_request(&mut pipe) {
        Ok(request) => service.handle(request),
        // The client closed before sending a complete frame; no reply is useful.
        Err(ProtoError::Io(_)) => return,
        Err(ProtoError::UnsupportedVersion(_)) => Response::Error(ErrorCode::VersionMismatch),
        Err(ProtoError::TooLarge(_)) => Response::Error(ErrorCode::TooLarge),
        Err(_) => Response::Error(ErrorCode::BadRequest),
    };
    if write_response(&mut pipe, &response).is_err() {
        // A response that cannot be encoded is still answered with a small,
        // valid error frame so the client can fall back without hanging.
        let _ = write_response(&mut pipe, &Response::Error(ErrorCode::TooLarge));
    }
    let _ = unsafe { FlushFileBuffers(HANDLE(pipe.as_raw_handle())) };
}

pub fn serve() -> Result<(), String> {
    let user = CurrentUser::get().map_err(|e| format!("current user: {e}"))?;
    let name = user.pipe_name();
    serve_named(&name, &user.sid, None)
}

/// Serves `name` until `stop` is set (with `stop == None`, forever).
/// Exposed inside the crate for tests with a unique pipe name.
pub(crate) fn serve_named(
    name: &str,
    sid: &str,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let sddl = pipe_sddl(sid);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl.as_str()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(|e| format!("pipe security descriptor: {e}"))?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let service = Arc::new(Service::new());
    let mut first = true;
    let result = loop {
        if stop.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire)) {
            break Ok(());
        }
        let flags = if first {
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_DUPLEX
        };
        let pipe = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name),
                flags,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                Some(&attrs),
            )
        };
        if pipe.is_invalid() {
            let err = windows::core::Error::from_win32();
            break Err(if first {
                format!("another wubi-lexd is already serving {name} ({err})")
            } else {
                format!("CreateNamedPipe: {err}")
            });
        }
        first = false;
        match unsafe { ConnectNamedPipe(pipe, None) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(_) => {
                drop(unsafe { File::from_raw_handle(pipe.0) });
                continue;
            }
        }
        if stop.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire)) {
            drop(unsafe { File::from_raw_handle(pipe.0) });
            break Ok(());
        }
        let file = unsafe { File::from_raw_handle(pipe.0) };
        let service = Arc::clone(&service);
        std::thread::spawn(move || handle_client(file, &service));
    };
    unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    use crate::protocol::{read_response, write_request};

    static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

    fn unique_pipe(user: &CurrentUser) -> String {
        format!(
            r"\\.\pipe\WubiIME.Lex.test.{}.{}.{}",
            user.sid,
            std::process::id(),
            NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn open_pipe(name: &str) -> File {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match OpenOptions::new().read(true).write(true).open(name) {
                Ok(file) => return file,
                Err(error)
                    if error.raw_os_error() == Some(231) && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("open pipe {name}: {error}"),
            }
        }
    }

    fn start_server() -> (String, Arc<AtomicBool>, CurrentUser) {
        let user = CurrentUser::get().unwrap();
        let name = unique_pipe(&user);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_name = name.clone();
        let thread_sid = user.sid.clone();
        let thread_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            serve_named(&thread_name, &thread_sid, Some(thread_stop)).unwrap();
        });
        // Wait until the listening instance exists before opening it.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match OpenOptions::new().read(true).write(true).open(&name) {
                Ok(file) => {
                    drop(file);
                    break;
                }
                Err(error)
                    if (error.raw_os_error() == Some(231)
                        || error.kind() == std::io::ErrorKind::NotFound)
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("server did not start: {error}"),
            }
        }
        (name, stop, user)
    }

    fn stop_server(name: &str, stop: &Arc<AtomicBool>) {
        stop.store(true, Ordering::Release);
        // Wake the blocking ConnectNamedPipe so the loop can observe `stop`.
        let _ = OpenOptions::new().read(true).write(true).open(name);
    }

    fn request(name: &str, request: Request) -> Response {
        let mut pipe = open_pipe(name);
        write_request(&mut pipe, &request).unwrap();
        read_response(&mut pipe).unwrap()
    }

    #[test]
    fn private_pipe_passes_client_owner_check() {
        let user = CurrentUser::get().unwrap();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let name = unique_pipe(&user);
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(pipe_sddl(&user.sid)),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .unwrap();
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let handle = CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER,
                BUFFER,
                0,
                Some(&attrs),
            );
            LocalFree(Some(HLOCAL(sd.0)));
            assert!(!handle.is_invalid());
            let _server = File::from_raw_handle(handle.0);
            let client = OpenOptions::new().read(true).write(true).open(&name).unwrap();
            assert!(crate::win::owned_by(
                HANDLE(client.as_raw_handle()),
                &user
            ));
        }
    }

    #[test]
    fn hello_ping_and_batch_match_the_embedded_vocabulary() {
        let (name, stop, _user) = start_server();
        assert_eq!(
            request(&name, Request::Hello { version: VERSION }),
            Response::Hello {
                version: VERSION,
                capabilities: CAPABILITIES,
            }
        );
        assert_eq!(
            request(&name, Request::Hello { version: VERSION + 1 }),
            Response::Error(ErrorCode::VersionMismatch)
        );
        assert_eq!(request(&name, Request::Ping), Response::Pong);
        // Batch is the request that lazily loads the vocabulary.
        let response = request(
            &name,
            Request::Batch {
                english: vec!["computer".into(), "COMPUTER".into(), "zzzznotaword".into()],
                reverse: vec!["电脑".into(), "不存在的中文词".into()],
                reverse_limit: 1,
            },
        );
        let Response::Batch(batch) = response else {
            panic!("expected batch");
        };
        let lexicon = EnglishLexicon::builtin();
        assert_eq!(batch.english.len(), 3);
        assert_eq!(batch.english[0].ipa.as_deref(), lexicon.ipa("computer"));
        assert_eq!(batch.english[0].gloss.as_deref(), lexicon.gloss("computer"));
        assert_eq!(batch.english[1], batch.english[0]);
        assert_eq!(batch.english[2], EnglishInfo { ipa: None, gloss: None });
        assert_eq!(batch.reverse.len(), 2);
        let hit = &batch.reverse[0][0];
        let expected = lexicon.reverse_lookup("电脑", 1).into_iter().next().unwrap();
        assert_eq!(hit.spelling, expected.spelling);
        assert_eq!(hit.pos.as_deref(), expected.pos);
        assert_eq!(hit.ipa.as_deref(), expected.ipa);
        assert!(batch.reverse[1].is_empty());
        stop_server(&name, &stop);
    }

    #[test]
    fn malformed_requests_get_errors_and_do_not_stop_the_service() {
        let (name, stop, _user) = start_server();
        // Send a payload with bad magic directly.
        use std::io::Write;
        let mut pipe = open_pipe(&name);
        let payload = *b"XX\x01\x01";
        pipe.write_all(&(payload.len() as u32).to_le_bytes()).unwrap();
        pipe.write_all(&payload).unwrap();
        assert_eq!(
            read_response(&mut pipe).unwrap(),
            Response::Error(ErrorCode::BadRequest),
        );
        assert_eq!(request(&name, Request::Ping), Response::Pong);
        stop_server(&name, &stop);
    }

    #[test]
    fn hello_and_ping_do_not_load_the_vocabulary_and_batch_does() {
        let service = Service::new();
        assert!(service.english.get().is_none());
        assert_eq!(
            service.handle(Request::Hello { version: VERSION }),
            Response::Hello {
                version: VERSION,
                capabilities: CAPABILITIES,
            }
        );
        assert_eq!(service.handle(Request::Ping), Response::Pong);
        assert_eq!(
            service.handle(Request::Batch {
                english: Vec::new(),
                reverse: Vec::new(),
                reverse_limit: 1,
            }),
            Response::Batch(BatchResult::default())
        );
        assert!(service.english.get().is_none());
        let response = service.handle(Request::Batch {
            english: vec!["computer".into()],
            reverse: vec!["电脑".into()],
            reverse_limit: 1,
        });
        assert!(matches!(response, Response::Batch(_)));
        assert!(service.english.get().is_some());
    }

    #[test]
    fn client_call_round_trips_with_the_private_server() {
        let (name, stop, _user) = start_server();
        let response = crate::client::call_named(
            &name,
            Request::Batch {
                english: vec!["computer".into()],
                reverse: vec!["电脑".into()],
                reverse_limit: 1,
            },
            Duration::from_secs(2),
        )
        .unwrap();
        let Response::Batch(batch) = response else {
            panic!("expected batch");
        };
        let lexicon = EnglishLexicon::builtin();
        assert_eq!(batch.english[0].ipa.as_deref(), lexicon.ipa("computer"));
        assert_eq!(batch.english[0].gloss.as_deref(), lexicon.gloss("computer"));
        assert_eq!(
            batch.reverse[0][0].spelling,
            lexicon.reverse_lookup("电脑", 1)[0].spelling
        );
        let hello = crate::client::call_named(
            &name,
            Request::Hello { version: VERSION },
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(
            hello,
            Response::Hello {
                version: VERSION,
                capabilities: CAPABILITIES,
            }
        );
        stop_server(&name, &stop);
    }

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

    struct TempPaths {
        root: PathBuf,
        paths: ServicePaths,
    }

    impl TempPaths {
        fn new(tag: &str, yaml: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "wubi-lexd-query-{tag}-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("WubiIME")).unwrap();
            let base_yaml = root.join("wubi.yaml");
            std::fs::write(&base_yaml, yaml).unwrap();
            let paths = ServicePaths {
                base_yaml,
                user_table: root.join("WubiIME").join("user_dict.yaml"),
                pinyin: root.join("missing-pinyin.lex"),
            };
            Self { root, paths }
        }
    }

    impl Drop for TempPaths {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn query_settings(pinyin_mix: bool) -> QuerySettings {
        QuerySettings {
            pinyin_mix,
            max_candidates: 5,
            candidate_order: 0,
            candidate_encoding: true,
            pinyin_hint: true,
            dedup_candidates: true,
            group_candidates: true,
        }
    }

    #[test]
    fn mixed_raw_query_keeps_chinese_first_and_hides_repeated_codes() {
        let temp = TempPaths::new(
            "mixed-raw",
            "aawt: [甲, 乙, 丙]\njjjj: [某]\ntest: [试, 验]\n",
        );
        let service = Service::with_paths(temp.paths.clone());
        let mut settings = query_settings(false);
        settings.max_candidates = 2;
        let english = QueryEnglish {
            enabled: true,
            raw: true,
            candidates: true,
            protect: false,
            learn: false,
            space: false,
            customary_case: true,
            mode: 0,
            mixed_raw: true,
            personal: vec!["Test".into()],
        };
        assert_eq!(
            service.handle(Request::QueryConfigure {
                session: 9,
                settings,
                english: Some(english),
                learning: String::new(),
            }),
            Response::QueryConfigured { generation: 1 }
        );
        let first = service.handle(Request::QueryRefresh {
            session: 9,
            buffer: "aawt".into(),
            staged_nonempty: false,
            start: 0,
            limit: 2,
        });
        let Response::QueryPage(first) = first else {
            panic!("expected query page");
        };
        let words: Vec<_> = first
            .candidates
            .iter()
            .map(|candidate| candidate.word.as_str())
            .collect();
        assert_eq!(words, ["甲", "aawt"]);
        assert!(!first.candidates[0].english);
        assert!(first.candidates[1].english);
        assert_eq!(first.total, 4);
        let second = service.handle(Request::QueryRefresh {
            session: 9,
            buffer: "aawt".into(),
            staged_nonempty: false,
            start: 1,
            limit: 1,
        });
        let Response::QueryPage(second) = second else {
            panic!("expected query page");
        };
        assert_eq!(second.start, 1);
        assert_eq!(second.candidates.len(), 1);
        assert_eq!(second.candidates[0].word, "aawt");
        assert!(second.candidates[0].english);
        assert!(!second.candidates[0].exact);

        let Response::QueryPage(exact) = service.handle(Request::QueryRefresh {
            session: 9,
            buffer: "test".into(),
            staged_nonempty: false,
            start: 0,
            limit: 3,
        }) else {
            panic!("expected query page");
        };
        let words: Vec<_> = exact.candidates.iter().map(|c| c.word.as_str()).collect();
        assert_eq!(words, ["试", "Test", "验"]);
        assert!(exact.candidates[1].english && exact.candidates[1].exact);

        let repeated = service.handle(Request::QueryRefresh {
            session: 9,
            buffer: "jjjj".into(),
            staged_nonempty: false,
            start: 0,
            limit: 2,
        });
        let Response::QueryPage(repeated) = repeated else {
            panic!("expected query page");
        };
        assert_eq!(repeated.total, 1);
        assert_eq!(repeated.candidates.len(), 1);
        assert_eq!(repeated.candidates[0].word, "某");
        assert!(!repeated.candidates[0].english);
    }

    #[test]
    fn query_configure_is_lazy_and_pages_match_a_local_session() {
        let temp = TempPaths::new(
            "pages",
            "a: [工, 式, 王, 土, 干, 五]\nab: [工]\n",
        );
        let service = Service::with_paths(temp.paths.clone());
        assert!(service.lexicon.lock().unwrap().is_none());
        assert_eq!(service.handle(Request::Ping), Response::Pong);
        assert!(service.lexicon.lock().unwrap().is_none());

        let response = service.handle(Request::QueryConfigure {
            session: 7,
            settings: query_settings(false),
            english: None,
            learning: String::new(),
        });
        assert_eq!(response, Response::QueryConfigured { generation: 1 });
        assert!(service.lexicon.lock().unwrap().is_some());

        let response = service.handle(Request::QueryRefresh {
            session: 7,
            buffer: "a".into(),
            staged_nonempty: false,
            start: 0,
            limit: 2,
        });
        let Response::QueryPage(first) = response else {
            panic!("expected query page");
        };
        assert_eq!(first.generation, 1);
        assert_eq!(first.start, 0);
        assert!(first.total >= 6);
        assert_eq!(first.candidates.len(), 2);
        assert!(first.has_wubi);
        assert!(!first.mix_available);

        let lex = Lexicon::open_yaml(&temp.paths.base_yaml).unwrap();
        let mut core_settings = Settings::default();
        core_settings.pinyin_mix = false;
        core_settings.max_candidates = 5;
        core_settings.candidate_encoding = true;
        core_settings.pinyin_hint = true;
        core_settings.dedup_candidates = true;
        core_settings.group_candidates = true;
        let mut local = Session::new(core_settings);
        local.query_build(&lex, "a", false);
        assert_eq!(first.total as usize, local.query_total());
        let expected: Vec<_> = local.query_candidates(0, 5).into_iter().map(|c| c.word).collect();
        let page_response = service.handle(Request::QueryRefresh {
            session: 7,
            buffer: "a".into(),
            staged_nonempty: false,
            start: 0,
            limit: 5,
        });
        let Response::QueryPage(page) = page_response else {
            panic!("expected query page");
        };
        let words: Vec<_> = page.candidates.iter().map(|c| c.word.clone()).collect();
        assert_eq!(words, expected);

        let second_response = service.handle(Request::QueryRefresh {
            session: 7,
            buffer: "a".into(),
            staged_nonempty: false,
            start: 2,
            limit: 2,
        });
        let Response::QueryPage(second) = second_response else {
            panic!("expected query page");
        };
        let expected_slice: Vec<_> = local
            .query_candidates(2, 2)
            .into_iter()
            .map(|c| (c.word, c.code, c.weight, c.exact))
            .collect();
        let got_slice: Vec<_> = second
            .candidates
            .iter()
            .map(|c| (c.word.clone(), c.code.clone(), c.weight, c.exact))
            .collect();
        assert_eq!(got_slice, expected_slice);

        let past_end = service.handle(Request::QueryRefresh {
            session: 7,
            buffer: "a".into(),
            staged_nonempty: false,
            start: page.total,
            limit: 5,
        });
        let Response::QueryPage(past_end) = past_end else {
            panic!("expected query page");
        };
        assert_eq!(past_end.start, page.total);
        assert!(past_end.candidates.is_empty());

        let probe = service.handle(Request::QueryProbe {
            session: 7,
            buffer: "a".into(),
        });
        assert_eq!(
            probe,
            Response::QueryProbed(QueryProbeResult {
                pinyin_prefix: false,
                english_prefix: false,
                generation: 1,
            })
        );
        let associations = service.handle(Request::Associate {
            session: 7,
            prefix: "工".into(),
            allow_single: false,
            limit: 8,
        });
        assert!(matches!(associations, Response::Associations(_)));
    }

    #[test]
    fn query_cache_reuses_pages_and_invalidates_on_buffer_or_staged_change() {
        let temp = TempPaths::new("cache", "a: [工, 式, 王, 土, 干, 五]\nab: [工]\n");
        let service = Service::with_paths(temp.paths.clone());
        assert_eq!(
            service.handle(Request::QueryConfigure {
                session: 12,
                settings: query_settings(false),
                english: None,
                learning: String::new(),
            }),
            Response::QueryConfigured { generation: 1 }
        );
        let Response::QueryPage(first) = service.handle(Request::QueryRefresh {
            session: 12,
            buffer: "a".into(),
            staged_nonempty: false,
            start: 0,
            limit: 2,
        }) else {
            panic!("expected first page");
        };
        assert_eq!(first.candidates.len(), 2);
        let first_key = {
            let queries = service.queries.lock().unwrap();
            let cache = queries.get(&12).unwrap().cache.as_ref().unwrap();
            assert_eq!(cache.key, ("a".to_string(), false, 1, false));
            cache.key.clone()
        };

        // Paging and probing with the same buffer reuse the cached metadata.
        assert!(matches!(
            service.handle(Request::QueryRefresh {
                session: 12,
                buffer: "a".into(),
                staged_nonempty: false,
                start: 2,
                limit: 2,
            }),
            Response::QueryPage(_)
        ));
        assert!(matches!(
            service.handle(Request::QueryProbe {
                session: 12,
                buffer: "a".into(),
            }),
            Response::QueryProbed(_)
        ));
        {
            let queries = service.queries.lock().unwrap();
            let cache = queries.get(&12).unwrap().cache.as_ref().unwrap();
            assert_eq!(cache.key, first_key);
        }

        // Staged text and a different buffer both invalidate the cache key.
        assert!(matches!(
            service.handle(Request::QueryRefresh {
                session: 12,
                buffer: "a".into(),
                staged_nonempty: true,
                start: 0,
                limit: 2,
            }),
            Response::QueryPage(_)
        ));
        {
            let queries = service.queries.lock().unwrap();
            let cache = queries.get(&12).unwrap().cache.as_ref().unwrap();
            assert_eq!(cache.key, ("a".to_string(), true, 1, false));
        }
        assert!(matches!(
            service.handle(Request::QueryRefresh {
                session: 12,
                buffer: "ab".into(),
                staged_nonempty: false,
                start: 0,
                limit: 2,
            }),
            Response::QueryPage(_)
        ));
        {
            let queries = service.queries.lock().unwrap();
            let cache = queries.get(&12).unwrap().cache.as_ref().unwrap();
            assert_eq!(cache.key, ("ab".to_string(), false, 1, false));
        }
    }

    #[test]
    fn query_session_errors_bounds_and_user_table_generation_change() {
        let temp = TempPaths::new("generation", "a: [工, 式]\n");
        let service = Service::with_paths(temp.paths.clone());
        assert!(matches!(
            service.handle(Request::QueryRefresh {
                session: 9,
                buffer: "a".into(),
                staged_nonempty: false,
                start: 0,
                limit: 5,
            }),
            Response::Error(ErrorCode::SessionUnknown)
        ));
        assert!(matches!(
            service.handle(Request::QueryProbe {
                session: 9,
                buffer: "a".into(),
            }),
            Response::Error(ErrorCode::SessionUnknown)
        ));
        assert_eq!(
            service.handle(Request::QueryClose { session: 9 }),
            Response::Closed
        );
        assert_eq!(
            service.handle(Request::QueryConfigure {
                session: 9,
                settings: QuerySettings {
                    max_candidates: 10,
                    ..query_settings(false)
                },
                english: None,
                learning: String::new(),
            }),
            Response::Error(ErrorCode::BadRequest)
        );
        assert_eq!(
            service.handle(Request::QueryConfigure {
                session: 9,
                settings: query_settings(true),
                english: None,
                learning: String::new(),
            }),
            Response::QueryConfigured { generation: 1 }
        );
        assert_eq!(
            service.handle(Request::QueryRefresh {
                session: 9,
                buffer: "a".into(),
                staged_nonempty: false,
                start: 0,
                limit: MAX_QUERY_WINDOW as u32 + 1,
            }),
            Response::Error(ErrorCode::BadRequest)
        );
        let Response::QueryPage(page) = service.handle(Request::QueryRefresh {
            session: 9,
            buffer: "a".into(),
            staged_nonempty: false,
            start: 0,
            limit: 5,
        }) else {
            panic!("expected page");
        };
        assert_eq!(page.generation, 1);
        assert!(!page.mix_available);

        let store = UserTableStore::new(temp.paths.user_table.clone());
        let mut snapshot = store.load().unwrap();
        snapshot.table.add("a", "新").unwrap();
        snapshot.table.set_order("a", vec!["新".into()]).unwrap();
        store.save(&mut snapshot).unwrap();
        {
            let mut lexicon = service.lexicon.lock().unwrap();
            let engine = lexicon.as_mut().unwrap();
            engine.last_poll = Instant::now() - Duration::from_secs(2);
        }
        let response = service.handle(Request::QueryRefresh {
            session: 9,
            buffer: "a".into(),
            staged_nonempty: false,
            start: 0,
            limit: 5,
        });
        let Response::QueryPage(page) = response else {
            panic!("expected page after user table update");
        };
        assert_eq!(page.generation, 2);
        assert!(page.candidates.iter().any(|candidate| candidate.word == "新"));

        // Closing drops the query session; keep one session and expire another.
        assert_eq!(
            service.handle(Request::QueryClose { session: 9 }),
            Response::Closed
        );
        assert!(matches!(
            service.handle(Request::QueryRefresh {
                session: 9,
                buffer: "a".into(),
                staged_nonempty: false,
                start: 0,
                limit: 5,
            }),
            Response::Error(ErrorCode::SessionUnknown)
        ));
        assert_eq!(
            service.handle(Request::QueryConfigure {
                session: 10,
                settings: query_settings(false),
                english: None,
                learning: String::new(),
            }),
            Response::QueryConfigured { generation: 2 }
        );
        {
            let mut queries = service.queries.lock().unwrap();
            queries.get_mut(&10).unwrap().last_used = Instant::now() - QUERY_IDLE - Duration::from_secs(1);
        }
        assert_eq!(
            service.handle(Request::QueryConfigure {
                session: 11,
                settings: query_settings(false),
                english: None,
                learning: String::new(),
            }),
            Response::QueryConfigured { generation: 2 }
        );
        assert!(matches!(
            service.handle(Request::QueryProbe {
                session: 10,
                buffer: "a".into(),
            }),
            Response::Error(ErrorCode::SessionUnknown)
        ));
    }

    #[test]
    fn version_mismatch_frame_gets_error_response() {
        let (name, stop, _user) = start_server();
        use std::io::Write;
        let mut pipe = open_pipe(&name);
        let payload = [b'W', b'L', VERSION + 1, 1];
        pipe.write_all(&(payload.len() as u32).to_le_bytes()).unwrap();
        pipe.write_all(&payload).unwrap();
        assert_eq!(
            read_response(&mut pipe).unwrap(),
            Response::Error(ErrorCode::VersionMismatch)
        );
        // Still alive after the bad frame.
        assert_eq!(request(&name, Request::Ping), Response::Pong);
        stop_server(&name, &stop);
    }
}
