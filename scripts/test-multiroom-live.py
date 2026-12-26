#!/usr/bin/env python3
"""Live end-to-end smoke test for YaJarvis multiroom & stereo pair API.

Usage:
  python scripts/test-multiroom-live.py --lead http://yajarvis.local:8080
  python scripts/test-multiroom-live.py --lead http://<speaker-ip>:8080 --source youtube --play-sec 5 --check-logs
  JARVIS_LEAD_URL=http://yajarvis.local:8080 JARVIS_PANEL_PASSWORD=... python scripts/test-multiroom-live.py --query "lofi hip hop"

Never reads speaker secrets/settings files: authenticates via POST /api/login
using --password, JARVIS_PANEL_PASSWORD, or an interactive prompt.
"""

from __future__ import annotations

import argparse
import getpass
import http.cookiejar
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request


class PanelClient:
    def __init__(self, base_url: str, timeout: float = 12.0) -> None:
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self.cookies = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.cookies))

    def request(self, method: str, path: str, payload: dict | None = None) -> tuple[int, dict]:
        url = f"{self.base_url}{path}"
        headers = {"Accept": "application/json"}
        data = None
        if payload is not None:
            data = json.dumps(payload).encode("utf-8")
            headers["Content-Type"] = "application/json; charset=utf-8"
        if method.upper() != "GET":
            headers["X-Jarvis"] = "1"
        req = urllib.request.Request(url, data=data, headers=headers, method=method.upper())
        try:
            with self.opener.open(req, timeout=self.timeout) as resp:
                raw = resp.read().decode("utf-8", errors="replace")
                return resp.status, (json.loads(raw) if raw.strip() else {})
        except urllib.error.HTTPError as err:
            raw = err.read().decode("utf-8", errors="replace")
            try:
                parsed = json.loads(raw) if raw.strip() else {}
            except json.JSONDecodeError:
                parsed = {"raw": raw}
            return err.code, parsed

    def login(self, password: str) -> None:
        code, body = self.request("POST", "/api/login", {"password": password})
        if code != 200:
            raise RuntimeError(f"Login failed (HTTP {code}): {body.get('error', body)}")

    def get_outputs(self) -> dict:
        code, body = self.request("GET", "/api/audio-bridge/outputs")
        if code != 200:
            raise RuntimeError(f"GET /api/audio-bridge/outputs failed (HTTP {code}): {body}")
        return body

    def set_output(self, payload: dict) -> dict:
        code, body = self.request("POST", "/api/audio-bridge/output", payload)
        if code != 200:
            raise RuntimeError(f"POST /api/audio-bridge/output {payload} failed (HTTP {code}): {body}")
        return body

    def get_music(self) -> dict:
        code, body = self.request("GET", "/api/music")
        if code != 200:
            raise RuntimeError(f"GET /api/music failed (HTTP {code}): {body}")
        return body

    def music_action(self, payload: dict) -> dict:
        code, body = self.request("POST", "/api/music", payload)
        if code not in (200, 201, 202):
            raise RuntimeError(f"POST /api/music {payload} failed (HTTP {code}): {body}")
        return body

    def print_filtered_logs(self, limit: int = 20) -> None:
        code, body = self.request("GET", "/api/logs")
        if code != 200:
            print(f"  [LOGS] HTTP {code}")
            return
        lines: list[str] = []
        if isinstance(body, dict):
            raw = body.get("lines") or body.get("logs") or body.get("items") or []
            if isinstance(raw, str):
                lines = raw.splitlines()
            elif isinstance(raw, list):
                lines = [
                    x if isinstance(x, str) else f"{x.get('ts', '')} {x.get('msg', x)}"
                    for x in raw
                ]
        pat = re.compile(r"(стерео|мультирум|групп|громкост|перенес|multiroom|stereo|music|youtube|audio[- ]?bridge|output)", re.IGNORECASE)
        matched = [ln for ln in lines if pat.search(ln)]
        tail = (matched or lines)[-limit:]
        print(f"  [LOGS] last {len(tail)} relevant lines:")
        for ln in tail:
            safe = re.sub(r"(?i)(password|token|secret|key)\s*[:=]\s*\S+", r"\1=REDACTED", str(ln))
            print(f"    {safe}")


