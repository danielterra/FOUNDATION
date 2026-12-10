use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() -> Result<()> {
    let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    println!("🔨 FOUNDATION Local Build");
    println!("=========================\n");

    println!("📖 Current version...");
    let version = read_package_version(&project_root)?;
    println!("   Version: {version}\n");

    println!("🧹 Cleaning previous bundle output...");
    clean_bundle(&project_root)?;

    println!("\n🔨 Building Tauri release...");
    run_tauri_build(&project_root)?;

    #[cfg(target_os = "macos")]
    {
        let installed = install_macos_bundle(&project_root)?;
        println!("\n📲 Installed: {}", installed.display());
    }

    println!("\n🎉 Build successful!");
    println!("\n📦 Bundle location: <cargo target-dir>/release/bundle/");
    Ok(())
}

#[cfg(target_os = "macos")]
fn install_macos_bundle(project_root: &Path) -> Result<PathBuf> {
    let config_path = project_root.join("src-tauri/tauri.conf.json");
    let config: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&config_path).context("Failed to read Tauri configuration")?,
    )
    .context("Failed to parse Tauri configuration")?;
    let product = config["productName"]
        .as_str()
        .context("Missing Tauri productName")?;
    if product.is_empty()
        || product == "."
        || product == ".."
        || product.contains('/')
        || product.contains('\\')
    {
        anyhow::bail!("Invalid Tauri productName for application bundle");
    }

    let bundle = resolve_cargo_target_dir(project_root)?
        .join("release/bundle/macos")
        .join(format!("{product}.app"));
    if !bundle.is_dir() {
        anyhow::bail!("Built application bundle not found: {}", bundle.display());
    }
    let applications = Path::new("/Applications");
    let destination = applications.join(format!("{product}.app"));
    let staged = applications.join(format!(".{product}.install-{}.app", std::process::id()));
    let backup = applications.join(format!(".{product}.previous-{}.app", std::process::id()));
    if staged.exists() || backup.exists() {
        anyhow::bail!("Installation staging path already exists");
    }

    println!("\n📲 Installing in /Applications...");
    let copied = Command::new("ditto")
        .arg(&bundle)
        .arg(&staged)
        .status()
        .context("Failed to start application bundle copy")?;
    if !copied.success() {
        if staged.exists() {
            let _ = fs::remove_dir_all(&staged);
        }
        anyhow::bail!(
            "Failed to copy application bundle (exit {:?})",
            copied.code()
        );
    }

    let had_previous = destination.exists();
    if had_previous {
        if let Err(error) = fs::rename(&destination, &backup) {
            let _ = fs::remove_dir_all(&staged);
            return Err(error)
                .with_context(|| format!("Failed to stage existing {}", destination.display()));
        }
    }
    if let Err(error) = fs::rename(&staged, &destination) {
        if had_previous {
            fs::rename(&backup, &destination)
                .context("Installation failed and restoring the previous app also failed")?;
        }
        let _ = fs::remove_dir_all(&staged);
        return Err(error).context("Failed to install staged application");
    }
    if had_previous {
        fs::remove_dir_all(&backup)
            .context("Installed the app, but failed to remove its previous bundle")?;
    }
    Ok(destination)
}

fn read_package_version(project_root: &Path) -> Result<String> {
    let path = project_root.join("package.json");
    let content = fs::read_to_string(&path).context("Failed to read package.json")?;
    let json: serde_json::Value =
        serde_json::from_str(&content).context("Failed to parse package.json")?;
    json["version"]
        .as_str()
        .map(|s| s.to_string())
        .context("Version field not found in package.json")
}

fn run_tauri_build(project_root: &Path) -> Result<()> {
    let mut command = Command::new("npm");
    command
        .args(["run", "tauri:build"])
        .current_dir(project_root);
    // CI mode skips the Finder automation used only to arrange the DMG icons.
    #[cfg(target_os = "macos")]
    command.env("CI", "true");
    let status = command.status().context("Failed to run Tauri build")?;

    if !status.success() {
        anyhow::bail!("Tauri build failed with exit code {:?}", status.code());
    }

    Ok(())
}

fn clean_bundle(project_root: &Path) -> Result<()> {
    let target_dir = resolve_cargo_target_dir(project_root)?;
    let bundle_dir = target_dir.join("release").join("bundle");
    if bundle_dir.exists() {
        fs::remove_dir_all(&bundle_dir)
            .with_context(|| format!("Failed to remove {}", bundle_dir.display()))?;
        println!("   Removed: {}", bundle_dir.display());
    } else {
        println!("   Nothing to clean: {}", bundle_dir.display());
    }
    Ok(())
}

fn resolve_cargo_target_dir(project_root: &Path) -> Result<PathBuf> {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(project_root.join("src-tauri"))
        .output()
        .context("Failed to invoke cargo metadata")?;

    if !output.status.success() {
        anyhow::bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("Failed to parse cargo metadata")?;
    let target_dir = metadata["target_directory"]
        .as_str()
        .context("target_directory not found in cargo metadata")?;
    Ok(PathBuf::from(target_dir))
}
