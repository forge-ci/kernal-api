//! Neutral event-loop and window dispatcher backing `tauri-webview`.
//!
//! Replaces `tao` and `wry` with a thin neutral command layer over each
//! concrete platform's native window and webview host
//! (`src/platform_{linux,macos,win}/webview_window.rs`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::ThreadId;

use crate::native_webview_window::{NativeWindow, PlatformHandle, PlatformLoop};
use crate::tauri::WebviewPermissions;

static NEXT_WINDOW_KEY: AtomicU64 = AtomicU64::new(1);

type DestroyHook = Box<dyn FnOnce() + Send>;

thread_local! {
    static UI_WINDOWS: RefCell<HashMap<u64, NativeWindow>> = RefCell::new(HashMap::new());
    static DESTROY_HOOKS: RefCell<HashMap<u64, Vec<DestroyHook>>> = RefCell::new(HashMap::new());
}

#[derive(Clone, Debug)]
pub(crate) struct RuntimeError(String);

impl RuntimeError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RuntimeError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PhysicalPosition {
    pub(crate) x: i32,
    pub(crate) y: i32,
}

impl PhysicalPosition {
    pub(crate) const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PhysicalSize {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl PhysicalSize {
    pub(crate) const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MonitorSnapshot {
    pub(crate) position: PhysicalPosition,
    pub(crate) size: PhysicalSize,
    pub(crate) work_area_position: PhysicalPosition,
    pub(crate) work_area_size: PhysicalSize,
    pub(crate) scale_factor: f64,
}

#[allow(
    dead_code,
    reason = "some fields are read only by specific platform hosts"
)]
#[derive(Clone, Debug)]
pub(crate) struct WindowSpec {
    pub(crate) title: String,
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) position: Option<(f64, f64)>,
    pub(crate) decorations: bool,
    pub(crate) always_on_top: bool,
    pub(crate) skip_taskbar: bool,
    pub(crate) transparent: bool,
}

#[allow(
    dead_code,
    reason = "permissions are consumed by the Linux WebKitGTK host"
)]
pub(crate) struct WebviewConfig {
    pub(crate) transparent: bool,
    pub(crate) permissions: WebviewPermissions,
    pub(crate) bootstrap_source: Option<String>,
    pub(crate) on_navigate: Box<dyn Fn(String) -> bool + 'static>,
    pub(crate) on_new_window: Box<dyn Fn(String) + 'static>,
    pub(crate) on_page_load_finished: Box<dyn Fn(String) + 'static>,
}

/// Fire and clear all destroy hooks registered for `key` on the UI thread.
pub(crate) fn notify_window_destroyed(key: u64) {
    let _ = UI_WINDOWS.with(|windows| windows.borrow_mut().remove(&key));
    let hooks = DESTROY_HOOKS.with(|map| map.borrow_mut().remove(&key));
    if let Some(hooks) = hooks {
        for hook in hooks {
            hook();
        }
    }
}

pub(crate) struct NativeRuntime {
    platform: PlatformLoop,
}

#[derive(Clone)]
pub(crate) struct NativeHandle {
    platform: PlatformHandle,
    ui_thread_id: ThreadId,
    // Preserve the exact `!UnwindSafe + !RefUnwindSafe` auto-traits of the
    // previous `tauri-runtime-wry` handle on `ExternalWebviewClient` / `WebviewHandle`.
    _not_unwind_safe: std::marker::PhantomData<Box<dyn Fn() + Send + Sync>>,
}

#[derive(Clone)]
pub(crate) struct NativeWindowDispatcher {
    key: u64,
    platform: PlatformHandle,
    ui_thread_id: ThreadId,
    _not_unwind_safe: std::marker::PhantomData<Box<dyn Fn() + Send + Sync>>,
}

impl NativeRuntime {
    pub(crate) fn new(app_id: Option<&str>) -> Result<(Self, NativeHandle), RuntimeError> {
        let (platform, handle) = PlatformLoop::new(app_id).map_err(RuntimeError::new)?;
        let handle = NativeHandle {
            platform: handle,
            ui_thread_id: std::thread::current().id(),
            _not_unwind_safe: std::marker::PhantomData,
        };
        Ok((Self { platform }, handle))
    }

    pub(crate) fn run(self) -> i32 {
        self.platform.run()
    }
}

impl NativeHandle {
    pub(crate) fn create_window(
        &self,
        spec: WindowSpec,
    ) -> Result<NativeWindowDispatcher, RuntimeError> {
        let key = NEXT_WINDOW_KEY.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = mpsc::channel();
        self.platform
            .post(Box::new(move || {
                let result =
                    NativeWindow::create(spec, Box::new(move || notify_window_destroyed(key)))
                        .map_err(RuntimeError::new);
                match result {
                    Ok(window) => {
                        UI_WINDOWS.with(|windows| {
                            windows.borrow_mut().insert(key, window);
                        });
                        let _ = reply_tx.send(Ok(()));
                    }
                    Err(error) => {
                        let _ = reply_tx.send(Err(error));
                    }
                }
            }))
            .map_err(RuntimeError::new)?;
        reply_rx
            .recv()
            .map_err(|_| RuntimeError::new("event loop stopped during window creation"))??;
        Ok(NativeWindowDispatcher {
            key,
            platform: self.platform.clone(),
            ui_thread_id: self.ui_thread_id,
            _not_unwind_safe: std::marker::PhantomData,
        })
    }

