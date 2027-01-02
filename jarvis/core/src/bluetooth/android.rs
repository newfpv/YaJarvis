//! Нативное управление Bluetooth на Android 9 (Яндекс Станция Макс) напрямую через `/dev/binder`.
//!
//! Коды транзакций сверены по `/system/framework/arm64/boot-framework.oat` прошивки `YNDX-00053`
//! (Android 9, API 28, build `5000000921`):
//! - `android.bluetooth.IBluetoothManager`: 1=registerAdapter, 2=unregisterAdapter, 5=isEnabled,
//!   6=enable, 8=disable, 9=getState, 13=getAddress, 14=getName.
//! - `android.bluetooth.IBluetooth`: 8=setName, 9=getName, 12=getScanMode, 13=setScanMode,
//!   15=setDiscoverableTimeout, 26=removeBond, 27=disconnectDevice.

use std::time::Duration;

const IFACE_SERVICE_MGR: &str = "android.os.IServiceManager";
const IFACE_BT_MGR: &str = "android.bluetooth.IBluetoothManager";
const IFACE_BT: &str = "android.bluetooth.IBluetooth";
const IFACE_BT_CB: &str = "android.bluetooth.IBluetoothManagerCallback";

const TX_GET_SERVICE: u32 = 2;
const TX_MGR_REGISTER_ADAPTER: u32 = 1;
const TX_MGR_UNREGISTER_ADAPTER: u32 = 2;
#[allow(dead_code)]
const TX_MGR_IS_ENABLED: u32 = 5;
const TX_MGR_ENABLE: u32 = 6;
const TX_MGR_DISABLE: u32 = 8;
const TX_MGR_GET_STATE: u32 = 9;
#[allow(dead_code)]
const TX_MGR_GET_ADDRESS: u32 = 13;
const TX_MGR_GET_NAME: u32 = 14;

const TX_BT_SET_NAME: u32 = 8;
const TX_BT_GET_NAME: u32 = 9;
const TX_BT_GET_SCAN_MODE: u32 = 12;
const TX_BT_SET_SCAN_MODE: u32 = 13;
const TX_BT_SET_DISCOVERABLE_TIMEOUT: u32 = 15;
const TX_BT_REMOVE_BOND: u32 = 26;
const TX_BT_DISCONNECT_DEVICE: u32 = 27;

const STATE_OFF: i32 = 10;
const STATE_ON: i32 = 12;
const SCAN_MODE_CONNECTABLE: i32 = 21;
const SCAN_MODE_CONNECTABLE_DISCOVERABLE: i32 = 23;
const PAIR_TIMEOUT_S: i32 = 120;

const TYPE_HANDLE: u32 = 0x7368_2a85;
const TYPE_BINDER: u32 = 0x7362_2a85;
const OBJECT: usize = 24;
const LOCAL_CB_PTR: u64 = 1;
const LOCAL_CB_COOKIE: u64 = 0;

fn request(interface: &str) -> Vec<u8> {
    const STRICT_MODE: i32 = 0x100;
    let mut out = STRICT_MODE.to_le_bytes().to_vec();
    put_string(&mut out, interface);
    out
}

fn put_string(out: &mut Vec<u8>, text: &str) {
    out.extend((text.encode_utf16().count() as i32).to_le_bytes());
    text.encode_utf16()
        .chain([0])
        .for_each(|c| out.extend(c.to_le_bytes()));
    out.resize(out.len().next_multiple_of(4), 0);
}

fn put_local_binder(out: &mut Vec<u8>, offsets: &mut Vec<u64>) {
    offsets.push(out.len() as u64);
    out.extend(TYPE_BINDER.to_le_bytes());
    out.extend(0x7fu32.to_le_bytes());
    out.extend(LOCAL_CB_PTR.to_le_bytes());
    out.extend(LOCAL_CB_COOKIE.to_le_bytes());
}

