import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile



WIDTH, HEIGHT = 25, 16
STYLES = ("Mochi", "Bubu", "Niko", "Lumi", "Nova", "Orbit", "Retro", "Aura")


def blend(value, low=0, high=255):
    return max(low, min(high, int(value)))


def face(style, mood, mouth, *, live=False):
    pixels = [0] * (WIDTH * HEIGHT)

    def led(x, y, value, *, replace=False):
        if 0 <= x < WIDTH and 0 <= y < HEIGHT:
            i = y * WIDTH + x
            pixels[i] = blend(value) if replace else max(pixels[i], blend(value))

    def pattern(x, y, rows):
        values = {".": 0, ":": 56, "+": 118, "#": 203, "@": 255}
        for dy, row in enumerate(rows):
            for dx, dot in enumerate(row):
                if dot != ".":
                    led(x + dx, y + dy, values[dot])

    if style == "Aura":
        for y in range(HEIGHT):
            for x in range(WIDTH):
                contour = math.hypot((x - 12) / 8.6, (y - 7.25) / 7.4)
                if contour < 1:
                    light = 73 + 35 * (12 - x) / 8 - 13 * (y - 6) / 8
                    led(x, y, light * min(1, (1 - contour) * 5))
        centers = (8, 16)
    else:
        centers = (6, 18)

    for n, cx in enumerate(centers):
        cy = 6.25 if style != "Niko" else 6.5
        if style == "Aura":
            cy = 6.4
        if mood in {"blink", "joy", "empathy"}:
            y = int(cy)
            if mood == "blink":
                pattern(cx - 3, y, [":+###+:"])
            elif mood == "joy":
                pattern(cx - 3, y - 2, ["..+@+..", ".#...#.", "+.....+"])
            else:
                tilt = ["....+#.", ".+##+..", "+......"]
                pattern(cx - 3, y - 1, tilt if n == 0 else [s[::-1] for s in tilt])
            continue

        rx, ry = {
            "Mochi": (4, 4.7), "Bubu": (4.15, 3.8), "Niko": (4.4, 3.1),
            "Lumi": (3.65, 4.75), "Nova": (3.65, 3.85), "Orbit": (3.65, 4.45),
            "Retro": (3.6, 2.8), "Aura": (2.65, 2.45),
        }[style]
        if mood == "surprise":
            ry += 0.65
            if style != "Aura":
                cy -= 0.5
        for y in range(1, 12):
            for x in range(cx - 5, cx + 6):
                u, v = (x - cx) / rx, (y - cy) / ry
                if style == "Niko":
                    v += (0.32 if n == 0 else -0.32) * u
                if style in {"Nova", "Retro"}:
                    d = (abs(u) ** 5 + abs(v) ** 5) ** 0.2
                else:
                    d = math.hypot(u, v)
                edge = max(0, min(1, (1.13 - d) * 4))
                if not edge:
                    continue
                upper = max(0, -v)
                if style in {"Bubu", "Nova"}:
                    value = 143 + 72 * upper + 20 * (1 - abs(u))
                elif style == "Aura":
                    value = 17 + 123 * math.exp(-((d - 0.87) / 0.21) ** 2) * upper
                elif style in {"Orbit", "Retro"}:
                    value = 17 + 182 * math.exp(-((d - 0.83) / 0.23) ** 2)
                    if style == "Retro" and abs(v) < 0.15 and abs(u) < 0.57:
                        value = 222
                else:
                    value = 26 + (135 + 75 * upper) * math.exp(-((d - 0.78) / 0.24) ** 2)
                    if style == "Lumi":
                        value += 30 * max(v, 0)
                led(x, y, value * edge, replace=style == "Aura")
        if style not in {"Nova", "Retro"}:
            pattern(cx - 2, int(cy) - 2, ["@+", "+:"] if style != "Aura" else ["@"])

    if style == "Niko":
        pattern(1, 1, ["+:.......", ".+:......"])
        pattern(15, 1, [".......:+", "......:+."])
        pattern(11, 10, [".+:"])
    if style in {"Mochi", "Lumi", "Niko", "Bubu"}:
        pattern(2, 10, [":+::"])
        pattern(19, 10, ["::+:"])
    if style == "Orbit":
        for cx in centers:
            pattern(cx - 1, 5, [".#.", ".+.", ".:."])

    if live and mouth:
        shapes = [
            [".+###++.", "..:++:.."],
            [".+####+.", "+:....:+", ".+####+."],
            ["..+##+..", ".+:..:+.", ".#....#.", "..+##+.."],
        ]
        if mood == "joy":
            shapes[1] = ["+#.....#+", ".@+...+@.", "..+@@@+.."]
        if mood == "surprise":
            shapes[0] = ["...+#+...", "...+#+..."]
            shapes[1] = ["...+#+...", "..+...+..", "...##+..."]
        pattern(8, 11, shapes[mouth - 1])
    elif live and mood == "surprise":
        pattern(10, 12, [".+#+."])
    elif mood == "surprise":
        pattern(10, 10, [".+#+.", "+...+", "#...#", ".##+."])
    elif mood == "empathy":
        pattern(9, 12, ["..+##+.", ".+....+"])
    elif mood == "joy":
        pattern(8, 11, ["+#.....#+", ".@+...+@.", "..+@@@+.."])
    elif mouth:
        shapes = [
            [".+###++.", "..:++:.."],
            [".+####+.", "+:....:+", ".+####+."],
            ["..+##+..", ".+:..:+.", ".#....#.", "..+##+.."],
        ]
        pattern(8, 11, shapes[mouth - 1])
    elif style == "Retro":
        pattern(9, 11, ["+#####:", "#.....#", ":#####+"])
    else:
        pattern(8, 11, ["+.......+", ".#.....#.", "..+###+..", "...:::..."])
    return pixels


def build_skins(output, encoder):
    themes = {}

    def frame(name, mood="neutral", mouth=0, delay=160):
        return dict(data=face(name, mood, mouth, live=True), delay=delay)

    for name in STYLES:
        presets = {
            "listening": [frame(name, delay=106), frame(name, "blink", delay=9), frame(name, delay=45)],
            "thinking": [frame(name, "empathy", delay=90), frame(name, "blink", delay=9),
                         frame(name, "empathy", delay=61)],
            "speaking": [frame(name, delay=160)],
        }
        for mood, asset in (("neutral", "mouth"), ("joy", "joy"), ("surprise", "surprise"), ("empathy", "empathy")):
            for mouth in range(4):
                presets[f"{asset}-{mouth}"] = [frame(name, mood, mouth)]
        themes[name.lower()] = presets

    with tempfile.TemporaryDirectory(prefix="max-face-skins-") as directory:
        source = Path(directory) / "skins.json"
        source.write_text(json.dumps(themes), encoding="utf-8")
        subprocess.run(["node", str(Path(__file__).with_name("max-face-skins.mjs")),
                        str(output), str(encoder), str(source)], check=True)
if __name__ == "__main__":
    build_skins(*(Path(arg) for arg in sys.argv[1:]))
