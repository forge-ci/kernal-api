//! Windows half of the external webview's window presentation.
//!
//! The application id becomes the process's explicit AppUserModelID, which
//! the taskbar uses to group windows and match pinned shortcuts. Keep-above
//! is tao's `HWND_TOPMOST`. Taskbar exclusion is tao's `ITaskbarList` tab
//! removal plus the `WS_EX_TOOLWINDOW` style, re-asserted on every show
//! because tao recomputes the extended style (restoring `WS_EX_APPWINDOW`)
//! whenever it changes visibility. Transparency uses tao's layered-window
//! path together with WebView2's transparent background.

use tao::dpi::{PhysicalPosition, PhysicalSize};
use tao::event_loop::EventLoopBuilder;
use tao::monitor::MonitorHandle;
use tao::platform::windows::{
    MonitorHandleExtWindows as _, WindowBuilderExtWindows as _, WindowExtWindows as _,
};
use tao::window::{Window, WindowBuilder};
use windows::core::HSTRING;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use wry::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

use crate::tauri::runtime::TaoWindowDispatcher;

/// Configure the event loop. With an app id, first set it as the process's
/// explicit AppUserModelID, before any window exists.
pub(crate) fn configure_event_loop<T: 'static>(
    builder: &mut EventLoopBuilder<T>,
    app_id: Option<&str>,
) -> Result<(), String> {
    let _ = builder;
    if let Some(app_id) = app_id {
        // SAFETY: the HSTRING outlives the call, which copies the id.
        unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(app_id)) }
            .map_err(|error| format!("AppUserModelID {app_id:?} was refused: {error}"))?;
    }
    Ok(())
}

/// Win32 lets the application place and stack its windows.
pub(crate) fn display_places_windows() -> bool {
    false
}

/// Request skip-taskbar at Win32 window creation time.
pub(crate) fn configure_skip_taskbar(builder: WindowBuilder, skip: bool) -> WindowBuilder {
    builder.with_skip_taskbar(skip)
}

/// Update tao's Win32 skip-taskbar state on a live window.
pub(crate) fn set_window_skip_taskbar(window: &Window, skip: bool) -> Result<(), String> {
    window
        .set_skip_taskbar(skip)
        .map_err(|error| error.to_string())
}

/// Request a transparent top-level window.
pub(crate) fn transparent_window(builder: WindowBuilder, transparent: bool) -> WindowBuilder {
    builder.with_transparent(transparent)
}

/// Read Win32 `MONITORINFO::rcWork` in physical pixels.
pub(crate) fn monitor_work_area(
    monitor: &MonitorHandle,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let mut info = MONITORINFO {
        cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `hmonitor()` returns a valid Win32 HMONITOR and `info` has its `cbSize` set.
    let ok = unsafe { GetMonitorInfoW(HMONITOR(monitor.hmonitor() as *mut _), &mut info) };
    if ok.as_bool() {
        let width = u32::try_from(info.rcWork.right - info.rcWork.left).unwrap_or(0);
        let height = u32::try_from(info.rcWork.bottom - info.rcWork.top).unwrap_or(0);
        (
            PhysicalPosition::new(info.rcWork.left, info.rcWork.top),
            PhysicalSize::new(width, height),
        )
    } else {
        (monitor.position(), monitor.size())
    }
}

/// Attach a Wry webview to the live Tao window on the UI thread.
pub(crate) fn build_webview(
    window: &TaoWindowDispatcher,
    builder: wry::WebViewBuilder<'_>,
    _permissions: crate::tauri::WebviewPermissions,
    bootstrap_source: Option<&str>,
) -> Result<wry::WebView, String> {
    let builder = if let Some(source) = bootstrap_source {
        builder.with_initialization_script_for_main_only(source.to_owned(), true)
    } else {
        builder
    };
    window.with_ui_window(|tao_window| builder.build(tao_window).map_err(|error| error.to_string()))
}

fn hwnd_of(window: &Window) -> Result<HWND, String> {
    let handle = window.window_handle().map_err(|error| error.to_string())?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
        other => Err(format!("unexpected native window handle {other:?}")),
    }
}

/// Make the window a tool window without an app-window bit, so the taskbar
/// and Alt+Tab skip it.
pub(crate) fn exclude_from_taskbar(window: &TaoWindowDispatcher) -> Result<(), String> {
    window.with_ui_window(|tao_window| {
        let hwnd = hwnd_of(tao_window)?;
        // SAFETY: `hwnd` is this live view's top-level window; only its
        // extended style bits change.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let style = (style | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
        }
        Ok(())
    })
}

/// Acceptance-only check: the process AppUserModelID is the host app id and
/// a skip-taskbar window has the tool-window style. The neutral facade has
/// already compared the portable getters.
#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn verify_presentation(
    window: &TaoWindowDispatcher,
    _webview: Option<&wry::WebView>,
    expected: &crate::tauri::ExpectedPresentation<'_>,
) -> Result<(), String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::GetCurrentProcessExplicitAppUserModelID;

    let crate::tauri::ExpectedPresentation {
        app_id,
        decorations,
        transparent,
        skip_taskbar,
    } = expected;
    let _ = (decorations, transparent);
    if let Some(app_id) = app_id {
        // SAFETY: the returned string is owned by the caller and freed once.
        let actual = unsafe {
            let id = GetCurrentProcessExplicitAppUserModelID()
                .map_err(|error| format!("no AppUserModelID: {error}"))?;
            let text = id.to_string();
            CoTaskMemFree(Some(id.0 as *const _));
            text.map_err(|error| error.to_string())?
        };
        if actual != *app_id {
            return Err(format!("AppUserModelID {actual:?}, expected {app_id:?}"));
        }
    }
    window.with_ui_window(|tao_window| {
        let hwnd = hwnd_of(tao_window)?;
        // SAFETY: reads the live view's extended style.
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        let tool = style & WS_EX_TOOLWINDOW.0 as isize != 0;
        let app_window = style & WS_EX_APPWINDOW.0 as isize != 0;
        if *skip_taskbar && (!tool || app_window) {
            return Err(format!(
                "skip-taskbar window has extended style {style:#x} (tool={tool}, app-window={app_window})"
            ));
        }
        Ok(())
    })
}

/// Acceptance-only: tao's inner size is current here.
#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn client_logical_size(
    window: &TaoWindowDispatcher,
) -> Result<Option<(f64, f64)>, String> {
    let _ = window;
    Ok(None)
}
