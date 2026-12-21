"""Unit tests using only fake daemon and Codex responses."""
import argparse
import asyncio
import base64
import hashlib
import json
import subprocess
import unittest
from unittest.mock import Mock, patch

import mentis_wake as bridge


AGENT = dict(route="Echo", provider="openai", publicKey="ab" * 32,
             thread="e17018eb-e6a7-4580-a078-888637def3da")
PAGE = {"agents": [{"name": "ECHO", "provider": "openai", "queued": 1,
                    "harnessName": "Codex"}]}


class WakeTests(unittest.TestCase):
    def setUp(self):
        args = argparse.Namespace(codex="codex", dry_run=False, interval=300)
        self.d = bridge.Dispatcher(*bridge.bindings({"agents": [AGENT]}), args)

    def test_reject_ambiguous_bindings(self):
        for other in (dict(AGENT, route="echo"), dict(AGENT, route="Other")):
            with self.assertRaises(ValueError):
                bridge.bindings({"agents": [AGENT, other]})
        for change in ({"thread": "latest"}, {"provider": "anthropic"},
                       {"route": "../messages"}, {"publicKey": "invalid"}):
            with self.assertRaises(ValueError):
                bridge.bindings({"agents": [dict(AGENT, **change)]})
        with self.assertRaises(ValueError):
            bridge.bindings({"agents": [AGENT], "server": "http://example.org:80"})

    @patch("mentis_wake.subprocess.run")
    @patch("mentis_wake.fetch")
    def test_pages_and_fixed_commands(self, fetch, run):
        fetch.side_effect = [{"agents": [], "next": "Delta"}, PAGE, AGENT]
        run.return_value = subprocess.CompletedProcess([], 0, b"", b"WARNING: resume failed")
        self.assertFalse(self.d.sweep({"echo": "untrusted"}))
        self.assertEqual([call.args[1] for call in fetch.call_args_list],
                         ["/agents", "/agents?after=Delta", "/agents/echo/key"])
        self.assertEqual(run.call_args.args[0], ["codex", "queue", "--thread",
                         AGENT["thread"], "--message", bridge.HINT, "--resume"])
        bridge.wake("codex", AGENT["thread"], False, True)
        self.assertIn(bridge.COLLECT, run.call_args.args[0])

    @patch("mentis_wake.wake")
    @patch("mentis_wake.fetch")
    def test_pin_and_empty_mail(self, fetch, wake):
        fetch.side_effect = [PAGE, {"publicKey": None}, PAGE, {"publicKey": "cd" * 32},
                             {"agents": [dict(PAGE["agents"][0], queued=0)]}]
        with self.assertLogs(level="ERROR"):
            self.assertFalse(self.d.sweep({}, {"echo"}))
            self.assertFalse(self.d.sweep({}, {"echo"}))
        self.assertTrue(self.d.sweep({}, {"echo"}))
        wake.assert_not_called()

    @patch("mentis_wake.time.monotonic")
    @patch("mentis_wake.fetch")
    @patch("mentis_wake.wake", return_value="queued, awaiting agent")
    def test_replays_bursts_and_fallback(self, wake, fetch, now):
        fetch.side_effect = lambda url, path: PAGE if path == "/agents" else AGENT
        for seconds, signal, expected in [(0, "1", 1), (1, "2", 1), (31, None, 2),
                                          (70, "2", 2), (330, None, 2), (331, None, 3)]:
            now.return_value = seconds
            self.d.sweep({"echo": signal} if signal else {}, {"echo"})
            self.assertEqual(wake.call_count, expected)


    @patch("mentis_wake.time.monotonic")
    @patch("mentis_wake.fetch")
    @patch("mentis_wake.subprocess.run")
    def test_stalled_workers(self, run, fetch, now):
        workers = [dict(route=provider, provider=provider, publicKey="cd" * 32)
                   for provider in ("anthropic", "google")]
        config = {"agents": [dict(AGENT, role="orchestrator"), *workers]}
        d = bridge.Dispatcher(*bridge.bindings(config), self.d.args)
        page = {"agents": [dict(PAGE["agents"][0], queued=0)] +
                [dict(name=w["route"], provider=w["provider"], queued=1) for w in workers]}
        responses = {"/agents": page, "/agents/echo/key": AGENT,
                     "/agents/anthropic/key": workers[0], "/agents/google/key": workers[1]}
        fetch.side_effect = lambda url, path: responses[path]
        run.return_value = subprocess.CompletedProcess([], 0, b"", b"")
        for stamp, expected in [(0, 0), (299, 0), (300, 1), (600, 1)]:
            now.return_value = stamp
            self.assertTrue(d.sweep({}))
            self.assertEqual(run.call_count, expected)
        self.assertEqual(run.call_args.args[0], ["codex", "queue", "--thread",
                         AGENT["thread"], "--message", bridge.ADVISORY, "--resume"])
        page["agents"][1]["queued"] = 0
        d.sweep({})
        page["agents"][1]["queued"] = 1
        responses["/agents/anthropic/key"] = AGENT
        d.sweep({})
        now.return_value = 2700
        responses["/agents/anthropic/key"] = workers[0]
        d.sweep({})
        self.assertEqual(run.call_count, 1)
        now.return_value = 3600
        responses["/agents/echo/key"] = workers[1]
        with self.assertLogs(level="WARNING"):
            self.assertFalse(d.sweep({}))
        self.assertEqual(run.call_count, 1)
        responses["/agents/echo/key"] = AGENT
        self.assertTrue(d.sweep({}))
        self.assertEqual(run.call_count, 2)


    @patch("mentis_wake.wake")
    @patch("mentis_wake.roster")
    def test_no_fallback_for_live_clients(self, roster, wake):
        for key in ("listening", "watchers", "streams", "pulls"):
            roster.return_value = {"echo":dict(PAGE["agents"][0], presence={key:1})}
            self.d.sweep({}, {"echo"})
        roster.return_value = {"echo": PAGE["agents"][0]}
        self.d.sweep({"another":"42"})
        wake.assert_not_called()

    @patch("mentis_wake.wake", return_value="queued, awaiting agent")
    @patch("mentis_wake.pinned", return_value=True)
    @patch("mentis_wake.roster")
    def test_real_signal_still_wakes_listener(self, roster, pinned, wake):
        roster.return_value = {"echo":dict(PAGE["agents"][0], presence={"listening":True})}
        self.d.sweep({"echo":"42"})
        wake.assert_called_once()


