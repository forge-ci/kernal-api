//! macOS native window host for `gfx-egui` (AppKit `NSWindow` + `CGImage` `CALayer`).
//!
//! Eliminates `winit` on macOS by driving `NSApplication`, `NSWindow`,
//! keyboard/pointer `NSEvent` translation, and `CGImage` `CALayer` presentation
//! directly through `objc2`, `objc2-app-kit`, `objc2-foundation`, and
//! `objc2-core-graphics`.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEvent,
    NSEventMask, NSEventModifierFlags, NSEventSubtype, NSEventType, NSFloatingWindowLevel,
    NSNormalWindowLevel, NSPasteboard, NSPasteboardTypeString, NSRequestUserAttentionType,
    NSScreen, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::CFData;
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo,
};
use objc2_foundation::{ns_string, NSPoint, NSRect, NSSize, NSString};
use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};
use zeroize::Zeroizing;

use crate::gfx::{GfxError, GfxErrorKind};
use crate::gfx_egui::runner::{FrameHost, NativeWindowSpec, CLIPBOARD_TEXT_LIMIT};

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
}

unsafe extern "C" fn wake_appkit_main(_ctx: *mut c_void) {
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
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
}

fn backend_error(error: impl std::fmt::Display) -> GfxError {
    GfxError::new(GfxErrorKind::Backend, error.to_string())
}

fn modifiers_from_flags(flags: NSEventModifierFlags) -> egui::Modifiers {
    let mac_cmd = flags.contains(NSEventModifierFlags::Command);
    let ctrl = flags.contains(NSEventModifierFlags::Control);
    egui::Modifiers {
        alt: flags.contains(NSEventModifierFlags::Option),
        ctrl,
        shift: flags.contains(NSEventModifierFlags::Shift),
        mac_cmd,
        command: mac_cmd,
    }
}

fn map_keycode(code: u16) -> Option<egui::Key> {
    match code {
        0x24 | 0x4C => Some(egui::Key::Enter),
        0x35 => Some(egui::Key::Escape),
        0x33 => Some(egui::Key::Backspace),
        0x30 => Some(egui::Key::Tab),
        0x31 => Some(egui::Key::Space),
        0x75 => Some(egui::Key::Delete),
        0x73 => Some(egui::Key::Home),
        0x77 => Some(egui::Key::End),
        0x74 => Some(egui::Key::PageUp),
        0x79 => Some(egui::Key::PageDown),
        0x7B => Some(egui::Key::ArrowLeft),
        0x7C => Some(egui::Key::ArrowRight),
        0x7D => Some(egui::Key::ArrowDown),
        0x7E => Some(egui::Key::ArrowUp),
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation, reason = "window points fit in f32")]
fn event_pointer_pos(event: &NSEvent, view: &NSView) -> egui::Pos2 {
    let loc = event.locationInWindow();
    let local = view.convertPoint_fromView(loc, None);
    let bounds = view.bounds();
    egui::pos2(local.x as f32, (bounds.size.height - local.y) as f32)
}

/// Read the general pasteboard's string for a paste request. `None` when it
/// holds no string or one longer than [`CLIPBOARD_TEXT_LIMIT`] UTF-16 units
/// (dropped rather than silently truncated).
fn read_pasteboard_text() -> Option<Zeroizing<String>> {
    let pasteboard = NSPasteboard::generalPasteboard();
    // SAFETY: `NSPasteboardTypeString` is an AppKit constant valid for the
    // whole process.
    let text = pasteboard.stringForType(unsafe { NSPasteboardTypeString })?;
    (text.length() <= CLIPBOARD_TEXT_LIMIT).then(|| Zeroizing::new(text.to_string()))
}

/// Replace the general pasteboard's contents with `text` for a copy request.
fn write_pasteboard_text(text: &str) {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    // SAFETY: `NSPasteboardTypeString` is an AppKit constant valid for the
    // whole process.
    let _ =
        pasteboard.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
}

