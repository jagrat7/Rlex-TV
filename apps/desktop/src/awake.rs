//! Keeps the screen on while a video plays.

/// The screen stays on until this is dropped.
pub struct Awake {
    #[cfg(target_os = "linux")]
    _release: tokio::sync::oneshot::Sender<()>,
}

impl Default for Awake {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "linux")]
impl Awake {
    pub fn new() -> Self {
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        rlex_core::runtime::get().spawn(async move {
            if let Err(err) = inhibit(released).await {
                log::warn!("the screen may turn off while playing: {err}");
            }
        });
        Self { _release: release }
    }
}

/// Holds a `org.freedesktop.ScreenSaver` inhibitor, which GNOME, KDE, hypridle
/// and others answer, until `released`.
#[cfg(target_os = "linux")]
async fn inhibit(released: tokio::sync::oneshot::Receiver<()>) -> zbus::Result<()> {
    let conn = zbus::Connection::session().await?;
    let service = "org.freedesktop.ScreenSaver";
    let path = "/org/freedesktop/ScreenSaver";
    let cookie: u32 = conn
        .call_method(
            Some(service),
            path,
            Some(service),
            "Inhibit",
            &("Rlex", "Playing a video"),
        )
        .await?
        .body()
        .deserialize()?;
    released.await.ok();
    conn.call_method(Some(service), path, Some(service), "UnInhibit", &(cookie,))
        .await?;
    Ok(())
}

/// Windows keeps this per thread; the interface makes and drops it on its own.
#[cfg(windows)]
#[allow(unsafe_code)]
impl Awake {
    pub fn new() -> Self {
        use windows_sys::Win32::System::Power::*;
        // SAFETY: takes flags only.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
        };
        Self {}
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl Drop for Awake {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Power::*;
        // SAFETY: takes flags only.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
impl Awake {
    pub fn new() -> Self {
        Self {}
    }
}
