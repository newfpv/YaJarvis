"""Offline panel smoke tests with synthetic data, no speaker or server required.

Build the panel first with npm run build:panel. Requires Python Playwright and
Chromium (python -m playwright install chromium) or pass --channel chrome.
"""

import os
import argparse
import base64
import json
import re
from pathlib import Path
from urllib.parse import parse_qs, urlparse

from playwright.sync_api import expect, sync_playwright


PANEL = Path(__file__).resolve().parents[1] / "build/ui/panel"
ORIGIN = "http://panel.test"
MIME = {".js": "text/javascript", ".css": "text/css", ".html": "text/html",
        ".woff2": "font/woff2", ".svg": "image/svg+xml"}


ARCHIVE = "a" * 64
CONSENT = dict(
    archive=ARCHIVE, official=False, source="file", update_from="", size=48_200,
    integrity=dict(status="sha256sums", detail="Контрольная сумма совпала с SHA256SUMS", sha256=ARCHIVE),
    plugin=dict(id="weather", name="Погода у дачи", version="1.2.0", author="Сосед"),
    access=[
        dict(id="plugins", level="danger", title="Другие плагины", detail="Может вызывать их функции: например, включать свет или музыку"),
        dict(id="network", level="warn", title="Интернет", detail="Обменивается данными только с этими адресами",
             values=["api.open-meteo.com", "192.168.0.0/16"]),
        dict(id="tools", level="info", title="Новые умения ассистента", detail="Ассистент сможет вызывать функции плагина"),
    ],
    found=[dict(id="undeclared.udp", level="warn", title="Устройства в домашней сети",
                detail="Есть в коде, но автор об этом не сообщил. Без разрешения не сработает")],
)


class Fixture:
    def __init__(self):
        profile = dict(id="demo", name="Джарвис", engine="gemini", volume=60,
                       color=2, led={}, voice="Puck", wake_words=[])
        self.settings = dict(onboarded=True, wake_enabled=True, led={"enabled": True},
                             modes={"clock": True, "brightness": 50}, city="Минск",
                             timezone="Europe/Minsk", native_timers=True, wake_training=True, night={})
        self.settings.update(sound=dict(bands=[0]*9, presets=[], voice=[0]*3, bluetooth=True),
                             eq_presets=[["Ровно", [0]*9], ["Рок", [4, 3, 1, -1, -1, 1, 2, 3, 3]]])
        state = dict(
            version="demo", profiles=[profile, dict(profile,id="second",name="Атлас")], active="demo", settings=self.settings,
            speaker=dict(model="Яндекс Станция Миди", model_id="midi", volume=5, volume_pct=55, mic=True,
                         leds=True, display_animation=True, wake_model=True, music_lighting=True, led_patterns={}),
            standalone=dict(rnnt_available=True),
            plugins=dict(enabled=["yandex-music", "youtube", "gemini"]),
            youtube=dict(plugin=True, set=True), keys=dict(gemini=True), vless={},
            chatgpt={}, rooms=[], backend_models=[], live_models=[], tts_plugins=[],
            stt_plugins=[], llm_plugins=[], gemini_model_info=[], memory={}, prompts=[],
            sys={}, usage={}, training={}, services={},
            https=dict(active=False, only=False, fingerprint="AA:BB:CC:DD", valid_until="2028-12-29", sans=["192.168.1.10", "yajarvis.local"]),
            security=[dict(id="adb", title="ADB", hint="Отладка по сети: прошивка и восстановление колонки.", open=True, managed=True), dict(id="ssh", title="SSH", hint="Терминал колонки для диагностики.", open=False, managed=True)],
        )
        state["sys"] = dict(temp_c=58, mem_total_mb=471, mem_avail_mb=306, disk_total_mb=1463, disk_free_mb=1277, wifi_dbm=-42)
        self.older_turns = []
        self.group = dict(mode="off")
        self.posts = []
        self.timer_changes = []
        self.volume_changes = []
        track = dict(Title="Слишком длинное название для телефона " * 4,
                     Author="Очень длинное имя исполнителя " * 4, ID="123456", Duration=235)
        source = "yandex-music"
        self.music = dict(
            source=source, source_name="Яндекс Музыка", track=track,
            sources=[dict(id=source, name="Яндекс Музыка"), dict(id="youtube", name="YouTube")],
            playing=True, paused=False, dur=235, pos=32, radio=False, repeat=False, queue=2,
            can_like=True, liked_ids=[], history=[dict(track, ID="456", source=source)],
            next=[dict(track, ID=str(i)) for i in range(1, 5)],
        )
        self.routes = {
            "/api/state": state, "/api/music": self.music,
            "/api/journal": dict(mic=True, items=[], sys=state["sys"], active="demo", volume=5, volume_pct=55),
            "/api/stats": dict(points=[dict(t=i, temp=55+i, cpu=35+i, me=4+i, me_mem_pct=5,
                                            wifi=-40-i, mem=145+i, disk=1280-i) for i in range(4)]),
            "/api/plugins": dict(free_mb=812, installed=[dict(id=k, name=n, enabled=True, official=True, running=True,
                version="1", kind="lua", size=48000, icon=i, description=d,
                settings=[
                    dict(key="city", label="Город", type="text", hint="Для прогноза по умолчанию"),
                    dict(
                        key="devices",
                        label="Устройства",
                        type="table",
                        reorder=True,
                        add_label="Добавить устройство",
                        item_label="Устройство",
                        columns=[dict(key="name", label="Название"), dict(key="host", label="Адрес")],
                        fields=[
                            dict(key="name", label="Название", type="text", section="Подключение"),
                            dict(key="host", label="Адрес", type="text", section="Подключение"),
                            dict(
                                key="steps",
                                label="Команды",
                                type="sequence",
                                section="Команды",
                                fields=[dict(key="cmd", label="Действие", type="text")],
                            ),
                        ],
                    ),
                ] if k == "weather" else [],
                values=dict(
                    city="Москва",
                    devices=[dict(id="tv-1", name="Гостиная", host="192.168.1.10", steps=[dict(cmd="home")])],
                ) if k == "weather" else {})
                for k,n,i,d in [("weather","Погода","sun","Прогноз и погода сейчас"),("yandex-music","Яндекс Музыка","music","Треки, Моя волна и плейлисты"),
                    ("training","Обучение слова","mic","Своя фраза активации и дообучение")]]),
            "/api/plugins/catalog": dict(items=[
                dict(id=k, repo="newfpv/YaJarvis" if o else "someone/tasks",
                     source=f"newfpv/yajarvis-plugin-{k}" if o else "", name=n, description=d,
                     category=c, official=o, stars=s, updated=u, author="newfpv" if o else "someone", version="1")
                for k,n,d,c,o,s,u in [
                    ("weather","Погода","Прогноз и погода сейчас","info",True,40,"2026-12-01"),
                    ("yandex-music","Яндекс Музыка","Треки, Моя волна и плейлисты","media",True,90,"2026-12-10"),
                    ("youtube","YouTube","Музыка и видео голосом","media",True,70,"2026-11-20"),
                    ("vpn","VPN","Свой VPN только для Джарвиса","system",True,55,"2026-12-12"),
                    ("todo","Список дел","Дела и напоминания голосом","productivity",False,12,"2026-10-02"),
                ]]),
            "/api/leds/lamp": dict(available=True, lamps=["night", "lava", "candle"], light_sensor=True, ambient=dict(lux=0, percent=0)),
            "/api/leds/preview": dict(ok=True),
            "/api/logs/hardware": dict(
                version="demo", model="midi", arch="arm64", uptime_s=42,
                no_alice=False, no_alice_marker=False, alice_running=True,
                mic=dict(online=True, muted=False, external=False, gain_db=0, boost_db=0, levels_dbfs=[]),
                vqe=dict(fallback_raw=False, preset="native", muted=False),
                lights=dict(hardware=dict(mini1=False)),
                volume=dict(backend="amixer", hardware=dict(mini1=False)),
            ),
            "/api/train/wake/profiles":dict(profiles=[dict(id="",phrase="Джарвис")],selected=""),
            "/api/train/wake/diagnostics":dict(music=2,reply=3,peaks=[],base=4),
            "/api/bluetooth": dict(powered=False, supported=True, name="Midi"),
            "/api/speaker/house":dict(name="Миди", linked=True, audio=dict(mode="off"), peers=[dict(id="mini", name="Маша", online=True)]),
            "/api/speaker/room": dict(eq=[0, -3, 0, 0, 0]),
            "/api/speaker/group": self.group, "/api/speaker/volume": dict(percent=65, volume=7),
            "/api/music/search": dict(items=[dict(track, ID="999", kind="playlist")]),
            "/api/music/suggest": dict(suggestions=["тест один", "тест два"]),
            "/api/music/library": dict(playlists=[dict(track, ID="1:23", Count="25")]),
            "/api/music/playlist/liked": dict(tracks=[track]),
            "/api/youtube/library": dict(liked=[], playlists=[]),
            "/api/gemini/agents": dict(agents=[dict(id="deep-research-pro-preview-12-2025", name="Deep Research", description="Глубокое исследование с поиском и отчётом")]),
            "/api/timers": dict(items=[], now=100, today="2026-12-14", next_hour="2026-12-14T11:00"),
            "/api/console/session": dict(id="demo-term", shell="/bin/sh", cwd="/data/opt/jarvisd", host="Yandex-Station-Midi"),
            "/api/console/input": dict(ok=True),
            "/api/console/resize": dict(ok=True),
            "/api/console/close": dict(ok=True),
            "/api/panel/themes": dict(active="default", revision=1, overrides={}, themes=[
                dict(id="default", name="Стандартная", description="Стандартная тёмная тема панели YaJarvis.", scheme="dark", builtin=True, vars={}),
                dict(id="light", name="Светлая", description="Светлая панель.", scheme="light", builtin=True, vars={}),
                dict(id="oled", name="AMOLED", description="Чистый чёрный фон.", scheme="dark", builtin=True, vars={}),
                dict(id="emerald", name="Изумруд", description="Тёмно-зелёная панель.", scheme="dark", builtin=True, vars={}),
            ]),
            "/api/panel/themes/catalog": dict(scope="official", items=[], error=""),
            "/api/panel/fonts": dict(active="", fonts=[], theme=dict(name="Стандартная", font="")),
            "/api/panel/icons": dict(active="", packs=[], theme=dict(name="Стандартная", icon_pack="")),
            "/api/panel/widgets": dict(home=dict(columns=0, widgets=[], mobile_widgets=[]), plugin_widgets=[]),
            "/api/memory": dict(
                memory=dict(profile="", chronicle=[], archive=0, summary=""),
                settings=dict(off=False, provider="openai", active="", active_model="", candidates=["gemini"],
                              has=dict(chatgpt=False, gemini=True, openai=False), models=dict(gemini=["gemini-3.8-flash"])),
                context=dict(),
            ),
        }
        state["panel"] = dict(theme=dict(active="default", revision=1, overrides={}), home=dict(columns=0, widgets=[], mobile_widgets=[]))
        self.home_puts = []

        ids = ["spotter_start", "spotter_cancel", "volume_up", "volume_down", "on", "off", "error", "notification",
               "timer", "bluetooth_on", "bluetooth_off"]
        labels = ["Активация", "Отмена разговора", "Громче", "Тише", "Включение", "Выключение", "Ошибка",
                  "Уведомление", "Таймер", "Подключение Bluetooth", "Отключение Bluetooth"]
        self.routes["/api/sounds"] = dict(max_bytes=524288, sounds=[
            dict(id=key, name=name, custom=False, max_ms=1400 if key == "spotter_start" else 1000 if key.startswith("volume_") else 5000)
            for key, name in zip(ids, labels)
        ])
        self.sound_ops = []

    def intercept(self, route):
        req = route.request
        url = urlparse(req.url)
        if url.hostname != "panel.test":
            return route.abort()
        path = url.path
        if not path.startswith("/api/"):
            file = (PANEL / path.lstrip("/")).resolve()
            if not file.is_relative_to(PANEL) or not file.is_file():
                file = PANEL / "index.html"
            return route.fulfill(path=file, content_type=MIME.get(file.suffix, "application/octet-stream"))
        if path.startswith("/api/sounds/"):
            assert req.headers["x-jarvis"] == "1"
            catalog = self.routes["/api/sounds"]
            item = next(s for s in catalog["sounds"] if s["id"] == path.split("/")[3])
            self.sound_ops.append((req.method, path))
            if req.method == "PUT":
                assert req.post_data_buffer and req.headers["content-type"] == "application/octet-stream"
                item.update(custom=True, format="mp3")
            elif req.method == "DELETE":
                item.update(custom=False)
            else:
                assert req.method == "POST" and path.endswith("/play")
                return route.fulfill(json=dict(ok=True))
            return route.fulfill(json=catalog)
        if path == "/api/journal" and "before" in parse_qs(url.query):
            cursor = int(parse_qs(url.query)["before"][0])
            older = [t for t in self.older_turns if t["id"] < cursor]
            return route.fulfill(json=dict(items=older[:50], has_more=len(older)>50))
        if path == "/api/panel/theme.css":
            return route.fulfill(body="html:root { color-scheme: dark; }", content_type="text/css; charset=utf-8")
        if path.startswith("/api/panel/themes/") and req.method == "DELETE":
            themes = self.routes["/api/panel/themes"]
            gone = path.rsplit("/", 1)[1]
            themes["themes"] = [t for t in themes["themes"] if t["id"] != gone or t["builtin"]]
            if themes["active"] == gone:
                themes["active"] = "default"
            return route.fulfill(json=dict(ok=True, revision=2))
        if path == "/api/panel/home" and req.method == "PUT":
            body = req.post_data_json or {}
            self.home_puts.append(body)
            home = self.routes["/api/state"]["panel"]["home"]
            home.update(body)
            return route.fulfill(json=dict(ok=True, home=home))
        if path == "/api/bluetooth" and req.method == "POST":
            action = req.post_data_json["action"]
            if action == "connect":
                assert req.post_data_json["mac"] == self.routes[path]["active_mac"]
                self.routes[path].update(active_profile="A2DP")
            elif action in ("pair", "off"):
                on = action == "pair"
                self.routes[path].update(powered=on, discoverable=on, pairable=on)
            else:
                raise AssertionError(action)
            return route.fulfill(json=dict(ok=True, status=self.routes[path]))
        if path == "/api/plugins/upload" and req.method == "POST":
            if "approved=" + ARCHIVE not in url.query:
                return route.fulfill(json=dict(ok=True, changed=False, consent=CONSENT))
            return route.fulfill(json=dict(
                ok=True,
                plugin=dict(id="weather", name="Погода", version="1", kind="lua", source="file", official=False),
            ))
        if path == "/api/onboarded" and req.method == "POST":
            self.settings["onboarded"] = True
            return route.fulfill(json=dict(ok=True))
        if path == "/api/test/net" and req.method == "POST":
            return route.fulfill(json=dict(gemini=dict(ok=True, ms=42)))
        if path == "/api/console/stream":
            banner = base64.b64encode(b"root@Yandex-Station-Midi:/data/opt/jarvisd# \r\n").decode("ascii")
            return route.fulfill(
                status=200,
                content_type="text/event-stream; charset=utf-8",
                body=f": open\n\nevent: data\ndata: {banner}\n\n",
            )
        if path == "/api/active" and req.method == "POST":
            self.routes["/api/state"]["active"] = self.routes["/api/journal"]["active"] = req.post_data_json["id"]
        if path.startswith("/api/timers") and req.method in {"POST", "PUT", "DELETE"}:
            body = req.post_data_json if req.post_data else {}
            self.timer_changes.append((req.method, path, body))
            items = self.routes["/api/timers"]["items"]
            if path == "/api/timers" and req.method == "POST":
                items.append(dict(body, enabled=True, id=body["kind"], remaining_s=body.get("seconds", 3600)))
            if path == "/api/timers/reminder":
                if req.method == "DELETE":
                    items[:] = [i for i in items if i["kind"] != "reminder"]
                elif req.method == "PUT":
                    next(i for i in items if i["kind"] == "reminder").update(body)
            if path == "/api/timers/timer":
                if req.method == "DELETE":
                    items[:] = [i for i in items if i["kind"] != "timer"]
                elif req.method == "PUT":
                    next(i for i in items if i["kind"] == "timer")["paused"] = body["action"] == "pause"
            if path == "/api/timers/alarm":
                if req.method == "DELETE":
                    items[:] = [i for i in items if i["kind"] != "alarm"]
                elif req.method == "PUT":
                    next(i for i in items if i["kind"] == "alarm").update(body)
        if req.method == "PUT" and path == "/api/settings":
            patch = req.post_data_json
            if "sound" in patch:
                patch["sound"] = {**self.settings["sound"], **patch["sound"]}
            self.settings.update(patch)
        if req.method == "POST":
            self.posts.append(path)
            if path.startswith("/api/plugins/") and path.endswith("/settings"):
                plugin_id = path[len("/api/plugins/"):-len("/settings")]
                plugin = next(p for p in self.routes["/api/plugins"]["installed"] if p["id"] == plugin_id)
                plugin["values"].update(req.post_data_json)
                return route.fulfill(json=dict(ok=True))
            if path == "/api/speaker/house" and req.post_data_json["op"] == "note_voice":
                self.routes[path]["note_voice"] = req.post_data_json["text"]
                return route.fulfill(json=self.routes[path])
            if path == "/api/speaker/volume":
                pct = req.post_data_json["percent"]
                self.volume_changes.append(pct)
                self.routes["/api/journal"]["volume_pct"] = pct
                return route.fulfill(json=dict(percent=pct,volume=round(pct/10)))
            if path == "/api/speaker/group":
                msg = req.post_data_json
                mode = msg["mode"]
                if mode == "lead":
                    self.group.update(mode=mode, side=msg["side"], peers=0, delay=0)
                elif mode == "off":
                    self.group.clear()
                    self.group.update(mode=mode)
                elif mode == "delay":
                    self.group.update(delay=msg["delay"])
                elif mode == "invite":
                    return route.fulfill(json=dict(self.group, code="0" * 32))
                elif mode == "follow":
                    if msg["invite"] != "192.168.10.2/" + "0" * 32:
                        return route.fulfill(status=400, json={"error": "Код не совпадает"})
                    self.group.update(mode=mode, host="192.168.10.2", peers=1, receiving=True)
        return route.fulfill(json=self.routes.get(path, {}))


