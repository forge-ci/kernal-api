//! UI-thread WebKitGTK viewport capture over direct C ABI.
//!
//! Never returns native images or PNG vectors through the guest boundary; the
//! Cairo PNG stream writes directly into the shared hub's [`NativeBlobEncoder`].

use std::ffi::{c_int, c_uchar, c_uint, c_void};
use std::io::Write as _;
use std::sync::Arc;

use super::gtk_ffi as ffi;
use super::webview_window::NativeWebviewHandle;
use crate::operations::{NativeBlobEncoder, OpaqueToken, OperationHub};
use crate::tauri::capture::{CaptureError, NativeCancellation};

fn check_pixels(width: i32, height: i32, scale: i32, maximum: u64) -> Result<(), CaptureError> {
    if width <= 0 || height <= 0 || scale <= 0 || maximum == 0 {
        return Err(CaptureError::InvalidDimensions);
    }
    let pixels = (width as u64)
        .checked_mul(height as u64)
        .and_then(|pixels| pixels.checked_mul(scale as u64))
        .and_then(|pixels| pixels.checked_mul(scale as u64))
        .ok_or(CaptureError::PixelLimit)?;
    if pixels > maximum {
        return Err(CaptureError::PixelLimit);
    }
    Ok(())
}

struct SnapshotState {
    encoder: NativeBlobEncoder,
    operation: OpaqueToken,
    maximum_pixels: u64,
    cancellable: *mut c_void,
    completed: Box<dyn FnOnce(Result<OpaqueToken, CaptureError>)>,
}

unsafe extern "C" fn cairo_write_to_encoder(
    closure: *mut c_void,
    data: *const c_uchar,
    length: c_uint,
) -> c_int {
    let encoder = unsafe { &mut *closure.cast::<NativeBlobEncoder>() };
    let slice = if length == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data, length as usize) }
    };
    if encoder.write_all(slice).is_ok() {
        ffi::CAIRO_STATUS_SUCCESS
    } else {
        ffi::CAIRO_STATUS_WRITE_ERROR
    }
}

unsafe extern "C" fn on_snapshot_ready(
    source_object: *mut c_void,
    res: *mut c_void,
    user_data: *mut c_void,
) {
    let state = unsafe { Box::from_raw(user_data.cast::<SnapshotState>()) };
    let cancelled = unsafe { ffi::g_cancellable_is_cancelled(state.cancellable) } != 0;
    let mut err: *mut c_void = std::ptr::null_mut();
    let surface = unsafe { ffi::webkit_web_view_get_snapshot_finish(source_object, res, &mut err) };
    if !err.is_null() {
        unsafe { ffi::g_error_free(err) };
    }
    let result = if cancelled {
        if !surface.is_null() {
            unsafe { ffi::cairo_surface_destroy(surface) };
        }
        Err(CaptureError::Cancelled)
    } else if surface.is_null() {
        Err(CaptureError::NativeFailure)
    } else {
        let encoded = encode_surface_with(
            surface,
            state.encoder,
            state.maximum_pixels,
            state.cancellable,
            |encoder| encoder.finish_for_operation(state.operation),
        );
        unsafe { ffi::cairo_surface_destroy(surface) };
        encoded
    };
    unsafe { ffi::g_object_unref(state.cancellable) };
    (state.completed)(result);
}

pub(crate) fn capture(
    view: &NativeWebviewHandle,
    hub: Arc<OperationHub>,
    store: u64,
    operation: OpaqueToken,
    maximum_pixels: u64,
    maximum_encoded_bytes: usize,
    completed: impl FnOnce(Result<OpaqueToken, CaptureError>) + 'static,
) -> Result<NativeCancellation, CaptureError> {
    let native = view.raw_webview();
    // SAFETY: runs on the GTK UI thread with a live WebKitWebView.
    let (width, height, scale) = unsafe {
        (
            ffi::gtk_widget_get_allocated_width(native),
            ffi::gtk_widget_get_allocated_height(native),
            ffi::gtk_widget_get_scale_factor(native),
        )
    };
    check_pixels(width, height, scale, maximum_pixels)?;
    let encoder = NativeBlobEncoder::for_operation(hub, store, operation, maximum_encoded_bytes)
        .map_err(|error| match error {
            crate::operations::HubError::Closed | crate::operations::HubError::Invalid => {
                CaptureError::Cancelled
            }
            _ => CaptureError::BlobLimit,
        })?;
    let cancellable = unsafe { ffi::g_cancellable_new() };
    if cancellable.is_null() {
        return Err(CaptureError::NativeFailure);
    }
    let cancel_ref = unsafe { ffi::g_object_ref(cancellable) };
    let state = Box::into_raw(Box::new(SnapshotState {
        encoder,
        operation,
        maximum_pixels,
        cancellable,
        completed: Box::new(completed),
    }));
    unsafe {
        ffi::webkit_web_view_get_snapshot(
            native,
            ffi::WEBKIT_SNAPSHOT_REGION_VISIBLE,
            ffi::WEBKIT_SNAPSHOT_OPTIONS_NONE,
            cancellable,
            on_snapshot_ready,
            state.cast(),
        );
    }
    struct CancelGuard(*mut c_void);
    impl Drop for CancelGuard {
        fn drop(&mut self) {
            unsafe { ffi::g_object_unref(self.0) };
        }
    }
    let guard = CancelGuard(cancel_ref);
    Ok(NativeCancellation::new(move || unsafe {
        ffi::g_cancellable_cancel(guard.0);
    }))
}