def run_adb_snapshot(label: str, adb_target: str) -> None:
    if not adb_target:
        return
    cmd = (
        "cat /data/opt/jarvisd/speaker-group.json 2>/dev/null "
        "| sed -E 's/\"key\":\\[[^]]*\\]/\"key\":\"REDACTED\"/g'"
    )
    try:
        res = subprocess.run(
            ["adb", "-s", adb_target, "shell", cmd],
            capture_output=True,
            text=True,
            timeout=10,
        )
        out = res.stdout.strip()
        out = re.sub(r'"key"\s*:\s*\[[^\]]*\]', '"key":"REDACTED"', out)
        print(f"  [ADB {label}] speaker-group.json: {out or '(absent)'}")
    except Exception as exc:
        print(f"  [ADB {label}] error: {exc}")


def step(num: int, total: int, title: str) -> None:
    print(f"\n[{num}/{total}] {title}")


def assert_cond(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)
    print(f"  PASS: {msg}")


def main() -> int:
    lead_env = os.environ.get("JARVIS_LEAD_URL", "")
    parser = argparse.ArgumentParser(description="Live YaJarvis multiroom & stereo pair smoke test")
    parser.add_argument(
        "--lead",
        default=lead_env,
        required=not bool(lead_env),
        help="Lead speaker panel URL, e.g. http://yajarvis.local:8080 (or JARVIS_LEAD_URL env)",
    )
    parser.add_argument(
        "--lead-adb",
        default="",
        help="Optional lead ADB serial (e.g. <ip>:5555) for --check-logs",
    )
    parser.add_argument(
        "--peer-adb",
        default="",
        help="Optional peer ADB serial (e.g. <ip>:5555) for --check-logs",
    )
    parser.add_argument("--password", default="", help="Panel password (or use JARVIS_PANEL_PASSWORD env)")
    parser.add_argument("--source", default="youtube", help="Music source id (default: youtube)")
    parser.add_argument("--query", default="", help="Optional search query for play action")
    parser.add_argument("--play-sec", type=float, default=5.0, help="Seconds to hold each playback state")
    parser.add_argument(
        "--check-logs",
        action="store_true",
        help="Print filtered panel logs and optional redacted speaker-group.json via ADB",
    )
    args = parser.parse_args()

    password = args.password or os.environ.get("JARVIS_PANEL_PASSWORD", "")
    if not password:
        password = getpass.getpass("Пароль панели: ")
    if not password:
        print("ERROR: пустой пароль панели", file=sys.stderr)
        return 2

    client = PanelClient(args.lead)
    total = 10
    logged_in = False
    started_music = False
    hold = max(1.0, args.play_sec)
    short_hold = min(3.0, hold)

    try:
        step(1, total, f"Вход в панель {args.lead}")
        client.login(password)
        logged_in = True
        print("  PASS: сессия получена")

        step(2, total, "Проверка доступности /api/audio-bridge/outputs и онлайн-колонки")
        initial = client.get_outputs()
        assert_cond(initial.get("available") is True, "available == True")
        peers = [
            o for o in initial.get("outputs", [])
            if o.get("kind") == "house" and o.get("online") is True
        ]
        assert_cond(len(peers) >= 1, f"найдена онлайн-колонка в доме ({len(peers)})")
        peer = peers[0]
        peer_id = peer["house_id"]
        peer_name = peer["label"]
        peer_wire = peer["id"]
        local_name = initial.get("local_name", "Колонка")
        print(f"  INFO: lead='{local_name}', peer='{peer_name}' ({peer_wire})")

        # Ensure clean baseline before starting playback.
        if initial.get("stereo_side") != "off":
            client.set_output({"stereo": {"partner_id": "", "side": "off"}})

        step(3, total, f"Запуск музыки ({args.source})")
        if args.query:
            music_req = {"action": "play", "source": args.source, "query": args.query}
        elif args.source == "youtube":
            music_req = {"action": "play", "source": "youtube", "query": "lofi chill beats"}
        else:
            music_req = {"action": "start"}
        client.music_action(music_req)
        started_music = True
        music_state: dict = {}
        deadline = time.time() + 20.0
        while time.time() < deadline:
            music_state = client.get_music()
            if music_state.get("playing") is True:
                break
            time.sleep(1.0)
        track = (music_state.get("track") or {}).get("Title") or (music_state.get("track") or {}).get("title") or ""
        assert_cond(music_state.get("playing") is True, f"playing == True (track='{track}')")
        time.sleep(hold)

        step(4, total, f"Перенос вывода только на «{peer_name}»")
        snap = client.set_output({"target": peer_wire})
        assert_cond(snap.get("active_ids") == [peer_wire], f"active_ids == [{peer_wire!r}]")
        if args.check_logs:
            run_adb_snapshot("lead", args.lead_adb)
        time.sleep(hold)

        step(5, total, "Включение режима «Все колонки»")
        snap = client.set_output({"target": "all"})
        assert_cond(snap.get("all_active") is True, f"all_active == True ({snap.get('active_ids')})")
        time.sleep(hold)

        step(6, total, f"Отключение ведущей колонки «{local_name}» через toggle")
        snap = client.set_output({"toggle": "station"})
        assert_cond("station" not in (snap.get("active_ids") or []), f"station отключена ({snap.get('active_ids')})")
        time.sleep(short_hold)

        step(7, total, f"Создание стереопары L={local_name} + R={peer_name}")
        snap = client.set_output({"stereo": {"partner_id": peer_id, "side": "left"}})
        assert_cond(snap.get("stereo_side") == "left", "stereo_side == 'left'")
        outputs_by_id = {o["id"]: o for o in snap.get("outputs", [])}
        assert_cond(outputs_by_id.get("station", {}).get("channel") == "L", "station channel == 'L'")
        assert_cond(outputs_by_id.get(peer_wire, {}).get("channel") == "R", f"{peer_wire} channel == 'R'")
        if args.check_logs:
            run_adb_snapshot("lead", args.lead_adb)
            run_adb_snapshot("peer", args.peer_adb)
            client.print_filtered_logs(20)
        time.sleep(hold)

        step(8, total, f"Смена каналов L <-> R (R={local_name} + L={peer_name})")
        snap = client.set_output({"stereo": {"partner_id": peer_id, "side": "right"}})
        assert_cond(snap.get("stereo_side") == "right", "stereo_side == 'right'")
        time.sleep(short_hold)

        step(9, total, "Разъединение стереопары и возврат на локальную колонку")
        snap = client.set_output({"stereo": {"partner_id": "", "side": "off"}})
        assert_cond(snap.get("stereo_side") == "off", "stereo_side == 'off'")
        assert_cond(snap.get("active_ids") == ["station"], f"active_ids == ['station'] (got {snap.get('active_ids')})")
        time.sleep(2.0)

        step(10, total, "Остановка музыки")
        client.music_action({"action": "stop"})
        started_music = False
        time.sleep(1.0)
        music_after = client.get_music()
        assert_cond(music_after.get("playing") is False, "playing == False")

        if args.check_logs:
            run_adb_snapshot("lead", args.lead_adb)
            run_adb_snapshot("peer", args.peer_adb)
            client.print_filtered_logs(20)

        print("\nALL CHECKS PASSED")
        return 0
    except Exception as exc:
        print(f"\nFAIL: {exc}", file=sys.stderr)
        return 1
    finally:
        if logged_in:
            try:
                client.set_output({"stereo": {"partner_id": "", "side": "off"}})
            except Exception as cleanup_exc:
                print(f"  [cleanup] unpair warning: {cleanup_exc}", file=sys.stderr)
            if started_music:
                try:
                    client.music_action({"action": "stop"})
                except Exception as cleanup_exc:
                    print(f"  [cleanup] stop warning: {cleanup_exc}", file=sys.stderr)


if __name__ == "__main__":
    raise SystemExit(main())
