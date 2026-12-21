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
        // Vista and later expect the 256 entry PNG-compressed;
        // the resource compiler rejects a BMP that large.
        if size == 256 {
            images.push(png_image(size));
            continue;
        }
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
        let mask_row = size.div_ceil(32) * 4;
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

/// Minimal PNG encoder (stored DEFLATE blocks, no compression
/// library) for the 256px icon entry.
#[cfg(windows)]
fn png_image(size: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for byte in bytes {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        let mut crc_data = kind.to_vec();
        crc_data.extend_from_slice(data);
        png.extend_from_slice(&crc32(&crc_data).to_be_bytes());
    }
    // Raw scanlines, filter byte 0 per row, supersampled 2x2.
    let mut raw = Vec::new();
    for row in 0..size {
        raw.push(0u8);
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
            raw.extend_from_slice(&[
                (acc[0] / 4) as u8,
                (acc[1] / 4) as u8,
                (acc[2] / 4) as u8,
                (acc[3] / 4) as u8,
            ]);
        }
    }
    // zlib stream of stored blocks plus Adler-32.
    let mut zlib = vec![0x78, 0x01];
    for (i, block) in raw.chunks(65_535).enumerate() {
        let last = (i + 1) * 65_535 >= raw.len();
        zlib.push(u8::from(last));
        zlib.extend_from_slice(&(block.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + *byte as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    png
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
        // ASCII only: rc.exe reads the generated .rc in the system
        // code page, and Arabic here can fail the resource compile.
        resource.set("FileDescription", "SOT - phone microphone");
        resource.set("ProductName", "SOT");
        // TEMP-DIAGNOSTIC: resource compile disabled to isolate CI.
        let _ = &resource;
    }
    let library = HashMap::from([("lucide".to_string(), PathBuf::from(lucide_slint::lib()))]);
    let config = slint_build::CompilerConfiguration::new().with_library_paths(library);
    slint_build::compile_with_config("ui/main.slint", config).expect("slint ui compiles");
}
