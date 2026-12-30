//! Linux (direct GTK 3 + WebKit2GTK 4.1 C ABI) host for external webviews.
//!
//! Eliminates `tao`, `wry`, and the `gtk`/`webkit2gtk`/`gio`/`cairo-rs`
//! Rust binding crates while preserving the exact GTK application-id,
//! RGBA-visual transparency, DPI correction, and ephemeral WebKit2GTK
//! isolation contracts.

use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

use super::gtk_ffi as ffi;
use crate::tauri::runtime::{
    MonitorSnapshot, NativeWindowDispatcher, PhysicalPosition, PhysicalSize, WebviewConfig,
    WindowSpec,
};

thread_local! {
    static GTK_APP: RefCell<Option<*mut c_void>> = const { RefCell::new(None) };
    static MAIN_LOOP: Cell<*mut c_void> = const { Cell::new(std::ptr::null_mut()) };
}

pub(crate) fn prepare_renderer_environment() {
    ffi::prepare_renderer_environment();
}

pub(crate) struct PlatformLoop {
    main_loop: *mut c_void,
    exit_code: Arc<AtomicI32>,
    alive: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(crate) struct PlatformHandle {
    exit_code: Arc<AtomicI32>,
    alive: Arc<AtomicBool>,
}

unsafe extern "C" fn run_idle_task(data: *mut c_void) -> ffi::gboolean {
    let task: Box<Box<dyn FnOnce() + Send>> = unsafe { Box::from_raw(data.cast()) };
    task();
    0 // G_SOURCE_REMOVE
}

impl PlatformLoop {
    pub(crate) fn new(app_id: Option<&str>) -> Result<(Self, PlatformHandle), String> {
        // SAFETY: runs on the UI thread before any GTK widgets exist.
        unsafe {
            if let Some(id) = app_id {
                let c_id = ffi::to_cstring(id)?;
                ffi::g_set_prgname(c_id.as_ptr());
            }
            if ffi::gtk_init_check(std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
                return Err("GTK 3 failed to initialize display".into());
            }
            let app = if let Some(id) = app_id {
                let c_id = ffi::to_cstring(id)?;
                let app = ffi::gtk_application_new(c_id.as_ptr(), ffi::G_APPLICATION_NON_UNIQUE);
                if app.is_null() {
                    return Err("gtk_application_new returned null".into());
                }
                let mut err: *mut c_void = std::ptr::null_mut();
                let ok = ffi::g_application_register(app, std::ptr::null_mut(), &mut err);
                if !err.is_null() {
                    ffi::g_error_free(err);
                }
                if ok == 0 {
                    ffi::g_object_unref(app);
                    return Err("g_application_register failed".into());
                }
                Some(app)
            } else {
                None
            };
            GTK_APP.with(|slot| *slot.borrow_mut() = app);
            let main_loop = ffi::g_main_loop_new(std::ptr::null_mut(), 0);
            if main_loop.is_null() {
                return Err("g_main_loop_new returned null".into());
            }
            MAIN_LOOP.with(|slot| slot.set(main_loop));
            let exit_code = Arc::new(AtomicI32::new(0));
            let alive = Arc::new(AtomicBool::new(true));
            let handle = PlatformHandle {
                exit_code: Arc::clone(&exit_code),
                alive: Arc::clone(&alive),
            };
            Ok((
                Self {
                    main_loop,
                    exit_code,
                    alive,
                },
                handle,
            ))
        }
    }

    pub(crate) fn run(self) -> i32 {
        // SAFETY: `self.main_loop` is owned by this thread until `run` returns.
        unsafe {
            ffi::g_main_loop_run(self.main_loop);
            self.alive.store(false, Ordering::Release);
            MAIN_LOOP.with(|slot| slot.set(std::ptr::null_mut()));
            ffi::g_main_loop_unref(self.main_loop);
            GTK_APP.with(|slot| {
                if let Some(app) = slot.borrow_mut().take() {
                    ffi::g_object_unref(app);
                }
            });
        }
        self.exit_code.load(Ordering::Acquire)
    }
}

impl PlatformHandle {
    pub(crate) fn post(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        if !self.alive.load(Ordering::Acquire) {
            return Err("event loop closed".into());
        }
        let boxed: *mut Box<dyn FnOnce() + Send> = Box::into_raw(Box::new(task));
        // SAFETY: `g_idle_add_full` is thread-safe in GLib and runs `run_idle_task`
        // once on the default main context, reclaiming `boxed`.
        let id = unsafe { ffi::g_idle_add_full(0, run_idle_task, boxed.cast(), None) };
        if id == 0 {
            drop(unsafe { Box::from_raw(boxed) });
            return Err("g_idle_add_full failed".into());
        }
        Ok(())
    }

