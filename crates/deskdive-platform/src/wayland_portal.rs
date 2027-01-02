//! Locale-independent D-Bus error classification for Wayland desktop portals.

/// Standard `xdg-desktop-portal` RemoteDesktop D-Bus interface name.
pub const REMOTE_DESKTOP_INTERFACE: &str = "org.freedesktop.portal.RemoteDesktop";

/// Standard `xdg-desktop-portal` ScreenCast D-Bus interface name.
pub const SCREENCAST_INTERFACE: &str = "org.freedesktop.portal.ScreenCast";

/// D-Bus error names that unconditionally indicate an unavailable interface,
/// method, object, or service regardless of localized error message text.
const UNAVAILABLE_DBUS_ERROR_NAMES: &[&str] = &[
    "org.freedesktop.DBus.Error.UnknownInterface",
    "org.freedesktop.DBus.Error.UnknownMethod",
    "org.freedesktop.DBus.Error.UnknownObject",
    "org.freedesktop.DBus.Error.ServiceUnknown",
];

const INVALID_ARGS_ERROR_NAME: &str = "org.freedesktop.DBus.Error.InvalidArgs";

/// Returns `true` when a D-Bus error indicates that `expected_interface` is not
/// implemented by the portal, independent of locale.
///
/// GLib/GDBus portals respond to `Properties.GetAll(interface)` for an absent
/// interface with `org.freedesktop.DBus.Error.InvalidArgs` and a localized
/// message embedding the unlocalized interface name (for example,
/// `无此接口“org.freedesktop.portal.RemoteDesktop”` under `LANG=zh_CN.UTF-8`).
///
/// Unrelated `InvalidArgs` errors (without the probed interface name or
/// `"No such interface"`) and non-availability errors such as cancellation or
/// access denial return `false` (fail-closed).
pub fn is_dbus_interface_unavailable(
    error_name: Option<&str>,
    description: &str,
    expected_interface: &str,
) -> bool {
    if let Some(name) = error_name {
        if UNAVAILABLE_DBUS_ERROR_NAMES.contains(&name) {
            return true;
        }
        if name == INVALID_ARGS_ERROR_NAME {
            return detail_names_missing_interface(description, expected_interface);
        }
        return false;
    }

    if let Some((prefix, rest)) = description.split_once(": ")
        && is_dbus_error_name(prefix)
    {
        return is_dbus_interface_unavailable(Some(prefix), rest, expected_interface);
    }

    if description.contains("UnknownInterface")
        || description.contains("UnknownMethod")
        || description.contains("UnknownObject")
        || description.contains("ServiceUnknown")
        || description.contains("No such interface")
    {
        return true;
    }

    if description.contains(INVALID_ARGS_ERROR_NAME) {
        return detail_names_missing_interface(description, expected_interface);
    }

    false
}

fn is_dbus_error_name(s: &str) -> bool {
    !s.is_empty()
        && s.contains('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
}

fn detail_names_missing_interface(description: &str, expected_interface: &str) -> bool {
    if description.contains("No such interface") {
        return true;
    }
    if expected_interface.is_empty() {
        return false;
    }
    if contains_interface_token(description, expected_interface) {
        return true;
    }
    if let Some(suffix) = expected_interface.strip_prefix("org.freedesktop.portal.") {
        let impl_iface = format!("org.freedesktop.impl.portal.{suffix}");
        if contains_interface_token(description, &impl_iface) {
            return true;
        }
    }
    false
}

fn contains_interface_token(text: &str, interface: &str) -> bool {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut rest = text;
    while let Some(idx) = rest.find(interface) {
        let before_ok = !rest[..idx]
            .bytes()
            .next_back()
            .is_some_and(|b| is_ident(b) || b == b'.');
        let after = &rest[idx + interface.len()..];
        let after_ok = !matches!(after.as_bytes(), [b, ..] if is_ident(*b))
            && !matches!(after.as_bytes(), [b'.', next, ..] if is_ident(*next));
        if before_ok && after_ok {
            return true;
        }
        rest = after;
    }
    false
}
