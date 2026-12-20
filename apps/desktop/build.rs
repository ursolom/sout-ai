// Compiles ui/main.slint into Rust at build time. The UI ships as
// native code inside the binary: no web view, no runtime markup.
// Lucide is registered as a Slint library so icons are real SVGs
// from a maintained icon set, not text glyphs or hand-drawn boxes.
use std::{collections::HashMap, path::PathBuf};

fn main() {
    let library = HashMap::from([("lucide".to_string(), PathBuf::from(lucide_slint::lib()))]);
    let config = slint_build::CompilerConfiguration::new().with_library_paths(library);
    slint_build::compile_with_config("ui/main.slint", config).expect("slint ui compiles");
}
