// Compiles ui/main.slint into Rust at build time. The UI ships as
// native code inside the binary: no web view, no runtime markup.
// Lucide is registered as a Slint library so icons are real SVGs
// from a maintained icon set, not text glyphs or hand-drawn boxes.
//
// The app icon is drawn here from the five-bar mark instead of
// committed as binary files: the mark stays one formula, the
// repository stays reviewable text, and every Windows build
// embeds a fresh .ico at the standard sizes.
use std::{collections::HashMap, path::PathBuf};

/// One pixel of the mark at normalized coordinates: a dark
/// rounded tile with five bars, teal in the middle, faint at the
/// edges. Returns RGBA. The tray icon in ui.rs draws the same
/// formula at runtime.
#[cfg(windows)]
fn mark_pixel(x: f32, y: f32) -> [u8; 4] {
    let radius = 0.22;
    let dx = (x - 0.5).abs() - (0.5 - radius);
    let dy = (y - 0.5).abs() - (0.5 - radius);
    let outside = dx.max(dy).max((dx * dx + dy * dy).sqrt() - radius);
    if outside > 0.0 {
        return [0, 0, 0, 0];
    }
    let heights = [0.22f32, 0.62, 1.0, 0.62, 0.22];
    let colors = [
        [94, 234, 212],
        [45, 212, 191],
        [20, 184, 166],
        [45, 212, 191],
        [94, 234, 212],
    ];
    let bar_w = 0.085;
    let gap = 0.055;
    let group = bar_w * 5.0 + gap * 4.0;
    let start = 0.5 - group / 2.0;
    for (i, height) in heights.iter().enumerate() {
        let bx = start + i as f32 * (bar_w + gap);
        let half = height * 0.30;
        if x >= bx && x <= bx + bar_w && (y - 0.5).abs() <= half {
            let [r, g, b] = colors[i];
            return [r, g, b, 255];
        }
    }
    [13, 18, 19, 255]
}

/// Writes a multi-size .ico (BMP entries, no compression) so
/// Explorer, the taskbar and Alt-Tab each pick a crisp size.
#[cfg(windows)]
fn write_ico(path: &std::path::Path) {
    let sizes = [16u32, 24, 32, 48, 64, 128, 256];
    let mut images: Vec<Vec<u8>> = Vec::new();
    for size in sizes {
        let mut image = Vec::new();
        // BITMAPINFOHEADER; height counts XOR plus AND masks.
        image.extend_from_slice(&40u32.to_le_bytes());
        image.extend_from_slice(&(size as i32).to_le_bytes());
        image.extend_from_slice(&((size * 2) as i32).to_le_bytes());
        image.extend_from_slice(&1u16.to_le_bytes());
        image.extend_from_slice(&32u16.to_le_bytes());
        image.extend_from_slice(&[0u8; 24]);
        // BGRA rows, bottom up, supersampled 2x2 for smooth edges.
        for row in (0..size).rev() {
            for col in 0..size {
                let mut acc = [0u32; 4];
                for sy in 0..2 {
                    for sx in 0..2 {
                        let x = (col * 2 + sx) as f32 / (size * 2) as f32;
                        let y = (row * 2 + sy) as f32 / (size * 2) as f32;
                        let px = mark_pixel(x, y);
                        for c in 0..4 {
                            acc[c] += px[c] as u32;
                        }
                    }
                }
                image.push((acc[2] / 4) as u8);
                image.push((acc[1] / 4) as u8);
                image.push((acc[0] / 4) as u8);
                image.push((acc[3] / 4) as u8);
            }
        }
        // AND mask: all zero, alpha already carries transparency.
        let mask_row = ((size + 31) / 32) * 4;
        image.extend(std::iter::repeat_n(0u8, (mask_row * size) as usize));
        images.push(image);
    }
    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + sizes.len() * 16;
    for (size, image) in sizes.iter().zip(&images) {
        ico.push(if *size == 256 { 0 } else { *size as u8 });
        ico.push(if *size == 256 { 0 } else { *size as u8 });
        ico.extend_from_slice(&[0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(image.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += image.len();
    }
    for image in images {
        ico.extend_from_slice(&image);
    }
    std::fs::write(path, ico).expect("write generated icon");
}

fn main() {
    // Windows exe identity: icon plus the name Explorer shows.
    #[cfg(windows)]
    {
        let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set"));
        let ico = out.join("sout.ico");
        write_ico(&ico);
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon(ico.to_str().expect("icon path is UTF-8"));
        resource.set("FileDescription", "SŌT — صوت");
        resource.set("ProductName", "SŌT");
        resource.compile().expect("windows resource compiles");
    }
    let library = HashMap::from([("lucide".to_string(), PathBuf::from(lucide_slint::lib()))]);
    let config = slint_build::CompilerConfiguration::new().with_library_paths(library);
    slint_build::compile_with_config("ui/main.slint", config).expect("slint ui compiles");
}
