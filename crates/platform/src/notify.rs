//! Desktop notifications. Linux: the freedesktop
//! `org.freedesktop.Notifications.Notify` call over the session bus (zbus, already
//! used by the tray and screen-reader support). Windows: a balloon from the tray
//! icon (shown as a toast on Windows 10 and 11). macOS: not yet (the call
//! does nothing).

/// Show a notification. Best effort: errors are returned for logging only.
#[cfg_attr(
    not(target_os = "linux"),
    allow(clippy::unused_async, reason = "only the Linux side waits (D-Bus)")
)]
pub async fn show(summary: &str, body: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        use std::collections::HashMap;
        use zbus::zvariant::Value;
        let conn = conn().await?;
        let hints: HashMap<&str, Value<'_>> = HashMap::from([
            ("desktop-entry", Value::from("libre-download-manager")),
            ("category", Value::from("transfer")),
        ]);
        conn.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "Libre Download Manager",
                0u32,
                "folder-download",
                summary,
                body,
                Vec::<&str>::new(),
                hints,
                -1i32,
            ),
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(windows)]
    {
        crate::win::tray::notify(summary, body)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (summary, body);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
async fn conn() -> Result<zbus::Connection, String> {
    static CONN: tokio::sync::OnceCell<zbus::Connection> = tokio::sync::OnceCell::const_new();
    CONN.get_or_try_init(zbus::Connection::session)
        .await
        .cloned()
        .map_err(|e| e.to_string())
}
