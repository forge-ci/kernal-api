//! macOS (direct AppKit + WebKit `WKWebView`) host for external webviews.
//!
//! Eliminates `tao` and `wry` on macOS by driving `NSApplication`, `NSWindow`,
//! and `WKWebView` directly through `objc2`, `objc2-app-kit`,
//! `objc2-foundation`, and `objc2-web-kit`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEvent,
    NSEventModifierFlags, NSEventSubtype, NSEventType, NSFloatingWindowLevel, NSNormalWindowLevel,
    NSScreen, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    ns_string, NSNotification, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString, NSURLRequest, NSURL,
};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKUIDelegate,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore, WKWindowFeatures,
};

use crate::tauri::runtime::{
    MonitorSnapshot, NativeWindowDispatcher, PhysicalPosition, PhysicalSize, WebviewConfig,
    WindowSpec,
};

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
}

unsafe extern "C" fn run_dispatched_task(ctx: *mut c_void) {
    let task: Box<Box<dyn FnOnce() + Send>> = unsafe { Box::from_raw(ctx.cast()) };
    task();
}

pub(crate) fn prepare_renderer_environment() {}

pub(crate) struct PlatformLoop {
    exit_code: Arc<AtomicI32>,
    alive: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(crate) struct PlatformHandle {
    exit_code: Arc<AtomicI32>,
    alive: Arc<AtomicBool>,
}

impl PlatformLoop {
    pub(crate) fn new(_app_id: Option<&str>) -> Result<(Self, PlatformHandle), String> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| "AppKit event loop must start on the main thread".to_owned())?;
        let app = NSApplication::sharedApplication(mtm);
        if app.activationPolicy() == NSApplicationActivationPolicy::Prohibited {
            let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        }
        let exit_code = Arc::new(AtomicI32::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let handle = PlatformHandle {
            exit_code: Arc::clone(&exit_code),
            alive: Arc::clone(&alive),
        };
        Ok((Self { exit_code, alive }, handle))
    }

    pub(crate) fn run(self) -> i32 {
        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            app.run();
        }
        self.alive.store(false, Ordering::Release);
        self.exit_code.load(Ordering::Acquire)
    }
}

impl PlatformHandle {
    pub(crate) fn post(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        if !self.alive.load(Ordering::Acquire) {
            return Err("event loop closed".into());
        }
        let boxed: *mut Box<dyn FnOnce() + Send> = Box::into_raw(Box::new(task));
        // SAFETY: `_dispatch_main_q` is libSystem's static main dispatch queue.
        unsafe {
            dispatch_async_f(
                std::ptr::addr_of!(_dispatch_main_q),
                boxed.cast(),
                run_dispatched_task,
            );
        }
        Ok(())
    }

    pub(crate) fn request_exit(&self, code: i32) -> Result<(), String> {
        self.exit_code.store(code, Ordering::Release);
        self.post(Box::new(|| {
            if let Some(mtm) = MainThreadMarker::new() {
                let app = NSApplication::sharedApplication(mtm);
                app.stop(None);
                // Post a synthetic application-defined event so `NSApplication::run` wakes immediately.
                if let Some(event) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                    NSEventType::ApplicationDefined,
                    NSPoint::new(0.0, 0.0),
                    NSEventModifierFlags::empty(),
                    0.0,
                    0,
                    None,
                    NSEventSubtype::ApplicationActivated.0,
                    0,
                    0,
                ) {
                    app.postEvent_atStart(&event, true);
                }
            }
        }))
    }
}

pub(crate) fn display_places_windows() -> bool {
    false
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "screen coordinates fit in i32/u32"
)]
pub(crate) fn query_monitors() -> (Vec<MonitorSnapshot>, Option<MonitorSnapshot>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return (Vec::new(), None);
    };
    let screens = NSScreen::screens(mtm);
    let primary_height = screens
        .firstObject()
        .map_or(0.0, |screen| screen.frame().size.height);
    let mut monitors = Vec::with_capacity(screens.len());
    for screen in screens {
        let frame = screen.frame();
        let visible = screen.visibleFrame();
        let scale = screen.backingScaleFactor().max(1.0);
        let top_y = primary_height - (frame.origin.y + frame.size.height);
        let work_top_y = primary_height - (visible.origin.y + visible.size.height);
        monitors.push(MonitorSnapshot {
            position: PhysicalPosition::new(
                (frame.origin.x * scale).round() as i32,
                (top_y * scale).round() as i32,
            ),
            size: PhysicalSize::new(
                (frame.size.width * scale).round().max(0.0) as u32,
                (frame.size.height * scale).round().max(0.0) as u32,
            ),
            work_area_position: PhysicalPosition::new(
                (visible.origin.x * scale).round() as i32,
                (work_top_y * scale).round() as i32,
            ),
            work_area_size: PhysicalSize::new(
                (visible.size.width * scale).round().max(0.0) as u32,
                (visible.size.height * scale).round().max(0.0) as u32,
            ),
            scale_factor: scale,
        });
    }
    let primary = monitors.first().cloned();
    (monitors, primary)
}

