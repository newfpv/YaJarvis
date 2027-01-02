"""Offline player controls. Build the panel and run python scripts/test-player.py --channel chrome."""

import argparse
from importlib import import_module
from pathlib import Path
from urllib.parse import urlparse, parse_qs

from playwright.sync_api import expect, sync_playwright

panel = import_module("test-panel")


class Player(panel.Fixture):
    def __init__(self):
        super().__init__()
        self.commands = []
        self.replacements = {}
        self.replacement_options = {}
        self.music.update(track=None, playing=False, paused=False)
        installed = self.routes["/api/plugins"]["installed"]
        installed.append(dict(id="youtube", name="YouTube", enabled=True, official=True,
                              running=True, version="1.1.18", kind="rust", values={},
                              settings=[dict(key="uncensored_enabled", label="Искать версии без цензуры", type="bool")]))

    def intercept(self, route):
        request = route.request
        url = urlparse(request.url)
        if (url.hostname, url.path) == ("panel.test", "/api/youtube/search"):
            video = parse_qs(url.query)["q"][0]
            titles = {"original123": "Первый вариант", "explicit123": "Второй вариант"}
            return route.fulfill(json=dict(items=[dict(ID=video, Title=titles[video])]))
        if (url.hostname, url.path) == ("panel.test", "/api/youtube/replacements"):
            if request.method == "POST":
                body = request.post_data_json
                video = body["id"].removeprefix("https://youtu.be/")
                if body["marked"]:
                    self.replacements[video] = body["replacement"] or None
                else:
                    self.replacements.pop(video)
            return route.fulfill(json=dict(
                enabled=self.music.get("uncensored_enabled", False),
                items=[dict(id=video, replacement=target) for video, target in self.replacements.items()],
            ))
        if (url.hostname, url.path, request.method) == ("panel.test", "/api/music/library", "GET"):
            src = parse_qs(url.query).get("source", [""])[0]
            if src == "soundcloud":
                return route.fulfill(json=dict(
                    liked=True,
                    liked_count=12,
                    sections=[
                        dict(id="mix", label="Микс дня", icon="radio", kind="mix", query="Микс дня"),
                        dict(id="charts", label="Чарты", icon="bolt", kind="playlist", count=50),
                    ],
                    playlists=[dict(ID="sc:pl:1", Title="Избранный сет", Count=8)],
                ))
        if (url.hostname, url.path, request.method) == ("panel.test", "/api/music", "POST"):
            body = request.post_data_json
            self.commands.append(body)
            op = body["action"]
            if op == "queue_move":
                rows = self.music["next"]
                assert rows[body["index"]]["ID"] == body["expected"]
                assert rows[body["to"]]["ID"] == body["target"]
                rows.insert(body["to"], rows.pop(body["index"]))
            if op in ("play", "start"):
                if not self.music["sources"]:
                    return route.fulfill(status=400, json=dict(error="Включите музыкальный плагин"))
                self.music.update(playing=True, paused=False, track=dict(
                    ID="abcdefghijk", Title=body.get("query", "Летний вечер"), Author="Исполнитель"))
            elif op == "stop":
                self.music.update(track=None, playing=False, paused=False)
            elif op in ("pause", "resume"):
                self.music.update(playing=op == "resume", paused=op == "pause")
            elif op == "repeat":
                self.music.update(repeat_mode=body["mode"], repeat=body["mode"] == "one")
            elif op == "mark_censored":
                self.music.update(censored=body["marked"], uncensored_replacement=body["replacement"])
                self.music.pop("uncensored_suggestions", None)
                if body["marked"] and body["id"] in self.replacement_options:
                    if body["replacement"]:
                        self.music["track"]["ID"] = body["replacement"]
                    else:
                        self.music["uncensored_suggestions"] = self.replacement_options[body["id"]]
        return super().intercept(route)


def check_station(browser, width):
    fixture = Player()
    other = dict(ID="two", Title="Второе радио")
    fixture.music.update(source="radio", source_name="Радио", sources=[dict(id="radio", name="Радио")],
                         live=True, playing=True, pos=42, dur=0, queue=1, next=[other],
                         history=[], track=dict(ID="one", Title="Первое радио"))
    page = browser.new_page(viewport=dict(width=width, height=800), service_workers="block")
    page.route("**/*", fixture.intercept)
    page.set_default_timeout(5000)
    page.goto(panel.ORIGIN + "/player")
    expect(page.locator("#plh .on-air")).to_have_text("В эфире")
    expect(page.locator("#player-queue-title")).to_have_text("Другие станции")
    for selector in ("#pl-repeat", "#pl-related", "#plh .progress .jelly"):
        expect(page.locator(selector)).not_to_be_visible()
    page.get_by_role("button", name="Включить «Второе радио»").click()
    expect(page.locator("#pl-toggle")).to_be_enabled()
    page.locator("#pl-toggle").click()
    expect(page.locator("#plh .on-air")).to_have_text("Эфир на паузе")
    assert [op["action"] for op in fixture.commands] == ["id", "pause"], fixture.commands
    fixture.music.update(can_next=False, next=[], queue=0)
    page.reload()
    for selector in ("#pl-prev", "#pl-next"):
        expect(page.locator(selector)).to_be_disabled()
    expect(page.locator("#player-queue")).to_contain_text("Других станций нет")
    page.goto(panel.ORIGIN + "/")
    expect(page.locator("#np .on-air")).to_have_text("Эфир на паузе")
    fixture.music.update(live=False, dur=180, playing=True, paused=False, can_next=True)
    page.goto(panel.ORIGIN + "/player")
    expect(page.locator("#plh .on-air")).to_have_count(0)
    expect(page.locator("#plh .progress .jelly")).to_be_visible()
    expect(page.locator("#pl-repeat")).to_be_visible()
    expect(page.locator("#player-queue-title")).to_have_text("Дальше")
    page.close()
    print(f"Radio {width}px OK", flush=True)


