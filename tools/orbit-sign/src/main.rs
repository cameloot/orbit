//! Update signing for Orbit releases.
//!
//! `cargo run -p orbit-sign -- keygen` creates the key pair once: the public
//! half goes into `app/orbit-desktop/assets/update-key.txt` (committed), the
//! secret half is printed for the GitHub secret `ORBIT_UPDATE_KEY`.
//!
//! `cargo run -p orbit-sign -- manifest <installer.exe> <version>` (run by the
//! release workflow) writes `orbit-update.txt` next to the installer, signed
//! with `ORBIT_UPDATE_KEY`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use orbit_security::update::{self, MANIFEST_NAME};

const KEY_FILE: &str = "app/orbit-desktop/assets/update-key.txt";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["keygen"] => keygen(false),
        ["keygen", "--force"] => keygen(true),
        ["manifest", installer, version] => manifest(Path::new(installer), version),
        _ => Err("usage: orbit-sign keygen [--force] | orbit-sign manifest <installer.exe> <version>".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("orbit-sign: {e}");
            ExitCode::FAILURE
        }
    }
}

fn workspace_file(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

fn keygen(force: bool) -> Result<(), String> {
    let path = workspace_file(KEY_FILE);
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if !current.trim().is_empty() && !force {
        return Err(format!(
            "{} already has a key. Replacing it means installed copies stop accepting updates; \
             use --force only if the old secret was lost or leaked.",
            KEY_FILE
        ));
    }
    let (secret, public) = update::generate_key().map_err(|e| e.to_string())?;
    std::fs::write(&path, format!("{public}\n")).map_err(|e| format!("could not write {KEY_FILE}: {e}"))?;
    println!("Public key written to {KEY_FILE} (commit this file).");
    println!();
    println!("SECRET KEY, add it on GitHub as the repository secret ORBIT_UPDATE_KEY");
    println!("and keep a copy somewhere safe (a password manager). Never commit it:");
    println!();
    println!("{secret}");
    Ok(())
}

fn manifest(installer: &Path, version: &str) -> Result<(), String> {
    let secret = std::env::var("ORBIT_UPDATE_KEY").map_err(|_| "ORBIT_UPDATE_KEY is not set".to_owned())?;
    let built_in = std::fs::read_to_string(workspace_file(KEY_FILE)).unwrap_or_default();
    let public = update::public_key_of(&secret).map_err(|e| e.to_string())?;
    if public != built_in.trim() {
        return Err(format!("ORBIT_UPDATE_KEY does not match the public key in {KEY_FILE}"));
    }
    let bytes = std::fs::read(installer).map_err(|e| format!("could not read {}: {e}", installer.display()))?;
    let file = installer.file_name().and_then(|n| n.to_str()).ok_or("bad installer path")?;
    let text = update::write_manifest(&secret, version, file, &bytes).map_err(|e| e.to_string())?;
    let out = installer.with_file_name(MANIFEST_NAME);
    std::fs::write(&out, text).map_err(|e| format!("could not write {}: {e}", out.display()))?;
    println!("Signed {file} {version} -> {}", out.display());
    Ok(())
}
