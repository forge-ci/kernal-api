//! Linux (GTK/tao) half of the external webview's window presentation.
//!
//! The neutral facade validates every option before this module runs. The
//! application id becomes both the GTK application id that tao creates its
//! event loop with and GLib's program name. GTK 3 publishes the program name,
//! not the application id, as the Wayland `xdg_toplevel` app id, and derives
//! the X11 `WM_CLASS` from it at initialization, so both must be set before
//! the event loop initializes GTK. A window is made transparent through tao's
//! RGBA-visual path.

use tao::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event_loop::EventLoopBuilder;
use tao::monitor::MonitorHandle;
use tao::platform::unix::{
    EventLoopBuilderExtUnix as _, MonitorHandleExtUnix as _, WindowBuilderExtUnix as _,
    WindowExtUnix as _,
};
use tao::window::{Window, WindowBuilder};

use crate::tauri::runtime::TaoWindowDispatcher;

/// Configure the GTK/tao event loop with the validated application id, if any.
///
/// Call once, on the UI thread, immediately before the event loop is created.
/// With an id, this sets GLib's process-wide program name to it; the host owns
/// the process's only GTK event loop, so no other toolkit user is renamed.
pub(crate) fn configure_event_loop<T: 'static>(
    builder: &mut EventLoopBuilder<T>,
    app_id: Option<&str>,
) -> Result<(), String> {
    if let Some(app_id) = app_id {
        gtk::glib::set_prgname(Some(app_id));
        builder.with_app_id(app_id);
    }
    Ok(())
}

/// Whether this display's compositor alone places and stacks windows. Call
/// on the UI thread after the event loop has initialized GTK.
pub(crate) fn display_places_windows() -> bool {
    use gtk::glib::prelude::ObjectExt as _;

    gtk::gdk::Display::default()
        .is_some_and(|display| compositor_places_windows(display.type_().name()))
}

/// Wayland (xdg-shell) gives a client no say in position or stacking, and
/// KWin, Mutter and wlroots ignore GTK's keep-above and skip-taskbar hints
/// there. X11 and Broadway let the client ask.
fn compositor_places_windows(display_type: &str) -> bool {
    display_type == "GdkWaylandDisplay"
}

/// Request skip-taskbar at GTK window creation time.
pub(crate) fn configure_skip_taskbar(builder: WindowBuilder, skip: bool) -> WindowBuilder {
    builder.with_skip_taskbar(skip)
}

/// Update the GTK skip-taskbar hint on a live window.
pub(crate) fn set_window_skip_taskbar(window: &Window, skip: bool) -> Result<(), String> {
    window
        .set_skip_taskbar(skip)
        .map_err(|error| error.to_string())
}

/// GTK keeps the skip-taskbar hint tao set at creation across hide and show,
/// so there is nothing to re-assert.
pub(crate) fn exclude_from_taskbar(window: &TaoWindowDispatcher) -> Result<(), String> {
    let _ = window;
    Ok(())
}

/// Request an RGBA visual and an app-paintable GTK window.
pub(crate) fn transparent_window(builder: WindowBuilder, transparent: bool) -> WindowBuilder {
    builder.with_transparent(transparent)
}

/// Read GDK's usable monitor work area in physical pixels.
pub(crate) fn monitor_work_area(
    monitor: &MonitorHandle,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    use gtk::prelude::MonitorExt as _;

    let rect = monitor.gdk_monitor().workarea();
    let scale = monitor.scale_factor();
    let width = u32::try_from(rect.width()).unwrap_or(0);
    let height = u32::try_from(rect.height()).unwrap_or(0);
    (
        LogicalPosition::new(rect.x(), rect.y()).to_physical(scale),
        LogicalSize::new(width, height).to_physical(scale),
    )
}

