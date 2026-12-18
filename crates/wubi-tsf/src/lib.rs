//! Wubi IME replica — TSF text service DLL (`wubi_tsf.dll`).
//!
//! This crate exposes the COM in-process server entry points
//! `DllGetClassObject`, `DllCanUnloadNow` and implements a minimal TSF text
//! service with the standard Text Services Framework interfaces:
//!
//! - `ITfTextInputProcessor` (activation, key sink registration)
//! - `ITfKeyEventSink` (key filtering and candidate navigation)
//! - `ITfCompositionSink` (external composition termination)
//! - `ITfThreadFocusSink` (shows the status bar while the thread has focus)
//! - `ITfEditSession` (composition text updates, commits, cancels)
//!
//! The lexicon comes from a YAML code table (`wubi.yaml`), located via
//! `WUBI_YAML`/`WUBI_TABLE`, next to this DLL, next to the executable, or in
//! `data/` under the current directory. The Microsoft `imscwubi` `.lex` file
//! is not read by the text service.

mod ai;
mod ai_panel;
mod candidate_window;
mod engine;
mod fullscreen;
mod glossary;
mod guids;
mod learn_sink;
mod learning_store;
mod lexicon;
mod service_query;
mod settings_store;
mod state;
mod status_window;
mod trace;
mod ui_theme;

use engine::{ClassFactory, TextService};
use guids::CLSID_WUBI_TIP;
use windows::core::{IUnknown, Interface, GUID, HRESULT};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_POINTER, S_FALSE};
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::UI::TextServices::ITfTextInputProcessor;

use std::ffi::c_void;

/// Returns the class factory for the Wubi replica text service.
///
/// # Safety
/// COM entry point: all pointers must be valid for the duration of the call.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if rclsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    trace::trace!(
        "DllGetClassObject exe={:?}",
        std::env::current_exe().unwrap_or_default()
    );
    if *rclsid != CLSID_WUBI_TIP {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = ClassFactory.into();
    let unknown: IUnknown = match factory.cast() {
        Ok(unknown) => unknown,
        Err(error) => return error.code(),
    };
    unsafe { unknown.query(riid, ppv) }
}

/// The text service keeps a registered window class and process-wide
/// lexicon alive; unloading the DLL while they exist would leave dangling
/// state, so the server stays loaded until the host process exits.
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

// Keep the service types referenced so the linker retains their COM vtables.
#[allow(dead_code)]
fn _keep_exports_alive() {
    let _ = std::mem::size_of::<TextService>();
    let _ = std::any::type_name::<ITfTextInputProcessor>();
}
