//! Windows native window host for `gfx-egui` (Win32 `HWND` + GDI `StretchDIBits`).
//!
//! Eliminates `winit` on Windows by driving a Win32 message loop, top-level
//! `HWND`, keyboard/pointer input translation, and GDI framebuffer blitting
//! directly through `windows` and `windows-sys`.

use std::cell::RefCell;
use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use raw_window_handle::{RawWindowHandle, Win32WindowHandle};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, ReleaseDC, ScreenToClient, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FlashWindowEx, GetClientRect, GetCursorPos, GetSystemMetrics, MsgWaitForMultipleObjects,
    PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow, SetWindowPos,
    ShowWindow, TranslateMessage, WindowFromPoint, CW_USEDEFAULT, FLASHWINFO, FLASHW_ALL,
    FLASHW_TIMERNOFG, MSG, PM_REMOVE, QS_ALLINPUT, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SW_SHOW, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_MAXIMIZEBOX,
    WS_OVERLAPPEDWINDOW, WS_POPUP, WS_THICKFRAME,
};
use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent,
    TME_LEAVE, TRACKMOUSEEVENT, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1,
    VK_F12, VK_F4, VK_HOME, VK_INSERT, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CAPTURECHANGED, WM_SYSCHAR};

use zeroize::Zeroizing;

use crate::gfx::{GfxError, GfxErrorKind};
use crate::gfx_egui::runner::{FrameHost, NativeWindowSpec, CLIPBOARD_TEXT_LIMIT};
use crate::gfx_egui::window_dock::DockUpdate;

const WM_WAKE_REPAINT: u32 = WM_APP + 1;
// WinUser.h. The generated binding requires the unrelated UI Controls feature.
const WM_MOUSELEAVE: u32 = 0x02a3;

fn backend_error(error: impl std::fmt::Display) -> GfxError {
    GfxError::new(GfxErrorKind::Backend, error.to_string())
}

struct WinHostState {
    host: FrameHost,
    width: u32,
    height: u32,
    ppp: f32,
    tracking_leave: bool,
    buttons_down: u8,
    high_surrogate: Option<u16>,
}

thread_local! {
    /// The running window's state. Win32 sends many messages synchronously,
    /// from inside the call that caused them, and `wnd_proc` borrows this cell
    /// to handle them. A second borrow panics in a callback that cannot unwind
    /// and aborts the process, so never call Win32 functions that can send
    /// messages (window, focus, clipboard and shell calls) while it is borrowed.
    static ACTIVE_STATE: RefCell<Option<WinHostState>> = const { RefCell::new(None) };
}

/// Run `f` on the live window's state; `None` once the window is torn down.
/// `f` must not call Win32 functions that can send messages.
fn with_state<R>(f: impl FnOnce(&mut WinHostState) -> R) -> Option<R> {
    ACTIVE_STATE.with_borrow_mut(|slot| slot.as_mut().map(f))
}

fn current_modifiers() -> egui::Modifiers {
    // SAFETY: `GetKeyState` queries the current thread's message key state.
    let down = |vk: u16| unsafe { (GetKeyState(i32::from(vk)) as u16 & 0x8000) != 0 };
    let ctrl = down(VK_CONTROL);
    egui::Modifiers {
        alt: down(VK_MENU),
        ctrl,
        shift: down(VK_SHIFT),
        mac_cmd: false,
        command: ctrl,
    }
}

fn low_i16(value: isize) -> i16 {
    (value as u32 & 0xFFFF) as i16
}

fn high_i16(value: isize) -> i16 {
    ((value as u32 >> 16) & 0xFFFF) as i16
}

#[allow(clippy::cast_precision_loss, reason = "pointer coordinates fit in f32")]
fn pointer_pos(lparam: LPARAM, ppp: f32) -> egui::Pos2 {
    let x = f32::from(low_i16(lparam.0)) / ppp.max(0.5);
    let y = f32::from(high_i16(lparam.0)) / ppp.max(0.5);
    egui::pos2(x, y)
}

