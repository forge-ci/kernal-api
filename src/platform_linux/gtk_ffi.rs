//! Direct C ABI bindings for GTK 3, GDK 3, GLib, GObject, GIO, Cairo, and
//! WebKit2GTK 4.1 on Linux.
//!
//! Linked privately by `build.rs` when `tauri-webview` is enabled on Linux,
//! eliminating the `tao`, `wry`, `gtk`, `webkit2gtk`, `gio`, `cairo-rs`, and
//! `soup3-sys` Rust binding crates (and their `system-deps 7` duplicate).

#![allow(
    dead_code,
    non_camel_case_types,
    reason = "minimal C ABI surface matching system GTK3/WebKit2GTK headers"
)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::{c_char, c_double, c_int, c_uchar, c_uint, c_ulong, c_void, CStr, CString};
use std::path::Path;

pub(crate) type gboolean = c_int;
pub(crate) type gint = c_int;
pub(crate) type guint = c_uint;
pub(crate) type gulong = c_ulong;
pub(crate) type gdouble = c_double;
pub(crate) type GType = usize;

pub(crate) const G_APPLICATION_NON_UNIQUE: guint = 1 << 5;
pub(crate) const GTK_WINDOW_TOPLEVEL: c_int = 0;

pub(crate) const WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION: c_int = 0;
pub(crate) const WEBKIT_POLICY_DECISION_TYPE_NEW_WINDOW_ACTION: c_int = 1;
pub(crate) const WEBKIT_POLICY_DECISION_TYPE_RESPONSE: c_int = 2;

pub(crate) const WEBKIT_AUTOPLAY_ALLOW: c_int = 0;
pub(crate) const WEBKIT_LOAD_FINISHED: c_int = 3;
pub(crate) const WEBKIT_USER_CONTENT_INJECT_TOP_FRAME: c_int = 1;
pub(crate) const WEBKIT_USER_SCRIPT_INJECT_AT_DOCUMENT_START: c_int = 0;
pub(crate) const WEBKIT_SNAPSHOT_REGION_VISIBLE: c_int = 0;
pub(crate) const WEBKIT_SNAPSHOT_OPTIONS_NONE: c_int = 0;