fn put_bt_device(out: &mut Vec<u8>, mac: &str) {
    // Parcelable non-null flag (1) + BluetoothDevice.writeToParcel(mAddress).
    out.extend(1i32.to_le_bytes());
    put_string(out, mac);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }

    fn int(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<Option<String>> {
        let len = self.int()?;
        if len < 0 {
            return Some(None);
        }
        let u16_count = len as usize;
        let bytes = self.take((u16_count.checked_add(1)?.checked_mul(2)?).next_multiple_of(4))?;
        let units: Vec<u16> = bytes[..u16_count * 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(Some(String::from_utf16_lossy(&units)))
    }

    fn handle(&mut self) -> Option<Option<u32>> {
        let obj = self.take(OBJECT)?;
        let word = |at: usize| u32::from_le_bytes(obj[at..at + 4].try_into().unwrap());
        let ty = word(0);
        if ty == 0 {
            return Some(None);
        }
        if ty != TYPE_HANDLE {
            return None;
        }
        Some(Some(word(8)))
    }
}

fn parse_status_bool(reply: &[u8]) -> Option<bool> {
    let mut r = Reader(reply);
    if r.int()? != 0 {
        return None;
    }
    Some(r.int()? != 0)
}

fn parse_status_int(reply: &[u8]) -> Option<i32> {
    let mut r = Reader(reply);
    if r.int()? != 0 {
        return None;
    }
    r.int()
}

fn parse_status_string(reply: &[u8]) -> Option<Option<String>> {
    let mut r = Reader(reply);
    if r.int()? != 0 {
        return None;
    }
    r.string()
}

fn parse_status_handle(reply: &[u8]) -> Option<Option<u32>> {
    let mut r = Reader(reply);
    if r.int()? != 0 {
        return None;
    }
    r.handle()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod live {
    use super::*;
    use std::{
        io,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        sync::Mutex,
    };

    static BINDER_LOCK: Mutex<()> = Mutex::new(());

    #[repr(C)]
    #[derive(Default)]
    struct Transaction {
        target: u64,
        cookie: u64,
        code: u32,
        flags: u32,
        pid: i32,
        uid: u32,
        size: u64,
        offsets_size: u64,
        data: u64,
        offsets: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct WriteRead {
        write_size: i64,
        written: i64,
        write: u64,
        read_size: i64,
        read: i64,
        into: u64,
    }

    const TRANSACTION: usize = std::mem::size_of::<Transaction>();
    const WRITE_READ: u32 = 0xc030_6201;
    const BC_TRANSACTION: u32 = 0x4040_6300;
    const BC_FREE_BUFFER: u32 = 0x4008_6303;
    const BC_ACQUIRE: u32 = 0x4004_6305;
    const BC_RELEASE: u32 = 0x4004_6306;
    const BC_INCREFS_DONE: u32 = 0x4010_6308;
    const BC_ACQUIRE_DONE: u32 = 0x4010_6309;
    const BR_REPLY: u32 = 0x8040_7203;
    const BR_DEAD: u32 = 0x7205;
    const BR_INCREFS: u32 = 0x8010_7207;
    const BR_ACQUIRE: u32 = 0x8010_7208;
    const BR_FAILED: u32 = 0x7211;
    const MAP: usize = 128 * 1024;

    struct Binder {
        fd: OwnedFd,
        map: *mut libc::c_void,
        held: Vec<u32>,
    }

    unsafe impl Send for Binder {}

    impl Drop for Binder {
        fn drop(&mut self) {
            for handle in std::mem::take(&mut self.held) {
                let _ = self.order(BC_RELEASE, &handle.to_ne_bytes());
            }
            unsafe { libc::munmap(self.map, MAP) };
        }
    }

    fn err(msg: impl Into<String>) -> io::Error {
        io::Error::other(msg.into())
    }

    impl Binder {
        fn open() -> io::Result<Self> {
            let fd = unsafe { libc::open(c"/dev/binder".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let map = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    MAP,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE | libc::MAP_NORESERVE,
                    fd.as_raw_fd(),
                    0,
                )
            };
            if map == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { fd, map, held: Vec::new() })
        }

        fn exchange(&self, write: &[u8], read: &mut [u8]) -> io::Result<usize> {
            let mut io = WriteRead {
                write_size: write.len() as i64,
                write: write.as_ptr() as u64,
                read_size: read.len() as i64,
                into: read.as_mut_ptr() as u64,
                ..Default::default()
            };
            loop {
                if unsafe { libc::ioctl(self.fd.as_raw_fd(), WRITE_READ as _, &mut io) } >= 0 {
                    return Ok(io.read as usize);
                }
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }

        fn order(&self, command: u32, argument: &[u8]) -> io::Result<()> {
            let mut write = command.to_ne_bytes().to_vec();
            write.extend_from_slice(argument);
            self.exchange(&write, &mut []).map(drop)
        }

        fn call<T>(
            &self,
            handle: u32,
            code: u32,
            data: &[u8],
            offsets: &[u64],
            keep: impl FnOnce(&[u8]) -> io::Result<T>,
        ) -> io::Result<T> {
            let tx = Transaction {
                target: handle.into(),
                code,
                size: data.len() as u64,
                offsets_size: (offsets.len() * std::mem::size_of::<u64>()) as u64,
                data: data.as_ptr() as u64,
                offsets: if offsets.is_empty() { 0 } else { offsets.as_ptr() as u64 },
                ..Default::default()
            };
            let mut write = BC_TRANSACTION.to_ne_bytes().to_vec();
            write.extend_from_slice(unsafe {
                std::slice::from_raw_parts((&raw const tx).cast(), TRANSACTION)
            });
            let mut keep = Some(keep);
            loop {
                let mut read = [0u8; 512];
                let n = self.exchange(&write, &mut read)?;
                write.clear();
                let mut at = 0;
                while at + 4 <= n {
                    let cmd = u32::from_ne_bytes(read[at..at + 4].try_into().unwrap());
                    at += 4;
                    match cmd {
                        BR_REPLY => {
                            if at + TRANSACTION > n {
                                return Err(err("обрезанный ответ binder"));
                            }
                            let reply: Transaction =
                                unsafe { std::ptr::read_unaligned(read[at..].as_ptr().cast()) };
                            const STATUS: u32 = 8;
                            let res = if reply.flags & STATUS != 0 {
                                Err(err("служба Bluetooth отказала"))
                            } else {
                                let body = if reply.size == 0 {
                                    &[][..]
                                } else {
                                    unsafe {
                                        std::slice::from_raw_parts(
                                            reply.data as *const u8,
                                            reply.size as usize,
                                        )
                                    }
                                };
                                keep.take()
                                    .map_or_else(|| Err(err("лишний ответ binder")), |f| f(body))
                            };
                            let _ = self.order(BC_FREE_BUFFER, &reply.data.to_ne_bytes());
                            return res;
                        }
                        BR_INCREFS if at + 16 <= n => {
                            let mut ack = [0u8; 16];
                            ack.copy_from_slice(&read[at..at + 16]);
                            write.extend_from_slice(&BC_INCREFS_DONE.to_ne_bytes());
                            write.extend_from_slice(&ack);
                            at += 16;
                        }
                        BR_ACQUIRE if at + 16 <= n => {
                            let mut ack = [0u8; 16];
                            ack.copy_from_slice(&read[at..at + 16]);
                            write.extend_from_slice(&BC_ACQUIRE_DONE.to_ne_bytes());
                            write.extend_from_slice(&ack);
                            at += 16;
                        }
                        BR_DEAD => return Err(err("служба Bluetooth завершилась")),
                        BR_FAILED => return Err(err("вызов Bluetooth не прошёл")),
                        other => at += (other >> 16 & 0x3fff) as usize,
                    }
                }
            }
        }

        fn service(&mut self, name: &str) -> io::Result<u32> {
            let mut data = request(IFACE_SERVICE_MGR);
            put_string(&mut data, name);
            let h = self.call(0, TX_GET_SERVICE, &data, &[], |reply| {
                let mut r = Reader(reply);
                let h = r
                    .handle()
                    .flatten()
                    .ok_or_else(|| err(format!("служба {name} недоступна")))?;
                // Удерживаем ссылку до BC_FREE_BUFFER, иначе ядро освободит временный handle.
                self.order(BC_ACQUIRE, &h.to_ne_bytes())?;
                Ok(h)
            })?;
            self.held.push(h);
            Ok(h)
        }

        fn mgr_state(&self, mgr: u32) -> io::Result<i32> {
            self.call(mgr, TX_MGR_GET_STATE, &request(IFACE_BT_MGR), &[], |reply| {
                parse_status_int(reply).ok_or_else(|| err("не удалось прочитать состояние Bluetooth"))
            })
        }

        fn mgr_name(&self, mgr: u32) -> io::Result<Option<String>> {
            self.call(mgr, TX_MGR_GET_NAME, &request(IFACE_BT_MGR), &[], |reply| {
                parse_status_string(reply).ok_or_else(|| err("не удалось прочитать имя Bluetooth"))
            })
        }

        fn mgr_enable(&self, mgr: u32) -> io::Result<bool> {
            let mut data = request(IFACE_BT_MGR);
            put_string(&mut data, "android");
            self.call(mgr, TX_MGR_ENABLE, &data, &[], |reply| {
                parse_status_bool(reply).ok_or_else(|| err("не удалось включить Bluetooth"))
            })
        }

        fn mgr_disable(&self, mgr: u32) -> io::Result<bool> {
            let mut data = request(IFACE_BT_MGR);
            put_string(&mut data, "android");
            data.extend(1i32.to_le_bytes()); // persist = true
            self.call(mgr, TX_MGR_DISABLE, &data, &[], |reply| {
                parse_status_bool(reply).ok_or_else(|| err("не удалось выключить Bluetooth"))
            })
        }

        fn with_adapter<T>(
            &mut self,
            mgr: u32,
            f: impl FnOnce(&Self, u32) -> io::Result<T>,
        ) -> io::Result<T> {
            let _ = IFACE_BT_CB;
            let mut reg_data = request(IFACE_BT_MGR);
            let mut reg_off = Vec::new();
            put_local_binder(&mut reg_data, &mut reg_off);
            let maybe_bt = self.call(mgr, TX_MGR_REGISTER_ADAPTER, &reg_data, &reg_off, |reply| {
                let h = parse_status_handle(reply)
                    .ok_or_else(|| err("не удалось получить адаптер Bluetooth"))?;
                if let Some(bt) = h {
                    // Удерживаем ссылку до BC_FREE_BUFFER, иначе ядро освободит временный handle.
                    self.order(BC_ACQUIRE, &bt.to_ne_bytes())?;
                }
                Ok(h)
            });
            let result = match maybe_bt {
                Ok(Some(bt)) => {
                    let r = f(self, bt);
                    let _ = self.order(BC_RELEASE, &bt.to_ne_bytes());
                    r
                }
                Ok(None) => Err(err("адаптер Bluetooth выключен")),
                Err(e) => Err(e),
            };
            let mut unreg_data = request(IFACE_BT_MGR);
            let mut unreg_off = Vec::new();
            put_local_binder(&mut unreg_data, &mut unreg_off);
            let _ = self.call(mgr, TX_MGR_UNREGISTER_ADAPTER, &unreg_data, &unreg_off, |_| Ok(()));
            result
        }

        fn bt_set_name(&self, bt: u32, name: &str) -> io::Result<bool> {
            let mut data = request(IFACE_BT);
            put_string(&mut data, name);
            self.call(bt, TX_BT_SET_NAME, &data, &[], |reply| {
                parse_status_bool(reply).ok_or_else(|| err("ошибка смены имени Bluetooth"))
            })
        }

        fn bt_get_name(&self, bt: u32) -> io::Result<Option<String>> {
            self.call(bt, TX_BT_GET_NAME, &request(IFACE_BT), &[], |reply| {
                parse_status_string(reply).ok_or_else(|| err("ошибка чтения имени Bluetooth"))
            })
        }

        fn bt_get_scan_mode(&self, bt: u32) -> io::Result<i32> {
            self.call(bt, TX_BT_GET_SCAN_MODE, &request(IFACE_BT), &[], |reply| {
                parse_status_int(reply).ok_or_else(|| err("ошибка чтения режима видимости Bluetooth"))
            })
        }

        fn bt_set_scan_mode(&self, bt: u32, mode: i32, duration_s: i32) -> io::Result<bool> {
            let mut data = request(IFACE_BT);
            data.extend(mode.to_le_bytes());
            data.extend(duration_s.to_le_bytes());
            self.call(bt, TX_BT_SET_SCAN_MODE, &data, &[], |reply| {
                parse_status_bool(reply).ok_or_else(|| err("ошибка режима видимости Bluetooth"))
            })
        }

        fn bt_set_discoverable_timeout(&self, bt: u32, timeout_s: i32) -> io::Result<bool> {
            let mut data = request(IFACE_BT);
            data.extend(timeout_s.to_le_bytes());
            self.call(bt, TX_BT_SET_DISCOVERABLE_TIMEOUT, &data, &[], |reply| {
                parse_status_bool(reply).ok_or_else(|| err("ошибка таймаута видимости Bluetooth"))
            })
        }

        fn bt_disconnect_device(&self, bt: u32, mac: &str) -> io::Result<bool> {
            let mut data = request(IFACE_BT);
            put_bt_device(&mut data, mac);
            self.call(bt, TX_BT_DISCONNECT_DEVICE, &data, &[], |reply| {
                parse_status_bool(reply).ok_or_else(|| err("ошибка отключения устройства Bluetooth"))
            })
        }

        fn bt_remove_bond(&self, bt: u32, mac: &str) -> io::Result<bool> {
            let mut data = request(IFACE_BT);
            put_bt_device(&mut data, mac);
            self.call(bt, TX_BT_REMOVE_BOND, &data, &[], |reply| {
                parse_status_bool(reply).ok_or_else(|| err("ошибка удаления устройства Bluetooth"))
            })
        }
    }

    fn with_mgr<T>(f: impl FnOnce(&mut Binder, u32) -> io::Result<T>) -> Result<T, String> {
        let _guard = BINDER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = Binder::open().map_err(|e| format!("Binder недоступен: {e}"))?;
        let mgr = b.service("bluetooth_manager").map_err(|e| e.to_string())?;
        f(&mut b, mgr).map_err(|e| e.to_string())
    }

    pub(crate) fn enable_pairing(alias: Option<&str>) -> Result<String, String> {
        let clean_alias = alias.and_then(super::super::clean_name);
        with_mgr(|b, mgr| {
            let mut state = b.mgr_state(mgr)?;
            if state != STATE_ON {
                let _ = b.mgr_enable(mgr)?;
                for _ in 0..25 {
                    std::thread::sleep(Duration::from_millis(200));
                    state = b.mgr_state(mgr)?;
                    if state == STATE_ON {
                        break;
                    }
                }
                if state != STATE_ON {
                    return Err(err("Не удалось дождаться включения Bluetooth"));
                }
            }
            let name = b.with_adapter(mgr, |b, bt| {
                if let Some(ref wanted) = clean_alias {
                    let _ = b.bt_set_name(bt, wanted);
                }
                let _ = b.bt_set_discoverable_timeout(bt, PAIR_TIMEOUT_S)?;
                if !b.bt_set_scan_mode(bt, SCAN_MODE_CONNECTABLE_DISCOVERABLE, PAIR_TIMEOUT_S)? {
                    return Err(err("Прошивка не открыла режим сопряжения Bluetooth"));
                }
                if b.bt_get_scan_mode(bt)? != SCAN_MODE_CONNECTABLE_DISCOVERABLE {
                    return Err(err("Не удалось подтвердить видимость Bluetooth для сопряжения"));
                }
                Ok(b.bt_get_name(bt).ok().flatten().unwrap_or_default())
            })?;
            Ok(if name.is_empty() {
                "Bluetooth включён. Сопряжение открыто на 2 минуты.".into()
            } else {
                format!("Bluetooth включён. Подключайтесь к «{name}» в течение 2 минут.")
            })
        })
    }

    pub(crate) fn close_discoverable() -> Result<(), String> {
        with_mgr(|b, mgr| {
            if b.mgr_state(mgr)? != STATE_ON {
                return Ok(());
            }
            b.with_adapter(mgr, |b, bt| {
                let _ = b.bt_set_scan_mode(bt, SCAN_MODE_CONNECTABLE, 0)?;
                Ok(())
            })
        })
    }

    pub(crate) fn disable() -> Result<String, String> {
        with_mgr(|b, mgr| {
            if b.mgr_state(mgr)? == STATE_OFF {
                return Ok("Bluetooth выключен.".into());
            }
            let _ = b.with_adapter(mgr, |b, bt| {
                let _ = b.bt_set_scan_mode(bt, SCAN_MODE_CONNECTABLE, 0);
                Ok(())
            });
            let _ = b.mgr_disable(mgr)?;
            let mut state = b.mgr_state(mgr)?;
            for _ in 0..27 {
                if state == STATE_OFF {
                    return Ok("Bluetooth выключен.".into());
                }
                std::thread::sleep(Duration::from_millis(150));
                state = b.mgr_state(mgr)?;
            }
            Err(err("Bluetooth по-прежнему включён."))
        })
    }

    pub(crate) fn set_alias(name: &str) -> Result<String, String> {
        with_mgr(|b, mgr| {
            if b.mgr_state(mgr)? != STATE_ON {
                return Err(err("Bluetooth выключен — сначала включите его."));
            }
            b.with_adapter(mgr, |b, bt| {
                if !b.bt_set_name(bt, name)? {
                    return Err(err("Не удалось переименовать колонку в Bluetooth."));
                }
                let actual = b.bt_get_name(bt).ok().flatten().unwrap_or_default();
                if actual != name {
                    return Err(err("Прошивка не сохранила новое имя Bluetooth."));
                }
                Ok(format!("В Bluetooth колонка теперь называется «{name}»."))
            })
        })
    }

    pub(crate) fn current_alias() -> Option<String> {
        with_mgr(|b, mgr| b.mgr_name(mgr)).ok().flatten()
    }

    pub(crate) fn disconnect_device(mac: &str) -> Result<String, String> {
        with_mgr(|b, mgr| {
            if b.mgr_state(mgr)? != STATE_ON {
                return Err(err("Bluetooth выключен."));
            }
            b.with_adapter(mgr, |b, bt| {
                if b.bt_disconnect_device(bt, mac)? {
                    Ok("Устройство отключено.".into())
                } else {
                    Err(err("Не удалось отключить устройство."))
                }
            })
        })
    }

    pub(crate) fn forget_device(mac: &str) -> Result<String, String> {
        with_mgr(|b, mgr| {
            if b.mgr_state(mgr)? != STATE_ON {
                return Err(err("Bluetooth выключен."));
            }
            b.with_adapter(mgr, |b, bt| {
                let _ = b.bt_disconnect_device(bt, mac);
                if b.bt_remove_bond(bt, mac)? {
                    Ok("Устройство удалено.".into())
                } else {
                    Ok("Устройство удалено из списка.".into())
                }
            })
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) use live::{
    close_discoverable, current_alias, disable, disconnect_device, enable_pairing, forget_device,
    set_alias,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_utf16_strings_and_device_parcel() {
        let mut buf = Vec::new();
        put_string(&mut buf, "Яндекс Макс");
        assert_eq!(buf.len() % 4, 0);
        let mut r = Reader(&buf);
        assert_eq!(r.string(), Some(Some("Яндекс Макс".into())));
        assert_eq!(r.0.len(), 0);

        let mut dev = Vec::new();
        put_bt_device(&mut dev, "60:74:B1:06:F2:75");
        let mut dr = Reader(&dev);
        assert_eq!(dr.int(), Some(1));
        assert_eq!(dr.string(), Some(Some("60:74:B1:06:F2:75".into())));

        let mut reg = request(IFACE_BT_MGR);
        let mut offsets = Vec::new();
        put_local_binder(&mut reg, &mut offsets);
        assert_eq!(offsets.len(), 1);
        let off = offsets[0] as usize;
        assert_eq!(u32::from_le_bytes(reg[off..off + 4].try_into().unwrap()), TYPE_BINDER);
        assert_eq!(u64::from_le_bytes(reg[off + 8..off + 16].try_into().unwrap()), LOCAL_CB_PTR);
    }

    #[test]
    fn decodes_status_bool_int_string_and_handle_replies() {
        let ok_true = [0i32.to_le_bytes(), 1i32.to_le_bytes()].concat();
        assert_eq!(parse_status_bool(&ok_true), Some(true));
        let ok_false = [0i32.to_le_bytes(), 0i32.to_le_bytes()].concat();
        assert_eq!(parse_status_bool(&ok_false), Some(false));
        let ex = [(-1i32).to_le_bytes(), 1i32.to_le_bytes()].concat();
        assert_eq!(parse_status_bool(&ex), None);

        let mode = [0i32.to_le_bytes(), SCAN_MODE_CONNECTABLE_DISCOVERABLE.to_le_bytes()].concat();
        assert_eq!(parse_status_int(&mode), Some(23));

        let mut s = 0i32.to_le_bytes().to_vec();
        put_string(&mut s, "AC:BA:C0:4A:49:9F");
        assert_eq!(parse_status_string(&s), Some(Some("AC:BA:C0:4A:49:9F".into())));
        let s_null = [0i32.to_le_bytes(), (-1i32).to_le_bytes()].concat();
        assert_eq!(parse_status_string(&s_null), Some(None));

        let mut h = 0i32.to_le_bytes().to_vec();
        for w in [TYPE_HANDLE, 0x100, 42, 0, 0, 0] {
            h.extend(w.to_le_bytes());
        }
        assert_eq!(parse_status_handle(&h), Some(Some(42)));
        let mut h_bad = 0i32.to_le_bytes().to_vec();
        for w in [0x1234_5678u32, 0, 1, 0, 0, 0] {
            h_bad.extend(w.to_le_bytes());
        }
        assert_eq!(parse_status_handle(&h_bad), None);
    }
}
