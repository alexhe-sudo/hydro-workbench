//! Bounded, link-safe accounting for one task's sandbox directory.
//!
//! The scan is iterative so a hostile tree cannot exhaust the stack. It never
//! follows symlinks or Windows reparse points: any such entry inside the task
//! directory fails the check instead of being traversed or silently skipped.
//! Files that disappear between `read_dir` and `symlink_metadata` are ignored
//! because the worker may delete temporary outputs concurrently; all other
//! filesystem errors fail closed.

use std::fs;
use std::io::{self, Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Windows can briefly return access denied / sharing violation while a
/// worker is deleting or closing a file it just produced. Retry a few times
/// before failing closed so transient locks do not abort a healthy run.
const TRANSIENT_ATTEMPTS: usize = 3;
const TRANSIENT_RETRY_DELAY: Duration = Duration::from_millis(15);

fn is_transient_lock_error(error: &io::Error) -> bool {
    error.kind() == ErrorKind::PermissionDenied || matches!(error.raw_os_error(), Some(5 | 32))
}

fn retry_transient<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut attempt = 0;
    loop {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if attempt + 1 < TRANSIENT_ATTEMPTS && is_transient_lock_error(&error) => {
                attempt += 1;
                std::thread::sleep(TRANSIENT_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
}

fn read_dir_entries_with_retry(path: &Path) -> io::Result<Vec<fs::DirEntry>> {
    retry_transient(|| {
        let mut entries = Vec::new();
        for entry in fs::read_dir(path)? {
            match entry {
                Ok(entry) => entries.push(entry),
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(entries)
    })
}

fn symlink_metadata_with_retry(path: &Path) -> io::Result<fs::Metadata> {
    retry_transient(|| fs::symlink_metadata(path))
}

/// Maximum directory nesting accepted below the task directory.
pub const MAX_SCAN_DEPTH: usize = 64;
/// Maximum entries inspected before the check fails closed.
pub const MAX_SCAN_ENTRIES: usize = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryUsage {
    Within(u64),
    Exceeded { observed: u64 },
}

fn is_link_like(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn link_error(path: &Path) -> io::Error {
    Error::new(
        ErrorKind::InvalidData,
        format!(
            "task directory contains a symlink or reparse point: {}",
            path.display()
        ),
    )
}

/// Measures `root` without following links. Stops as soon as the running total
/// exceeds `limit`. Any unreadable entry or link fails closed.
pub fn check_directory(root: &Path, limit: u64) -> io::Result<DirectoryUsage> {
    let root_metadata = fs::symlink_metadata(root)?;
    if is_link_like(&root_metadata) {
        return Err(link_error(root));
    }
    if !root_metadata.file_type().is_dir() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "task directory path is not a directory",
        ));
    }

    let mut total = 0u64;
    let mut seen = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((directory, depth)) = stack.pop() {
        let entries = match read_dir_entries_with_retry(&directory) {
            Ok(entries) => entries,
            // A nested directory removed after being discovered is transient;
            // the root itself must exist and still fails closed.
            Err(error) if error.kind() == ErrorKind::NotFound && depth > 0 => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            seen = seen.saturating_add(1);
            if seen > MAX_SCAN_ENTRIES {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "task directory exceeds the maximum entry count",
                ));
            }
            let path = entry.path();
            let metadata = match symlink_metadata_with_retry(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if is_link_like(&metadata) {
                return Err(link_error(&path));
            }
            if metadata.file_type().is_dir() {
                let child_depth = depth.saturating_add(1);
                if child_depth > MAX_SCAN_DEPTH {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        "task directory exceeds the maximum nesting depth",
                    ));
                }
                stack.push((path, child_depth));
            } else if metadata.file_type().is_file() {
                total = total.saturating_add(metadata.len());
                if total > limit {
                    return Ok(DirectoryUsage::Exceeded { observed: total });
                }
            }
        }
    }
    Ok(DirectoryUsage::Within(total))
}

/// Checks `root` against the per-task quota, returning a stage-tagged error.
pub fn ensure_directory_within(root: &Path, limit: u64, stage: &str) -> io::Result<()> {
    match check_directory(root, limit) {
        Ok(DirectoryUsage::Within(_)) => Ok(()),
        Ok(DirectoryUsage::Exceeded { observed }) => Err(Error::other(format!(
            "task directory usage {observed} bytes exceeds max_output_bytes {limit} ({stage})"
        ))),
        Err(error) => Err(Error::new(
            error.kind(),
            format!(
                "task directory quota check failed ({stage}, max_output_bytes {limit}): {error}"
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(case: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "hydro-quota-{case}-{}-{stamp}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn nested_files_respect_exact_boundary() {
        let root = TempDir::new("boundary");
        fs::create_dir(root.0.join("nested")).unwrap();
        fs::write(root.0.join("a.bin"), [0u8; 4]).unwrap();
        fs::write(root.0.join("nested").join("b.bin"), [0u8; 6]).unwrap();
        assert_eq!(
            check_directory(&root.0, 10).unwrap(),
            DirectoryUsage::Within(10)
        );
        assert_eq!(
            check_directory(&root.0, 11).unwrap(),
            DirectoryUsage::Within(10)
        );
        assert_eq!(
            check_directory(&root.0, 9).unwrap(),
            DirectoryUsage::Exceeded { observed: 10 }
        );
        let error = ensure_directory_within(&root.0, 9, "while running").unwrap_err();
        assert!(error.to_string().contains("max_output_bytes"));
        assert!(error.to_string().contains("while running"));
    }

    #[test]
    fn missing_root_and_excessive_depth_fail_closed() {
        let root = TempDir::new("depth");
        let missing = root.0.join("missing");
        assert!(check_directory(&missing, 1024).is_err());
        let mut current = root.0.join("tree");
        fs::create_dir(&current).unwrap();
        for _ in 0..=MAX_SCAN_DEPTH {
            current = current.join("d");
            fs::create_dir(&current).unwrap();
        }
        fs::write(current.join("file"), b"x").unwrap();
        assert!(check_directory(&root.0, 1024).is_err());
    }

    #[test]
    fn link_or_junction_is_rejected_without_following_target() {
        let root = TempDir::new("link");
        let target = TempDir::new("target");
        fs::write(target.0.join("huge.bin"), vec![0u8; 4096]).unwrap();
        let junction = root.0.join("junction");
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target.0)
            .status()
            .unwrap();
        assert!(status.success(), "could not create test junction");
        let error = check_directory(&root.0, 1024).unwrap_err();
        assert!(
            error.to_string().contains("symlink or reparse point"),
            "unexpected error: {error}"
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn transient_lock_errors_are_retried_but_persistent_failures_fail_closed() {
        for code in [5, 32] {
            let mut calls = 0;
            let value = retry_transient(|| {
                calls += 1;
                if calls < TRANSIENT_ATTEMPTS {
                    Err(io::Error::from_raw_os_error(code))
                } else {
                    Ok(7)
                }
            })
            .unwrap();
            assert_eq!(value, 7);
            assert_eq!(calls, TRANSIENT_ATTEMPTS);
        }
        let mut calls = 0;
        let error = retry_transient::<()>(|| {
            calls += 1;
            Err(io::Error::from_raw_os_error(5))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
        assert_eq!(calls, TRANSIENT_ATTEMPTS);

        let mut not_found_calls = 0;
        let error = retry_transient::<()>(|| {
            not_found_calls += 1;
            Err(io::Error::from(ErrorKind::NotFound))
        })
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert_eq!(not_found_calls, 1);
    }
}
