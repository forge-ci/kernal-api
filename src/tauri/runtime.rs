//! Minimal Tao event-loop and window dispatcher backing `tauri-webview`.
//!
//! Replaces `tauri-runtime`, `tauri-runtime-wry`, and `tauri-utils` with a
//! direct `tao` event loop so no Tauri plugin, schema, or IPC machinery enters
//! the dependency graph.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::ThreadId;

use tao::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tao::platform::run_return::EventLoopExtRunReturn as _;
use tao::window::{Window, WindowBuilder, WindowId};

static NEXT_WINDOW_KEY: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static UI_WINDOWS: RefCell<HashMap<u64, Window>> = RefCell::new(HashMap::new());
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

#[derive(Clone, Debug)]
pub(crate) struct MonitorSnapshot {
    pub(crate) position: PhysicalPosition<i32>,
    pub(crate) size: PhysicalSize<u32>,
    pub(crate) work_area_position: PhysicalPosition<i32>,
    pub(crate) work_area_size: PhysicalSize<u32>,
    pub(crate) scale_factor: f64,
}

impl MonitorSnapshot {
    fn from_handle(handle: &tao::monitor::MonitorHandle) -> Self {
        let (work_area_position, work_area_size) =
            crate::native_webview_window::monitor_work_area(handle);
        Self {
            position: handle.position(),
            size: handle.size(),
            work_area_position,
            work_area_size,
            scale_factor: handle.scale_factor(),
        }
    }
}

type WindowOpFn = Box<dyn FnOnce(Option<&Window>) + Send>;

pub(crate) enum UiCommand {
    RunOnMain(Box<dyn FnOnce() + Send>),
    CreateWindow {
        key: u64,
        builder: Box<WindowBuilder>,
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    RegisterDestroyed {
        key: u64,
        hook: Box<dyn FnOnce() + Send>,
    },
    CloseWindow {
        key: u64,
    },
    WindowOp {
        key: u64,
        op: WindowOpFn,
    },
    Monitors {
        reply: mpsc::Sender<(Vec<MonitorSnapshot>, Option<MonitorSnapshot>)>,
    },
    Exit(i32),
}

pub(crate) struct TaoRuntime {
    event_loop: EventLoop<UiCommand>,
}

#[derive(Clone)]
pub(crate) struct TaoHandle {
    proxy: EventLoopProxy<UiCommand>,
    ui_thread_id: ThreadId,
    // Preserve the exact `!UnwindSafe + !RefUnwindSafe` auto-traits of the
    // previous `tauri-runtime-wry` handle on `ExternalWebviewClient` / `WebviewHandle`.
    _not_unwind_safe: std::marker::PhantomData<Box<dyn Fn() + Send + Sync>>,
}

#[derive(Clone)]
pub(crate) struct TaoWindowDispatcher {
    key: u64,
    proxy: EventLoopProxy<UiCommand>,
    ui_thread_id: ThreadId,
    _not_unwind_safe: std::marker::PhantomData<Box<dyn Fn() + Send + Sync>>,
}

impl TaoRuntime {
    pub(crate) fn new(app_id: Option<&str>) -> Result<(Self, TaoHandle), RuntimeError> {
        let mut builder = EventLoopBuilder::<UiCommand>::with_user_event();
        crate::native_webview_window::configure_event_loop(&mut builder, app_id)
            .map_err(RuntimeError::new)?;
        let event_loop = builder.build();
        let handle = TaoHandle {
            proxy: event_loop.create_proxy(),
            ui_thread_id: std::thread::current().id(),
            _not_unwind_safe: std::marker::PhantomData,
        };
        Ok((Self { event_loop }, handle))
    }