def check_wifi_manager(browser, width):
    """Saved-network operations and reconnect are entirely synthetic here."""
    fixture = Fixture()
    mobile = width <= 860
    page = browser.new_page(viewport=dict(width=width, height=840), has_touch=mobile,
                            is_mobile=mobile, service_workers="block")
    page.set_default_timeout(8000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    wifi = dict(
        status=dict(supported=True, connected=True, id=4, ssid="Дом", ip="192.0.2.10",
                    bssid="02:00:00:00:00:04", state="COMPLETED"),
        networks=[dict(id=4, ssid="Дом", current=True, disabled=False, bssid="02:00:00:00:00:04"),
                  dict(id=5, ssid="Дом", current=False, disabled=True, bssid="02:00:00:00:00:05"),
                  dict(id=6, ssid="Дом", current=False, disabled=False, bssid="02:00:00:00:00:06"),
                  dict(id=7, ssid="Дом", current=False, disabled=False, bssid="02:00:00:00:00:07"),
                  dict(id=9, ssid="Гости", current=False, disabled=False, bssid="any"),
                  dict(id=11, ssid="", current=False, disabled=False, bssid="any"),
                  dict(id=12, ssid="", current=False, disabled=True, bssid="02:00:00:00:00:AB")],
        manager_supported=True, revision="r1", operation=None,
    )
    fixture.routes["/api/state"]["speaker"].update(local_domain="speaker.local", panel_port=8080)
    mutations = []
    offline = False
    lose_select_reply = False
    serial = 0

    def intercept(route):
        nonlocal offline, lose_select_reply, serial
        req = route.request
        url = urlparse(req.url)
        path = url.path
        if url.hostname != "panel.test" or not path.startswith("/api/wifi"):
            return fixture.intercept(route)
        assert req.headers["x-jarvis"] == "1"
        if path == "/api/wifi" and req.method == "GET":
            if offline:
                return route.abort()
            return route.fulfill(json=wifi)
        body = req.post_data_json if req.post_data else None
        mutations.append((req.method, path, body))
        if path == "/api/wifi/select" and req.method == "POST":
            assert body["revision"] == wifi["revision"]
            target = next(n for n in wifi["networks"] if n["id"] == body["id"])
            assert not target["current"]
            serial += 1
            wifi["operation"] = dict(id=serial, kind="select", target_id=target["id"],
                                     target_ssid=target["ssid"], phase="connecting", ip="",
                                     remaining_seconds=90, error="")
            if lose_select_reply:
                lose_select_reply = False
                offline = True
                return route.abort()
            return route.fulfill(status=202, json=dict(ok=True, operation=wifi["operation"]))
        if path == f"/api/wifi/operation/{serial}/confirm" and req.method == "POST":
            assert body is None and wifi["operation"]["phase"] == "awaiting_confirmation"
            assert wifi["status"]["id"] == wifi["operation"]["target_id"]
            wifi["operation"].update(phase="confirmed", remaining_seconds=0)
            return route.fulfill(json=dict(ok=True, operation=wifi["operation"]))
        if path == f"/api/wifi/operation/{serial}/cancel" and req.method == "POST":
            assert body is None
            wifi["operation"].update(phase="rolling_back")
            return route.fulfill(json=dict(ok=True, operation=wifi["operation"]))
        if path == "/api/wifi/4" and req.method == "DELETE":
            assert body == dict(revision=wifi["revision"], confirm=True)
            assert wifi["status"]["id"] != 4
            wifi["networks"] = [n for n in wifi["networks"] if n["id"] != 4]
            return route.fulfill(json=dict(ok=True))
        if path == "/api/wifi/setup/start" and req.method == "POST":
            return route.fulfill(json=dict(ok=True, ssid="YaJarvis-Setup"))
        raise AssertionError((req.method, path))

    page.route("**/*", intercept)
    page.goto(ORIGIN + "/speaker#bluetooth")
    manager = page.locator(".wifi-manager")
    expect(manager.locator("#wifi-current")).to_contain_text("IPv4: 192.0.2.10")
    expect(manager.locator(".profile")).to_have_count(7)
    group = manager.locator('[data-network-group="Дом"]')
    expect(group.locator("summary")).to_contain_text("Профилей: 4")
    expect(manager.locator('[data-network-id="9"]')).to_be_visible()  # singleton stays simple
    hidden_group = manager.locator('[data-network-group=""]')
    expect(hidden_group.locator("summary")).to_contain_text("Скрытая сеть")
    expect(hidden_group.locator("summary")).to_contain_text("Профилей: 2")
    hidden_group.locator("summary").click()
    expect(hidden_group.locator('[data-network-id="11"]')).to_be_visible()
    expect(hidden_group.locator('[data-network-id="12"]')).to_contain_text("02:00:00:00:00:AB")
    hidden_group.locator("summary").click()
    expect(group.locator("summary")).to_contain_text("Текущая")
    expect(group).not_to_have_attribute("open", "")
    expect(group.locator('[data-network-id="4"]')).not_to_be_visible()
    group.locator("summary").click()
    expect(group.locator('[data-network-id="4"]')).to_be_visible()
    current = manager.locator('[data-network-id="4"]')
    target = manager.locator('[data-network-id="5"]')
    other = manager.locator('[data-network-id="9"]')
    expect(current).to_contain_text("Текущая")
    expect(target).to_contain_text("Отключена")
    expect(current).to_contain_text("02:00:00:00:00:04")
    expect(target).to_contain_text("02:00:00:00:00:05")
    expect(current.get_by_role("button", name="Подключить сейчас", exact=False)).to_be_disabled()
    expect(current.get_by_role("button", name="Забыть", exact=False)).to_be_disabled()
    expect(manager.locator('input[type="password"]')).to_have_count(0)
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), width

    # Malformed profile data fails closed instead of silently grouping non-string SSIDs/BSSIDs.
    for key, invalid in (("ssid", 42), ("bssid", "not-a-bssid")):
        previous = wifi["networks"][1][key]
        wifi["networks"][1][key] = invalid
        manager.locator("#wifi-refresh").click()
        expect(manager.locator("#wifi-current")).to_contain_text("Не удалось проверить сохранённые профили")
        expect(group.locator("summary")).to_contain_text("Была текущей")
        expect(current).to_contain_text("Была текущей")
        expect(target.get_by_role("button", name="Подключить сейчас", exact=False)).to_be_disabled()
        expect(target.get_by_role("button", name="Забыть", exact=False)).to_be_disabled()
        assert not mutations
        wifi["networks"][1][key] = previous
        manager.locator("#wifi-refresh").click()
        expect(group.locator("summary")).to_contain_text("Текущая")

    # Duplicate SSID uses stable profile ID and the explicitly disabled target
    # requires a user acknowledgement before any mutation.
    switch = target.get_by_role("button", name="Подключить сейчас", exact=False)
    switch.click()
    dialog = page.locator("dialog.ask[open]")
    expect(dialog).to_contain_text("профиль 5")
    expect(dialog).to_contain_text("временно включён")
    expect(dialog).to_contain_text("IP колонки может измениться")
    dialog.locator("[data-no]").click()
    assert not mutations
    switch.click()
    dialog.locator("[data-yes]").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "connecting")
    assert mutations == [("POST", "/api/wifi/select", dict(id=5, revision="r1"))]
    expect(manager.locator("#wifi-ap")).to_be_disabled()
    expect(other.get_by_role("button", name="Подключить сейчас", exact=False)).to_be_disabled()

    # Simulated loss and reconnect: do not resend select or show a success.
    offline = True
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-current")).to_contain_text("Нет связи")
    expect(manager.locator("#wifi-current")).to_contain_text("Повторно переключать не нужно")
    assert len(mutations) == 1
    offline = False
    wifi["operation"].update(phase="awaiting_confirmation", ip="198.51.100.27", remaining_seconds=70)
    # The returned operation is pending, but current profile is still old.
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-confirm")).to_be_disabled()
    wifi["status"].update(id=5, ssid="Дом", ip="198.51.100.28", bssid="02:00:00:00:00:05")
    for n in wifi["networks"]:
        n["current"] = n["id"] == 5
    wifi["revision"] = "r2"
    # Reload as on a newly reached address (same mock origin, new document).
    page.reload()
    expect(manager.locator("#wifi-current")).to_contain_text("IPv4: 198.51.100.28")
    expect(group.locator("summary")).to_contain_text("Текущая")
    group.locator("summary").click()
    expect(manager.locator("#wifi-operation")).to_contain_text("70 с")
    expect(manager.locator("#wifi-operation")).to_contain_text("198.51.100.27")
    # A retained operation is only last-known data when GET fails. Hide the
    # old address and timer and disable all mutations until a fresh GET.
    offline = True
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-operation")).to_contain_text("Последнее известное состояние")
    expect(manager.locator("#wifi-operation")).not_to_contain_text("198.51.100.27")
    expect(manager.locator("#wifi-operation")).not_to_contain_text("70 с")
    expect(manager.locator("#wifi-current")).not_to_contain_text("198.51.100.28")
    expect(manager.locator("#wifi-confirm")).to_be_disabled()
    expect(manager.locator("#wifi-cancel")).to_be_disabled()
    expect(manager.locator("#wifi-ap")).to_be_disabled()
    expect(manager).to_contain_text("5 нажатий кнопки микрофона")
    assert len(mutations) == 1
    offline = False
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-operation")).not_to_contain_text("Последнее известное состояние")
    expect(manager.locator("#wifi-operation")).to_contain_text("198.51.100.27")
    manager.locator("#wifi-confirm").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "confirmed")
    assert mutations[-1] == ("POST", "/api/wifi/operation/1/confirm", None)

    # POST acceptance can be unknown if the station disconnects before its
    # response. Read server status after reconnect, never submit it again.
    lose_select_reply = True
    other.get_by_role("button", name="Подключить сейчас", exact=False).click()
    dialog.locator("[data-yes]").click()
    expect(manager.locator("#wifi-current")).to_contain_text("Повторно переключать не нужно")
    assert sum(m[1] == "/api/wifi/select" for m in mutations) == 2
    offline = False
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "connecting")
    # Cancel/rollback result is shown only when the server reports it.
    manager.locator("#wifi-cancel").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "rolling_back")
    wifi["operation"].update(phase="rolled_back", error="Подтверждение отменено.", remaining_seconds=0)
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "rolled_back")
    expect(manager.locator("#wifi-operation")).to_contain_text("Подтверждение отменено")
    assert mutations[-1] == ("POST", "/api/wifi/operation/2/cancel", None)

    # Forget is scoped to the noncurrent profile and requires confirmation.
    expect(target.get_by_role("button", name="Забыть", exact=False)).to_be_disabled()
    current.get_by_role("button", name="Забыть", exact=False).click()
    expect(dialog).to_contain_text("профиль 4")
    dialog.locator("[data-no]").click()
    assert not any(m[0] == "DELETE" for m in mutations)
    current.get_by_role("button", name="Забыть", exact=False).click()
    dialog.locator("[data-yes]").click()
    expect(current).to_have_count(0)
    expect(group.locator("summary")).to_contain_text("Профилей: 3")
    expect(target).to_be_visible()
    assert mutations[-1] == ("DELETE", "/api/wifi/4", dict(revision="r2", confirm=True))

    # Failed operation is not success; unknown current / no IP must block both
    # saved-profile mutations even if the manager is supported.
    wifi["operation"].update(phase="failed", error="Не удалось восстановить прежнюю сеть.")
    wifi["status"].update(id=None, connected=False, ip="", state="DISCONNECTED")
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "failed")
    expect(manager.locator("#wifi-operation")).to_contain_text("Не удалось восстановить прежнюю сеть")
    expect(manager.locator("#wifi-current")).to_contain_text("Не подключено")
    expect(other.get_by_role("button", name="Подключить сейчас", exact=False)).to_be_disabled()
    expect(other.get_by_role("button", name="Забыть", exact=False)).to_be_disabled()
    # Old read-only snapshots can omit BSSID; the new manager must not.
    wifi.update(manager_supported=False, operation=None,
                networks=[dict(id=20, ssid="Старый профиль", current=False, disabled=False)])
    manager.locator("#wifi-refresh").click()
    expect(manager.locator('[data-network-id="20"]')).to_contain_text("Старый профиль")
    expect(manager.get_by_role("button", name="Подключить сейчас", exact=False)).to_have_count(0)
    # Legacy/unsupported manager and empty list do not offer unsafe mutations.
    wifi["networks"] = []
    manager.locator("#wifi-refresh").click()
    expect(manager).to_contain_text("На этой версии доступен просмотр")
    expect(manager).to_contain_text("Сохранённых сетей нет")
    expect(manager.get_by_role("button", name="Подключить сейчас", exact=False)).to_have_count(0)
    manager.locator("#wifi-ap").click()
    expect(dialog).to_contain_text("YaJarvis-Setup")
    dialog.locator("[data-yes]").click()
    expect(manager.locator("#wifi-ap")).to_be_enabled()
    assert mutations[-1] == ("POST", "/api/wifi/setup/start", None)
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), width
    assert not errors, errors
    page.close()


def check_wifi_add(browser, width):
    """Direct add uses synthetic credentials and never retries a lost reply."""
    fixture = Fixture()
    mobile = width <= 860
    page = browser.new_page(viewport=dict(width=width, height=840), has_touch=mobile,
                            is_mobile=mobile, service_workers="block")
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    wifi = dict(status=dict(supported=True, connected=True, id=4, ssid="Дом", ip="192.0.2.10",
                            bssid="02:00:00:00:00:04", state="COMPLETED"),
                networks=[dict(id=4, ssid="Дом", current=True, disabled=False, bssid="any")],
                manager_supported=True, add_supported=True, add_https_required=False, revision="r1", operation=None)
    calls = []
    offline = False
    lose_add_reply = False
    serial = 0
    inconsistent_http = False
    scans = [dict(ssid="Дом", secured=True, signal=-40, freq=2412),
             dict(ssid="Новая", secured=True, signal=-50, freq=2412),
             dict(ssid="Открытая", secured=False, signal=-65, freq=2412)]
    def intercept(route):
        nonlocal offline, lose_add_reply, serial
        req = route.request
        url = urlparse(req.url)
        path = url.path
        if url.hostname != "panel.test" or not path.startswith("/api/wifi"):
            return fixture.intercept(route)
        assert req.headers["x-jarvis"] == "1"
        assert not url.query
        if path == "/api/wifi" and req.method == "GET":
            if offline:
                return route.abort()
            if url.scheme == "http" and "add_supported" in wifi:
                return route.fulfill(json=dict(wifi, add_supported=inconsistent_http, add_https_required=not inconsistent_http))
            return route.fulfill(json=wifi)
        body = req.post_data_json if req.post_data else None
        if path == "/api/wifi/scan" and req.method == "POST":
            assert body is None
            calls.append((path, None))
            return route.fulfill(json=dict(networks=scans))
        if path == "/api/wifi/connect" and req.method == "POST":
            # No direct provisioning request is permitted over HTTP, even for an open network.
            assert url.scheme == "https"
            # Never keep the synthetic secret in test transcripts; check only its exact value here.
            assert body["revision"] == wifi["revision"]
            assert body["security"] in ("open", "wpa-psk")
            assert body["psk"] == ("synthetic-only-123" if body["security"] == "wpa-psk" else "")
            assert body["hidden"] is (body["ssid"] == "Скрытая")
            calls.append((path, body["ssid"]))
            serial += 1
            wifi["operation"] = dict(id=serial, kind="add", target_id=None, target_ssid=body["ssid"],
                                     phase="connecting", ip="", remaining_seconds=0, error="")
            if lose_add_reply:
                lose_add_reply = False
                offline = True
                return route.abort()
            return route.fulfill(status=202, json=dict(ok=True, operation=wifi["operation"]))
        if path == f"/api/wifi/operation/{serial}/confirm" and req.method == "POST":
            assert body is None and wifi["status"]["id"] == wifi["operation"]["target_id"]
            calls.append((path, None))
            wifi["operation"].update(phase="confirmed", remaining_seconds=0)
            return route.fulfill(json=dict(ok=True, operation=wifi["operation"]))
        if path == f"/api/wifi/operation/{serial}/cancel" and req.method == "POST":
            assert body is None
            calls.append((path, None))
            wifi["operation"].update(phase="rolling_back")
            return route.fulfill(json=dict(ok=True, operation=wifi["operation"]))
        raise AssertionError((req.method, path))
    page.route("**/*", intercept)
    page.goto(ORIGIN + "/speaker#bluetooth")
    manager = page.locator(".wifi-manager")
    expect(manager.locator("#wifi-current")).to_contain_text("IPv4: 192.0.2.10")
    add = manager.locator("#wifi-add-open")
    expect(manager.locator("#wifi-https-required")).to_contain_text("только по HTTPS")
    expect(manager.locator("#wifi-https-link")).to_have_attribute("href", "https://panel.test/speaker#bluetooth")
    expect(add).to_have_count(0)
    expect(manager.locator("#wifi-add-psk")).to_have_count(0)
    expect(manager.locator("#wifi-add-submit")).to_have_count(0)
    manager.locator("#wifi-scan").click()
    expect(manager.locator(".scan-list")).to_contain_text("Открытая")
    expect(manager.locator(".scan-list button")).to_have_count(0)
    expect(manager.locator("#wifi-ap")).to_be_enabled()
    assert calls == [("/api/wifi/scan", None)]
    # A contradictory HTTP capability cannot bypass the actual document scheme.
    inconsistent_http = True
    manager.locator("#wifi-refresh").click()
    expect(add).to_have_count(0)
    expect(manager.locator("#wifi-add-submit")).to_have_count(0)
    expect(manager.locator("#wifi-https-link")).to_have_count(0)
    expect(manager.locator("#wifi-scan")).to_be_enabled()
    expect(manager.locator("#wifi-ap")).to_be_enabled()
    assert calls == [("/api/wifi/scan", None)]
    calls.clear()
    page.goto("https://panel.test/speaker#bluetooth")
    assert page.evaluate("location.protocol") == "https:"
    expect(add).to_be_enabled()
    add.click()
    form = manager.locator("#wifi-add-form")
    form.locator("#wifi-scan").click()
    expect(form).to_contain_text("Новая")
    expect(form).to_contain_text("Открытая")
    expect(form.get_by_role("button", name="Дом", exact=False)).to_be_disabled()
    ssid = form.locator("#wifi-add-ssid")
    password = form.locator("#wifi-add-psk")
    security = form.locator("#wifi-add-security")
    submit = form.locator("#wifi-add-submit")
    form.get_by_role("button", name="Новая", exact=False).click()
    expect(ssid).to_have_value("Новая")
    expect(security).to_have_value("wpa-psk")
    expect(password).to_have_attribute("type", "password")
    expect(submit).to_be_disabled()
    password.fill("short")
    expect(submit).to_be_disabled()
    password.fill("synthetic-only-123")
    ssid.fill("Дом")
    expect(submit).to_be_disabled()
    ssid.fill("Скрытая")
    form.get_by_role("checkbox", name="Скрытая сеть", exact=False).check()
    expect(submit).to_be_enabled()
    submit.click()
    dialog = page.locator("dialog.ask[open]")
    expect(dialog).to_contain_text("Скрытая")
    expect(dialog).not_to_contain_text("synthetic-only-123")
    dialog.locator("[data-no]").click()
    expect(password).to_have_value("")
    assert calls == [("/api/wifi/scan", None)]
    password.fill("synthetic-only-123")
    submit.click()
    dialog.locator("[data-yes]").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "connecting")
    expect(manager.locator("#wifi-operation")).not_to_contain_text("подтверждено")
    expect(manager.locator("#wifi-add-psk")).to_have_count(0)
    expect(add).to_be_disabled()
    expect(manager.locator("#wifi-ap")).to_be_disabled()
    wifi["operation"].update(target_id=8, phase="awaiting_confirmation", ip="198.51.100.27", remaining_seconds=70)
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-confirm")).to_be_disabled()
    wifi["status"].update(id=8, ssid="Скрытая", ip="198.51.100.28")
    wifi["networks"][0]["current"] = False
    wifi["networks"].append(dict(id=8, ssid="Скрытая", current=True, disabled=False, bssid="any"))
    wifi["revision"] = "r2"
    manager.locator("#wifi-refresh").click()
    manager.locator("#wifi-confirm").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "confirmed")
    expect(manager.locator("#wifi-operation")).to_contain_text("Новая сеть сохранена")
    assert calls[-1] == ("/api/wifi/operation/1/confirm", None)
    add.click()
    form.locator("#wifi-scan").click()
    form.get_by_role("button", name="Открытая", exact=False).click()
    expect(security).to_have_value("open")
    expect(password).to_have_count(0)
    lose_add_reply = True
    submit.click()
    dialog.locator("[data-yes]").click()
    expect(manager.locator("#wifi-current")).to_contain_text("Повторно переключать не нужно")
    assert sum(path == "/api/wifi/connect" for path, _ in calls) == 2
    expect(add).to_be_disabled()
    offline = False
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "connecting")
    expect(manager.locator("#wifi-operation")).to_contain_text("Открытая")
    manager.locator("#wifi-cancel").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "rolling_back")
    wifi["operation"].update(phase="rolled_back", remaining_seconds=0)
    manager.locator("#wifi-refresh").click()
    expect(manager.locator("#wifi-operation")).to_have_attribute("data-phase", "rolled_back")
    assert sum(path == "/api/wifi/connect" for path, _ in calls) == 2
    add.click()
    ssid.fill("Отмена")
    security.select_option("wpa-psk")
    password.fill("synthetic-only-123")
    form.locator("#wifi-add-cancel").click()
    expect(password).to_have_count(0)
    add.click()
    expect(ssid).to_have_value("")
    expect(password).to_have_value("")
    form.locator("#wifi-add-cancel").click()
    # Old saved-only manager must never offer direct provisioning.
    wifi.pop("add_supported")
    wifi.pop("add_https_required")
    manager.locator("#wifi-refresh").click()
    expect(add).to_have_count(0)
    expect(manager.locator("#wifi-ap")).to_be_enabled()
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), width
    assert not errors, errors
    page.close()


