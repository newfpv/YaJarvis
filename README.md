<p align="center">
  <a href="https://docs.neewfpv.com/yajarvis/">
    <img src="docs/readme/hero.png" alt="YaJarvis — живой ИИ, музыка без Алисы и умный дом прямо в Яндекс Станции" width="100%">
  </a>
</p>

<p align="center">
  <a href="https://docs.neewfpv.com/yajarvis/"><img src="docs/readme/btn-wiki.png" height="44" alt="Открыть Вики"></a>&nbsp;&nbsp;
  <a href="https://github.com/newfpv/YaJarvis/releases/latest/download/JarvisSetup-windows-amd64.exe"><img src="docs/readme/btn-download.png" height="44" alt="Скачать JarvisSetup.exe"></a>&nbsp;&nbsp;
  <a href="https://t.me/+xAN2r1SymYY5NTli"><img src="docs/readme/btn-tg-channel.png" height="44" alt="Telegram-канал"></a>&nbsp;&nbsp;
  <a href="https://t.me/+G8Ob8LbysApmZDdi"><img src="docs/readme/btn-tg-chat.png" height="44" alt="Поддержка 24/7"></a>
</p>

<p align="center">
  <a href="https://github.com/newfpv/YaJarvis/releases/latest"><img src="https://img.shields.io/github/v/release/newfpv/YaJarvis?style=flat-square&amp;label=release&amp;color=23232e&amp;labelColor=14141b" alt="Последний релиз"></a>
  <a href="https://github.com/newfpv/YaJarvis/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/newfpv/YaJarvis/release.yml?style=flat-square&amp;label=build&amp;color=23232e&amp;labelColor=14141b" alt="Сборка релиза"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-23232e?style=flat-square&amp;labelColor=14141b" alt="Лицензия MIT"></a>
  <a href="#stats"><img src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fnewfpv%2FYaJarvis%2Fstats-data%2Fbadge.json&amp;style=flat-square&amp;color=23232e&amp;labelColor=14141b" alt="Колонок с Джарвисом"></a>
</p>

<br>

<p align="center">
  <a href="https://docs.neewfpv.com/yajarvis/">
    <img src="docs/readme/bento.png" alt="Возможности YaJarvis: живой разговор, 0 ₽ старт, режим без Алисы, умный дом за 0.2 с, своё слово активации, точечный VPN и 13+ плагинов" width="100%">
  </a>
</p>

<br>

<p align="center">
  <a href="https://github.com/newfpv/YaJarvis/releases/latest/download/JarvisSetup-windows-amd64.exe">
    <img src="docs/readme/install.png" alt="Установка YaJarvis по Wi-Fi за 5 минут через JarvisSetup.exe" width="100%">
  </a>
</p>

<p align="center">
  <a href="https://github.com/newfpv/YaJarvis/releases/latest/download/JarvisSetup-windows-amd64.exe"><img src="docs/readme/btn-install-win.png" height="40" alt="JarvisSetup.exe (Windows)"></a>&nbsp;
  <a href="https://github.com/newfpv/YaJarvis/releases/latest"><img src="docs/readme/btn-install-unix.png" height="40" alt="macOS / Linux"></a>&nbsp;
  <a href="https://hackalice.me/"><img src="docs/readme/btn-install-root.png" height="40" alt="Получить root (hackalice.me)"></a>&nbsp;
  <a href="https://docs.neewfpv.com/yajarvis/start/quickstart/"><img src="docs/readme/btn-install-guide.png" height="40" alt="Быстрый старт"></a>
</p>

<details>
<summary><sub>Или установить одной командой в терминале (PowerShell / macOS / Linux)</sub></summary>

```powershell
# Windows (PowerShell)
irm https://github.com/newfpv/YaJarvis/releases/latest/download/install.ps1 | iex
```

```sh
# macOS и Linux
curl -fsSL https://github.com/newfpv/YaJarvis/releases/latest/download/install.sh | sh
```

</details>

<details>
<summary><b>Яндекс Станция 1 (Android): что поддерживается и как это работает</b></summary>

<br>

Станция 1 (tulip) работает на Android 6, а не на Linux, как остальные модели. Для неё есть отдельная сборка `android-arm64`: Джарвис ставится рядом со штатной Алисой, у колонки два слова активации. Установка идёт из JarvisSetup по SSH с ключом (root-доступ и SSH на колонке нужны заранее), ADB не используется, **в `/system` ничего не пишется**.

