//! Windows GDI framebuffer presentation for `gfx-egui`.
//!
//! Blits premultiplied RGBA8 frames rendered by
//! [`crate::gfx_egui::rasterizer::SoftwareRenderer`] directly onto a live
//! `HWND` via `StretchDIBits` without requiring `wgpu` or DirectX.

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    GetDC, ReleaseDC, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};

use crate::gfx::{GfxError, GfxErrorKind};

fn backend_error(error: impl std::fmt::Display) -> GfxError {
    GfxError::new(GfxErrorKind::Backend, error.to_string())
}

/// Platform framebuffer presenter attached to a `winit` window.
pub(crate) struct SurfacePresenter {
    hwnd: HWND,
    scratch: Vec<u8>,
}

impl SurfacePresenter {
    pub(crate) fn new(
        _display: RawDisplayHandle,
        window: RawWindowHandle,
        _transparent: bool,
    ) -> Result<Self, GfxError> {
        let RawWindowHandle::Win32(handle) = window else {
            return Err(backend_error(
                "unsupported Windows window handle for software presentation",
            ));
        };
        Ok(Self {
            hwnd: HWND(handle.hwnd.get() as *mut _),
            scratch: Vec::new(),
        })
    }

    pub(crate) fn present(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), GfxError> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let w = i32::try_from(width).map_err(backend_error)?;
        let h = i32::try_from(height).map_err(backend_error)?;
        self.scratch.resize(rgba.len(), 0);
        for (src, dst) in rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(self.scratch.as_chunks_mut::<4>().0)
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
                // Negative height selects a top-down DIB matching row-major order.
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: Default::default(),
        };
        // SAFETY: `self.hwnd` belongs to the live `winit` window; `scratch` holds
        // `width * height * 4` bytes matching `bmi`.
        unsafe {
            let hdc = GetDC(Some(self.hwnd));
            if hdc.is_invalid() {
                return Err(backend_error("GetDC returned a null device context"));
            }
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
                Some(self.scratch.as_ptr().cast()),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            let _ = ReleaseDC(Some(self.hwnd), hdc);
        }
        Ok(())
    }
}
