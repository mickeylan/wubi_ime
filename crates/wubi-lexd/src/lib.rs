//! Per-user lexicon service for the Mulong Wubi text service.
//!
//! The service owns the built-in English vocabulary (IPA, Chinese gloss and
//! the derived Chinese-to-English exact reverse lookup). It listens on a
//! current-user named pipe and never receives Wubi/Pinyin tables, `.mldict`
//! layers or user input history. Protocol framing is platform independent so
//! its bounds and error cases can be tested without Win32.

pub mod protocol;

#[cfg(windows)]
pub mod client;
#[cfg(windows)]
pub mod server;
#[cfg(windows)]
pub mod win;
