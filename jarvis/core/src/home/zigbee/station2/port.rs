//! Порт модуля Zigbee на Станции 2 с линиями RTS/CTS.

#[cfg(target_os = "linux")]
pub use linux::Port;
#[cfg(not(target_os = "linux"))]
pub use other::Port;

#[cfg(target_os = "linux")]
mod linux {
    use super::super::{MARKER, TTY};
    use std::{
        fs,
        io::{self, Read, Write},
        path::Path,
    };

    pub struct Port {
        file: fs::File,
        saved: libc::termios,
    }

    impl Port {
        pub fn open() -> Result<Self, String> {
            use std::os::{
                fd::AsRawFd,
                unix::fs::{FileTypeExt, OpenOptionsExt},
            };
            if !Path::new(MARKER).is_file()
                || !fs::symlink_metadata(TTY).is_ok_and(|m| m.file_type().is_char_device())
            {
                return Err("Для Zigbee нужен режим без Алисы и свободный ttyS3".into());
            }
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
                .open(TTY)
                .map_err(|e| format!("ttyS3: {e}"))?;
            let fd = file.as_raw_fd();
            if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err("ttyS3 занят".into());
            }
            // Quasar не использует нашу блокировку. Проверяем владельцев до изменения termios.
            for entry in fs::read_dir("/proc").map_err(|_| "Недоступен список процессов")?
            {
                let process = entry.map_err(|_| "Ошибка чтения /proc")?;
                let Ok(pid) = process.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                if fs::read_to_string(process.path().join("comm")).is_ok_and(|s| s.trim() == "maind") {
                    return Err("Модулем Zigbee пользуется Алиса".into());
                }
                let handles = match fs::read_dir(process.path().join("fd")) {
                    Ok(dir) => dir,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(_) => return Err("Не удалось проверить владельцев ttyS3".into()),
                };
                for handle in handles.flatten() {
                    if pid == std::process::id()
                        && handle.file_name().to_string_lossy() == fd.to_string()
                    {
                        continue;
                    }
                    if fs::read_link(handle.path()).is_ok_and(|p| p == Path::new(TTY)) {
                        return Err("ttyS3 занят другим процессом".into());
                    }
                }
            }
            let mut saved = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
                return Err("Не удалось прочитать параметры ttyS3".into());
            }
            let mut t = saved;
            unsafe { libc::cfmakeraw(&mut t) };
            t.c_cflag &= !(libc::CSIZE | libc::PARENB | libc::CSTOPB | libc::HUPCL);
            t.c_cflag |= libc::CS8 | libc::CLOCAL | libc::CREAD | libc::CRTSCTS;
            t.c_iflag &= !(libc::IXON | libc::IXOFF | libc::IXANY);
            t.c_cc[libc::VMIN] = 0;
            t.c_cc[libc::VTIME] = 0;
            if unsafe { libc::cfsetspeed(&mut t, libc::B115200) } != 0
                || unsafe { libc::tcsetattr(fd, libc::TCSANOW, &t) } != 0
            {
                return Err("Не удалось настроить ttyS3".into());
            }
            Ok(Self { file, saved })
        }
    }
    impl Drop for Port {
        fn drop(&mut self) {
            use std::os::fd::AsRawFd;
            unsafe {
                libc::tcsetattr(self.file.as_raw_fd(), libc::TCSANOW, &self.saved);
            }
        }
    }
    impl Port {
        fn wait(&self, events: i16, ms: i32) -> io::Result<bool> {
            use std::os::fd::AsRawFd;
            let mut fd = libc::pollfd {
                fd: self.file.as_raw_fd(),
                events,
                revents: 0,
            };
            match unsafe { libc::poll(&mut fd, 1, ms) } {
                -1 => Err(io::Error::last_os_error()),
                0 => Ok(false),
                _ if fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 => {
                    Err(io::ErrorKind::BrokenPipe.into())
                }
                _ => Ok(true),
            }
        }
    }
    impl Read for Port {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            if self.wait(libc::POLLIN, 30)? {
                self.file.read(b)
            } else {
                Ok(0)
            }
        }
    }
    impl Write for Port {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            if !Path::new(MARKER).is_file() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            if self.wait(libc::POLLOUT, 250)? {
                self.file.write(b)
            } else {
                Err(io::ErrorKind::TimedOut.into())
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod other {
    use std::io::{self, Read, Write};

    pub struct Port;

    impl Port {
        pub fn open() -> Result<Self, String> {
            Err("Нужна Станция 2 с Linux".into())
        }
    }
    impl Read for Port {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    impl Write for Port {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}