- **Хук микрофона:** bind-монтирование небольшой обёртки поверх `/system/vendor/quasar/maind`, она подгружает `vqe_tap.so` в голосовой процесс Алисы. Настоящий `maind` лежит копией в `/data/opt/jarvisd/real`.
- **Рабочий каталог в памяти:** `/dev/jarvisd` вместо `/tmp`, которого на Android нет.
- **Автозапуск:** одна строка в `/data/dropbear/start.sh` (его вызывает `rc.local` до старта Алисы), она запускает `jarvisd.sh boot` и заново делает монтирования при каждой загрузке.
- **Звук:** помощник на OpenSL ES, он смешивается со звуком Алисы и подчиняется её громкости.
- **Откат:** `jarvisd.sh uninstall` или перезагрузка колонки, она снимает все монтирования.
- **Ограничения:** нет режима «без Алисы» и «команд без активации» (`spotcmd`), `jarvis-vqe` и `jarvis-bio` не используются, у колонки всего 1 ГБ ОЗУ.

Подробности, откат и сборка: [docs/android-station1.md](docs/android-station1.md).

</details>

<br>

<p align="center">
  <img src="docs/readme/showcase.png" alt="Веб-панель YaJarvis внутри колонки: подключения, ассистенты и живая телеметрия" width="100%">
</p>

<br>

<p align="center">
  <a id="stats"></a>
  <img src="https://raw.githubusercontent.com/newfpv/YaJarvis/stats-data/stats.svg" alt="Счётчик установок YaJarvis: колонки по моделям и версиям" width="100%">
</p>

<details>
<summary><sub>Как работает счётчик и как его отключить</sub></summary>

<sub>При первом запуске и смене версии колонка один раз запрашивает пустой файл из служебного релиза <a href="https://github.com/newfpv/YaJarvis/releases/tag/stats">stats</a>, передавая только модель Станции и версию YaJarvis — без IP-адресов, ключей и идентификаторов. Отключается в панели в один клик: <strong>Безопасность → Счётчик установок</strong>.</sub>

</details>

<br>

<p align="center">
  <a href="https://docs.neewfpv.com/yajarvis/">
    <img src="docs/readme/cta.png" alt="Документация и поддержка 24/7 — всё остальное на новой Вики docs.neewfpv.com/yajarvis" width="100%">
  </a>
</p>

<p align="center">
  <a href="https://docs.neewfpv.com/yajarvis/"><img src="docs/readme/btn-wiki.png" height="44" alt="Открыть Вики"></a>&nbsp;&nbsp;
  <a href="https://t.me/+xAN2r1SymYY5NTli"><img src="docs/readme/btn-tg-channel.png" height="44" alt="Telegram-канал"></a>&nbsp;&nbsp;
  <a href="https://t.me/+G8Ob8LbysApmZDdi"><img src="docs/readme/btn-tg-chat.png" height="44" alt="Поддержка 24/7"></a>&nbsp;&nbsp;
  <a href="https://github.com/newfpv/YaJarvis/issues"><img src="docs/readme/btn-issues.png" height="44" alt="GitHub Issues"></a>
</p>

<br>

---

<p align="center">
  <a href="https://github.com/i7d3v3l0p3r" title="i7d3v3l0p3r"><img src="https://github.com/i7d3v3l0p3r.png?size=64" width="28" alt="i7d3v3l0p3r"></a>&nbsp;
  <a href="https://github.com/dimap" title="dimap"><img src="https://github.com/dimap.png?size=64" width="28" alt="dimap"></a>&nbsp;
  <a href="https://github.com/Marker284" title="Marker284"><img src="https://github.com/Marker284.png?size=64" width="28" alt="Marker284"></a>&nbsp;
  <a href="https://github.com/rison1337" title="rison1337"><img src="https://github.com/rison1337.png?size=64" width="28" alt="rison1337"></a>&nbsp;
  <a href="https://github.com/amirilivice" title="amirilivice"><img src="https://github.com/amirilivice.png?size=64" width="28" alt="amirilivice"></a>&nbsp;
  <a href="https://github.com/tangenx" title="tangenx"><img src="https://github.com/tangenx.png?size=64" width="28" alt="tangenx"></a>&nbsp;
  <a href="https://github.com/Morvex885" title="Morvex885"><img src="https://github.com/Morvex885.png?size=64" width="28" alt="Morvex885"></a>&nbsp;
  <a href="https://github.com/nyakokitsu" title="nyakokitsu"><img src="https://github.com/nyakokitsu.png?size=64" width="28" alt="nyakokitsu"></a>&nbsp;
  <a href="https://github.com/dscripka" title="dscripka"><img src="https://github.com/dscripka.png?size=64" width="28" alt="dscripka"></a>
</p>

<p align="center">
  <sub>
    <a href="CREDITS.md">Авторы и благодарности</a> · <a href="THIRD_PARTY.md">THIRD_PARTY</a> · <a href="LICENSES">LICENSES</a> · <a href="LICENSE">MIT License</a> · <a href="AGENTS.md">AGENTS.md</a> · <a href="https://docs.neewfpv.com/llms.txt">llms.txt</a><br>
    Независимый open-source проект сообщества · не является официальным продуктом Яндекса и AI-провайдеров
  </sub>
</p>
