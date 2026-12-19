use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(super) async fn path(bus: &zbus::Connection) -> Option<PathBuf> {
    if std::env::var_os("DESKDIVE_WAYLAND_RESTORE").as_deref() != Some("1".as_ref()) {
        return None;
    }
    let reply = bus
        .call_method(
            Some(super::SERVICE),
            super::ROOT,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(super::CAST, "version"),
        )
        .await
        .ok()?;
    let version: zbus::OwnedVariant = reply.body().deserialize().ok()?;
    if u32::try_from(version).ok()? < 4 {
        return None;
    }

    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))?;
    Some(state.join("deskdive/portal-token"))
}

pub(super) fn save(path: &Path, token: &str) -> io::Result<()> {
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    // A restore token is single-use. Replace it atomically, always with mode 0600.
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = dir.join(format!(".portal-{}", uuid::Uuid::new_v4()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(token.as_bytes())
        .and_then(|_| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(tmp);
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn replacing_a_restore_token_keeps_it_private() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("deskdive/portal-token");
        save(&path, "first").unwrap();
        save(&path, "next").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "next");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}
