//! Pure-Rust reference color-space classification and SDR / HDR10 ST.2084 PQ / scRGB
//! math mirroring the patched `vendor/hudhook` DX12 pixel shader.

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_TYPE,
};

/// Output color-space mode passed via 32-bit root constant to the DX12 ImGui pixel shader.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputColorSpace {
    SdrP709 = 0,
    Hdr10PqP2020 = 1,
    ScRgbLinearP709 = 2,
}

/// Maps a raw Win32 `DXGI_COLOR_SPACE_TYPE` integer to [`OutputColorSpace`].
pub fn classify_dxgi_color_space(dxgi_color_space: i32) -> OutputColorSpace {
    let cs = DXGI_COLOR_SPACE_TYPE(dxgi_color_space);
    if cs == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
        OutputColorSpace::Hdr10PqP2020
    } else if cs == DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709 {
        OutputColorSpace::ScRgbLinearP709
    } else {
        OutputColorSpace::SdrP709
    }
}

/// Exact IEC 61966-2-1 sRGB electro-optical transfer function (sRGB -> linear light).
#[inline]
pub fn srgb_to_linear_channel(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact row-normalized ITU-R BT.709 -> BT.2020 linear RGB gamut conversion matrix
/// (preserves D65 neutral grey with row sums strictly equal to `1.0`).
#[inline]
pub fn rec709_to_rec2020(rgb: [f32; 3]) -> [f32; 3] {
    [
        0.6274039 * rgb[0] + 0.3292830 * rgb[1] + 0.0433131 * rgb[2],
        0.0690973 * rgb[0] + 0.9195404 * rgb[1] + 0.0113623 * rgb[2],
        0.0163914 * rgb[0] + 0.0880133 * rgb[1] + 0.8955953 * rgb[2],
    ]
}

/// Exact SMPTE ST.2084 Perceptual Quantizer (PQ) OETF for normalized luminance `y = nits / 10000.0`.
#[inline]
pub fn linear_to_st2084_pq(y: f32) -> f32 {
    let clamped = y.clamp(0.0, 1.0);
    if clamped <= 0.0 {
        return 0.0;
    }

    const M1: f64 = 2610.0 / 16384.0;
    const M2: f64 = (2523.0 / 4096.0) * 128.0;
    const C1: f64 = 3424.0 / 4096.0;
    const C2: f64 = (2413.0 / 4096.0) * 32.0;
    const C3: f64 = (2392.0 / 4096.0) * 32.0;

    let ym = (clamped as f64).powf(M1);
    let num = C1 + C2 * ym;
    let den = 1.0 + C3 * ym;
    (num / den).powf(M2) as f32
}

/// Converts straight sRGB `[0..1]` color to HDR10 ST.2084 PQ Rec.2020 at `paper_white_nits`.
pub fn srgb_to_pq_rec2020(srgb: [f32; 3], paper_white_nits: f32) -> [f32; 3] {
    let lin709 = [
        srgb_to_linear_channel(srgb[0]),
        srgb_to_linear_channel(srgb[1]),
        srgb_to_linear_channel(srgb[2]),
    ];
    let lin2020 = rec709_to_rec2020(lin709);
    let scale = paper_white_nits.max(0.0) / 10_000.0;
    [
        linear_to_st2084_pq(lin2020[0] * scale),
        linear_to_st2084_pq(lin2020[1] * scale),
        linear_to_st2084_pq(lin2020[2] * scale),
    ]
}

/// Converts straight sRGB `[0..1]` color to scRGB linear Rec.709 (`1.0 == 80 nits`).
pub fn srgb_to_scrgb_rec709(srgb: [f32; 3], paper_white_nits: f32) -> [f32; 3] {
    let scale = paper_white_nits.max(0.0) / 80.0;
    [
        srgb_to_linear_channel(srgb[0]) * scale,
        srgb_to_linear_channel(srgb[1]) * scale,
        srgb_to_linear_channel(srgb[2]) * scale,
    ]
}

/// Premultiplies RGB channels by clamped alpha (`(rgb * a, a)`) for `ONE / INV_SRC_ALPHA` blending.
#[inline]
pub fn premultiply_alpha_rgba(rgba: [f32; 4]) -> [f32; 4] {
    let a = rgba[3].clamp(0.0, 1.0);
    [rgba[0] * a, rgba[1] * a, rgba[2] * a, a]
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;

    #[test]
    fn test_hdr10_pq_rec2020_reference_points() {
        // Pure black must map cleanly to exact zero.
        let black = srgb_to_pq_rec2020([0.0, 0.0, 0.0], 200.0);
        assert_eq!(black, [0.0, 0.0, 0.0]);

        // Exact SMPTE ST.2084 reference points:
        // - 200 nits (0.02 normalized) -> 0.5791333
        // - 203 nits (ITU-R BT.2408 reference white) -> 0.5806889 (~0.5807)
        let white_200 = srgb_to_pq_rec2020([1.0, 1.0, 1.0], 200.0);
        for ch in white_200 {
            assert!(
                (ch - 0.57913).abs() < 1e-3,
                "expected ~0.57913 for 200 nit white, got {ch}"
            );
        }

        let white_203 = srgb_to_pq_rec2020([1.0, 1.0, 1.0], 203.0);
        for ch in white_203 {
            assert!(
                (ch - 0.58069).abs() < 1e-3,
                "expected ~0.58069 for 203 nit BT.2408 reference white, got {ch}"
            );
        }

        // Neutral grey must stay strictly neutral through Rec.709 -> Rec.2020 matrix.
        let grey = srgb_to_pq_rec2020([0.5, 0.5, 0.5], 200.0);
        assert!((grey[0] - grey[1]).abs() < 1e-4, "grey R-G drift: {grey:?}");
        assert!((grey[1] - grey[2]).abs() < 1e-4, "grey G-B drift: {grey:?}");
        assert!(grey[0] > 0.0 && grey[0] < white_200[0]);

        // 10000 nit peak white maps to ~1.0.
        let peak = srgb_to_pq_rec2020([1.0, 1.0, 1.0], 10_000.0);
        for ch in peak {
            assert!(
                (ch - 1.0).abs() < 1e-4,
                "expected ~1.0 for 10000 nit peak, got {ch}"
            );
        }
    }

    #[test]
    fn test_scrgb_and_dxgi_colorspace_classification() {
        assert_eq!(
            classify_dxgi_color_space(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0),
            OutputColorSpace::Hdr10PqP2020
        );
        assert_eq!(
            classify_dxgi_color_space(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709.0),
            OutputColorSpace::ScRgbLinearP709
        );
        assert_eq!(
            classify_dxgi_color_space(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709.0),
            OutputColorSpace::SdrP709
        );
        assert_eq!(classify_dxgi_color_space(-1), OutputColorSpace::SdrP709);

        // 200 nits / 80 nits = 2.5 linear scRGB.
        let scrgb_white = srgb_to_scrgb_rec709([1.0, 1.0, 1.0], 200.0);
        for ch in scrgb_white {
            assert!((ch - 2.5).abs() < 1e-5, "expected 2.5 scRGB, got {ch}");
        }
        assert_eq!(srgb_to_scrgb_rec709([0.0, 0.0, 0.0], 200.0), [0.0, 0.0, 0.0]);
    }

    #[test]
    fn test_premultiplied_alpha_bounds() {
        assert_eq!(
            premultiply_alpha_rgba([0.8, 0.6, 0.4, 0.0]),
            [0.0, 0.0, 0.0, 0.0]
        );

        let half = premultiply_alpha_rgba([0.8, 0.4, 0.2, 0.5]);
        assert!((half[0] - 0.4).abs() < 1e-6);
        assert!((half[1] - 0.2).abs() < 1e-6);
        assert!((half[2] - 0.1).abs() < 1e-6);
        assert!((half[3] - 0.5).abs() < 1e-6);

        let opaque = premultiply_alpha_rgba([0.3, 0.5, 0.7, 1.0]);
        assert_eq!(opaque, [0.3, 0.5, 0.7, 1.0]);

        // Clamping out-of-range alpha values.
        assert_eq!(
            premultiply_alpha_rgba([0.5, 0.5, 0.5, -0.5]),
            [0.0, 0.0, 0.0, 0.0]
        );
        assert_eq!(
            premultiply_alpha_rgba([0.5, 0.5, 0.5, 2.0]),
            [0.5, 0.5, 0.5, 1.0]
        );
    }
}
