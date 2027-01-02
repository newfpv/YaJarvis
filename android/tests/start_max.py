"""Verify the manual Max launcher in a temporary directory, without a speaker."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest


START = (Path(__file__).resolve().parents[1] / "start-max.sh").read_text()


class ManualStart(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        script = START.replace("/tmp/jarvisd", str(self.root / "run"))
        (self.root / "start.sh").write_text(script)
        (self.root / "jarvisd.log").write_text("http(s)://<ip колонки>:8080\n")
        for name, body in {
            "id": "echo 0",
            "getprop": "echo yandexstation_2",
            "ip": "echo 'inet 192.0.2.3/24'",
            "pidof": '[ "$1" = dns-stub ]',
            "setsid": 'exec "$@"',
            "jarvisd": """
                echo "$@" > args
                echo "http(s)://<ip колонки>:$PORT"
                exec sleep 4
            """,
            "max-mic.sh": 'echo "$@" > mic-args; echo "незнакомая прошивка" >&2; exit 1',
            "dns-stub": "exit 1",
            "aaudio-sink": "exit 1",
            "mini1-pcm": "exit 1",
            "libyandexvqe.so": "exit 1",
        }.items():
            path = self.root / name
            path.write_text("#!/bin/sh\n" + body + "\n")
            path.chmod(0o700)

    def launch(self, port, listen="", expected_host="192.0.2.3", args=("--no-mic",)):
        env = dict(PATH=f"{self.root}:/usr/bin:/bin", JARVIS_LISTEN=listen, PORT=str(port))
        proc = subprocess.Popen(
            ["sh", "start.sh", *args], cwd=self.root, env=env, text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
        )
        try:
            out, err = proc.communicate(timeout=8)
            self.assertEqual(proc.returncode, 0, err)
            self.assertIn(f"http://{expected_host}:{port}/healthz", out)
            self.out, self.err = out, err
            return (self.root / "args").read_text().split()
        finally:
            try:
                os.killpg(proc.pid, 15)
            except ProcessLookupError:
                pass
            proc.wait(timeout=3)

    def test_reads_fallback_port_only_from_current_launch(self):
        self.assertNotIn("-listen", self.launch(8088))

    def test_keeps_manual_address(self):
        args = self.launch(18181, "127.0.0.1:18181", "127.0.0.1")
        self.assertEqual(args[-2:], ["-listen", "127.0.0.1:18181"])

    def test_wildcard_uses_wifi_address(self):
        self.assertEqual(self.launch(18182, "0.0.0.0:18182")[-2:], ["-listen", "0.0.0.0:18182"])

    def test_reads_saved_address_without_overriding_it(self):
        (self.root / "data").mkdir()
        (self.root / "data/listen").write_text(" 127.0.0.1:18183\n")
        self.assertNotIn("-listen", self.launch(18183, expected_host="127.0.0.1"))

    def test_starts_without_microphone_when_it_cannot_be_connected(self):
        self.launch(8080, args=())
        self.assertEqual((self.root / "mic-args").read_text(), "on\n")
        self.assertIn("незнакомая прошивка", self.err)
        self.assertIn("микрофон не подключён", self.err)

    def test_does_not_complain_about_a_connected_microphone(self):
        (self.root / "max-mic.sh").write_text("#!/bin/sh\necho включена\n")
        self.launch(8080, args=())
        self.assertIn("включена", self.out)
        self.assertNotIn("микрофон не подключён", self.out + self.err)

    def test_restart_refuses_another_installation_before_making_changes(self):
        (self.root / "pidof").write_text("#!/bin/sh\necho 99999999\n")
        readlink = self.root / "readlink"
        readlink.write_text("#!/bin/sh\necho /data/opt/jarvisd/jarvisd\n")
        readlink.chmod(0o700)
        proc = subprocess.run(
            ["sh", "start.sh", "--restart"], cwd=self.root, text=True, timeout=5,
            env=dict(PATH=f"{self.root}:/usr/bin:/bin"), capture_output=True,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("другая копия", proc.stderr)
        self.assertFalse((self.root / "data").exists())


if __name__ == "__main__":
    unittest.main()
