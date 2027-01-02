"""Station 1 boot and fallback tests. Run only extracted functions against temporary files."""
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest

SCRIPT = (Path(__file__).resolve().parents[2] / "station/jarvisd.sh").read_text()


def function(name):
    start = SCRIPT.index("\n" + name + "() ") + 1
    end = "\n)" if SCRIPT[start:].startswith(name + "() (") else "\n}"
    return SCRIPT[start:SCRIPT.index(end, start) + len(end)]


class Boot(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.file = self.root / "start.sh"
        self.line = "/system/bin/sh " + str(self.root) + "/jarvisd.sh boot > /dev/null 2>&1 &\n"
        self.base = "D=" + shlex.quote(str(self.root)) + """
RUN=$D
BOOT_SCRIPT=$D/start.sh
LOG=$D/log
PID=$D/pid
LOOP=$D/loop
ANDROID=1
SHELL_BIN=/bin/sh
NO_ALICE=$D/no-alice
NO_ALICE_TRY=$D/no-alice.trying
NO_ALICE_FAILED=$D/no-alice.failed
QUIET_ACTIVE=$D/no-alice.active
"""
        self.base += function("android_boot_script").replace("/data/local/jarvis/data", str(self.root)) + "\n"

    def run_sh(self, body, success=True):
        result = subprocess.run(["sh", "-c", self.base + body], cwd=self.root, capture_output=True, timeout=5)
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return result.stdout

    def test_backup_newline_idempotence_and_removal(self):
        source = "#!/bin/sh\n# other jarvisd.sh boot\nprintf hello"
        self.file.write_text(source)
        self.file.chmod(0o750)
        for _ in range(2):
            self.run_sh("android_boot_script on")
            self.assertEqual(self.file.read_text(), source + "\n" + self.line)
            self.assertEqual((self.root / "start.sh.pre-yajarvis").read_text(), source)
            self.assertEqual(self.file.stat().st_mode & 0o777, 0o750)
        self.file.write_text(self.file.read_text() + "echo later\n")
        for _ in range(2):
            self.run_sh("android_boot_script off")
            self.assertEqual(self.file.read_text(), source + "\necho later\n")

    def test_missing_invalid_or_symlink_boot_file(self):
        self.run_sh("android_boot_script on", False)
        self.assertFalse(self.file.exists())
        self.file.write_text("if then\n")
        self.run_sh("android_boot_script on", False)
        self.assertEqual(self.file.read_text(), "if then\n")
        self.file.unlink()
        self.file.symlink_to(self.root / "other")
        self.run_sh("android_boot_script on", False)
        self.assertFalse((self.root / "other").exists())

    def test_microphone_must_belong_to_current_installation(self):
        self.base += function("hook_state") + "\n"
        maps = self.root / "maps"
        current = f"fff000-fff123 r-xp 0 00:01 48 {self.root}/vqe_tap.so\n"
        old = "fff000-fff123 r-xp 0 00:01 49 /data/opt/jarvisd/vqe_tap.so\n"
        for rows, expected in [("", b"missing"), (current, b"loaded"), (old, b"deleted"),
                               (old + current, b"deleted"), (current.strip() + " (deleted)\n", b"deleted")]:
            maps.write_text(rows)
            self.assertEqual(self.run_sh('hook_state "$D"').strip(), expected)

    def prepare_quiet(self):
        for name in ("vqe_tap.so", "alice_mute.so", "no-alice"):
            (self.root / name).touch()
        self.base += """
running() { return 0; }
sleep() { :; }
sync() { :; }
stop() { echo stop; }
start() { echo start; }
voice_quiet_loaded() { return 0; }
fake_busybox() {
    [ "$1" = wget ] || exit 1
    cat "$D/health"
}
"""
        for name in ("quiet_fail", "android_quiet_begin", "android_quiet_healthy", "android_quiet_watch"):
            self.base += function(name).replace("/system/bin/busybox-smp", "fake_busybox") + "\n"
        self.assertNotIn("reboot", self.base)
        self.run_sh("android_quiet_begin")
        self.assertTrue((self.root / "no-alice.trying").exists())

    def test_confirms_local_health_without_wifi(self):
        self.prepare_quiet()
        (self.root / "health").write_text('{"ready":true,"mic":true}')
        self.run_sh("android_quiet_healthy", False)
        (self.root / "port").write_text("8080")
        self.assertEqual(self.run_sh("android_quiet_watch"), b"")
        self.assertTrue((self.root / "no-alice").exists())
        self.assertTrue((self.root / "no-alice.active").exists())
        self.assertFalse((self.root / "no-alice.trying").exists())

    def test_failed_mic_restarts_only_jarvis_once(self):
        self.prepare_quiet()
        (self.root / "health").write_text('{"ready":true,"mic":false}')
        (self.root / "port").write_text("8080")
        self.assertEqual(self.run_sh("android_quiet_watch"), b"stop\nstart\n")
        self.assertEqual(self.run_sh("android_quiet_watch"), b"")
        self.assertTrue((self.root / "no-alice.failed").exists())
        for name in ("no-alice", "no-alice.trying", "no-alice.active"):
            self.assertFalse((self.root / name).exists())

    def test_interrupted_boot_does_not_repeat(self):
        self.prepare_quiet()
        self.run_sh("android_quiet_begin")
        self.assertFalse((self.root / "no-alice.trying").exists())
        self.assertFalse((self.root / "no-alice.active").exists())
        self.assertTrue((self.root / "no-alice.failed").exists())


    def prepare_net(self):
        self.base += """
echo $$ > "$LOOP"
ip() {
    printf '%s\\n' "$*" >> "$D/ip.calls"
    case "$1 $2" in
        "route get")
            if [ -f "$D/broken" ]; then
                if [ -f "$D/route-still-broken" ] || [ ! -f "$D/rule-added" ]; then return 2; fi
            fi
            return 0 ;;
        "route show")
            if [ -f "$D/routes" ]; then cat "$D/routes"; return; fi
            printf '%s\\n' "unreachable default dev lo table 0 proto unspec" "default via 192.168.1.1 dev wlan0 table wlan0 proto static" ;;
        "rule show")
            if [ -f "$D/other-rule" ]; then echo "22000: from all lookup eth0"; return; fi
            [ -f "$D/rule-added" ] && printf '22000:\\tfrom all fwmark 0x0/0xffff lookup wlan0\\n' ;;
        "rule add") touch "$D/rule-added" ;;
    esac
    return 0
}
dns_stub_on() { echo dns >> "$D/dns.calls"; }
sleep() {
    echo x >> "$D/sleeps"
    [ "$(wc -l < "$D/sleeps")" -ge "${SLEEP_LIMIT:-1}" ] && touch "$D/disabled"
}
date() { echo DATE; }
reboot() { echo REBOOT >> "$D/reboot.calls"; }
"""
        self.base += function("android_net_watch") + "\n"

    def test_net_watch_restores_lost_rule(self):
        self.prepare_net()
        (self.root / "broken").touch()
        self.run_sh("android_net_watch $$")
        calls = (self.root / "ip.calls").read_text()
        self.assertIn(
            "rule add priority 22000 from all fwmark 0x0/0xffff lookup wlan0", calls
        )
        self.assertIn(
            "сеть: добавлено правило 22000 через таблицу wlan0",
            (self.root / "log").read_text(),
        )
        self.assertEqual((self.root / "dns.calls").read_text(), "dns\n")
        self.assertFalse((self.root / "reboot.calls").exists())

    def test_net_watch_leaves_healthy_network_alone(self):
        self.prepare_net()
        self.run_sh("android_net_watch $$")
        self.assertEqual((self.root / "ip.calls").read_text(), "route get 1.1.1.1\n")

    def test_net_watch_exits_when_loop_replaced(self):
        self.prepare_net()
        self.run_sh('echo 0 > "$LOOP"; android_net_watch $$')
        self.assertFalse((self.root / "ip.calls").exists())
        self.assertFalse((self.root / "dns.calls").exists())

    def test_net_watch_does_not_override_another_rule(self):
        self.prepare_net()
        (self.root / "broken").touch()
        (self.root / "other-rule").touch()
        self.run_sh("android_net_watch $$")
        self.assertFalse((self.root / "rule-added").exists())

    def test_net_watch_ignores_other_interfaces_and_ambiguous_routes(self):
        self.prepare_net()
        (self.root / "broken").touch()
        for routes in ["default via 192.0.2.1 dev eth0 table eth0",
                       "default via 192.0.2.1 dev wlan0 table main",
                       "default dev tun0 table 1020\ndefault via 192.0.2.1 dev wlan0 table wlan0"]:
            (self.root / "disabled").unlink(missing_ok=True)
            (self.root / "routes").write_text(routes)
            self.run_sh("android_net_watch $$")
            self.assertFalse((self.root / "rule-added").exists())

    def test_net_watch_warns_once_without_reboot(self):
        self.prepare_net()
        (self.root / "broken").touch()
        (self.root / "route-still-broken").touch()
        self.run_sh("SLEEP_LIMIT=2; android_net_watch $$")
        adds = [
            line
            for line in (self.root / "ip.calls").read_text().splitlines()
            if line.startswith("rule add")
        ]
        self.assertEqual(
            adds, ["rule add priority 22000 from all fwmark 0x0/0xffff lookup wlan0"]
        )
        lines = (self.root / "log").read_text().splitlines()
        self.assertEqual(
            [line for line in lines if "нет маршрута наружу" in line],
            ["DATE сеть: нет маршрута наружу (таблица wlan0) — проверю снова"],
        )
        self.assertFalse((self.root / "reboot.calls").exists())
        self.assertEqual((self.root / "dns.calls").read_text(), "dns\ndns\n")

    def test_is_elf64_without_od(self):
        self.base += function("is_elf64") + "\n"
        elf64 = self.root / "elf64"
        elf32 = self.root / "elf32"
        script = self.root / "script"
        elf64.write_bytes(b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 16)
        elf32.write_bytes(b"\x7fELF\x01\x01\x01\x00" + b"\x00" * 16)
        script.write_bytes(b"#!/system/bin/sh\n")
        self.run_sh('is_elf64 "$D/elf64"', True)
        self.run_sh('is_elf64 "$D/elf32"', False)
        self.run_sh('is_elf64 "$D/script"', False)
        self.assertFalse((self.root / ".elf.hdr").exists())
        self.assertFalse((self.root / ".elf64.sig").exists())

    def test_android_hook_on_installs_updates_wrapper_and_logs_non_elf64(self):
        self.assertIn('tr() { /system/bin/busybox-smp tr "$@"; }', SCRIPT)
        self.assertIn('head() { /system/bin/busybox-smp head "$@"; }', SCRIPT)
        self.assertIn("\nmic-on)\n", SCRIPT)
        self.assertNotIn("od -An", SCRIPT)

        run_dir = self.root / "run"
        maind = self.root / "maind"
        (self.root / "vqe_tap.so").write_bytes(b"tap")
        (self.root / "ring_guard.so").write_bytes(b"ring")
        maind.write_bytes(b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 16)
        maind.chmod(0o755)
        hook_env = (
            f"RUN={shlex.quote(str(run_dir))}\n"
            f"MAIND={shlex.quote(str(maind))}\n"
            "mounted() { [ -f \"$D/is_mounted\" ]; }\n"
            "mount() { echo \"$*\" >> \"$D/mount.calls\"; touch \"$D/is_mounted\"; }\n"
            "restart_voice() { echo \"$*\" >> \"$D/restart.calls\"; }\n"
            "date() { echo DATE; }\n"
        )
        self.base += hook_env + function("is_elf64") + "\n" + function("android_hook_on") + "\n"
        self.run_sh("android_hook_on")
        self.assertTrue((self.root / "real" / "maind").is_file())
        self.assertEqual(run_dir.stat().st_mode & 0o777, 0o755)
        self.assertEqual((self.root / "real").stat().st_mode & 0o777, 0o755)
        wrapper = (run_dir / "maind-wrapper").read_text()
        self.assertIn("vqe_tap.so", wrapper)
        self.assertIn("ring_guard.so", wrapper)
        self.assertIn("JARVIS_MIC_SOCKET=", wrapper)
        self.assertIn("JARVIS_RAW_MIC_SOCKET=", wrapper)
        self.assertIn("mount", f"mount {(self.root / 'mount.calls').read_text()}")
        self.assertEqual((self.root / "restart.calls").read_text(), "install\n")
        self.assertFalse((run_dir / "maind-wrapper.new").exists())

        # Already mounted to our wrapper: stale wrapper content is updated in place.
        wrapper_path = run_dir / "maind-wrapper"
        wrapper_path.write_text("#!/bin/sh\necho old\n")
        wrapper_path.chmod(0o755)
        maind.unlink()
        maind.hardlink_to(wrapper_path)
        self.run_sh("android_hook_on")
        updated = wrapper_path.read_text()
        self.assertIn("vqe_tap.so", updated)
        self.assertNotIn("echo old", updated)
        self.assertEqual((self.root / "restart.calls").read_text(), "install\ninstall\n")

        # Non-ELF64 unmounted maind: logged clearly and never mounted.
        (self.root / "is_mounted").unlink()
        (self.root / "mount.calls").unlink()
        maind.unlink()
        maind.write_bytes(b"#!/system/bin/sh\n")
        maind.chmod(0o755)
        self.run_sh("android_hook_on")
        self.assertFalse((self.root / "mount.calls").exists())
        self.assertIn("не ELF64", (self.root / "log").read_text())

    def test_is_voice_proc_handles_nul_cmdline(self):
        self.base += function("is_voice_proc") + "\n"
        voice = self.root / "p_voice"
        media = self.root / "p_media"
        voice.mkdir()
        media.mkdir()
        (voice / "cmdline").write_bytes(b"/system/vendor/quasar/maind\x00--platformd\x00")
        (media / "cmdline").write_bytes(b"/system/vendor/quasar/maind\x00--mediad\x00")
        self.run_sh(f'is_voice_proc {shlex.quote(str(voice))}', True)
        self.run_sh(f'is_voice_proc {shlex.quote(str(media))}', False)


if __name__ == "__main__":
    unittest.main()
