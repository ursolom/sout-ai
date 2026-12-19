// Compiles ui/main.slint into Rust at build time. The UI ships as
// native code inside the binary: no web view, no runtime markup.
fn main() {
    slint_build::compile("ui/main.slint").expect("slint ui compiles");
}
