pub mod dx12_tex;
pub mod hdr;

/// Sets the HDR paper-white luminance (in nits) consumed by the patched `hudhook`
/// DX12 HDR10 ST.2084 PQ and scRGB pixel shaders.
pub fn set_hdr_paper_white_nits(nits: f32) {
    hudhook::set_hdr_paper_white_nits(nits);
}

/// Returns the current HDR paper-white luminance (in nits).
pub fn hdr_paper_white_nits() -> f32 {
    hudhook::hdr_paper_white_nits()
}

/// Suppresses or restores host-game Win32 `SetCursorPos` / non-null `ClipCursor` calls
/// via `vendor/hudhook` so standalone overlay mode (`Ctrl+'`) gets a free draggable cursor.
pub fn set_cursor_unlocked(unlocked: bool) {
    hudhook::set_cursor_unlocked(unlocked);
}

/// Returns `true` when Win32 cursor re-centering and clipping are suppressed.
pub fn is_cursor_unlocked() -> bool {
    hudhook::is_cursor_unlocked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hdr_paper_white_nits_atomic_bridge() {
        let prev = hdr_paper_white_nits();
        set_hdr_paper_white_nits(250.0);
        assert!((hdr_paper_white_nits() - 250.0).abs() < 1e-4);

        set_hdr_paper_white_nits(f32::NAN);
        assert!((hdr_paper_white_nits() - 200.0).abs() < 1e-4);

        set_hdr_paper_white_nits(prev);
    }

    #[test]
    fn test_cursor_unlocked_atomic_bridge() {
        let prev = is_cursor_unlocked();
        set_cursor_unlocked(false);
        assert!(!is_cursor_unlocked());

        set_cursor_unlocked(true);
        assert!(is_cursor_unlocked());

        set_cursor_unlocked(false);
        assert!(!is_cursor_unlocked());

        set_cursor_unlocked(prev);
    }
}
