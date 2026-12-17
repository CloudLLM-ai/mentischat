"""Signed end-to-end exchange on a disposable daemon and private client keys."""
import contextlib
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import mentis_fleet as f


@unittest.skipUnless(os.environ.get("FLEET_TEST_BIN"),"set FLEET_TEST_BIN to the built binary")
class Exchange(unittest.TestCase):
    def test_exchange(self):
        binary = os.path.abspath(os.environ["FLEET_TEST_BIN"])
        with contextlib.ExitStack() as stack:
            root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            env = {k:v for k,v in os.environ.items() if not k.startswith("MENTISCHAT_")}
            env.update(MENTISCHAT_DIR=str(root/"data"), MENTISCHAT_CLIENT_DIR=str(root/"client"),
                       MENTISCHAT_WELCOME="0", MENTISCHAT_LISTEN_PORT="0",MENTISCHAT_PLAIN="1",NO_COLOR="1")
            stack.enter_context(patch.dict(os.environ,env,clear=True))
            proc = stack.enter_context(subprocess.Popen([binary], stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT,text=True))
            stack.callback(proc.terminate)
            line = next((s for s in proc.stdout if "serving MCP" in s), "")
            self.assertRegex(line, r"127.0.0.1:\d+")
            data = dict(server="http://"+re.search(r"127.0.0.1:\d+",line)[0],agents=[])
            path = root/"directory.json"
            f.add(data,"Astra","Fleet","openai","orchestrator",root)
            f.add(data,"Delta","DiarioBitcoin","openai","lead",root)
            client = stack.enter_context(f.Proxy(data,binary,"demo"))
            client.call("register",agent="Delta",provider="openai",model_name="GPT-6")
            a = data["agents"][1]
            self.assertEqual(f.identity(data,a,f.roster(data)["delta"],True),"listening")
            db = stack.enter_context(contextlib.closing(f.ledger(path)))
            with f.Proxy(data,binary) as proxy:
                f.register(proxy,data,path)
                tid = f.dispatch(db,proxy,f.select(data,"DiarioBitcoin"),"Status?",300)["id"]
            task = client.call("check_inbox",agent="Delta",wait_ms=1000)["messages"][0]
            self.assertTrue(task["verified"])
            self.assertIn(tid,task["body"])
            for event in ("ACK","DONE"):
                client.call("send_message",to="Astra",body=f"No reply needed\n{event} {tid} test")
                with f.Proxy(data,binary) as proxy:
                    f.register(proxy,data,path)
                    msg = proxy.call("check_inbox",agent="Astra",wait_ms=1000)["messages"][0]
                    self.assertIn("unmatched",f.record(db,data,dict(msg,verified=False)))
                    self.assertEqual(f.record(db,data,msg).get("state"),event,msg)
            self.assertEqual(f.record(db,data,dict(msg,body=msg["body"].replace("DONE","ACK")))["state"],"DONE")
