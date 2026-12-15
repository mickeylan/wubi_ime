//! The settings window uses the very same ICO as the TSF profile, embedded so
//! running the release executable alone does not depend on an installed file.
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, DestroyIcon, GetSystemMetrics, HICON, LR_DEFAULTCOLOR,
    SM_CXICON, SM_CXSMICON,
};

const ICO: &[u8] = include_bytes!("../../../assets/mulong.ico");

fn frame(size: i32) -> Option<&'static [u8]> {
    if ICO.get(..4)? != [0, 0, 1, 0] { return None; }
    let count = u16::from_le_bytes(ICO.get(4..6)?.try_into().ok()?) as usize;
    let mut best = None;
    let mut best_score = i32::MAX;
    for index in 0..count {
        let entry = ICO.get(6 + index * 16..6 + (index + 1) * 16)?;
        let width = if entry[0] == 0 { 256 } else { entry[0] as i32 };
        // Prefer the next larger image to upscaling a small one.
        let score = if width >= size { width - size } else { 1024 + size - width };
        if score < best_score {
            let len = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
            best = Some(ICO.get(offset..offset.checked_add(len)?)?);
            best_score = score;
        }
    }
    best
}

fn load(size: i32) -> HICON {
    let Some(bits) = frame(size) else { return HICON::default(); };
    unsafe {
        CreateIconFromResourceEx(bits, true, 0x00030000, size, size, LR_DEFAULTCOLOR)
            .unwrap_or_default()
    }
}

pub struct WindowIcons {
    pub large: HICON,
    pub small: HICON,
}

impl WindowIcons {
    pub fn new() -> Self {
        unsafe {
            Self { large: load(GetSystemMetrics(SM_CXICON)), small: load(GetSystemMetrics(SM_CXSMICON)) }
        }
    }
}

impl Drop for WindowIcons {
    fn drop(&mut self) {
        unsafe {
            if !self.large.is_invalid() { let _ = DestroyIcon(self.large); }
            if !self.small.is_invalid() { let _ = DestroyIcon(self.small); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{LoadImageW, IMAGE_ICON, LR_LOADFROMFILE};

    #[test]
    fn windows_decodes_every_embedded_frame_and_scaled_sizes() {
        for size in [16, 20, 24, 32, 40, 48, 64, 128, 256, 18, 36, 96] {
            let icon = load(size);
            assert!(!icon.is_invalid(), "failed to decode icon at {size}px");
            unsafe { DestroyIcon(icon).unwrap(); }
        }
    }

    #[test]
    fn windows_loads_the_selector_sidecar_ico() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/mulong.ico");
        let path = HSTRING::from(path.to_string_lossy().as_ref());
        for size in [16, 32, 48, 256] {
            let handle = unsafe { LoadImageW(None, &path, IMAGE_ICON, size, size, LR_LOADFROMFILE) }.unwrap();
            assert!(!handle.is_invalid());
            unsafe { DestroyIcon(HICON(handle.0)).unwrap(); }
        }
    }
}
