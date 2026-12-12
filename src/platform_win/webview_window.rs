//! Windows (direct Win32 + `webview2-com`) host for external webviews.
//!
//! Eliminates `tao` and `wry` on Windows by driving a Win32 message loop,
//! top-level `HWND`, and WebView2 controller directly through `windows` and
//! `webview2-com`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Controller2, ICoreWebView2Environment10, ICoreWebView2Settings4,
    ICoreWebView2_4, COREWEBVIEW2_COLOR,
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DownloadStartingEventHandler, NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler,
};
use windows::core::{w, Interface, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
#[cfg(feature = "tauri-webview-test-support")]
use windows::Win32::UI::Shell::GetCurrentProcessExplicitAppUserModelID;
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
#[cfg(feature = "tauri-webview-test-support")]
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible, WS_CAPTION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST, HWND_TOPMOST, MONITORINFOF_PRIMARY, MSG, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_DESTROY, WM_SIZE, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_OVERLAPPEDWINDOW, WS_POPUP, WS_THICKFRAME,
};

use crate::tauri::runtime::{
    MonitorSnapshot, NativeWindowDispatcher, PhysicalPosition, PhysicalSize, WebviewConfig,
    WindowSpec,
};

const WM_RUN_TASK: u32 = WM_APP + 1;
const WM_EXIT_LOOP: u32 = WM_APP + 2;

thread_local! {
    static DESTROY_HOOKS: RefCell<HashMap<isize, Box<dyn FnOnce()>>> = RefCell::new(HashMap::new());
    static CONTROLLERS: RefCell<HashMap<isize, ICoreWebView2Controller>> = RefCell::new(HashMap::new());
}

pub(crate) fn prepare_renderer_environment() {}

unsafe extern "system" fn msg_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_RUN_TASK => {
            let ptr = lparam.0 as *mut Box<dyn FnOnce() + Send>;
            if !ptr.is_null() {
                let task = unsafe { Box::from_raw(ptr) };
                task();
            }
            LRESULT(0)
        }
        WM_EXIT_LOOP => {
            unsafe { PostQuitMessage(wparam.0 as i32) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            CONTROLLERS.with(|map| {
                if let Some(controller) = map.borrow().get(&(hwnd.0 as isize)) {
                    let mut rect = RECT::default();
                    if unsafe { GetClientRect(hwnd, &mut rect) }.is_ok() {
                        let _ = unsafe { controller.SetBounds(rect) };
                    }
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            CONTROLLERS.with(|map| {
                map.borrow_mut().remove(&(hwnd.0 as isize));
            });
            let hook = DESTROY_HOOKS.with(|map| map.borrow_mut().remove(&(hwnd.0 as isize)));
            if let Some(hook) = hook {
                hook();
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub(crate) struct PlatformLoop {
    msg_hwnd: HWND,
    alive: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(crate) struct PlatformHandle {
    msg_hwnd_raw: isize,
    alive: Arc<AtomicBool>,
}

impl PlatformLoop {
    pub(crate) fn new(app_id: Option<&str>) -> Result<(Self, PlatformHandle), String> {
        // SAFETY: STA COM is required by WebView2 on the UI thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        if let Some(app_id) = app_id {
            unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(app_id)) }
                .map_err(|error| format!("AppUserModelID {app_id:?} was refused: {error}"))?;
        }
        let hinstance = unsafe { GetModuleHandleW(None) }
            .map_err(|error| format!("GetModuleHandleW failed: {error}"))?;
        let msg_class = WNDCLASSW {
            lpfnWndProc: Some(msg_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("KernalApiWebviewMsgLoop"),
            ..Default::default()
        };
        let host_class = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("KernalApiWebviewHost"),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&msg_class);
            let _ = RegisterClassW(&host_class);
        }
        let msg_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("KernalApiWebviewMsgLoop"),
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }
        .map_err(|error| format!("failed to create message window: {error}"))?;
        let alive = Arc::new(AtomicBool::new(true));
        let handle = PlatformHandle {
            msg_hwnd_raw: msg_hwnd.0 as isize,
            alive: Arc::clone(&alive),
        };
        Ok((Self { msg_hwnd, alive }, handle))
    }

    pub(crate) fn run(self) -> i32 {
        let mut msg = MSG::default();
        let mut exit_code = 0;
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                exit_code = msg.wParam.0 as i32;
            }
            self.alive.store(false, Ordering::Release);
            let _ = DestroyWindow(self.msg_hwnd);
        }
        exit_code
    }
}

