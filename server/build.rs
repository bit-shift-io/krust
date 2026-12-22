use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Build the WASM client (`target/wasm/`) so a plain `cargo build` produces a
/// deployable binary without a separate `wasm-pack build` stage.
///
/// The check is idempotent: wasm client only runs when `target/wasm/` is missing
/// or older than the client sources. Set `KRUST_SKIP_WASM_BUILD=1` to bypass
/// (useful for offline/CI builds that pass a prebuilt wasm).
fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let client_dir = manifest_dir.join("..").join("client");

    let workspace_root = manifest_dir.parent().unwrap();
    let wasm_out =
        workspace_root.join("target/wasm/wasm32-unknown-unknown/release/terminal_client.wasm");

    // Everything that goes into the WASM build. A path that does not exist
    // would make cargo rerun this script every time.
    let inputs: Vec<PathBuf> = [
        client_dir.join("src"),
        client_dir.join("res"),
        client_dir.join("Cargo.toml"),
        workspace_root.join("Cargo.toml"),
        workspace_root.join("Cargo.lock"),
        workspace_root.join("vendor"),
    ]
    .into_iter()
    .filter(|p| p.exists())
    .flat_map(|p| if p.is_dir() { walk_rs(&p) } else { vec![p] })
    .collect();
    for input in &inputs {
        println!("cargo:rerun-if-changed={}", input.display());
    }
    println!("cargo:rerun-if-changed={}", wasm_out.display());
    println!("cargo:rerun-if-env-changed=KRUST_SKIP_WASM_BUILD");

    if env::var("KRUST_SKIP_WASM_BUILD").is_ok() {
        println!("cargo:warning=krust: KRUST_SKIP_WASM_BUILD set, skipping wasm client build");
        return;
    }

    if !wasm_out.exists() || is_stale(&wasm_out, &inputs) {
        if let Err(e) = build_raw_wasm(&manifest_dir, &client_dir) {
            // Carrying on would embed a missing or out-of-date client.
            panic!("krust: wasm client build failed: {e} (KRUST_SKIP_WASM_BUILD=1 skips it)");
        }
        // Shrink the wasm binary with wasm-opt if available (20-40% smaller).
        // Silently skipped when wasm-opt is not on PATH.
        let _ = std::process::Command::new("wasm-opt")
            .arg("-Oz")
            .arg(&wasm_out)
            // Without `-o` the optimised module is thrown away.
            .arg("-o")
            .arg(&wasm_out)
            .status();
    }
}

/// Build the WASM client directly with cargo to wasm32-unknown-unknown
fn build_raw_wasm(manifest_dir: &Path, client_dir: &Path) -> Result<(), String> {
    // Use a dedicated target dir under target/wasm so this nested cargo
    // invocation does not deadlock on the locks the parent cargo holds.
    let workspace_root = manifest_dir.parent().unwrap();
    let wasm_target_dir = workspace_root.join("target").join("wasm");

    let status = Command::new("cargo")
        .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
        .env("CARGO_TARGET_DIR", &wasm_target_dir)
        .current_dir(client_dir)
        .status()
        .map_err(|e| format!("failed to run cargo: {}", e))?;
    if !status.success() {
        return Err(format!(
            "cargo build failed with exit code: {}",
            status.code().unwrap_or(-1)
        ));
    }

    Ok(())
}

/// Recursively collect files under `dir`.
fn walk_rs(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk_rs(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// True when any input is newer than the built `wasm`.
fn is_stale(wasm: &Path, inputs: &[PathBuf]) -> bool {
    let built = file_mtime(wasm).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    inputs
        .iter()
        .any(|p| file_mtime(p).is_some_and(|t| t > built))
}

/// Get file modification time.
fn file_mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}