def volume_page(browser, width, fixture, height=800):
    mobile = width <= 860
    page = browser.new_page(viewport=dict(width=width, height=height), has_touch=mobile, is_mobile=mobile,
                            service_workers="block")
    page.route("**/*", fixture.intercept)
    page.route("**/api/speaker/volume", lambda route: route.fulfill(json=dict(percent=route.request.post_data_json["percent"])))
    page.set_default_timeout(5000)
    return page


def settled(locator):
    """Место элемента, когда страница уже встала после появления."""
    box = None
    for _ in range(40):
        last, box = box, locator.bounding_box()
        if box and box == last:
            return box
        locator.page.wait_for_timeout(60)
    raise AssertionError(("элемент не встал на место", box))


def check_volume(browser, width):
    """Один ползунок, по нажатию остальные раскрываются поверх карточки и сами сворачиваются."""
    mobile = width <= 860
    fixture = Player()
    fixture.settings["music_volume"] = 40
    fixture.routes["/api/state"].update(voice_volume_set=30, voice_volume_profile="demo")
    page = volume_page(browser, width, fixture)
    opener = page.get_by_role("button", name="Громкость музыки и голоса")
    box = page.locator("#np-vol")
    mixer = box.get_by_role("group")
    music = box.get_by_role("slider", name="Громкость музыки")
    voice = box.get_by_role("slider", name="Громкость голоса")
    station = box.get_by_role("slider", name="Громкость колонки")
    for path, card in (("/", "#np"), ("/player", "#plh")):
        for source, sources in (("youtube", [dict(id="youtube", name="YouTube")]), ("yandex", []), ("", [])):
            fixture.music.update(source=source, sources=sources, playing=bool(source), track=dict(Title="Песня", Author="Певец", ID="x", Duration=90) if source else None)
            page.goto(panel.ORIGIN + path)
            expect(box.get_by_role("slider")).to_have_count(1)
            expect(station).to_be_visible()
            expect(box.locator("#vol-big")).to_have_text("55%")
            expect(box.locator(".tip")).to_have_count(0)
            expect(opener).to_have_attribute("aria-expanded", "false")
            page.evaluate("document.fonts.ready")
            before = settled(page.locator(card))
            button = opener.bounding_box()
            assert round(button["height"]) >= (44 if mobile else 32) and round(button["width"]) >= 44, button
            opener.click()
            expect(voice).to_be_visible()
            expect(opener).to_have_attribute("aria-expanded", "true")
            expect(music).to_have_count(1 if sources else 0)
            mixer.evaluate("e => Promise.all(e.getAnimations().map(a => a.finished)).then(() => 0)")
            # Высота карточки прежняя, кнопка и общая громкость на месте.
            assert page.locator(card).bounding_box() == before, (path, source, before, page.locator(card).bounding_box())
            moved = opener.bounding_box()
            assert abs(moved["y"] - button["y"]) < 1 and abs(moved["x"] + moved["width"] - button["x"] - button["width"]) < 1, (button, moved)
            area = mixer.bounding_box()
            assert area["x"] >= 0 and area["x"] + area["width"] <= width and area["y"] >= 0, area
            if source:
                assert area["y"] >= before["y"] and area["y"] + area["height"] <= before["y"] + before["height"] + 1, (area, before)
            for slider in (voice, station, *([music] if sources else [])):
                bounds = slider.bounding_box()
                assert bounds["y"] >= area["y"] and bounds["y"] + bounds["height"] <= area["y"] + area["height"] + 1, (path, source, bounds, area)
                # Ползунок сверху, а не под кнопками плеера.
                assert slider.evaluate("""e => { const r = e.getBoundingClientRect();
                    return e.contains(document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)); }"""), (path, source, "ползунок перекрыт")
            if sources:
                with page.expect_request("**/api/speaker/volume") as sent:
                    voice.press("ArrowRight")
                assert sent.value.post_data_json == dict(target="voice", percent=35, profile="demo")
                expect(voice).to_have_attribute("aria-valuenow", "35")
                expect(music).to_have_attribute("aria-valuenow", "40")
                expect(station).to_have_attribute("aria-valuenow", "55")
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
            # Сворачивается нажатием мимо, Esc и той же кнопкой.
            if source == "youtube":
                page.keyboard.press("Escape")
            elif source == "yandex":
                opener.click()
            else:
                page.mouse.click(3, 3)
            expect(mixer).to_have_count(0)
            expect(opener).to_have_attribute("aria-expanded", "false")
    # Само, через несколько секунд без движения. Пока мышь над ползунками — не сворачивается.
    page.mouse.move(3, 3)
    opener.click()
    expect(voice).to_be_visible()
    if not mobile:
        page.wait_for_timeout(4600)
        expect(voice).to_be_visible()
        page.mouse.move(3, 3)
    expect(mixer).to_have_count(0, timeout=9000)
    page.close()
    print(f"Player volume {width}px OK", flush=True)


