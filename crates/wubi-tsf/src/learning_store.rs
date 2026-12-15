//! Saves the pinyin commit counts in `%APPDATA%\WubiIME\pinyin_learning.txt`,
//! shared by every process the text service runs in.

use crate::trace::trace;
use std::path::PathBuf;
use wubi_ime_core::Learning;

const FILE: &str = "pinyin_learning.txt";

fn path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("APPDATA")?)
            .join("WubiIME")
            .join(FILE),
    )
}

fn read() -> Option<Learning> {
    let text = std::fs::read_to_string(path()?).ok()?;
    Some(Learning::parse(&text))
}

/// Merge the saved counts into `learning`.
pub fn load(learning: &mut Learning) {
    if let Some(saved) = read() {
        learning.merge(&saved);
        trace!("learning loaded {} words", saved.len());
    }
}

/// Write `learning` when it has new commits, merged with whatever other
/// processes saved meanwhile. The file is replaced through a temporary file
/// so a reader never sees half of it.
pub fn save(learning: &mut Learning) {
    if !learning.take_dirty() {
        return;
    }
    let Some(path) = path() else {
        return;
    };
    if let Some(saved) = read() {
        learning.merge(&saved);
    }
    let result = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, learning.to_text())?;
            std::fs::rename(&tmp, &path)
        });
    trace!(
        "learning saved {} words -> {:?}",
        learning.len(),
        result.map_err(|e| e.to_string())
    );
}