    pub(crate) fn request_exit(&self, code: i32) -> Result<(), String> {
        self.exit_code.store(code, Ordering::Release);
        self.post(Box::new(|| {
            MAIN_LOOP.with(|slot| {
                let lp = slot.get();
                if !lp.is_null() {
                    // SAFETY: runs on the main loop thread while `lp` is live.
                    unsafe { ffi::g_main_loop_quit(lp) };
                }
            });
        }))
    }
}

/// Whether this display's compositor alone places and stacks windows.
pub(crate) fn display_places_windows() -> bool {
    // SAFETY: called on the UI thread after GTK initialization.
    let display = unsafe { ffi::gdk_display_get_default() };
    unsafe { ffi::g_object_type_name(display) }.is_some_and(|name| compositor_places_windows(&name))
}

fn compositor_places_windows(display_type: &str) -> bool {
    display_type == "GdkWaylandDisplay"
}

pub(crate) fn query_monitors() -> (Vec<MonitorSnapshot>, Option<MonitorSnapshot>) {
    // SAFETY: runs on the GTK UI thread.
    unsafe {
        let display = ffi::gdk_display_get_default();
        if display.is_null() {
            return (Vec::new(), None);
        }
        let n = ffi::gdk_display_get_n_monitors(display);
        let primary_ptr = ffi::gdk_display_get_primary_monitor(display);
        let mut monitors = Vec::with_capacity(usize::try_from(n.max(0)).unwrap_or(0));
        let mut primary = None;
        for i in 0..n {
            let mon = ffi::gdk_display_get_monitor(display, i);
            if mon.is_null() {
                continue;
            }
            let snap = snapshot_monitor(mon);
            if mon == primary_ptr {
                primary = Some(snap.clone());
            }
            monitors.push(snap);
        }
        (monitors, primary)
    }
}

unsafe fn snapshot_monitor(mon: *mut c_void) -> MonitorSnapshot {
    let mut geom = ffi::GdkRectangle::default();
    let mut work = ffi::GdkRectangle::default();
    unsafe {
        ffi::gdk_monitor_get_geometry(mon, &mut geom);
        ffi::gdk_monitor_get_workarea(mon, &mut work);
    }
    let scale = unsafe { ffi::gdk_monitor_get_scale_factor(mon) }.max(1);
    MonitorSnapshot {
        position: PhysicalPosition::new(geom.x.saturating_mul(scale), geom.y.saturating_mul(scale)),
        size: PhysicalSize::new(
            u32::try_from(geom.width.max(0))
                .unwrap_or(0)
                .saturating_mul(scale as u32),
            u32::try_from(geom.height.max(0))
                .unwrap_or(0)
                .saturating_mul(scale as u32),
        ),
        work_area_position: PhysicalPosition::new(
            work.x.saturating_mul(scale),
            work.y.saturating_mul(scale),
        ),
        work_area_size: PhysicalSize::new(
            u32::try_from(work.width.max(0))
                .unwrap_or(0)
                .saturating_mul(scale as u32),
            u32::try_from(work.height.max(0))
                .unwrap_or(0)
                .saturating_mul(scale as u32),
        ),
        scale_factor: f64::from(scale),
    }
}

unsafe extern "C" fn on_window_destroy(_widget: *mut c_void, data: *mut c_void) {
    let hook = unsafe { &mut *data.cast::<Option<Box<dyn FnOnce()>>>() };
    if let Some(f) = hook.take() {
        f();
    }
}

unsafe extern "C" fn drop_destroy_hook(data: *mut c_void) {
    drop(unsafe { Box::from_raw(data.cast::<Option<Box<dyn FnOnce()>>>()) });
}

pub(crate) struct NativeWindow {
    gtk_window: *mut c_void,
    #[allow(dead_code, reason = "read under tauri-webview-test-support")]
    always_on_top: Cell<bool>,
}

impl NativeWindow {
    pub(crate) fn create(spec: WindowSpec, on_destroy: Box<dyn FnOnce()>) -> Result<Self, String> {
        let title = ffi::to_cstring(&spec.title)?;
        // SAFETY: runs on the GTK UI thread.
        unsafe {
            let win = GTK_APP.with(|slot| match *slot.borrow() {
                Some(app) => ffi::gtk_application_window_new(app),
                None => ffi::gtk_window_new(ffi::GTK_WINDOW_TOPLEVEL),
            });
            if win.is_null() {
                return Err("failed to create GTK window".into());
            }
            ffi::g_object_ref_sink(win);
            ffi::gtk_window_set_title(win, title.as_ptr());
            let w = clamp_i32(spec.width);
            let h = clamp_i32(spec.height);
            ffi::gtk_window_set_default_size(win, w, h);
            ffi::gtk_window_set_decorated(win, c_int::from(spec.decorations));
            ffi::gtk_window_set_keep_above(win, c_int::from(spec.always_on_top));
            ffi::gtk_window_set_skip_taskbar_hint(win, c_int::from(spec.skip_taskbar));
            if let Some((x, y)) = spec.position {
                ffi::gtk_window_move(win, clamp_i32(x), clamp_i32(y));
            }
            if spec.transparent {
                let screen = ffi::gtk_window_get_screen(win);
                if !screen.is_null() {
                    let visual = ffi::gdk_screen_get_rgba_visual(screen);
                    if !visual.is_null() {
                        ffi::gtk_widget_set_visual(win, visual);
                    }
                }
                ffi::gtk_widget_set_app_paintable(win, 1);
            }
            let hook_ptr = Box::into_raw(Box::new(Some(on_destroy)));
            ffi::g_signal_connect_data(
                win,
                c"destroy".as_ptr(),
                std::mem::transmute::<unsafe extern "C" fn(*mut c_void, *mut c_void), ffi::GCallback>(
                    on_window_destroy,
                ),
                hook_ptr.cast(),
                Some(drop_destroy_hook),
                0,
            );
            ffi::gtk_widget_show_all(win);
            Ok(Self {
                gtk_window: win,
                always_on_top: Cell::new(spec.always_on_top),
            })
        }
    }