/// Attach a Wry webview to the Tao GTK window's default vertical box and
/// apply the Linux WebKitGTK isolation and permission policy.
pub(crate) fn build_webview(
    window: &TaoWindowDispatcher,
    builder: wry::WebViewBuilder<'_>,
    permissions: crate::tauri::WebviewPermissions,
    bootstrap_source: Option<&str>,
) -> Result<wry::WebView, String> {
    use wry::{WebViewBuilderExtUnix as _, WebViewExtUnix as _};

    crate::tauri::linux_webkitgtk::ensure_font_dpi();
    window.with_ui_window(|tao_window| {
        let vbox = tao_window
            .default_vbox()
            .ok_or_else(|| "GTK window has no default vbox".to_owned())?;
        let webview = builder.build_gtk(vbox).map_err(|error| error.to_string())?;
        crate::tauri::linux_webkitgtk::remove_host_bridge(&webview.webview())
            .map_err(|error| error.to_string())?;
        if let Some(source) = bootstrap_source {
            crate::tauri::linux_webkitgtk::install_page_bootstrap(&webview.webview(), source)
                .map_err(|error| error.to_string())?;
        }
        crate::tauri::linux_webkitgtk::configure_permissions(&webview.webview(), permissions);
        Ok(webview)
    })
}

/// Acceptance-only check, run on the UI thread, that each requested option
/// reached the GTK window and WebKit view. Returns a description on mismatch.
#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn verify_presentation(
    window: &TaoWindowDispatcher,
    webview: Option<&wry::WebView>,
    expected: &crate::tauri::ExpectedPresentation<'_>,
) -> Result<(), String> {
    use gtk::prelude::{GtkWindowExt, WidgetExt};
    use webkit2gtk::WebViewExt as _;
    use wry::WebViewExtUnix as _;

    window.with_ui_window(|tao_window| {
        let gtk_window = tao_window.gtk_window();
        let app_id = gtk_window
            .application()
            .and_then(|application| gio::prelude::ApplicationExt::application_id(&application))
            .map(|id| id.to_string());
        if app_id.as_deref() != expected.app_id {
            return Err(format!(
                "GTK application id {app_id:?}, expected {:?}",
                expected.app_id
            ));
        }
        if let Some(expected_id) = expected.app_id {
            // GTK 3 sends this, not the application id, as the Wayland app id.
            let program = gtk::glib::prgname();
            if program.as_deref() != Some(expected_id) {
                return Err(format!(
                    "GLib program name {program:?}, expected {expected_id:?}"
                ));
            }
        }
        if gtk_window.is_decorated() != expected.decorations {
            return Err(format!(
                "GTK decorated={}, expected {}",
                gtk_window.is_decorated(),
                expected.decorations
            ));
        }
        if gtk_window.skips_taskbar_hint() != expected.skip_taskbar {
            return Err(format!(
                "GTK skip-taskbar hint={}, expected {}",
                gtk_window.skips_taskbar_hint(),
                expected.skip_taskbar
            ));
        }
        if expected.transparent {
            if !gtk_window.is_app_paintable() {
                return Err("transparent GTK window is not app-paintable".into());
            }
            let rgba = gtk_window
                .visual()
                .is_some_and(|visual| visual.depth() == 32);
            let screen_has_rgba = GtkWindowExt::screen(gtk_window)
                .and_then(|screen| screen.rgba_visual())
                .is_some();
            if screen_has_rgba && !rgba {
                return Err("transparent GTK window did not receive the RGBA visual".into());
            }
            let webview = webview.ok_or("transparent window has no WebKit view")?;
            let background = webview.webview().background_color();
            if background.alpha() != 0.0 {
                return Err(format!(
                    "transparent WebKit view has background alpha {}",
                    background.alpha()
                ));
            }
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

#[cfg(test)]
mod tests {
    #[test]
    fn only_wayland_displays_leave_placement_to_the_compositor() {
        assert!(super::compositor_places_windows("GdkWaylandDisplay"));
        for client_placed in ["GdkX11Display", "GdkBroadwayDisplay", ""] {
            assert!(!super::compositor_places_windows(client_placed));
        }
    }
}
