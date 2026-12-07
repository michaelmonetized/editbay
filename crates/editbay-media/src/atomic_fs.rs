//! Safe directory-pinned, no-overwrite atomic filesystem helpers shared by
//! clip indexing, batch clip extraction, and Kdenlive bundle publication.

use crate::{Error, Result};
use rustix::{
    fs::{
        AtFlags, CWD, FileType, Mode, OFlags, RenameFlags, fchmod, fstat, fsync, linkat, mkdirat,
        openat, renameat, renameat_with, statat, unlinkat,
    },
    io::Errno,
};
use std::{
    fs::File,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::DirBuilderExt},
    },
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

fn map_errno(errno: Errno, context: &str, path: Option<&Path>) -> Error {
    match errno {
        Errno::EXIST => Error::Exists(path.unwrap_or_else(|| Path::new(context)).to_path_buf()),
        Errno::NOSPC | Errno::DQUOT => Error::DiskFull(format!("{context}: {errno}")),
        other => Error::Io(std::io::Error::from_raw_os_error(other.raw_os_error())),
    }
}

pub(crate) fn validate_entry_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(Error::Invalid(format!(
            "unsafe directory entry name: {name:?}"
        )));
    }
    Ok(())
}

fn sanitize_dir_path(path: &Path) -> Result<PathBuf> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() {
        return Err(Error::Invalid("directory path must not be empty".into()));
    }
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    let trimmed = Path::new(std::ffi::OsStr::from_bytes(&bytes[..end]));
    if matches!(trimmed.components().next_back(), Some(Component::CurDir)) && bytes[..end] != *b"."
    {
        return Err(Error::Invalid(format!(
            "directory path cannot end with '/.' : {}",
            path.display()
        )));
    }
    Ok(trimmed.to_path_buf())
}

/// A directory pinned via an `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` descriptor.
pub struct PinnedDir {
    fd: OwnedFd,
    path: PathBuf,
}