def check_volume_widgets(browser):
    """Виджет плеера любого размера: раскрытые ползунки внутри карточки и под тем же краем."""
    for w, h in ((2, 2), (3, 3), (4, 4), (6, 6)):
        fixture = Player()
        fixture.settings["music_volume"] = 40
        fixture.routes["/api/state"].update(voice_volume_set=30, voice_volume_profile="demo")
        fixture.music.update(source="youtube", sources=[dict(id="youtube", name="YouTube")], playing=True,
                             track=dict(Title="Песня", Author="Певец", ID="x", Duration=90))
        place = dict(id="player", kind="builtin", enabled=True, size="sm", col=1, row=1, w=w, h=h)
        layout = dict(columns=12, widgets=[place], mobile_widgets=[place])
        fixture.routes["/api/state"]["panel"]["home"].update(layout)
        fixture.routes["/api/panel/widgets"]["home"].update(layout)
        page = volume_page(browser, 1440, fixture)
        page.goto(panel.ORIGIN + "/")
        row = page.locator("#np-vol")
        opener = row.locator("button")
        expect(opener).to_be_visible()
        page.evaluate("document.fonts.ready")
        card, place = settled(page.locator("#np")), settled(row)
        opener.click()
        mixer = row.get_by_role("group")
        mixer.evaluate("e => Promise.all(e.getAnimations().map(a => a.finished)).then(() => 0)")
        area = mixer.bounding_box()
        assert page.locator("#np").bounding_box() == card and row.bounding_box() == place, (w, h, place, row.bounding_box())
        assert area["x"] >= card["x"] and area["x"] + area["width"] <= card["x"] + card["width"] + 1, (w, h, area, card)
        assert area["y"] >= card["y"] and area["y"] + area["height"] <= card["y"] + card["height"] + 1, (w, h, area, card)
        assert row.get_by_role("slider", name="Громкость голоса").bounding_box()["width"] >= 100, (w, h)
        page.close()
    print("Volume widgets OK", flush=True)


def check_volume_limits(browser, width):
    """Раскрывать нечего — кнопки нет. Громкость колонки неизвестна — остаётся кнопка с подписью."""
    fixture = Player()
    page = volume_page(browser, width, fixture)
    fixture.music.update(source="yandex", sources=[])
    for path in ("/", "/player"):
        page.goto(panel.ORIGIN + path)
        expect(page.locator("#np-vol").get_by_role("slider")).to_be_visible()
        expect(page.locator("#np-vol button")).to_have_count(0)
    fixture.routes["/api/state"].update(voice_volume_set=30, voice_volume_profile="demo")
    fixture.routes["/api/state"]["speaker"].update(volume=-1, volume_pct=None)
    fixture.routes["/api/journal"].update(volume=-1, volume_pct=None)
    for path in ("/", "/player"):
        page.goto(panel.ORIGIN + path)
        opener = page.get_by_role("button", name="Громкость музыки и голоса")
        expect(opener).to_have_text("Громкость музыки и голоса")
        expect(page.locator("#np-vol").get_by_role("slider")).to_have_count(0)
        opener.click()
        expect(page.get_by_role("slider", name="Громкость голоса")).to_be_visible()
        expect(page.get_by_role("slider", name="Громкость колонки")).to_have_count(0)
    page.close()
    print(f"Volume limits {width}px OK", flush=True)


def check_plugin_volume(browser, width):
    fixture = Player()
    fixture.settings["music_volume"] = 40
    fixture.routes["/api/state"].update(voice_volume_set=30, voice_volume_profile="demo")
    fixture.music.update(source="demo", sources=[dict(id="demo", name="Плеер")], playing=True,
                         track=dict(Title="Песня", Author="Певец", ID="x", Duration=90))
    controls = [dict(plugin=f"p{i}", id="level", label="Дополнительный выход", min=1, max=91,
                     step=5, value=21, unit="%") for i in range(8)]
    edits = []
    def volume(route):
        if route.request.method == "POST":
            edit = route.request.post_data_json
            edits.append(edit)
            for c in controls:
                if (c["plugin"], c["id"]) == (edit["plugin"], edit["id"]):
                    c["value"] = edit["value"]
        route.fulfill(json=dict(controls=controls))
    for path, card in (("/", "#np"), ("/player", "#plh")):
        page = volume_page(browser, width, fixture)
        page.route("**/api/panel/volume", volume)
        page.goto(panel.ORIGIN + path)
        box = page.locator("#np-vol")
        expect(box.get_by_role("slider")).to_have_count(1)
        page.evaluate("document.fonts.ready")
        before = settled(page.locator(card))
        box.locator("button").click()
        expect(box.get_by_role("slider")).to_have_count(11)
        box.get_by_role("group").evaluate("e => Promise.all(e.getAnimations().map(a => a.finished)).then(() => 0)")
        assert page.locator(card).bounding_box() == before, (path, before, page.locator(card).bounding_box())
        area = box.get_by_role("group").bounding_box()
        assert area["y"] >= before["y"] and area["y"] + area["height"] <= before["y"] + before["height"] + 1, (area, before)
        # Первой над общей громкостью видна музыка, до остальных можно пролистать.
        first = box.get_by_role("slider", name="Громкость музыки").bounding_box()
        assert first["y"] >= area["y"] and first["y"] + first["height"] <= area["y"] + area["height"], (first, area)
        slider = box.get_by_role("slider", name="Дополнительный выход · p7")
        slider.scroll_into_view_if_needed()
        expect(slider).to_be_visible()
        expect(slider).to_have_attribute("aria-valuenow", "21")
        with page.expect_request(lambda r: r.url.endswith("/api/panel/volume") and r.method == "POST"):
            slider.press("ArrowRight")
        expect(slider).to_have_attribute("aria-valuenow", "26")
        assert edits == [dict(plugin="p7", id="level", value=26)], edits
        assert controls[0]["value"] == 21
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        page.close()
        controls[7]["value"] = 21
        edits.clear()
    print(f"Plugin volume {width}px OK", flush=True)


