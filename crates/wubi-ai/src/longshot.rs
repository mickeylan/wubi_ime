//! Pure scrolling-long-screenshot stitching and panel geometry.
//!
//! Nothing in this module captures the screen, reads the clipboard or sends
//! input. The caller supplies already-captured RGB frames and the user's fixed
//! top/bottom strip sizes. Frames are matched only inside the scrolling middle,
//! so a fixed header or footer is emitted once instead of once per frame.

use windows::Win32::Foundation::RECT;

/// Minimum number of verified rows two frames must share.
pub(crate) const MIN_OVERLAP: u32 = 16;
/// Hard cap on the stitched image height.
pub(crate) const MAX_HEIGHT: u32 = 32_768;
/// Hard cap on stitched pixels (about 48 MB of RGB data).
pub(crate) const MAX_PIXELS: u64 = 16_000_000;

const PIXEL_TOLERANCE: i16 = 6;
const MATCH_THRESHOLD: f32 = 0.995;
const AMBIGUITY_MARGIN: f32 = 0.004;
const FIXED_THRESHOLD: f32 = 0.98;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StitchError {
    InvalidFrame,
    WidthMismatch,
    FixedTooLarge,
    NoOverlap,
    Ambiguous,
    FixedRegionChanged,
    MemoryLimit,
    NotEnoughFrames,
}

impl StitchError {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::InvalidFrame => "截图帧尺寸或数据无效，未追加",
            Self::WidthMismatch => "新截图宽度与已采集内容不同，未追加",
            Self::FixedTooLarge => "固定头尾高度过大，选区中已没有可匹配的滚动区域",
            Self::NoOverlap => "未找到可靠重叠：画面可能没有向下滚动或滚动过多，未追加",
            Self::Ambiguous => "重叠匹配不唯一（内容重复或画面变化不足），未追加",
            Self::FixedRegionChanged => "固定头部或底部区域发生变化，未追加",
            Self::MemoryLimit => {
                "长图已达尺寸上限（32768 像素高 / 1600 万像素），未追加"
            }
            Self::NotEnoughFrames => "至少需要两帧已确认的滚动内容才能完成长截图",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Overlap {
    /// Rows at the top of the new scrolling area that are new content.
    pub skip: u32,
    /// Rows that were verified against the end of the stitched content.
    pub verified: u32,
    pub score: f32,
}

/// Stitched header + scrolling middle + footer, kept as tightly packed RGB.
#[derive(Debug)]
pub(crate) struct Stitched {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    fixed_top: u32,
    fixed_bottom: u32,
    frames: u32,
}

fn invalid_dims(width: u32, height: u32) -> bool {
    width < 2 || height < 2 || width > 16_384
}

pub(crate) fn limit_error(width: u32, height: u32) -> Option<StitchError> {
    if invalid_dims(width, height) {
        return Some(StitchError::InvalidFrame);
    }
    if height > MAX_HEIGHT || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Some(StitchError::MemoryLimit);
    }
    None
}

fn fixed_fits(width: u32, height: u32, top: u32, bottom: u32) -> bool {
    let middle = u64::from(height).saturating_sub(u64::from(top) + u64::from(bottom));
    !invalid_dims(width, height) && middle > u64::from(MIN_OVERLAP)
}

/// Average per-sample equality of two rectangular regions. Sampling caps the
/// work at roughly 96 columns by 64 rows regardless of image size.
fn region_similarity(
    a: &[u8],
    a_row: usize,
    b: &[u8],
    b_row: usize,
    width: usize,
    rows: usize,
) -> f32 {
    if rows == 0 || width == 0 {
        return 0.0;
    }
    let stride = width * 3;
    let row_step = (rows / 64).max(1);
    let col_step = (width / 96).max(1);
    let mut total = 0u32;
    let mut equal = 0u32;
    let mut y = 0usize;
    while y < rows {
        let ar = (a_row + y) * stride;
        let br = (b_row + y) * stride;
        let mut x = 0usize;
        while x < width {
            let pa = ar + x * 3;
            let pb = br + x * 3;
            let close = (0..3).all(|c| {
                (i16::from(a[pa + c]) - i16::from(b[pb + c])).abs() <= PIXEL_TOLERANCE
            });
            if close {
                equal += 1;
            }
            total += 1;
            x += col_step;
        }
        y += row_step;
    }
    equal as f32 / total as f32
}

