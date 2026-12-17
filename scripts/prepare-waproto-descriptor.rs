//! Prepare the exact descriptor used by waproto 0.8.0. Compile with rustc.
use std::{env, fs, path::PathBuf, process::Command};

fn run(command: &mut Command) -> Result<Vec<u8>, String> {
    let output = command.output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(output.stdout)
}

fn prepare() -> Result<(), String> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    let temporary = env::temp_dir().join(format!("foundation-waproto-{}", std::process::id()));
    fs::create_dir(&temporary).map_err(|e| e.to_string())?;
    let result = (|| {
        let archive = temporary.join("waproto-0.8.0.crate");
        run(Command::new("curl").args(["--fail", "--silent", "--show-error", "--location", "--proto", "=https", "--proto-redir", "=https", "--max-time", "60", "--output"]).arg(&archive).arg("https://static.crates.io/crates/waproto/waproto-0.8.0.crate"))?;
        let manifest = run(Command::new("tar").arg("-xOf").arg(&archive).arg("waproto-0.8.0/Cargo.toml"))?;
        let manifest = std::str::from_utf8(&manifest).map_err(|e| e.to_string())?;
        if !manifest.lines().any(|line| line.trim() == "license = \"MIT AND Apache-2.0\"") { return Err("Unexpected package license".into()); }
        let bytes = run(Command::new("tar").arg("-xOf").arg(&archive).arg("waproto-0.8.0/src/whatsapp.desc"))?;
        let staged = temporary.join("whatsapp.desc");
        fs::write(&staged, bytes).map_err(|e| e.to_string())?;
        let digest = run(Command::new("shasum").args(["-a", "256"]).arg(&staged))?;
        if !String::from_utf8_lossy(&digest).starts_with("f92bd4f50284851176aa0330fbba009788a5a248c63c2d9287b47ba3b445b071 ") { return Err("Descriptor checksum mismatch".into()); }
        let dest = root.join("src-tauri/resources/generated/waproto-0.8.0.desc");
        fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::copy(&staged, &dest).map_err(|e| e.to_string())?;
        println!("Prepared {}", dest.display());
        Ok(())
    })();
    let _ = fs::remove_dir_all(&temporary);
    result
}

fn main() {
    if let Err(error) = prepare() { eprintln!("Descriptor preparation failed: {error}"); std::process::exit(1); }
}
