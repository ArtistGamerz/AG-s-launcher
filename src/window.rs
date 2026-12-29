//! Hides the launcher while Minecraft runs and brings it back afterwards.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::{Arc, Mutex};

/// The launcher's own window. It is driven directly because a hidden window
/// stops redrawing, so the UI itself could never show it again.
#[derive(Clone, Default)]
pub struct LauncherWindow {
    handle: isize,
    games_hiding: Arc<Mutex<usize>>,
}

/// Keeps the launcher hidden until dropped.
pub struct Hidden(LauncherWindow);

impl LauncherWindow {
    pub fn new(window: &impl HasWindowHandle) -> Self {
        let handle = match window.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(w)) => w.hwnd.get(),
            _ => 0,
        };
        Self { handle, games_hiding: Arc::default() }
    }

    pub fn hide(&self) -> Hidden {
        let mut games = self.games_hiding.lock().unwrap_or_else(|e| e.into_inner());
        *games += 1;
        set_visible(self.handle, false);
        Hidden(self.clone())
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        let mut games = self.0.games_hiding.lock().unwrap_or_else(|e| e.into_inner());
        *games -= 1;
        // With two games open, come back only after the last one closes.
        if *games == 0 {
            set_visible(self.0.handle, true);
        }
    }
}

#[cfg(windows)]
fn set_visible(handle: isize, visible: bool) {
    #[link(name = "user32")]
    extern "system" {
        fn ShowWindow(window: isize, command: i32) -> i32;
        fn SetForegroundWindow(window: isize) -> i32;
    }
    const SW_HIDE: i32 = 0;
    const SW_SHOW: i32 = 5;
    if handle == 0 {
        return;
    }
    // SAFETY: both calls only take a window handle and tolerate a stale one.
    unsafe {
        ShowWindow(handle, if visible { SW_SHOW } else { SW_HIDE });
        if visible {
            SetForegroundWindow(handle);
        }
    }
}

/// AG's Launcher ships for Windows; elsewhere the window stays as it is.
#[cfg(not(windows))]
fn set_visible(_handle: isize, _visible: bool) {}