fn map_vk(vk: u16) -> Option<egui::Key> {
    match vk {
        x if x == VK_RETURN => Some(egui::Key::Enter),
        x if x == VK_ESCAPE => Some(egui::Key::Escape),
        x if x == VK_BACK => Some(egui::Key::Backspace),
        x if x == VK_TAB => Some(egui::Key::Tab),
        x if x == VK_SPACE => Some(egui::Key::Space),
        x if x == VK_INSERT => Some(egui::Key::Insert),
        x if x == VK_DELETE => Some(egui::Key::Delete),
        x if x == VK_HOME => Some(egui::Key::Home),
        x if x == VK_END => Some(egui::Key::End),
        x if x == VK_PRIOR => Some(egui::Key::PageUp),
        x if x == VK_NEXT => Some(egui::Key::PageDown),
        x if x == VK_LEFT => Some(egui::Key::ArrowLeft),
        x if x == VK_RIGHT => Some(egui::Key::ArrowRight),
        x if x == VK_UP => Some(egui::Key::ArrowUp),
        x if x == VK_DOWN => Some(egui::Key::ArrowDown),
        0x30..=0x39 => egui::Key::from_name(&char::from(vk as u8).to_string()),
        0x41..=0x5A => egui::Key::from_name(&char::from(vk as u8).to_string()),
        x if (VK_F1..=VK_F12).contains(&x) => egui::Key::from_name(&format!("F{}", x - VK_F1 + 1)),
        _ => None,
    }
}

/// Read the clipboard's `CF_UNICODETEXT` for a paste request. `None` when the
/// clipboard holds no text, is held open by another process, or is larger
/// than [`CLIPBOARD_TEXT_LIMIT`] (dropped rather than silently truncated).
fn read_clipboard_text() -> Option<Zeroizing<String>> {
    let format = u32::from(CF_UNICODETEXT);
    // SAFETY: plain Win32 clipboard queries on the UI thread; a null owner
    // associates the open clipboard with this task.
    if unsafe { IsClipboardFormatAvailable(format) } == 0
        || unsafe { OpenClipboard(std::ptr::null_mut()) } == 0
    {
        return None;
    }
    // SAFETY: the clipboard is open, so the handle stays valid until
    // `CloseClipboard`; the lock is released before closing.
    let text = unsafe {
        let handle = GetClipboardData(format);
        let units = if handle.is_null() {
            0
        } else {
            GlobalSize(handle) / 2
        };
        let data = if units == 0 || units > CLIPBOARD_TEXT_LIMIT {
            std::ptr::null_mut()
        } else {
            GlobalLock(handle).cast::<u16>()
        };
        let text = (!data.is_null()).then(|| {
            let wide = std::slice::from_raw_parts(data, units);
            let len = wide.iter().position(|&unit| unit == 0).unwrap_or(units);
            Zeroizing::new(String::from_utf16_lossy(&wide[..len]))
        });
        if !data.is_null() {
            GlobalUnlock(handle);
        }
        text
    };
    // SAFETY: closes the clipboard this function opened.
    unsafe { CloseClipboard() };
    text
}

/// Replace the clipboard with `text` as `CF_UNICODETEXT` for a copy request.
/// A clipboard held open by another process drops the copy.
fn write_clipboard_text(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: plain Win32 clipboard calls on the UI thread. The block is
    // sized for `wide`, written while locked, and owned by the system once
    // `SetClipboardData` succeeds; it is freed here only when it does not.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return;
        }
        let block = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
        if !block.is_null() {
            let data = GlobalLock(block).cast::<u16>();
            let stored = !data.is_null() && {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), data, wide.len());
                GlobalUnlock(block);
                EmptyClipboard() != 0
                    && !SetClipboardData(u32::from(CF_UNICODETEXT), block).is_null()
            };
            if !stored {
                GlobalFree(block);
            }
        }
        CloseClipboard();
    }
}

/// Answer a paste request. Reading asks the clipboard owner to render its
/// data, and waiting for that reply dispatches messages sent to this window.
fn paste_clipboard() {
    if let Some(text) = read_clipboard_text() {
        with_state(|state| state.host.paste(text));
    }
}

fn decode_wm_char(high_surrogate: &mut Option<u16>, unit: u16) -> Option<char> {
    if (0xD800..=0xDBFF).contains(&unit) {
        *high_surrogate = Some(unit);
        return None;
    }
    if (0xDC00..=0xDFFF).contains(&unit) {
        let high = high_surrogate.take()?;
        return char::decode_utf16([high, unit]).next()?.ok();
    }
    *high_surrogate = None;
    char::from_u32(u32::from(unit))
}

#[derive(Debug, PartialEq, Eq)]
enum Capture {
    Acquire,
    Release,
    Keep,
}

