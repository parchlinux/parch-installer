use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let ui_out = out_dir.join("ui");
    fs::create_dir_all(&ui_out).expect("Failed to create OUT_DIR/ui");

    let blp_dir = Path::new("resources/blp");
    let mut blp_files = Vec::new();
    for entry in fs::read_dir(blp_dir).expect("Failed to read resources/blp") {
        let path = entry.expect("Invalid dir entry").path();
        if path.extension().and_then(|s| s.to_str()) == Some("blp") {
            println!("cargo:rerun-if-changed={}", path.display());
            blp_files.push(path);
        }
    }
    blp_files.sort();

    assert!(!blp_files.is_empty(), "No .blp files found in resources/blp");

    let status = Command::new("blueprint-compiler")
        .arg("batch-compile")
        .arg(&ui_out)
        .arg(blp_dir)
        .args(&blp_files)
        .status()
        .expect("Failed to execute blueprint-compiler (ensure it is installed)");
    assert!(status.success(), "blueprint-compiler batch-compile failed");

    println!("cargo:rerun-if-changed=resources/resources.gresource.xml");
    println!("cargo:rerun-if-changed=resources/style.css");
    println!("cargo:rerun-if-changed=resources/assets/parch-logo.svg");

    // Copy runtime assets alongside compiled UI files so glib-compile-resources sees a single source tree.
    fs::copy("resources/style.css", out_dir.join("style.css")).expect("Copy style.css");
    let assets_out = out_dir.join("assets");
    fs::create_dir_all(&assets_out).expect("Create OUT_DIR/assets");
    fs::copy(
        "resources/assets/parch-logo.svg",
        assets_out.join("parch-logo.svg"),
    )
    .expect("Copy parch-logo.svg");

    let gresource_out = out_dir.join("resources.gresource");
    let res_status = Command::new("glib-compile-resources")
        .arg(format!("--sourcedir={}", out_dir.display()))
        .arg(format!("--target={}", gresource_out.display()))
        .arg("resources/resources.gresource.xml")
        .status()
        .expect("Failed to run glib-compile-resources");
    assert!(res_status.success(), "glib-compile-resources failed");
}
