//! Packs the built dashboard (web/dist) into the binary, so that a downloaded
//! executable works on its own. Without a build this yields an empty list and
//! the daemon serves `web_dist` from disk instead.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let root = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../web/dist");
    let mut files = Vec::new();
    if root.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", root.display());
        collect(&root, &mut files);
        files.sort();
    }
    let entries: String = files
        .iter()
        .map(|path| {
            let name = path
                .strip_prefix(&root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            format!("    ({name:?}, include_bytes!({path:?})),\n")
        })
        .collect();
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("dashboard_files.rs");
    std::fs::write(out, format!("&[\n{entries}]\n")).unwrap();
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, files);
        } else {
            files.push(path);
        }
    }
}