fn cancel_drag(state: &mut WinHostState) {
    let down = std::mem::take(&mut state.buttons_down);
    if down == 0 {
        return;
    }
    // Capture can be stolen by a modal dialog. End each drag outside the
    // client so the next move cannot keep dragging or click an old target.
    for button in [
        egui::PointerButton::Primary,
        egui::PointerButton::Secondary,
        egui::PointerButton::Middle,
    ] {
        if down & (1 << button as u8) != 0 {
            state.host.push_event(egui::Event::PointerButton {
                pos: egui::pos2(-1.0, -1.0),
                button,
                pressed: false,
                modifiers: current_modifiers(),
            });
        }
    }
    state.tracking_leave = false;
    state.host.push_event(egui::Event::PointerGone);
}

fn dispatch_button(state: &mut WinHostState, msg: u32, lparam: LPARAM) -> Capture {
    let (button, pressed) = match msg {
        WM_LBUTTONDOWN => (egui::PointerButton::Primary, true),
        WM_LBUTTONUP => (egui::PointerButton::Primary, false),
        WM_RBUTTONDOWN => (egui::PointerButton::Secondary, true),
        WM_RBUTTONUP => (egui::PointerButton::Secondary, false),
        WM_MBUTTONDOWN => (egui::PointerButton::Middle, true),
        _ => (egui::PointerButton::Middle, false),
    };
    state.host.push_event(egui::Event::PointerButton {
        pos: pointer_pos(lparam, state.ppp),
        button,
        pressed,
        modifiers: current_modifiers(),
    });
    let was_down = state.buttons_down != 0;
    let mask = 1 << button as u8;
    if pressed {
        state.buttons_down |= mask;
    } else {
        state.buttons_down &= !mask;
    }
    match (was_down, state.buttons_down != 0) {
        (false, true) => Capture::Acquire,
        (true, false) => Capture::Release,
        _ => Capture::Keep,
    }
}

fn dispatch_win_message(
    state: &mut WinHostState,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Capture {
    match msg {
        WM_DPICHANGED => {
            state.ppp = dpi_scale((wparam.0 & 0xffff) as u32);
            state.host.schedule_repaint(Duration::ZERO);
        }
        WM_SIZE => {
            // Client dimensions are unsigned, unlike mouse coordinates.
            state.width = (lparam.0 as u32 & 0xffff).max(1);
            state.height = ((lparam.0 as u32 >> 16) & 0xffff).max(1);
            state.host.schedule_repaint(Duration::ZERO);
        }
        WM_SETFOCUS => {
            if !state.host.is_focused() {
                state.host.set_focused(true);
            }
        }
        WM_KILLFOCUS => {
            if state.host.is_focused() {
                state.host.set_focused(false);
            }
        }
        WM_CAPTURECHANGED => cancel_drag(state),
        WM_MOUSELEAVE => {
            if std::mem::take(&mut state.tracking_leave) {
                state.host.push_event(egui::Event::PointerGone);
            }
        }
        WM_MOUSEMOVE => {
            state
                .host
                .push_event(egui::Event::PointerMoved(pointer_pos(lparam, state.ppp)));
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
        | WM_MBUTTONUP => {
            return dispatch_button(state, msg, lparam);
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = f32::from(high_i16(wparam.0 as isize)) / 120.0;
            let vec = if msg == WM_MOUSEWHEEL {
                egui::vec2(0.0, delta)
            } else {
                egui::vec2(-delta, 0.0)
            };
            state.host.push_event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec,
                phase: egui::TouchPhase::Move,
                modifiers: current_modifiers(),
            });
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let repeat = pressed && (lparam.0 & (1 << 30)) != 0;
            if let Some(key) = map_vk((wparam.0 & 0xFFFF) as u16) {
                state.host.push_event(egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat,
                    modifiers: current_modifiers(),
                });
            }
        }
        WM_CHAR => {
            if let Some(ch) = decode_wm_char(&mut state.high_surrogate, (wparam.0 & 0xFFFF) as u16)
            {
                if !ch.is_control() {
                    state.host.push_event(egui::Event::Text(ch.to_string()));
                }
            }
        }
        _ => {}
    }
    Capture::Keep
}

fn track_leave(hwnd: HWND) -> bool {
    let mut request = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd.0,
        dwHoverTime: 0,
    };
    // SAFETY: the request references the live client window on this thread.
    unsafe { TrackMouseEvent(&mut request) != 0 }
}

fn client_cursor(hwnd: HWND) -> Option<POINT> {
    let mut pos = POINT::default();
    // SAFETY: pos is writable and remains valid for the call.
    unsafe { GetCursorPos(&mut pos).ok()? };
    client_point(hwnd, pos)
}

