//! Consolidated XDG directory resolution for `cockpitd`.

use std::fs;
use std::io;
use std::path::PathBuf;

fn xdg_config_base() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
}

fn xdg_state_base() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("state"))
        })
}

fn xdg_cache_base() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".cache"))
        })
}

fn xdg_data_base() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("share"))
        })
}

/// Resolves `$XDG_CONFIG_HOME/cockpit` (fallback `$HOME/.config/cockpit`).
#[must_use]
pub fn cockpit_config_dir() -> Option<PathBuf> {
    xdg_config_base().map(|base| base.join("cockpit"))
}

/// Resolves `$XDG_CONFIG_HOME/systemd/user` (fallback `$HOME/.config/systemd/user`).
#[must_use]
pub fn systemd_user_dir() -> Option<PathBuf> {
    xdg_config_base().map(|base| base.join("systemd").join("user"))
}

/// Resolves `$XDG_STATE_HOME/cockpit` (fallback `$HOME/.local/state/cockpit`).
#[must_use]
pub fn cockpit_state_dir() -> Option<PathBuf> {
    xdg_state_base().map(|base| base.join("cockpit"))
}

/// Resolves `$XDG_CACHE_HOME/cockpit` (fallback `$HOME/.cache/cockpit`).
#[must_use]
pub fn cockpit_cache_dir() -> Option<PathBuf> {
    xdg_cache_base().map(|base| base.join("cockpit"))
}

/// Resolves `$XDG_CACHE_HOME/cockpit/whiteboards` (fallback `$HOME/.cache/cockpit/whiteboards`).
#[must_use]
pub fn whiteboard_cache_dir() -> Option<PathBuf> {
    cockpit_cache_dir().map(|base| base.join("whiteboards"))
}

#[must_use]
pub fn cockpit_data_dir() -> Option<PathBuf> {
    xdg_data_base().map(|base| base.join("cockpit"))
}

#[must_use]
pub fn resolve_static_dir() -> Option<PathBuf> {
    std::env::var_os("COCKPIT_STATIC_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Resolves `$XDG_RUNTIME_DIR/cockpit`.
#[must_use]
pub fn runtime_cockpit_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("cockpit"))
}

#[must_use]
pub fn acp_shim_runtime_dir() -> Option<PathBuf> {
    runtime_cockpit_dir().map(|base| base.join("acp"))
}

#[must_use]
pub fn cap_runtime_dir() -> Option<PathBuf> {
    runtime_cockpit_dir().map(|base| base.join("cap"))
}

pub fn ensure_cap_runtime_dir() -> Result<PathBuf, io::Error> {
    let dir = cap_runtime_dir().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "XDG_RUNTIME_DIR is not set for capability sockets",
        )
    })?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// Resolves and creates `$XDG_CONFIG_HOME/cockpit`.
pub fn ensure_cockpit_config_dir() -> Result<PathBuf, io::Error> {
    let dir = cockpit_config_dir().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "neither XDG_CONFIG_HOME nor HOME is set",
        )
    })?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// Resolves and creates `$XDG_STATE_HOME/cockpit`.
pub fn ensure_cockpit_state_dir() -> Result<PathBuf, io::Error> {
    let dir = cockpit_state_dir().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "neither XDG_STATE_HOME nor HOME is set",
        )
    })?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// Resolves and creates `$XDG_CACHE_HOME/cockpit/whiteboards` (`0o700`).
pub fn ensure_whiteboard_cache_dir() -> Result<PathBuf, io::Error> {
    let cache_root = cockpit_cache_dir().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "neither XDG_CACHE_HOME nor HOME is set",
        )
    })?;
    fs::create_dir_all(&cache_root)?;
    let wb_dir = cache_root.join("whiteboards");
    fs::create_dir_all(&wb_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cache_root, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&wb_dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(wb_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_paths_resolve_and_create_dirs() -> Result<(), io::Error> {
        let _ = cockpit_config_dir();
        let _ = systemd_user_dir();
        let _ = cockpit_state_dir();
        let _ = runtime_cockpit_dir();
        let cache = cockpit_cache_dir();
        let wb = whiteboard_cache_dir();
        if cache.is_some() {
            assert_eq!(wb, cache.map(|c| c.join("whiteboards")));
            let created = ensure_whiteboard_cache_dir()?;
            assert!(created.is_dir());
        }
        Ok(())
    }
}
