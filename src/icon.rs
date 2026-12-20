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

fn half_color(
    level: Option<u8>,
    charging: Option<bool>,
    power_source: Option<&str>,
    low_threshold: u8,
    pulse_on: bool,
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
        COLOR_FG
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
/// normal = white, USB charging = flashing green, Qi charging = flashing turquoise,
/// low = red, charger locked = amber, offline = dim.
pub fn render_tray_icon(state: &KeyboardState, size: i32, pulse_on: bool) -> (i32, i32, Vec<u8>) {
    let mut buf = vec![0u8; (size * size * 4) as usize];

    let (color_l, color_r) = if !state.connected {
        (COLOR_DIM, COLOR_DIM)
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
            )
        } else {
            COLOR_DIM
        };
        let r = if state.right.available {
            half_color(
                state.right.level,
                state.right.charging,
                state.right.power_source.as_deref(),
                state.low_battery_threshold,
                pulse_on,
            )
        } else {
            COLOR_DIM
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
pub fn render_rgba_icon(state: &KeyboardState, size: i32) -> (i32, i32, Vec<u8>) {
    let (w, h, argb) = render_tray_icon(state, size, true);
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
        let (w, h, data) = render_tray_icon(&KeyboardState::default(), ICON_SIZE, true);
        assert_eq!((w, h), (32, 32));
        assert_eq!(data.len(), 32 * 32 * 4);
        assert!(data.iter().any(|&b| b != 0));
    }
}