    pub(crate) fn run(mut self) -> i32 {
        let mut tao_id_to_key: HashMap<WindowId, u64> = HashMap::new();
        let mut destroy_hooks: HashMap<u64, Vec<Box<dyn FnOnce() + Send>>> = HashMap::new();
        self.event_loop
            .run_return(move |event, target, control_flow| {
                *control_flow = ControlFlow::Wait;
                match event {
                    Event::UserEvent(command) => match command {
                        UiCommand::RunOnMain(task) => task(),
                        UiCommand::CreateWindow {
                            key,
                            builder,
                            reply,
                        } => {
                            let result = builder.build(target).map_err(|error| {
                                RuntimeError::new(format!("failed to create window: {error}"))
                            });
                            match result {
                                Ok(window) => {
                                    tao_id_to_key.insert(window.id(), key);
                                    UI_WINDOWS.with(|windows| {
                                        windows.borrow_mut().insert(key, window);
                                    });
                                    let _ = reply.send(Ok(()));
                                }
                                Err(error) => {
                                    let _ = reply.send(Err(error));
                                }
                            }
                        }
                        UiCommand::RegisterDestroyed { key, hook } => {
                            let alive =
                                UI_WINDOWS.with(|windows| windows.borrow().contains_key(&key));
                            if alive {
                                destroy_hooks.entry(key).or_default().push(hook);
                            } else {
                                hook();
                            }
                        }
                        UiCommand::CloseWindow { key } => {
                            let removed =
                                UI_WINDOWS.with(|windows| windows.borrow_mut().remove(&key));
                            if let Some(window) = removed {
                                tao_id_to_key.remove(&window.id());
                                drop(window);
                            }
                            if let Some(hooks) = destroy_hooks.remove(&key) {
                                for hook in hooks {
                                    hook();
                                }
                            }
                        }
                        UiCommand::WindowOp { key, op } => {
                            UI_WINDOWS.with(|windows| {
                                let windows = windows.borrow();
                                op(windows.get(&key));
                            });
                        }
                        UiCommand::Monitors { reply } => {
                            let monitors = target
                                .available_monitors()
                                .map(|handle| MonitorSnapshot::from_handle(&handle))
                                .collect();
                            let primary = target
                                .primary_monitor()
                                .map(|handle| MonitorSnapshot::from_handle(&handle));
                            let _ = reply.send((monitors, primary));
                        }
                        UiCommand::Exit(code) => {
                            *control_flow = ControlFlow::ExitWithCode(code);
                        }
                    },
                    Event::WindowEvent {
                        window_id,
                        event: WindowEvent::CloseRequested | WindowEvent::Destroyed,
                        ..
                    } => {
                        if let Some(key) = tao_id_to_key.remove(&window_id) {
                            let removed =
                                UI_WINDOWS.with(|windows| windows.borrow_mut().remove(&key));
                            drop(removed);
                            if let Some(hooks) = destroy_hooks.remove(&key) {
                                for hook in hooks {
                                    hook();
                                }
                            }
                        }
                    }
                    _ => {}
                }
            })
    }
}

impl TaoHandle {
    pub(crate) fn create_window(
        &self,
        builder: WindowBuilder,
    ) -> Result<TaoWindowDispatcher, RuntimeError> {
        let key = NEXT_WINDOW_KEY.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = mpsc::channel();
        self.proxy
            .send_event(UiCommand::CreateWindow {
                key,
                builder: Box::new(builder),
                reply: reply_tx,
            })
            .map_err(|_| RuntimeError::new("event loop closed"))?;
        reply_rx
            .recv()
            .map_err(|_| RuntimeError::new("event loop stopped during window creation"))??;
        Ok(TaoWindowDispatcher {
            key,
            proxy: self.proxy.clone(),
            ui_thread_id: self.ui_thread_id,
            _not_unwind_safe: std::marker::PhantomData,
        })
    }

    pub(crate) fn request_monitors(
        &self,
    ) -> Result<(Vec<MonitorSnapshot>, Option<MonitorSnapshot>), RuntimeError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.proxy
            .send_event(UiCommand::Monitors { reply: reply_tx })
            .map_err(|_| RuntimeError::new("event loop closed"))?;
        reply_rx
            .recv()
            .map_err(|_| RuntimeError::new("event loop stopped during monitor query"))
    }

