import plistlib
import unittest
from pathlib import Path

import install_fleet as inst

ROOT = Path(__file__).resolve().parent.parent
TEMPLATE = (ROOT / "launchd/com.mentischat.wake.plist").read_bytes()
VALUES = {"__PYTHON__": "/usr/bin/python3", "__DIRECTORY__": "/h/dir.json",
          "__ROOT__": "/h/mentischat", "__CODEX__": "/h/bin/codex",
          "__LOG__": "/h/Library/Logs/mentischat/wake.log",
          "__PATH__": "/h/bin:/usr/bin:/bin"}


class WakeJob(unittest.TestCase):
    def test_every_placeholder_in_the_template_is_filled(self):
        job = inst.render_job(TEMPLATE, VALUES)
        self.assertEqual(job["ProgramArguments"][-2:], ["--log", VALUES["__LOG__"]])
        self.assertEqual(job["EnvironmentVariables"]["PATH"], VALUES["__PATH__"])
        self.assertNotIn(b"__", plistlib.dumps(job))

    def test_a_missing_value_is_refused_not_installed(self):
        values = dict(VALUES)
        del values["__LOG__"]
        with self.assertRaises(ValueError):
            inst.render_job(TEMPLATE, values)

    def test_the_path_puts_codex_first_and_keeps_the_system_folders(self):
        path = inst.launchd_path("/opt/node/bin/codex", "/opt/node/bin:/usr/local/bin").split(":")
        self.assertEqual(path[0], "/opt/node/bin")
        self.assertEqual(len(path), len(set(path)))
        for system in ("/usr/bin", "/bin", "/usr/sbin", "/sbin"):
            self.assertIn(system, path)


if __name__ == "__main__":
    unittest.main()