def check(browser, width):
    fixture = Player()
    errors = []
    page = browser.new_page(viewport=dict(width=width, height=800), has_touch=width <= 860,
                            is_mobile=width <= 860, service_workers="block")
    page.route("**/*", fixture.intercept)
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.set_default_timeout(5000)
    page.goto(panel.ORIGIN + "/")
    expect(page.locator("#np-artist")).to_have_text("Моя волна")
    expect(page.locator("#np .open-player")).to_have_attribute("href", "/player")
    page.locator("#np-form button").click()
    expect(page.locator("#np")).to_have_attribute("data-state", "playing")
    assert fixture.commands == [dict(action="start")]
    page.locator('#np [data-m="stop"]').click()
    page.locator("#np-q").fill("Джаз")
    page.locator("#np-form button").click()
    expect(page.locator("#np-title")).to_have_text("Джаз")
    assert fixture.commands[-1] == dict(action="play", query="Джаз")
    page.locator('#np [data-m="stop"]').click()
    expect(page.locator("#np-form")).to_be_visible()
    fixture.music.update(
        source="youtube",
        source_name="YouTube", repeat_mode="off",
        sources=[dict(id="youtube", name="YouTube")],
        next=[dict(ID="q1", Title="Queue 1", Author="Artist Q")],
        history=[dict(ID="h1", Title="Hist 1", Author="Artist H")],
    )
    page.goto(panel.ORIGIN + "/player")
    expect(page.locator("#plh")).to_contain_text("Музыка с YouTube")
    toggle = page.locator("#pl-toggle")
    for action, state in [("start", "playing"), ("pause", "paused"), ("resume", "playing")]:
        toggle.click()
        expect(page.locator("#plh")).to_have_attribute("data-state", state)
        assert fixture.commands[-1] == dict(action=action)
    # Подсказки громкости и меню «Не рекомендовать» закрыты при старте.
    assert not page.locator('#plh [aria-expanded="true"], #plh [href="/speaker#house"], #plh #pl-radio').count()
    fixture.music.update(uncensored_enabled=True, censor_target="abcdefghijk")
    page.reload()
    page.get_by_role("button", name="Пометить как зацензурированный").click()
    page.get_by_label("Ссылка на версию без цензуры").fill("https://youtu.be/explicit123")
    page.get_by_role("button", name="Сохранить отметку").click()
    edit_mark = page.get_by_role("button", name="Изменить отметку о цензуре")
    expect(edit_mark).to_be_visible()
    assert fixture.commands[-1] == dict(
        action="mark_censored", id="abcdefghijk", marked=True, replacement="https://youtu.be/explicit123",
    )
    edit_mark.click()
    page.get_by_role("button", name="Снять отметку").click()
    expect(page.get_by_role("button", name="Пометить как зацензурированный")).to_be_visible()
    assert fixture.commands[-1]["marked"] is False
    fixture.music.update(
        uncensored_enabled=False, censor_target="Y3SKjM_2M5k", source="youtube",
        track=dict(ID="-tmSSWl-ZoA", Title="WAP (feat. Megan Thee Stallion)", Author="Cardi B"),
    )
    page.reload()
    badge = page.get_by_role("link", name="Заменено на версию без цензуры")
    expect(badge).to_be_visible()
    expect(badge).to_have_attribute("href", "https://youtu.be/-tmSSWl-ZoA")
    fixture.music["track"]["ID"] = "Y3SKjM_2M5k"
    page.reload()
    expect(badge).to_have_count(0)
    for original, possible in [("WOBqcF6PW_8", "apWlgn-nrEE"), ("y6lDQfLIioU", "Vzy7u7I6Z0U")]:
        fixture.music.update(
            uncensored_enabled=True, censor_target=original, censored=False,
            uncensored_replacement=None, track=dict(ID=original, Title="Исходный трек", Author="Исполнитель"),
        )
        fixture.replacement_options[original] = [
            dict(id=possible, title="Найденное видео", author="Канал"),
            dict(id="alternative", title="Ещё один вариант", author="Другой канал"),
        ]
        page.reload()
        results = page.get_by_text("Возможные замены", exact=True)
        expect(results).to_have_count(0)
        page.get_by_role("button", name="Пометить как зацензурированный").click()
        page.get_by_role("button", name="Сохранить отметку").click()
        expect(results).to_be_visible()
        expect(page.get_by_role("link", name="Найденное видео · Канал")).to_have_attribute("href", f"https://youtu.be/{possible}")
        expect(page.get_by_role("link", name="Ещё один вариант · Другой канал")).to_be_visible()
        expect(page.locator("#plh")).to_have_attribute("data-state", "playing")
        expect(badge).to_have_count(0)
        assert fixture.commands[-1] == dict(
            action="mark_censored", id=original, marked=True, replacement="",
        )
        page.get_by_role("button", name="Сохранить замену").first.click()
        expect(results).to_have_count(0)
        expect(badge).to_have_attribute("href", f"https://youtu.be/{possible}")
        expect(page.locator("#plh")).to_have_attribute("data-state", "playing")
        assert fixture.commands[-1] == dict(
            action="mark_censored", id=original, marked=True, replacement=possible,
        )
    fixture.music.update(uncensored_enabled=False, censor_target=fixture.music["track"]["ID"])
    page.goto(panel.ORIGIN + "/plugins/youtube")
    summary = page.get_by_text("Замены YouTube", exact=True)
    enabled = page.get_by_role("switch", name="Искать версии без цензуры")
    expect(enabled).to_be_visible()
    expect(summary).to_have_count(0)
    enabled.press("Space")
    expect(summary).to_be_visible()
    expect(page.get_by_label("Исходное видео")).to_be_hidden()
    summary.click()
    page.get_by_label("Исходное видео").fill("https://youtu.be/original123")
    page.get_by_role("button", name="Добавить отметку").click()
    saved = page.get_by_role("list", name="Сохранённые замены")
    expect(saved).to_contain_text("Автопоиск")
    saved.get_by_role("button", name="Изменить").click()
    page.get_by_label("Версия без цензуры", exact=True).fill("explicit123")
    page.get_by_role("button", name="Сохранить изменения").click()
    expect(saved).to_contain_text("Первый вариант")
    expect(saved).to_contain_text("Второй вариант")
    for video in ("original123", "explicit123"):
        url = f"https://www.youtube.com/watch?v={video}"
        expect(saved.get_by_role("link", name=url)).to_have_attribute("href", url)
    saved.get_by_role("button", name="Снять отметку").click()
    expect(page.get_by_text("Сохранённых замен пока нет.")).to_be_visible()
    summary.click()
    expect(page.get_by_label("Исходное видео")).to_be_hidden()
    enabled.press("Space")
    expect(summary).to_have_count(0)
    page.goto(panel.ORIGIN + "/player")
    for selector in ("#pl-like", "#pl-related", "#pl-video", "#pl-repeat", "#plh a"):
        expect(page.locator(selector)).to_be_visible()
    assert page.locator("#plh").evaluate("el => el.scrollWidth <= el.clientWidth + 1")
    page.locator("#pl-video").click()
    expect(page.locator("#plh")).to_have_attribute("data-video", "open")
    video_box = page.locator("#plh iframe").evaluate("el => el.parentElement.getBoundingClientRect()")
    assert video_box["height"] <= 425, video_box
    if width >= 861:
        assert page.locator('#view[data-route="player"]').evaluate("el => getComputedStyle(el).overflowY !== 'hidden'")
    page.locator("#pl-video").click()
    expect(page.locator("#plh")).not_to_have_attribute("data-video", "open")
    expect(page.locator("#player-queue-title")).to_be_visible()
    expect(page.locator("#player-history-title")).to_be_visible()
    if width > 860:
        assert page.locator(".dj-tree").evaluate("el => el.scrollWidth <= el.clientWidth + 1")
        assert page.locator(".dj-filter input").evaluate("el => el.scrollWidth <= el.clientWidth + 2")
        page.get_by_role("button", name="Поиск музыки").click()
        expect(page.get_by_role("button", name="Всё", exact=True)).to_be_visible()
    page.get_by_role("button", name="Очередь", exact=True).click()
    if width >= 861:
        assert page.evaluate("""() => {
            const detail = document.querySelector('.dj-detail.is-queue');
            const lists = [...document.querySelectorAll('#player-queue ul')];
            return Boolean(detail && lists.length === 2 &&
                getComputedStyle(detail).overflowY === 'hidden' &&
                lists.every(el => getComputedStyle(el).overflowY === 'auto'));
        }"""), "2-column queue/history lists must scroll independently on desktop"
    expect(page.get_by_text("После очереди включать похожие треки")).to_have_count(0)
    for mode in ("all", "one", "off"):
        page.locator("#pl-repeat").click()
        expect(page.locator("#pl-repeat")).to_have_attribute("data-repeat", mode)
        assert fixture.commands[-1] == dict(action="repeat", mode=mode, source="youtube")
    page.locator("#pl-related").click()
    assert fixture.commands[-1] == dict(action="related")
    fixture.music.update(track=None, playing=False, paused=False, sources=[])
    page.reload()
    expect(page.locator("#plh")).to_contain_text("Подключите музыку")
    toggle.click()
    expect(page.locator("#toast")).to_have_text("Включите музыкальный плагин")
    expect(page.locator("#toast")).to_be_visible()
    assert page.locator("#toast").evaluate("""el => {
        const r = el.getBoundingClientRect()
        return r.left >= 0 && r.right <= innerWidth && r.top >= 0 && r.bottom <= innerHeight &&
            [...document.querySelectorAll('#pl-toggle, .phone-dock')].every(item => {
                const b = item.getBoundingClientRect()
                return !b.width || r.bottom <= b.top || r.top >= b.bottom || r.left >= b.right || r.right <= b.left
            })
    }""")
    expect(toggle).to_be_enabled()
    fixture.music.update(source="soundcloud", source_name="SoundCloud", playing=True, paused=False,
                         loading=False, track=dict(ID="sc:1", Title="Track", Author="Artist"), pos=0,
                         sources=[dict(id="soundcloud", name="SoundCloud")])
    page.reload()
    expect(page.locator("#plh")).to_contain_text("Подключаюсь к SoundCloud")
    expect(page.locator("#pl-stop")).to_be_enabled()
    page.wait_for_timeout(1150)
    expect(page.locator("#pl-cur")).to_have_text("0:00")
    fixture.music.update(pos=12)
    page.reload()
    expect(page.locator("#plh")).to_contain_text("Artist")
    if width <= 860:
        page.locator(".dj-mtabs button").nth(2).click()
    expect(page.locator('[data-tree-item="liked"]')).to_contain_text("Мне нравится")
    expect(page.locator('[data-tree-item="sec-mix"]')).to_contain_text("Микс дня")
    expect(page.locator('[data-tree-item="sec-charts"]')).to_contain_text("Чарты")
    page.locator('[data-tree-item="sec-mix"]').click()
    page.get_by_role("button", name="Слушать «Микс дня»").click()
    assert fixture.commands[-1] == dict(action="play", source="soundcloud", query="Микс дня")
    fixture.music.update(playing=False, error="треки не открылись")
    page.goto(panel.ORIGIN + "/")
    expect(page.locator("#np-artist")).to_contain_text("SoundCloud не открыл поток")
    assert not errors, errors
    if width == 390:
        dock = page.locator(".phone-dock")
        expect(dock).not_to_have_class(panel.re.compile(r"dock-hidden")) if hasattr(panel, "re") else None
        assert page.evaluate("() => !document.querySelector('.phone-dock')?.classList.contains('dock-hidden')")
        scroll_ok = page.evaluate("""async () => {
            const view = document.getElementById('view');
            const doc = document.documentElement;
            const target = (view && view.scrollHeight - view.clientHeight >= 140) ? view : doc;
            if (target.scrollHeight - target.clientHeight < 140) return 'short';
            const getY = () => target === doc ? scrollY : target.scrollTop;
            const setY = y => { if (target === doc) scrollTo(0, y); else target.scrollTop = y; };
            for (let y = 10; y <= 180; y += 10) {
                setY(y);
                await new Promise(r => setTimeout(r, 15));
            }
            const hiddenAfterDown = document.querySelector('.phone-dock')?.classList.contains('dock-hidden');
            for (let y = getY() - 6; y >= Math.max(0, getY() - 48); y -= 6) {
                setY(y);
                await new Promise(r => setTimeout(r, 15));
            }
            const hiddenAfterUp = document.querySelector('.phone-dock')?.classList.contains('dock-hidden');
            setY(0);
            return hiddenAfterDown === true && hiddenAfterUp === false ? 'ok' : `bad:${hiddenAfterDown}:${hiddenAfterUp}`;
        }""")
        assert scroll_ok in ("ok", "short"), scroll_ok
    page.close()
    print(f"Player {width}px OK", flush=True)


