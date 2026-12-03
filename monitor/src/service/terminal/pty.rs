//! Linux PTY for a shell running as the Monitor's service account.

use std::{
    ffi::{CStr, CString, OsString},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
};

use tokio::{
    io::unix::AsyncFd,
    process::{Child, Command},
};

pub(super) struct Account {
    user: OsString,
    home: PathBuf,
    shell: PathBuf,
}

impl Account {
    pub fn load() -> io::Result<Self> {
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        let mut buffer = [0u8; 16 * 1024];
        // SAFETY: libc receives a writable entry, result pointer and bounded
        // caller-owned buffer. The returned strings are copied below.
        let code = unsafe {
            libc::getpwuid_r(
                libc::geteuid(),
                entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        if result.is_null() {
            return Err(io::ErrorKind::NotFound.into());
        }
        // SAFETY: success plus a non-null result initializes the passwd entry
        // and its non-null strings refer to the local buffer above.
        let entry = unsafe { entry.assume_init() };
        let copy = |ptr: *const libc::c_char| {
            if ptr.is_null() {
                OsString::new()
            } else {
                // SAFETY: getpwuid_r returned a NUL-terminated string.
                OsString::from_vec(unsafe { CStr::from_ptr(ptr) }.to_bytes().to_vec())
            }
        };
        let user = copy(entry.pw_name);
        let home = PathBuf::from(copy(entry.pw_dir));
        let shell = PathBuf::from(copy(entry.pw_shell));
        let shell = if shell.as_os_str().is_empty() {
            "/bin/sh".into()
        } else {
            shell
        };
        if !shell.is_absolute()
            || shell
                .file_name()
                .is_none_or(|name| name == "nologin" || name == "false")
            || !home.is_absolute()
            || user.is_empty()
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if !shell.metadata()?.is_file() || !home.metadata()?.is_dir() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        searchable(&shell)?;
        searchable(&home)?;
        Ok(Self { user, home, shell })
    }
}

fn searchable(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: the path is a live NUL-terminated string and faccessat retains no pointer.
    if unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) } == -1
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) struct Master(AsyncFd<File>);

impl Master {
    pub fn spawn(account: &Account, term: &str, cols: u16, rows: u16) -> io::Result<(Self, Child)> {
        let (master, slave) = pair()?;
        let master = Self(AsyncFd::new(master)?);
        master.resize(cols, rows)?;
        let mut command = Command::new(&account.shell);
        command
            .arg("-l")
            .current_dir(&account.home)
            .env_clear()
            .env("HOME", &account.home)
            .env("USER", &account.user)
            .env("LOGNAME", &account.user)
            .env("SHELL", &account.shell)
            .env("TERM", term)
            .env(
                "PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            )
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .kill_on_drop(true);
        // SAFETY: only async-signal-safe syscalls run between fork and exec.
        // Command has installed the PTY slave as the child's stdin.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0) == -1
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        Ok((master, child))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the fd is a live PTY master and `size` is initialized.
        if unsafe { libc::ioctl(self.0.as_raw_fd(), libc::TIOCSWINSZ, &size) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut ready = self.0.readable().await?;
            match ready.try_io(|fd| fd.get_ref().read(buffer)) {
                // The Linux PTY reports EIO once the last slave closes.
                Ok(Err(error)) if error.raw_os_error() == Some(libc::EIO) => return Ok(0),
                Ok(result) => return result,
                Err(_) => continue,
            }
        }
    }

    pub async fn write(&self, buffer: &[u8]) -> io::Result<usize> {
        loop {
            let mut ready = self.0.writable().await?;
            if let Ok(result) = ready.try_io(|fd| fd.get_ref().write(buffer)) {
                return result;
            }
        }
    }
}

fn pair() -> io::Result<(File, File)> {
    // SAFETY: posix_openpt returns an owned fd on success. Close-on-exec is
    // set atomically since another Tokio worker may spawn a child at any time.
    let master = owned(unsafe {
        libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK)
    })?;
    let fd = master.as_raw_fd();
    // SAFETY: the fd came from posix_openpt and is still owned above.
    if unsafe { libc::grantpt(fd) } != 0 || unsafe { libc::unlockpt(fd) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut name = [0 as libc::c_char; 128];
    // SAFETY: the output array is valid for `name.len()` bytes.
    let code = unsafe { libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code));
    }
    // SAFETY: ptsname_r returned a NUL-terminated slave path.
    let slave = owned(unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    })?;
    Ok((File::from(master), File::from(slave)))
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the only callers pass a newly owned fd from posix_openpt or open.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
