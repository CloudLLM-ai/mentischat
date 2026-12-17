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
