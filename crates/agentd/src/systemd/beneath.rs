//! How a root helper (`agentd bg-start`, `agentd sub-start`) reads a job
//! file under `<data>`. `daffy` owns the directories on the way (`bg`,
//! `bg/<step_id>`, `sub/<step_id>`, `children/<name>/sub/<step_id>`), so
//! it could make any of them a symlink. [`read_beneath`] opens each
//! component relative to the one before it with `O_NOFOLLOW`, so it
//! follows no symlink below `<data>`; it opens the file non-blocking, so a
//! FIFO cannot hold it, reads only a regular file, and at most
//! [`JOB_FILE_MAX`] bytes.

use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::AsFd as _;
use std::path::{Component, Path};

use nix::fcntl::{OFlag, open, openat};
use nix::sys::stat::Mode;

/// The most bytes a root helper reads from a job file: 1 MiB.
pub(crate) const JOB_FILE_MAX: u64 = 1 << 20;

fn refused(kind: io::ErrorKind, what: &str) -> io::Error {
    io::Error::new(kind, what.to_owned())
}

fn too_big() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("larger than {JOB_FILE_MAX} bytes"))
}

/// The bytes of `file`, a regular file beneath `data` that root reads: no
/// component after `data` may be a symlink, `..` or `.`.
pub(crate) fn read_beneath(data: &Path, file: &Path) -> io::Result<Vec<u8>> {
    let outside = || refused(io::ErrorKind::InvalidInput, "not a plain path beneath the data dir");
    let rel = file.strip_prefix(data).map_err(|_| outside())?;
    let mut names = Vec::new();
    for c in rel.components() {
        let Component::Normal(name) = c else { return Err(outside()) };
        names.push(name);
    }
    let Some((last, dirs)) = names.split_last() else { return Err(outside()) };
    let at = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW;
    let top = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_DIRECTORY;
    let mut dir = open(data, top, Mode::empty())?;
    for name in dirs {
        dir = openat(dir.as_fd(), *name, at | OFlag::O_DIRECTORY, Mode::empty())?;
    }
    let f = File::from(openat(dir.as_fd(), *last, at | OFlag::O_NONBLOCK, Mode::empty())?);
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(refused(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    if meta.len() > JOB_FILE_MAX {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    let mut limited = f.take(JOB_FILE_MAX);
    limited.read_to_end(&mut bytes)?;
    if limited.into_inner().read(&mut [0; 1])? > 0 {
        return Err(too_big());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// `<data>/bg/12/job` with `text`.
    fn job(data: &Path, text: &str) -> std::path::PathBuf {
        std::fs::create_dir_all(data.join("bg/12")).unwrap();
        let file = data.join("bg/12/job");
        std::fs::write(&file, text).unwrap();
        file
    }

    #[test]
    fn a_regular_file_beneath_the_data_directory_is_read() {
        let data = tempfile::tempdir().unwrap();
        let file = job(data.path(), "{\"env\":\"\"}");
        assert_eq!(read_beneath(data.path(), &file).unwrap(), b"{\"env\":\"\"}");
        let full = data.path().join("bg/12/full");
        File::create(&full).unwrap().set_len(JOB_FILE_MAX).unwrap();
        assert_eq!(read_beneath(data.path(), &full).unwrap().len(), 1 << 20);
    }

    #[test]
    fn a_symlink_on_the_way_to_the_job_file_is_refused() {
        let data = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        job(other.path(), "secret");
        // bg itself, then bg/12, then the file is a symlink out of <data>.
        symlink(other.path().join("bg"), data.path().join("bg")).unwrap();
        let file = data.path().join("bg/12/job");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "secret", "the link resolves");
        assert!(read_beneath(data.path(), &file).is_err(), "a symlink at bg");
        std::fs::remove_file(data.path().join("bg")).unwrap();
        std::fs::create_dir(data.path().join("bg")).unwrap();
        symlink(other.path().join("bg/12"), data.path().join("bg/12")).unwrap();
        assert!(read_beneath(data.path(), &file).is_err(), "a symlink at bg/12");
        std::fs::remove_file(data.path().join("bg/12")).unwrap();
        std::fs::create_dir(data.path().join("bg/12")).unwrap();
        symlink(other.path().join("bg/12/job"), &file).unwrap();
        assert!(read_beneath(data.path(), &file).is_err(), "a symlink at the file");
    }

    #[test]
    fn a_path_that_leaves_the_data_directory_is_refused() {
        let data = tempfile::tempdir().unwrap();
        job(data.path(), "x");
        let bad_paths =
            [data.path().join("bg/12/../12/job"), "/etc/passwd".into(), data.path().to_owned()];
        for bad in bad_paths {
            let e = read_beneath(data.path(), &bad).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{}: {e}", bad.display());
        }
    }

    #[test]
    fn a_directory_or_a_fifo_is_refused_without_blocking() {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("bg/12/job")).unwrap();
        let e = read_beneath(data.path(), &data.path().join("bg/12/job")).unwrap_err();
        assert!(e.to_string().contains("not a regular file"), "{e}");
        let fifo = data.path().join("bg/12/fifo");
        nix::unistd::mkfifo(&fifo, Mode::S_IRWXU).unwrap();
        let e = read_beneath(data.path(), &fifo).unwrap_err();
        assert!(e.to_string().contains("not a regular file"), "{e}");
    }

    #[test]
    fn a_job_file_larger_than_the_cap_is_refused() {
        let data = tempfile::tempdir().unwrap();
        let file = job(data.path(), "");
        File::options().write(true).open(&file).unwrap().set_len(JOB_FILE_MAX + 1).unwrap();
        let e = read_beneath(data.path(), &file).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
        assert!(e.to_string().contains("larger than"), "{e}");
    }
}
