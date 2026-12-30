//! Native desktop notification that reports a click.

/// Show a notification and return once the system has accepted it. On macOS the
/// first call waits for the user to answer the permission prompt, so never call
/// this on the UI thread. `on_click` runs on another thread, and only while
/// ColdSteel is still running.
#[cfg(windows)]
pub fn show(title: &str, body: &str, on_click: impl Fn() + Send + 'static) -> Result<(), String> {
    show_toast(title, body, on_click).map_err(|e| format!("notification: {e}"))
}

#[cfg(windows)]
fn show_toast(
    title: &str,
    body: &str,
    on_click: impl Fn() + Send + 'static,
) -> windows::core::Result<()> {
    use std::sync::Mutex;

    use windows::core::{h, w, HSTRING};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

    use crate::desktop::xml_escape;

    // Clicks are only reported while the toast object lives, and it stays
    // clickable in the notification center after the popup is gone.
    static TOAST: Mutex<Option<ToastNotification>> = Mutex::new(None);

    // Windows drops toasts from an app id it does not know. The uninstaller
    // removes this key; see packaging/windows/coldsteel.iss.
    let name = w!("ColdSteel");
    let bytes = (unsafe { name.as_wide() }.len() + 1) * 2;
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Classes\AppUserModelId\ColdSteel"),
            w!("DisplayName"),
            REG_SZ.0,
            Some(name.as_ptr().cast()),
            bytes as u32,
        )
        .ok()?;
    }

    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        xml_escape(title),
        xml_escape(body)
    )))?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    toast.Activated(&TypedEventHandler::new(move |_, _| {
        on_click();
        Ok(())
    }))?;
    ToastNotificationManager::CreateToastNotifierWithId(h!("ColdSteel"))?.Show(&toast)?;
    *TOAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(toast);
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn show(title: &str, body: &str, on_click: impl Fn() + Send + 'static) -> Result<(), String> {
    let handle = notify_rust::Notification::new()
        .appname("ColdSteel")
        .summary(title)
        .body(body)
        .icon("coldsteel")
        .hint(notify_rust::Hint::DesktopEntry("coldsteel".into()))
        // "default" is a click on the notification itself.
        .action("default", "Open")
        // An expired notification can no longer report a click.
        .timeout(notify_rust::Timeout::Never)
        .show()
        .map_err(|e| format!("notification: {e}"))?;
    std::thread::spawn(move || {
        handle.wait_for_action(|action| {
            if action == "default" {
                on_click();
            }
        })
    });
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn show(title: &str, body: &str, on_click: impl Fn() + Send + 'static) -> Result<(), String> {
    use mac_usernotifications::{block_on, blocking, check_bundle, Action, Notification};

    let text = |e: mac_usernotifications::Error| format!("notification: {e}");
    // The system API aborts the process outside an app bundle.
    check_bundle().map_err(text)?;
    if !blocking::request_auth().map_err(text)? {
        return Err("notifications are turned off for ColdSteel".into());
    }
    let handle = block_on(
        Notification::new()
            .title(title)
            .message(body)
            .action(Action::button("open", "Open"))
            .send(),
    )
    .map_err(text)?;
    std::thread::spawn(move || {
        if block_on(handle.response()).is_ok_and(|response| !response.is_dismiss_action()) {
            on_click();
        }
    });
    Ok(())
}
