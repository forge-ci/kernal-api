//! macOS half of the external webview's window presentation.
//!
//! A macOS application id is the bundle identifier, fixed by `Info.plist`
//! for a bundled app and absent for a bare executable; it cannot be changed
//! at run time, so a validated app id is accepted and not applied here.
//! Keep-above is tao's floating window level. Taskbar exclusion has no
//! per-window form: it switches the application to the accessory activation
//! policy (no Dock icon, no menu bar). A transparent NSWindow needs Tauri's
//! `macos-private-api` feature, which this crate does not enable; only the
//! WKWebView background is made transparent.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSScreen};
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event_loop::EventLoopBuilder;
use tao::monitor::MonitorHandle;
use tao::platform::macos::MonitorHandleExtMacOS as _;
use tao::window::{Window, WindowBuilder};

use crate::tauri::runtime::TaoWindowDispatcher;

/// Configure the event loop. The app id has no macOS effect.
pub(crate) fn configure_event_loop<T: 'static>(
    builder: &mut EventLoopBuilder<T>,
    app_id: Option<&str>,
) -> Result<(), String> {
    let _ = (builder, app_id);
    Ok(())
}

/// AppKit lets the application place and stack its windows.
pub(crate) fn display_places_windows() -> bool {
    false
}

/// Taskbar exclusion on macOS is process-wide via `exclude_from_taskbar`.
pub(crate) fn configure_skip_taskbar(builder: WindowBuilder, skip: bool) -> WindowBuilder {
    let _ = skip;
    builder
}

/// Taskbar exclusion on macOS is process-wide via `exclude_from_taskbar`.
pub(crate) fn set_window_skip_taskbar(window: &Window, skip: bool) -> Result<(), String> {
    let _ = (window, skip);
    Ok(())
}

/// Window-level transparency is unavailable without the private API.
pub(crate) fn transparent_window(builder: WindowBuilder, transparent: bool) -> WindowBuilder {
    let _ = transparent;
    builder
}

/// Read `NSScreen::visibleFrame` in physical top-left coordinates.
pub(crate) fn monitor_work_area(
    monitor: &MonitorHandle,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    if let Some(ns_screen) = monitor.ns_screen() {
        // SAFETY: tao returns a valid `NSScreen` pointer on the main thread.
        let ns_screen: &NSScreen = unsafe { &*ns_screen.cast() };
        let screen_frame = ns_screen.frame();
        let visible_frame = ns_screen.visibleFrame();
        let scale = monitor.scale_factor();
        let mut position = monitor.position().to_logical::<f64>(scale);
        position.x += visible_frame.origin.x - screen_frame.origin.x;
        position.y += (screen_frame.origin.y + screen_frame.size.height)
            - (visible_frame.origin.y + visible_frame.size.height);
        (
            position.to_physical(scale),
            LogicalSize::new(visible_frame.size.width, visible_frame.size.height)
                .to_physical(scale),
        )
    } else {
        (monitor.position(), monitor.size())
    }
}

/// Attach a Wry webview to the live Tao window on the main thread.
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

/// Acceptance-only: Wry replaces the window's content view with its own
/// parent view, so tao's inner size measures a detached view and stays at
/// the creation size. Measure the live content view instead.
#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn client_logical_size(
    window: &TaoWindowDispatcher,
) -> Result<Option<(f64, f64)>, String> {
    use objc2_app_kit::NSView;
    use wry::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

    window.with_ui_window(|tao_window| {
        let handle = tao_window
            .window_handle()
            .map_err(|error| error.to_string())?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return Err("unexpected native window handle".into());
        };
        // SAFETY: the AppKit handle's `ns_view` is this live window's view, and
        // this runs on the main thread that owns it.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let content = view
            .window()
            .and_then(|window| window.contentView())
            .ok_or("the view has no window content view")?;
        let size = content.frame().size;
        Ok(Some((size.width, size.height)))
    })
}

/// Hide the application from the Dock and the app switcher. Runs on the
/// main thread (inside an event-loop closure); the policy is process-wide
/// and stays in effect until the process exits.
pub(crate) fn exclude_from_taskbar(window: &TaoWindowDispatcher) -> Result<(), String> {
    let _ = window;
    let main_thread = MainThreadMarker::new()
        .ok_or("the activation policy can only change on the main thread")?;
    let application = NSApplication::sharedApplication(main_thread);
    if application.activationPolicy() == NSApplicationActivationPolicy::Accessory
        || application.setActivationPolicy(NSApplicationActivationPolicy::Accessory)
    {
        Ok(())
    } else {
        Err("AppKit refused the accessory activation policy".into())
    }
}

/// Acceptance-only check, run on the main thread: a skip-taskbar window has
/// switched the application to the accessory activation policy. The neutral
/// facade has already compared the portable getters.
#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn verify_presentation(
    _window: &TaoWindowDispatcher,
    _webview: Option<&wry::WebView>,
    expected: &crate::tauri::ExpectedPresentation<'_>,
) -> Result<(), String> {
    // The app id, decorations and transparency have no further AppKit
    // evidence here; the request is still recorded.
    let crate::tauri::ExpectedPresentation {
        app_id,
        decorations,
        transparent,
        skip_taskbar,
    } = expected;
    let _ = (app_id, decorations, transparent);
    if *skip_taskbar {
        let main_thread =
            MainThreadMarker::new().ok_or("presentation check ran off the main thread")?;
        let policy = NSApplication::sharedApplication(main_thread).activationPolicy();
        if policy != NSApplicationActivationPolicy::Accessory {
            return Err(format!(
                "skip-taskbar window left the activation policy at {policy:?}"
            ));
        }
    }
    Ok(())
}
