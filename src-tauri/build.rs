fn main() {
    compile_native_chat();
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

use std::env;
use std::fs;
use std::path::PathBuf;

fn llama_source() -> Result<PathBuf, String> {
    let cmake_dir = PathBuf::from(env::var_os("DEP_LLAMA_GGML_CMAKE_DIR")
        .ok_or("The linked llama.cpp build did not publish its CMake package directory.")?);
    let install_root = cmake_dir.parent().and_then(|lib| lib.parent())
        .ok_or("The linked llama.cpp installation has an unexpected directory layout.")?;
    let cache = install_root.join("build").join("CMakeCache.txt");
    let configuration = fs::read_to_string(&cache)
        .map_err(|error| format!("Cannot inspect linked llama.cpp source provenance: {error}"))?;
    let source = configuration.lines()
        .find_map(|line| line.strip_prefix("CMAKE_HOME_DIRECTORY:INTERNAL="))
        .map(PathBuf::from)
        .ok_or("The linked CMake build does not identify its source directory.")?;
    if !source.join("common/chat.h").is_file() || !source.join("include/llama.h").is_file() {
        return Err("The linked llama.cpp revision is missing its structured-chat headers.".into());
    }
    Ok(source)
}

fn compile_native_chat() {
    println!("cargo:rerun-if-changed=src/ai/local/native_chat.cpp");
    println!("cargo:rerun-if-env-changed=DEP_LLAMA_GGML_CMAKE_DIR");
    let source = llama_source().expect("Matching llama.cpp headers required by the native chat bridge");
    let mut compiler = cc::Build::new();
    compiler.cpp(true)
        .std("c++17")
        .include(source.join("common"))
        .include(source.join("include"))
        .include(source.join("ggml/include"))
        .include(source.join("vendor"))
        .file("src/ai/local/native_chat.cpp");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        compiler.flag("/EHsc");
    }
    // Platform dependencies and C++ standard library come from the same
    // llama-cpp-sys-2 package and compiler used by the Foundation provider.
    compiler.compile("foundation_native_chat");
}