class SocketTests(unittest.IsolatedAsyncioTestCase):
    async def test_watch_cancels_fallback_on_reconnect(self):
        url, _, _ = bridge.bindings({"agents": [AGENT]})
        deadlines = {}
        event = asyncio.Event()
        gate = asyncio.Event()
        async def backoff(seconds):
            await gate.wait()
        reader, writer = asyncio.StreamReader(), Mock()
        with patch("mentis_wake.asyncio.open_connection",
                   side_effect=[OSError(), (reader, writer)]) as connect, \
                patch("mentis_wake.upgrade", return_value=None), \
                patch("mentis_wake.asyncio.sleep", backoff), \
                self.assertLogs(level="WARNING"):
            task = asyncio.create_task(bridge.watch(url, "echo", {}, event, deadlines, 300))
            try:
                await asyncio.wait_for(event.wait(), 1)
                self.assertAlmostEqual(deadlines["echo"] - bridge.time.monotonic(), 300, delta=1)
                event.clear()
                gate.set()
                await asyncio.wait_for(event.wait(), 1)
                self.assertNotIn("echo", deadlines)
                self.assertEqual(connect.call_count, 2)
            finally:
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)

    async def test_idle_supervisor_does_not_sweep(self):
        ready = asyncio.Event()
        async def live(url, name, pending, event, deadlines, interval):
            event.set()
            ready.set()
            await asyncio.Event().wait()
        dispatch = Mock(threads={"echo":None}, deferred={})
        with patch("mentis_wake.watch", live):
            task = asyncio.create_task(bridge.supervise(dispatch))
            try:
                await asyncio.wait_for(ready.wait(), 1)
                await asyncio.sleep(0)
                dispatch.sweep.assert_not_called()
            finally:
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)

    async def test_upgrade_and_ping(self):
        reader = asyncio.StreamReader()
        writer = Mock()
        writer.drain = lambda: asyncio.sleep(0)
        nonce = b"x" * 16
        accept = base64.b64encode(hashlib.sha1(base64.b64encode(nonce) +
                                              bridge.GUID.encode()).digest())
        reader.feed_data(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n"
                         b"Sec-WebSocket-Accept: " + accept + b"\r\n\r\n\x89\x01x")
        url, _, _ = bridge.bindings({"agents": [AGENT]})
        with patch("mentis_wake.os.urandom", return_value=nonce):
            await bridge.upgrade(reader, writer, url, "echo")
        self.assertTrue(writer.write.call_args.args[0].startswith(b"GET /notify?agent=echo "))
        await bridge.frame(reader, writer)
        pong = writer.write.call_args.args[0]
        self.assertEqual(pong[:2], b"\x8a\x81")
        self.assertEqual(pong[2] ^ pong[6], ord("x"))

    async def test_frame(self):
        reader = asyncio.StreamReader()
        body = json.dumps(dict(type="mail", unread=2, newest="7", rooms=["r"] * 40)).encode()
        reader.feed_data(b"\x81\x7e" + len(body).to_bytes(2, "big") + body)
        self.assertEqual(await bridge.frame(reader, None), "7")
        reader.feed_data(b"\x81\x7e\xff\xff")
        with self.assertRaises(ValueError):
            await bridge.frame(reader, None)


if __name__ == "__main__":
    unittest.main()
