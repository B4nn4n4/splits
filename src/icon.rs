use std::str::FromStr;

use crate::protocol::KeyboardState;

pub const ICON_SIZE: i32 = 32;

// ARGB32 colors (alpha, red, green, blue)
const COLOR_FG: [u8; 4] = [255, 234, 238, 246];
const COLOR_DIM: [u8; 4] = [115, 168, 178, 194];
const COLOR_GREEN: [u8; 4] = [255, 110, 231, 148];
const COLOR_GREEN_DIM: [u8; 4] = [105, 110, 231, 148];
const COLOR_TURQUOISE: [u8; 4] = [255, 45, 212, 191];
const COLOR_TURQUOISE_DIM: [u8; 4] = [105, 45, 212, 191];
const COLOR_RED: [u8; 4] = [255, 240, 96, 96];
const COLOR_AMBER: [u8; 4] = [255, 245, 185, 76];

/// Colors for the states that carry no warning or charging meaning.
/// Status colors (green, turquoise, red, amber) are fixed and not part of the palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconPalette {
    normal: [u8; 4],
    offline: [u8; 4],
}

impl Default for IconPalette {
    fn default() -> Self {
        Self {
            normal: COLOR_FG,
            offline: COLOR_DIM,
        }
    }
}

/// Parse `#rrggbb` as the normal color. Offline halves use the same color at the
/// default offline opacity.
impl FromStr for IconPalette {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let hex = s
            .strip_prefix('#')
            .filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| "expected a color in #rrggbb format, e.g. #c0caf5".to_string())?;
        let rgb = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
        let [_, r, g, b] = rgb.to_be_bytes();
        Ok(Self {
            normal: [255, r, g, b],
            offline: [COLOR_DIM[0], r, g, b],
        })
    }
}

fn half_color(
    level: Option<u8>,
    charging: Option<bool>,
    power_source: Option<&str>,
    low_threshold: u8,
    pulse_on: bool,
    normal: [u8; 4],
) -> [u8; 4] {
    if charging == Some(true) {
        if power_source == Some("Qi") {
            if pulse_on { COLOR_TURQUOISE } else { COLOR_TURQUOISE_DIM }
        } else if pulse_on {
            COLOR_GREEN
        } else {
            COLOR_GREEN_DIM
        }
    } else if level.is_some_and(|l| l <= low_threshold) {
        COLOR_RED
    } else {
        normal
    }
}