pub(crate) const CAIRO_STATUS_SUCCESS: c_int = 0;
pub(crate) const CAIRO_STATUS_WRITE_ERROR: c_int = 11;
pub(crate) const CAIRO_STATUS_READ_ERROR: c_int = 10;
pub(crate) const CAIRO_FORMAT_ARGB32: c_int = 0;
pub(crate) const CAIRO_SURFACE_TYPE_IMAGE: c_int = 0;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GdkRectangle {
    pub(crate) x: c_int,
    pub(crate) y: c_int,
    pub(crate) width: c_int,
    pub(crate) height: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GdkRGBA {
    pub(crate) red: gdouble,
    pub(crate) green: gdouble,
    pub(crate) blue: gdouble,
    pub(crate) alpha: gdouble,
}

#[repr(C)]
pub(crate) struct GTypeClass {
    pub(crate) g_type: GType,
}

#[repr(C)]
pub(crate) struct GTypeInstance {
    pub(crate) g_class: *mut GTypeClass,
}

pub(crate) type GSourceFunc = unsafe extern "C" fn(*mut c_void) -> gboolean;
pub(crate) type GDestroyNotify = unsafe extern "C" fn(*mut c_void);
pub(crate) type GCallback = unsafe extern "C" fn();
pub(crate) type GAsyncReadyCallback = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
pub(crate) type CairoWriteFunc = unsafe extern "C" fn(*mut c_void, *const c_uchar, c_uint) -> c_int;
pub(crate) type CairoReadFunc = unsafe extern "C" fn(*mut c_void, *mut c_uchar, c_uint) -> c_int;

unsafe extern "C" {
    // GLib
    pub(crate) fn g_set_prgname(prgname: *const c_char);
    pub(crate) fn g_get_prgname() -> *const c_char;
    pub(crate) fn g_main_loop_new(context: *mut c_void, is_running: gboolean) -> *mut c_void;
    pub(crate) fn g_main_loop_run(loop_: *mut c_void);
    pub(crate) fn g_main_loop_quit(loop_: *mut c_void);
    pub(crate) fn g_main_loop_unref(loop_: *mut c_void);
    pub(crate) fn g_idle_add_full(
        priority: gint,
        function: GSourceFunc,
        data: *mut c_void,
        notify: Option<GDestroyNotify>,
    ) -> guint;
    pub(crate) fn g_error_free(error: *mut c_void);

    // GObject
    pub(crate) fn g_object_new(
        object_type: GType,
        first_property: *const c_char,
        ...
    ) -> *mut c_void;
    pub(crate) fn g_object_ref(object: *mut c_void) -> *mut c_void;
    pub(crate) fn g_object_ref_sink(object: *mut c_void) -> *mut c_void;
    pub(crate) fn g_object_unref(object: *mut c_void);
    pub(crate) fn g_object_get(object: *mut c_void, first_property_name: *const c_char, ...);
    pub(crate) fn g_object_set(object: *mut c_void, first_property_name: *const c_char, ...);
    pub(crate) fn g_signal_connect_data(
        instance: *mut c_void,
        detailed_signal: *const c_char,
        c_handler: GCallback,
        data: *mut c_void,
        destroy_data: Option<GDestroyNotify>,
        connect_flags: c_int,
    ) -> gulong;
    pub(crate) fn g_type_name(gtype: GType) -> *const c_char;
    pub(crate) fn g_type_check_instance_is_a(
        instance: *mut GTypeInstance,
        iface_type: GType,
    ) -> gboolean;

    // GIO
    pub(crate) fn g_application_register(
        application: *mut c_void,
        cancellable: *mut c_void,
        error: *mut *mut c_void,
    ) -> gboolean;
    pub(crate) fn g_application_get_application_id(application: *mut c_void) -> *const c_char;
    pub(crate) fn g_cancellable_new() -> *mut c_void;
    pub(crate) fn g_cancellable_cancel(cancellable: *mut c_void);
    pub(crate) fn g_cancellable_is_cancelled(cancellable: *mut c_void) -> gboolean;

    // GDK 3
    pub(crate) fn gdk_display_get_default() -> *mut c_void;
    pub(crate) fn gdk_display_get_n_monitors(display: *mut c_void) -> c_int;
    pub(crate) fn gdk_display_get_monitor(display: *mut c_void, monitor_num: c_int) -> *mut c_void;
    pub(crate) fn gdk_display_get_primary_monitor(display: *mut c_void) -> *mut c_void;
    pub(crate) fn gdk_monitor_get_geometry(monitor: *mut c_void, geometry: *mut GdkRectangle);
    pub(crate) fn gdk_monitor_get_workarea(monitor: *mut c_void, workarea: *mut GdkRectangle);
    pub(crate) fn gdk_monitor_get_scale_factor(monitor: *mut c_void) -> c_int;
    pub(crate) fn gdk_screen_get_default() -> *mut c_void;
    pub(crate) fn gdk_screen_set_resolution(screen: *mut c_void, dpi: gdouble);
    pub(crate) fn gdk_screen_get_rgba_visual(screen: *mut c_void) -> *mut c_void;
    pub(crate) fn gdk_visual_get_depth(visual: *mut c_void) -> c_int;

    // GTK 3
    pub(crate) fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
    pub(crate) fn gtk_events_pending() -> gboolean;
    pub(crate) fn gtk_main_iteration_do(blocking: gboolean) -> gboolean;
    pub(crate) fn gtk_settings_get_default() -> *mut c_void;
    pub(crate) fn gtk_application_new(application_id: *const c_char, flags: guint) -> *mut c_void;
    pub(crate) fn gtk_application_window_new(application: *mut c_void) -> *mut c_void;
    pub(crate) fn gtk_window_new(window_type: c_int) -> *mut c_void;
    pub(crate) fn gtk_window_get_application(window: *mut c_void) -> *mut c_void;
    pub(crate) fn gtk_window_set_title(window: *mut c_void, title: *const c_char);
    pub(crate) fn gtk_window_get_title(window: *mut c_void) -> *const c_char;
    pub(crate) fn gtk_window_set_default_size(window: *mut c_void, width: gint, height: gint);
    pub(crate) fn gtk_window_resize(window: *mut c_void, width: gint, height: gint);
    pub(crate) fn gtk_window_get_size(window: *mut c_void, width: *mut gint, height: *mut gint);
    pub(crate) fn gtk_window_move(window: *mut c_void, x: gint, y: gint);
    pub(crate) fn gtk_window_get_position(
        window: *mut c_void,
        root_x: *mut gint,
        root_y: *mut gint,
    );
    pub(crate) fn gtk_window_set_decorated(window: *mut c_void, setting: gboolean);
    pub(crate) fn gtk_window_get_focus(window: *mut c_void) -> *mut c_void;
    pub(crate) fn gtk_window_get_decorated(window: *mut c_void) -> gboolean;
    pub(crate) fn gtk_window_set_keep_above(window: *mut c_void, setting: gboolean);
    pub(crate) fn gtk_window_set_skip_taskbar_hint(window: *mut c_void, setting: gboolean);
    pub(crate) fn gtk_window_get_skip_taskbar_hint(window: *mut c_void) -> gboolean;
    pub(crate) fn gtk_window_present(window: *mut c_void);
    pub(crate) fn gtk_window_get_screen(window: *mut c_void) -> *mut c_void;
    pub(crate) fn gtk_container_add(container: *mut c_void, widget: *mut c_void);
    pub(crate) fn gtk_widget_set_visual(widget: *mut c_void, visual: *mut c_void);
    pub(crate) fn gtk_widget_get_visual(widget: *mut c_void) -> *mut c_void;
    pub(crate) fn gtk_widget_set_app_paintable(widget: *mut c_void, app_paintable: gboolean);
    pub(crate) fn gtk_widget_get_app_paintable(widget: *mut c_void) -> gboolean;
    pub(crate) fn gtk_widget_show_all(widget: *mut c_void);
    pub(crate) fn gtk_widget_grab_focus(widget: *mut c_void);
    pub(crate) fn gtk_widget_hide(widget: *mut c_void);
    pub(crate) fn gtk_widget_get_visible(widget: *mut c_void) -> gboolean;
    pub(crate) fn gtk_widget_destroy(widget: *mut c_void);
    pub(crate) fn gtk_widget_get_scale_factor(widget: *mut c_void) -> gint;
    pub(crate) fn gtk_widget_get_allocated_width(widget: *mut c_void) -> gint;
    pub(crate) fn gtk_widget_get_allocated_height(widget: *mut c_void) -> gint;

    // Cairo
    pub(crate) fn cairo_surface_get_type(surface: *mut c_void) -> c_int;
    pub(crate) fn cairo_surface_destroy(surface: *mut c_void);
    pub(crate) fn cairo_surface_status(surface: *mut c_void) -> c_int;
    pub(crate) fn cairo_image_surface_create(
        format: c_int,
        width: c_int,
        height: c_int,
    ) -> *mut c_void;
    pub(crate) fn cairo_image_surface_get_width(surface: *mut c_void) -> c_int;
    pub(crate) fn cairo_image_surface_get_height(surface: *mut c_void) -> c_int;
    pub(crate) fn cairo_image_surface_get_stride(surface: *mut c_void) -> c_int;
    pub(crate) fn cairo_image_surface_get_data(surface: *mut c_void) -> *mut c_uchar;
    pub(crate) fn cairo_surface_flush(surface: *mut c_void);
    pub(crate) fn cairo_surface_write_to_png_stream(
        surface: *mut c_void,
        write_func: CairoWriteFunc,
        closure: *mut c_void,
    ) -> c_int;
    pub(crate) fn cairo_image_surface_create_from_png_stream(
        read_func: CairoReadFunc,
        closure: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn cairo_create(target: *mut c_void) -> *mut c_void;
    pub(crate) fn cairo_set_source_rgb(cr: *mut c_void, r: c_double, g: c_double, b: c_double);
    pub(crate) fn cairo_paint(cr: *mut c_void);
    pub(crate) fn cairo_destroy(cr: *mut c_void);

    // WebKit2GTK 4.1
    pub(crate) fn webkit_web_context_new_ephemeral() -> *mut c_void;
    pub(crate) fn webkit_web_view_get_type() -> GType;
    pub(crate) fn webkit_website_policies_new_with_policies(
        first_policy: *const c_char,
        ...
    ) -> *mut c_void;
    pub(crate) fn webkit_web_view_load_uri(web_view: *mut c_void, uri: *const c_char);
    pub(crate) fn webkit_web_view_load_html(
        web_view: *mut c_void,
        content: *const c_char,
        base_uri: *const c_char,
    );
    pub(crate) fn webkit_web_view_get_uri(web_view: *mut c_void) -> *const c_char;
    pub(crate) fn webkit_web_view_get_website_policies(web_view: *mut c_void) -> *mut c_void;
    pub(crate) fn webkit_website_policies_get_autoplay_policy(policies: *mut c_void) -> c_int;
    pub(crate) fn webkit_web_view_get_settings(web_view: *mut c_void) -> *mut c_void;
    pub(crate) fn webkit_web_view_get_user_content_manager(web_view: *mut c_void) -> *mut c_void;
    pub(crate) fn webkit_web_view_set_background_color(web_view: *mut c_void, rgba: *const GdkRGBA);
    pub(crate) fn webkit_web_view_get_background_color(web_view: *mut c_void, rgba: *mut GdkRGBA);
    pub(crate) fn webkit_web_view_get_snapshot(
        web_view: *mut c_void,
        region: c_int,
        options: c_int,
        cancellable: *mut c_void,
        callback: GAsyncReadyCallback,
        user_data: *mut c_void,
    );
    pub(crate) fn webkit_web_view_get_snapshot_finish(
        web_view: *mut c_void,
        result: *mut c_void,
        error: *mut *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn webkit_settings_set_enable_developer_extras(
        settings: *mut c_void,
        enabled: gboolean,
    );
    pub(crate) fn webkit_settings_set_javascript_can_access_clipboard(
        settings: *mut c_void,
        enabled: gboolean,
    );
    pub(crate) fn webkit_settings_set_enable_media_stream(settings: *mut c_void, enabled: gboolean);
    pub(crate) fn webkit_settings_set_enable_webaudio(settings: *mut c_void, enabled: gboolean);
    pub(crate) fn webkit_user_script_new(
        source: *const c_char,
        injected_frames: c_int,
        injection_time: c_int,
        allow_list: *const *const c_char,
        block_list: *const *const c_char,
    ) -> *mut c_void;
    pub(crate) fn webkit_user_script_unref(user_script: *mut c_void);
    pub(crate) fn webkit_user_content_manager_add_script(manager: *mut c_void, script: *mut c_void);
    pub(crate) fn webkit_user_content_manager_remove_all_scripts(manager: *mut c_void);
    pub(crate) fn webkit_policy_decision_use(decision: *mut c_void);
    pub(crate) fn webkit_policy_decision_ignore(decision: *mut c_void);
    pub(crate) fn webkit_navigation_policy_decision_get_navigation_action(
        decision: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn webkit_navigation_action_get_request(action: *mut c_void) -> *mut c_void;
    pub(crate) fn webkit_uri_request_get_uri(request: *mut c_void) -> *const c_char;
    pub(crate) fn webkit_response_policy_decision_is_mime_type_supported(
        decision: *mut c_void,
    ) -> gboolean;
    pub(crate) fn webkit_user_media_permission_request_get_type() -> GType;
    pub(crate) fn webkit_permission_request_allow(request: *mut c_void);
}

pub(crate) fn to_cstring(s: &str) -> Result<CString, String> {
    CString::new(s).map_err(|_| "string contains interior NUL byte".to_owned())
}

pub(crate) unsafe fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

pub(crate) unsafe fn g_object_type_name(object: *mut c_void) -> Option<String> {
    if object.is_null() {
        return None;
    }
    let inst = object.cast::<GTypeInstance>();
    let class = unsafe { (*inst).g_class };
    if class.is_null() {
        return None;
    }
    let name = unsafe { g_type_name((*class).g_type) };
    unsafe { cstr_to_string(name) }
}

/// GTK-thread-owned correction of desktop DPI without cumulative scaling.
#[derive(Default)]
pub(crate) struct DpiCorrection {
    original: Option<i32>,
    applied: Option<i32>,
}

impl DpiCorrection {
    pub(crate) fn update(&mut self, current: i32, scale: i32) -> i32 {
        if self.applied != Some(current) {
            self.original = Some(current);
        }
        let original = self.original.unwrap_or(current);
        let applied = if original <= 0 {
            96 * 1024
        } else {
            (original / scale.max(1)).max(1)
        };
        self.applied = Some(applied);
        applied
    }
}

thread_local! {
    static DPI: RefCell<Option<(*mut c_void, DpiCorrection)>> = const { RefCell::new(None) };
}

/// Correct page DPI on the GTK thread without repeatedly dividing our own
/// previous write.
pub(crate) fn ensure_font_dpi() {
    // SAFETY: called on the GTK UI thread after GTK initialization.
    unsafe {
        let settings = gtk_settings_get_default();
        if settings.is_null() {
            return;
        }
        let mut desktop_dpi: gint = -1;
        g_object_get(
            settings,
            c"gtk-xft-dpi".as_ptr(),
            &mut desktop_dpi as *mut gint,
            std::ptr::null::<c_void>(),
        );
        let display = gdk_display_get_default();
        let integer_scale = if !display.is_null() {
            let mut monitor = gdk_display_get_primary_monitor(display);
            if monitor.is_null() {
                monitor = gdk_display_get_monitor(display, 0);
            }
            if !monitor.is_null() {
                gdk_monitor_get_scale_factor(monitor)
            } else {
                1
            }
        } else {
            1
        };
        let effective_dpi = DPI.with(|state| {
            let mut state = state.borrow_mut();
            if state
                .as_ref()
                .is_some_and(|(previous, _)| *previous != settings)
            {
                *state = None;
            }
            let (_, correction) = state.get_or_insert_with(|| (settings, DpiCorrection::default()));
            correction.update(desktop_dpi, integer_scale)
        });
        if desktop_dpi != effective_dpi {
            g_object_set(
                settings,
                c"gtk-xft-dpi".as_ptr(),
                effective_dpi,
                std::ptr::null::<c_void>(),
            );
        }
        let screen = gdk_screen_get_default();
        if !screen.is_null() {
            gdk_screen_set_resolution(screen, f64::from(effective_dpi) / 1024.0);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HostFacts {
    nvidia: bool,
    x11_backend: bool,
    already_set: Vec<String>,
}

fn environment_overrides(facts: &HostFacts) -> BTreeMap<&'static str, &'static str> {
    let mut result = BTreeMap::new();
    let mut set = |key, value| {
        if !facts.already_set.iter().any(|present| present == key) {
            result.insert(key, value);
        }
    };
    set("JSC_useSharedArrayBuffer", "1");
    if facts.nvidia {
        set("__NV_DISABLE_EXPLICIT_SYNC", "1");
        if facts.x11_backend {
            set("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }
    result
}

fn detect_host() -> HostFacts {
    let gdk_backend = std::env::var("GDK_BACKEND").unwrap_or_default();
    let x11_backend = if gdk_backend.is_empty() {
        std::env::var_os("WAYLAND_DISPLAY").is_none()
    } else {
        gdk_backend
            .split(',')
            .next()
            .is_some_and(|backend| backend.trim().eq_ignore_ascii_case("x11"))
    };
    let already_set = [
        "JSC_useSharedArrayBuffer",
        "__NV_DISABLE_EXPLICIT_SYNC",
        "WEBKIT_DISABLE_DMABUF_RENDERER",
    ]
    .into_iter()
    .filter(|key| std::env::var_os(key).is_some())
    .map(str::to_owned)
    .collect();
    HostFacts {
        nvidia: Path::new("/proc/driver/nvidia/version").exists()
            || Path::new("/sys/module/nvidia").exists(),
        x11_backend,
        already_set,
    }
}

/// Must run before WebKitGTK initializes. Existing user values win.
pub(crate) fn prepare_renderer_environment() {
    for (key, value) in environment_overrides(&detect_host()) {
        // SAFETY: runs on the UI thread before WebKitGTK starts renderer processes.
        unsafe { std::env::set_var(key, value) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(nvidia: bool, x11_backend: bool, already_set: &[&str]) -> HostFacts {
        HostFacts {
            nvidia,
            x11_backend,
            already_set: already_set
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
        }
    }

    #[test]
    fn environment_decision_table_preserves_user_values() {
        assert_eq!(
            environment_overrides(&facts(false, false, &[])),
            BTreeMap::from([("JSC_useSharedArrayBuffer", "1")])
        );
        let x11_nvidia = environment_overrides(&facts(true, true, &[]));
        assert_eq!(x11_nvidia.get("__NV_DISABLE_EXPLICIT_SYNC"), Some(&"1"));
        assert_eq!(x11_nvidia.get("WEBKIT_DISABLE_DMABUF_RENDERER"), Some(&"1"));
        assert!(!environment_overrides(&facts(true, false, &[]))
            .contains_key("WEBKIT_DISABLE_DMABUF_RENDERER"));
        assert!(!environment_overrides(&facts(
            true,
            true,
            &["JSC_useSharedArrayBuffer", "WEBKIT_DISABLE_DMABUF_RENDERER"],
        ))
        .contains_key("JSC_useSharedArrayBuffer"));
    }

    #[test]
    fn repeated_views_and_scale_changes_use_original_desktop_dpi() {
        let mut correction = DpiCorrection::default();
        assert_eq!(correction.update(172_032, 2), 86_016);
        assert_eq!(correction.update(86_016, 2), 86_016);
        assert_eq!(correction.update(86_016, 1), 172_032);
        assert_eq!(correction.update(172_032, 2), 86_016);
    }

    #[test]
    fn observed_desktop_changes_replace_original_dpi() {
        let mut correction = DpiCorrection::default();
        assert_eq!(correction.update(172_032, 2), 86_016);
        assert_eq!(correction.update(196_608, 2), 98_304);
        assert_eq!(correction.update(98_304, 2), 98_304);
    }

    #[test]
    fn unknown_dpi_keeps_fallback_across_views() {
        let mut correction = DpiCorrection::default();
        assert_eq!(correction.update(-1, 2), 98_304);
        assert_eq!(correction.update(98_304, 2), 98_304);
        assert_eq!(correction.update(0, 1), 98_304);
    }
}