impl PlatformHandle {
    pub(crate) fn post(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        if !self.alive.load(Ordering::Acquire) {
            return Err("event loop closed".into());
        }
        let ptr = Box::into_raw(Box::new(task));
        let ok = unsafe {
            PostMessageW(
                Some(HWND(self.msg_hwnd_raw as *mut _)),
                WM_RUN_TASK,
                WPARAM(0),
                LPARAM(ptr as isize),
            )
        };
        if ok.is_err() {
            drop(unsafe { Box::from_raw(ptr) });
            return Err("PostMessageW failed".into());
        }
        Ok(())
    }

    pub(crate) fn request_exit(&self, code: i32) -> Result<(), String> {
        unsafe {
            PostMessageW(
                Some(HWND(self.msg_hwnd_raw as *mut _)),
                WM_EXIT_LOOP,
                WPARAM(code as usize),
                LPARAM(0),
            )
        }
        .map_err(|error| format!("PostMessageW exit failed: {error}"))
    }
}

pub(crate) fn display_places_windows() -> bool {
    false
}

unsafe extern "system" fn enum_monitor_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut (Vec<MonitorSnapshot>, Option<MonitorSnapshot>)) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(0),
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let scale = f64::from(dpi_x.max(96)) / 96.0;
        let snap = MonitorSnapshot {
            position: PhysicalPosition::new(info.rcMonitor.left, info.rcMonitor.top),
            size: PhysicalSize::new(
                u32::try_from(info.rcMonitor.right - info.rcMonitor.left).unwrap_or(0),
                u32::try_from(info.rcMonitor.bottom - info.rcMonitor.top).unwrap_or(0),
            ),
            work_area_position: PhysicalPosition::new(info.rcWork.left, info.rcWork.top),
            work_area_size: PhysicalSize::new(
                u32::try_from(info.rcWork.right - info.rcWork.left).unwrap_or(0),
                u32::try_from(info.rcWork.bottom - info.rcWork.top).unwrap_or(0),
            ),
            scale_factor: scale,
        };
        if info.dwFlags & MONITORINFOF_PRIMARY != 0 {
            state.1 = Some(snap.clone());
        }
        state.0.push(snap);
    }
    BOOL(1)
}

pub(crate) fn query_monitors() -> (Vec<MonitorSnapshot>, Option<MonitorSnapshot>) {
    let mut state: (Vec<MonitorSnapshot>, Option<MonitorSnapshot>) = (Vec::new(), None);
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_cb),
            LPARAM((&mut state as *mut _) as isize),
        );
    }
    state
}

pub(crate) struct NativeWindow {
    hwnd: HWND,
}

impl NativeWindow {
    pub(crate) fn create(spec: WindowSpec, on_destroy: Box<dyn FnOnce()>) -> Result<Self, String> {
        let hinstance = unsafe { GetModuleHandleW(None) }
            .map_err(|error| format!("GetModuleHandleW failed: {error}"))?;
        let style = if spec.decorations {
            WS_OVERLAPPEDWINDOW
        } else {
            WS_POPUP | WS_THICKFRAME
        };
        let mut ex_style = WINDOW_EX_STYLE(0);
        if spec.always_on_top {
            ex_style |= WS_EX_TOPMOST;
        }
        if spec.skip_taskbar {
            ex_style |= WS_EX_TOOLWINDOW;
        }
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: spec.width.round().max(1.0) as i32,
            bottom: spec.height.round().max(1.0) as i32,
        };
        unsafe {
            let _ = AdjustWindowRectEx(&mut rect, style, false, ex_style);
        }
        let (x, y) = spec
            .position
            .map(|(x, y)| (x.round() as i32, y.round() as i32))
            .unwrap_or((100, 100));
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                w!("KernalApiWebviewHost"),
                &HSTRING::from(&spec.title),
                style,
                x,
                y,
                rect.right - rect.left,
                rect.bottom - rect.top,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }
        .map_err(|error| format!("CreateWindowExW failed: {error}"))?;
        DESTROY_HOOKS.with(|map| {
            map.borrow_mut().insert(hwnd.0 as isize, on_destroy);
        });
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        Ok(Self { hwnd })
    }

    pub(crate) fn close(&self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    pub(crate) fn scale_factor(&self) -> f64 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi == 0 {
            1.0
        } else {
            f64::from(dpi) / 96.0
        }
    }

    pub(crate) fn set_size(&self, width: f64, height: f64) {
        let scale = self.scale_factor();
        let style = WINDOW_STYLE(unsafe { GetWindowLongPtrW(self.hwnd, GWL_STYLE) } as u32);
        let ex_style = WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) } as u32);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: (width * scale).round().max(1.0) as i32,
            bottom: (height * scale).round().max(1.0) as i32,
        };
        unsafe {
            let _ = AdjustWindowRectEx(&mut rect, style, false, ex_style);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub(crate) fn set_position(&self, x: f64, y: f64) {
        let scale = self.scale_factor();
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                (x * scale).round() as i32,
                (y * scale).round() as i32,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub(crate) fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
        }
    }

    pub(crate) fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub(crate) fn set_focus(&self) {
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub(crate) fn set_skip_taskbar(&self, skip: bool) {
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let updated = if skip {
                (style | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize)
            } else {
                (style | WS_EX_APPWINDOW.0 as isize) & !(WS_EX_TOOLWINDOW.0 as isize)
            };
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, updated);
        }
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn title(&self) -> String {
        let len = unsafe { GetWindowTextLengthW(self.hwnd) };
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = unsafe { GetWindowTextW(self.hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn inner_size(&self) -> PhysicalSize {
        let mut rect = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut rect) };
        PhysicalSize::new(
            u32::try_from(rect.right - rect.left).unwrap_or(0),
            u32::try_from(rect.bottom - rect.top).unwrap_or(0),
        )
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn outer_position(&self) -> Result<PhysicalPosition, String> {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut rect) }
            .map_err(|error| format!("GetWindowRect failed: {error}"))?;
        Ok(PhysicalPosition::new(rect.left, rect.top))
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_decorated(&self) -> bool {
        let style = unsafe { GetWindowLongPtrW(self.hwnd, GWL_STYLE) } as u32;
        style & WS_CAPTION.0 != 0
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) }.as_bool()
    }

    #[cfg(feature = "tauri-webview-test-support")]
    pub(crate) fn is_always_on_top(&self) -> bool {
        let style = unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) } as u32;
        style & WS_EX_TOPMOST.0 != 0
    }

    #[allow(dead_code)]
    fn set_topmost(&self, topmost: bool) {
        let insert = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(insert), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }
    }
}

