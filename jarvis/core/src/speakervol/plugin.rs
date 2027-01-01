//! Управление общей громкостью из Rust-плагина. Удалённая команда не отменяет
//! ночное ограничение, временный уровень объявления и плавный подъём будильника.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Get,
    Set(i64),
    Mute(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct State {
    pub percent: i64,
    pub muted: bool,
    pub ducked: bool,
    pub changed: bool,
}

type Listener = Box<dyn Fn(i64, bool) + Send + Sync>;
static LISTENER: OnceLock<Listener> = OnceLock::new();

pub(crate) fn set_listener(f: impl Fn(i64, bool) + Send + Sync + 'static) {
    let _ = LISTENER.set(Box::new(f));
}

pub(super) fn notify(percent: i64) {
    if let Some(listener) = LISTENER.get()
        && !is_alarm_vol_active()
        && !is_announce_vol_active()
    {
        listener(percent.clamp(0, 100), is_muted());
    }
}

pub(super) fn notify_mute() {
    if LISTENER.get().is_some()
        && let Some(percent) = speaker_percent()
    {
        notify(percent);
    }
}

const BUSY: &str = "Громкость занята. Запросите состояние ещё раз.";

// Сначала решаем, можно ли писать. Не считаем неудавшееся чтение нулевой громкостью.
fn change(
    request: Request,
    mut state: State,
    busy: bool,
    night: bool,
    whole: bool,
    set: impl FnOnce(i64) -> Result<i64, String>,
    mute: impl FnOnce(bool) -> Result<(), String>,
) -> Result<State, String> {
    if request == Request::Get {
        return Ok(state);
    }
    if busy || state.ducked {
        return Err(BUSY.into());
    }
    match request {
        Request::Set(percent) => {
            // Переиспользуем проверку направления после округления на шаг 5 или 10%.
            let current = state.percent;
            state.percent =
                checked_player_volume(percent, current, Some(current), whole, night, set)?
                    .ok_or("Недопустимая громкость")?;
            state.changed = state.percent != current;
        }
        Request::Mute(value) if value != state.muted => {
            if night && !value {
                return Err("Ночью включите звук на самой колонке".into());
            }
            mute(value)?;
            state.muted = value;
            state.changed = true;
        }
        _ => {}
    }
    Ok(state)
}

fn busy() -> bool {
    is_alarm_vol_active() || is_announce_vol_active() || VOL.lock().unwrap().busy
}

fn confirm(
    reply: Result<i64, String>,
    expected: State,
    busy: bool,
    muted: bool,
) -> Result<(), String> {
    let level = reply.map_err(|_| "Алиса не подтвердила громкость")?;
    if busy {
        return Err(BUSY.into());
    }
    if level * 10 != expected.percent || muted != expected.muted {
        return Err("Громкость уже изменилась. Запросите состояние ещё раз.".into());
    }
    Ok(())
}

pub(crate) fn apply(request: Request) -> Result<State, String> {
    let night = NIGHT_ACTIVE.get().is_some_and(|night| night());
    let limited = night && !NIGHT_VOLUME.lock().unwrap().dismissed;
    let write = VOLUME_WRITE.try_lock().map_err(|_| BUSY)?;
    let state = State {
        percent: speaker_percent().ok_or("Не удалось прочитать громкость")?,
        muted: is_muted(),
        ducked: DUCK.lock().unwrap().is_some(),
        changed: false,
    };
    let whole = matches!(request, Request::Set(_)) && is_alice_available();
    let mut pending = None;
    let result = change(
        request,
        state,
        busy(),
        limited,
        whole,
        |pct| {
            if whole && !mini1_direct_active() {
                pending = Some(request_alice_volume(pct / 10, true)?);
                return Ok(pct);
            }
            apply_volume_percent_locked(pct, whole)
                .map_err(|_| "Не удалось изменить громкость".into())
        },
        |value| apply_mute(value).map_err(|_| "Не удалось переключить звук".into()),
    )?;
    drop(write);
    // Не удерживаем микшер в ожидании Алисы. За это время человек может
    // выбрать другой уровень, его нельзя приписать команде плагина.
    if let Some(rx) = pending {
        let reply = rx
            .recv_timeout(Duration::from_secs(7))
            .map_err(|_| "Нет ответа от Алисы")?;
        // Будильник мог запросить ровно тот же уровень. Не выдаём его
        // подтверждение за ответ пульту и не рассылаем его другим колонкам.
        let _write = VOLUME_WRITE.try_lock().map_err(|_| BUSY)?;
        let interrupted = busy() || DUCK.lock().unwrap().is_some();
        confirm(reply, result, interrupted, is_muted())?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(percent: i64) -> State {
        State {
            percent,
            muted: false,
            ducked: false,
            changed: false,
        }
    }

    #[test]
    fn alice_must_confirm_the_requested_level() {
        assert!(confirm(Ok(3), state(30), false, false).is_ok());
        assert!(confirm(Ok(2), state(30), false, false).is_err());
        assert_eq!(
            confirm(Err("details".into()), state(30), false, false).unwrap_err(),
            "Алиса не подтвердила громкость"
        );
    }

    #[test]
    fn matching_alice_reply_after_an_interruption_is_not_a_plugin_change() {
        for muted in [false, true] {
            let expected = State { muted, ..state(60) };
            assert!(confirm(Ok(6), expected, false, muted).is_ok());
            assert_eq!(confirm(Ok(6), expected, true, muted).unwrap_err(), BUSY);
            assert!(confirm(Ok(6), expected, false, !muted).is_err());
        }
    }

    #[test]
    fn temporary_volume_and_ducking_reject_writes_but_allow_reads() {
        for (busy, ducked) in [(true, false), (false, true)] {
            let before = State {
                ducked,
                ..state(30)
            };
            let run = |op| {
                change(
                    op,
                    before,
                    busy,
                    false,
                    false,
                    |_| panic!("volume"),
                    |_| panic!("mute"),
                )
            };
            assert_eq!(run(Request::Get).unwrap(), before);
            assert!(run(Request::Set(70)).is_err());
            assert!(run(Request::Mute(true)).is_err());
        }
    }

    #[test]
    fn night_never_raises_either_scale_or_unmutes() {
        for whole in [false, true] {
            for current in (0..=100).step_by(5) {
                for pct in 0..=100 {
                    let after = change(
                        Request::Set(pct),
                        state(current),
                        false,
                        true,
                        whole,
                        |target| {
                            assert!(target < current && pct < current);
                            Ok(target)
                        },
                        |_| panic!("mute"),
                    )
                    .unwrap();
                    assert!(after.percent <= current);
                    assert_eq!(after.changed, after.percent < current);
                }
            }
        }
        let muted = State {
            muted: true,
            ..state(50)
        };
        let run = |night| {
            change(
                Request::Mute(false),
                muted,
                false,
                night,
                false,
                |_| panic!(),
                |_| Ok(()),
            )
        };
        assert!(run(true).is_err());
        assert!(!run(false).unwrap().muted);
    }

    #[test]
    fn unchanged_levels_and_failed_writes_do_not_report_successful_changes() {
        for (whole, expected) in [(false, 35), (true, 40)] {
            let run = |pct| {
                change(
                    Request::Set(pct),
                    state(15),
                    false,
                    false,
                    whole,
                    |target| {
                        assert_eq!(target, expected);
                        Ok(target)
                    },
                    |_| panic!(),
                )
            };
            assert_eq!(run(15).unwrap(), state(15));
            // На шкале с шагом 5% запрос 14% остаётся на 15%.
            // На шкале с шагом 10% это реальное уменьшение до 10%.
            let lower = change(
                Request::Set(14),
                state(15),
                false,
                false,
                whole,
                |target| {
                    assert!(whole);
                    assert_eq!(target, 10);
                    Ok(target)
                },
                |_| panic!(),
            )
            .unwrap();
            assert_eq!(lower.percent, if whole { 10 } else { 15 });
            assert_eq!(lower.changed, whole);
            assert_eq!(
                run(36).unwrap(),
                State {
                    changed: true,
                    ..state(expected)
                }
            );
        }
        assert!(
            change(
                Request::Set(90),
                state(15),
                false,
                false,
                false,
                |_| Err("busy".into()),
                |_| panic!()
            )
            .is_err()
        );
        assert!(
            change(
                Request::Mute(true),
                state(15),
                false,
                false,
                false,
                |_| panic!(),
                |_| Err("busy".into())
            )
            .is_err()
        );
    }
}
