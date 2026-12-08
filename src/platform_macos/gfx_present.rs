//! macOS AppKit/CoreGraphics framebuffer presentation for `gfx-egui`.
//!
//! Wraps the premultiplied RGBA8 framebuffer rendered by
//! [`crate::gfx_egui::rasterizer::SoftwareRenderer`] in a `CGImage` and assigns
//! it to the live `NSView`'s backing `CALayer`, without requiring `wgpu` or Metal.

use std::ptr::NonNull;

use objc2::msg_send;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSView;
use objc2_core_foundation::CFData;
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo,
};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use crate::gfx::{GfxError, GfxErrorKind};

fn backend_error(error: impl std::fmt::Display) -> GfxError {
    GfxError::new(GfxErrorKind::Backend, error.to_string())
}

/// Platform framebuffer presenter attached to a `winit` window.
pub(crate) struct SurfacePresenter {
    ns_view: NonNull<NSView>,
}

impl SurfacePresenter {
    pub(crate) fn new(
        _display: RawDisplayHandle,
        window: RawWindowHandle,
        _transparent: bool,
    ) -> Result<Self, GfxError> {
        let RawWindowHandle::AppKit(handle) = window else {
            return Err(backend_error(
                "unsupported macOS window handle for software presentation",
            ));
        };
        let ns_view = handle.ns_view.cast::<NSView>();
        // SAFETY: runs on the AppKit main thread while the `winit` window is alive.
        unsafe {
            ns_view.as_ref().setWantsLayer(true);
        }
        Ok(Self { ns_view })
    }

    pub(crate) fn present(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), GfxError> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let w = width as usize;
        let h = height as usize;
        let bytes_per_row = w.saturating_mul(4);
        let data = CFData::from_bytes(rgba);
        let Some(provider) = CGDataProvider::with_cf_data(Some(&data)) else {
            return Err(backend_error("CGDataProvider::with_cf_data failed"));
        };
        let Some(color_space) = CGColorSpace::new_device_rgb() else {
            return Err(backend_error("CGColorSpace::new_device_rgb failed"));
        };
        let bitmap_info = CGBitmapInfo(
            CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0,
        );
        // SAFETY: `provider` owns a copy of `rgba` with `bytes_per_row * h` bytes.
        let image = unsafe {
            CGImage::new(
                w,
                h,
                8,
                32,
                bytes_per_row,
                Some(&color_space),
                bitmap_info,
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }
        .ok_or_else(|| backend_error("CGImage::new failed"))?;
        // SAFETY: `self.ns_view` belongs to the live `winit` window on the main thread;
        // `CALayer::setContents:` accepts a bridged `CGImageRef` (`id`).
        unsafe {
            let view = self.ns_view.as_ref();
            let layer: *mut AnyObject = msg_send![view, layer];
            if !layer.is_null() {
                let cg_ref: *const AnyObject =
                    objc2_core_foundation::CFRetained::as_ptr(&image).as_ptr().cast();
                let _: () = msg_send![layer, setContents: cg_ref];
            }
        }
        Ok(())
    }
}
