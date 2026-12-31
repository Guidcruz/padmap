//! Regenerates `assets/icon.ico` and `assets/icon-paused.ico` from the procedural logo
//! (src/icon.rs). Run: `cargo run --example gen_icons`
use std::io::Write;

/// The app icon covers everything up to Explorer's large views; the paused variant is only
/// used by the tray icon.
const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];
const TRAY_SIZES: [u32; 4] = [16, 24, 32, 48];

/// One ICO image as an uncompressed 32-bit DIB (BGRA + AND mask), no external encoder needed.
fn dib(size: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // BITMAPINFOHEADER (height doubled: XOR bitmap + AND mask).
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);
    // Pixels bottom-up, BGRA.
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            out.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    // AND mask: rows padded to 32 bits; all zero (alpha channel is used instead).
    let row = size.div_ceil(32) * 4;
    out.extend(std::iter::repeat_n(0u8, (row * size) as usize));
    out
}

fn ico(paused: bool) -> Vec<u8> {
    let sizes: &[u32] = if paused { &TRAY_SIZES } else { &SIZES };
    let images: Vec<(u32, Vec<u8>)> = sizes.iter().map(|&s| (s, dib(s, &padmap::icon::render(s, paused)))).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (s, data) in &images {
        let dim = if *s >= 256 { 0 } else { *s as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in images {
        out.extend_from_slice(&data);
    }
    out
}

fn main() -> std::io::Result<()> {
    std::fs::create_dir_all("assets")?;
    for (name, paused) in [("assets/icon.ico", false), ("assets/icon-paused.ico", true)] {
        std::fs::File::create(name)?.write_all(&ico(paused))?;
        println!("wrote {name}");
    }
    Ok(())
}
