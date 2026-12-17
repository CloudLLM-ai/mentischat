import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import mentis_worker as mw


class Workers(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.cwd = Path(temp.name)
        self.a = dict(route="Neon", project="DiarioBitcoin", role="editor",
                      provider="google", cwd=str(self.cwd))
        self.data = {"agents": [self.a]}
        self.addr = "127.0.0.1:9480"

    def test_selection(self):
        self.assertEqual(mw.select(self.data, "diariobitcoin", "google", None), (self.a, self.cwd))
        self.data["agents"].append(dict(self.a, role="review", route="Sol"))
        with self.assertRaises(ValueError):
            mw.select(self.data, "DiarioBitcoin", "google", None)
        self.assertEqual(mw.select(self.data, "DiarioBitcoin", "google", "review")[0]["route"], "Sol")
        self.a["publicKey"] = "f"*64
        with self.assertRaises(ValueError):
            mw.select(self.data, "DiarioBitcoin", "google", "editor")

    @patch.object(mw.fleet, "roster", return_value={"neon": {}})
    def test_no_reclaim(self, roster):
        with self.assertRaisesRegex(ValueError, "registered"):
            mw.check_new(self.data, self.cwd, "Neon")
        roster.return_value = {}
        mw.check_new(self.data, self.cwd, "Neon")
        (self.cwd/".harness"/"codex"/"neon").mkdir(parents=True)
        with self.assertRaisesRegex(ValueError, "identity"):
            mw.check_new(self.data, self.cwd, "Neon")

    def test_workspace_only(self):
        path = self.cwd / ".agents" / "mcp_config.json"
        with self.assertRaisesRegex(ValueError, "install-project"):
            mw.command(self.a, self.addr, self.cwd)
        cmd = mw.command(self.a, self.addr, self.cwd, install=True, dry_run=True)
        self.assertFalse(path.exists())
        self.assertEqual(cmd[:4], ["agy", "--model", "gemini-4-neon-high", "--prompt-interactive"])
        mw.command(self.a, self.addr, self.cwd, install=True)
        self.assertIn("agy", json.loads(path.read_text())["mcpServers"][mw.MCP]["args"])
        self.assertEqual(mw.command(self.a, self.addr, self.cwd), cmd)
        path.write_text("{}")
        with self.assertRaisesRegex(ValueError, "overwrite"):
            mw.command(self.a, self.addr, self.cwd, install=True)
        self.assertEqual(path.read_text(), "{}")

    def test_interactive_sessions(self):
        for provider in ("openai", "anthropic"):
            cmd = mw.command(dict(self.a, provider=provider), self.addr, self.cwd)
            self.assertIn("--harness", str(cmd[:-1]))
            self.assertIn(self.addr, str(cmd[:-1]))
            self.assertIn("ACK <hexid>", cmd[-1])
            self.assertIn("verified direct mail", cmd[-1])
            if provider == "anthropic":
                self.assertIn("--strict-mcp-config", cmd)
                self.assertIn("*/15", cmd[-1])
            else:
                self.assertIn("gpt-6.3-astra", cmd)
        self.assertEqual(list(self.cwd.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
