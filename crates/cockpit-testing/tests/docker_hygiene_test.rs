//! Mechanical Docker hygiene assertions (Corrections as Code).
//!
//! Guarantees that future agents cannot leak stopped containers or untagged images:
//! 1. Every non-daemon `docker run` in `Justfile` and `scripts/` MUST pass `--rm`.
//! 2. `docker/Dockerfile.dev` MUST carry `LABEL cockpit.role="dev-factory"` so
//!    `just dev-build` can prune replaced dangling images safely.

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("unable to resolve repository root from CARGO_MANIFEST_DIR")?;
    Ok(root.to_path_buf())
}

fn check_docker_run_uses_rm(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let content = fs::read_to_string(path)?;
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(after) = trimmed.split("docker run").nth(1) {
            // The single warm dev daemon (`docker run -d`) is intentionally reused via `docker exec`.
            if after.trim_start().starts_with("-d") {
                continue;
            }
            if !after.contains("--rm") {
                let line_num = idx.checked_add(1).unwrap_or(idx);
                return Err(format!(
                    "Docker leak violation in {}:{line_num}: ephemeral `docker run` must include `--rm`",
                    path.display()
                )
                .into());
            }
        }
    }
    Ok(())
}

#[test]
fn ephemeral_docker_runs_must_use_rm_and_dockerfile_must_be_labeled(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = repo_root()?;

    check_docker_run_uses_rm(&root.join("Justfile"))?;

    let scripts_dir = root.join("scripts");
    if scripts_dir.is_dir() {
        for entry in fs::read_dir(&scripts_dir)? {
            let path = entry?.path();
            if path.is_file() {
                check_docker_run_uses_rm(&path)?;
            }
        }
    }

    let plugins_dir = root.join("plugins");
    if plugins_dir.is_dir() {
        for entry in fs::read_dir(&plugins_dir)? {
            let pdir = entry?.path();
            if pdir.is_dir() {
                for sub in fs::read_dir(&pdir)? {
                    let spath = sub?.path();
                    if spath.is_file() && spath.extension().and_then(|e| e.to_str()) == Some("sh") {
                        check_docker_run_uses_rm(&spath)?;
                    }
                }
            }
        }
    }

    let dockerfile = fs::read_to_string(root.join("docker").join("Dockerfile.dev"))?;
    if !dockerfile.contains("LABEL cockpit.role=\"dev-factory\"") {
        return Err(
            "docker/Dockerfile.dev must declare LABEL cockpit.role=\"dev-factory\" for scoped image pruning"
                .into(),
        );
    }

    Ok(())
}
