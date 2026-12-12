#!/usr/bin/env python3
"""Build the Android Max installation bundle from the regular arm64 release."""

import argparse
import hashlib
import os
from pathlib import Path
import platform
import subprocess
import tempfile
import zipfile


SOURCE = Path(__file__).resolve().parent
EXE = ".exe" if os.name == "nt" else ""
ASSETS = (
    "install.sh", "supervise.sh", "core.sh", "assistant-mode.sh", "yajarvis-max.rc",
    "mini1-pcm", "aplay", "amixer", "display.json", "display.lua", "max-network",
)


def run(*args, env=None):
    subprocess.run(args, check=True, env=env)


def classes(java, sdk, d8, out, *sources):
    out.mkdir()
    run(java / f"javac{EXE}", "-encoding", "UTF-8", "-source", "8", "-target", "8",
        "-Xlint:-options", "-classpath", sdk, "-d", out, *sources)
    run(java / f"java{EXE}", "-cp", d8, "com.android.tools.r8.D8", "--min-api", "28",
        "--lib", sdk, "--output", out, *out.rglob("*.class"))
    return out / "classes.dex"


def max_dns(binary):
    old = b"/etc/resolv.conf\0"
    if binary.count(old) != 1:
        raise ValueError("Unexpected Linux DNS resolver. Update the Max bundle together with the core.")
    return binary.replace(old, b"resolv.conf\0".ljust(len(old), b"\0"))


def pack(options):
    android = options.sdk / "platforms/android-28/android.jar"
    tools = options.sdk / "build-tools" / options.build_tools
    d8 = tools / "lib/d8.jar"
    java = options.java / "bin"
    host = {"Linux": "linux-x86_64", "Windows": "windows-x86_64", "Darwin": "darwin-x86_64"}[platform.system()]
    clang = options.ndk / "toolchains/llvm/prebuilt" / host / "bin" / f"clang{EXE}"
    with tempfile.TemporaryDirectory(prefix="yajarvis-max-") as tmp:
        temp = Path(tmp)
        apk_dex = classes(java, android, d8, temp / "audio", SOURCE / "MaxAudioService.java")
        unsigned, aligned = temp / "unsigned.apk", temp / "aligned.apk"
        run(tools / f"aapt2{EXE}", "link", "-I", android, "--manifest",
            SOURCE / "AndroidManifest.xml", "-o", unsigned)
        with zipfile.ZipFile(unsigned, "a") as apk:
            apk.write(apk_dex, "classes.dex")
        run(tools / f"zipalign{EXE}", "-f", "4", unsigned, aligned)
        run(java / f"java{EXE}", "-jar", tools / "lib/apksigner.jar", "sign",
            "--ks", options.keystore, "--ks-pass", "env:JARVIS_MAX_KEY_PASSWORD",
            "--out", temp / "maxaudio.apk", aligned)
        for name, sources in [
            ("playback", ("PcmPlayback",)),
            ("playback-voice", ("PcmPlaybackVoice",)),
            ("max-network", ("MaxNetwork", "MaxLocalScreen", "MaxDisplayPreview")),
        ]:
            dex = classes(java, android, d8, temp / name,
                          *(SOURCE / (source + ".java") for source in sources))
            with zipfile.ZipFile(temp / (name + ".jar"), "w", zipfile.ZIP_DEFLATED) as jar:
                jar.write(dex, "classes.dex")
        run(clang, "--target=aarch64-linux-android28", "-O2", SOURCE / "start-shell.c",
            "-o", temp / "start-shell")
        run(options.go, "build", "-trimpath", "-ldflags", "-s -w", "-o", temp / "indicator",
            SOURCE / "indicator.go", env={**os.environ, "GOOS": "android", "GOARCH": "arm64", "CGO_ENABLED": "0"})
        run("node", SOURCE / "face-presets.mjs", temp, SOURCE / "gif.mjs")
        run(os.sys.executable, SOURCE / "build-skins.py", temp, SOURCE / "gif.mjs")
        with zipfile.ZipFile(options.station) as arm, zipfile.ZipFile(options.output, "w", zipfile.ZIP_DEFLATED) as bundle:
            bundle.writestr("jarvisd", max_dns(arm.read("jarvisd")))
            for name in ("wake.bin", "oww.bin", "wake_oww.bin"):
                bundle.writestr(name, arm.read(name))
            for name in ASSETS:
                bundle.writestr(name, (SOURCE / name).read_bytes().replace(b"\r\n", b"\n"))
            for name in ("maxaudio.apk", "playback.jar", "playback-voice.jar", "start-shell",
                         "indicator", "max-network.jar"):
                bundle.write(temp / name, name)
            for gif in sorted(temp.glob("*.gif")):
                bundle.write(gif, gif.name)
            for gif in sorted((temp / "skins").glob("*/*.gif")):
                bundle.write(gif, f"skin-{gif.parent.name}-{gif.name}")
            if options.stock_spotter:
                bundle.write(options.stock_spotter, "max-alisa-spot")
            if options.youtube:
                with zipfile.ZipFile(options.youtube) as youtube:
                    bundle.writestr("youtube.json", youtube.read("plugin.json"))
                    bundle.writestr("youtube.bin", max_dns(youtube.read("plugin")))
    digest = hashlib.sha256(options.output.read_bytes()).hexdigest()
    print(f"{digest}  {options.output.name}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for argument in ("station", "output", "sdk", "ndk", "java", "keystore"):
        parser.add_argument("--" + argument, type=Path, required=True)
    parser.add_argument("--build-tools", default="34.0.0")
    parser.add_argument("--go", default="go")
    parser.add_argument("--youtube", type=Path)
    parser.add_argument("--stock-spotter", type=Path)
    pack(parser.parse_args())