    pub(crate) fn request_exit(&self, code: i32) -> Result<(), RuntimeError> {
        self.proxy
            .send_event(UiCommand::Exit(code))
            .map_err(|_| RuntimeError::new("event loop closed"))
    }
}

impl TaoWindowDispatcher {
    pub(crate) fn run_on_main_thread(
        &self,
        task: impl FnOnce() + Send + 'static,
    ) -> Result<(), RuntimeError> {
        self.proxy
            .send_event(UiCommand::RunOnMain(Box::new(task)))
            .map_err(|_| RuntimeError::new("event loop closed"))
    }

    pub(crate) fn on_destroyed(&self, hook: impl FnOnce() + Send + 'static) {
        let _ = self.proxy.send_event(UiCommand::RegisterDestroyed {
            key: self.key,
            hook: Box::new(hook),
        });
    }

    pub(crate) fn close(&self) -> Result<(), RuntimeError> {
        self.proxy
            .send_event(UiCommand::CloseWindow { key: self.key })
            .map_err(|_| RuntimeError::new("event loop closed"))
    }

    /// Borrow the live Tao window directly on the UI thread.
    pub(crate) fn with_ui_window<R>(
        &self,
        f: impl FnOnce(&Window) -> Result<R, String>,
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
        f: impl FnOnce(&Window) -> Result<R, RuntimeError> + Send + 'static,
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
        let (tx, rx) = mpsc::channel();
        self.proxy
            .send_event(UiCommand::WindowOp {
                key: self.key,
                op: Box::new(move |window| {
                    let result = match window {
                        Some(window) => f(window),
                        None => Err(RuntimeError::new("the native window is closed")),
                    };
                    let _ = tx.send(result);
                }),
            })
            .map_err(|_| RuntimeError::new("event loop closed"))?;
        rx.recv()
            .map_err(|_| RuntimeError::new("event loop stopped during window query"))?
    }

    fn dispatch(&self, f: impl FnOnce(&Window) + Send + 'static) -> Result<(), RuntimeError> {
        self.proxy
            .send_event(UiCommand::WindowOp {
                key: self.key,
                op: Box::new(move |window| {
                    if let Some(window) = window {
                        f(window);
                    }
                }),
            })
            .map_err(|_| RuntimeError::new("event loop closed"))
    }

    pub(crate) fn scale_factor(&self) -> Result<f64, RuntimeError> {
        self.query(|window| Ok(window.scale_factor()))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn title(&self) -> Result<String, RuntimeError> {
        self.query(|window| Ok(window.title()))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn inner_size(&self) -> Result<PhysicalSize<u32>, RuntimeError> {
        self.query(|window| Ok(window.inner_size()))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn outer_position(&self) -> Result<PhysicalPosition<i32>, RuntimeError> {
        self.query(|window| {
            window
                .outer_position()
                .map_err(|error| RuntimeError::new(error.to_string()))
        })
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

    pub(crate) fn set_size(&self, size: Size) -> Result<(), RuntimeError> {
        self.dispatch(move |window| window.set_inner_size(size))
    }

    pub(crate) fn set_position(&self, position: Position) -> Result<(), RuntimeError> {
        self.dispatch(move |window| window.set_outer_position(position))
    }

    pub(crate) fn show(&self) -> Result<(), RuntimeError> {
        self.dispatch(|window| window.set_visible(true))
    }

    pub(crate) fn hide(&self) -> Result<(), RuntimeError> {
        self.dispatch(|window| window.set_visible(false))
    }

    pub(crate) fn set_focus(&self) -> Result<(), RuntimeError> {
        self.dispatch(|window| window.set_focus())
    }

    pub(crate) fn set_skip_taskbar(&self, skip: bool) -> Result<(), RuntimeError> {
        self.dispatch(move |window| {
            let _ = crate::native_webview_window::set_window_skip_taskbar(window, skip);
        })
    }
}
