#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used)]

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let ui_out = out_dir.join("ui");
    fs::create_dir_all(&ui_out)?;

    let blp_dir = Path::new("resources/blp");
    let mut blp_files = Vec::new();
    for entry in fs::read_dir(blp_dir)? {
        let path = entry?.path();
        if path.extension().and_then(|s| s.to_str()) == Some("blp") {
            println!("cargo:rerun-if-changed={}", path.display());
            blp_files.push(path);
        }
    }
    blp_files.sort();
    if blp_files.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "No .blp files found in resources/blp",
        )
        .into());
    }

    let status = Command::new("blueprint-compiler")
        .arg("batch-compile")
        .arg(&ui_out)
        .arg(blp_dir)
        .args(&blp_files)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("blueprint-compiler batch-compile failed").into());
    }

    println!("cargo:rerun-if-changed=resources/resources.gresource.xml");
    println!("cargo:rerun-if-changed=resources/style.css");
    println!("cargo:rerun-if-changed=resources/assets/parch-logo.svg");

    fs::copy("resources/style.css", out_dir.join("style.css"))?;
    let assets_out = out_dir.join("assets");
    fs::create_dir_all(&assets_out)?;
    fs::copy(
        "resources/assets/parch-logo.svg",
        assets_out.join("parch-logo.svg"),
    )?;

    let gresource_out = out_dir.join("resources.gresource");
    let res_status = Command::new("glib-compile-resources")
        .arg(format!("--sourcedir={}", out_dir.display()))
        .arg(format!("--target={}", gresource_out.display()))
        .arg("resources/resources.gresource.xml")
        .status()?;
    if !res_status.success() {
        return Err(io::Error::other("glib-compile-resources failed").into());
    }
    Ok(())
}