impl PinnedDir {
    /// Open an existing directory without following a final symlink.
    pub fn open_existing(path: &Path) -> Result<Self> {
        let clean = sanitize_dir_path(path)?;
        let fd = openat(
            CWD,
            &clean,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| map_errno(e, "open directory", Some(&clean)))?;
        let st = fstat(&fd).map_err(|e| map_errno(e, "stat directory", Some(&clean)))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err(Error::Invalid(format!(
                "path is not a directory: {}",
                clean.display()
            )));
        }
        Ok(Self { fd, path: clean })
    }

    /// Create missing directories and pin the final leaf without following a final symlink.
    /// When `check_owner` is true, verifies the leaf directory is owned by the effective UID
    /// and is not group- or world-writable.
    pub fn open_or_create(path: &Path, mode: u32, check_owner: bool) -> Result<Self> {
        let clean = sanitize_dir_path(path)?;
        let mut created = false;
        let dir = match Self::open_existing(&clean) {
            Ok(dir) => dir,
            Err(Error::Io(ref err)) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(mode)
                    .create(&clean)
                    .map_err(|e| {
                        if matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
                            Error::DiskFull(format!("create directory {}: {e}", clean.display()))
                        } else {
                            Error::Io(e)
                        }
                    })?;
                created = true;
                Self::open_existing(&clean)?
            }
            Err(err) => return Err(err),
        };
        if check_owner {
            let st = fstat(&dir.fd).map_err(|e| map_errno(e, "stat cache dir", Some(&clean)))?;
            let uid = crate::ffi::effective_uid();
            if st.st_uid != uid {
                return Err(Error::Invalid(format!(
                    "directory {} is not owned by current user",
                    clean.display()
                )));
            }
            if (st.st_mode & 0o022) != 0 {
                let _ = fchmod(&dir.fd, Mode::from_bits_truncate(mode & 0o700));
                let st2 =
                    fstat(&dir.fd).map_err(|e| map_errno(e, "stat cache dir", Some(&clean)))?;
                if (st2.st_mode & 0o022) != 0 {
                    return Err(Error::Invalid(format!(
                        "directory {} has unsafe group/world write permissions",
                        clean.display()
                    )));
                }
            }
        }
        if created {
            let _ = fchmod(&dir.fd, Mode::from_bits_truncate(mode));
        }
        Ok(dir)
    }

    /// Atomically create an immediate subdirectory (refusing existing entries) and pin it.
    pub fn create_subdir_exclusive(&self, name: &str, mode: u32) -> Result<Self> {
        validate_entry_name(name)?;
        let full = self.path.join(name);
        mkdirat(&self.fd, name, Mode::from_bits_truncate(mode))
            .map_err(|e| map_errno(e, "mkdirat", Some(&full)))?;
        let child_fd = openat(
            &self.fd,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| map_errno(e, "openat subdir", Some(&full)))?;
        self.sync()?;
        Ok(Self {
            fd: child_fd,
            path: full,
        })
    }

    /// Borrow the logical path of this pinned directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return the `(st_dev, st_ino)` identity of an entry if it exists (without following symlinks).
    pub fn entry_inode(&self, name: &str) -> Result<Option<(u64, u64)>> {
        validate_entry_name(name)?;
        match statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => Ok(Some((st.st_dev, st.st_ino))),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(map_errno(e, "statat", Some(&self.path.join(name)))),
        }
    }

    /// Check whether any entry (including a dangling symlink) exists at `name`.
    pub fn entry_exists(&self, name: &str) -> Result<bool> {
        Ok(self.entry_inode(name)?.is_some())
    }

    /// Open a regular file for reading inside this directory without following symlinks or blocking on FIFOs.
    pub fn open_read_regular(&self, name: &str) -> Result<Option<File>> {
        validate_entry_name(name)?;
        let fd = match openat(
            &self.fd,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(map_errno(e, "openat read", Some(&self.path.join(name)))),
        };
        let st = fstat(&fd).map_err(|e| map_errno(e, "fstat read", Some(&self.path.join(name))))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(Error::Invalid(format!(
                "entry is not a regular file: {}",
                self.path.join(name).display()
            )));
        }
        Ok(Some(File::from(fd)))
    }

    /// Stage a fresh private read-write file (`O_TMPFILE` preferred; `O_CREAT|O_EXCL|O_NOFOLLOW` fallback).
    pub fn stage_file(&self) -> Result<StagedFile> {
        let mode = Mode::RUSR | Mode::WUSR;
        match openat(
            &self.fd,
            ".",
            OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
            mode,
        ) {
            Ok(fd) => Ok(StagedFile {
                file: Some(File::from(fd)),
                parent_fd: None,
                temp_name: None,
            }),
            Err(Errno::OPNOTSUPP | Errno::INVAL | Errno::ISDIR | Errno::NOENT) => {
                let parent_fd = self.fd.try_clone()?;
                let temp_name = format!(".editbay-stage-{}.tmp", Uuid::new_v4());
                let fd = openat(
                    &self.fd,
                    &temp_name,
                    OFlags::RDWR
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    mode,
                )
                .map_err(|e| map_errno(e, "stage fallback", Some(&self.path.join(&temp_name))))?;
                Ok(StagedFile {
                    file: Some(File::from(fd)),
                    parent_fd: Some(parent_fd),
                    temp_name: Some(temp_name),
                })
            }
            Err(e) => Err(map_errno(e, "stage O_TMPFILE", Some(&self.path))),
        }
    }

    /// Atomically publish a staged file at `name`, refusing to overwrite any existing entry or dangling symlink.
    /// Returns the published `(st_dev, st_ino)` for rollback verification.
    pub fn publish_no_overwrite(&self, mut staged: StagedFile, name: &str) -> Result<(u64, u64)> {
        validate_entry_name(name)?;
        let full = self.path.join(name);
        let file = staged
            .file
            .as_ref()
            .ok_or_else(|| Error::Invalid("staged file handle missing".into()))?;
        file.sync_all().map_err(|e| {
            if matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
                Error::DiskFull(format!("sync {}: {e}", full.display()))
            } else {
                Error::Io(e)
            }
        })?;
        let st = fstat(file).map_err(|e| map_errno(e, "fstat staged", Some(&full)))?;
        let inode = (st.st_dev, st.st_ino);

        if let Some(temp_name) = staged.temp_name.take() {
            drop(staged.file.take());
            let publish =
                match renameat_with(&self.fd, &temp_name, &self.fd, name, RenameFlags::NOREPLACE) {
                    Ok(()) => Ok(()),
                    Err(Errno::INVAL | Errno::OPNOTSUPP | Errno::NOSYS) => {
                        match linkat(&self.fd, &temp_name, &self.fd, name, AtFlags::empty()) {
                            Ok(()) => {
                                let _ = unlinkat(&self.fd, &temp_name, AtFlags::empty());
                                Ok(())
                            }
                            Err(e) => {
                                let _ = unlinkat(&self.fd, &temp_name, AtFlags::empty());
                                Err(map_errno(e, "linkat publish", Some(&full)))
                            }
                        }
                    }
                    Err(e) => {
                        let _ = unlinkat(&self.fd, &temp_name, AtFlags::empty());
                        Err(map_errno(e, "renameat2 NOREPLACE", Some(&full)))
                    }
                };
            publish?;
        } else {
            let proc_path = format!("/proc/self/fd/{}", file.as_raw_fd());
            linkat(CWD, &proc_path, &self.fd, name, AtFlags::SYMLINK_FOLLOW)
                .map_err(|e| map_errno(e, "linkat O_TMPFILE", Some(&full)))?;
            drop(staged.file.take());
        }
        self.sync()?;
        Ok(inode)
    }

    /// Atomically write and replace a rebuildable cache file at `name` (`0o600`), never following symlinks.
    pub fn write_replace_cache(&self, name: &str, bytes: &[u8]) -> Result<()> {
        use std::io::Write;
        validate_entry_name(name)?;
        let parent_fd = self.fd.try_clone()?;
        let temp_name = format!(".editbay-cache-{}.tmp", Uuid::new_v4());
        let fd = openat(
            &self.fd,
            &temp_name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|e| map_errno(e, "create cache temp", Some(&self.path.join(&temp_name))))?;
        let mut staged = StagedFile {
            file: Some(File::from(fd)),
            parent_fd: Some(parent_fd),
            temp_name: Some(temp_name.clone()),
        };
        if let Some(file) = staged.file.as_mut() {
            file.write_all(bytes).map_err(|e| {
                if matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
                    Error::DiskFull(format!(
                        "write cache {}: {e}",
                        self.path.join(name).display()
                    ))
                } else {
                    Error::Io(e)
                }
            })?;
        }
        drop(staged.file.take());
        let tmp = staged.temp_name.take().unwrap();
        if let Err(e) = renameat(&self.fd, &tmp, &self.fd, name) {
            let _ = unlinkat(&self.fd, &tmp, AtFlags::empty());
            return Err(map_errno(e, "rename cache", Some(&self.path.join(name))));
        }
        Ok(())
    }

    /// Remove a regular file entry directly via `unlinkat` (never follows symlinks).
    pub fn unlink_entry(&self, name: &str) -> Result<()> {
        validate_entry_name(name)?;
        match unlinkat(&self.fd, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(map_errno(e, "unlinkat", Some(&self.path.join(name)))),
        }
    }

    /// Unlink `name` only if its current `(st_dev, st_ino)` matches what this call published.
    pub fn unlink_if_same_inode(&self, name: &str, dev: u64, ino: u64) -> Result<()> {
        validate_entry_name(name)?;
        if self.entry_inode(name)? == Some((dev, ino)) {
            self.unlink_entry(name)?;
        }
        Ok(())
    }

    /// Remove an empty immediate subdirectory via `unlinkat(..., REMOVEDIR)` (never follows symlinks).
    pub fn rmdir_entry(&self, name: &str) -> Result<()> {
        validate_entry_name(name)?;
        match unlinkat(&self.fd, name, AtFlags::REMOVEDIR) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(map_errno(e, "rmdir", Some(&self.path.join(name)))),
        }
    }

    /// Synchronize directory metadata entries durably.
    pub fn sync(&self) -> Result<()> {
        fsync(&self.fd).map_err(|e| map_errno(e, "fsync directory", Some(&self.path)))
    }
}

/// Private unpublished file with automatic cleanup on drop if not published.
pub struct StagedFile {
    file: Option<File>,
    parent_fd: Option<OwnedFd>,
    temp_name: Option<String>,
}

impl StagedFile {
    /// Borrow the underlying read-write descriptor for writing or pre-publish verification.
    pub fn file(&self) -> &File {
        self.file.as_ref().expect("staged file active")
    }

    /// Mutably borrow the underlying read-write descriptor.
    pub fn file_mut(&mut self) -> &mut File {
        self.file.as_mut().expect("staged file active")
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        drop(self.file.take());
        if let (Some(parent_fd), Some(temp_name)) = (self.parent_fd.as_ref(), self.temp_name.take())
        {
            let _ = unlinkat(parent_fd, &temp_name, AtFlags::empty());
        }
    }
}
