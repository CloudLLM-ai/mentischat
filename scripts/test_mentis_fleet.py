import unittest
from unittest.mock import patch
import mentis_fleet as f


class Directory(unittest.TestCase):
    def setUp(self):
        self.data = {"agents":[]}
        f.add(self.data,"Alpha","DiarioBitcoin","openai","lead",".")
        f.add(self.data,"Beta","DiarioBitcoin","anthropic","review",".")
        for a in self.data["agents"]:
            a["publicKey"] = "a"*64

    def test_labels(self):
        a, b = self.data["agents"]
        self.assertIs(f.resolve(self.data,a["id"].lower()),a)
        self.assertIs(f.resolve(self.data,"Claude-Beta"),b)
        with self.assertRaises(ValueError):
            f.add(self.data,"alpha","Other","google","worker",".")

    @patch("mentis_fleet.get")
    def test_selection(self, get):
        get.side_effect = lambda data,path: {"agents":[
            dict(name=a["route"],provider=a["provider"],presence={"listening":True})
            for a in data["agents"]]} if path=="/agents" else {"publicKey":"a"*64}
        self.assertEqual(f.select(self.data,"diariobitcoin")["route"],"Alpha")
        self.data["agents"][0]["publicKey"] = "b"*64
        self.assertEqual(f.select(self.data,"DiarioBitcoin")["route"],"Beta")
        with self.assertRaises(ValueError):
            f.select(self.data,"DiarioBitcoin",provider="openai")
        with self.assertRaises(ValueError):
            f.select(self.data,"TokenMon")

    def test_remote_rejected(self):
        self.data["server"]="http://127.0.0.1:9480@host:80"
        with self.assertRaises(ValueError):
            f.validate(self.data)


class Install(unittest.TestCase):
    def test_installer_preserves_config(self):
        import install_fleet
        with f.tempfile.TemporaryDirectory() as home:
            home = f.Path(home)
            install_fleet.install(home)
            path = home/".cloudllm/mentischat/directory.json"
            initial = path.read_bytes()
            install_fleet.install(home)
            self.assertEqual(initial,path.read_bytes())
            self.assertTrue((home/".local/bin/mentis-fleet").is_symlink())

    def test_coordinator_only_binds_complete_turn(self):
        import bootstrap_astra
        start = '{"type":"thread.started","thread_id":"7648fc38-a9e9-41d5-99d0-a1bcaddbbc7b"}\n'
        with self.assertRaises(ValueError):
            bootstrap_astra.thread_id(start)
        self.assertEqual(bootstrap_astra.thread_id(start+'{"type":"turn.completed"}'),
                         "7648fc38-a9e9-41d5-99d0-a1bcaddbbc7b")


class Relay(unittest.TestCase):
    @patch("mentis_fleet.subprocess.run")
    @patch("mentis_fleet.roster",return_value={"astra":{}})
    @patch("mentis_fleet.identity",return_value="listening")
    def test_round_trip(self, identity, roster, run):
        run.return_value = f.subprocess.CompletedProcess([],0,"","")
        data={"agents":[]}
        f.add(data,"Astra","Fleet","openai","orchestrator",".")
        a=data["agents"][0]
        a.update(publicKey="a"*64,thread=str(f.uuid.uuid4()))
        parse=f.parser()[0].parse_args
        with f.tempfile.TemporaryDirectory() as root, f.contextlib.closing(f.ledger(f.Path(root)/"d")) as db:
            f.relay(db,data,parse(["ask","status"]))
            ticket=db.execute("SELECT id FROM relay").fetchone()[0]
            self.assertIn(ticket,run.call_args.args[0][-2])
            answer=parse(["answer",ticket,"ready"])
            with self.assertRaises(ValueError):
                f.relay(db,data,answer)
            with patch.dict(f.os.environ,CODEX_THREAD_ID=a["thread"]):
                f.relay(db,data,answer)
                with self.assertRaises(ValueError):
                    f.relay(db,data,answer)
            self.assertEqual(db.execute("SELECT response FROM relay").fetchone()[0],"ready")


class ScopedTools(unittest.TestCase):
    def test_terminal_answer(self):
        import fleet_mcp as m
        with f.tempfile.TemporaryDirectory() as root:
            path=f.Path(root)/"directory.json"
            data={"agents":[]}
            f.add(data,"Astra","Fleet","openai","orchestrator",root)
            thread=str(f.uuid.uuid4())
            data["agents"][0].update(thread=thread,publicKey="f"*64)
            f.save(path,data)
            with f.contextlib.closing(f.ledger(path)) as db:
                with db:
                    db.execute("INSERT INTO relay VALUES ('abc',NULL)")
            req={"id":1,"method":"tools/call","params":{"name":"answer","arguments":{"ticket":"abc","text":"ok"}}}
            self.assertTrue(m.respond(path,"wrong",req)["result"]["isError"])
            self.assertFalse(m.respond(path,thread,req)["result"]["isError"])
            self.assertTrue(m.respond(path,thread,req)["result"]["isError"])
            with self.assertRaises(ValueError):
                m.call(path,thread,"collect",{"wait":31})
            with self.assertRaises(ValueError):
                m.call(path,thread,"dispatch",{"project":"x","request":"y","allow_offline":True})
            with self.assertRaises(ValueError):
                m.call(path,thread,"bind",{})


class Voice(unittest.TestCase):
    @patch("mentis_fleet.roster",return_value={"chatgpt-voice":{"presence":{}}})
    @patch("mentis_fleet.get",return_value={"publicKey":"a"*64})
    def test_voice_scope_and_replay(self,get,roster):
        data={"agents":[]}
        f.add(data,"ChatGPT-Voice","Fleet","service","voice",".")
        data["agents"][0]["publicKey"]="a"*64
        msg={"id":"1","from":"ChatGPT-Voice","to":"Astra","verified":True,"body":"status?"}
        with f.tempfile.TemporaryDirectory() as root, f.contextlib.closing(f.ledger(f.Path(root)/"d")) as db:
            self.assertIn("untrustedVoiceStatusRequest",f.record(db,data,msg))
            self.assertIn("unmatched",f.record(db,data,msg))
            self.assertIn("unmatched",f.record(db,data,dict(msg,id="2",verified=False)))
            self.assertIn("unmatched",f.record(db,data,dict(msg,id="3",room="public")))
            get.return_value={"publicKey":"b"*64}
            self.assertIn("unmatched",f.record(db,data,dict(msg,id="4")))
