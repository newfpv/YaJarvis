//! Синхронизация входящего A2DP по изменениям. Первый снимок — только
//! точка отсчёта: приставки часто сообщают 127 сразу после подключения.
use super::Remote;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
static LOCAL: AtomicU64 = AtomicU64::new(0);
#[cfg(unix)]
pub(super) static CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Кнопки и ползунок не ждут D-Bus. Счётчик различает и возврат на тот же уровень.
#[cfg(unix)]
pub(crate) fn local_change(pct: i64) {
    let _ = LOCAL.fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
        Some((old & !255).wrapping_add(256) | pct.clamp(0, 100) as u64)
    });
    CHANGED.notify_one();
}

#[derive(Clone, Debug)]
pub(super) struct Link {
    path: String,
    level: u8,
    playing: bool,
}

impl Link {
    pub(super) fn from_remote(r: &Remote) -> Option<Self> {
        let (path, level) = r.transport_volume.as_ref()?;
        Some(Self {
            path: path.clone(),
            level: *level,
            playing: r.active() && r.stream,
        })
    }
}

#[derive(Default)]
pub(super) struct Session {
    link: Option<Link>,
    local: u64,
    // Громкость до первой записи и последняя установка этого сеанса.
    restore: Option<(i64, i64)>,
    #[cfg(unix)]
    seen: Option<std::time::Instant>,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Hold,
    Follow(i64, i64),
    Push(u8),
    Restore(i64, i64),
}

impl Session {
    fn plan(&mut self, next: Option<Link>, connected: bool, local: u64) -> Action {
        let manual = self.local != local;
        self.local = local;
        if manual {
            self.restore = None;
        }
        let previous = std::mem::replace(&mut self.link, next);
        let Some(link) = &self.link else {
            // Отсутствие Volume в одном снимке не означает отключение.
            if !connected && let Some((before, last)) = self.restore.take() {
                return Action::Restore(before, last);
            }
            return Action::Hold;
        };
        let Some(prev) = previous.filter(|p| p.path == link.path) else {
            self.restore = None;
            return Action::Hold;
        };
        if manual {
            if !link.playing && !prev.playing {
                let target = (((local & 255) * 127 + 50) / 100) as u8;
                if target != link.level {
                    return Action::Push(target);
                }
            }
            return Action::Hold;
        }
        if link.playing && prev.playing && link.level != prev.level {
            let percent = |n: u8| (i64::from(n) * 100 + 63) / 127;
            return Action::Follow(percent(prev.level), percent(link.level));
        }
        Action::Hold
    }

    fn applied(&mut self, before: i64, after: i64) {
        let original = self
            .restore
            .filter(|&(_, last)| last == before)
            .map_or(before, |(saved, _)| saved);
        self.restore = Some((original, after));
    }

    #[cfg(unix)]
    pub(super) async fn update(
        &mut self,
        next: Option<Link>,
        connected: bool,
        e: &crate::engine::Engine,
    ) {
        use crate::speakervol as vol;
        if self.seen.is_some_and(|at| at.elapsed() >= super::STALE) {
            *self = Self::default();
        }
        self.seen = Some(std::time::Instant::now());
        let local = LOCAL.load(Ordering::Acquire);
        let action = self.plan(next, connected, local);
        if action == Action::Hold
            || e.talking()
            || e.timers.is_ringing()
            || e.is_alarm_streaming()
            || e.is_alarm_previewing()
            || e.music.local_playing()
            || vol::is_ducked()
            || vol::is_muted()
            || vol::is_announce_vol_active()
            || vol::is_alarm_vol_active()
        {
            return;
        }
        let (target, previous_phone, expected) = match action {
            Action::Hold => return,
            Action::Restore(before, last) => (before, None, Some(last)),
            Action::Follow(previous, pct) => {
                let Some(link) = &self.link else { return };
                if !hardware_volume(&link.path).await {
                    return;
                }
                (pct, Some(previous), None)
            }
            Action::Push(level) => {
                let Some(link) = &self.link else { return };
                let _guard = e.music.phone.1.lock().await;
                if local != LOCAL.load(Ordering::Acquire)
                    || super::super::is_source_mode()
                    || !e.store.with(|s| s.bt_sync_volume && s.bt_mode == "sink")
                {
                    return;
                }
                let value = format!("variant:uint16:{level}");
                let _ = super::query(&[
                    &link.path,
                    "org.freedesktop.DBus.Properties.Set",
                    "string:org.bluez.MediaTransport1",
                    "string:Volume",
                    &value,
                ])
                .await;
                return;
            }
        };
        let store = e.store.clone();
        let written = tokio::task::spawn_blocking(move || {
            vol::sync_bt_volume(target, previous_phone, expected, || {
                local == LOCAL.load(Ordering::Acquire)
                    && !super::super::is_source_mode()
                    && store.with(|s| s.bt_sync_volume && s.bt_mode == "sink")
            })
        })
        .await;
        if expected.is_none()
            && let Ok(Some((before, after))) = written
        {
            self.applied(before, after);
        }
    }
}

