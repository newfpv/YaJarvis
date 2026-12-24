# YaJarvis — нативная адаптация для Яндекс Станции Макс (Android 9, `yandexstation_2`)

Нативная C/Rust-адаптация `YaJarvis` (`jarvisd` + вспомогательные утилиты без Java/APK-обёртки) для рутованной **Яндекс Станции Макс** (`yandexstation_2`, Android 9 ARM64). Поддерживает как работу **рядом со штатной Алисой**, так и **автономный режим без Алисы (`no-alice`)** напрямую через `libtinyalsa.so`, `libyandex_vqe.so` и `libaaudio.so`.

## Компоненты в `android/`

- `vqe_bridge.c` → `vqe-bridge`: нативный клиент к локальному Quasar (`yio_audio` `127.0.0.1:9850` / `audiod` `127.0.0.1:9876`) для режима со штатной Алисой. Подписывается на очищенный поток `vqe` (`IOAudioChannelsData`, 16 кГц mono `s16le`) и шлёт чанки по 320 байт (10 мс) в `AF_UNIX` `SOCK_DGRAM` `/data/local/tmp/jarvisd/mic.sock`.
- `jarvis_vqe_android.c` → `jarvis-vqe-android`: автономный VQE-демон для режима **без Алисы** (`no-alice`):
  - захватывает 8-канальный PDM `pcmC0D1c` (48 кГц) через `/system/lib64/libtinyalsa.so`;
  - фильтрует и децимирует 48 → 16 кГц 21-tap Blackman-sinc FIR-фильтром;
  - переставляет каналы микрофонной матрицы Станции Макс по штатной карте `{3, 4, 5, 0, 1, 2, 6}` (внешнее кольцо + центральный омни-микрофон);
  - прогоняет через штатную `libyandex_vqe.so` (пресет `yandexstation_2_rev1`, 2-аргументный `YandexVqeC_Create` прошивки 2020/Quasar, выход `channelType=6` `vqe_0`), пропуская стартовый PDM-щелчок (4 чанка) и отдавая ровные 160-сэмпловые пакеты (320 байт) в `mic.sock`;
  - держит референс AEC (`spk_f32`) нулевым, так как на прошивке Android 9 микшер `Loopback datain source` по умолчанию выставлен в `PDMIN`;
  - управляется по `vqe.ctl` (JSON и текстовые команды `VOL`/`ASR`/`MUTE`/`STATUS`), поддерживает `--selftest` и `--diag`.
- `aaudio_sink.c` → `aaudio-sink`: лёгкий вывод звука (`s16le` из `stdin`) через `libaaudio.so` (лениво открывает поток на первом кадре и закрывает на `EOF`).
- `mini1-pcm`: обёртка вывода голоса для `jarvis/core/src/audio.rs` (`./aaudio-sink --rate <rate> --channels 1`).
- `jarvisd-android.sh`: скрипт запуска/остановки (`start|stop|restart|status`) с `ANDROID_ROOT=/system`, `ANDROID_DATA=/data`, однократным созданием `settings.json` с `standalone_no_alice` и `native_timers` при первом старте с `no-alice` (не перезаписывает настройки панели при следующих запусках) и опциональным `JARVIS_DNS_PORT` (редирект `127.0.0.1:53` для статического `musl`-бинарника на Android без `/etc/resolv.conf`).
- `build.sh`: сборка `vqe-bridge-arm64`, `jarvis-vqe-android-arm64` и `aaudio-sink-arm64` через Android NDK (API 28, AArch64).

## Изменения в ядре (`jarvis/core/src/`)

- `speakervol.rs`: поддержка системной громкости Android 9 (чтение диапазона `min..max` и пересчёт в проценты, быстрый путь через `/system/bin/dumpsys audio` с fallback на `/system/bin/media volume --stream 3 --get`, кеш на 5 с и запись через `/system/bin/media volume --stream 3 --set`).
- `vqe_ctl.rs`: fallback пути сокета управления на `/data/local/tmp/jarvisd/vqe.ctl` и создание `.ctl-reply-*.sock` рядом с сокетом.
- `led.rs`: естественная числовая сортировка `/sys/class/leds/*` (`led1`, `led2`, ..., `led10`).

## Сборка и установка

1. Собрать нативные Android-утилиты (потребуется Android NDK, переменная `ANDROID_NDK_HOME` или `NDK_CLANG`):
   ```sh
   sh android/build.sh
   ```
2. Собрать статический `jarvisd` под `aarch64-unknown-linux-musl` (`jarvisd-arm64`) или взять из релизов `YaJarvis`.
3. Разложить на колонке в `/data/opt/jarvisd/` (`chmod 0755`):
   - `jarvisd`
   - `aaudio-sink` (`android/aaudio-sink-arm64`) и `mini1-pcm`
   - `vqe-bridge` (`android/vqe-bridge-arm64`) и/или `jarvis-vqe-android` (`android/jarvis-vqe-android-arm64`)
   - `jarvisd-android.sh`
   - модели активации (`wake.bin`, `oww.bin`, `wake_oww.bin`)
   - (для автономного режима без Алисы) пустой файл-маркер `touch /data/opt/jarvisd/no-alice`
4. Запустить:
   ```sh
   /system/bin/sh /data/opt/jarvisd/jarvisd-android.sh start
   ```
   Веб-панель слушает порт `:8081` (если порт `:8080` занят штатным `maind`).