def check_independent_search_scroll(browser):
    fixture = Player()
    rows = [dict(ID=str(n), Title=f"Запись {n}", Author="Исполнитель") for n in range(50)]
    fixture.music.update(next=rows, queue=len(rows), track=rows[-1])
    fixture.routes["/api/music/search"] = dict(items=rows)
    page = browser.new_page(viewport=dict(width=1280, height=900), service_workers="block")
    page.route("**/*", fixture.intercept)
    page.goto(panel.ORIGIN + "/player")
    search = page.locator(".dj-tree .dj-item", has_text="Поиск музыки")
    search.click()
    page.locator(".sources button", has_text="YouTube").click()
    page.locator(".dj-pane:not([hidden]) input[placeholder]").first.fill("Тест")
    page.get_by_role("button", name="Найти", exact=True).click()
    results = page.locator(".dj-pane:not([hidden])").filter(has_text="Запись 49")
    expect(results).to_be_visible()
    results.evaluate("list => list.scrollTop = 520")
    assert results.evaluate("list => list.scrollTop") == 520
    page.get_by_role("button", name="Очередь", exact=True).click()
    queue = page.locator('#player-queue ul[aria-label="Дальше"]')
    queue.evaluate("list => list.scrollTop = 240")
    assert queue.evaluate("list => list.scrollTop") == 240
    search.click()
    expect(results).to_be_visible()
    assert results.evaluate("list => list.scrollTop") == 520
    page.get_by_role("button", name="Очередь", exact=True).click()
    assert queue.evaluate("list => list.scrollTop") == 240
    page.close()


