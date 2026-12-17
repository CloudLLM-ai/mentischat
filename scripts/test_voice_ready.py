import contextlib
import io
import unittest
from unittest.mock import patch

import voice_ready


class VoiceChecks(unittest.TestCase):
    def check_roster(self, pages):
        with patch.object(voice_ready, "supports", return_value=True), \
             patch.object(voice_ready, "get", side_effect=[{"ready": True}, *pages]) as fetch, \
             contextlib.redirect_stdout(io.StringIO()):
            ready = voice_ready.check("Astra")
            return ready, [call.args[0] for call in fetch.call_args_list]

    def test_no_inbox_and_follows_cursor(self):
        agent = {"name": "astra", "presence": {"listening": True}}
        ready, paths = self.check_roster([
            {"agents": [{"name": "Other"}], "next": "a+b"},
            {"agents": [agent]},
        ])
        self.assertTrue(ready)
        self.assertEqual(paths, ["/health", "/agents", "/agents?after=a%2Bb"])

    def test_absent_or_idle(self):
        for agents in [[], [{"name": "Astra"}]]:
            self.assertFalse(self.check_roster([{"agents": agents}])[0])


if __name__ == "__main__":
    unittest.main()