pub(crate) struct NativeWebviewHandle {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

impl NativeWebviewHandle {
    pub(crate) fn controller(&self) -> &ICoreWebView2Controller {
        &self.controller
    }

    pub(crate) fn webview(&self) -> &ICoreWebView2 {
        &self.webview
    }

    pub(crate) fn load_url(&self, url: &str) -> Result<(), String> {
        unsafe { self.webview.Navigate(&HSTRING::from(url)) }
            .map_err(|error| format!("WebView2 Navigate failed: {error}"))
    }
}

fn pump_until<T>(slot: &Rc<RefCell<Option<T>>>) -> Result<T, String> {
    let mut msg = MSG::default();
    while slot.borrow().is_none() {
        let ok = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if !ok.as_bool() {
            return Err("Win32 message loop exited before WebView2 initialized".into());
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(slot.borrow_mut().take().expect("slot filled"))
}

fn pwstr_to_string(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let text = unsafe { ptr.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(ptr.0.cast())) };
    text
}

fn create_controller(hwnd: HWND) -> Result<(ICoreWebView2Controller, ICoreWebView2), String> {
    let env_slot = Rc::new(RefCell::new(None));
    let env_slot_cb = Rc::clone(&env_slot);
    let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |hr, env| {
            let res = hr
                .map_err(|e| format!("WebView2 environment error: {e}"))
                .and_then(|()| env.ok_or_else(|| "null WebView2 environment".to_owned()));
            *env_slot_cb.borrow_mut() = Some(res);
            Ok(())
        },
    ));
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            &env_handler,
        )
    }
    .map_err(|error| format!("CreateCoreWebView2EnvironmentWithOptions failed: {error}"))?;
    let env = pump_until(&env_slot)??;

    let ctrl_slot = Rc::new(RefCell::new(None));
    let ctrl_slot_cb = Rc::clone(&ctrl_slot);
    let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
        move |hr, ctrl| {
            let res = hr
                .map_err(|e| format!("WebView2 controller error: {e}"))
                .and_then(|()| ctrl.ok_or_else(|| "null WebView2 controller".to_owned()));
            *ctrl_slot_cb.borrow_mut() = Some(res);
            Ok(())
        },
    ));
    if let Ok(env10) = env.cast::<ICoreWebView2Environment10>() {
        if let Ok(options) = unsafe { env10.CreateCoreWebView2ControllerOptions() } {
            let _ = unsafe { options.SetIsInPrivateModeEnabled(true) };
            unsafe {
                env10.CreateCoreWebView2ControllerWithOptions(hwnd, &options, &ctrl_handler)
            }
            .map_err(|error| format!("CreateCoreWebView2ControllerWithOptions failed: {error}"))?;
        } else {
            unsafe { env.CreateCoreWebView2Controller(hwnd, &ctrl_handler) }
                .map_err(|error| format!("CreateCoreWebView2Controller failed: {error}"))?;
        }
    } else {
        unsafe { env.CreateCoreWebView2Controller(hwnd, &ctrl_handler) }
            .map_err(|error| format!("CreateCoreWebView2Controller failed: {error}"))?;
    }
    let controller = pump_until(&ctrl_slot)??;
    let webview = unsafe { controller.CoreWebView2() }
        .map_err(|error| format!("CoreWebView2 failed: {error}"))?;
    Ok((controller, webview))
}