def check_library(browser, width):
    fixture = Player()
    rows = [dict(ID=str(n), Title=f"Трек {n}", Author="Исполнитель") for n in range(4)]
    fixture.music.update(next=rows, can_reorder=True, queue=0, radio=True, playing=True, track=rows[-1])
    page = browser.new_page(viewport=dict(width=width, height=920), service_workers="block", has_touch=width <= 860)
    page.set_default_timeout(5000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.route("**/*", fixture.intercept)
    page.goto(panel.ORIGIN + "/player")
    grips = page.locator("[data-queue-index] button[aria-label^=Переместить]")
    expect(grips).to_have_count(4)
    expect(page.locator("#player-queue")).not_to_contain_text("в очереди")
    assert page.locator("[data-queue-index]").first.bounding_box()["height"] < 74
    # Hold the reply while rendering several frames. The order must already be
    # final when the pointer is released, even on a slow station.
    page.evaluate("""() => {
        const send = window.fetch;
        window.fetch = async (url, opts) => {
            if (String(url).endsWith('/api/music') && opts?.method === 'POST' &&
                JSON.parse(opts.body).action === 'queue_move') {
                const accept = await new Promise(resolve => { window.finishMove = resolve });
                window.finishMove = null;
                if (!accept) return Response.json({error:'Очередь уже изменилась'}, {status:400});
            }
            return send(url, opts);
        };
    }""")
    def finish_move(position, accept=True):
        page.wait_for_function("() => !!window.finishMove")
        assert page.evaluate("""async pos => {
            for (let i=0; i<10; i++) {
                await new Promise(requestAnimationFrame);
                const row = document.querySelector('[data-queue-index="' + pos + '"]');
                if (row.querySelector('b').textContent !== 'Трек 0' ||
                    getComputedStyle(row).opacity !== '1' || document.querySelector('body > li[inert]')) return false;
            }
            return true;
        }""", position)
        page.evaluate("ok => window.finishMove(ok)", accept)
        expect(page.locator('[data-queue-index="0"] button[aria-label^=Включить]')).to_be_enabled()
    if width > 860:
        # Scrolling dismisses hints. Let the initial player layout and scroll settle before hovering.
        like = page.locator("#pl-like")
        expect(like).to_be_enabled()
        page.evaluate("document.fonts.ready")
        like.scroll_into_view_if_needed()
        page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
        like.hover()
        hint = page.locator("body > .panel-tip")
        expect(hint).to_be_visible()
        assert hint.evaluate("e => e.matches(':popover-open') && e.getBoundingClientRect().right <= innerWidth")
        assert grips.first.get_attribute("data-tip") is None
        grips.first.hover()
        page.mouse.down()
        ghost = page.locator('body > li[inert]')
        expect(ghost).to_be_visible()
        before = ghost.bounding_box()
        page.mouse.move(before["x"] + 55, before["y"] + 100)
        after = ghost.bounding_box()
        assert after["x"] > before["x"] + 24 and after["y"] > before["y"] + 55
        page.keyboard.press("Escape")
        page.mouse.up()
        expect(ghost).to_have_count(0)
        expect(grips.first).to_have_attribute("aria-label", "Переместить «Трек 0»")
        grips.first.drag_to(grips.nth(2))
        finish_move(2)
        expect(grips.nth(2)).to_have_attribute("aria-label", "Переместить «Трек 0»")
        assert fixture.commands[-1]["action"] == "queue_move"
        grips.nth(2).press("ArrowUp")
        finish_move(1)
        expect(grips.nth(1)).to_have_attribute("aria-label", "Переместить «Трек 0»")
        grips.nth(1).drag_to(grips.first)
        finish_move(0, accept=False)
        expect(grips.nth(1)).to_have_attribute("aria-label", "Переместить «Трек 0»")
        expect(page.locator("#toast")).to_have_text("Очередь уже изменилась")
    else:
        first, third = grips.first.bounding_box(), grips.nth(2).bounding_box()
        touch = page.context.new_cdp_session(page)
        for step in range(10):
            point = dict(x=first["x"]+9, y=first["y"]+12+(third["y"]-first["y"])*step/9, id=1)
            touch.send("Input.dispatchTouchEvent", dict(type="touchMove" if step else "touchStart", touchPoints=[point]))
        touch.send("Input.dispatchTouchEvent", dict(type="touchEnd", touchPoints=[]))
        finish_move(2)
        expect(grips.nth(2)).to_have_attribute("aria-label", "Переместить «Трек 0»")
        assert fixture.commands[-1]["to"] == 2
        touch.detach()
    page.locator(".dj-mtabs button" if width <= 860 else ".dj-tree .dj-item").nth(1).click()
    page.locator(".sources button", has_text="Все").click()
    page.locator('input[placeholder="Поиск по всем сервисам…"]').fill("Тест")
    page.get_by_role("button", name="Найти", exact=True).click()
    results = page.locator(".dj-pane:not([hidden]) li")
    expect(results).to_have_count(2)
    expect(results.first).to_contain_text("Яндекс Музыка")
    expect(results.last).to_contain_text("YouTube")
    assert results.evaluate_all("rows=>new Set(rows.map(r=>getComputedStyle(r).backgroundColor)).size") == 2
    results.last.locator("button").first.click()
    page.wait_for_timeout(100)
    assert fixture.commands[-1]["source"] == "youtube"
    page.locator(".sources button", has_text="YouTube").click()
    dialog = page.get_by_role("dialog", name="Фильтры YouTube")
    filters = page.get_by_role("button", name="Фильтры")
    expect(dialog).not_to_be_visible()
    filters.click()
    expect(dialog).to_be_visible()
    assert dialog.evaluate("d => d.scrollWidth <= d.clientWidth + 1 && d.getBoundingClientRect().right <= innerWidth")
    dialog.get_by_label("Дата загрузки").select_option("week")
    page.keyboard.press("Escape")
    filters.click()
    expect(dialog.get_by_label("Дата загрузки")).to_have_value("")
    dialog.get_by_label("Дата загрузки").select_option("today")
    dialog.get_by_label("Длительность").select_option("long")
    dialog.get_by_role("button", name="Только эфиры").click()
    def searched(r): return urlparse(r.url).path == "/api/music/search" and "date=today" in r.url
    with page.expect_request(searched) as request:
        dialog.get_by_role("button", name="Применить").click()
    params = parse_qs(urlparse(request.value.url).query)
    assert params["duration"] == ["long"] and params["live"] == ["1"]
    with page.expect_request(lambda r: searched(r) and "sort=views" in r.url):
        page.get_by_label("Сортировка").select_option("views")
    page.locator(".result-types button", has_text="Плейлисты").click()
    filters.click()
    expect(dialog.get_by_label("Длительность")).to_have_count(0)
    dialog.get_by_role("button", name="Сбросить").click()
    dialog.get_by_role("button", name="Применить").click()
    if width <= 860:
        page.locator(".dj-mtabs button").nth(2).click()
    page.locator('[data-tree-item="wave"]').click()
    wave = page.get_by_role("button", name="Слушать Мою волну")
    expect(wave).to_be_visible()
    if width <= 860:
        assert wave.evaluate("button => button.getBoundingClientRect().bottom < innerHeight - 70")
    if width > 860:
        assert page.evaluate("""() => {
            const center = el => {const r = el.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]};
            const a = center(document.querySelector('.dj-detail')), b = center(document.querySelector('.wave-stage'));
            return a.every((v,i)=>Math.abs(v-b[i])<5);
        }""")
    page.route("**/api/music", lambda r: r.fulfill(status=400,json={"error":"Ошибка запуска"})
               if r.request.method=="POST" else r.fallback())
    wave.click()
    expect(page.locator("#toast")).to_have_text("Ошибка запуска")
    expect(wave).to_be_visible()
    page.unroute("**/api/music")
    wave.click()
    expect(page.locator("#player-queue-title")).to_be_visible()
    assert fixture.commands[-1] == dict(action="play", source="yandex-music", query="Моя волна")
    # The plugin only returns the next 50 rows, even for a long playlist.
    rows = [dict(ID=str(n), Title=f"Запись {n}", Author="Исполнитель") for n in range(50)]
    for total, visible in ((627, 627), (0, 50)):
        fixture.music.update(queue=total, next=rows, wave=total == 0)
        page.reload()
        expect(page.locator("[data-queue-index]")).to_have_count(50)
        expect(page.locator("#player-queue")).not_to_contain_text("в очереди")
        expect(page.get_by_role("button", name="Очередь", exact=True).locator("small")).to_have_text(str(visible))
    queue = page.locator('#player-queue ul[aria-label="Дальше"]')
    port = queue if width > 860 else page.locator("html")
    assert port.evaluate("el => getComputedStyle(el).scrollbarWidth === 'none' && el.scrollHeight > el.clientHeight")
    thumb = page.locator(".scroll-thumb.shown")
    expect(thumb).to_have_count(0)
    queue.evaluate("e=>e.append(e.lastElementChild.cloneNode(true))")
    port.evaluate("e=>e.scrollTop=70")
    page.wait_for_timeout(120)
    assert thumb.count() == 0
    queue.evaluate("e=>e.lastElementChild.remove()")
    queue.locator("li").nth(2).hover()
    before_wheel = port.evaluate("el => el.scrollTop")
    page.mouse.wheel(0, 100)
    page.wait_for_function("([el,top]) => el.scrollTop > top", arg=[port.element_handle(), before_wheel])
    page.wait_for_timeout(70)
    expect(thumb).to_have_count(0)
    with page.expect_request(lambda r: r.method == "POST" and urlparse(r.url).path == "/api/music") as selected:
        page.locator('[data-queue-index="49"] button[aria-label^=Включить]').click()
    assert selected.value.post_data_json == dict(action="queue_play", source="yandex-music", index=49, expected="49")
    assert not errors, errors
    page.close()
    print(f"Library {width}px OK", flush=True)


def check_main_source(browser, width):
    """Чужая медиатека не уводит поиск с основного источника из настроек."""
    fixture = Player()
    fixture.music.update(preferred="youtube", sources=[
        dict(id="youtube", name="YouTube"), dict(id="yandex-music", name="Яндекс Музыка")])
    page = browser.new_page(viewport=dict(width=width, height=800), service_workers="block")
    page.route("**/*", fixture.intercept)
    page.set_default_timeout(5000)
    page.goto(panel.ORIGIN + "/player")
    sections = page.locator(".dj-mtabs button" if width <= 860 else ".dj-tree .dj-item")
    if width <= 860:
        sections.nth(2).click()
    page.locator('[data-tree-item="albums"]').first.click()
    sections.nth(1).click()
    service = page.get_by_role("group", name="Музыкальный сервис")
    expect(service.get_by_role("button", name="YouTube")).to_have_attribute("aria-pressed", "true")
    service.get_by_role("button", name="Яндекс Музыка").click()
    expect(service.get_by_role("button", name="Яндекс Музыка")).to_have_attribute("aria-pressed", "true")
    page.close()
    print(f"Main source {width}px OK", flush=True)


def check_big_liked(browser, width):
    """«Мне нравится» на тысячи треков: плагин отдаёт начало, панель сама дочитывает остальное."""
    fixture = Player()
    fixture.music.update(sources=[dict(id="yandex-music", name="Яндекс Музыка")])
    track = lambda n: dict(ID=str(n), Title=f"Трек {n}", Author="Исполнитель")
    sizes = [3, 5, 8]
    asked = []

    def liked(route):
        size = sizes[min(len(asked), len(sizes) - 1)]
        asked.append(route.request.url)
        value = dict(tracks=[track(n) for n in range(1, size + 1)], total=8)
        if size < 8:
            value["partial"] = True
        route.fulfill(json=value)

    page = browser.new_page(viewport=dict(width=width, height=800), service_workers="block")
    page.route("**/*", fixture.intercept)
    page.route("**/api/music/playlist/liked*", liked)
    page.set_default_timeout(8000)
    page.goto(panel.ORIGIN + "/player")
    if width <= 860:
        page.locator(".dj-mtabs button").nth(2).click()
    page.locator('[data-tree-item="liked"]').first.click()
    count = page.locator("[data-playlist-count]")
    expect(count).to_have_text("· 3 из 8")
    expect(page.get_by_text("Трек 3", exact=True)).to_be_visible()
    expect(count).to_have_text("· 8")
    expect(page.get_by_text("Трек 8", exact=True)).to_be_attached()
    page.wait_for_timeout(2500)
    assert len(asked) == 3, asked
    page.close()
    print(f"Big liked list {width}px OK", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--channel")
    parser.add_argument("--panel", type=Path, default=panel.PANEL)
    args = parser.parse_args()
    panel.PANEL = args.panel.resolve()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel=args.channel)
        check_independent_search_scroll(browser)
        check_volume_widgets(browser)
        for width in (320, 390, 861, 1280):
            check(browser, width)
            check_station(browser, width)
        for width in (320, 390, 861, 1440):
            check_volume(browser, width)
            check_volume_limits(browser, width)
        for width in (390, 1440):
            check_plugin_volume(browser, width)
            check_library(browser, width)
            check_main_source(browser, width)
            check_big_liked(browser, width)
        browser.close()
