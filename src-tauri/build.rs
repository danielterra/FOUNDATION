fn main() {
    verify_waproto_descriptor();
    println!("cargo:rerun-if-changed=../core-ontology");
    println!("cargo:rerun-if-changed=../node_modules/material-symbols/index.d.ts");
    println!("cargo:rerun-if-changed=../node_modules/material-symbols/package.json");
    println!("cargo:rerun-if-changed=../src/lib/json-render/semantic/catalog-manifest.json");

    generate_material_symbols_list();
    copy_semantic_catalog_manifest();

    tauri_build::build()
}

fn verify_waproto_descriptor() {
    use sha2::{Digest, Sha256};
    let path = "resources/generated/waproto-0.8.0.desc";
    println!("cargo:rerun-if-changed={path}");
    println!("cargo:rerun-if-changed=Cargo.lock");
    let lock = std::fs::read_to_string("Cargo.lock").expect("Cargo.lock required for descriptor validation");
    let packages: Vec<_> = lock.split("[[package]]").filter(|entry|
        entry.lines().any(|line| line.trim() == "name = \"waproto\"")
    ).collect();
    assert!(packages.len() == 1
        && packages[0].lines().any(|line| line.trim() == "version = \"0.8.0\"")
        && packages[0].lines().any(|line| line.trim() == "source = \"registry+https://github.com/rust-lang/crates.io-index\""),
        "waproto descriptor requires exactly one registry-sourced waproto 0.8.0 dependency");
    let bytes = std::fs::read(path).expect("Missing waproto descriptor; run the preparation tool from the repository root");
    let digest = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert_eq!(digest, "f92bd4f50284851176aa0330fbba009788a5a248c63c2d9287b47ba3b445b071", "waproto descriptor checksum mismatch");
}

fn copy_semantic_catalog_manifest() {
    use std::path::PathBuf;

    let app_root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    let manifest_path = app_root.join("src/lib/json-render/semantic/catalog-manifest.json");
    let out_path =
        PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("semantic_catalog_manifest.json");

    std::fs::copy(&manifest_path, &out_path).unwrap_or_else(|error| {
        panic!(
            "Failed to copy semantic widget catalog manifest from {}: {error}",
            manifest_path.display()
        )
    });
}

fn generate_material_symbols_list() {
    use std::fmt::Write as _;
    use std::path::PathBuf;

    let dts_path = PathBuf::from("../node_modules/material-symbols/index.d.ts");
    let pkg_path = PathBuf::from("../node_modules/material-symbols/package.json");
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let out_path = PathBuf::from(&out_dir).join("material_symbols.rs");

    let content = std::fs::read_to_string(&dts_path)
        .expect("material-symbols index.d.ts not found — run `npm install`");

    let pkg_content = std::fs::read_to_string(&pkg_path)
        .expect("material-symbols package.json not found — run `npm install`");

    let version = pkg_content
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("\"version\"") {
                trimmed
                    .split(':')
                    .nth(1)
                    .map(|v| v.trim().trim_matches(|c| c == '"' || c == ',').to_string())
            } else {
                None
            }
        })
        .expect("version not found in material-symbols package.json");

    let mut names: Vec<&str> = content
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('"') && trimmed.ends_with("\",") {
                Some(&trimmed[1..trimmed.len() - 2])
            } else {
                None
            }
        })
        .collect();

    names.sort_unstable();

    let mut buf = String::new();
    writeln!(
        buf,
        "pub static MATERIAL_SYMBOLS_VERSION: &str = \"{version}\";"
    )
    .unwrap();
    writeln!(buf, "pub static MATERIAL_SYMBOLS: &[&str] = &[").unwrap();
    for name in &names {
        writeln!(buf, "    \"{name}\",").unwrap();
    }
    writeln!(buf, "];").unwrap();

    std::fs::write(&out_path, buf).unwrap();
}
