//! MIT-SHM 1.2 transfers for a local X server. Only the client can write
//! the mapping. The server receives an FD and the exact image dimensions.
use std::fs::File;

use memmap2::MmapMut;
use x11rb::cookie::VoidCookie;
use x11rb::protocol::shm::ConnectionExt as _;

use super::*;

#[derive(Default)]
pub(super) struct Transfer<'a> {
    unavailable: bool,
    slot: Option<Slot<'a>>,
}

struct Slot<'a> {
    conn: &'a RustConnection,
    id: u32,
    bytes: MmapMut,
    pending: Option<VoidCookie<'a, RustConnection>>,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        // X requests are processed in order. The server owns its own mapping
        // until Detach, even if the client's copy is dropped immediately.
        let _ = self.conn.shm_detach(self.id);
    }
}

fn local_socket(conn: &RustConnection) -> bool {
    let mut domain: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&domain) as libc::socklen_t;
    // SAFETY: both output pointers refer to live values of the expected type.
    let rc = unsafe {
        libc::getsockopt(
            conn.stream().as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_DOMAIN,
            std::ptr::from_mut(&mut domain).cast(),
            &mut size,
        )
    };
    rc == 0 && domain == libc::AF_UNIX
}

impl<'a> Slot<'a> {
    fn allocate(conn: &'a RustConnection, length: usize) -> Option<Self> {
        if !local_socket(conn) {
            return None;
        }
        let version = conn.shm_query_version().ok()?.reply().ok()?;
        if (version.major_version, version.minor_version) < (1, 2) {
            return None;
        }
        // The glibc wrapper requires 2.27. On kernels without the syscall,
        // return None so presentation falls back to ordinary X11 uploads.
        // SAFETY: the literal is NUL terminated. The returned FD belongs to us.
        let raw = unsafe {
            libc::syscall(
                libc::SYS_memfd_create,
                c"kernal-frame".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        let raw = libc::c_int::try_from(raw).ok()?;
        if raw < 0 {
            return None;
        }
        // SAFETY: raw is a new, uniquely owned file descriptor.
        let file = unsafe { File::from_raw_fd(raw) };
        file.set_len(length.checked_next_power_of_two()? as u64)
            .ok()?;
        // SAFETY: the fresh file is private. Before sending the FD we seal
        // against truncation and external writes, retaining our writable map.
        let bytes = unsafe { MmapMut::map_mut(&file) }.ok()?;
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_FUTURE_WRITE;
        // SAFETY: valid FD and integer argument for F_ADD_SEALS.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
            return None;
        }
        let id = conn.generate_id().ok()?;
        conn.shm_attach_fd(id, OwnedFd::from(file), true)
            .ok()?
            .check()
            .ok()?;
        Some(Self {
            conn,
            id,
            bytes,
            pending: None,
        })
    }
}

impl<'a> Transfer<'a> {
    /// The live event loop must advance the server sequence past PutImage
    /// before dispatching input. An intervening event can otherwise leave
    /// the later void-cookie check blocked waiting for another packet.
    /// The benchmark already fences every presentation with its own XSync.
    pub(super) fn finish_upload(&self) -> Result<(), GfxError> {
        if let Some(slot) = &self.slot {
            if slot.pending.is_some() {
                slot.conn.sync().map_err(backend_error)?;
            }
        }
        Ok(())
    }

    /// Check the preceding upload before reusing the slot.
    pub(super) fn ready(&mut self) -> bool {
        if self
            .slot
            .as_mut()
            .and_then(|s| s.pending.take())
            .is_some_and(|cookie| cookie.check().is_err())
        {
            self.slot = None;
            self.unavailable = true;
            return false;
        }
        true
    }

    /// Allocate at full frame stride. A growing buffer needs a full paint,
    /// even if only a small part of the previous image had changed.
    pub(super) fn frame(
        &mut self,
        conn: &'a RustConnection,
        [width, height]: [u32; 2],
    ) -> Option<(&mut [u8], bool)> {
        if self.unavailable {
            return None;
        }
        let length = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let allocated = self.slot.as_ref().is_none_or(|s| s.bytes.len() < length);
        if allocated {
            self.slot = Slot::allocate(conn, length);
        }
        let Some(slot) = &mut self.slot else {
            self.unavailable = true;
            return None;
        };
        Some((&mut slot.bytes[..length], allocated))
    }

    pub(super) fn send(
        &mut self,
        win: u32,
        gc: u32,
        depth: u8,
        [width, height]: [u32; 2],
        [left, top, right, bottom]: [usize; 4],
    ) -> Result<(), GfxError> {
        let slot = self
            .slot
            .as_mut()
            .ok_or_else(|| backend_error("missing X11 frame"))?;
        slot.pending = Some(
            slot.conn
                .shm_put_image(
                    win,
                    gc,
                    u16::try_from(width).map_err(backend_error)?,
                    u16::try_from(height).map_err(backend_error)?,
                    u16::try_from(left).map_err(backend_error)?,
                    u16::try_from(top).map_err(backend_error)?,
                    u16::try_from(right - left).map_err(backend_error)?,
                    u16::try_from(bottom - top).map_err(backend_error)?,
                    i16::try_from(left).map_err(backend_error)?,
                    i16::try_from(top).map_err(backend_error)?,
                    depth,
                    u8::from(ImageFormat::Z_PIXMAP),
                    false,
                    slot.id,
                    0,
                )
                .map_err(backend_error)?,
        );
        Ok(())
    }
}