/// Signed distance to a rounded rectangle in normalized [0..1] half-local coordinates.
fn sd_rbox(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = ((x1 - x0) * 0.5 - r).max(0.0);
    let hy = ((y1 - y0) * 0.5 - r).max(0.0);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

/// Rotate point (px, py) around pivot (cx, cy) by angle (radians).
fn rotate(px: f32, py: f32, cx: f32, cy: f32, angle: f32) -> (f32, f32) {
    let dx = px - cx;
    let dy = py - cy;
    let (s, c) = angle.sin_cos();
    (cx + dx * c - dy * s, cy + dx * s + dy * c)
}

/// Evaluate whether a point (nx, ny) in [0..1] x [0..1] falls inside one ergonomic split half
/// (with staggered columnar silhouette, thumb cluster wing, and punched keycap cutouts).
/// `right = false` draws the left half; `right = true` mirrors horizontally around x = 0.5.
fn sample_split_half(nx: f32, ny: f32, right: bool) -> bool {
    let x = if right { 1.0 - nx } else { nx };
    let y = ny;

    // Tilt left half slightly counter-clockwise (right half mirrors clockwise) like a real split ergo board.
    let (rx, ry) = rotate(x, y, 0.25, 0.52, -0.15);

    // Main staggered body + inner thumb cluster wing (smooth union via min SDF).
    let d_outer_cols = sd_rbox(rx, ry, 0.05, 0.30, 0.23, 0.67, 0.045);
    let d_inner_cols = sd_rbox(rx, ry, 0.16, 0.23, 0.43, 0.64, 0.045);
    let d_thumb = sd_rbox(rx, ry, 0.27, 0.54, 0.45, 0.77, 0.048);

    let d_body = d_outer_cols.min(d_inner_cols).min(d_thumb);
    if d_body > 0.0 {
        return false;
    }

    // Punch crisp keycap cutouts (3 rows x 3 main columns + 2 thumb keys) so it reads unmistakably as a keyboard.
    let key_w = 0.068;
    let key_h = 0.068;
    let key_r = 0.014;

    // Column x centers and slight ergonomic vertical stagger
    let cols = [(0.115, 0.055), (0.215, 0.0), (0.315, 0.015)];
    let rows = [0.325, 0.430, 0.535];

    for (cx, stagger) in cols {
        for &ry_base in &rows {
            let cy = ry_base + stagger;
            let d_key = sd_rbox(
                rx,
                ry,
                cx - key_w * 0.5,
                cy - key_h * 0.5,
                cx + key_w * 0.5,
                cy + key_h * 0.5,
                key_r,
            );
            if d_key < 0.0 {
                return false;
            }
        }
    }

    // Two thumb cluster key cutouts
    for (tx, ty) in [(0.325, 0.665), (0.405, 0.690)] {
        let d_tkey = sd_rbox(
            rx,
            ry,
            tx - 0.030,
            ty - 0.034,
            tx + 0.030,
            ty + 0.034,
            0.012,
        );
        if d_tkey < 0.0 {
            return false;
        }
    }

    true
}

fn blend_pixel(buf: &mut [u8], idx: usize, color: [u8; 4], coverage: f32) {
    let cov = coverage.clamp(0.0, 1.0);
    if cov <= 0.001 {
        return;
    }
    let sa = (color[0] as f32 / 255.0) * cov;
    let da = buf[idx] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0001 {
        return;
    }
    let blend = |sc: u8, dc: u8| -> u8 {
        let s = sc as f32 / 255.0;
        let d = dc as f32 / 255.0;
        let out = (s * sa + d * da * (1.0 - sa)) / out_a;
        (out.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    buf[idx] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    buf[idx + 1] = blend(color[1], buf[idx + 1]);
    buf[idx + 2] = blend(color[2], buf[idx + 2]);
    buf[idx + 3] = blend(color[3], buf[idx + 3]);
}

/// Render an anti-aliased (4x4 supersampled) split-ergo keyboard icon in ARGB32.
/// Battery state is encoded purely via each half's color (no vertical bars):
/// normal = palette color (default white), USB charging = flashing green, Qi charging = flashing turquoise,
/// low = red, charger locked = amber, offline = dim.
pub fn render_tray_icon(
    state: &KeyboardState,
    size: i32,
    pulse_on: bool,
    palette: &IconPalette,
) -> (i32, i32, Vec<u8>) {
    let mut buf = vec![0u8; (size * size * 4) as usize];

    let (color_l, color_r) = if !state.connected {
        (palette.offline, palette.offline)
    } else if state.charger.is_locked {
        (COLOR_AMBER, COLOR_AMBER)
    } else {
        let l = if state.left.available {
            half_color(
                state.left.level,
                state.left.charging,
                state.left.power_source.as_deref(),
                state.low_battery_threshold,
                pulse_on,
                palette.normal,
            )
        } else {
            palette.offline
        };
        let r = if state.right.available {
            half_color(
                state.right.level,
                state.right.charging,
                state.right.power_source.as_deref(),
                state.low_battery_threshold,
                pulse_on,
                palette.normal,
            )
        } else {
            palette.offline
        };
        (l, r)
    };

    const SS: i32 = 4;
    let inv_total = 1.0 / (SS * SS) as f32;
    let denom = (size * SS) as f32;

    for y in 0..size {
        for x in 0..size {
            let mut hits_l = 0;
            let mut hits_r = 0;
            for sy in 0..SS {
                let ny = (y * SS + sy) as f32 / denom + 0.5 / denom;
                for sx in 0..SS {
                    let nx = (x * SS + sx) as f32 / denom + 0.5 / denom;
                    if sample_split_half(nx, ny, false) {
                        hits_l += 1;
                    }
                    if sample_split_half(nx, ny, true) {
                        hits_r += 1;
                    }
                }
            }
            let idx = ((y * size + x) * 4) as usize;
            if hits_l > 0 {
                blend_pixel(&mut buf, idx, color_l, hits_l as f32 * inv_total);
            }
            if hits_r > 0 {
                blend_pixel(&mut buf, idx, color_r, hits_r as f32 * inv_total);
            }
        }
    }

    (size, size, buf)
}

/// Convert ARGB32 icon buffer into RGBA8888 (for GTK4 GdkMemoryTexture).
/// Always uses the default palette: the popover header sits on its own fixed dark card,
/// so the tray color chosen to match a bar does not apply there.
pub fn render_rgba_icon(state: &KeyboardState, size: i32) -> (i32, i32, Vec<u8>) {
    let (w, h, argb) = render_tray_icon(state, size, true, &IconPalette::default());
    let mut rgba = vec![0u8; argb.len()];
    for i in (0..argb.len()).step_by(4) {
        rgba[i] = argb[i + 1];     // R
        rgba[i + 1] = argb[i + 2]; // G
        rgba[i + 2] = argb[i + 3]; // B
        rgba[i + 3] = argb[i];     // A
    }
    (w, h, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_dimensions_and_nonzero_pixels() {
        let (w, h, data) = render_tray_icon(&KeyboardState::default(), ICON_SIZE, true, &IconPalette::default());
        assert_eq!((w, h), (32, 32));
        assert_eq!(data.len(), 32 * 32 * 4);
        assert!(data.iter().any(|&b| b != 0));
    }

    fn online() -> KeyboardState {
        let mut st = KeyboardState {
            connected: true,
            low_battery_threshold: 20,
            ..Default::default()
        };
        for half in [&mut st.left, &mut st.right] {
            half.available = true;
            half.level = Some(80);
        }
        st
    }

    /// Color of the most opaque pixel in the left and right image halves.
    fn solid_colors(st: &KeyboardState, pulse: bool, palette: &IconPalette) -> [[u8; 4]; 2] {
        let (w, _, data) = render_tray_icon(st, ICON_SIZE, pulse, palette);
        let mut best = [[0u8; 4]; 2];
        for (i, px) in data.chunks_exact(4).enumerate() {
            let side = usize::from(i as i32 % w >= w / 2);
            if px[0] > best[side][0] {
                best[side] = px.try_into().unwrap();
            }
        }
        best
    }

    #[test]
    fn popover_preserves_tray_pixels_in_rgba_order() {
        let mut st = online();
        st.left.charging = Some(true);
        st.right.available = false;
        let (_, _, argb) = render_tray_icon(&st, 36, true, &IconPalette::default());
        let (w, h, rgba) = render_rgba_icon(&st, 36);
        assert_eq!((w, h, rgba.len()), (36, 36, 36 * 36 * 4));
        for (&[a, r, g, b], dst) in argb.as_chunks::<4>().0.iter().zip(rgba.as_chunks::<4>().0) {
            assert_eq!(*dst, [r, g, b, a]);
        }
    }

    #[test]
    fn parses_hex_colors() {
        let p: IconPalette = "#c0CAf5".parse().unwrap();
        assert_eq!(p.normal, [255, 0xc0, 0xca, 0xf5]);
        assert_eq!(p.offline, [115, 0xc0, 0xca, 0xf5]);
        for bad in [
            "", "#", "c0caf5", "#fff", "#c0caf", "#c0caf5ff", "#gggggg", "#+0caf5", " #c0caf5",
            "#c0caf5\n", "white", "#ééé",
        ] {
            let err = bad.parse::<IconPalette>().unwrap_err();
            assert!(err.contains("#rrggbb"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn default_palette_keeps_original_colors() {
        let p = IconPalette::default();
        assert_eq!(solid_colors(&online(), true, &p), [[255, 234, 238, 246]; 2]);
        assert_eq!(
            solid_colors(&KeyboardState::default(), true, &p),
            [[115, 168, 178, 194]; 2]
        );
    }

    #[test]
    fn custom_color_applies_to_normal_and_offline_halves() {
        let p: IconPalette = "#c0caf5".parse().unwrap();
        let normal = [255, 0xc0, 0xca, 0xf5];
        let offline = [115, 0xc0, 0xca, 0xf5];
        let mut st = online();
        assert_eq!(solid_colors(&st, true, &p), [normal; 2]);
        st.right.available = false;
        assert_eq!(solid_colors(&st, true, &p), [normal, offline]);
        st.connected = false;
        assert_eq!(solid_colors(&st, true, &p), [offline; 2]);
    }

    #[test]
    fn custom_color_leaves_status_colors_unchanged() {
        let custom: IconPalette = "#c0caf5".parse().unwrap();

        let mut usb = online();
        usb.left.charging = Some(true);
        usb.right.charging = Some(true);
        let mut qi = usb.clone();
        qi.left.power_source = Some("Qi".to_string());
        qi.right.power_source = Some("Qi".to_string());
        let mut low = online();
        low.left.level = Some(20);
        low.right.level = Some(5);
        let mut locked = online();
        locked.charger.is_locked = true;

        for (st, pulse, want) in [
            (&usb, true, [255, 110, 231, 148]),
            (&usb, false, [105, 110, 231, 148]),
            (&qi, true, [255, 45, 212, 191]),
            (&qi, false, [105, 45, 212, 191]),
            (&low, true, [255, 240, 96, 96]),
            (&locked, true, [255, 245, 185, 76]),
        ] {
            assert_eq!(solid_colors(st, pulse, &custom), [want; 2]);
            assert_eq!(
                render_tray_icon(st, ICON_SIZE, pulse, &custom),
                render_tray_icon(st, ICON_SIZE, pulse, &IconPalette::default())
            );
        }
    }
}