/// С программной громкостью BlueALSA уже ослабляет поток сама. Выключать её
/// на лету нельзя: при подключении громкого источника это даёт резкий скачок.
#[cfg(unix)]
async fn hardware_volume(transport: &str) -> bool {
    use std::time::Duration;
    let Some(path) = pcm_path(transport) else {
        return false;
    };
    let mut cmd = tokio::process::Command::new("dbus-send");
    cmd.kill_on_drop(true).args([
        "--system",
        "--print-reply",
        "--reply-timeout=500",
        "--dest=org.bluealsa",
        &path,
        "org.freedesktop.DBus.Properties.Get",
        "string:org.bluealsa.PCM1",
        "string:SoftVolume",
    ]);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_millis(750), cmd.output()).await else {
        return false;
    };
    out.status.success()
        && String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.split_whitespace().eq(["variant", "boolean", "false"]))
}

fn pcm_path(transport: &str) -> Option<String> {
    let (hci, tail) = transport
        .strip_prefix("/org/bluez/hci")?
        .split_once("/dev_")?;
    if hci.is_empty() || !hci.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (addr, _) = tail.split_once('/')?;
    let mac = super::super::normalize_mac(addr)?.replace(':', "_");
    Some(format!("/org/bluealsa/hci{hci}/dev_{mac}/a2dpsnk/source"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    fn link(path: &str, level: u8, playing: bool) -> Option<Link> {
        Link::from_remote(&Remote {
            transport_volume: Some((path.into(), level)),
            stream: playing,
            ..Default::default()
        })
    }

    #[test]
    fn connecting_resuming_and_switching_never_copy_the_initial_level() {
        for initial in 0..=127 {
            let mut s = Session::default();
            assert_eq!(s.plan(link("a", initial, true), true, 0), Hold);
            assert_eq!(s.plan(link("a", initial, true), true, 0), Hold);
            assert_eq!(s.plan(link("a", 0, false), true, 0), Hold);
            assert_eq!(s.plan(link("a", 127, true), true, 0), Hold);
            assert_eq!(s.plan(link("b", initial, true), true, 0), Hold);
            assert_eq!(s.plan(None, false, 0), Hold);
        }
    }

    #[test]
    fn a_manual_change_wins_over_a_simultaneous_remote_change_and_disconnect() {
        let mut s = Session::default();
        s.plan(link("a", 50, true), true, 0);
        assert_eq!(s.plan(link("a", 76, true), true, 0), Follow(39, 60));
        s.applied(30, 60);
        assert_eq!(s.plan(link("a", 127, true), true, 256 + 10), Hold);
        assert_eq!(s.plan(link("a", 127, true), true, 256 + 10), Hold);
        assert_eq!(s.plan(None, false, 256 + 10), Hold);
    }

    #[test]
    fn only_a_successful_unchanged_write_can_be_restored() {
        let mut s = Session::default();
        s.plan(link("a", 64, true), true, 0);
        s.applied(35, 40);
        s.applied(40, 50);
        assert_eq!(s.plan(None, true, 0), Hold);
        assert_eq!(s.plan(None, false, 0), Restore(35, 50));
        assert_eq!(s.plan(None, false, 0), Hold);
        s.applied(35, 40);
        s.applied(15, 20);
        assert_eq!(s.plan(None, false, 0), Restore(15, 20));
    }

    #[test]
    fn paused_local_step_is_sent_once_to_the_same_transport() {
        let mut s = Session::default();
        s.plan(link("a", 32, false), true, 0);
        assert_eq!(s.plan(link("a", 32, false), true, 256 + 50), Push(64));
        assert_eq!(s.plan(link("a", 64, false), true, 256 + 50), Hold);
        assert_eq!(s.plan(link("b", 64, false), true, 512 + 80), Hold);
    }

    #[test]
    fn software_volume_probe_is_bound_to_the_source_adapter_and_device() {
        assert_eq!(
            pcm_path("/org/bluez/hci2/dev_AA_BB_CC_DD_EE_FF/sep1/fd0").as_deref(),
            Some("/org/bluealsa/hci2/dev_AA_BB_CC_DD_EE_FF/a2dpsnk/source")
        );
        assert_eq!(pcm_path("/org/bluez/hci2/dev_bad/fd0"), None);
    }
}
