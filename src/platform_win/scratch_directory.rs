//! Keep an ID-opened metadata handle during worker execution. Path-opened
//! directory handles pin ancestor renames even when delete sharing is enabled.
//! Acquire that stronger handle only for cleanup, then verify its identity
//! against the still-live original before allowing recursive removal.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::MaybeUninit;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;

use crate::path::NativeCallPath;
use crate::NormalizedPath;
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, FileIdInfo, FileIdType, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, OpenFileById, SetFileInformationByHandle, DELETE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_ID_INFO,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

pub(crate) struct Anchor(File);

impl Anchor {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("scratch anchor is not a plain directory"));
        }
        // Fail before transferring TempDir ownership if identity queries are
        // unavailable on this filesystem. Never fall back to a stored path.
        let anchor = reopen_by_id(&file)?;
        require_same_directory(&file, &anchor)?;
        // Ownership overlaps: the object cannot disappear and have its ID
        // recycled between closing the path handle and acquiring the anchor.
        drop(file);
        Ok(Self(anchor))
    }

    pub(crate) fn remove(self) -> io::Result<()> {
        let current = current_path(&self.0)?;
        // Open without FILE_SHARE_DELETE so this directory cannot be renamed
        // or replaced while its contents are removed, then verify identity
        // against the original ID-opened anchor before deleting anything.
        let cleanup = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(current.as_path())?;
        require_same_directory(&self.0, &cleanup)?;
        remove_dir_contents_nofollow(current.as_path())?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: cleanup is a live handle opened with DELETE access and disposition is valid.
        let ok = unsafe {
            SetFileInformationByHandle(
                cleanup.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        let result = if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        drop(cleanup);
        drop(self);
        result
    }
}

fn remove_dir_contents_nofollow(dir: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let path = NormalizedPath::from_dir_entry(&entry);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let is_reparse = meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        let result = if meta.is_dir() && !is_reparse {
            remove_dir_contents_nofollow(&path)?;
            std::fs::remove_dir(&path)
        } else if meta.is_dir() {
            // Directory symlink or junction: remove the link without descending.
            std::fs::remove_dir(&path)
        } else {
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[allow(
                    clippy::permissions_set_readonly_false,
                    reason = "Windows-only: clears FILE_ATTRIBUTE_READONLY before removal, not Unix mode bits"
                )]
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(&path, perms);
            }
            std::fs::remove_file(&path)
        };
        if let Err(error) = result {
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn reopen_by_id(original: &File) -> io::Result<File> {
    let (_, file_id) = super::native_file_identity_parts(original)?;
    let descriptor = FILE_ID_DESCRIPTOR {
        dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 {
            FileId: file_id as i64,
        },
    };
    // SAFETY: the volume-hint handle remains live and descriptor uses the
    // matching FileId discriminator. No security pointer is supplied.
    let raw = unsafe {
        OpenFileById(
            original.as_raw_handle(),
            &descriptor,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenFileById returned a new owned, valid handle.
    Ok(unsafe { File::from_raw_handle(raw) })
}

fn require_same_directory(original: &File, candidate: &File) -> io::Result<()> {
    if identity(original)? != identity(candidate)? {
        return Err(io::Error::other(
            "scratch directory changed while acquiring cleanup handle",
        ));
    }
    Ok(())
}

fn identity(file: &File) -> io::Result<(u64, [u8; 16])> {
    let mut info = MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: the borrowed handle is live and the output has the exact size
    // and alignment required for FileIdInfo. Read it only after success.
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful API call initialized FILE_ID_INFO.
    let info = unsafe { info.assume_init() };
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn current_path(file: &File) -> io::Result<NativeCallPath> {
    // Maximum extended Win32 path plus its terminator. One bounded query also
    // avoids a sizing-call/requery race if an ancestor is being renamed.
    let mut path = vec![0_u16; 32_768];
    // SAFETY: the handle is live and path contains the advertised writable
    // number of UTF-16 code units. Flags zero request normalized DOS spelling.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            0,
        )
    };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize >= path.len() {
        return Err(io::Error::other(
            "scratch directory path exceeds Win32 limit",
        ));
    }
    let os_path = OsString::from_wide(&path[..length as usize]);
    Ok(NativeCallPath::from_path(Path::new(&os_path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Preserve the native NTFS lifecycle that established ID-opened handles
    /// avoid the ancestor pin. Exercise the production constructor directly.
    #[test]
    fn id_opened_directory_survives_ancestor_rename_and_cleans_original() {
        let root = tempfile::tempdir().unwrap();
        let root_path = NormalizedPath::from(root.path());
        let parent = root_path.join("parent");
        let scratch = parent.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("partial"), b"owned").unwrap();
        let by_id = Anchor::open(&scratch).unwrap();

        let moved = root_path.join("moved");
        std::fs::rename(&parent, &moved).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("keep"), b"unrelated").unwrap();
        by_id.remove().unwrap();
        assert!(!moved.join("scratch").exists());
        assert_eq!(std::fs::read(scratch.join("keep")).unwrap(), b"unrelated");
    }

    #[test]
    fn cleanup_identity_rejects_a_different_directory() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let original = Anchor::open(first.path()).unwrap();
        let replacement = Anchor::open(second.path()).unwrap();
        assert!(require_same_directory(&original.0, &replacement.0).is_err());
        assert!(require_same_directory(&original.0, &original.0).is_ok());
    }
}
