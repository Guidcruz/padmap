//! Procedural PadMap logo (amber tile with a controller), rendered to RGBA at any size.
//! Used for the tray icon (normal and paused) and, at build time, for the .ico resources.
//! Shapes are signed distance functions sampled 4×4 per pixel for smooth edges.

const AMBER: [f32; 3] = [0xf5 as f32, 0xa5 as f32, 0x24 as f32];
const GREY: [f32; 3] = [0x6b as f32, 0x71 as f32, 0x7a as f32];
const DARK: [f32; 3] = [0x1a as f32, 0x12 as f32, 0x04 as f32];
const WHITE: [f32; 3] = [0xe8 as f32, 0xea as f32, 0xed as f32];

/// Signed distance to a rounded box centred at (cx, cy) with half sizes (hx, hy).
fn rounded_box(x: f32, y: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (x - cx).abs() - (hx - r);
    let qy = (y - cy).abs() - (hy - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn circle(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r
}

/// Colour of the logo at normalised coordinates (0..1), or None when transparent.
fn sample(x: f32, y: f32, paused: bool) -> Option<[f32; 3]> {
    // Tile.
    if rounded_box(x, y, 0.5, 0.5, 0.5, 0.5, 0.22) > 0.0 {
        return None;
    }
    // Pause badge (bottom-right) when paused.
    if paused && circle(x, y, 0.76, 0.76, 0.24) <= 0.0 {
        let bar = |cx: f32| rounded_box(x, y, cx, 0.76, 0.035, 0.11, 0.02) <= 0.0;
        return Some(if bar(0.715) || bar(0.805) { DARK } else { WHITE });
    }
    let tile = if paused { GREY } else { AMBER };
    // Controller body: wide rounded box plus two grips.
    let body = rounded_box(x, y, 0.5, 0.47, 0.33, 0.15, 0.13)
        .min(circle(x, y, 0.27, 0.6, 0.11))
        .min(circle(x, y, 0.73, 0.6, 0.11));
    if body > 0.0 {
        return Some(tile);
    }
    // Cut-outs in tile colour: d-pad cross on the left, two buttons on the right.
    let dpad = rounded_box(x, y, 0.33, 0.47, 0.085, 0.025, 0.01).min(rounded_box(x, y, 0.33, 0.47, 0.025, 0.085, 0.01));
    let buttons = circle(x, y, 0.63, 0.44, 0.035).min(circle(x, y, 0.71, 0.51, 0.035));
    if dpad <= 0.0 || buttons <= 0.0 {
        return Some(tile);
    }
    Some(DARK)
}

/// RGBA pixels (row-major, straight alpha) of a `size`×`size` logo.
pub fn render(size: u32, paused: bool) -> Vec<u8> {
    const SS: u32 = 4;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) / size as f32;
                    if let Some(c) = sample(x, y, paused) {
                        r += c[0];
                        g += c[1];
                        b += c[2];
                        a += 1.0;
                    }
                }
            }
            let n = (SS * SS) as f32;
            if a > 0.0 {
                out.extend_from_slice(&[(r / a) as u8, (g / a) as u8, (b / a) as u8, (a / n * 255.0).round() as u8]);
            } else {
                out.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_are_transparent_and_centre_is_opaque() {
        let px = render(32, false);
        assert_eq!(px.len(), 32 * 32 * 4);
        assert_eq!(px[3], 0, "top-left corner transparent");
        let centre = ((16 * 32 + 16) * 4) as usize;
        assert_eq!(px[centre + 3], 255);
    }

    #[test]
    fn paused_variant_differs() {
        assert_ne!(render(32, false), render(32, true));
    }
}