def check_wifi_policy(browser, width):
    """Synthetic policy changes, entirely mocked; run only in isolated browser OS."""
    fixture = Fixture()
    mobile = width <= 860
    page = browser.new_page(viewport=dict(width=width, height=840), has_touch=mobile,
                            is_mobile=mobile, service_workers="block")
    page.set_default_timeout(8000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    wifi = dict(status=dict(supported=True, connected=True, id=4, ssid="Основная", ip="192.0.2.10",
                            bssid="02:00:00:00:00:04", state="COMPLETED"),
                networks=[dict(id=4, ssid="Основная", current=True, disabled=False, bssid="any"),
                          dict(id=9, ssid="Запасная", current=False, disabled=False, bssid="any")],
                manager_supported=True, add_supported=False, add_https_required=False, revision="r1", operation=None,
                policy=dict(state="runtime_flags_differ", revision="p1", can_restore_saved=True,
                            can_current_only=True, current_only=False))
    calls = []
    offline = False
    lose_reply = False
    def intercept(route):
        nonlocal offline, lose_reply
        req = route.request
        url = urlparse(req.url)
        if url.hostname != "panel.test" or not url.path.startswith("/api/wifi"):
            return fixture.intercept(route)
        assert req.headers["x-jarvis"] == "1"
        assert not url.query
        if url.path == "/api/wifi" and req.method == "GET":
            return route.abort() if offline else route.fulfill(json=wifi)
        assert url.path == "/api/wifi/policy/reconcile" and req.method == "POST"
        body = req.post_data_json
        assert body == dict(revision=wifi["policy"]["revision"], policy=body["policy"], confirm=True)
        assert body["policy"] in ("current_only", "restore_saved")
        calls.append(body)
        primary = body["policy"] == "current_only"
        wifi["networks"][1]["disabled"] = primary
        wifi["add_supported"] = True
        wifi["policy"] = dict(state="matched", revision="p-new", can_restore_saved=False,
                              can_current_only=not primary, current_only=primary)
        if lose_reply:
            lose_reply = False
            offline = True
            return route.abort()
        return route.fulfill(json=dict(ok=True))
    page.route("**/*", intercept)
    page.goto("https://panel.test/speaker#bluetooth")
    manager = page.locator(".wifi-manager")
    policy = manager.locator("#wifi-policy")
    primary = manager.locator("#wifi-policy-current-only")
    restore = manager.locator("#wifi-policy-restore")
    backup = manager.locator('[data-network-id="9"]')
    add = manager.locator("#wifi-add-open")
    expect(policy).to_contain_text("Текущие правила отличаются от сохранённых")
    expect(policy).to_contain_text("добавление и удаление сетей временно недоступны")
    expect(primary).to_be_enabled()
    expect(restore).to_be_enabled()
    expect(add).to_have_count(0)
    expect(backup.get_by_role("button", name="Забыть", exact=False)).to_be_disabled()
    expect(backup.get_by_role("button", name="Подключить сейчас", exact=False)).to_be_enabled()
    primary.click()
    dialog = page.locator("dialog.ask[open]")
    expect(dialog).to_contain_text("Основная")
    expect(dialog).to_contain_text("Остальные сети и пароли останутся сохранёнными")
    dialog.locator("[data-no]").click()
    assert not calls
    primary.click()
    dialog.locator("[data-yes]").click()
    expect(policy).to_contain_text("Текущая сеть — основная, остальные вручную")
    expect(backup).to_contain_text("Только вручную")
    expect(primary).to_have_count(0)
    expect(restore).to_have_count(0)
    expect(add).to_be_enabled()
    expect(backup.get_by_role("button", name="Забыть", exact=False)).to_be_enabled()
    assert calls == [dict(revision="p1", policy="current_only", confirm=True)]
    # Another external manual switch can recreate a mismatch; lost response must not be replayed.
    wifi["policy"].update(state="runtime_flags_differ", revision="p2", current_only=False,
                          can_restore_saved=True, can_current_only=True)
    wifi["add_supported"] = False
    manager.locator("#wifi-refresh").click()
    expect(restore).to_be_enabled()
    lose_reply = True
    restore.click()
    expect(dialog).to_contain_text("Восстановить сохранённые правила автоподключения")
    expect(dialog).to_contain_text("а не предыдущая версия")
    dialog.locator("[data-yes]").click()
    expect(policy).to_contain_text("Последнее известное состояние")
    expect(manager.locator("#wifi-current")).to_contain_text("Результат сохранения правил неизвестен")
    expect(restore).to_be_disabled()
    expect(primary).to_be_disabled()
    assert len(calls) == 2
    offline = False
    manager.locator("#wifi-refresh").click()
    expect(policy).to_contain_text("Используются сохранённые правила автоподключения")
    expect(restore).to_have_count(0)
    expect(primary).to_be_enabled()
    expect(add).to_be_enabled()
    assert calls[-1] == dict(revision="p2", policy="restore_saved", confirm=True)
    assert len(calls) == 2
    # Partial runtime removal: do not infer success or offer another mutation.
    wifi["policy"].update(state="runtime_profiles_differ", revision=None, can_restore_saved=False,
                          can_current_only=False, current_only=False)
    wifi["add_supported"] = False
    manager.locator("#wifi-refresh").click()
    expect(policy).to_contain_text("Список сетей в памяти отличается")
    expect(policy).to_contain_text("Не повторяйте удаление")
    expect(primary).to_have_count(0)
    expect(restore).to_have_count(0)
    expect(add).to_have_count(0)
    expect(backup.get_by_role("button", name="Забыть", exact=False)).to_be_disabled()
    expect(backup.get_by_role("button", name="Подключить сейчас", exact=False)).to_be_disabled()
    expect(manager.locator("#wifi-ap")).to_be_enabled()
    wifi["policy"].update(state="unsupported", revision=None, can_restore_saved=False,
                          can_current_only=False, current_only=False)
    wifi["add_supported"] = False
    manager.locator("#wifi-refresh").click()
    expect(policy).to_contain_text("Не удалось безопасно проверить")
    expect(primary).to_have_count(0)
    expect(restore).to_have_count(0)
    expect(add).to_have_count(0)
    expect(manager.locator("#wifi-ap")).to_be_enabled()
    expect(backup.get_by_role("button", name="Забыть", exact=False)).to_be_disabled()
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), width
    assert not errors, errors
    page.close()