fn wire_handlers(webview: &ICoreWebView2, config: WebviewConfig) {
    if let Some(source) = config.bootstrap_source.as_deref() {
        let _ = unsafe {
            webview.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(source), None)
        };
    }
    let on_navigate = config.on_navigate;
    let mut token = 0i64;
    let nav_handler = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let mut uri = PWSTR::null();
            if unsafe { args.Uri(&mut uri) }.is_ok() {
                let url = pwstr_to_string(uri);
                if !on_navigate(url) {
                    let _ = unsafe { args.SetCancel(true) };
                }
            }
        }
        Ok(())
    }));
    let _ = unsafe { webview.add_NavigationStarting(&nav_handler, &mut token) };

    let on_new_window = config.on_new_window;
    let popup_handler = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let mut uri = PWSTR::null();
            let url = if unsafe { args.Uri(&mut uri) }.is_ok() {
                pwstr_to_string(uri)
            } else {
                String::new()
            };
            on_new_window(url);
            let _ = unsafe { args.SetHandled(true) };
        }
        Ok(())
    }));
    let _ = unsafe { webview.add_NewWindowRequested(&popup_handler, &mut token) };

    let on_finished = config.on_page_load_finished;
    let completed_handler = NavigationCompletedEventHandler::create(Box::new(move |wv, _| {
        if let Some(wv) = wv {
            let mut uri = PWSTR::null();
            if unsafe { wv.Source(&mut uri) }.is_ok() {
                on_finished(pwstr_to_string(uri));
            }
        }
        Ok(())
    }));
    let _ = unsafe { webview.add_NavigationCompleted(&completed_handler, &mut token) };

    if let Ok(webview4) = webview.cast::<ICoreWebView2_4>() {
        let download_handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let _ = unsafe { args.SetCancel(true) };
            }
            Ok(())
        }));
        let _ = unsafe { webview4.add_DownloadStarting(&download_handler, &mut token) };
    }
}

pub(crate) fn build_webview(
    window: &NativeWindowDispatcher,
    config: WebviewConfig,
) -> Result<NativeWebviewHandle, String> {
    window.with_ui_window(|native_win| {
        let hwnd = native_win.hwnd;
        let (controller, webview) = create_controller(hwnd)?;
        if let Ok(settings) = unsafe { webview.Settings() } {
            let _ = unsafe { settings.SetAreDevToolsEnabled(false) };
            let _ = unsafe { settings.SetIsWebMessageEnabled(false) };
            if let Ok(settings4) = settings.cast::<ICoreWebView2Settings4>() {
                let _ = unsafe { settings4.SetIsGeneralAutofillEnabled(false) };
            }
        }
        if config.transparent {
            if let Ok(ctrl2) = controller.cast::<ICoreWebView2Controller2>() {
                let _ = unsafe {
                    ctrl2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                        A: 0,
                        R: 0,
                        G: 0,
                        B: 0,
                    })
                };
            }
        }
        wire_handlers(&webview, config);
        let mut rect = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rect) }.is_ok() {
            let _ = unsafe { controller.SetBounds(rect) };
        }
        let _ = unsafe { controller.SetIsVisible(true) };
        CONTROLLERS.with(|map| {
            map.borrow_mut().insert(hwnd.0 as isize, controller.clone());
        });
        Ok(NativeWebviewHandle {
            controller,
            webview,
        })
    })
}

pub(crate) fn exclude_from_taskbar(window: &NativeWindowDispatcher) -> Result<(), String> {
    window.with_ui_window(|native_win| {
        native_win.set_skip_taskbar(true);
        Ok(())
    })
}

#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn verify_presentation(
    window: &NativeWindowDispatcher,
    _webview: Option<&NativeWebviewHandle>,
    expected: &crate::tauri::ExpectedPresentation<'_>,
) -> Result<(), String> {
    let crate::tauri::ExpectedPresentation {
        app_id,
        decorations,
        transparent,
        skip_taskbar,
    } = expected;
    let _ = (decorations, transparent);
    if let Some(app_id) = app_id {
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
    window.with_ui_window(|native_win| {
        let style = unsafe { GetWindowLongPtrW(native_win.hwnd, GWL_EXSTYLE) };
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

#[cfg(feature = "tauri-webview-test-support")]
pub(crate) fn client_logical_size(
    _window: &NativeWindowDispatcher,
) -> Result<Option<(f64, f64)>, String> {
    Ok(None)
}