/// Find a unique downward-scroll offset between the last stitched frame and a
/// new capture. Both frames must share the same fixed top/bottom strips; only
/// the middle region is matched, and only the new middle rows are appended.
pub(crate) fn find_overlap(
    stale: &[u8],
    stale_width: u32,
    stale_height: u32,
    fresh: &[u8],
    fresh_width: u32,
    fresh_height: u32,
    fixed_top: u32,
    fixed_bottom: u32,
) -> Result<Overlap, StitchError> {
    if invalid_dims(stale_width, stale_height) || invalid_dims(fresh_width, fresh_height) {
        return Err(StitchError::InvalidFrame);
    }
    if stale_width != fresh_width {
        return Err(StitchError::WidthMismatch);
    }
    let stale_len = u64::from(stale_width) * u64::from(stale_height) * 3;
    let fresh_len = u64::from(fresh_width) * u64::from(fresh_height) * 3;
    if stale_len != stale.len() as u64 || fresh_len != fresh.len() as u64 {
        return Err(StitchError::InvalidFrame);
    }
    if !fixed_fits(stale_width, stale_height, fixed_top, fixed_bottom)
        || !fixed_fits(fresh_width, fresh_height, fixed_top, fixed_bottom)
    {
        return Err(StitchError::FixedTooLarge);
    }

    let width = stale_width as usize;
    let old_middle = stale_height - fixed_top - fixed_bottom;
    let new_middle = fresh_height - fixed_top - fixed_bottom;

    // Fixed strips are supposed to remain still. If they changed, the user's
    // strip setting (or the window layout) no longer describes this content.
    if fixed_top > 0 {
        let score = region_similarity(
            stale,
            0,
            fresh,
            0,
            width,
            fixed_top as usize,
        );
        if score < FIXED_THRESHOLD {
            return Err(StitchError::FixedRegionChanged);
        }
    }
    if fixed_bottom > 0 {
        let old_row = (stale_height - fixed_bottom) as usize;
        let new_row = (fresh_height - fixed_bottom) as usize;
        let score = region_similarity(
            stale,
            old_row,
            fresh,
            new_row,
            width,
            fixed_bottom as usize,
        );
        if score < FIXED_THRESHOLD {
            return Err(StitchError::FixedRegionChanged);
        }
    }

    let first_skip = new_middle.saturating_sub(old_middle).max(1);
    let last_skip = new_middle.saturating_sub(MIN_OVERLAP);
    if first_skip > last_skip {
        return Err(StitchError::NoOverlap);
    }

    let mut best: Option<Overlap> = None;
    let mut second = 0.0f32;
    for skip in first_skip..=last_skip {
        let verified = new_middle - skip;
        if verified < MIN_OVERLAP {
            continue;
        }
        let old_start = fixed_top + old_middle - verified;
        // The fresh view scrolled down, so the verified rows are its top
        // middle rows; the rows below them are the new content to append.
        let new_start = fixed_top;
        let score = region_similarity(
            stale,
            old_start as usize,
            fresh,
            new_start as usize,
            width,
            verified as usize,
        );
        match best {
            Some(current) if score > current.score => {
                second = second.max(current.score);
                best = Some(Overlap {
                    skip,
                    verified,
                    score,
                });
            }
            Some(_) => second = second.max(score),
            None => {
                best = Some(Overlap {
                    skip,
                    verified,
                    score,
                })
            }
        }
    }
    let Some(best) = best else {
        return Err(StitchError::NoOverlap);
    };
    if best.score < MATCH_THRESHOLD {
        return Err(StitchError::NoOverlap);
    }
    if second >= MATCH_THRESHOLD && best.score - second < AMBIGUITY_MARGIN {
        return Err(StitchError::Ambiguous);
    }
    Ok(best)
}

impl Stitched {
    pub(crate) fn new(
        width: u32,
        height: u32,
        rgb: Vec<u8>,
        fixed_top: u32,
        fixed_bottom: u32,
    ) -> Result<Self, StitchError> {
        if invalid_dims(width, height) {
            return Err(StitchError::InvalidFrame);
        }
        if height > MAX_HEIGHT || u64::from(width) * u64::from(height) > MAX_PIXELS {
            return Err(StitchError::MemoryLimit);
        }
        if !fixed_fits(width, height, fixed_top, fixed_bottom) {
            return Err(StitchError::FixedTooLarge);
        }
        if u64::from(width) * u64::from(height) * 3 != rgb.len() as u64 {
            return Err(StitchError::InvalidFrame);
        }
        Ok(Self {
            width,
            height,
            rgb,
            fixed_top,
            fixed_bottom,
            frames: 1,
        })
    }

