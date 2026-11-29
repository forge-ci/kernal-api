# Owned temporary directories

The `fs` feature provides `platform::fs::TemporaryDirectory`, backed privately
by the already pinned temporary-file implementation. It does not expose the
backend guard or builder. `new()` selects OS temporary storage;
`in_directory(parent, prefix)` places staging under a trusted existing parent
so callers can subsequently rename on the same filesystem.

Prefixes are limited to 128 UTF-8 bytes and exclude control characters,
separators, dot/parent components and Windows filename/drive metacharacters.
The generated suffix has 16 characters. The pinned backend limits randomized
creation to 65536 collision attempts and never overwrites a live directory.
Unix directories request owner-only 0700 permissions at creation (subject to
umask); Windows uses the backend's inherited access-control behavior.

Paths become absolute at creation, so changing working directories does not
redirect cleanup. Drop performs best-effort recursive removal. `close()` reports
errors; it does not retry automatically after a failure. Save the path first if
explicit recovery is needed. `persist()` transfers the path and all cleanup
responsibility to the caller; cache validation, replacement and publication
remain product policy.

Creation and cleanup are synchronous native filesystem operations, without a
wall-clock or cancellation guarantee. Avoid dropping large trees on async worker
threads. This is not a path-security sandbox: parent replacement, external temp
cleaners and hostile changes to owned paths can violate lifetime assumptions.
Close open child handles before Windows cleanup. Directory names are collision
avoidance, not authorization tokens.

Issue #182 tracks native checks, application migration, release and exact
published adoption. Generic lifetime/permission/prefix tests live upstream;
FastLED must retain its cache-publication and download-policy integration tests.

## Owned temporary files

`platform::fs::TemporaryFile` (issue #638) is the file counterpart, backed by
the same private implementation. `new()` and `in_directory(parent, prefix)`
follow the directory rules above: the same prefix validation, a 16-character
generated suffix, exclusive creation that never overwrites a live entry, and
absolute paths. Unix files are created owner-only `0600` (subject to umask).
`path()`, `as_file()` and `as_file_mut()` expose the open read/write handle;
the guard also implements `Read`, `Write` and `Seek`.

`persist(dest)` renames the file over `dest`, atomically replacing an existing
file: `rename(2)` on Linux and macOS, `MoveFileExW` with
`MOVEFILE_REPLACE_EXISTING` on Windows. Stage with `in_directory` beside the
destination so the rename stays on one filesystem, and `sync_all` first when
durability matters. `keep()` closes the handle and hands the path to the
caller without deleting it. Both return `TemporaryFilePersistError` on failure,
carrying the native `io::Error` and the guard, which still owns cleanup.
Dropping the guard removes the file best-effort; `close()` reports the error.

`temporary_file()` (also `TemporaryFile::anonymous()`, and
`TemporaryFile::anonymous_in_directory(parent)`) returns a plain `File` with
no usable name. Linux uses `O_TMPFILE` where the filesystem supports it and
otherwise unlinks immediately after creation, as macOS does, so no directory
entry is visible. Windows cannot remove an open file's name, so the file is
opened delete-on-close and its entry disappears when the handle is dropped.