struct WindowDelegateIvars {
    on_close: RefCell<Option<Box<dyn FnOnce()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WindowDelegateIvars]
    struct CloseDelegate;

    unsafe impl NSObjectProtocol for CloseDelegate {}

    unsafe impl NSWindowDelegate for CloseDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            if let Some(hook) = self.ivars().on_close.borrow_mut().take() {
                hook();
            }
        }
    }
);

impl CloseDelegate {
    fn new(mtm: MainThreadMarker, on_close: Box<dyn FnOnce()>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WindowDelegateIvars {
            on_close: RefCell::new(Some(on_close)),
        });
        unsafe { msg_send![super(this), init] }
    }
}

pub(crate) struct NativeWindow {
    window: Retained<NSWindow>,
    _delegate: Retained<CloseDelegate>,
    #[allow(dead_code, reason = "read under tauri-webview-test-support")]
    decorated: bool,
    #[allow(dead_code, reason = "read under tauri-webview-test-support")]
    always_on_top: bool,
}

impl NativeWindow {
    pub(crate) fn create(spec: WindowSpec, on_destroy: Box<dyn FnOnce()>) -> Result<Self, String> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| "window creation must run on the main thread".to_owned())?;
        let mask = if spec.decorations {
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable
        } else {
            NSWindowStyleMask::Borderless | NSWindowStyleMask::Resizable
        };
        let rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(spec.width.max(1.0), spec.height.max(1.0)),
        );
        // SAFETY: `initWithContentRect_styleMask_backing_defer` is called on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                mask,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(&spec.title));
        if spec.always_on_top {
            window.setLevel(NSFloatingWindowLevel);
        } else {
            window.setLevel(NSNormalWindowLevel);
        }
        if spec.transparent {
            window.setOpaque(false);
            window.setBackgroundColor(Some(&NSColor::clearColor()));
        }
        let delegate = CloseDelegate::new(mtm, on_destroy);
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let native = Self {
            window,
            _delegate: delegate,
            decorated: spec.decorations,
            always_on_top: spec.always_on_top,
        };
        if let Some((x, y)) = spec.position {
            native.set_position(x, y);
        } else {
            native.window.center();
        }
        native.window.makeKeyAndOrderFront(None);
        Ok(native)
    }

    pub(crate) fn close(&self) {
        self.window.close();
    }

    pub(crate) fn scale_factor(&self) -> f64 {
        self.window.backingScaleFactor().max(1.0)
    }

    pub(crate) fn set_size(&self, width: f64, height: f64) {
        self.window
            .setContentSize(NSSize::new(width.max(1.0), height.max(1.0)));
    }

    pub(crate) fn set_position(&self, x: f64, y: f64) {
        let primary_height = MainThreadMarker::new()
            .and_then(|mtm| NSScreen::screens(mtm).firstObject())
            .map_or(0.0, |screen| screen.frame().size.height);
        let cocoa_y = primary_height - y;
        self.window.setFrameTopLeftPoint(NSPoint::new(x, cocoa_y));
    }

    pub(crate) fn show(&self) {
        self.window.makeKeyAndOrderFront(None);
    }

    pub(crate) fn hide(&self) {
        self.window.orderOut(None);
    }

    pub(crate) fn set_focus(&self) {
        self.window.makeKeyAndOrderFront(None);
    }

    pub(crate) fn set_skip_taskbar(&self, _skip: bool) {}

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn title(&self) -> String {
        self.window.title().to_string()
    }

    #[cfg(feature = "tauri-webview-test-support")]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped positive size"
    )]
    pub(crate) fn inner_size(&self) -> PhysicalSize {
        let scale = self.scale_factor();
        let size = self
            .window
            .contentView()
            .map_or_else(|| self.window.frame().size, |view| view.frame().size);
        PhysicalSize::new(
            (size.width * scale).round().max(0.0) as u32,
            (size.height * scale).round().max(0.0) as u32,
        )
    }

    #[cfg(feature = "tauri-webview-test-support")]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "screen coordinates fit in i32"
    )]
    pub(crate) fn outer_position(&self) -> Result<PhysicalPosition, String> {
        let scale = self.scale_factor();
        let frame = self.window.frame();
        let primary_height = MainThreadMarker::new()
            .and_then(|mtm| NSScreen::screens(mtm).firstObject())
            .map_or(0.0, |screen| screen.frame().size.height);
        let top_y = primary_height - (frame.origin.y + frame.size.height);
        Ok(PhysicalPosition::new(
            (frame.origin.x * scale).round() as i32,
            (top_y * scale).round() as i32,
        ))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_decorated(&self) -> bool {
        self.decorated
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_visible(&self) -> bool {
        self.window.isVisible()
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_always_on_top(&self) -> bool {
        self.always_on_top
    }
}

struct WebDelegateIvars {
    on_navigate: Box<dyn Fn(String) -> bool>,
    on_new_window: Box<dyn Fn(String)>,
    on_page_load_finished: Box<dyn Fn(String)>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WebDelegateIvars]
    struct WebDelegate;

    unsafe impl NSObjectProtocol for WebDelegate {}

    unsafe impl WKNavigationDelegate for WebDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &Block<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let url = unsafe { navigation_action.request() }
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let policy = if (self.ivars().on_navigate)(url) {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            };
            decision_handler.call((policy,));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            if let Some(url) = unsafe { web_view.URL() }.and_then(|u| u.absoluteString()) {
                (self.ivars().on_page_load_finished)(url.to_string());
            }
        }
    }

    unsafe impl WKUIDelegate for WebDelegate {
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web_view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            navigation_action: &WKNavigationAction,
            _window_features: &WKWindowFeatures,
        ) -> *mut WKWebView {
            let url = unsafe { navigation_action.request() }
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default();
            (self.ivars().on_new_window)(url);
            std::ptr::null_mut()
        }
    }
);

