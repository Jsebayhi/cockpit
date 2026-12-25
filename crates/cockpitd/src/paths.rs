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

/// Resolves `$XDG_RUNTIME_DIR/cockpit`.
#[must_use]
pub fn runtime_cockpit_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("cockpit"))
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