    pub(crate) fn request_monitors(
        &self,
    ) -> Result<(Vec<MonitorSnapshot>, Option<MonitorSnapshot>), RuntimeError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.platform
            .post(Box::new(move || {
                let _ = reply_tx.send(crate::native_webview_window::query_monitors());
            }))
            .map_err(RuntimeError::new)?;
        reply_rx
            .recv()
            .map_err(|_| RuntimeError::new("event loop stopped during monitor query"))
    }

    pub(crate) fn request_exit(&self, code: i32) -> Result<(), RuntimeError> {
        self.platform.request_exit(code).map_err(RuntimeError::new)
    }
}

impl NativeWindowDispatcher {
    pub(crate) fn run_on_main_thread(
        &self,
        task: impl FnOnce() + Send + 'static,
    ) -> Result<(), RuntimeError> {
        self.platform
            .post(Box::new(task))
            .map_err(RuntimeError::new)
    }

    pub(crate) fn on_destroyed(&self, hook: impl FnOnce() + Send + 'static) {
        let key = self.key;
        let _ = self.platform.post(Box::new(move || {
            let alive = UI_WINDOWS.with(|windows| windows.borrow().contains_key(&key));
            if alive {
                DESTROY_HOOKS.with(|map| {
                    map.borrow_mut()
                        .entry(key)
                        .or_default()
                        .push(Box::new(hook));
                });
            } else {
                hook();
            }
        }));
    }

    pub(crate) fn close(&self) -> Result<(), RuntimeError> {
        let key = self.key;
        self.platform
            .post(Box::new(move || {
                let removed = UI_WINDOWS.with(|windows| windows.borrow_mut().remove(&key));
                if let Some(window) = removed {
                    window.close();
                }
                notify_window_destroyed(key);
            }))
            .map_err(RuntimeError::new)
    }

    /// Borrow the live native window directly on the UI thread.
    pub(crate) fn with_ui_window<R>(
        &self,
        f: impl FnOnce(&NativeWindow) -> Result<R, String>,
    ) -> Result<R, String> {
        if std::thread::current().id() != self.ui_thread_id {
            return Err("with_ui_window called off the UI thread".into());
        }
        UI_WINDOWS.with(|windows| {
            let windows = windows.borrow();
            let window = windows
                .get(&self.key)
                .ok_or_else(|| "the native window is closed".to_owned())?;
            f(window)
        })
    }

    fn query<R: Send + 'static>(
        &self,
        f: impl FnOnce(&NativeWindow) -> Result<R, RuntimeError> + Send + 'static,
    ) -> Result<R, RuntimeError> {
        if std::thread::current().id() == self.ui_thread_id {
            return UI_WINDOWS.with(|windows| {
                let windows = windows.borrow();
                let window = windows
                    .get(&self.key)
                    .ok_or_else(|| RuntimeError::new("the native window is closed"))?;
                f(window)
            });
        }
        let key = self.key;
        let (tx, rx) = mpsc::channel();
        self.platform
            .post(Box::new(move || {
                let result = UI_WINDOWS.with(|windows| {
                    let windows = windows.borrow();
                    match windows.get(&key) {
                        Some(window) => f(window),
                        None => Err(RuntimeError::new("the native window is closed")),
                    }
                });
                let _ = tx.send(result);
            }))
            .map_err(RuntimeError::new)?;
        rx.recv()
            .map_err(|_| RuntimeError::new("event loop stopped during window query"))?
    }

    fn dispatch(&self, f: impl FnOnce(&NativeWindow) + Send + 'static) -> Result<(), RuntimeError> {
        let key = self.key;
        self.platform
            .post(Box::new(move || {
                UI_WINDOWS.with(|windows| {
                    if let Some(window) = windows.borrow().get(&key) {
                        f(window);
                    }
                });
            }))
            .map_err(RuntimeError::new)
    }

    pub(crate) fn scale_factor(&self) -> Result<f64, RuntimeError> {
        self.query(|window| Ok(window.scale_factor()))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn title(&self) -> Result<String, RuntimeError> {
        self.query(|window| Ok(window.title()))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn inner_size(&self) -> Result<PhysicalSize, RuntimeError> {
        self.query(|window| Ok(window.inner_size()))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn outer_position(&self) -> Result<PhysicalPosition, RuntimeError> {
        self.query(|window| window.outer_position().map_err(RuntimeError::new))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_decorated(&self) -> Result<bool, RuntimeError> {
        self.query(|window| Ok(window.is_decorated()))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_visible(&self) -> Result<bool, RuntimeError> {
        self.query(|window| Ok(window.is_visible()))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_always_on_top(&self) -> Result<bool, RuntimeError> {
        self.query(|window| Ok(window.is_always_on_top()))
    }

    pub(crate) fn set_size(&self, width: f64, height: f64) -> Result<(), RuntimeError> {
        self.dispatch(move |window| window.set_size(width, height))
    }

    pub(crate) fn set_position(&self, x: f64, y: f64) -> Result<(), RuntimeError> {
        self.dispatch(move |window| window.set_position(x, y))
    }

    pub(crate) fn show(&self) -> Result<(), RuntimeError> {
        self.dispatch(NativeWindow::show)
    }

    pub(crate) fn hide(&self) -> Result<(), RuntimeError> {
        self.dispatch(NativeWindow::hide)
    }

    pub(crate) fn set_focus(&self) -> Result<(), RuntimeError> {
        self.dispatch(NativeWindow::set_focus)
    }

    pub(crate) fn set_skip_taskbar(&self, skip: bool) -> Result<(), RuntimeError> {
        self.dispatch(move |window| window.set_skip_taskbar(skip))
    }
}