    pub(crate) fn append(
        &mut self,
        width: u32,
        height: u32,
        rgb: &[u8],
    ) -> Result<Overlap, StitchError> {
        let overlap = find_overlap(
            &self.rgb,
            self.width,
            self.height,
            rgb,
            width,
            height,
            self.fixed_top,
            self.fixed_bottom,
        )?;
        let new_height = self
            .height
            .checked_add(overlap.skip)
            .ok_or(StitchError::MemoryLimit)?;
        if let Some(error) = limit_error(width, new_height) {
            return Err(error);
        }
        let stride = self.width as usize * 3;
        let insert_at = (self.height - self.fixed_bottom) as usize * stride;
        // The rows added before the footer are the fresh middle rows below the
        // verified overlap: [fixed_top + verified, height - fixed_bottom).
        let insert_start = (self.fixed_top + overlap.verified) as usize * stride;
        let insert_end = insert_start + overlap.skip as usize * stride;
        let new_len = insert_at + (insert_end - insert_start) + (self.rgb.len() - insert_at);
        let mut out = Vec::new();
        out.try_reserve_exact(new_len)
            .map_err(|_| StitchError::MemoryLimit)?;
        out.extend_from_slice(&self.rgb[..insert_at]);
        out.extend_from_slice(&rgb[insert_start..insert_end]);
        out.extend_from_slice(&self.rgb[insert_at..]);
        self.rgb = out;
        self.height = new_height;
        self.frames += 1;
        Ok(overlap)
    }

    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    pub(crate) fn frames(&self) -> u32 {
        self.frames
    }

    pub(crate) fn fixed_top(&self) -> u32 {
        self.fixed_top
    }

    pub(crate) fn fixed_bottom(&self) -> u32 {
        self.fixed_bottom
    }

    pub(crate) fn into_image(self) -> (u32, u32, Vec<u8>) {
        (self.width, self.height, self.rgb)
    }

    #[cfg(test)]
    pub(crate) fn rgb(&self) -> &[u8] {
        &self.rgb
    }
}