fn client_point(hwnd: HWND, mut pos: POINT) -> Option<POINT> {
    // SAFETY: pos is writable, hwnd belongs to this UI thread. A window
    // covering the resized client must not leave a hover behind.
    unsafe {
        (WindowFromPoint(pos) == hwnd && ScreenToClient(hwnd, &mut pos).as_bool()).then_some(pos)
    }
}

fn refresh_hover(state: &mut WinHostState, cursor: Option<POINT>) {
    if state.tracking_leave {
        update_pointer(state, cursor);
    }
}

fn update_pointer(state: &mut WinHostState, cursor: Option<POINT>) -> bool {
    if let Some(pos) = cursor.filter(|p| {
        (0..state.width as i32).contains(&p.x) && (0..state.height as i32).contains(&p.y)
    }) {
        let point = egui::pos2(pos.x as f32, pos.y as f32) / state.ppp;
        state.host.push_event(egui::Event::PointerMoved(point));
        true
    } else {
        state.tracking_leave = false;
        state.host.push_event(egui::Event::PointerGone);
        false
    }
}

fn dispatch_input(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) {
    // Wheel coordinates are signed screen pixels, unlike WM_MOUSEMOVE.
    // Refresh the target even when no preceding motion was delivered.
    let wheel = matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL).then(|| {
        client_point(
            hwnd,
            POINT {
                x: i32::from(low_i16(lparam.0)),
                y: i32::from(high_i16(lparam.0)),
            },
        )
    });
    let Some((capture, track, paste)) = with_state(|state| {
        if let Some(cursor) = wheel {
            let track = update_pointer(state, cursor) && !state.tracking_leave;
            let capture = dispatch_win_message(state, msg, wparam, lparam);
            return (capture, track, false);
        }
        let capture = dispatch_win_message(state, msg, wparam, lparam);
        let track = !state.tracking_leave
            && matches!(
                msg,
                WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN
            )
            && (0..state.width as i32).contains(&i32::from(low_i16(lparam.0)))
            && (0..state.height as i32).contains(&i32::from(high_i16(lparam.0)));
        (capture, track, state.host.take_paste_request())
    }) else {
        return;
    };
    if paste {
        paste_clipboard();
    }
    // Capture changes can synchronously send WM_CAPTURECHANGED. Apply them
    // only after dropping the borrow and never release another HWND's capture.
    unsafe {
        match capture {
            Capture::Acquire => {
                SetCapture(hwnd.0);
            }
            Capture::Release if GetCapture() == hwnd.0 => {
                ReleaseCapture();
            }
            _ => {}
        }
    }
    if track && track_leave(hwnd) {
        with_state(|state| state.tracking_leave = true);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE => {
            with_state(|state| state.host.request_close());
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_WAKE_REPAINT | WM_SYSCHAR => LRESULT(0),
        _ => {
            // SetFocus and SetWindowPos can synchronously re-enter wnd_proc.
            // Keep both outside the mutable thread-local state borrow.
            if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN)
                && unsafe { GetFocus() } != hwnd.0
            {
                let _ = unsafe { SetFocus(hwnd.0) };
            }
            dispatch_input(hwnd, msg, wparam, lparam);
            if msg == WM_DPICHANGED {
                // SAFETY: Win32 supplies a suggested outer RECT valid for the
                // duration of this message. Copy before sending nested events.
                if let Some(rect) = unsafe { (lparam.0 as *const RECT).as_ref() }.copied() {
                    let _ = unsafe {
                        SetWindowPos(
                            hwnd,
                            None,
                            rect.left,
                            rect.top,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                            SWP_NOACTIVATE | SWP_NOZORDER,
                        )
                    };
                }
                // The new window origin and client scale may both have changed.
                // Query outside the borrow, since hit testing can re-enter us.
                let cursor = client_cursor(hwnd);
                with_state(|state| refresh_hover(state, cursor));
                return LRESULT(0);
            }
            if matches!(msg, WM_SYSKEYDOWN | WM_SYSKEYUP) && (wparam.0 & 0xFFFF) as u16 != VK_F4 {
                // Suppress Win32's modal system-menu loop on Alt / Alt+1..4 so
                // the next keystroke is never swallowed; leave Alt+F4 intact.
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn blit_rgba(hwnd: HWND, width: u32, height: u32, rgba: &[u8], scratch: &mut Vec<u8>) {
    if width == 0 || height == 0 {
        return;
    }
    let Ok(w) = i32::try_from(width) else { return };
    let Ok(h) = i32::try_from(height) else { return };
    scratch.resize(rgba.len(), 0);
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(scratch.as_chunks_mut::<4>().0)
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: Default::default(),
    };
    // SAFETY: `hwnd` is live on this thread and `scratch` has `width * height * 4` bytes.
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if !hdc.is_invalid() {
            let _ = StretchDIBits(
                hdc,
                0,
                0,
                w,
                h,
                0,
                0,
                w,
                h,
                Some(scratch.as_ptr().cast()),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            let _ = ReleaseDC(Some(hwnd), hdc);
        }
    }
}

/// Keep the embedding process and the caller's next window unaffected.
struct ThreadDpi(DPI_AWARENESS_CONTEXT);

impl ThreadDpi {
    fn enter() -> Result<Self, GfxError> {
        // SAFETY: these constants are valid Win32 DPI contexts. Windows 10
        // 1607 supports the original per-monitor mode but predates v2.
        for context in [
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
        ] {
            let previous = unsafe { SetThreadDpiAwarenessContext(context) };
            if !previous.0.is_null() {
                return Ok(Self(previous));
            }
        }
        Err(backend_error("could not enable per-monitor DPI awareness"))
    }
}

impl Drop for ThreadDpi {
    fn drop(&mut self) {
        // SAFETY: restore the value captured on this same UI thread.
        let _ = unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

#[allow(clippy::cast_precision_loss, reason = "DPI fits in f32")]
fn dpi_scale(dpi: u32) -> f32 {
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

fn outer_size(
    size: (f32, f32),
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    dpi: u32,
) -> Result<(i32, i32), GfxError> {
    let scale = dpi_scale(dpi);
    let mut rect = RECT {
        right: (size.0 * scale).round().max(1.0) as i32,
        bottom: (size.1 * scale).round().max(1.0) as i32,
        ..RECT::default()
    };
    // SAFETY: the client rectangle is writable and there is no menu.
    unsafe { AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi) }
        .map_err(backend_error)?;
    Ok((rect.right - rect.left, rect.bottom - rect.top))
}

// Virtual desktop coordinates share one origin and one scale across monitors.
// Only the inner window size uses the eventual monitor's own DPI.
fn desktop_position((x, y): (f32, f32), system_dpi: u32) -> (i32, i32) {
    let scale = dpi_scale(system_dpi);
    ((x * scale).round() as i32, (y * scale).round() as i32)
}

fn create_native_window(spec: &NativeWindowSpec) -> Result<HWND, GfxError> {
    let class_name = w!("KernalGfxWindow");
    // SAFETY: standard Win32 class registration + window creation on the UI thread.
    unsafe {
        let hinstance = GetModuleHandleW(None).map_err(backend_error)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let mut style = if spec.decorations {
            WS_OVERLAPPEDWINDOW
        } else {
            WS_POPUP
        };
        if !spec.resizable {
            style &= !(WS_THICKFRAME | WS_MAXIMIZEBOX);
        }
        let mut ex_style = WINDOW_EX_STYLE(0);
        if spec.always_on_top {
            ex_style |= WS_EX_TOPMOST;
        }
        if spec.transparent || spec.click_through {
            ex_style |= WS_EX_LAYERED;
        }
        if spec.click_through {
            ex_style |= WS_EX_TRANSPARENT;
        }
        let system_dpi = GetDpiForSystem();
        let (win_w, win_h) = outer_size(spec.size, style, ex_style, system_dpi)?;
        let (x, y) = if let Some(position) = spec.position {
            desktop_position(position, system_dpi)
        } else if spec.centered {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            (((sw - win_w) / 2).max(0), ((sh - win_h) / 2).max(0))
        } else {
            (CW_USEDEFAULT, CW_USEDEFAULT)
        };
        let title = HSTRING::from(spec.title.as_str());
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(backend_error)?;
        // The OS or an explicit position can select a secondary monitor.
        // Correct the initial estimate while the window is still hidden.
        let dpi = GetDpiForWindow(hwnd);
        if dpi != 0 && dpi != system_dpi {
            let resized = outer_size(spec.size, style, ex_style, dpi).and_then(|(w, h)| {
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE,
                )
                .map_err(backend_error)
            });
            if let Err(error) = resized {
                let _ = DestroyWindow(hwnd);
                return Err(error);
            }
        }
        Ok(hwnd)
    }
}

fn focus_native_window(hwnd: HWND) {
    // SAFETY: hwnd belongs to this thread and remains live during activation.
    unsafe {
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd.0);
    }
}

fn flash_native_window(hwnd: HWND) {
    let info = FLASHWINFO {
        cbSize: u32::try_from(std::mem::size_of::<FLASHWINFO>()).unwrap_or(0),
        hwnd,
        dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
        uCount: 3,
        dwTimeout: 0,
    };
    // SAFETY: `info` points to a valid `FLASHWINFO` for this live window.
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

fn show_native_window(hwnd: HWND, active: bool) {
    // SAFETY: `hwnd` was just created on this UI thread and `ACTIVE_STATE` is
    // already populated, so synchronous `WM_SIZE` / `WM_SETFOCUS` callbacks
    // inside `ShowWindow` reach `dispatch_win_message`.
    unsafe {
        let _ = ShowWindow(hwnd, if active { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if active {
            focus_native_window(hwnd);
        }
    }
}

fn initial_state(hwnd: HWND, host: FrameHost) -> WinHostState {
    let mut rect = RECT::default();
    // SAFETY: hwnd is the newly created window on the current thread.
    let dpi = unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
        GetDpiForWindow(hwnd)
    };
    WinHostState {
        host,
        width: (rect.right - rect.left).max(1) as u32,
        height: (rect.bottom - rect.top).max(1) as u32,
        ppp: dpi_scale(dpi),
        tracking_leave: false,
        buttons_down: 0,
        high_surrogate: None,
    }
}

pub(crate) fn run(spec: NativeWindowSpec, mut host: FrameHost) -> Result<(), GfxError> {
    let _dpi = ThreadDpi::enter()?;
    let hwnd = create_native_window(&spec)?;
    let hwnd_raw = hwnd.0 as isize;
    if let Some(nz) = NonZeroIsize::new(hwnd_raw) {
        host.attach_dock(RawWindowHandle::Win32(Win32WindowHandle::new(nz)))?;
    }
    let alive = Arc::new(AtomicBool::new(true));
    let wake_alive = Arc::clone(&alive);
    host.set_wake_callback(move || {
        if wake_alive.load(Ordering::Acquire) {
            // SAFETY: `hwnd_raw` is valid while `alive` is true.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_WAKE_REPAINT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
    ACTIVE_STATE.set(Some(initial_state(hwnd, host)));
    show_native_window(hwnd, spec.active);
    let focused_now = unsafe { GetFocus() } == hwnd.0;
    with_state(|state| {
        if focused_now && !state.host.is_focused() {
            state.host.set_focused(true);
        }
    });

    let mut scratch = Vec::new();
    let mut msg = MSG::default();
    loop {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                with_state(|state| state.host.request_close());
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let Some(requests) = with_state(|state| {
            if state.host.repaint_due() {
                paint_win_frame(hwnd, state, &mut scratch);
            }
            FrameRequests::take(&mut state.host)
        }) else {
            break;
        };
        if requests.apply(hwnd) {
            break;
        }
        // Serving the requests can schedule a repaint, so read this last.
        let delay = with_state(|state| state.host.next_repaint_delay()).flatten();
        let timeout_ms = delay
            .map(|d| u32::try_from(d.as_millis()).unwrap_or(u32::MAX - 1))
            .unwrap_or(500);
        // SAFETY: waits for Win32 messages or the repaint deadline.
        unsafe {
            let _ = MsgWaitForMultipleObjects(None, false, timeout_ms, QS_ALLINPUT);
        }
    }

    alive.store(false, Ordering::Release);
    // Unregistering the AppBar can send messages, and so can whatever the app
    // drops. Take the state out first; a late message then finds no window.
    let state = ACTIVE_STATE.take();
    if let Some(mut state) = state {
        state.host.detach_dock();
    }
    // SAFETY: `hwnd` was created in this function and is now closing.
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

fn paint_win_frame(hwnd: HWND, state: &mut WinHostState, scratch: &mut Vec<u8>) {
    let rgba = state.host.render(state.width, state.height, state.ppp);
    blit_rgba(hwnd, state.width, state.height, rgba, scratch);
}

/// What a frame asked of the native window. Collected while the window state
/// is borrowed and served by [`Self::apply`] afterwards, because every one of
/// these Win32 calls can synchronously send messages back into `wnd_proc`.
struct FrameRequests {
    closed: bool,
    copy: Option<String>,
    paste: bool,
    dock: Option<DockUpdate>,
    attention: bool,
    focus: bool,
}

impl FrameRequests {
    fn take(host: &mut FrameHost) -> Self {
        Self {
            closed: host.should_close(),
            copy: host.take_copy_request(),
            paste: host.take_paste_request(),
            dock: host.take_dock_update(),
            attention: host.take_attention_request(),
            focus: host.take_focus_request(),
        }
    }

    /// Serve the requests; true when the window should close.
    fn apply(self, hwnd: HWND) -> bool {
        if let Some(text) = self.copy {
            write_clipboard_text(&text);
        }
        if let Some(update) = self.dock {
            let dock = update.apply();
            with_state(|state| state.host.restore_dock(dock));
        }
        if self.closed {
            return true;
        }
        if self.paste {
            paste_clipboard();
        }
        if self.attention {
            flash_native_window(hwnd);
        }
        if self.focus {
            focus_native_window(hwnd);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::{App, Frame, WindowOptions};

    struct Empty;

    impl App for Empty {
        fn frame(&mut self, _: &mut Frame<'_>) {}
    }

    fn test_window(app: impl App + 'static) -> WinHostState {
        WinHostState {
            host: FrameHost::new(&WindowOptions::new("dpi"), Box::new(app), None),
            width: 320,
            height: 200,
            ppp: 1.0,
            tracking_leave: true,
            buttons_down: 0,
            high_surrogate: None,
        }
    }

    #[test]
    #[ignore = "native desktop nightly, release or explicit DPI run"]
    fn native_dpi_context_is_scoped_to_the_window_thread() {
        use windows::Win32::UI::HiDpi::{
            AreDpiAwarenessContextsEqual, GetAwarenessFromDpiAwarenessContext,
            GetThreadDpiAwarenessContext, DPI_AWARENESS_PER_MONITOR_AWARE,
        };

        // SAFETY: these queries inspect only the current thread's DPI mode.
        let previous = unsafe { GetThreadDpiAwarenessContext() };
        {
            let _dpi = ThreadDpi::enter().unwrap();
            let awareness =
                unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
            assert_eq!(awareness, DPI_AWARENESS_PER_MONITOR_AWARE);
        }
        assert!(
            unsafe { AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), previous) }
                .as_bool()
        );
    }

    #[test]
    #[ignore = "native desktop nightly, release or explicit DPI run"]
    fn native_dpi_absolute_placement_scales_signed_virtual_desktop_points() {
        assert_eq!(desktop_position((-120.5, 52.5), 144), (-181, 79));
        assert_eq!(desktop_position((1280.0, -300.0), 120), (1600, -375));
        assert_eq!(desktop_position((32.0, 14.0), 96), (32, 14));
    }

    #[test]
    #[ignore = "native desktop nightly, release or explicit DPI run"]
    fn native_dpi_hover_reprojects_and_clears_on_leave() {
        use crate::gfx::Event;
        use std::rc::Rc;

        struct Recorder(Rc<RefCell<Vec<Event>>>);
        impl App for Recorder {
            fn frame(&mut self, frame: &mut Frame<'_>) {
                self.0.borrow_mut().extend_from_slice(frame.events());
            }
        }

        let events = Rc::new(RefCell::new(Vec::new()));
        let mut state = test_window(Recorder(Rc::clone(&events)));
        dispatch_win_message(
            &mut state,
            WM_MOUSEMOVE,
            WPARAM(0),
            LPARAM(150 | (75 << 16)),
        );
        dispatch_win_message(
            &mut state,
            WM_DPICHANGED,
            WPARAM(144 | (144 << 16)),
            LPARAM(0),
        );
        refresh_hover(&mut state, Some(POINT { x: 150, y: 75 }));
        dispatch_win_message(&mut state, WM_MOUSELEAVE, WPARAM(0), LPARAM(0));
        assert!(!state.tracking_leave);
        refresh_hover(&mut state, Some(POINT { x: 42, y: 14 }));
        state.host.render(state.width, state.height, state.ppp);
        let observed: Vec<_> = events
            .borrow()
            .iter()
            .filter_map(|e| match e {
                Event::PointerMoved { x, y } => Some(Some((*x, *y))),
                Event::PointerLeft => Some(None),
                _ => None,
            })
            .collect();
        assert_eq!(observed, [Some((150.0, 75.0)), Some((100.0, 50.0)), None]);
    }

    #[test]
    #[ignore = "native desktop nightly, release or explicit DPI run"]
    fn native_dpi_capture_lasts_until_last_button_and_resets_on_loss() {
        let mut state = test_window(Empty);
        let mut send = |msg| dispatch_win_message(&mut state, msg, WPARAM(0), LPARAM(0));
        assert_eq!(send(WM_LBUTTONDOWN), Capture::Acquire);
        assert_eq!(send(WM_RBUTTONDOWN), Capture::Keep);
        assert_eq!(send(WM_MOUSELEAVE), Capture::Keep);
        assert_eq!(send(WM_LBUTTONUP), Capture::Keep);
        assert_eq!(send(WM_RBUTTONUP), Capture::Release);
        assert_eq!(send(WM_CAPTURECHANGED), Capture::Keep);
        assert_eq!(send(WM_MBUTTONDOWN), Capture::Acquire);
        assert_eq!(send(WM_CAPTURECHANGED), Capture::Keep);
        assert_eq!(send(WM_LBUTTONDOWN), Capture::Acquire);
    }

    #[test]
    #[ignore = "native desktop nightly, release or explicit DPI run"]
    fn native_dpi_client_size_is_logical_and_rounded_once() {
        let size = outer_size((801.0, 603.0), WS_POPUP, WINDOW_EX_STYLE(0), 144).unwrap();
        assert_eq!(size, (1202, 905));
    }

    #[test]
    #[ignore = "native desktop nightly, release or explicit DPI run"]
    fn native_dpi_transition_updates_pointer_before_next_paint() {
        let mut state = test_window(Empty);
        dispatch_win_message(&mut state, WM_SIZE, WPARAM(0), LPARAM(40_000 | (600 << 16)));
        assert_eq!((state.width, state.height), (40_000, 600));
        for (dpi, x, y) in [(144, 150, 75), (192, 200, 100), (96, 100, 50)] {
            dispatch_win_message(
                &mut state,
                WM_DPICHANGED,
                WPARAM(dpi | (dpi << 16)),
                LPARAM(0),
            );
            assert_eq!(
                pointer_pos(LPARAM(x | (y << 16)), state.ppp),
                egui::pos2(100.0, 50.0)
            );
        }
    }

    #[test]
    #[ignore = "native desktop nightly, release or explicit DPI run"]
    fn native_dpi_window_survives_focus_and_attention_requests() {
        // Both requests make Win32 send messages straight back into
        // `wnd_proc`. Aborted the process while the state was borrowed (#821).
        struct Requests(std::rc::Rc<std::cell::Cell<u32>>);
        impl App for Requests {
            fn frame(&mut self, frame: &mut Frame<'_>) {
                self.0.set(self.0.get() + 1);
                match self.0.get() {
                    1 => frame.request_focus(),
                    2 => frame.request_attention(),
                    3 => {
                        frame.request_focus();
                        frame.request_attention();
                    }
                    6 => frame.close(),
                    _ => {}
                }
                frame.request_repaint_after(Duration::from_millis(20));
            }
        }

        let frames = std::rc::Rc::default();
        let options = WindowOptions::new("reentrancy").size(320.0, 200.0);
        crate::gfx::run(options, Requests(std::rc::Rc::clone(&frames))).unwrap();
        assert!(frames.get() >= 6);
    }

    #[test]
    #[ignore = "native desktop nightly, release or explicit DPI run"]
    fn native_dpi_dock_survives_moves_requested_by_a_frame() {
        use crate::gfx::{DockLength, Edge, Monitor, Placement};

        // `SetWindowPos` and the AppBar calls re-enter `wnd_proc` too.
        struct Moves(std::rc::Rc<std::cell::Cell<u32>>);
        impl App for Moves {
            fn frame(&mut self, frame: &mut Frame<'_>) {
                self.0.set(self.0.get() + 1);
                match self.0.get() {
                    1 => frame.set_dock_length(DockLength::Fixed(240.0)).unwrap(),
                    2 => frame.set_monitor(Monitor::Primary).unwrap(),
                    6 => frame.close(),
                    _ => {}
                }
                frame.request_repaint_after(Duration::from_millis(20));
            }
        }

        let frames = std::rc::Rc::default();
        let options = WindowOptions::new("dock").placement(Placement::Dock {
            edge: Edge::Top,
            thickness: 24.0,
        });
        crate::gfx::run(options, Moves(std::rc::Rc::clone(&frames))).unwrap();
        assert!(frames.get() >= 6);
    }
}