#[allow(clippy::cast_possible_truncation, reason = "scroll deltas fit in f32")]
fn forward_ns_event(event: &NSEvent, view: &NSView, host: &mut FrameHost) {
    let modifiers = modifiers_from_flags(event.modifierFlags());
    match event.r#type() {
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::RightMouseDragged
        | NSEventType::OtherMouseDragged => {
            host.push_event(egui::Event::PointerMoved(event_pointer_pos(event, view)));
        }
        NSEventType::LeftMouseDown
        | NSEventType::LeftMouseUp
        | NSEventType::RightMouseDown
        | NSEventType::RightMouseUp
        | NSEventType::OtherMouseDown
        | NSEventType::OtherMouseUp => {
            let (button, pressed) = match event.r#type() {
                NSEventType::LeftMouseDown => (egui::PointerButton::Primary, true),
                NSEventType::LeftMouseUp => (egui::PointerButton::Primary, false),
                NSEventType::RightMouseDown => (egui::PointerButton::Secondary, true),
                NSEventType::RightMouseUp => (egui::PointerButton::Secondary, false),
                NSEventType::OtherMouseDown => (egui::PointerButton::Middle, true),
                _ => (egui::PointerButton::Middle, false),
            };
            host.push_event(egui::Event::PointerButton {
                pos: event_pointer_pos(event, view),
                button,
                pressed,
                modifiers,
            });
        }
        NSEventType::ScrollWheel => {
            host.push_event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(
                    event.scrollingDeltaX() as f32,
                    event.scrollingDeltaY() as f32,
                ),
                phase: egui::TouchPhase::Move,
                modifiers,
            });
        }
        NSEventType::KeyDown | NSEventType::KeyUp => {
            let pressed = event.r#type() == NSEventType::KeyDown;
            let key = map_keycode(event.keyCode()).or_else(|| {
                event
                    .charactersIgnoringModifiers()
                    .and_then(|s| egui::Key::from_name(&s.to_string().to_uppercase()))
            });
            if let Some(key) = key {
                host.push_event(egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: pressed && event.isARepeat(),
                    modifiers,
                });
            }
            if host.take_paste_request() {
                if let Some(text) = read_pasteboard_text() {
                    host.paste(text);
                }
            }
            if pressed && !modifiers.ctrl && !modifiers.mac_cmd {
                if let Some(chars) = event.characters() {
                    let text: String = chars
                        .to_string()
                        .chars()
                        .filter(|c| !c.is_control())
                        .collect();
                    if !text.is_empty() {
                        host.push_event(egui::Event::Text(text));
                    }
                }
            }
        }
        _ => {}
    }
}

fn present_rgba(view: &NSView, width: u32, height: u32, rgba: &[u8]) -> Result<(), GfxError> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    let w = width as usize;
    let h = height as usize;
    let data = CFData::from_bytes(rgba);
    let provider = CGDataProvider::with_cf_data(Some(&data))
        .ok_or_else(|| backend_error("CGDataProvider::with_cf_data failed"))?;
    let color_space = CGColorSpace::new_device_rgb()
        .ok_or_else(|| backend_error("CGColorSpace::new_device_rgb failed"))?;
    let bitmap_info =
        CGBitmapInfo(CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0);
    // SAFETY: `provider` owns a copy of `rgba` with `w * 4 * h` bytes.
    let image = unsafe {
        CGImage::new(
            w,
            h,
            8,
            32,
            w.saturating_mul(4),
            Some(&color_space),
            bitmap_info,
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .ok_or_else(|| backend_error("CGImage::new failed"))?;
    // SAFETY: `view` is live on the main thread; `CALayer::setContents:` takes a `CGImageRef`.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        if !layer.is_null() {
            let cg_ref: *const AnyObject = objc2_core_foundation::CFRetained::as_ptr(&image)
                .as_ptr()
                .cast();
            let _: () = msg_send![layer, setContents: cg_ref];
        }
    }
    Ok(())
}

fn create_ns_window(mtm: MainThreadMarker, spec: &NativeWindowSpec) -> Retained<NSWindow> {
    let mut style = if spec.decorations {
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable
    } else {
        NSWindowStyleMask::Borderless
    };
    if spec.resizable {
        style |= NSWindowStyleMask::Resizable;
    }
    let frame = NSRect::new(
        NSPoint::new(
            f64::from(spec.position.map_or(100.0, |(x, _)| x)),
            f64::from(spec.position.map_or(100.0, |(_, y)| y)),
        ),
        NSSize::new(
            f64::from(spec.size.0.max(1.0)),
            f64::from(spec.size.1.max(1.0)),
        ),
    );
    // SAFETY: `mtm` proves we are on the AppKit main thread.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: keeps `Retained<NSWindow>` valid after user clicks close.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(&spec.title));
    window.setAcceptsMouseMovedEvents(true);
    window.setLevel(if spec.always_on_top {
        NSFloatingWindowLevel
    } else {
        NSNormalWindowLevel
    });
    if spec.transparent {
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
    }
    window.setIgnoresMouseEvents(spec.click_through);
    if spec.centered {
        window.center();
    } else if let Some((x, y)) = spec.position {
        if let Some(screen) = NSScreen::mainScreen(mtm) {
            let sh = screen.frame().size.height;
            let flipped_y = sh - f64::from(y) - f64::from(spec.size.1);
            window.setFrameOrigin(NSPoint::new(f64::from(x), flipped_y));
        }
    }
    if spec.active {
        window.makeKeyAndOrderFront(None);
    } else {
        window.orderFrontRegardless();
    }
    window
}

fn prepare_ns_app(mtm: MainThreadMarker, active: bool) -> Retained<NSApplication> {
    let app = NSApplication::sharedApplication(mtm);
    if active && app.activationPolicy() != NSApplicationActivationPolicy::Regular {
        let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    } else if app.activationPolicy() == NSApplicationActivationPolicy::Prohibited {
        let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }
    if !app.isRunning() {
        app.finishLaunching();
    }
    app
}