impl WebDelegate {
    fn new(
        mtm: MainThreadMarker,
        on_navigate: Box<dyn Fn(String) -> bool>,
        on_new_window: Box<dyn Fn(String)>,
        on_page_load_finished: Box<dyn Fn(String)>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WebDelegateIvars {
            on_navigate,
            on_new_window,
            on_page_load_finished,
        });
        unsafe { msg_send![super(this), init] }
    }
}

pub(crate) struct NativeWebviewHandle {
    webview: Retained<WKWebView>,
    _delegate: Retained<WebDelegate>,
}

impl NativeWebviewHandle {
    pub(crate) fn wk_webview(&self) -> &WKWebView {
        &self.webview
    }

    pub(crate) fn load_url(&self, url: &str) -> Result<(), String> {
        let ns_str = NSString::from_str(url);
        let ns_url =
            NSURL::URLWithString(&ns_str).ok_or_else(|| format!("invalid macOS NSURL: {url}"))?;
        let req = NSURLRequest::requestWithURL(&ns_url);
        let _ = unsafe { self.webview.loadRequest(&req) };
        Ok(())
    }
}

pub(crate) fn build_webview(
    window: &NativeWindowDispatcher,
    config: WebviewConfig,
) -> Result<NativeWebviewHandle, String> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| "WKWebView creation must run on the main thread".to_owned())?;
    window.with_ui_window(|native_win| {
        let wk_config = unsafe { WKWebViewConfiguration::new(mtm) };
        let data_store = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
        unsafe { wk_config.setWebsiteDataStore(&data_store) };
        let content_controller = unsafe { WKUserContentController::new(mtm) };
        if let Some(source) = config.bootstrap_source.as_deref() {
            let script = unsafe {
                WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                    WKUserScript::alloc(mtm),
                    &NSString::from_str(source),
                    WKUserScriptInjectionTime::AtDocumentStart,
                    true,
                )
            };
            unsafe { content_controller.addUserScript(&script) };
        }
        unsafe { wk_config.setUserContentController(&content_controller) };
        let bounds = native_win
            .window
            .contentView()
            .map_or_else(|| native_win.window.frame(), |view| view.bounds());
        let webview = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), bounds, &wk_config)
        };
        if config.transparent {
            let no = NSNumber::new_bool(false);
            let obj: &AnyObject = &webview;
            let _: () =
                unsafe { msg_send![obj, setValue: &*no, forKey: ns_string!("drawsBackground")] };
        }
        let delegate = WebDelegate::new(
            mtm,
            config.on_navigate,
            config.on_new_window,
            config.on_page_load_finished,
        );
        unsafe {
            webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            webview.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        }
        let as_view: &NSView = &webview;
        native_win.window.setContentView(Some(as_view));
        Ok(NativeWebviewHandle {
            webview,
            _delegate: delegate,
        })
    })
}

pub(crate) fn exclude_from_taskbar(_window: &NativeWindowDispatcher) -> Result<(), String> {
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

#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn client_logical_size(
    window: &NativeWindowDispatcher,
) -> Result<Option<(f64, f64)>, String> {
    window.with_ui_window(|native_win| {
        let content = native_win
            .window
            .contentView()
            .ok_or("the window has no content view")?;
        let size = content.frame().size;
        Ok(Some((size.width, size.height)))
    })
}

#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn verify_presentation(
    _window: &NativeWindowDispatcher,
    _webview: Option<&NativeWebviewHandle>,
    expected: &crate::tauri::ExpectedPresentation<'_>,
) -> Result<(), String> {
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