    pub(crate) fn close(&self) {
        // SAFETY: runs on the GTK UI thread.
        unsafe { ffi::gtk_widget_destroy(self.gtk_window) };
    }

    pub(crate) fn scale_factor(&self) -> f64 {
        // SAFETY: runs on the GTK UI thread.
        f64::from(unsafe { ffi::gtk_widget_get_scale_factor(self.gtk_window) }.max(1))
    }

    pub(crate) fn set_size(&self, width: f64, height: f64) {
        unsafe { ffi::gtk_window_resize(self.gtk_window, clamp_i32(width), clamp_i32(height)) };
    }

    pub(crate) fn set_position(&self, x: f64, y: f64) {
        unsafe { ffi::gtk_window_move(self.gtk_window, clamp_i32(x), clamp_i32(y)) };
    }

    pub(crate) fn show(&self) {
        unsafe { ffi::gtk_widget_show_all(self.gtk_window) };
    }

    pub(crate) fn hide(&self) {
        unsafe { ffi::gtk_widget_hide(self.gtk_window) };
    }

    pub(crate) fn set_focus(&self) {
        unsafe { ffi::gtk_window_present(self.gtk_window) };
    }

    pub(crate) fn set_skip_taskbar(&self, skip: bool) {
        unsafe { ffi::gtk_window_set_skip_taskbar_hint(self.gtk_window, c_int::from(skip)) };
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn title(&self) -> String {
        unsafe { ffi::cstr_to_string(ffi::gtk_window_get_title(self.gtk_window)) }
            .unwrap_or_default()
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn inner_size(&self) -> PhysicalSize {
        let mut w: ffi::gint = 0;
        let mut h: ffi::gint = 0;
        unsafe { ffi::gtk_window_get_size(self.gtk_window, &mut w, &mut h) };
        let scale = unsafe { ffi::gtk_widget_get_scale_factor(self.gtk_window) }.max(1) as u32;
        PhysicalSize::new(
            u32::try_from(w.max(0)).unwrap_or(0).saturating_mul(scale),
            u32::try_from(h.max(0)).unwrap_or(0).saturating_mul(scale),
        )
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn outer_position(&self) -> Result<PhysicalPosition, String> {
        let mut x: ffi::gint = 0;
        let mut y: ffi::gint = 0;
        unsafe { ffi::gtk_window_get_position(self.gtk_window, &mut x, &mut y) };
        let scale = unsafe { ffi::gtk_widget_get_scale_factor(self.gtk_window) }.max(1);
        Ok(PhysicalPosition::new(
            x.saturating_mul(scale),
            y.saturating_mul(scale),
        ))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_decorated(&self) -> bool {
        unsafe { ffi::gtk_window_get_decorated(self.gtk_window) != 0 }
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_visible(&self) -> bool {
        unsafe { ffi::gtk_widget_get_visible(self.gtk_window) != 0 }
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_always_on_top(&self) -> bool {
        self.always_on_top.get()
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        // SAFETY: paired with `g_object_ref_sink` in `create`.
        unsafe { ffi::g_object_unref(self.gtk_window) };
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "bounded window coordinates"
)]
fn clamp_i32(value: f64) -> i32 {
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

struct WebviewCallbacks {
    on_navigate: Box<dyn Fn(String) -> bool>,
    on_new_window: Box<dyn Fn(String)>,
    on_page_load_finished: Box<dyn Fn(String)>,
}

unsafe extern "C" fn on_decide_policy(
    _web_view: *mut c_void,
    decision: *mut c_void,
    decision_type: c_int,
    data: *mut c_void,
) -> ffi::gboolean {
    let cbs = unsafe { &*data.cast::<WebviewCallbacks>() };
    match decision_type {
        ffi::WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION => {
            let action =
                unsafe { ffi::webkit_navigation_policy_decision_get_navigation_action(decision) };
            let req = if action.is_null() {
                std::ptr::null_mut()
            } else {
                unsafe { ffi::webkit_navigation_action_get_request(action) }
            };
            let uri = if req.is_null() {
                String::new()
            } else {
                unsafe { ffi::cstr_to_string(ffi::webkit_uri_request_get_uri(req)) }
                    .unwrap_or_default()
            };
            if (cbs.on_navigate)(uri) {
                unsafe { ffi::webkit_policy_decision_use(decision) };
            } else {
                unsafe { ffi::webkit_policy_decision_ignore(decision) };
            }
            1
        }
        ffi::WEBKIT_POLICY_DECISION_TYPE_NEW_WINDOW_ACTION => {
            let action =
                unsafe { ffi::webkit_navigation_policy_decision_get_navigation_action(decision) };
            let req = if action.is_null() {
                std::ptr::null_mut()
            } else {
                unsafe { ffi::webkit_navigation_action_get_request(action) }
            };
            let uri = if req.is_null() {
                String::new()
            } else {
                unsafe { ffi::cstr_to_string(ffi::webkit_uri_request_get_uri(req)) }
                    .unwrap_or_default()
            };
            (cbs.on_new_window)(uri);
            unsafe { ffi::webkit_policy_decision_ignore(decision) };
            1
        }
        ffi::WEBKIT_POLICY_DECISION_TYPE_RESPONSE
            if unsafe { ffi::webkit_response_policy_decision_is_mime_type_supported(decision) }
                == 0 =>
        {
            unsafe { ffi::webkit_policy_decision_ignore(decision) };
            1
        }
        _ => 0,
    }
}

unsafe extern "C" fn on_load_changed(web_view: *mut c_void, load_event: c_int, data: *mut c_void) {
    if load_event == ffi::WEBKIT_LOAD_FINISHED {
        let cbs = unsafe { &*data.cast::<WebviewCallbacks>() };
        if let Some(uri) = unsafe { ffi::cstr_to_string(ffi::webkit_web_view_get_uri(web_view)) } {
            (cbs.on_page_load_finished)(uri);
        }
    }
}

unsafe extern "C" fn on_permission_request(
    _web_view: *mut c_void,
    request: *mut c_void,
    _data: *mut c_void,
) -> ffi::gboolean {
    let media_type = unsafe { ffi::webkit_user_media_permission_request_get_type() };
    if unsafe { ffi::g_type_check_instance_is_a(request.cast(), media_type) } != 0 {
        unsafe { ffi::webkit_permission_request_allow(request) };
        1
    } else {
        0
    }
}

unsafe extern "C" fn drop_callbacks(data: *mut c_void) {
    drop(unsafe { Box::from_raw(data.cast::<WebviewCallbacks>()) });
}

pub(crate) struct NativeWebviewHandle {
    web_view: *mut c_void,
    _callbacks_anchor: *mut WebviewCallbacks,
}

impl NativeWebviewHandle {
    pub(crate) fn raw_webview(&self) -> *mut c_void {
        self.web_view
    }

    pub(crate) fn load_url(&self, url: &str) -> Result<(), String> {
        let c_url = ffi::to_cstring(url)?;
        // SAFETY: runs on the GTK UI thread while `self.web_view` is retained.
        unsafe { ffi::webkit_web_view_load_uri(self.web_view, c_url.as_ptr()) };
        Ok(())
    }
}

impl Drop for NativeWebviewHandle {
    fn drop(&mut self) {
        // SAFETY: paired with `g_object_ref_sink` in `build_webview`; the
        // `decide-policy` signal's `GDestroyNotify` drops `_callbacks_anchor`
        // once WebKit finishes tearing down the widget.
        unsafe { ffi::g_object_unref(self.web_view) };
    }
}

/// # Safety
/// Call on the GTK UI thread after GTK initialization.
unsafe fn create_ephemeral_view() -> Result<*mut c_void, String> {
    unsafe {
        let ctx = ffi::webkit_web_context_new_ephemeral();
        if ctx.is_null() {
            return Err("webkit_web_context_new_ephemeral returned null".into());
        }
        // Match the previous Wry host. Both properties are construct-only.
        // The view takes its own references to the ephemeral context and policy.
        let policies = ffi::webkit_website_policies_new_with_policies(
            c"autoplay".as_ptr(),
            ffi::WEBKIT_AUTOPLAY_ALLOW,
            std::ptr::null::<std::ffi::c_char>(),
        );
        if policies.is_null() {
            ffi::g_object_unref(ctx);
            return Err("WebKit website policy creation failed".into());
        }
        let web_view = ffi::g_object_new(
            ffi::webkit_web_view_get_type(),
            c"web-context".as_ptr(),
            ctx,
            c"website-policies".as_ptr(),
            policies,
            std::ptr::null::<std::ffi::c_char>(),
        );
        ffi::g_object_unref(policies);
        ffi::g_object_unref(ctx);
        if web_view.is_null() {
            return Err("WebKit view creation failed".into());
        }
        ffi::g_object_ref_sink(web_view);
        Ok(web_view)
    }
}

/// Build an ephemeral, IPC-free WebKit2GTK view attached to `window`.
pub(crate) fn build_webview(
    window: &NativeWindowDispatcher,
    config: WebviewConfig,
) -> Result<NativeWebviewHandle, String> {
    ffi::ensure_font_dpi();
    window.with_ui_window(|native_win| unsafe {
        let web_view = create_ephemeral_view()?;
        let settings = ffi::webkit_web_view_get_settings(web_view);
        if !settings.is_null() {
            ffi::webkit_settings_set_enable_developer_extras(settings, 0);
            ffi::webkit_settings_set_javascript_can_access_clipboard(settings, 0);
            if config.permissions.allow_user_media {
                ffi::webkit_settings_set_enable_media_stream(settings, 1);
                ffi::webkit_settings_set_enable_webaudio(settings, 1);
            }
        }
        if config.transparent {
            let clear = ffi::GdkRGBA {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 0.0,
            };
            ffi::webkit_web_view_set_background_color(web_view, &clear);
        }
        let manager = ffi::webkit_web_view_get_user_content_manager(web_view);
        if !manager.is_null() {
            ffi::webkit_user_content_manager_remove_all_scripts(manager);
            if let Some(source) = config.bootstrap_source.as_deref() {
                let c_src = ffi::to_cstring(source)?;
                let script = ffi::webkit_user_script_new(
                    c_src.as_ptr(),
                    ffi::WEBKIT_USER_CONTENT_INJECT_TOP_FRAME,
                    ffi::WEBKIT_USER_SCRIPT_INJECT_AT_DOCUMENT_START,
                    std::ptr::null(),
                    std::ptr::null(),
                );
                if !script.is_null() {
                    ffi::webkit_user_content_manager_add_script(manager, script);
                    ffi::webkit_user_script_unref(script);
                }
            }
        }
        let cbs_ptr = Box::into_raw(Box::new(WebviewCallbacks {
            on_navigate: config.on_navigate,
            on_new_window: config.on_new_window,
            on_page_load_finished: config.on_page_load_finished,
        }));
        ffi::g_signal_connect_data(
            web_view,
            c"decide-policy".as_ptr(),
            std::mem::transmute::<
                unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut c_void) -> ffi::gboolean,
                ffi::GCallback,
            >(on_decide_policy),
            cbs_ptr.cast(),
            Some(drop_callbacks),
            0,
        );
        ffi::g_signal_connect_data(
            web_view,
            c"load-changed".as_ptr(),
            std::mem::transmute::<
                unsafe extern "C" fn(*mut c_void, c_int, *mut c_void),
                ffi::GCallback,
            >(on_load_changed),
            cbs_ptr.cast(),
            None,
            0,
        );
        if config.permissions.allow_user_media {
            ffi::g_signal_connect_data(
                web_view,
                c"permission-request".as_ptr(),
                std::mem::transmute::<
                    unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> ffi::gboolean,
                    ffi::GCallback,
                >(on_permission_request),
                std::ptr::null_mut(),
                None,
                0,
            );
        }
        ffi::gtk_container_add(native_win.gtk_window, web_view);
        ffi::gtk_widget_show_all(native_win.gtk_window);
        // Set the focus child without requesting activation from the compositor.
        ffi::gtk_widget_grab_focus(web_view);
        Ok(NativeWebviewHandle {
            web_view,
            _callbacks_anchor: cbs_ptr,
        })
    })
}

/// GTK keeps the skip-taskbar hint across hide and show.
pub(crate) fn exclude_from_taskbar(_window: &NativeWindowDispatcher) -> Result<(), String> {
    Ok(())
}

#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn verify_presentation(
    window: &NativeWindowDispatcher,
    webview: Option<&NativeWebviewHandle>,
    expected: &crate::tauri::ExpectedPresentation<'_>,
) -> Result<(), String> {
    window.with_ui_window(|native_win| unsafe {
        let gtk_window = native_win.gtk_window;
        let app = ffi::gtk_window_get_application(gtk_window);
        let app_id = if app.is_null() {
            None
        } else {
            ffi::cstr_to_string(ffi::g_application_get_application_id(app))
        };
        if app_id.as_deref() != expected.app_id {
            return Err(format!(
                "GTK application id {app_id:?}, expected {:?}",
                expected.app_id
            ));
        }
        if let Some(expected_id) = expected.app_id {
            let program = ffi::cstr_to_string(ffi::g_get_prgname());
            if program.as_deref() != Some(expected_id) {
                return Err(format!(
                    "GLib program name {program:?}, expected {expected_id:?}"
                ));
            }
        }
        if let Some(view) = webview {
            let focused = ffi::gtk_window_get_focus(gtk_window) == view.raw_webview();
            let policies = ffi::webkit_web_view_get_website_policies(view.raw_webview());
            let autoplay = !policies.is_null()
                && ffi::webkit_website_policies_get_autoplay_policy(policies)
                    == ffi::WEBKIT_AUTOPLAY_ALLOW;
            if !focused || !autoplay {
                return Err(format!(
                    "WebKit view focused={focused}, autoplay={autoplay}"
                ));
            }
        }
        let decorated = ffi::gtk_window_get_decorated(gtk_window) != 0;
        if decorated != expected.decorations {
            return Err(format!(
                "GTK decorated={decorated}, expected {}",
                expected.decorations
            ));
        }
        let skip = ffi::gtk_window_get_skip_taskbar_hint(gtk_window) != 0;
        if skip != expected.skip_taskbar {
            return Err(format!(
                "GTK skip-taskbar hint={skip}, expected {}",
                expected.skip_taskbar
            ));
        }
        if expected.transparent {
            if ffi::gtk_widget_get_app_paintable(gtk_window) == 0 {
                return Err("transparent GTK window is not app-paintable".into());
            }
            let visual = ffi::gtk_widget_get_visual(gtk_window);
            let rgba = !visual.is_null() && ffi::gdk_visual_get_depth(visual) == 32;
            let screen = ffi::gtk_window_get_screen(gtk_window);
            let screen_has_rgba =
                !screen.is_null() && !ffi::gdk_screen_get_rgba_visual(screen).is_null();
            if screen_has_rgba && !rgba {
                return Err("transparent GTK window did not receive the RGBA visual".into());
            }
            let webview = webview.ok_or("transparent window has no WebKit view")?;
            let mut background = ffi::GdkRGBA::default();
            ffi::webkit_web_view_get_background_color(webview.raw_webview(), &mut background);
            if background.alpha != 0.0 {
                return Err(format!(
                    "transparent WebKit view has background alpha {}",
                    background.alpha
                ));
            }
        }
        Ok(())
    })
}

#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn client_logical_size(
    _window: &NativeWindowDispatcher,
) -> Result<Option<(f64, f64)>, String> {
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