fn paint_ns_frame(
    app: &NSApplication,
    window: &NSWindow,
    view: &NSView,
    host: &mut FrameHost,
    width: u32,
    height: u32,
    scale: f32,
) -> Result<(), GfxError> {
    let rgba = host.render(width, height, scale);
    present_rgba(view, width, height, rgba)?;
    if host.take_focus_request() {
        #[allow(
            deprecated,
            reason = "cross-version macOS activation for background prompts"
        )]
        app.activateIgnoringOtherApps(true);
        window.makeKeyAndOrderFront(None);
    }
    if host.take_attention_request() {
        let _ = app.requestUserAttention(NSRequestUserAttentionType::CriticalRequest);
    }
    if host.take_paste_request() {
        if let Some(text) = read_pasteboard_text() {
            host.paste(text);
        }
    }
    if let Some(text) = host.take_copy_request() {
        write_pasteboard_text(&text);
    }
    Ok(())
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "backing dimensions are positive and fit in u32"
)]
fn backing_geometry(width: f64, height: f64, scale: f64) -> (u32, u32, f32) {
    let scale = scale.max(1.0);
    let width = ((width * scale).round() as u32).max(1);
    let height = ((height * scale).round() as u32).max(1);
    // An AppKit display move and resize may preserve backing pixels while
    // changing egui's logical viewport. Include scale in the repaint key.
    (width, height, scale as f32)
}

pub(crate) fn run(spec: NativeWindowSpec, mut host: FrameHost) -> Result<(), GfxError> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| backend_error("gfx-egui window must run on the main thread on macOS"))?;
    let app = prepare_ns_app(mtm, spec.active);
    let window = create_ns_window(mtm, &spec);
    if spec.active {
        #[allow(
            deprecated,
            reason = "cross-version macOS activation for unbundled CLI prompt processes"
        )]
        app.activateIgnoringOtherApps(true);
        window.makeKeyAndOrderFront(None);
    }
    let view = window
        .contentView()
        .ok_or_else(|| backend_error("NSWindow has no contentView"))?;
    view.setWantsLayer(true);

    let view_ptr = NonNull::from(&*view).cast::<c_void>();
    host.attach_dock(RawWindowHandle::AppKit(AppKitWindowHandle::new(view_ptr)))?;

    let alive = Arc::new(AtomicBool::new(true));
    let wake_alive = Arc::clone(&alive);
    host.set_wake_callback(move || {
        if wake_alive.load(Ordering::Acquire) {
            // SAFETY: `_dispatch_main_q` is libSystem's static main dispatch queue.
            unsafe {
                dispatch_async_f(
                    std::ptr::addr_of!(_dispatch_main_q),
                    std::ptr::null_mut(),
                    wake_appkit_main,
                );
            }
        }
    });

    let mut last_geometry = None;
    let mut last_focused = window.isKeyWindow();
    if last_focused {
        host.set_focused(true);
    }
    let mode = ns_string!("kCFRunLoopDefaultMode");

    loop {
        let size = view.bounds().size;
        let geometry = backing_geometry(size.width, size.height, window.backingScaleFactor());
        if last_geometry.replace(geometry) != Some(geometry) {
            host.schedule_repaint(Duration::ZERO);
        }
        let focused = window.isKeyWindow();
        if focused != last_focused {
            last_focused = focused;
            host.set_focused(focused);
        }
        if host.repaint_due() {
            let (width, height, scale) = geometry;
            paint_ns_frame(&app, &window, &view, &mut host, width, height, scale)?;
        }
        if host.should_close() || !window.isVisible() {
            break;
        }
        let wait_secs = host
            .next_repaint_delay()
            .map_or(0.5_f64, |d| d.as_secs_f64().min(0.5));
        // SAFETY: `NSDate::dateWithTimeIntervalSinceNow:` returns an autoreleased `NSDate`.
        let until_date: *mut AnyObject =
            unsafe { msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: wait_secs] };
        let mask = NSEventMask::Any.0;
        // SAFETY: polls AppKit's event queue on the main thread until `until_date`.
        let next: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                &*app,
                nextEventMatchingMask: mask,
                untilDate: until_date,
                inMode: mode,
                dequeue: true
            ]
        };
        if let Some(event) = next {
            let is_key = matches!(event.r#type(), NSEventType::KeyDown | NSEventType::KeyUp);
            forward_ns_event(&event, &view, &mut host);
            if !is_key {
                app.sendEvent(&event);
            }
        }
    }

    alive.store(false, Ordering::Release);
    host.detach_dock();
    window.close();
    Ok(())
}

#[test]
#[ignore = "native desktop nightly, release or explicit DPI run"]
fn native_dpi_retina_transition_invalidates_equal_pixel_extents() {
    let standard = backing_geometry(1200.0, 800.0, 1.0);
    let retina = backing_geometry(600.0, 400.0, 2.0);
    assert_eq!((standard.0, standard.1), (1200, 800));
    assert_eq!((retina.0, retina.1), (1200, 800));
    assert_ne!(standard, retina);
    assert_eq!(retina, backing_geometry(600.0, 400.0, 2.0));
    assert_ne!(retina, backing_geometry(601.0, 400.0, 2.0));
}
