//! Compile-time architecture boundary assertion test.
//!
//! Proves `cockpit-core` transitively imports zero I/O, network, or OS PTY crates.

use std::collections::{HashMap, HashSet, VecDeque};

use cargo_metadata::{MetadataCommand, PackageId};

const FORBIDDEN_CRATES: &[&str] = &[
    "tokio",
    "hyper",
    "axum",
    "nix",
    "portable-pty",
    "socket2",
    "reqwest",
    "notify",
];

#[test]
fn cockpit_core_imports_zero_io_or_network_crates() -> Result<(), Box<dyn std::error::Error>> {
    let metadata = MetadataCommand::new().exec()?;

    let resolve = metadata
        .resolve
        .as_ref()
        .ok_or("cargo_metadata did not return a dependency resolution graph")?;

    let pkg_names: HashMap<&PackageId, &str> = metadata
        .packages
        .iter()
        .map(|p| (&p.id, p.name.as_str()))
        .collect();

    let core_pkg = metadata
        .packages
        .iter()
        .find(|p| p.name == "cockpit-core")
        .ok_or("cockpit-core package not found in workspace metadata")?;

    let adj: HashMap<&PackageId, Vec<&PackageId>> = resolve
        .nodes
        .iter()
        .map(|n| (&n.id, n.dependencies.iter().collect()))
        .collect();

    let mut visited: HashSet<&PackageId> = HashSet::new();
    let mut queue: VecDeque<&PackageId> = VecDeque::new();
    queue.push_back(&core_pkg.id);

    let mut violations: Vec<String> = Vec::new();

    while let Some(current) = queue.pop_front() {
        if !visited.insert(current) {
            continue;
        }
        if let Some(name) = pkg_names.get(current) {
            if FORBIDDEN_CRATES.contains(name) {
                violations.push((*name).to_owned());
            }
        }
        if let Some(deps) = adj.get(current) {
            for dep in deps {
                queue.push_back(dep);
            }
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "Architecture boundary violation: cockpit-core transitively depends on forbidden crates: {violations:?}"
        )
        .into());
    }

    Ok(())
}
