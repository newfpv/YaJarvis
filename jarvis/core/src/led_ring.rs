//! Кольцо Станции 1 (Android): 24 цветных светодиода на двух драйверах IS31FL3236A (12 каналов RGB на каждом).
//! В ядре Android драйвера для них нет, `/sys/class/leds` пуст: штатная Алиса сама пишет в `/dev/i2c-0`.
//!
//! Делаем так же. Каждый кадр — полная запись всех регистров одной посылкой, поэтому общая шина с Алисой безопасна:
//! чужая запись между нашими ничего не ломает, на кольце остаётся последний кадр. Пока Алиса молчит, она не рисует.
//!
//! Посылка на микросхему (по штатной утилите `led_util`): `01`, 36 байт яркости (на светодиод — G, R, B), байт в `25`,
//! 36 единиц в `26…49` (канал включён, полный ток); затем `25 01` (применить) и `00 01` (включить микросхему).

use std::{fs::File, io, os::fd::AsRawFd, path::Path};

pub const LEDS: usize = 24;
const PER_CHIP: usize = LEDS / 2;
/// Адреса: первые 12 светодиодов, вторые 12.
const CHIPS: [u16; 2] = [0x3f, 0x3c];
const I2C_RDWR: u32 = 0x0707;
const REG_UPDATE: u8 = 0x25;

#[repr(C)]
struct Msg {
    addr: u16,
    flags: u16,
    len: u16,
    buf: *const u8,
}

#[repr(C)]
struct Transfer {
    msgs: *const Msg,
    count: u32,
}

pub struct Ring {
    bus: File,
    rgb: [[u8; 3]; LEDS],
    dirty: bool,
    failed: bool,
}

impl Ring {
    /// Кольцо, если обе микросхемы отвечают на шине.
    pub fn open(bus: &Path) -> io::Result<Ring> {
        let ring = Ring {
            bus: std::fs::OpenOptions::new().read(true).write(true).open(bus)?,
            rgb: [[0; 3]; LEDS],
            dirty: false,
            failed: false,
        };
        for chip in CHIPS {
            ring.send(chip, &[REG_UPDATE, 1])?; // «применить уже записанное»: на вид ничего не меняет
        }
        Ok(ring)
    }

    /// `color`: 0 — красный, 1 — зелёный, 2 — синий. На кольцо попадает по [`Ring::flush`].
    pub fn set(&mut self, led: usize, color: usize, value: u8) {
        if let Some(v) = self.rgb.get_mut(led).and_then(|c| c.get_mut(color)) {
            *v = value;
            self.dirty = true;
        }
    }

    pub fn flush(&mut self) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let sent = CHIPS.iter().zip(self.rgb.chunks(PER_CHIP)).try_for_each(|(&chip, leds)| {
            self.send(chip, &frame(leds))?;
            self.send(chip, &[REG_UPDATE, 1])?;
            self.send(chip, &[0, 1])
        });
        if let Err(e) = &sent
            && !self.failed
        {
            log::info!("подсветка: кольцо не отвечает: {e}");
        }
        self.failed = sent.is_err();
    }

    fn send(&self, addr: u16, data: &[u8]) -> io::Result<()> {
        let msg = Msg { addr, flags: 0, len: data.len() as u16, buf: data.as_ptr() };
        let transfer = Transfer { msgs: &msg, count: 1 };
        // SAFETY: msg и data живут до конца вызова, ядро их только читает.
        if unsafe { libc::ioctl(self.bus.as_raw_fd(), I2C_RDWR as _, &transfer) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn frame(leds: &[[u8; 3]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(74);
    out.push(0x01);
    for [r, g, b] in leds {
        out.extend([*g, *r, *b]);
    }
    out.push(0x26);
    out.extend([1; PER_CHIP * 3]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_matches_the_stock_utility() {
        let mut leds = [[0u8; 3]; PER_CHIP];
        leds[0] = [0x7f, 0x0f, 0xff];
        leds[11] = [1, 2, 3];
        let f = frame(&leds);
        assert_eq!(f.len(), 74);
        assert_eq!(f[..4], [0x01, 0x0f, 0x7f, 0xff]);
        assert_eq!(f[34..38], [2, 1, 3, 0x26]);
        assert!(f[38..].iter().all(|&v| v == 1));
    }

    #[test]
    fn no_ring_without_the_bus_or_the_chips() {
        assert!(Ring::open(Path::new("/dev/no-such-i2c")).is_err());
        assert!(Ring::open(Path::new("/dev/null")).is_err());
    }
}
