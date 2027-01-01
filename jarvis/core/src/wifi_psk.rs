//! Narrow local transport for one secret-bearing wpa_supplicant operation.
//! No generic control command API, no process argv, no reply/secret logging.

#[cfg(unix)]
mod unix {
    use std::{
        fs::{self, DirBuilder, Permissions},
        io::ErrorKind,
        os::unix::{
            fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
            net::UnixDatagram,
        },
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    const SOCKET: &str = "/var/run/wpa_supplicant/wlan0";
    const TIMEOUT: Duration = Duration::from_secs(3);
    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct PrivateDir(PathBuf);
    impl PrivateDir {
        fn create(base: &Path) -> Result<Self, &'static str> {
            for _ in 0..64 {
                let serial = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = base.join(format!("jarvis-wpa-{}-{serial}", std::process::id()));
                match DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => return Ok(Self(path)),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(_) => return Err("Не удалось создать защищённый Wi-Fi сокет"),
                }
            }
            Err("Не удалось создать защищённый Wi-Fi сокет")
        }
    }
    impl Drop for PrivateDir {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0.join("c"));
            let _ = fs::remove_dir(&self.0);
        }
    }

    // Keep existing Wi-Fi validation rules for a nonempty WPA-PSK passphrase.
    fn validate(psk: &str) -> Result<(), &'static str> {
        if !(8..=63).contains(&psk.len())
            || psk.chars().any(|c| c.is_control() || c == '"' || c == '\\')
        {
            return Err("Пароль Wi-Fi должен быть от 8 до 63 символов без спецсимволов кавычек");
        }
        Ok(())
    }

    fn set_psk_at(
        socket: &Path,
        base: &Path,
        timeout: Duration,
        id: u32,
        psk: &str,
    ) -> Result<(), &'static str> {
        validate(psk)?;
        if !fs::symlink_metadata(socket)
            .map(|m| m.file_type().is_socket())
            .unwrap_or(false)
        {
            return Err("Безопасный Wi-Fi канал недоступен");
        }
        let local = PrivateDir::create(base)?;
        let client_path = local.0.join("c");
        let client = UnixDatagram::bind(&client_path)
            .map_err(|_| "Не удалось создать защищённый Wi-Fi сокет")?;
        fs::set_permissions(&client_path, Permissions::from_mode(0o600))
            .map_err(|_| "Не удалось защитить Wi-Fi сокет")?;
        client
            .set_read_timeout(Some(timeout))
            .map_err(|_| "Не удалось настроить таймаут Wi-Fi")?;
        client
            .set_write_timeout(Some(timeout))
            .map_err(|_| "Не удалось настроить таймаут Wi-Fi")?;
        client
            .connect(socket)
            .map_err(|_| "Безопасный Wi-Fi канал недоступен")?;
        let mut command = format!("SET_NETWORK {id} psk \"").into_bytes();
        command.extend_from_slice(psk.as_bytes());
        command.push(b'"');
        let len = command.len();
        let sent = client.send(&command);
        command.fill(0); // Best-effort temporary buffer clearing, not a memory-erasure guarantee.
        if !matches!(sent, Ok(n) if n == len) {
            return Err("Не удалось передать пароль Wi-Fi");
        }
        // Connected datagram socket, one request per socket, no ATTACH/events.
        // Any truncation, banner, FAIL or unknown response is failure; no retry.
        let mut reply = [0u8; 64];
        let result = match client.recv(&mut reply) {
            Ok(n) if &reply[..n] == b"OK\n" => Ok(()),
            Ok(_) => Err("Wi-Fi не подтвердил пароль"),
            Err(_) => Err("Не удалось подтвердить пароль Wi-Fi"),
        };
        reply.fill(0);
        result
    }

    pub(super) fn set_psk(id: u32, psk: &str) -> Result<(), String> {
        set_psk_at(Path::new(SOCKET), Path::new("/tmp"), TIMEOUT, id, psk).map_err(str::to_owned)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{thread, time::Instant};

        fn with_server(
            reply: Option<&'static [u8]>,
            secret: &str,
        ) -> (Result<(), &'static str>, Vec<u8>) {
            let root = PrivateDir::create(Path::new("/tmp")).unwrap();
            let server_path = root.0.join("s");
            let server = UnixDatagram::bind(&server_path).unwrap();
            server
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let worker = thread::spawn(move || {
                let mut buf = [0u8; 256];
                let (n, sender) = server.recv_from(&mut buf).unwrap();
                let path = sender.as_pathname().unwrap();
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                assert_eq!(
                    fs::metadata(path.parent().unwrap())
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o700
                );
                if let Some(reply) = reply {
                    server.send_to(reply, path).unwrap();
                } else {
                    // Keep the peer open beyond the read timeout.
                    thread::sleep(Duration::from_millis(250));
                }
                buf[..n].to_vec()
            });
            let start = Instant::now();
            let result = set_psk_at(
                &server_path,
                &root.0,
                Duration::from_millis(100),
                17,
                secret,
            );
            if reply.is_none() {
                assert!(start.elapsed() >= Duration::from_millis(95));
            }
            let command = worker.join().unwrap();
            assert!(start.elapsed() < Duration::from_secs(2));
            assert_eq!(
                fs::read_dir(&root.0).unwrap().count(),
                1,
                "client path leaked"
            );
            fs::remove_file(server_path).unwrap();
            (result, command)
        }

        #[test]
        fn sends_one_exact_typed_command() {
            let (result, command) = with_server(Some(b"OK\n"), "sample test 123");
            assert_eq!(result, Ok(()));
            assert_eq!(command, b"SET_NETWORK 17 psk \"sample test 123\"");
        }

        #[test]
        fn rejects_malformed_and_non_exact_replies() {
            for reply in [
                b"FAIL\n".as_slice(),
                b"NOT OK\n",
                b"OK\nFAIL\n",
                b"OK",
                b"OK\n\0",
                b"sample test 123",
                b"",
            ] {
                let (result, _) = with_server(Some(reply), "sample test 123");
                assert_eq!(result, Err("Wi-Fi не подтвердил пароль"));
            }
            let mut oversize = vec![b'x'; 100];
            oversize[..3].copy_from_slice(b"OK\n");
            let oversized = Box::leak(oversize.into_boxed_slice());
            assert!(with_server(Some(oversized), "sample test 123").0.is_err());
        }

        #[test]
        fn no_reply_times_out_without_client_path_leak_or_secret_in_error() {
            let (result, _) = with_server(None, "sample test 123");
            let err = result.unwrap_err();
            assert_eq!(err, "Не удалось подтвердить пароль Wi-Fi");
            assert!(!err.contains("sample test 123"));
        }

        #[test]
        fn rejects_invalid_before_any_socket_creation() {
            let root = PrivateDir::create(Path::new("/tmp")).unwrap();
            for secret in [
                "",
                "short",
                "0123456\nRESET",
                "0123456\r",
                "0123456\0",
                "0123456\"",
                "0123456\\",
                &"x".repeat(64),
            ] {
                assert!(
                    set_psk_at(
                        &root.0.join("absent"),
                        &root.0,
                        Duration::from_millis(100),
                        0,
                        secret
                    )
                    .unwrap_err()
                    .starts_with("Пароль Wi-Fi")
                );
                assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
            }
            assert!(validate("abcdefgh").is_ok());
            assert!(validate(&"x".repeat(63)).is_ok());
        }

        #[test]
        fn absent_or_non_socket_fails_closed() {
            let root = PrivateDir::create(Path::new("/tmp")).unwrap();
            assert!(
                set_psk_at(
                    &root.0.join("absent"),
                    &root.0,
                    Duration::from_millis(100),
                    0,
                    "sample test 123"
                )
                .is_err()
            );
            fs::write(root.0.join("file"), b"not a socket").unwrap();
            assert!(
                set_psk_at(
                    &root.0.join("file"),
                    &root.0,
                    Duration::from_millis(100),
                    0,
                    "sample test 123"
                )
                .is_err()
            );
            fs::remove_file(root.0.join("file")).unwrap();
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
        }
    }
}

pub(super) fn set_psk(id: u32, psk: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        unix::set_psk(id, psk)
    }
    #[cfg(not(unix))]
    {
        let _ = (id, psk);
        Err("Безопасный Wi-Fi канал недоступен".into())
    }
}