def check_system_sounds(browser, width):
    fixture = Fixture()
    mobile = width <= 860
    page = browser.new_page(viewport=dict(width=width, height=840), has_touch=mobile,
                            is_mobile=mobile, service_workers="block")
    page.set_default_timeout(8000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.route("**/*", fixture.intercept)
    page.goto(ORIGIN + "/speaker#sounds")
    rows = page.locator('[data-section="sounds"] .cue')
    expect(rows).to_have_count(11)
    for name, cue in (("Громче", "volume_up"), ("Тише", "volume_down")):
        path = f"/api/sounds/{cue}/play"
        with page.expect_response("**" + path):
            rows.filter(has_text=name).get_by_role("button", name="Послушать").click()
        assert fixture.sound_ops[-1] == ("POST", path)
    fixture.sound_ops.clear()
    row = rows.filter(has_text="Отмена разговора")
    with page.expect_file_chooser() as picker:
        row.get_by_role("button", name="Заменить звук").click()
    picker.value.set_files(dict(name="cancel.mp3", mimeType="audio/mpeg", buffer=b"fixture"))
    expect(row).to_contain_text("Свой · MP3")
    row.get_by_role("button", name="Послушать").click()
    row.get_by_role("button", name="Сбросить").click()
    assert rows.evaluate_all("rs => rs.every(r => r.scrollWidth <= r.clientWidth + 1)")
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    row.get_by_role("button", name="Вернуть стандартный").click()
    expect(row).to_contain_text("Стандартный")
    target = "/api/sounds/spotter_cancel"
    assert fixture.sound_ops == [("PUT", target), ("POST", target + "/play"), ("DELETE", target)]
    assert not errors, errors
    page.close()


class TrainingStand:
    """Колонка с плагином «Обучение слова»: записи, Диск, модели. Отвечает как ядро."""

    def __init__(self, browser, width, path="", scheme="dark", **records):
        import io
        import wave

        data = io.BytesIO()
        with wave.open(data, "wb") as wav:
            wav.setparams((1, 2, 16000, 0, "NONE", ""))
            wav.writeframes(bytes(2 * 32000))
        self.fixture = Fixture()
        self.fixture.settings.update(training_records=True, wake_profile="")
        self.state = self.fixture.routes["/api/state"]
        self.state["profiles"][0]["wake_words"] = ["jarvis"]
        self.state["wake_profiles"] = [dict(id="", phrase="Джарвис")]
        self.profiles = self.fixture.routes["/api/train/wake/profiles"]
        self.profiles["training"] = True
        self.records = dict(clips=[], counts={}, mode=False, voice_review=False, limit_mb=2, max_limit_mb=100,
                            used_kb=0, can_refine=False, offload=dict(connected=False))
        self.records.update(records)
        self.cloud = dict(connected=bool(self.records["offload"]["connected"]))
        self.made = 0
        self.hears = True
        self.train_errors = []
        self.calls = []
        self.errors = []
        self.page = browser.new_page(viewport=dict(width=width, height=840), service_workers="block", color_scheme=scheme)
        self.page.set_default_timeout(8000)
        self.page.on("pageerror", lambda e: self.errors.append(str(e)))
        # Паузы между записями в тесте не нужны
        self.page.add_init_script("const wait = setTimeout; window.setTimeout = (f, ms, ...a) => wait(f, [450, 800, 900].includes(ms) ? 0 : ms, ...a)")
        self.page.route("**/*", self.fixture.intercept)
        self.page.route("**/api/train/**", self.answer)
        self.wav = data.getvalue()
        self.page.goto(ORIGIN + "/plugins/training" + path)

    def clips(self, kind, reviewed, count):
        tail = "_r" if reviewed else ""
        for _ in range(count):
            self.made += 1
            self.records["clips"].append(dict(kind=kind, name=f"{kind}{self.made}_t900{tail}.wav", trigger_ms=900, reviewed=reviewed,
                                              time="2027-01-01T12:00:00Z", size=len(self.wav)))

    def answer(self, route):
        req = route.request
        url = urlparse(req.url)
        path, method = url.path, req.method
        self.calls.append((method, path))
        if path == "/api/train/records" and method == "PUT":
            self.records.update(req.post_data_json)
            return route.fulfill(json=dict(ok=True))
        if path == "/api/train/records":
            return route.fulfill(json=self.records)
        if path == "/api/train/records/clip":
            return route.fulfill(body=self.wav, content_type="audio/wav")
        if path == "/api/train/records/move":
            body = req.post_data_json
            clip = next(c for c in self.records["clips"] if c["name"] == body["name"])
            if body["to"] == "delete":
                self.records["clips"].remove(clip)
            else:
                clip.update(kind=body["to"], reviewed=True, name=clip["name"].replace("_r.wav", ".wav").replace(".wav", "_r.wav"))
            return route.fulfill(json=dict(ok=True))
        if path == "/api/train/records/download":
            return route.fulfill(body=b"PK", content_type="application/zip", headers={"content-disposition": "attachment; filename=jarvis-train-1.zip"})
        if path == "/api/train/background/cloud":
            self.cloud = dict(connected=False, login=dict(code="ABCD-1234", url="https://ya.ru/device")) if method == "PUT" else dict(connected=False)
            return route.fulfill(json=self.cloud)
        if path == "/api/train/background":
            return route.fulfill(json=self.cloud)
        if path == "/api/train/wake/capture":
            if not self.hears:
                return route.fulfill(status=400, json=dict(error="Остановите разговор или музыку и запишите ещё раз"))
            return route.fulfill(body=b"\0" * 102400, content_type="application/octet-stream")
        if path in ("/api/train/wake/train", "/api/train/wake/refine"):
            if self.train_errors:
                return route.fulfill(status=400, json=dict(error=self.train_errors.pop(0)))
            phrase = parse_qs(url.query).get("phrase", ["Пятница"])[0]
            made = dict(id=f"new{len(self.profiles['profiles'])}", phrase=phrase)
            self.profiles["profiles"].append(made)
            self.state["wake_profiles"].append(made)
            return route.fulfill(json=dict(ok=True, profile=made))
        if path.startswith("/api/train/wake/test/"):
            return route.fulfill(json=dict(detected=self.hears_word.pop(0) if self.hears_word else True, peak=.9))
        if path == "/api/train/wake/active":
            self.profiles["selected"] = self.fixture.settings["wake_profile"] = req.post_data_json["id"]
            return route.fulfill(json=dict(ok=True))
        if path.startswith("/api/train/wake/profiles/") and method == "DELETE":
            self.profiles["profiles"] = [p for p in self.profiles["profiles"] if p["id"] != path.rsplit("/", 1)[1]]
            return route.fulfill(json=dict(ok=True))
        return route.fallback()

    hears_word = ()

    def own_word(self, **records):
        """Включена своя модель «Пятница», которую можно дообучить."""
        self.fixture.settings["wake_profile"] = self.profiles["selected"] = "own1"
        own = dict(id="own1", phrase="Пятница")
        self.profiles["profiles"].append(own)
        self.state["wake_profiles"].append(own)
        self.records.update(can_refine=True, **records)
        self.page.reload()

    def point(self, name):
        """Раскрыт ровно этот пункт, в нём одна главная кнопка и одна стрелка к ней."""
        item = self.page.locator(f'[data-point="{name}"]')
        expect(item).to_have_attribute("data-state", "now")
        expect(self.page.locator('[data-state="now"]')).to_have_count(1)
        return item

    def go(self, text):
        """Главная кнопка: одна на экране, крупная, над ней стрелка, за край ничего не уходит."""
        button = self.page.locator(".go .big")
        expect(button).to_have_count(1)
        expect(button).to_have_text(text)
        expect(self.page.locator(".go .arrow")).to_have_count(1)
        assert button.bounding_box()["height"] >= 52, button.bounding_box()
        self.fits()
        return button

    def fits(self):
        assert self.page.evaluate("document.documentElement.scrollWidth <= innerWidth"), self.page.viewport_size
        cut = self.page.evaluate("""() => [...document.querySelectorAll('[data-guide] *')].filter(el => {
            const r = el.getBoundingClientRect(); return r.width && (r.left < -1 || r.right > innerWidth + 1);
        }).map(el => el.outerHTML.slice(0, 90))""")
        assert not cut, cut

    def close(self):
        assert not self.errors, self.errors
        self.page.close()


def check_training_guide_start(browser, width):
    """G1, G3-G6: первый вход, «Назад», полный вид и его память."""
    stand = TrainingStand(browser, width)
    page = stand.page
    expect(page.locator("main h1")).to_have_text("Что хотите сделать?")
    choices = page.locator(".pick")
    expect(choices).to_have_count(2)
    expect(choices.nth(0)).to_contain_text("Чтобы «Джарвис» откликался лучше")
    expect(choices.nth(1)).to_contain_text("Добавить своё слово")
    expect(page.locator("main button")).to_have_count(2)
    expect(page.locator("main .sec")).to_have_count(0)
    stand.fits()
    choices.nth(0).click()
    stand.point("disk")
    page.get_by_role("button", name="Назад").click()
    expect(choices).to_have_count(2)
    choices.nth(1).click()
    stand.point("word")
    page.go_back()
    expect(choices).to_have_count(2)
    page.get_by_role("link", name="Все настройки плагина").click()
    page.locator("#wake-pick").wait_for()
    page.goto(ORIGIN + "/plugins/training")
    page.locator("#wake-pick").wait_for()
    page.get_by_role("link", name="По шагам").click()
    expect(choices).to_have_count(2)
    page.goto(ORIGIN + "/plugins/training")
    expect(choices).to_have_count(2)
    # Старая версия плагина записей не отдаёт: показываем прежнюю страницу.
    stand.fixture.settings["training_records"] = False
    page.reload()
    page.locator("#wake-pick").wait_for()
    expect(page.get_by_role("link", name="По шагам")).to_have_count(0)
    stand.close()


def check_training_guide_batch(browser, width):
    """B9: тысяча записей не пугает, разбор идёт порциями и заканчивается."""
    stand = TrainingStand(browser, width, offload=dict(connected=True), mode=True)
    page = stand.page
    stand.clips("near", False, 1300)
    page.goto(ORIGIN + "/plugins/training#better")
    page.reload()
    item = stand.point("sort")
    expect(item).to_contain_text("30 записей")
    expect(item).not_to_contain_text("1300")
    stand.go("Послушать").click()
    yes = item.get_by_role("button", name="Да", exact=True)

    def batch():
        for left in range(30, 0, -1):
            expect(item).to_contain_text(f"Осталось {left}")
            yes.click()

    batch()
    expect(item).to_contain_text("Разобрано 30 из 200")
    expect(item).not_to_contain_text("1270")
    stand.go("Разобрать ещё 30").click()
    batch()
    expect(item).to_contain_text("Разобрано 60 из 200")
    item.get_by_role("button", name="Хватит на сегодня").click()
    item = stand.point("wait")
    expect(item).to_contain_text("завтра или через день-два")
    expect(item).to_contain_text("Разобрано 60 из 200")
    expect(item).not_to_contain_text("1240")
    stand.fits()
    item.get_by_role("button", name="Разобрать ещё 30").click()
    item = stand.point("sort")
    page.get_by_role("button", name="Назад").click()
    stand.point("wait")
    # Двести набралось: дальше файл, хотя неразобранных ещё больше тысячи.
    stand.clips("pos", True, 140)
    page.reload()
    stand.point("file")
    stand.close()


def check_training_guide_better(browser, width):
    """B1-B7: от Диска до отправки файла боту."""
    stand = TrainingStand(browser, width, "#better")
    page = stand.page
    stand.point("disk")
    stand.go("Подключить Яндекс Диск").click()
    expect(page.locator(".code")).to_have_text("ABCD-1234")
    button = stand.go("Скопировать код и открыть Яндекс")
    assert button.get_attribute("href") == "https://ya.ru/device" and button.get_attribute("target") == "_blank"
    page.evaluate("""() => {
        Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
        document.execCommand = (name) => { if (name === "copy") window.copied = document.activeElement.value; return name === "copy"; };
        document.querySelector(".go .big").addEventListener("click", (event) => event.preventDefault());
    }""")
    button.click()
    page.wait_for_function("window.copied === 'ABCD-1234'")
    # Доступ разрешили на телефоне: страница сама идёт дальше.
    stand.cloud = dict(connected=True)
    stand.records["offload"] = dict(connected=True)
    item = stand.point("start")
    expect(item).to_contain_text("на ваш Диск")
    expect(item).to_contain_text("никуда не отправляются")
    stand.go("Начать собирать").click()
    item = stand.point("wait")
    assert stand.records["mode"] is True and stand.records["limit_mb"] == 10, stand.records
    expect(item).to_contain_text("завтра или через день-два")
    expect(item).to_contain_text("Разобрано 0 из 200")
    expect(item).to_contain_text("можно закрыть")
    expect(page.locator(".go")).to_have_count(0)
    expect(item.locator("button")).to_have_text(["Остановить сбор"])
    stand.fits()

    # Через день на другом телефоне: памяти браузера нет, записи ждут.
    stand.clips("near", False, 22)
    page.evaluate("localStorage.clear()")
    page.goto(ORIGIN + "/plugins/training")
    item = stand.point("sort")
    for extra in ("Награды", "серия", "триггер", "XP"):
        expect(item).not_to_contain_text(extra)
    stand.go("Послушать").click()
    yes, no = item.get_by_role("button", name="Да", exact=True), item.get_by_role("button", name="Нет", exact=True)
    expect(item).to_contain_text("Слышно «Джарвис», и зовут колонку?")
    assert yes.bounding_box()["height"] >= 52
    stand.fits()
    yes.click()
    expect(item).to_contain_text("Осталось 21")
    item.get_by_role("button", name="Вернуть прошлую").click()
    expect(item).to_contain_text("Осталось 22")
    no.click()
    expect(item).to_contain_text("Осталось 21")
    item.get_by_role("button", name="удалить").click()
    for left in range(20, 0, -1):
        expect(item).to_contain_text(f"Осталось {left}")
        yes.click()
    item = stand.point("wait")
    expect(item).to_contain_text("Отлично, всё разобрано")
    expect(item).to_contain_text("Разобрано 21 из 200")
    kinds = [c["kind"] for c in stand.records["clips"]]
    assert (len(kinds), kinds.count("pos"), kinds.count("false")) == (21, 20, 1), kinds

    # Раньше срока тоже можно, «Назад» возвращает к ожиданию.
    page.get_by_role("button", name="Отправить, что уже есть").click()
    stand.point("file")
    page.get_by_role("button", name="Назад").click()
    stand.point("wait")

    stand.clips("pos", True, 180)
    stand.clips("near", False, 3)
    page.reload()
    item = stand.point("file")
    expect(item).to_contain_text("домашний разговор")
    expect(item).to_contain_text("3 новые записи ещё не разобраны")
    with page.expect_download() as got:
        stand.go("Скачать файл").click()
    assert got.value.suggested_filename.startswith("jarvis-train"), got.value.suggested_filename
    item = stand.point("send")
    expect(item).to_contain_text("скрепку")
    page.reload()
    stand.point("send")
    button = stand.go("Открыть бота")
    assert button.get_attribute("href") == "https://t.me/YajarvisSupportBot?start=records"
    assert button.get_attribute("target") == "_blank"
    page.evaluate("document.querySelector('.go .big').addEventListener('click', (event) => event.preventDefault())")
    button.click()
    stand.go("Файл отправлен").click()
    expect(page.locator(".finish")).to_contain_text("Спасибо")
    expect(page.locator('[data-state="done"]')).to_have_count(6)
    stand.go("Собирать дальше").click()
    expect(stand.point("wait")).to_contain_text("Разобрано 0 из 200")
    page.goto(ORIGIN + "/plugins/training")
    item = stand.point("wait")
    item.get_by_role("button", name="Остановить сбор").click()
    stand.point("start")
    assert stand.records["mode"] is False
    stand.close()


def check_training_guide_trouble(browser, width):
    """B2, B3: без Диска, отказ Яндекса, мало места."""
    stand = TrainingStand(browser, width, "#better", max_limit_mb=18)
    page = stand.page
    stand.cloud = dict(connected=False, login=dict(error="Код устарел. Получите новый"))
    page.reload()
    expect(stand.point("disk").get_by_role("alert")).to_have_text("Код устарел. Получите новый")
    page.get_by_role("button", name="Нет Яндекс Диска?").click()
    item = stand.point("start")
    page.get_by_role("button", name="Назад").click()
    stand.point("disk")
    page.get_by_role("button", name="Нет Яндекс Диска?").click()
    stand.go("Начать собирать").click()
    stand.point("wait")
    assert stand.records["limit_mb"] == 18, stand.records
    expect(page.locator('[data-point="disk"]')).to_contain_text("лежат на колонке")
    stand.close()


def check_training_guide_word(browser, width):
    """W1-W7: своё слово от названия до включения."""
    stand = TrainingStand(browser, width, "#word")
    page = stand.page
    stand.point("word")
    stand.go("Дальше").click()
    expect(page.get_by_role("alert")).to_have_text("Введите слово или фразу")
    page.get_by_label("Слово", exact=True).fill("Пятница")
    page.keyboard.press("Enter")
    item = stand.point("say")
    expect(item).to_contain_text("Скажите «Пятница» 10 раз")
    expect(item).to_contain_text("Слушает колонка, а не телефон")
    # Музыка играет: причина видна, после паузы продолжаем с того же места.
    stand.hears = False
    stand.go("Начать запись").click()
    expect(item.get_by_role("alert")).to_contain_text("Остановите разговор или музыку")
    stand.hears = True
    stand.go("Начать запись").click()
    for title, done in (("Отойдите на два-три шага", 4), ("Позовите, как зовёте обычно", 7)):
        expect(item).to_contain_text(title)
        expect(item.locator("i.on")).to_have_count(done)
        stand.go("Продолжить").click()
    item = stand.point("talk")
    # Записи ещё не на колонке: уход спрашивает.
    page.get_by_role("button", name="Назад").click()
    question = page.locator("dialog.ask")
    question.locator("[data-no]").click()
    expect(question).to_have_count(0)
    stand.point("talk")
    stand.train_errors = ["«Фраза 2» — не слышно речи. Скажите фразу громче или подойдите ближе к колонке."]
    stand.go("Продолжить").click()
    item = stand.point("say")
    expect(item.get_by_role("alert")).to_contain_text("не слышно речи")
    expect(item.locator("i.on")).to_have_count(9)
    captures = stand.calls.count(("POST", "/api/train/wake/capture"))
    stand.hears_word = [False, True]
    stand.go("Записать ещё раз").click()
    item = stand.point("check")
    assert stand.calls.count(("POST", "/api/train/wake/capture")) == captures + 1
    stand.go("Проверить").click()
    expect(item.get_by_role("alert")).to_contain_text("не узнала")
    expect(item.get_by_role("button", name="Записать слово заново")).to_be_visible()
    stand.go("Проверить ещё раз").click()
    stand.point("enable")
    assert stand.fixture.settings["wake_profile"] == ""
    stand.go("Включить «Пятница»").click()
    finish = page.locator(".finish")
    expect(finish).to_contain_text("Готово. Скажите «Пятница»")
    expect(finish).to_contain_text("«Джарвис» тоже работает")
    assert stand.fixture.settings["wake_profile"] == "new1"
    stand.fits()
    finish.get_by_role("button", name="Закончить").click()
    expect(page.locator(".pick").nth(0)).to_contain_text("«Пятница»")
    page.get_by_role("button", name="Вернуть «Джарвис»").click()
    expect(page.locator(".pick").nth(0)).to_contain_text("«Джарвис»")
    assert stand.fixture.settings["wake_profile"] == ""
    # Записанное слово не пропало, его можно включить без новой записи.
    page.locator(".pick").nth(1).click()
    page.get_by_role("button", name="Уже записано: «Пятница»").click()
    stand.hears_word = [False]
    stand.go("Проверить").click()
    page.get_by_role("button", name="Записать слово заново").click()
    stand.point("say")
    assert ("DELETE", "/api/train/wake/profiles/new1") not in stand.calls
    stand.close()


def check_training_guide_deaf(browser, width):
    """W8-W9: колонка не слышит человека — это видно сразу, и по кругу никто не ходит."""
    stand = TrainingStand(browser, width, "#word")
    page = stand.page
    speaker = stand.state["speaker"]
    speaker["muted"] = True
    stand.fixture.routes["/api/journal"]["muted"] = True
    page.reload()
    page.get_by_label("Слово", exact=True).fill("Пятница")
    page.keyboard.press("Enter")
    item = stand.point("say")
    expect(item).to_contain_text("Микрофон колонки выключен")
    expect(item).to_contain_text("кнопку микрофона")
    expect(page.locator(".go")).to_have_count(0)
    stand.fits()
    # Кнопку нажали, страницу никто не трогал.
    speaker["muted"] = False
    stand.fixture.routes["/api/journal"]["muted"] = False
    expect(item).to_contain_text("Начать запись", timeout=12000)

    speaker["muted"] = True
    stand.fixture.routes["/api/journal"]["muted"] = True
    stand.records.update(mode=True, offload=dict(connected=True))
    page.goto(ORIGIN + "/plugins/training#better")
    page.reload()
    expect(stand.point("wait")).to_contain_text("Микрофон колонки выключен")

    speaker["muted"] = False
    stand.fixture.routes["/api/journal"]["muted"] = False
    page.goto(ORIGIN + "/plugins/training#word")
    page.reload()
    page.get_by_label("Слово", exact=True).fill("Пятница")
    page.keyboard.press("Enter")
    item = stand.point("say")
    expect(item).not_to_contain_text("Микрофон колонки выключен")
    for button in ("Начать запись", "Продолжить", "Продолжить"):
        stand.go(button).click()
    stand.point("talk")
    quiet = "«Фраза 1» — не слышно речи. Скажите фразу громче или подойдите ближе к колонке. Ещё не подошли: "
    stand.train_errors = [quiet + "2, 3, 4, 5, 6, 7, 8, 9, 10.", quiet.replace("1", "3") + "7."]
    stand.go("Продолжить").click()
    item = stand.point("say")
    expect(item).to_contain_text("Колонка вас почти не слышит")
    expect(item).to_contain_text("Подойдите")
    expect(item).not_to_contain_text("2, 3, 4")
    expect(item.locator("i.on")).to_have_count(0)
    capture = ("POST", "/api/train/wake/capture")
    before = stand.calls.count(capture)
    stand.go("Записать заново").click()
    expect(item).to_contain_text("Скажите «Пятница» ещё 2 раза")
    assert stand.calls.count(capture) == before + 10, stand.calls.count(capture) - before
    expect(item.locator("i.on")).to_have_count(8)
    stand.go("Записать ещё раз").click()
    stand.point("check")
    assert stand.calls.count(capture) == before + 12
    stand.close()


def check_training_guide_own(browser, width):
    """B8: своя модель дообучается на колонке, боту ничего не предлагаем."""
    stand = TrainingStand(browser, width, "#better")
    page = stand.page
    stand.clips("pos", True, 28)
    stand.clips("false", True, 2)
    stand.own_word(mode=True)
    stand.point("refine")
    expect(page.locator("main")).not_to_contain_text("бот")
    stand.go("Собирать дальше").click()
    stand.point("wait")
    stand.clips("false", True, 1)
    page.reload()
    stand.go("Дообучить").click()
    stand.point("enable")
    stand.go("Проверить").click()
    stand.go("Включить").click()
    expect(page.locator(".finish")).to_contain_text("новая модель включена")
    assert stand.fixture.settings["wake_profile"] == "new2", stand.fixture.settings["wake_profile"]
    stand.go("Закончить").click()
    expect(page.locator(".pick")).to_have_count(2)
    stand.close()


TRAINING_GUIDE = (check_training_guide_start, check_training_guide_better, check_training_guide_batch, check_training_guide_trouble,
                  check_training_guide_word, check_training_guide_deaf, check_training_guide_own)


def check_wake_training(browser, width):
    fixture = Fixture()
    fixture.routes["/api/train/wake/profiles"]["training"] = True
    fixture.settings["training_records"] = True
    fixture.routes["/api/train/records"] = dict(clips=[], counts={}, mode=False, voice_review=False, limit_mb=5, max_limit_mb=100, used_kb=0)
    page = browser.new_page(viewport=dict(width=width, height=840), service_workers="block")
    page.set_default_timeout(8000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    # Паузы перед записью в тесте не нужны
    page.add_init_script("const wait = setTimeout; window.setTimeout = (f, ms, ...a) => wait(f, ms === 700 ? 0 : ms, ...a)")
    page.route("**/*", fixture.intercept)
    page.route("**/api/train/wake/capture", lambda route: route.fulfill(body=b"\0" * 102400, content_type="application/octet-stream"))
    replies = ["«Фраза 2» — не слышно речи. Скажите фразу громче или подойдите ближе к колонке. Ещё не подошли: 5."]
    page.route("**/api/train/wake/train?*", lambda route: route.fulfill(status=400, json=dict(error=replies[0])))
    page.goto(ORIGIN + "/plugins/training#all")
    record = page.locator("#wake-record")
    for done in range(1, 14):
        record.click()
        page.get_by_text(f"Записи · {done} из 13").wait_for()
    page.locator("#wake-train").click()
    # Видна причина и все неудачные записи, выбрана первая из них
    alert = page.locator("section [role=alert]")
    expect(alert).to_contain_text(replies[0])
    expect(alert).to_contain_text("Остальные записи сохранены.")
    expect(page.get_by_label("Запись для прослушивания")).to_have_value("1")
    page.get_by_role("button", name="Перезаписать").click()
    expect(alert).to_have_count(0)
    # Счётчик ниже считает другие записи, и панель об этом говорит; сами записи без вопроса не теряются (#295).
    expect(page.get_by_text("Десять записей из «Новой фразы» сюда не попадают", exact=False)).to_be_visible()
    expect(page.get_by_text("записи хранятся только в этой вкладке", exact=False)).to_be_visible()
    page.evaluate("document.querySelector('a[href=\"/plugins\"]').click()")
    question = page.locator("dialog.ask")
    question.locator("[data-no]").click()
    expect(question).to_have_count(0)
    page.get_by_text("Записи · 13 из 13").wait_for()
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    assert not errors, errors
    page.close()


def check_calibration(browser):
    fixture = Fixture()
    fixture.settings["led"]["auto_brightness"] = False
    page = browser.new_page(viewport=dict(width=320, height=840), service_workers="block")
    page.route("**/*", fixture.intercept)
    page.goto(ORIGIN + "/speaker#light")
    dark = page.locator("#led-calibration-dark")
    expect(dark).to_be_visible()
    # Ten readings over 4.5s, with no background polling mixed into the sample.
    page.evaluate("Object.defineProperty(document, 'hidden', { value: true, configurable: true })")
    samples = [1, 3] * 5
    def read_sensor(route):
        route.fulfill(json=dict(light_sensor=True, ambient=dict(lux=samples.pop(), percent=None)))
    page.route("**/api/leds/lamp", read_sensor)
    def saves(req):
        return req.url.endswith("/api/settings") and req.method == "PUT"
    with page.expect_request(saves, timeout=10000) as captured:
        dark.click()
    assert not samples
    assert captured.value.post_data_json == {"led": {"brightness_calibration": {"dark": 2}}}
    expect(dark).to_be_enabled()
    with page.expect_request(saves) as reset:
        page.get_by_role("button", name="Сброс", exact=True).click()
    assert reset.value.post_data_json == {"led": {"brightness_calibration": None}}
    page.close()


def check_lite2_display(browser, width):
    fixture = Fixture()
    state = fixture.routes["/api/state"]["speaker"]
    state.update(model_id="lite2", display_animation=False, clock_display=True)
    fixture.settings["led"].update(eyes=True, eye_style="small")
    page = browser.new_page(viewport=dict(width=width, height=840), service_workers="block")
    page.route("**/*", fixture.intercept)
    page.goto(ORIGIN + "/speaker#light")
    style = page.locator("#lite2-eye-style")
    expect(style).to_be_visible()
    with page.expect_request(lambda r: r.url.endswith("/api/settings") and r.method == "PUT") as change:
        style.select_option("big")
    assert change.value.post_data_json == {"led": {"eye_style": "big"}}
    expect(style).to_have_value("big")
    state.update(model_id="mini3")
    page.reload()
    expect(page.locator("#led-auto-brightness")).to_be_visible()
    expect(style).to_have_count(0)
    page.close()


def check_review_layout(browser, width):
    import io
    import wave

    fixture = Fixture()
    fixture.settings["training_records"] = True
    fixture.routes["/api/train/wake/profiles"]["training"] = True
    data = io.BytesIO()
    with wave.open(data, "wb") as wav:
        wav.setparams((1, 2, 16000, 0, "NONE", ""))
        wav.writeframes(bytes(4 * 32000))
    clip = dict(kind="near", name="test_t3000.wav", trigger_ms=3000, time="2026-01-01T12:00:00Z", size=len(data.getvalue()))
    fixture.routes["/api/train/records"] = dict(clips=[clip], counts={"near": 1}, mode=False,
        voice_review=False, limit_mb=5, max_limit_mb=100, used_kb=125)
    page = browser.new_page(viewport=dict(width=width, height=840), service_workers="block")
    page.route("**/*", fixture.intercept)
    page.route("**/api/train/records/clip?*", lambda r: r.fulfill(body=data.getvalue(), content_type="audio/wav"))
    page.goto(ORIGIN + "/plugins/training#all")
    for item in (page.get_by_role("button", name=re.compile("^Награды ")), page.get_by_text("Старт с 1.5 с", exact=False)):
        expect(item).to_be_visible()
        assert item.evaluate("""el => {
            const b = el.getBoundingClientRect();
            if (b.left < 0 || b.right > innerWidth || el.scrollWidth > el.clientWidth + 1) return false;
            for (let p = el.parentElement; p; p = p.parentElement) {
                if (getComputedStyle(p).overflowX === 'visible') continue;
                const r = p.getBoundingClientRect();
                if (b.left < r.left - 1 || b.right > r.right + 1) return false;
            }
            return true;
        }"""), (width, item.inner_text())
    page.close()


def check_vpn(browser, width):
    fixture = Fixture()
    fixture.routes["/api/plugins"]["installed"].append(dict(id="vpn", name="VPN", kind="rust", version="0.4.0",
        enabled=True, official=True, running=True, description="VPN", icon="shield", settings=[], values={}))
    page = browser.new_page(viewport=dict(width=width, height=640), service_workers="block")
    page.set_default_timeout(6000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.route("**/*", fixture.intercept)
    saved = []
    def save(route):
        assert route.request.method == "PUT"
        saved.append(route.request.post_data_json["link"])
        fixture.routes["/api/state"]["vless"] = dict(set=True, name="WireGuard", security="WireGuard", handshake=True)
        route.fulfill(json={"ok": True})
    page.route("**/api/vless", save)
    page.goto(ORIGIN + "/plugins/vpn")
    page.locator(".vpn-choices").get_by_text("WireGuard / AmneziaWG", exact=True).click()
    field = page.locator("#wg-file")
    def select(raw):
        field.set_input_files(dict(name="local.conf", mimeType="text/plain", buffer=raw))
        page.locator(".vpn-page .btn.primary").first.click()
    select(b"wrong header")
    expect(page.locator(".vpn-page [role=alert]")).to_contain_text("[Interface]")
    assert saved == []
    sample = b"# fixture\n[Interface]\nPrivateKey = synthetic-value\n[Peer]\n"
    with page.expect_response("**/api/vless"):
        select(sample)
    assert saved == [sample.decode().strip()]
    expect(page.locator(".vpn-page").first).to_contain_text("Сервер подтвердил")
    assert "synthetic-value" not in page.content()
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    page.locator(".vpn-choices").get_by_text("Подписки", exact=True).click()
    expect(page.locator("main")).to_contain_text("Серверы VPN")
    label = page.locator(".vpn-subs").get_by_text("Добавить", exact=True)
    for name in ("Ссылки", "Подписка"):
        page.get_by_role("tab", name=name, exact=True).click()
        expect(label).to_be_visible()
        assert label.evaluate("""el => {
            const range = document.createRange();
            range.selectNodeContents(el);
            const rects = range.getClientRects();
            return rects.length === 1 && rects[0].left >= 0 && rects[0].right <= innerWidth
                && document.documentElement.scrollWidth <= innerWidth;
        }"""), (width, name)
    page.locator(".vpn-choices").get_by_text("Ссылка", exact=True).click()
    expect(page.locator("#vless")).to_have_value("")
    assert not errors, errors
    page.close()


def check_profile_voices(browser, width):
    fixture = Fixture()
    state = fixture.routes["/api/state"]
    catalog = Path(__file__).resolve().parents[1] / "jarvis/core/src/catalog.json"
    state.update(json.loads(catalog.read_text(encoding="utf-8")))
    state["plugins"]["enabled"].extend(["chatgpt", "openai"])
    state["profiles"][0].update(backend_model="gpt-6-luna", effort="none")
    fixture.routes["/api/wake-replies"] = dict(ready=12, total=12, engine="gemini", voice="Puck")
    fixture.routes["/api/gemini/voices"] = dict(voices=[
        dict(id="puck", name="Puck", lang="en-US"),
        dict(id="ru-ru-concierge-1", name="Консьерж", lang="ru-RU"),
        dict(id="ko-kr-commercial-4", name="Commercial 4", lang="ko-KR"),
    ])
    mobile = width <= 860
    page = browser.new_page(viewport=dict(width=width, height=840), has_touch=mobile,
                            is_mobile=mobile, service_workers="block")
    page.set_default_timeout(6000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.route("**/*", fixture.intercept)
    page.goto(ORIGIN + "/profiles/demo")
    tabs = page.locator(".profile-tabs")
    tabs.get_by_text("Голос", exact=True).click()
    voices = page.locator("#voices")
    choices = voices.locator("select")
    more = voices.get_by_role("button", name="Другие голоса")
    modal = page.locator('dialog[aria-labelledby="gemini-catalog-title"]')
    expect(choices).to_have_count(0)
    expect(voices.locator('[data-play="Puck"]')).to_be_visible()
    more.click()
    expect(modal.get_by_role("button", name="Послушать голос Puck", exact=True)).to_have_count(1)
    expect(modal.get_by_role("button", name="Послушать голос Консьерж", exact=True)).to_have_count(1)
    modal.get_by_label("Поиск голоса по описанию").fill("commercial")
    modal.get_by_role("button", name="В понравившиеся Commercial 4").click()
    expect(modal.get_by_role("button", name="Убрать из понравившихся Commercial 4")).to_be_enabled()
    modal.get_by_role("button", name="Выбрать", exact=True).click()
    expect(choices).to_have_value("ko-kr-commercial-4")
    expect(voices.locator('[data-play="ko-kr-commercial-4"]')).to_have_count(1)
    fallback = page.locator("#p-voice-fallback")
    expect(fallback.locator('option[value*="-"]')).to_have_count(0)
    fallback.select_option("Kore")
    with page.expect_request("**/api/profile") as save:
        page.locator("#p-save").click()
    profile = save.value.post_data_json
    assert profile["voice"] == "ko-kr-commercial-4" and profile["voice_fallback"] == "Kore"
    voices.get_by_role("button", name="Убрать из понравившихся Commercial 4").click()
    expect(choices).to_have_count(0)
    expect(voices.locator('[data-play="ko-kr-commercial-4"]')).to_be_visible()
    page.route("**/api/gemini/voices", lambda r: r.fulfill(status=503, json={"error": "Нет связи"}))
    more.click()
    expect(modal.get_by_role("alert")).to_contain_text("встроенные голоса")
    modal.get_by_label("Поиск голоса по описанию").fill("charon")
    modal.get_by_role("button", name="Выбрать", exact=True).click()
    expect(voices.locator('[data-play="Charon"]')).to_be_visible()
    expect(fallback).to_have_value("Kore")
    tabs.get_by_text("Модель", exact=True).click()
    page.locator("#p-engine").select_option("chatgpt")
    expect(page.locator("#p-priority, #p-effort option[value=none]")).to_have_count(0)
    expect(page.locator("#p-effort")).to_have_value("low")
    tabs.get_by_text("Голос", exact=True).click()
    expect(choices).to_have_value("cove")
    expect(choices.locator("option")).to_have_count(23)
    choices.select_option("aube")
    with page.expect_request("**/api/preview") as preview:
        voices.locator('[data-play="aube"]').click()
    assert preview.value.post_data_json["engine"] == "chatgpt"
    assert preview.value.post_data_json["voice"] == "aube"
    expect(page.locator("#p-voice-fallback")).to_have_count(0)
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    tabs.get_by_text("Модель", exact=True).click()
    page.locator("#p-engine").select_option("openai")
    expect(page.locator("#p-priority, #p-effort option[value=none]")).to_have_count(2)
    assert not errors, errors
    page.close()


def check_equalizer(page):
    bands = page.locator('[role="slider"][aria-orientation="vertical"]')
    expect(bands).to_have_count(9)
    first = bands.first
    preset = page.locator("#music-tone")
    preset.select_option(label="Рок")
    expect(first).to_have_attribute("aria-valuenow", "4")
    with page.expect_request(lambda r: r.url.endswith("/api/settings") and r.method == "PUT") as change:
        first.press("ArrowUp")
    assert change.value.post_data_json == dict(sound=dict(bands=[5, 3, 1, -1, -1, 1, 2, 3, 3]))
    title = page.locator("#preset-name")
    title.fill("Вечер")
    page.locator("form").filter(has=title).get_by_role("button", name="Сохранить", exact=True).click()
    delete = page.get_by_role("button", name="Удалить пресет — Вечер")
    expect(delete).to_be_visible()
    delete.click()
    expect(delete).to_have_count(0)
    preset.select_option(label="Ровно")
    expect(first).to_have_attribute("aria-valuenow", "0")


def check_wake_keyboard(page, fixture):
    previous = page.locator("#speaker-wake_reply_enabled")
    reply = page.locator("#wake-reply-sound")
    changes = []

    def record(req):
        if req.method == "PUT" and req.url.endswith("/api/settings"):
            changes.append(req.post_data_json)

    page.on("request", record)
    previous.focus()
    page.keyboard.press("Tab")
    expect(reply).to_be_focused()
    expect(reply).to_have_value("alice")
    page.keyboard.press("Enter")
    menu = page.locator(".sm-panel")
    expect(menu).to_be_visible()
    assert reply.evaluate("el => el.size <= 1"), "The field must not expand next to the menu"
    page.keyboard.press("ArrowUp")
    expect(menu.locator("[data-active]")).to_have_text("Голосом («угу»)")
    page.keyboard.press("Escape")
    expect(menu).to_have_count(0)
    expect(reply).to_be_focused()
    expect(reply).to_have_value("alice")
    assert reply.evaluate("el => getComputedStyle(el).outlineStyle !== 'none'")
    page.keyboard.press("Shift+Tab")
    expect(previous).to_be_focused()
    assert changes == [] and fixture.settings["wake_reply_sound"] == "alice"

    # A second Enter confirms the draft exactly once.
    page.keyboard.press("Tab")
    page.keyboard.press("Enter")
    expect(menu).to_be_focused()
    page.keyboard.press("ArrowUp")
    assert changes == []
    with page.expect_response(lambda r: r.url.endswith("/api/settings") and r.request.method == "PUT"):
        page.keyboard.press("Enter")
    expect(reply).to_be_enabled()
    expect(reply).to_have_value("voice")
    assert changes == [{"wake_reply_sound": "voice"}]
    changes.clear()
    check = page.locator("#speaker-wake_cloud_check")
    expect(check).not_to_be_checked()
    check.locator("..").click()
    consent = page.locator("dialog.ask[open]")
    expect(consent).to_contain_text("звук из комнаты")
    expect(consent).to_contain_text("квоту")
    consent.locator("[data-no]").click()
    expect(check).not_to_be_checked()
    assert changes == []
    check.locator("..").click()
    consent.locator("[data-yes]").click()
    expect(check).to_be_checked()
    expect(check).to_be_enabled()
    check.locator("..").click()
    expect(check).not_to_be_checked()
    assert changes == [{"wake_cloud_check": True}, {"wake_cloud_check": False}]
    page.remove_listener("request", record)


def long_home():
    """Умный дом с длинными именами и лампой, у которой Home Assistant повторяет эффекты."""
    long_name = "Выключатель коридорный двухклавишный у входной двери " * 2
    lamp = dict(entity_id="light.lamp", name="Лампа", auto_kind="light", state="on", area="Зал", device_id="d1",
                attributes=dict(effect="Rainbow", effect_list=["Rainbow", "Rainbow", "Solid", "Solid", ""],
                                supported_color_modes=["rgb"], brightness=120))
    keys = [dict(entity_id=f"switch.key_{i}", name=f"{long_name}клавиша{'длинноеслово' * 5}{i}", state="on", area="Коридор",
                 device_id="d2", attributes={}) for i in range(1, 3)]
    rule = dict(id="r1", entity_id="automation.r1", name="Цвет лампы", state="on", editable=True, editable_visual=True,
                triggers=[dict(kind="phrases", phrases=["включи радугу"])], conditions=[],
                steps=[dict(kind="service", service="light.turn_on", entity_id="light.lamp", data=dict(effect="Rainbow"))])
    return dict(entities=[lamp, *keys], areas=["Зал", "Коридор"], split_devices=[], live=True,
                devices=dict(d1=dict(name="Лампа"), d2=dict(name=long_name))), dict(editable=True, automations=[rule], rooms=[])


def check_reports_0118(browser, width):
    """Ошибки из чата и GitHub после 0.11.7."""
    fixture = Fixture()
    state = fixture.routes["/api/state"]
    catalog = Path(__file__).resolve().parents[1] / "jarvis/core/src/catalog.json"
    state.update(json.loads(catalog.read_text(encoding="utf-8")))
    mobile = width <= 860
    page = browser.new_page(viewport=dict(width=width, height=840), has_touch=mobile, is_mobile=mobile, service_workers="block")
    page.set_default_timeout(6000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.route("**/*", fixture.intercept)
    failed = []

    def part(name):
        def run(body):
            try:
                body()
                assert not errors, errors
            except Exception as error:
                failed.append(f"{name}: {str(error).strip()[:400]}")
            errors.clear()
        return run

    @part("текстовая модель Gemini")
    def gemini_text_model():
        page.goto(ORIGIN + "/profiles/demo")
        page.locator(".profile-tabs").get_by_text("Модель", exact=True).click()
        select = page.locator("#p-gemini-text")
        expect(select.locator("option")).to_have_text(
            ["Автоматически", "Gemini 3.8 Flash", "Gemini 3.6 Flash", "Gemini 3.5 Flash",
             "Gemini 3.5 Flash-Lite", "Gemini 3.1 Flash-Lite", "Gemini 2.5 Flash"])
        expect(select).to_have_value("")
        select.select_option("gemini-3.5-flash-lite")
        with page.expect_request("**/api/profile") as save:
            page.locator("#p-save").click()
        assert save.value.post_data_json["llm_model"] == "gemini-3.5-flash-lite", save.value.post_data_json
        # Чужая модель от прежнего движка в Gemini не уходит (#81).
        state["profiles"][0].update(llm_model="gpt-6-luna", backend_model="gpt-6-luna")
        page.goto(ORIGIN + "/profiles/demo")
        page.locator(".profile-tabs").get_by_text("Модель", exact=True).click()
        expect(select).to_have_value("")
        select.select_option("gemini-3.8-flash")
        select.select_option("")
        page.locator("#p-single-reply").select_option("asked")
        with page.expect_request("**/api/profile") as save:
            page.locator("#p-save").click()
        body = save.value.post_data_json
        assert body["llm_model"] == "" and body["single_reply"] and body["listen_if_asked"], body
        state["profiles"][0].update(llm_model="", backend_model="")

    @part("повтор напоминания")
    def reminder_repeat():
        fixture.settings["reminder_repeat"] = True
        page.goto(ORIGIN + "/#reminders")
        sheet = page.locator("dialog.schedule-sheet[open]")
        sheet.locator('.tabs button:has-text("Напоминания")').click()
        repeat = sheet.locator("#reminder-repeat")
        expect(sheet).to_contain_text("Говорить дважды")
        with page.expect_request(lambda r: r.method == "PUT" and r.url.endswith("/api/settings")) as save:
            repeat.press("Space")
        assert save.value.post_data_json == dict(reminder_repeat=False)
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")

    @part("проверка связи на странице VPN")
    def vpn_net():
        fixture.routes["/api/plugins"]["installed"].append(dict(id="vpn", name="VPN", kind="rust", version="0.4.1",
            enabled=True, official=True, running=True, description="VPN", icon="shield", settings=[], values={}))
        fixture.routes["/api/test/net"] = {}
        page.goto(ORIGIN + "/plugins/vpn")
        page.locator("#vpn-net-test").click()
        row = page.locator("#net-res .nr").first
        row.locator("b").wait_for()
        gap = row.evaluate("""row => {
            const box = row.getBoundingClientRect(), text = row.querySelector('b').getBoundingClientRect();
            const css = getComputedStyle(row);
            const plate = css.backgroundColor !== 'rgba(0, 0, 0, 0)' || parseFloat(css.borderLeftWidth) > 0;
            return { plate, left: text.left - box.left };
        }""")
        assert not gap["plate"] or gap["left"] >= 8, gap

    @part("кнопка выбора колонок в плеере")
    def output_button():
        fixture.routes["/api/audio-bridge/outputs"] = dict(available=True, online_count=2, active_label="Паша и Маша в большой гостиной",
            local_name="Паша", outputs=[dict(id="station", kind="station", label="Паша", online=True, active=True),
                                        dict(id="house:1", house_id="1", kind="house", label="Маша", online=True, active=True)])
        page.goto(ORIGIN + "/player")
        button = page.get_by_role("button", name="Выбрать колонки для вывода музыки")
        button.wait_for()
        same = page.evaluate("""() => {
            const mine = document.querySelector('[aria-label="Выбрать колонки для вывода музыки"]');
            const other = [...mine.parentElement.querySelectorAll('.cbtn')].find(b => b !== mine && b.querySelector('svg'));
            const box = el => { const r = el.getBoundingClientRect(); return [Math.round(r.width), Math.round(r.height)]; };
            return { icon: box(mine.querySelector('svg')), otherIcon: box(other.querySelector('svg')),
                     height: box(mine)[1], otherHeight: box(other)[1], over: mine.getBoundingClientRect().right - innerWidth,
                     wide: document.querySelector('#plh').scrollWidth - document.querySelector('#plh').clientWidth };
        }""")
        assert same["icon"] == same["otherIcon"], same
        assert abs(same["height"] - same["otherHeight"]) <= 1, same
        assert same["over"] <= 0 and same["wide"] <= 1, same

    @part("узнавание по голосу живёт в разделе «Люди»")
    def voices_moved():
        state["yandex_music"] = dict(configured=True, accounts=[dict(id="1", name="Паша")], active_id="1", set=True)
        page.goto(ORIGIN + "/plugins/yandex-music")
        page.locator(".ym-accounts").wait_for()
        assert page.locator("#ym-bio-enabled").count() == 0
        person = dict(id="v1", name="Аня", profile_id="", samples=1, sample_ids=["s1"], recognize=True, memory=True, auto_assistant=False)
        people = dict(voiceprints=[person], assistants=[], active="demo", max_samples=5, people_mode=False)
        fixture.routes["/api/people"] = people
        # Память по людям по умолчанию выключена: переключатель человека честно говорит, где её включить (#356, #410).
        page.goto(ORIGIN + "/people")
        page.wait_for_url("**/people/v1")
        assert page.locator("#side #people, #side #add-person").count() == 0
        toggle = page.locator("#person-memory-toggle")
        expect(toggle).to_be_disabled()
        expect(toggle).not_to_be_checked()
        expect(page.locator('main a[href="/memory"]').first).to_be_visible()
        people["people_mode"] = True
        page.reload()
        expect(toggle).to_be_enabled()
        expect(toggle).to_be_checked()
        # На десктопе «Люди» живут в настройках, закрепляются в левом меню и переключаются между позицией под «Умным домом» и под «Ассистентами».
        if width >= 861:
            assert page.locator('.preferences a[href="/people"]').count() >= 1
            pin_btn = page.locator('.preferences .pref-row:has(a[href="/people"]) .pin-section')
            pin_btn.click()
            expect(page.locator('#side a.pinned-setting[href="/people?pin"]')).to_be_visible()
            nav_pos = lambda: page.evaluate("""() => {
                const nav = [...document.querySelectorAll('#side .nav > a')];
                return {
                    home: nav.findIndex(a => a.getAttribute('href') === '/home-assistant'),
                    people: nav.findIndex(a => a.getAttribute('href') === '/people?pin'),
                    addProf: nav.findIndex(a => a.id === 'add-profile'),
                };
            }""")
            pos_top = nav_pos()
            assert pos_top["home"] < pos_top["people"] < pos_top["addProf"], pos_top
            page.locator('.preferences .pin-pos button', has_text="Под «Ассистентами»").click()
            pos_bot = nav_pos()
            assert pos_bot["people"] > pos_bot["addProf"], pos_bot
            page.evaluate("localStorage.removeItem('yajarvis.nav.pinned'); localStorage.removeItem('yajarvis.nav.pinPos')")
            page.reload()

    home, rules = long_home()
    state["home_assistant"] = dict(configured=True, url="http://ha.test:8123")
    fixture.routes["/api/home-assistant/panel"] = home
    fixture.routes["/api/home-assistant/automations"] = rules
    fixture.routes["/api/home"] = dict(devices=[], scenarios=[], zigbee={})

    @part("устройства Home Assistant в виджете главной")
    def home_widget_ha():
        placement = dict(id="smart_home", kind="builtin", enabled=True, size="md", col=1, row=1, w=6, h=4)
        layout = state["panel"]["home"]
        layout.update(widgets=[placement], mobile_widgets=[placement])
        home["entities"].append(dict(entity_id="light.hidden", name="Скрытая лампа", state="on", excluded=True, attributes={}))
        try:
            page.goto(ORIGIN + "/")
            widget = page.locator(".hw-home")
            tile = widget.locator(".hw-tile", has_text="Лампа")
            tile.first.wait_for()
            expect(widget).not_to_contain_text("Скрытая лампа")
            with page.expect_request(lambda r: r.method == "POST" and r.url.endswith("/api/home-assistant/control")) as press:
                tile.first.click()
            assert press.value.post_data_json == dict(entity_id="light.lamp", action="turn_off")
        finally:
            home["entities"].pop()
            layout.update(widgets=[], mobile_widgets=[])

    @part("карточка Home Assistant с длинными именами")
    def long_tiles():
        page.goto(ORIGIN + "/home-assistant")
        tile = page.locator(".tile:has(.gangs)")
        tile.wait_for()
        over = tile.evaluate("""tile => [...tile.querySelectorAll('.gang-row, .gang-sw, .name')].map(el =>
            el.getBoundingClientRect().right - tile.getBoundingClientRect().right).filter(d => d > 0)""")
        assert over == [], over
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")

    @part("умный дом уходит за край плавно")
    def home_fades():
        page.goto(ORIGIN + "/home-assistant")
        page.locator(".tile:has(.gangs)").wait_for()
        view = page.locator("#view")
        if width <= 860:
            return
        size = page.viewport_size
        page.set_viewport_size(dict(width=width, height=360))
        def edges(top, bottom):
            page.wait_for_function("""([top, bottom]) => {
                const style = getComputedStyle(document.querySelector('#view'));
                return style.maskImage.includes('linear-gradient') && style.scrollbarWidth === 'none' &&
                    (parseFloat(style.getPropertyValue('--fade-top')) > 0) === top &&
                    (parseFloat(style.getPropertyValue('--fade-bottom')) > 0) === bottom;
            }""", arg=[top, bottom])
        edges(False, True)
        assert page.evaluate("document.documentElement.scrollHeight <= innerHeight"), "вместе со страницей едет всё окно"
        view.evaluate("v => v.scrollTop = 80")
        edges(True, True)
        view.evaluate("v => v.scrollTop = v.scrollHeight")
        edges(True, False)
        page.set_viewport_size(size)

    @part("окно устройства Zigbee поверх всей панели")
    def zigbee_sheet():
        fixture.routes["/api/home"] = dict(supported=True, devices=[dict(id="z1", ieee="00", name="Торшер", room="Спальня",
            kind="light", state=dict(on=True, brightness=40), endpoints=[dict(id=1, inputs=[6, 8])])], scenarios=[], zigbee=dict(running=True))
        page.goto(ORIGIN + "/home-assistant")
        card = page.get_by_role("button", name="Настроить: Торшер")
        card.wait_for()
        card.click()
        sheet = page.locator("dialog.sheet[open]", has_text="Торшер")
        expect(sheet).to_be_visible()
        assert sheet.evaluate("d => d.matches(':modal')")
        box = sheet.bounding_box()
        assert box["x"] >= 0 and box["x"] + box["width"] <= width
        page.keyboard.press("Escape")
        expect(sheet).to_have_count(0)
        fixture.routes["/api/home"] = dict(devices=[], scenarios=[], zigbee={})

    @part("повторы эффектов в карточке лампы")
    def lamp_effects():
        page.goto(ORIGIN + "/home-assistant")
        page.get_by_role("button", name="Настроить: Лампа").first.click()
        expect(page.locator("#dev-effect option")).to_have_text(["Rainbow", "Solid"])

    @part("повторы эффектов в редакторе правил")
    def rule_effects():
        page.goto(ORIGIN + "/home-assistant")
        edit = page.locator(".ha-scen button:has-text('Изменить')")
        if not edit.is_visible():
            page.locator(".scen summary, .scen button").first.click()
        edit.click()
        choice = page.get_by_label("Эффект лампы")
        expect(choice.locator("option")).to_have_text(["Rainbow", "Solid"])
        # Правка шага не роняет страницу и попадает в сохранение.
        choice.select_option("Solid")
        expect(choice).to_have_value("Solid")
        assert "Internal Error" not in page.locator("main").inner_text()

    @part("цвет ассистента при выключенной подсветке")
    def profile_color_uses_global_switch():
        fixture.settings["led"]["enabled"] = False
        page.goto(ORIGIN + "/profiles/demo")
        expect(page.locator("#p-color")).to_be_visible()
        expect(page.get_by_text("Подсветка во время разговора выключена", exact=False)).to_be_visible()
        fixture.settings["led"]["enabled"] = True
        page.goto(ORIGIN + "/profiles/demo")
        expect(page.locator("#p-color")).to_be_visible()
        expect(page.get_by_text("Подсветка во время разговора выключена", exact=False)).to_have_count(0)

    page.close()
    assert not failed, (width, failed)


def check(browser, width):
    check_reports_0118(browser, width)
    check_profile_voices(browser, width)
    check_system_sounds(browser, width)
    check_wifi_manager(browser, width)
    check_wifi_add(browser, width)
    check_wifi_policy(browser, width)
    check_wake_training(browser, width)
    for check_guide in TRAINING_GUIDE:
        check_guide(browser, width)
    check_review_layout(browser, width)
    check_lite2_display(browser, width)
    if width == 320:
        check_calibration(browser)
    check_vpn(browser, width)
    fixture = Fixture()
    errors = []
    mobile = width <= 860
    page = browser.new_page(viewport=dict(width=width, height=800), has_touch=mobile,
                            is_mobile=mobile, service_workers="block")
    page.set_default_timeout(5000)
    page.set_default_navigation_timeout(20000)
    page.route("**/*", fixture.intercept)
    page.on("pageerror", lambda e: errors.append(str(e)))

    def layout():
        page.locator("#view h1").first.wait_for(state="attached")
        page.evaluate("document.fonts.ready")
        page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
        assert not page.locator("main.enter").count(), "Route applied an entrance animation"
        assert "Internal Error" not in page.locator("main").inner_text(), page.url
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), (width, page.url)
        assert not errors, (page.url, errors)

    def visit(path):
        page.goto(ORIGIN + path)
        layout()

    def click(selector):
        page.locator(selector).first.click()
        layout()

    def check_volume():
        meter = page.locator("#np-vol .jelly").first
        meter.wait_for()
        assert meter.locator(".j-track").bounding_box()["height"] == 3, page.url
        assert meter.bounding_box()["height"] >= (44 if mobile else 32), page.url
        assert meter.locator(".j-thumb").evaluate("el => el.offsetWidth") <= 12, page.url

    overview = fixture.routes["/api/speaker/house"]
    overview["name"] = "Паша"
    fixture.routes["/api/state"]["sys"]["uptime_s"] = 20 * 3600 + 3 * 60
    visit("/")
    page.locator("#home-chat").wait_for()
    expect(page.locator("#home-sub")).to_have_text("Паша · Яндекс Станция Миди · в работе 20 ч 3 мин")
    expect(page).to_have_title(overview["name"] + " · Джарвис")
    overview["name"] = "Колонка"
    expect(page).to_have_title("Джарвис")
    overview["name"] = "Миди"
    expect(page).to_have_title("Миди · Джарвис")
    del fixture.routes["/api/state"]["sys"]["uptime_s"]
    check_volume()
    expect(page.get_by_role("slider", name="Громкость колонки")).to_have_attribute("aria-valuenow", "55")
    expect(page.locator("#np-vol #vol-big")).to_have_text("55%")
    expect(page.locator("#kpis .kpi")).to_have_count(5)
    expect(page.locator("#kpis svg.spark:visible")).to_have_count(5)
    assert page.locator("#kpis svg.spark").evaluate_all("""charts => charts.every(chart => {
        const card = chart.parentElement;
        const rect = chart.getBoundingClientRect();
        return Math.abs(rect.width - card.clientWidth) <= 1 &&
            Math.abs(rect.left - card.getBoundingClientRect().left - card.clientLeft) <= 1 &&
            getComputedStyle(chart).maskImage === 'none';
    })""")
    expect(page.locator("#k-jarvis b")).to_have_text("6")
    assert not page.locator("#kpis :is(.meta,.tip,.kbar,[data-tip])").count()
    assert page.locator("#k-wifi .spark .l").get_attribute("d").count("L") == 3
    expect(page.locator("#k-disk")).to_have_count(0)
    if mobile:
        assert page.locator("#k-wifi").bounding_box()["width"] > page.locator("#k-temp").bounding_box()["width"] * 1.5
    else:
        assert page.locator("#k-wifi").bounding_box()["width"] <= page.locator("#k-temp").bounding_box()["width"] + 1
    for selector in ("#feed", "#hlogbox"):
        assert page.locator(selector).evaluate("e=>getComputedStyle(e).scrollbarWidth==='none' && getComputedStyle(e).overflowY==='auto'")
    assert page.locator("#hlogs").evaluate("e=>getComputedStyle(e).overflowY==='hidden' || getComputedStyle(e).scrollbarWidth==='none'")
    if mobile:
        assert page.locator("#home-chat").bounding_box()["height"] >= 430
        assert page.locator("#kpis").bounding_box()["y"] > page.locator("#hlogs").bounding_box()["y"]
    for selector in ("#kpis", "#np", "#np-vol", "#hlogs", "#k-wifi", ".add-timer", ".add-alarm", ".add-reminder"):
        page.locator(selector).first.wait_for()
    assert not page.locator("main .station").count()
    assert not page.locator(".shortcuts,#np-vol button,.agenda-head,.agenda .event").count()
    player = page.locator(".music-panel").bounding_box()
    agenda = page.locator(".agenda").bounding_box()
    assert player["y"] + player["height"] <= agenda["y"] and abs(player["x"]-agenda["x"]) <= 1
    assert page.locator(".agenda .create button").count() == 3
    page.locator(".agenda .none", has_text="Сейчас ничего нет").wait_for()
    assert page.locator(".agenda .agenda-h").is_visible()
    if os.environ.get("PANEL_SHOTS"):
        page.locator(".agenda").screenshot(path=os.path.join(os.environ["PANEL_SHOTS"], f"agenda-empty-{width}.png"))
    if mobile:
        slider = page.get_by_role("slider", name="Громкость колонки")
        slider.scroll_into_view_if_needed()
        box = slider.bounding_box()
        for level, dy in [(20, 4), (85, 40)]:
            page.touchscreen.tap(box["x"]+9+(box["width"]-18)*level/100, box["y"]+dy)
            page.locator(f'#vol-big:text-is("{level}%")').wait_for()
        assert fixture.volume_changes[-2:] == [20, 85]
    if not mobile:
        for w,h in [(1280,720), (1920,1080), (2560,1440), (width,800)]:
            page.set_viewport_size(dict(width=w, height=h))
            layout()
            assert page.evaluate("document.documentElement.scrollHeight <= innerHeight"), (w, h)
            for sel in ("#np-vol .jelly", "#np-toggle", ".add-timer", "#hlogs", "#k-wifi", ".agenda"):
                assert page.locator(sel).evaluate("el => el.getBoundingClientRect().bottom <= innerHeight"), sel
    def open_editor(selector):
        click(selector)
        dialog = page.locator("dialog.schedule-dialog")
        dialog.wait_for()
        assert page.url == ORIGIN + "/"
        assert dialog.evaluate("d => d.matches(':modal') && getComputedStyle(d, '::backdrop').backdropFilter.includes('blur')")
        assert dialog.evaluate("d => d.scrollWidth <= d.clientWidth + 1")
        assert dialog.evaluate("d => getComputedStyle(d).scrollbarWidth === 'none'")

    def submit_editor():
        click('dialog.schedule-dialog button[type=submit]')
        page.locator("dialog.schedule-dialog").wait_for(state="detached")

    open_editor(".add-reminder")
    assert page.locator("dialog.schedule-dialog button[type=submit]").is_disabled()
    page.locator("#note-subject").fill("Забрать заказ")
    submit_editor()
    assert fixture.timer_changes[-1] == ("POST", "/api/timers",
        dict(kind="reminder", in_minutes=15, label="Забрать заказ"))
    page.locator('.agenda:has-text("Забрать заказ")').wait_for()
    open_editor('.event[data-kind=reminder] .summary')
    page.locator("dialog input[type=date]").fill("2026-12-15")
    page.locator("dialog input[type=time]").fill("12:30")
    submit_editor()
    assert fixture.timer_changes[-1] == ("PUT", "/api/timers/reminder",
        dict(kind="reminder", date="2026-12-15", time="12:30", label="Забрать заказ"))
    open_editor(".add-timer")
    page.locator("#quick-timer").fill("0")
    assert page.locator("dialog.schedule-dialog button[type=submit]").is_disabled()
    page.locator("#quick-timer").fill("3")
    submit_editor()
    assert fixture.timer_changes[-1] == ("POST", "/api/timers", {"kind": "timer", "seconds": 180, "label": ""})
    assert page.locator(".agenda .events").evaluate("e => getComputedStyle(e).scrollbarWidth === 'none'")
    click('[aria-label="Пауза таймера"]')
    click('[aria-label="Продолжить таймер"]')
    open_editor(".add-alarm")
    page.keyboard.press("Escape")
    page.locator("dialog.schedule-dialog").wait_for(state="detached")
    assert fixture.timer_changes[-1] == ("PUT", "/api/timers/timer", {"action": "resume"})
    open_editor(".add-alarm")
    page.locator("#quick-alarm").fill("07:42")
    click('dialog .days button:text-is("Пн")')
    submit_editor()
    assert fixture.timer_changes[-1] == ("POST", "/api/timers",
        dict(kind="alarm", time="07:42", repeat_days=[0], volume=7, label="", fade_in_s=61, dismiss_mode="both"))
    page.locator(".event b:text-is('07:42')").wait_for()
    assert page.locator(".agenda .event").count() == 3
    assert page.locator(".agenda .create button").count() == 3
    assert page.locator(".agenda").evaluate("a => a.scrollWidth <= a.clientWidth + 1")
    click('.event .sw .tr')
    assert fixture.timer_changes[-1] == ("PUT", "/api/timers/alarm", {"enabled": False})
    click('[aria-label="Отменить таймер"]')
    assert fixture.timer_changes[-1][:2] == ("DELETE", "/api/timers/timer")
    click('[aria-label="Удалить напоминание"]')
    assert fixture.timer_changes[-1][:2] == ("DELETE", "/api/timers/reminder")
    open_editor('.event[data-kind=alarm] .summary')
    click('dialog [aria-label="Удалить"]')
    submit_editor()
    assert fixture.timer_changes[-1][:2] == ("DELETE", "/api/timers/alarm")
    assert not page.locator(".agenda .event").count()
    assert page.locator("#hlogs").is_visible()
    if width >= 1280:
        for ident, label in [("second", "Атлас"), ("demo", "Джарвис")]:
            fixture.routes["/api/journal"].update(last_profile=ident)
            page.wait_for_function("label=>document.querySelector('.tg-who b')?.textContent===label", arg=label)
        fixture.routes["/api/journal"].pop("last_profile")
    if mobile:
        click(".chat-profile")
        click(".assistant-sheet .sheet-head button")
        click("#assistant-picker")
        page.wait_for_url("**/profiles/demo")
        click(".profile-picker")
        click('.choose:has-text("Атлас")')
        page.locator("dialog.assistant-sheet").wait_for(state="hidden")
        assert fixture.routes["/api/state"]["active"] == "second"
        assert not page.locator("#menu").count() and page.locator(".phone-dock a").count() == 5
        assert not page.locator("#side").is_visible()
        click('.phone-dock a[href="/speaker"]')
        expect(page.locator("#phone-logout")).to_be_visible()
    assert not page.locator(".finder").count()
    page.keyboard.press("Control+k")
    field = page.locator("dialog[open] input[type=search]")
    field.fill("стерео")
    field.press("Enter")
    page.wait_for_url("**/speaker#house")
    page.locator('[data-section="house"]').wait_for()
    for query, section in [("отключить алису","alice"), ("акустика","audio")]:
        page.keyboard.press("Control+k")
        field.fill(query)
        field.press("Enter")
        page.wait_for_url("**/speaker#"+section)
        page.locator('[data-section="'+section+'"]').wait_for()
    page.locator("#room-band-0").wait_for()
    assert page.locator('[data-section="audio"] [id^=room-band-]').count() == 5
    assert not page.locator("main details").count()
    page.locator("#room-band-0").press("ArrowLeft")
    click('button:text-is("Отмена")')
    page.wait_for_function("() => document.querySelector('#room-band-0')?.getAttribute('aria-valuenow') === '0'")
    assert not page.locator("dialog[open]").count()
    assert "/api/speaker/room" not in fixture.posts
    assert "/api/speaker/group" not in fixture.posts
    click('#room-measure')
    assert "room_eq" not in fixture.settings
    click('button:text-is("Применить")')
    page.locator('button:text-is("Отключить")').wait_for()
    assert fixture.settings["room_eq"] == [0, -3, 0, 0, 0]
    # Повторный замер дал то же самое: применять нечего
    click('#room-measure')
    page.get_by_text("Замер совпал с текущей поправкой, менять нечего.").wait_for()
    assert not page.locator('button:text-is("Применить")').count()
    click('button:text-is("Отключить")')
    assert fixture.settings["room_eq"] == [0] * 5
    assert not page.locator("#room-delay, #invite-text, #room-lead").count()

    visit("/player")
    check_volume()
    seek = page.locator("#plh [aria-label='Перемотка']").first
    seek.scroll_into_view_if_needed()
    for fraction in (.72, .28):
        box = seek.bounding_box()
        with page.expect_request(lambda r: r.url.endswith("/api/music") and r.method == "POST") as action:
            page.mouse.click(box["x"] + 9 + (box["width"] - 18) * fraction, box["y"] + box["height"]/2)
        payload = action.value.post_data_json
        assert payload["action"] == "seek" and abs(payload["sec"] - fraction * fixture.music["dur"]) < 4, payload
        page.wait_for_timeout(160)
    player = page.locator(".player-current").bounding_box()
    tabs = page.locator(".dj-split" if not mobile else ".dj-mtabs").bounding_box()
    assert player["y"] + player["height"] <= tabs["y"] + 1, ("player above tabs", width)
    changes_before_drag = len(fixture.volume_changes)
    slider = page.locator("#np-vol .jelly").first.bounding_box()
    page.mouse.move(slider["x"] + 8, slider["y"] + 12)
    page.mouse.down()
    page.mouse.move(slider["x"] + slider["width"] * .65, slider["y"] + 12, steps=6)
    page.wait_for_timeout(120)
    assert len(fixture.volume_changes) > changes_before_drag, "Движение ползунка не отправило громкость"
    page.mouse.up()
    page.get_by_role("button", name="Очередь", exact=True).click()
    queue_titles = page.locator("#player-queue section > div:first-child")
    if queue_titles.count() > 1:
        a, b = [queue_titles.nth(i).bounding_box() for i in range(2)]
        assert b["x"] >= a["x"] + a["width"] - 1 or b["y"] - a["y"] - a["height"] >= 10, "Queue sections overlap"
    click("#player-queue li button[aria-label^=Включить]")
    if mobile:
        click(".dj-mtabs button:nth-child(3)")
    click('.dj-tree [data-tree-item="playlists"]')
    if mobile:
        click(".dj-mtabs button:nth-child(2)")
    else:
        click('.dj-tree button:has-text("Поиск музыки")')
    result_types = page.locator(".result-types").first
    picker_height = result_types.bounding_box()["height"]
    click('.sources button:has-text("YouTube")')
    assert abs(picker_height - result_types.bounding_box()["height"]) < 1
    if mobile:
        click(".dj-mtabs button:nth-child(2)")
    else:
        click('.dj-tree button:has-text("Поиск музыки")')
    yt_input = page.locator('input[aria-label*="YouTube"]').first
    fixture.routes["/api/music/search"] = dict(
        items=[
            dict(ID="vid11111111", Title="Обычное видео", Author="Канал", Duration="1:17", kind="video"),
            dict(ID="vid11111111", Title="Обычное видео", Author="Канал", Duration="1:17", kind="video"),
            dict(ID="sht22222222", Title="Короткий ролик", Author="Автор", Duration="Shorts", is_short=True, kind="video"),
        ],
        chips=[
            dict(label="Все", selected=True),
            dict(label=" Всё ", params="ALL"),
            dict(label="Shorts", params="SHORTS"),
            dict(label="Видео", params="VIDEOS"),
            dict(label="Плейлисты", params="LISTS"),
            dict(label="Не просмотрено", params="NEW"),
            dict(label="не просмотрено ", params="NEW"),
            dict(label="Без размытия", continuation="UNBLUR_CONT"),
        ],
        correction=dict(kind="showing_results_for", query="правильный запрос"),
        continuation="PAGE_2_TOK",
        blurred=True,
    )
    yt_input.fill("тест")
    page.locator('#yt-suggest-list button:has-text("тест один")').click()
    page.get_by_text("Обычное видео", exact=True).wait_for()
    extra_chips = page.get_by_role("group", name="Фильтры YouTube").get_by_role("button")
    expect(extra_chips).to_have_text(["Не просмотрено", "Без размытия"])
    expect(page.get_by_text("Обычное видео", exact=True)).to_have_count(1)
    page.get_by_role("button", name="Без размытия").click()
    page.get_by_role("button", name="Показать ещё").wait_for()
    fixture.routes["/api/music/search"] = dict(
        items=[dict(ID="vid33333333", Title="Вторая страница", Author="Канал 2", Duration="0:21", kind="video")],
        continuation="",
    )
    page.get_by_role("button", name="Показать ещё").click()
    page.get_by_text("Вторая страница", exact=True).wait_for()
    page.get_by_text("Обычное видео", exact=True).wait_for()
    page.get_by_role("button", name="Shorts", exact=True).wait_for()
    page.get_by_role("button", name="Фильтры").click()
    expect(page.get_by_role("button", name="HD", exact=True)).to_be_visible()
    expect(page.get_by_role("button", name="Субтитры", exact=True)).to_be_visible()
    page.get_by_role("button", name="Закрыть", exact=True).click()
    sorting = page.get_by_label("Сортировка", exact=True)
    song = dict(ID="abc01234567", Title="Жить в кайф", Author="Макс Корж", kind="track")
    fixture.routes["/api/music/search"] = dict(music_only=True, items=[
        song, song, dict(song, ID="vid11111111", kind="video", Title="Интервью"),
        dict(song, ID="sht22222222", is_short=True, Title="Отрывок")
    ], continuation="SONGS_2")
    yt_input.fill("МАКС КОРЖ")
    with page.expect_request("**/api/music/search?*") as request:
        sorting.select_option("music")
    params = parse_qs(urlparse(request.value.url).query)
    assert params == dict(q=["МАКС КОРЖ"], source=["youtube"], type=["music"], sort=["music"]), params
    expect(page.get_by_text("Жить в кайф", exact=True)).to_have_count(1)
    expect(page.get_by_text("Интервью", exact=True)).to_have_count(0)
    expect(page.get_by_text("Отрывок", exact=True)).to_have_count(0)
    expect(extra_chips).to_have_count(0)
    expect(page.get_by_role("button", name="Фильтры", exact=True)).to_have_count(0)
    more = dict(song, ID="xyz01234567", Title="Время")
    fixture.routes["/api/music/search"] = dict(music_only=True, items=[song, more, more])
    with page.expect_request("**/api/music/search?*") as request:
        page.get_by_role("button", name="Показать ещё").click()
    params = parse_qs(urlparse(request.value.url).query)
    assert params["type"] == ["music"] and params["continuation"] == ["SONGS_2"]
    expect(page.get_by_text("Время", exact=True)).to_have_count(1)
    expect(page.get_by_text("Жить в кайф", exact=True)).to_have_count(1)
    fixture.routes["/api/music/search"] = dict(items=[dict(song, kind="video", Title="Обычный ролик")])
    result_types.get_by_role("button", name="Всё", exact=True).click()
    expect(sorting).to_have_value("relevance")
    expect(page.get_by_text("Обычный ролик", exact=True)).to_have_count(1)
    sorting.select_option("music")
    expect(page.get_by_text("Обычный ролик", exact=True)).to_have_count(0)
    expect(page.get_by_text("Для поиска по трекам обновите", exact=False)).to_be_visible()
    fixture.routes["/api/speaker/house"]["audio"] = dict(mode="lead", side="both", peers=1, local_only=True)
    fixture.settings["wake_reply_sound"] = "alice"
    visit("/speaker")
    assert not page.locator("#view #np-vol").count()
    for section in ("audio", "wake", "system", "light", "modes", "bluetooth", "house", "alice"):
        panel = f'[data-section="{section}"]'
        click('.preferences a[href="/speaker#'+section+'"]')
        assert page.locator(".settings-frame.overlay").count() == int(not mobile)
        page.locator(panel).wait_for()
        expect(page.locator("#view > .ph h1")).to_be_visible()
        assert not page.locator("#view[data-scroll-fade]").count()
        assert not page.locator("main details, main summary").count()
        assert page.locator(".device-body").count() == 1
        assert page.locator("#view").evaluate("v=>v.scrollWidth<=v.clientWidth+1"), (section,width)
        if section == "wake":
            check_wake_keyboard(page, fixture)
        if section == "system":
            language = page.locator("select#speaker-language")
            assert language.locator("option").all_text_contents() == [
                "Русский", "English", "Українська", "Қазақша", "Определять самому"]
            for code in ("en", "uk", "kk", "", "ru"):
                with page.expect_request(lambda r: r.url.endswith("/api/settings") and r.method == "PUT") as change:
                    language.select_option(value=code)
                assert change.value.post_data_json["language"] == code
                page.wait_for_function("v => document.querySelector('#speaker-language')?.value === v", arg=code)
        if section == "bluetooth":
            assert page.locator("#bt-title").bounding_box()["height"] < 100
            page.locator("#bt-name").wait_for()
        if section == "audio":
            check_equalizer(page)
        assert page.locator(panel).evaluate("""e => [e,...e.querySelectorAll('.sec,.card,.fold')].every(node=>{
            const s=getComputedStyle(node);
            return !node.getClientRects().length || (parseFloat(s.borderRadius)===0 && s.boxShadow==='none'
                && s.backgroundImage==='none' && s.backgroundColor==='rgba(0, 0, 0, 0)');
        })"""), ("settings should be flat", section, width)
        if section=="light":
            page.get_by_text("0 лк · минимальная яркость").wait_for()
            slider = page.locator("#clock-bright")
            assert not slider.count()
            toggle = page.locator("#led-auto-brightness")
            assert toggle.is_checked()
            toggle.click(force=True)
            slider.wait_for()
            toggle.click(force=True)
            slider.wait_for(state="detached")
            modes = page.locator("#led-music-mode")
            for mode in ("cover_three", "gradient", "cover_one", "cover_two", "rgb", "gradient", "cover_one"):
                with page.expect_request(lambda r: r.url.endswith("/api/settings") and r.method == "PUT") as change:
                    modes.select_option(mode)
                assert change.value.post_data_json == {"led": {"music_mode": mode}}
                expect(modes).to_have_value(mode)
                expect(modes).to_be_enabled()
                expect(page.get_by_text("На сильных ударах баса", exact=False)).to_have_count(int(mode == "gradient"))
                expect(page.locator("#led-music-color")).to_have_count(int(mode != "rgb"))
            page.locator("#led-music-display").select_option("eyes")
            expect(page.locator("#led-music-display")).to_have_value("eyes")
            page.locator("#led-eye-style").select_option("big")
            expect(page.locator("#led-eye-style")).to_have_value("big")
            with page.expect_request(lambda r: r.url.endswith("/api/leds/preview") and r.method == "POST") as preview:
                page.get_by_role("button", name="Показать на колонке", exact=True).first.click()
            assert preview.value.post_data_json == {"mode":"eyes"}
            editor = page.locator("section").filter(has=page.get_by_role("heading", name="Редактор анимаций", exact=True))
            editor.get_by_role("button", name="Изменить", exact=True).click()
            expect(page.locator("[data-midi-segment]")).to_have_count(45)
            degree = page.locator('[data-midi-segment="44"]')
            expect(degree).to_have_accessible_name("Знак градуса")
            degree.click()
            expect(degree).to_have_attribute("aria-pressed", "true")
            assert degree.evaluate("""e => {
                const s = getComputedStyle(e);
                return s.backgroundColor === s.color && s.borderTopWidth === "0px";
            }"""), "Миди показывает сплошную точку"
            degree.click()
            expect(degree).to_have_attribute("aria-pressed", "false")
            editor.get_by_role("button", name="Свернуть", exact=True).click()
            ring = page.locator("section.sec").filter(has=page.get_by_role("heading", name="Кольцо", exact=True))
            expect(page.locator("#led-lamp")).to_have_count(1)
            expect(ring.locator("#led-lamp")).to_be_visible()
            expect(ring.locator("#led-lamp-plan")).to_be_visible()
            expect(ring.get_by_text("Чтобы видеть на кольце цвет ассистента", exact=False)).to_be_visible()
            # Voice or the other client changes the lamp while the lighting page is open.
            fixture.routes["/api/leds/lamp"].update(lamp="night", ambient=dict(lux=151, percent=100))
            page.locator('[data-section=light] select option:checked:text-is("Ночник")').wait_for(state="attached")
            page.get_by_text("151 лк · яркость 100%").wait_for()
        if section=="house":
            page.locator("#house-peer").wait_for()
            voice = page.get_by_label("Озвучка сообщений",exact=True)
            assert voice.input_value() == "auto"
            for mode in ("sender", "auto"):
                with page.expect_request(lambda r: r.url.endswith("/api/speaker/house") and r.method=="POST") as change:
                    voice.select_option(mode)
                assert change.value.post_data_json["op"] == "note_voice"
                assert change.value.post_data_json["text"] == mode
                page.wait_for_function("(v) => document.querySelector('#house-note-voice')?.value === v", arg=mode)
            with page.expect_request(lambda r: r.url.endswith("/api/speaker/house") and r.method=="POST") as check_request:
                click('#house-check-audio')
            assert check_request.value.post_data_json["op"] == "check_audio"
            action = page.get_by_label("Действие",exact=True)
            assert action.locator("option").all_text_contents() == ["Сообщение", "Сообщение всем", "Таймер", "Напоминание"]
            assert action.evaluate("e => e.offsetWidth <= e.parentElement.clientWidth + 1")
            action.select_option("timer")
            action.select_option("note")
            action.select_option("message")
            page.get_by_label("Текст",exact=True).fill("Иди кушать")
            click('button:text-is("Передать")')
            assert "/api/speaker/house" in fixture.posts
        if mobile:
            click(".pref-back")
            page.locator(".preferences").wait_for()
        layout()
    visit("/speaker#alarms")
    page.wait_for_url("**/#alarms")
    sheet = "dialog.schedule-sheet[open] "
    page.locator(sheet + "[data-list=alarm]").wait_for()
    page.locator("#alarm-repeat").wait_for(state="attached")
    # A toggled alarm keeps its place: nothing moves under the finger.
    base = dict(id="alarm", kind="alarm", time="07:30", label="", repeat_days=[], enabled=True, remaining_s=3600)
    extra = [dict(base, id=f"extra{i}", time=f"0{i}:00", label="", enabled=False, snooze_at=None) for i in range(1, 6)]
    fixture.routes["/api/timers"]["items"].extend(extra := [base, *extra])
    page.locator(sheet + 'button:has-text("Ещё выключенных: 2")').wait_for(timeout=9000)
    first = page.locator(sheet + "[data-list=alarm] .item").first
    text = first.locator("time").inner_text()
    first.locator(".sw").click()
    expect(first).to_have_class(re.compile(r"\boff\b"))
    page.wait_for_timeout(200)
    assert first.locator("time").inner_text() == text == "07:30" and not base["enabled"]
    first.locator(".sw").click()
    expect(first.locator("input")).to_be_checked()
    fixture.routes["/api/timers"]["items"][:] = [i for i in fixture.routes["/api/timers"]["items"] if i not in extra]
    click(sheet + 'button:has-text("Новый будильник")')
    page.locator("dialog.alarm-editor #quick-alarm").wait_for()
    assert page.get_by_label("Громкость будильника",exact=True).input_value() == "7"
    assert page.get_by_label("Нарастание громкости",exact=True).input_value() == "61"
    page.keyboard.press("Escape")
    page.locator("dialog.alarm-editor").wait_for(state="detached")
    click(sheet + '.tabs button:has-text("Таймеры")')
    page.locator(sheet + "[data-list=timer]").wait_for()
    click(sheet + '.tabs button:has-text("Напоминания")')
    click(sheet + 'button:has-text("Новое напоминание")')
    page.locator("#note-subject").fill("Проверить почту")
    click('dialog.schedule-dialog button[type=submit]')
    page.locator("dialog.schedule-dialog").wait_for(state="detached")
    click(sheet + "[data-list=reminder] button.main")
    page.locator("dialog.schedule-dialog input[type=date]").fill("2026-12-15")
    page.locator("dialog.schedule-dialog input[type=time]").fill("08:45")
    click('dialog.schedule-dialog button[type=submit]')
    page.locator(sheet + '[data-list=reminder] time:has-text("08:45")').wait_for()
    assert fixture.timer_changes[-1] == ("PUT", "/api/timers/reminder",
        dict(kind="reminder", date="2026-12-15", time="08:45", label="Проверить почту"))
    click(sheet + '[data-list=reminder] [aria-label="Удалить"]')
    ask = page.locator("dialog.ask")
    expect(ask.locator("[data-no]")).to_be_focused()  # Enter не удалит случайно
    page.keyboard.press("Escape")
    expect(ask).to_have_count(0)
    assert page.locator(sheet + "[data-list=reminder] .item").count() == 1
    click(sheet + '[data-list=reminder] [aria-label="Удалить"]')
    expect(ask.locator("[data-yes]")).to_have_text("Удалить")
    ask.locator("[data-yes]").click()
    page.locator(sheet + "[data-list=reminder] .item").wait_for(state="detached")
    visit("/profiles/demo")
    assert not page.locator("#p-active").count()
    if mobile:
        click(".profile-picker")
        click('.choose:has-text("Джарвис")')
        page.locator("dialog.assistant-sheet").wait_for(state="hidden")
        assert fixture.routes["/api/state"]["active"] == "demo"
    for i in range(2, 4):
        click(f".profile-tabs button:nth-child({i})")
    for tab in ("characters", "connections", "plugins", "plugins/weather", "plugins/training", "security", "security#updates", "security#backup", "logs", "console", "memory", "charts", "home-assistant"):
        visit("/" + tab)
        page.locator("main h1").first.wait_for()
        assert not page.locator("main details:not(.fold), main :not(.fold) > summary").count(), (tab, width)
        if tab == "plugins":
            music = page.locator(".cat-t b a:text-is('Яндекс Музыка')")
            expect(music).to_have_attribute("href", "https://github.com/newfpv/yajarvis-plugin-yandex-music")
            expect(music).to_have_attribute("target", "_blank")
            expect(page.locator(".cat-t b a[href='https://github.com/someone/tasks']")).to_have_text("Список дел")
            expect(page.locator(".cat-row:has(.cat-t b a:text-is('Яндекс Музыка')) .btn")).to_have_attribute("href", "/plugins/yandex-music")
            sort_sel = page.get_by_label("Сортировка")
            sort_sel.select_option("installed")
            assert page.locator(".cat-list .cat-row").first.locator(".cat-ic.installed").count() == 1
            sort_sel.select_option("popular")
            package = dict(name="demo-plugin.zip", mimeType="application/zip", buffer=b"PK\x05\x06" + b"\x00" * 18)
            picker = page.locator('input[type="file"][accept*=".zip"]')
            picker.set_input_files(package)
            ask = page.locator("dialog.ask")
            expect(ask.get_by_role("heading", name="«Погода у дачи» получит доступ")).to_be_visible()
            expect(ask.locator("li.danger")).to_contain_text("Другие плагины")
            expect(ask).to_contain_text("api.open-meteo.com, 192.168.0.0/16")
            expect(ask).to_contain_text("Нашлось в коде")
            if os.environ.get("PANEL_SHOTS"):
                page.screenshot(path=os.path.join(os.environ["PANEL_SHOTS"], f"plugin-access-{width}.png"))
            ask.locator("[data-no]").click()
            expect(ask).to_have_count(0)
            assert page.url.endswith("/plugins"), "отказ ничего не ставит"
            picker.set_input_files(package)
            expect(ask.locator("[data-yes]")).to_have_text("Установить")
            ask.locator("[data-yes]").click()
            page.wait_for_url("**/plugins/weather")
            visit("/plugins")
        if tab == "plugins/weather":
            expect(page.locator("main h1 a")).to_have_attribute("href", "https://github.com/newfpv/yajarvis-plugin-weather")
            expect(page.locator("main h1 a")).to_have_attribute("rel", "noopener noreferrer")
            devices_col = page.locator('[data-col-key="devices"]')
            devices_col.wait_for()
            page.locator('[data-col-edit="0"]').click()
            editor = page.locator('[data-col-editor="0"]')
            editor.wait_for()
            page.locator("#pl-setting-devices-row0-host").fill("192.168.1.55")
            editor.locator('[data-col-sec="Команды"]').click()
            expect(editor.locator('[data-col-sec="Команды"]')).to_have_attribute("aria-selected", "true")
            editor.locator('[data-col-add="steps"]').click()
            page.locator("#pl-setting-devices-row0-steps-item1-cmd").fill("mute")
            editor.locator('[data-col-up="1"]').click()
            expect(page.locator("#pl-setting-devices-row0-steps-item0-cmd")).to_have_value("mute")
            expect(page.locator("#pl-setting-devices-row0-steps-item1-cmd")).to_have_value("home")
            editor.locator('[data-col-sec="Подключение"]').click()
            expect(page.locator("#pl-setting-devices-row0-host")).to_have_value("192.168.1.55")
            editor.locator("[data-col-apply]").click()
            editor.wait_for(state="detached")
            expect(devices_col.locator('[data-col-row="0"]')).to_contain_text("192.168.1.55")
            devices_col.locator('[data-col-add="devices"]').click()
            expect(devices_col.locator('[data-col-row="1"]')).to_be_visible()
            devices_col.locator("[data-col-cancel]").click()
            devices_col.locator('[data-col-del="1"]').click()
            expect(devices_col.locator('[data-col-row="1"]')).to_have_count(0)
            click('[data-pl-save="weather"]')
            page.locator('[data-pl-save="weather"]').wait_for(state="detached")
            saved_devices = fixture.routes["/api/plugins"]["installed"][0]["values"]["devices"]
            assert len(saved_devices) == 1, saved_devices
            assert saved_devices[0]["id"] == "tv-1", saved_devices[0]
            assert saved_devices[0]["host"] == "192.168.1.55", saved_devices[0]
            assert saved_devices[0]["steps"] == [dict(cmd="mute"), dict(cmd="home")], saved_devices[0]
        if tab == "logs":
            sw = page.locator("label.sw")
            expect(sw).to_contain_text("Автообновление")
            expect(page.get_by_text("Обновлять сами")).to_have_count(0)
            if mobile:
                # Tapping a tooltip inside a label/switch must open the hint without toggling the checkbox.
                page.evaluate("""() => {
                    const host = document.createElement('label');
                    host.className = 'sw';
                    host.id = 'test-tip-sw';
                    host.innerHTML = '<input type="checkbox"><span class="tr"></span>Тест <span class="tip" data-tip="Проверка подсказки">?</span>';
                    document.querySelector('main').prepend(host);
                }""")
                tip_el = page.locator("#test-tip-sw .tip")
                tip_el.click()
                expect(page.locator("#panel-hint")).to_be_visible()
                assert not page.locator("#test-tip-sw input").is_checked()
                page.evaluate("document.getElementById('test-tip-sw')?.remove()")
            for _ in range(10):
                sw.click()
            page.get_by_text("Диагностика оборудования", exact=False).wait_for()
            expect(page.get_by_role("button", name="Скачать TXT")).to_be_enabled()
            layout()
            page.get_by_role("button", name="Остановить").click()
            page.get_by_text("Диагностика оборудования · остановлена", exact=False).wait_for()
        if tab == "plugins/training":
            expect(page.locator("main h1 a")).to_have_attribute("href", "https://github.com/newfpv/yajarvis-plugin-training")
        if tab == "console":
            canvas = page.locator("main canvas")
            canvas.wait_for()
            if not mobile:
                assert page.locator("#view").evaluate("""view => {
                    const card = view.querySelector('section.card');
                    const gap = view.getBoundingClientRect().bottom - card.getBoundingClientRect().bottom;
                    return gap >= 16 && gap <= 26 && view.scrollHeight <= view.clientHeight + 1;
                }"""), ("console bottom clipped", width)
                capture = page.get_by_label("Ввод в консоль")
                expect(capture).to_be_focused()
                page.wait_for_timeout(160)  # let the terminal finish fitting the connected toolbar
                page.evaluate("""() => {
                    Object.defineProperty(navigator, "clipboard", {value: undefined, configurable: true});
                    document.execCommand = cmd => {
                        if (cmd === "copy") window.copied = document.activeElement.value;
                        return cmd === "copy";
                    };
                }""")
                canvas.scroll_into_view_if_needed()
                box = canvas.bounding_box()
                before = fixture.posts.count("/api/console/input")
                page.mouse.move(box["x"] + 13, box["y"] + 16)
                page.mouse.down()
                page.mouse.move(box["x"] + 40, box["y"] + 16)
                page.mouse.up()
                page.keyboard.press("Control+c")
                page.wait_for_function("window.copied === 'root'")
                expect(capture).to_be_focused()
                assert fixture.posts.count("/api/console/input") == before
                canvas.click(position={"x": 20, "y": 16})
                page.keyboard.press("Control+Shift+C")
                page.wait_for_function("window.copied.startsWith('root@Yandex-Station-Midi')")
                # Double-click word selection + Ctrl+C even when hidden textarea was blurred.
                page.evaluate("window.copied = ''")
                canvas.dblclick(position={"x": 20, "y": 16})
                page.evaluate("document.activeElement?.blur?.()")
                page.keyboard.press("Control+c")
                page.wait_for_function("window.copied.startsWith('root@Yandex-Station-Midi')")
                assert fixture.posts.count("/api/console/input") == before
                canvas.click(position={"x": 20, "y": 16})
                with page.expect_request("**/api/console/input") as sent:
                    page.keyboard.press("Control+c")
                assert base64.b64decode(sent.value.post_data_json["data"]) == b"\x03"
        if tab == "plugins/training":
            page.locator("#wake-pick").wait_for()
            page.locator("#wake-music").wait_for()
        if tab == "security#updates":
            page.get_by_role("heading", name="Версия Джарвиса").wait_for()
            if width in (390, 1280):
                page.locator("#sec-wizard").click()
                tour = page.locator('[data-wizard-tour="open"]')
                expect(tour).to_be_visible()
                assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), ("wizard step 0", width)
                tour.get_by_role("button", name="Дальше").click()
                page.wait_for_url("**/plugins")
                expect(tour).to_contain_text("на роутере")
                assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), ("wizard step 1", width)
                page.keyboard.press("Escape")
                expect(page.locator("[data-wizard-tour]")).to_have_count(0)
                visit("/security#updates")
                page.locator("#sec-wizard").click()
                expect(tour).to_be_visible()
                for title in ("VPN по желанию", "Подключите ассистента", "Проверьте связь", "Отклик на имя", "Укажите город",
                              "Часовой пояс", "Выберите плагины", "Попробуйте команду"):
                    tour.get_by_role("button", name="Дальше").click()
                    expect(tour).to_contain_text(title)
                    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), (title, width)
                with page.expect_request("**/api/onboarded"):
                    tour.get_by_role("button", name="Завершить").click()
                expect(page.locator("[data-wizard-tour]")).to_have_count(0)
                visit("/security#updates")
        if tab == "security#backup":
            page.get_by_role("heading", name="Резервная копия").wait_for()
            page.locator('main a[href="/security#reset"]').last.click()
            page.get_by_role("heading", name="Подготовка к продаже").wait_for()
        layout()
    fixture.music.update(track=None, playing=False, paused=False)
    visit("/")
    page.locator('main a[href="/player"]').first.wait_for()
    # Switch on the real client router. The persistent shell must stay mounted
    # and page content may never start at zero opacity.
    page.evaluate("""() => {
        window.panelRoot = document.querySelector('#app')
        window.blanks = 0
        const frame = () => {
            const view = document.querySelector('main')
            const title = view?.querySelector('h1')
            if (!view || !title || getComputedStyle(view).opacity === '0' ||
                getComputedStyle(title.closest('header') || title).opacity === '0') window.blanks++
            requestAnimationFrame(frame)
        }
        requestAnimationFrame(frame)
    }""")
    for route in (["speaker", "player", "home"] if mobile else ["player","home"]) * 2:
        if mobile:
            path = "/" if route == "home" else "/" + route
            click(f'.phone-dock a[href="{path}"]')
        else:
            click(f'#nav a[data-page="{route}"]')
        page.locator(f'main[data-route="{route}"] h1').first.wait_for()
        assert page.evaluate("window.panelRoot === document.querySelector('#app')")
    assert page.evaluate("window.blanks") == 0, "Blank frame during navigation"

    if not mobile:
        click("#nav .open-preferences")
        page.locator(".settings-frame.overlay").wait_for()
        assert page.locator(".overlay #view").evaluate("n => getComputedStyle(n).scrollbarWidth === 'none'")
        prefs = page.locator(".overlay .preferences")
        assert prefs.evaluate("n => getComputedStyle(n).scrollbarWidth === 'none'")
        # Both columns scroll without a thumb. Only a separate pinned page shows one.
        for column in (prefs, page.locator(".overlay #view")):
            if column.evaluate("n => n.scrollHeight > n.clientHeight"):
                column.evaluate("n => n.scrollTop = 0")
                column.hover()
                page.mouse.wheel(0, 90)
                page.wait_for_function("n => n.scrollTop > 0", arg=column.element_handle())
                page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
                assert page.locator(".scroll-thumb.shown").count() == 0
        for dst in ("characters","memory","connections","plugins","speaker#light"):
            page.locator('.preferences a[href="/'+dst+'"]').click()
            page.wait_for_url("**/"+dst)
            assert page.locator("#view").evaluate("v=>v.scrollWidth<=v.clientWidth+1"), (dst,width)
            if dst == "plugins":
                row = page.locator(".cat-row + .cat-row").first
                row.wait_for()
                assert row.evaluate("r=>getComputedStyle(r).boxShadow==='none' && getComputedStyle(r).borderRadius==='0px'")
        page.keyboard.press("Escape")
        page.wait_for_url(ORIGIN+"/")
        # A hash-only navigation reuses the scroll container. A new section starts at its top.
        page.evaluate("""localStorage.setItem('yajarvis.nav.pinned', JSON.stringify(['/speaker#light', '/speaker#audio']))""")
        visit("/speaker?pin#light")
        page.locator('#view.pinned-page [data-section="light"]').wait_for()
        assert page.locator("#view").evaluate("v=>{v.scrollTop=v.scrollHeight; return v.scrollTop>0}")
        click('a.pinned-setting[href="/speaker?pin#audio"]')
        page.locator('#view.pinned-page [data-section="audio"]').wait_for()
        assert page.locator("#view").evaluate("v=>v.scrollTop === 0")
        page.evaluate("localStorage.removeItem('yajarvis.nav.pinned')")
        for dst in ("speaker?pin#system", "speaker?pin#wake", "speaker?pin#modes", "speaker?pin#light",
                    "speaker?pin#alice", "speaker?pin#house", "speaker?pin#bluetooth", "security?pin",
                    "security?pin#updates", "security?pin#backup", "memory?pin", "connections?pin",
                    "characters?pin", "charts?pin", "plugins/weather?pin"):
            visit("/" + dst)
            view = page.locator("#view.pinned-page")
            expect(view.locator("> .ph h1")).to_be_hidden()
            if dst.startswith(("speaker", "security")):
                expect(view.locator("> .ph")).to_be_hidden()
            if dst == "speaker?pin#system":
                expect(view).to_have_accessible_name("Система")
                expect(view.locator("h2").first).to_have_text("Местоположение")
                assert view.evaluate("""v => Math.abs(v.querySelector('.device-body').getBoundingClientRect().top
                    - v.getBoundingClientRect().top - parseFloat(getComputedStyle(v).paddingTop)) < 2""")
            if dst == "charts?pin":
                expect(page.get_by_label("Период графиков")).to_be_visible()
            if dst == "plugins/weather?pin":
                expect(view.get_by_role("link", name="Репозиторий")).to_have_attribute("href", "https://github.com/newfpv/yajarvis-plugin-weather")
        visit("/plugins?pin")
        page.locator("#view.pinned-page .cat-list").wait_for()
        expect(page.locator("#view.pinned-page > .ph h1")).to_be_hidden()
        rows = page.locator("#view.pinned-page .cat-list .cat-row")
        assert rows.count() >= 2
        icons = page.locator(".cat-ic.installed")
        expect(icons).to_have_count(3)
        assert rows.evaluate_all("rows=>rows.every(r=>!!r.querySelector('a.btn') === !!r.querySelector('.cat-ic.installed'))")
        assert icons.first.evaluate("n => getComputedStyle(n).color === 'rgb(255, 182, 128)'")  # --acc-ink стандартной темы
        assert page.locator(".cat-ic:not(.installed)").count() > 0
        row_xs = [rows.nth(i).bounding_box()["x"] for i in range(rows.count())]
        assert max(row_xs) - min(row_xs) <= 2, f"Pinned plugins must stay single-column: {row_xs}"
        assert page.locator("#view").evaluate("v=>v.scrollWidth<=v.clientWidth+1"), ("plugins?pin", width)
        visit("/speaker?pin#audio")
        page.locator('#view.pinned-page [data-section="audio"]').wait_for()
        expect(page.locator("#view.pinned-page > .ph")).to_be_hidden()
        assert page.locator("#view").evaluate("v=>v.scrollWidth<=v.clientWidth+1"), ("speaker?pin#audio", width)
        assert page.locator("#view").evaluate("""view => {
            const a = view.getBoundingClientRect(), b = view.querySelector('[data-section="audio"]').getBoundingClientRect();
            return Math.abs(a.x+a.width/2-b.x-b.width/2) < 12;
        }"""), ("pinned audio centering", width)
        pinned = page.locator("#view")
        assert pinned.evaluate("n => getComputedStyle(n).scrollbarWidth === 'none'")
        if pinned.evaluate("n=>n.scrollHeight>n.clientHeight"):
            def edges(top, bottom):
                page.wait_for_function("""([top, bottom]) => {
                    const style = getComputedStyle(document.querySelector('#view'));
                    return style.maskImage.includes('linear-gradient') &&
                        (parseFloat(style.getPropertyValue('--fade-top')) > 0) === top &&
                        (parseFloat(style.getPropertyValue('--fade-bottom')) > 0) === bottom;
                }""", arg=[top, bottom])
            edges(False, True)
            pinned.hover()
            page.mouse.wheel(0, 90)
            thumb = page.locator(".scroll-thumb.shown")
            expect(thumb).to_have_count(1)
            rail, view = thumb.bounding_box(), pinned.bounding_box()
            content = page.locator('[data-section="audio"]').bounding_box()
            assert abs(rail["x"] + rail["width"]/2 - (view["x"] + content["x"])/2) < 2
            assert abs(rail["y"] + rail["height"]/2 - view["y"] - view["height"]/2) < 2
            assert rail["height"] < view["height"] * .4
            ticks = thumb.locator("i").count()
            fraction = pinned.evaluate("n => n.clientHeight/n.scrollHeight")
            assert abs(thumb.locator("i.current").count() - ticks * fraction) <= 1
            thumb.locator("i").nth(6).hover()
            page.wait_for_function("""() => {
                const bars = [...document.querySelectorAll('.scroll-thumb.shown i')];
                return bars.slice(4,9).map(e => Math.round(new DOMMatrix(getComputedStyle(e,'::after').transform).a * 24)).join(',') === '10,16,24,16,10';
            }""")
            page.mouse.move(10, 10)
            page.wait_for_function("() => !document.querySelector('.scroll-thumb.shown')", timeout=700)
            page.wait_for_function("""() => {
                const opacity = Number(getComputedStyle(document.querySelector('.scroll-thumb')).opacity);
                return opacity > 0 && opacity < 1;
            }""", timeout=400)
            page.wait_for_function("() => getComputedStyle(document.querySelector('.scroll-thumb')).opacity === '0'", timeout=500)
            pinned.evaluate("v => v.scrollTop = (v.scrollHeight - v.clientHeight)/2")
            edges(True, True)
            pinned.evaluate("v => v.scrollTop = v.scrollHeight")
            edges(True, False)
            pinned.evaluate("v => v.scrollTop = 0")
            edges(False, True)
            pinned.evaluate("v => v.querySelector('.device-body').style.minHeight = '400vh'")
            page.mouse.move(rail["x"] + 9, rail["y"] + rail["height"]/2)
            thumb.wait_for()
            assert thumb.locator("i").count() >= ticks
            assert abs(thumb.locator("i.current").count() - thumb.locator("i").count() *
                       pinned.evaluate("v => v.clientHeight/v.scrollHeight")) <= 1
            enlarged = thumb.bounding_box()
            page.mouse.move(enlarged["x"]+8, enlarged["y"]+6)
            page.mouse.down()
            page.mouse.move(enlarged["x"]+8, enlarged["y"]+enlarged["height"]-2, steps=6)
            page.mouse.up()
            edges(True, False)
            pinned.evaluate("v => v.querySelector('.device-body').hidden = true")
            expect(thumb).to_have_count(0)
            page.wait_for_function("() => getComputedStyle(document.querySelector('#view')).maskImage === 'none'")
        visit("/logs?pin")
        expect(page.locator('#view.pinned-page[data-route="logs"] h1')).to_be_hidden()
        expect(page.get_by_label("Источник логов")).to_be_visible()
        assert page.locator("#view").evaluate("v=>v.scrollWidth<=v.clientWidth+1"), ("logs?pin", width)
        visit("/console?pin")
        expect(page.locator('#view.pinned-page[data-route="console"] h1')).to_be_hidden()
        page.locator('#view.pinned-page[data-route="console"] canvas').wait_for()
        assert page.locator("#view").evaluate("v=>v.scrollWidth<=v.clientWidth+1"), ("console?pin", width)
        page.keyboard.press("Control+k")
        field = page.locator("dialog[open] input[type=search]")
        field.fill("консоль")
        field.press("Enter")
        page.wait_for_url("**/console")
        visit("/")
    # Scroll back three pages while the normal journal refresh stays at 50 turns.
    turns = [dict(id=i, ts=1700000000+i, text=f"Сообщение {i}", answer=f"Ответ {i}") for i in range(200, 0, -1)]
    fixture.older_turns = turns[50:]
    fixture.routes["/api/journal"].update(items=turns[:50], has_more=True)
    visit("/")
    feed = page.locator("#feed")
    expect(feed.locator(".b.me")).to_have_count(50)
    for count in (100, 150, 200):
        anchor = feed.locator(".b.me").first.locator(".t").inner_text()
        feed.evaluate("e => e.scrollTop=5")
        expect(feed.locator(".b.me")).to_have_count(count)
        assert feed.evaluate("e=>e.scrollTop>1000")
        assert feed.get_by_text(anchor, exact=True).evaluate("e=>Math.abs(e.getBoundingClientRect().top-e.closest('#feed').getBoundingClientRect().top)<90")
    expect(feed.locator(".b.me").first.locator(".t")).to_have_text("Сообщение 1")
    fixture.routes["/api/journal"].update(items=[], has_more=False)
    bt = fixture.routes["/api/bluetooth"]
    bt.update(mode="sink", powered=True, discoverable=False, pairable=False, idle_timeout_s=120)
    visit("/speaker#bluetooth")
    expect(page.locator("#bt-power")).to_be_checked()
    expect(page.locator("#bt-summary")).to_contain_text("Bluetooth включён")
    expect(page.locator("#bt-visibility")).to_contain_text("скрыта")
    page.locator("#bt-pair").click()
    expect(page.locator("#bt-visibility")).to_contain_text("Выберите «Midi»")
    expect(page.locator("#bt-visibility")).to_contain_text("выключится через 2 минуты")
    page.locator('label.sw:has(#bt-power)').click()
    expect(page.locator("#bt-summary")).to_contain_text("Bluetooth выключен")
    expect(page.locator("#bt-power")).not_to_be_checked()
    expect(page.locator("#bt-visibility")).to_have_count(0)
    bt.update(powered=True, connected=["Телефон"])
    visit("/")
    visit("/speaker#bluetooth")
    expect(page.locator("#bt-summary")).to_contain_text("Подключено: Телефон")
    expect(page.locator("#bt-visibility")).not_to_contain_text("выключится")
    visit("/")
    bt.update(mode="source", powered=True, connected=[], active_codec="SBC", active_mac="00:11:22:33:44:55",
        devices=[dict(mac="00:11:22:33:44:55", name="Наушники", paired=True, connected=True)])
    visit("/speaker#bluetooth")
    expect(page.locator("#bt-state")).to_contain_text("нет аудиовыхода")
    assert not page.locator(".bt-badge").count()
    page.get_by_role("button", name="Подключить звук").click()
    expect(page.locator("#bt-state")).to_contain_text("Подключено: Наушники")
    assert not page.locator(".bt-badge").count()
    # Other stations can lack the clock display, lighting and offline recognizer.
    fixture.routes["/api/state"]["speaker"].update(
        model="Станция без экрана", muted=True, display_animation=False,
        music_lighting=False, leds=False, led_patterns={})
    fixture.routes["/api/state"]["standalone"]["rnnt_available"] = False
    fixture.routes["/api/journal"].update(muted=True)
    fixture.music.update(playing=False, paused=False, track=None)
    visit("/")
    page.locator('.device-status:has-text("Микрофон выкл.")').wait_for()
    page.locator("#np-form").wait_for()
    check_volume()
    assert page.locator("#hlogs").is_visible()
    if width >= 1280:
        for ident, label in [("second", "Атлас"), ("demo", "Джарвис")]:
            fixture.routes["/api/journal"].update(last_profile=ident)
            page.wait_for_function("label=>document.querySelector('.tg-who b')?.textContent===label", arg=label)
        fixture.routes["/api/journal"].pop("last_profile")
    visit("/speaker#reminders")
    page.wait_for_url("**/#reminders")
    page.locator("dialog.schedule-sheet[open] [data-list=reminder]").wait_for()
    page.keyboard.press("Escape")
    page.locator("dialog.schedule-sheet").wait_for(state="detached")
    visit("/speaker")
    click('.preferences a[href="/speaker#light"]')
    page.locator("[data-section=light]").wait_for()
    assert not page.locator('[data-section=light] h3:text-is("Экран"),[data-section=light] h3:text-is("Ночник")').count()
    if mobile: click(".pref-back")
    visit("/speaker#system")
    assert not page.get_by_text("Распознавать команды на колонке", exact=True).count()
    # Home has no Темы or Виджеты header buttons; /themes holds 4 built-ins, styled selects and widget settings.
    visit("/")
    expect(page.locator('.home-head-actions :is(a,button):has-text("Темы")')).to_have_count(0)
    expect(page.locator('.home-head-actions :is(a,button):has-text("Виджеты")')).to_have_count(0)
    visit("/themes")
    if not mobile:
        expect(page.locator('.preferences a[href="/themes"]')).to_have_text("Темы")
    expect(page.locator("h1")).to_have_text("Темы")
    expect(page.locator("#widgets")).to_be_visible()
    for name in ("Стандартная", "Светлая", "AMOLED", "Изумруд"):
        expect(page.locator(".cat-row").get_by_role("button", name=name, exact=True)).to_be_visible()
    for sel in ("#font-pick", "#icons-pick", 'select[aria-label="Схема"]', 'select[aria-label="Сортировка"]'):
        bg_img = page.locator(sel).evaluate("el => getComputedStyle(el).backgroundImage")
        assert bg_img and bg_img != "none", (sel, bg_img)
    # Скачанная тема удаляется прямо из списка, и включённая тоже. Встроенную удалить нечем.
    installed = fixture.routes["/api/panel/themes"]
    base = list(installed["themes"])
    for active in (False, True):
        installed["themes"] = base + [dict(id="midnight", name="Полночь", author="YaJarvis", scheme="dark", builtin=False, vars={})]
        installed["active"] = "midnight" if active else "default"
        visit("/")
        visit("/themes")
        row = page.locator(".cat-row", has=page.get_by_role("button", name="Полночь", exact=True))
        drop = row.get_by_role("button", name="Удалить тему Полночь")
        expect(page.get_by_role("button", name="Удалить тему", exact=False)).to_have_count(1)
        drop.click()
        expect(drop).to_have_text("Точно удалить?")
        assert len(installed["themes"]) == len(base) + 1, "удалилась без подтверждения"
        drop.click()
        expect(row).to_have_count(0)
        expect(page.locator(".cat-row", has_text="Стандартная").locator(".cat-upd")).to_have_text("активна")
        layout()
    page.locator('#widgets input[aria-label="Показывать «Часы»"]').locator("..").click()
    page.wait_for_function("() => true")
    assert any(any(w.get("id") == "clock" for w in (p.get("widgets") or p.get("mobile_widgets") or [])) for p in fixture.home_puts), fixture.home_puts
    page.locator("#hw-arrange-btn").click()
    page.wait_for_selector(".home-editor")
    expect(page.locator(".hw-dim")).to_have_count(0)
    page.keyboard.press("Escape")
    if page.locator("dialog.ask[open]").count():
        page.locator("dialog.ask [data-yes]").click()
    # Security HTTPS card, strict Memory provider notice, and Plugin SHA-256 integrity banner.
    visit("/security")
    expect(page.locator("#https-status")).to_have_text("HTTP")
    expect(page.locator("#https-fp")).to_contain_text("AA:BB:CC:DD")
    expect(page.locator("#https-cert")).to_have_attribute("href", "/api/security/https/cert")
    expect(page.get_by_role("button", name="Перевыпустить")).to_be_visible()
    expect(page.locator("#https-only")).to_be_disabled()
    visit("/memory")
    expect(page.get_by_text("другим сервисам история не отправляется", exact=False)).to_be_visible()
    visit("/plugins")
    page.locator('input[type="file"]').set_input_files(dict(name="weather.zip", mimeType="application/zip", buffer=b"PK\x05\x06" + b"\x00" * 18))
    consent_dialog = page.locator("dialog.ask[open]")
    expect(consent_dialog).to_contain_text("Контрольная сумма совпала с SHA256SUMS")
    expect(consent_dialog).to_contain_text("SHA-256:")
    consent_dialog.locator("[data-no]").click()
    page.close()
    print(f"Panel {width}px OK", flush=True)


def check_plugin_access(browser, width):
    """Доступ плагина — свёрнутая строка в карточке «Плагин», отдельного раздела нет."""
    fixture = Fixture()
    plugin = dict(id="youtube", name="YouTube", enabled=True, official=True, running=True, version="1.1.22",
                  kind="rust", values={}, settings=[], author="YaJarvis", size=7_500_000)
    fixture.routes["/api/plugins"]["installed"] = [plugin]
    report = dict(access=[dict(id="all", level="danger", title="Вся колонка", detail="Это отдельная программа, колонка не может её ограничить"),
                          *CONSENT["access"]], found=CONSENT["found"])
    page = browser.new_page(viewport=dict(width=width, height=900), service_workers="block")
    page.set_default_timeout(6000)
    page.route("**/*", fixture.intercept)
    page.route("**/api/plugins/youtube/access*", lambda route: route.fulfill(json=report))
    page.goto(ORIGIN + "/plugins/youtube")
    card = page.locator("section.sec").filter(has=page.get_by_role("heading", name="Плагин", exact=True))
    row = card.locator("details.access")
    expect(row).to_be_visible()
    expect(page.get_by_role("heading", name="Доступ", exact=True)).to_have_count(0)
    expect(row.locator("summary")).to_contain_text("Вся колонка · Другие плагины · Интернет и ещё 1")
    expect(row.get_by_text("Нашлось в коде")).to_be_hidden()
    row.locator("summary").click()
    expect(row.get_by_text("Нашлось в коде")).to_be_visible()
    expect(row).to_contain_text("api.open-meteo.com, 192.168.0.0/16")
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    if os.environ.get("PANEL_SHOTS"):
        page.screenshot(path=os.path.join(os.environ["PANEL_SHOTS"], f"plugin-page-{width}.png"))
    row.locator("summary").click()
    expect(row.get_by_text("Нашлось в коде")).to_be_hidden()
    if os.environ.get("PANEL_SHOTS"):
        page.screenshot(path=os.path.join(os.environ["PANEL_SHOTS"], f"plugin-page-closed-{width}.png"))
    page.close()
    print(f"Plugin access {width}px OK", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--channel", help="Playwright Chromium channel")
    parser.add_argument("widths", type=int, nargs="*", default=[320, 390, 1280])
    args = parser.parse_args()
    if not (PANEL / "index.html").is_file():
        parser.error("Build the panel first with npm run build:panel")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel=args.channel)
        for width in args.widths:
            check_plugin_access(browser, width)
            check(browser, width)
        browser.close()