#[cfg(test)]
fn encode_surface(
    surface: *mut c_void,
    encoder: NativeBlobEncoder,
    maximum_pixels: u64,
    cancellable: *mut c_void,
) -> Result<OpaqueToken, CaptureError> {
    encode_surface_with(
        surface,
        encoder,
        maximum_pixels,
        cancellable,
        NativeBlobEncoder::finish,
    )
}

fn encode_surface_with(
    surface: *mut c_void,
    mut encoder: NativeBlobEncoder,
    maximum_pixels: u64,
    cancellable: *mut c_void,
    publish: impl FnOnce(NativeBlobEncoder) -> Result<OpaqueToken, crate::operations::HubError>,
) -> Result<OpaqueToken, CaptureError> {
    if unsafe { ffi::g_cancellable_is_cancelled(cancellable) } != 0 {
        return Err(CaptureError::Cancelled);
    }
    if unsafe { ffi::cairo_surface_get_type(surface) } != ffi::CAIRO_SURFACE_TYPE_IMAGE {
        return Err(CaptureError::NativeFailure);
    }
    let w = unsafe { ffi::cairo_image_surface_get_width(surface) };
    let h = unsafe { ffi::cairo_image_surface_get_height(surface) };
    check_pixels(w, h, 1, maximum_pixels)?;
    let status = unsafe {
        ffi::cairo_surface_write_to_png_stream(
            surface,
            cairo_write_to_encoder,
            (&mut encoder as *mut NativeBlobEncoder).cast(),
        )
    };
    if status != ffi::CAIRO_STATUS_SUCCESS {
        return Err(match encoder.failure() {
            Some(crate::operations::HubError::Quota) => CaptureError::BlobLimit,
            Some(crate::operations::HubError::Closed | crate::operations::HubError::Invalid) => {
                CaptureError::Cancelled
            }
            _ => CaptureError::EncodingFailure,
        });
    }
    if unsafe { ffi::g_cancellable_is_cancelled(cancellable) } != 0 {
        return Err(CaptureError::Cancelled);
    }
    publish(encoder).map_err(|error| match error {
        crate::operations::HubError::Closed | crate::operations::HubError::Invalid => {
            CaptureError::Cancelled
        }
        _ => CaptureError::BlobLimit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn read_cursor(
        closure: *mut c_void,
        data: *mut c_uchar,
        length: c_uint,
    ) -> c_int {
        use std::io::Read as _;
        let cursor = unsafe { &mut *closure.cast::<std::io::Cursor<Vec<u8>>>() };
        let dst = unsafe { std::slice::from_raw_parts_mut(data, length as usize) };
        if cursor.read_exact(dst).is_ok() {
            ffi::CAIRO_STATUS_SUCCESS
        } else {
            ffi::CAIRO_STATUS_READ_ERROR
        }
    }

    #[test]
    fn physical_pixel_limit_checks_scale_and_overflow() {
        assert_eq!(check_pixels(10, 20, 2, 800), Ok(()));
        assert_eq!(check_pixels(10, 20, 2, 799), Err(CaptureError::PixelLimit));
        assert_eq!(
            check_pixels(i32::MAX, i32::MAX, i32::MAX, u64::MAX),
            Err(CaptureError::PixelLimit)
        );
        assert_eq!(
            check_pixels(0, 20, 1, 800),
            Err(CaptureError::InvalidDimensions)
        );
    }

    #[test]
    fn cairo_png_is_decodable_and_uses_only_the_shared_blob_sink() {
        let hub = OperationHub::with_blob_limits(
            4,
            2,
            crate::operations::BlobLimits::new(256, 65_536, 65_536).unwrap(),
        )
        .unwrap();
        let image = unsafe { ffi::cairo_image_surface_create(ffi::CAIRO_FORMAT_ARGB32, 8, 8) };
        let cr = unsafe { ffi::cairo_create(image) };
        unsafe {
            ffi::cairo_set_source_rgb(cr, 1.0, 0.0, 0.0);
            ffi::cairo_paint(cr);
            ffi::cairo_destroy(cr);
        }
        let encoder = NativeBlobEncoder::new(Arc::clone(&hub), 1, 65_536).unwrap();
        let cancellable = unsafe { ffi::g_cancellable_new() };
        let blob = encode_surface(image, encoder, 64, cancellable).unwrap();
        unsafe {
            ffi::g_object_unref(cancellable);
            ffi::cairo_surface_destroy(image);
        }
        let mut encoded = Vec::new();
        loop {
            let chunk = hub.blob_read(1, blob, 256).unwrap();
            if chunk.is_empty() {
                break;
            }
            encoded.extend(chunk);
        }
        let mut cursor = std::io::Cursor::new(encoded);
        let decoded = unsafe {
            ffi::cairo_image_surface_create_from_png_stream(
                read_cursor,
                (&mut cursor as *mut std::io::Cursor<Vec<u8>>).cast(),
            )
        };
        assert_eq!(
            unsafe { ffi::cairo_surface_status(decoded) },
            ffi::CAIRO_STATUS_SUCCESS
        );
        let (dw, dh) = unsafe {
            (
                ffi::cairo_image_surface_get_width(decoded),
                ffi::cairo_image_surface_get_height(decoded),
            )
        };
        unsafe { ffi::cairo_surface_destroy(decoded) };
        assert_eq!((dw, dh), (8, 8));
        hub.close_resource(blob).unwrap();
        assert_eq!(hub.snapshot().retained_transfer_capacity, 0);
        assert_eq!(hub.snapshot().live_blobs, 0);
    }

    #[test]
    fn png_encoder_limit_is_typed_and_reclaims_partial_encoding() {
        let hub = OperationHub::with_blob_limits(
            4,
            2,
            crate::operations::BlobLimits::new(4, 32, 32).unwrap(),
        )
        .unwrap();
        let image = unsafe { ffi::cairo_image_surface_create(ffi::CAIRO_FORMAT_ARGB32, 8, 8) };
        let encoder = NativeBlobEncoder::new(Arc::clone(&hub), 1, 8).unwrap();
        let cancellable = unsafe { ffi::g_cancellable_new() };
        assert_eq!(
            encode_surface(image, encoder, 64, cancellable),
            Err(CaptureError::BlobLimit)
        );
        unsafe {
            ffi::g_object_unref(cancellable);
            ffi::cairo_surface_destroy(image);
        }
        let snapshot = hub.snapshot();
        assert!(snapshot.peak_buffered_blob_bytes <= 8);
        assert_eq!(snapshot.retained_transfer_capacity, 0);
        assert_eq!(snapshot.live_blobs, 0);
    }

    #[test]
    fn late_image_after_hub_teardown_cannot_publish_a_blob() {
        let hub = OperationHub::with_blob_limits(
            4,
            2,
            crate::operations::BlobLimits::new(256, 65_536, 65_536).unwrap(),
        )
        .unwrap();
        let image = unsafe { ffi::cairo_image_surface_create(ffi::CAIRO_FORMAT_ARGB32, 8, 8) };
        let encoder = NativeBlobEncoder::new(Arc::clone(&hub), 1, 65_536).unwrap();
        let cancellable = unsafe { ffi::g_cancellable_new() };
        hub.close_all(crate::operations::Terminal::Cancelled);
        assert_eq!(
            encode_surface(image, encoder, 64, cancellable),
            Err(CaptureError::Cancelled)
        );
        unsafe {
            ffi::g_object_unref(cancellable);
            ffi::cairo_surface_destroy(image);
        }
        assert_eq!(hub.snapshot().retained_transfer_capacity, 0);
        assert_eq!(hub.snapshot().live_blobs, 0);
    }

    #[test]
    fn actual_surface_limit_and_cancel_reclaim_reserved_blob() {
        for cancelled in [false, true] {
            let hub = OperationHub::with_blob_limits(
                4,
                2,
                crate::operations::BlobLimits::new(256, 65_536, 65_536).unwrap(),
            )
            .unwrap();
            let image = unsafe { ffi::cairo_image_surface_create(ffi::CAIRO_FORMAT_ARGB32, 8, 8) };
            let encoder = NativeBlobEncoder::new(Arc::clone(&hub), 1, 65_536).unwrap();
            let cancellable = unsafe { ffi::g_cancellable_new() };
            if cancelled {
                unsafe { ffi::g_cancellable_cancel(cancellable) };
            }
            assert_eq!(
                encode_surface(image, encoder, 63, cancellable),
                Err(if cancelled {
                    CaptureError::Cancelled
                } else {
                    CaptureError::PixelLimit
                })
            );
            unsafe {
                ffi::g_object_unref(cancellable);
                ffi::cairo_surface_destroy(image);
            }
            assert_eq!(hub.snapshot().live_blobs, 0);
            assert_eq!(hub.snapshot().retained_transfer_capacity, 0);
        }
    }
}
