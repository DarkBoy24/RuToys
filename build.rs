use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"),
    );
    let manifest_path = manifest_dir.join("assets").join("app.manifest");

    println!("cargo:rerun-if-changed={}", manifest_path.display());

    // Embed the application manifest (Per-Monitor DPI Awareness V2, Common Controls v6,
    // Windows 10/11 compatibility, asInvoker execution level) directly via MSVC linker flags.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        manifest_path.display()
    );
}
