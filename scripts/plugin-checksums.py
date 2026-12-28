"""Обновляет plugins/checksums.txt по релизам официальных плагинов из plugins/index.json.

Запускать после каждой смены версии в index.json: python scripts/plugin-checksums.py
По этим суммам колонка узнаёт оригинальный архив плагина, даже если сама до GitHub не достаёт.
"""

import json
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

PLUGINS = Path(__file__).resolve().parent.parent / "plugins"


def sums(item):
    name, version = item["id"], item["version"]
    url = f"https://github.com/newfpv/yajarvis-plugin-{name}/releases/download/v{version}/SHA256SUMS"
    with urllib.request.urlopen(url, timeout=30) as response:
        lines = response.read().decode().splitlines()
    found = []
    for line in lines:
        digest, asset = line.split()
        asset = asset.lstrip("*")
        if len(digest) == 64 and asset.startswith("jarvis-plugin") and asset.endswith(".zip"):
            found.append(f"{digest.lower()}  {name}/{version}/{asset}")
    if not found:
        raise SystemExit(f"{url}: нет сумм архивов")
    return sorted(found, key=lambda line: line.split()[1])


items = json.loads((PLUGINS / "index.json").read_text(encoding="utf-8"))["plugins"]
with ThreadPoolExecutor(6) as pool:
    lines = [line for part in pool.map(sums, items) for line in part]
(PLUGINS / "checksums.txt").write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
print(f"{len(items)} плагинов, {len(lines)} архивов")