/// Control panel placement: outside the selected pixels, inside the work area.
/// `None` means no side has enough room, so the caller must not start a session
/// that would cover the content the user needs to scroll.
pub(crate) fn panel_rect(
    selection: RECT,
    work: RECT,
    width: i32,
    height: i32,
    gap: i32,
) -> Option<RECT> {
    if width <= 0 || height <= 0 || work.right <= work.left || work.bottom <= work.top {
        return None;
    }
    let sel_w = (selection.right - selection.left).max(1);
    let centered_x = selection.left + (sel_w - width) / 2;
    let candidates = [
        RECT {
            left: centered_x,
            top: selection.top - gap - height,
            right: centered_x + width,
            bottom: selection.top - gap,
        },
        RECT {
            left: centered_x,
            top: selection.bottom + gap,
            right: centered_x + width,
            bottom: selection.bottom + gap + height,
        },
        RECT {
            left: selection.right + gap,
            top: selection.top,
            right: selection.right + gap + width,
            bottom: selection.top + height,
        },
        RECT {
            left: selection.left - gap - width,
            top: selection.top,
            right: selection.left - gap,
            bottom: selection.top + height,
        },
    ];
    for candidate in candidates {
        if candidate.left < work.left
            || candidate.top < work.top
            || candidate.right > work.right
            || candidate.bottom > work.bottom
        {
            continue;
        }
        let overlaps_selection = candidate.left < selection.right
            && candidate.right > selection.left
            && candidate.top < selection.bottom
            && candidate.bottom > selection.top;
        if !overlaps_selection {
            return Some(candidate);
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PanelLayout {
    pub status: RECT,
    pub top_label: RECT,
    pub top_edit: RECT,
    pub bottom_label: RECT,
    pub bottom_edit: RECT,
    pub capture: RECT,
    pub finish: RECT,
    pub cancel: RECT,
}

fn scale(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * i64::from(dpi.clamp(96, 768)) + 48) / 96) as i32
}

pub(crate) fn panel_layout(width: i32, height: i32, dpi: u32) -> PanelLayout {
    let margin = scale(8, dpi).max(2);
    let row = scale(30, dpi).max(16);
    let gap = scale(6, dpi).max(2);
    let fields_top = margin + row + gap;
    let buttons_top = fields_top + row + gap;
    let label_w = scale(64, dpi).max(20);
    let edit_w = scale(48, dpi).max(16);
    let top_label = RECT {
        left: margin,
        top: fields_top,
        right: margin + label_w,
        bottom: fields_top + row,
    };
    let top_edit = RECT {
        left: top_label.right + gap,
        top: fields_top,
        right: top_label.right + gap + edit_w,
        bottom: fields_top + row,
    };
    let bottom_label = RECT {
        left: top_edit.right + gap * 2,
        top: fields_top,
        right: top_edit.right + gap * 2 + label_w,
        bottom: fields_top + row,
    };
    let bottom_edit = RECT {
        left: bottom_label.right + gap,
        top: fields_top,
        right: bottom_label.right + gap + edit_w,
        bottom: fields_top + row,
    };
    let cancel = RECT {
        left: (width - margin - scale(72, dpi).max(24)).max(margin),
        top: buttons_top,
        right: width - margin,
        bottom: (buttons_top + row).min(height),
    };
    let finish = RECT {
        left: (cancel.left - gap - scale(72, dpi).max(24)).max(margin),
        top: buttons_top,
        right: cancel.left - gap,
        bottom: cancel.bottom,
    };
    let capture = RECT {
        left: margin,
        top: buttons_top,
        right: (margin + scale(96, dpi).max(32)).min(finish.left - gap),
        bottom: cancel.bottom,
    };
    PanelLayout {
        status: RECT {
            left: margin,
            top: margin,
            right: (width - margin).max(margin),
            bottom: margin + row,
        },
        top_label,
        top_edit,
        bottom_label,
        bottom_edit,
        capture,
        finish,
        cancel,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 64;

    /// Text-like pseudo-random pixels: every row is distinct, so a true shift
    /// scores perfectly while a one-pixel shift hardly matches.
    fn content_rows(count: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(count * W * 3);
        for y in 0..count {
            for x in 0..W {
                let mut hash = (x as u32)
                    .wrapping_mul(0x9E37_79B1)
                    .wrapping_add((y as u32).wrapping_mul(0x85EB_CA77));
                hash ^= hash >> 13;
                hash = hash.wrapping_mul(0xC2B2_AE35);
                hash ^= hash >> 16;
                out.extend_from_slice(&[hash as u8, (hash >> 8) as u8, (hash >> 16) as u8]);
            }
        }
        out
    }

    fn frame(content: &[u8], start: usize, rows: usize) -> Vec<u8> {
        content[start * W * 3..(start + rows) * W * 3].to_vec()
    }

    fn with_strips(content: &[u8], start: usize, rows: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&[7u8; 20 * W * 3]);
        out.extend_from_slice(&frame(content, start, rows));
        out.extend_from_slice(&[9u8; 24 * W * 3]);
        out
    }

    #[test]
    fn stitches_only_verified_new_rows_and_keeps_header_footer_once() {
        let content = content_rows(400);
        let first = with_strips(&content, 0, 200);
        let mut stitched =
            Stitched::new(W as u32, 244, first.clone(), 20, 24).unwrap();
        // Scrolled 40 px: the new view shows content rows 40..240.
        let second = with_strips(&content, 40, 200);
        let overlap = stitched.append(W as u32, 244, &second).unwrap();
        assert_eq!(overlap.skip, 40);
        assert_eq!(overlap.verified, 160);
        assert!(overlap.score >= MATCH_THRESHOLD);
        assert_eq!(stitched.height(), 284);
        assert_eq!(stitched.frames(), 2);

        let (width, height, rgb) = stitched.into_image();
        assert_eq!(width, W as u32);
        assert_eq!(height, 284);
        let expected = with_strips(&content, 0, 240);
        assert_eq!(rgb, expected, "only the fresh middle rows may be added");
    }

    #[test]
    fn rejects_a_frame_that_did_not_scroll() {
        let content = content_rows(400);
        let first = with_strips(&content, 0, 200);
        let error = find_overlap(&first, W as u32, 244, &first, W as u32, 244, 20, 24)
            .unwrap_err();
        assert_eq!(error, StitchError::NoOverlap);
    }

    #[test]
    fn rejects_unrelated_content() {
        let content = content_rows(400);
        let unrelated = content_rows(600);
        let a = with_strips(&content, 0, 200);
        let b = with_strips(&unrelated, 300, 200);
        assert_eq!(
            find_overlap(&a, W as u32, 244, &b, W as u32, 244, 20, 24).unwrap_err(),
            StitchError::NoOverlap
        );
    }

    #[test]
    fn rejects_repeating_content_as_ambiguous() {
        // Ten-row period: every shift by 10 matches, so no unique offset exists.
        let mut content = Vec::new();
        for y in 0..400 {
            let period = y % 10;
            for x in 0..W {
                let value = ((period * 53 + x * 7) % 251) as u8;
                content.extend_from_slice(&[value, value.wrapping_add(17), value.wrapping_add(99)]);
            }
        }
        let a = with_strips(&content, 0, 200);
        let b = with_strips(&content, 40, 200);
        assert_eq!(
            find_overlap(&a, W as u32, 244, &b, W as u32, 244, 0, 0).unwrap_err(),
            StitchError::Ambiguous
        );
    }

    #[test]
    fn rejects_changed_fixed_strips_and_oversized_strips() {
        let content = content_rows(400);
        let a = with_strips(&content, 0, 200);
        let mut b = with_strips(&content, 40, 200);
        // Change one row of the fixed header.
        for value in &mut b[..W * 3] {
            *value = 0;
        }
        assert_eq!(
            find_overlap(&a, W as u32, 244, &b, W as u32, 244, 20, 24).unwrap_err(),
            StitchError::FixedRegionChanged
        );
        assert_eq!(
            find_overlap(&a, W as u32, 244, &b, W as u32, 244, 230, 24).unwrap_err(),
            StitchError::FixedTooLarge
        );
    }

    #[test]
    fn validates_width_buffers_and_memory_limits() {
        let content = content_rows(400);
        let a = with_strips(&content, 0, 200);
        assert_eq!(
            find_overlap(&a, W as u32, 244, &a, 32, 244, 0, 0).unwrap_err(),
            StitchError::WidthMismatch
        );
        assert_eq!(
            find_overlap(&a, W as u32, 244, &a[..10], W as u32, 244, 0, 0).unwrap_err(),
            StitchError::InvalidFrame
        );
        assert_eq!(limit_error(4000, 4001).unwrap(), StitchError::MemoryLimit);
        assert_eq!(limit_error(64, MAX_HEIGHT + 1).unwrap(), StitchError::MemoryLimit);
        assert_eq!(Stitched::new(64, MAX_HEIGHT + 1, Vec::new(), 0, 0).unwrap_err(), StitchError::MemoryLimit);
        assert_eq!(Stitched::new(4000, 4001, Vec::new(), 0, 0).unwrap_err(), StitchError::MemoryLimit);
        assert_eq!(Stitched::new(64, 100, vec![0; 64 * 100 * 3], 0, 0).is_ok(), true);
    }

    #[test]
    fn failed_append_preserves_the_verified_image() {
        let content = content_rows(400);
        let first = with_strips(&content, 0, 200);
        let mut stitched = Stitched::new(W as u32, 244, first.clone(), 20, 24).unwrap();
        let unrelated = with_strips(&content_rows(600), 300, 200);
        assert!(stitched
            .append(W as u32, 244, &unrelated)
            .is_err());
        assert_eq!(stitched.height(), 244);
        assert_eq!(stitched.frames(), 1);
        assert_eq!(stitched.rgb(), first.as_slice());
        // A later verified frame still appends normally.
        let second = with_strips(&content, 40, 200);
        stitched.append(W as u32, 244, &second).unwrap();
        assert_eq!(stitched.height(), 284);
        assert_eq!(stitched.frames(), 2);
    }

    #[test]
    fn panel_stays_outside_the_selection_and_inside_the_work_area() {
        let work = RECT {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        for selection in [
            RECT {
                left: -1800,
                top: 100,
                right: -600,
                bottom: 700,
            },
            RECT {
                left: -1900,
                top: -190,
                right: -500,
                bottom: 300,
            },
        ] {
            let panel = panel_rect(selection, work, 660, 118, 8).unwrap();
            assert!(panel.left >= work.left && panel.right <= work.right);
            assert!(panel.top >= work.top && panel.bottom <= work.bottom);
            assert!(
                panel.left >= selection.right
                    || panel.right <= selection.left
                    || panel.top >= selection.bottom
                    || panel.bottom <= selection.top
            );
        }
        // A selection that leaves no room on any side must not start a session.
        let full = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        assert!(panel_rect(full, full, 660, 118, 8).is_none());
    }

    #[test]
    fn panel_controls_are_inside_the_panel_at_each_dpi() {
        for dpi in [96, 120, 144, 192] {
            let width = scale(660, dpi);
            let height = scale(118, dpi);
            let layout = panel_layout(width, height, dpi);
            for rect in [
                layout.status,
                layout.top_label,
                layout.top_edit,
                layout.bottom_label,
                layout.bottom_edit,
                layout.capture,
                layout.finish,
                layout.cancel,
            ] {
                assert!(rect.left >= 0 && rect.right <= width, "dpi {dpi}: {rect:?}");
                assert!(rect.top >= 0 && rect.bottom <= height, "dpi {dpi}: {rect:?}");
                assert!(rect.left < rect.right && rect.top < rect.bottom);
            }
            assert!(layout.capture.right <= layout.finish.left);
            assert!(layout.finish.right <= layout.cancel.left);
        }
    }
}
