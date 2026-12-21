"""Isolated Bash PTYs and real MCP. No user account or live host is used."""
import base64
import hashlib
import json
import os
import shutil
import time
import unittest
from urllib.request import Request

import files_phase1


class AgentFiles(unittest.TestCase):
    setUp = files_phase1.FilePanel.setUp
    start = files_phase1.FilePanel.start
    stop = files_phase1.FilePanel.stop
    rpc = files_phase1.FilePanel.rpc
    action = files_phase1.FilePanel.action
    tool = files_phase1.FilePanel.tool
    profile = files_phase1.FilePanel.profile
    connect_fixture = files_phase1.FilePanel.connect_fixture
    remote = files_phase1.FilePanel.remote
    refused = files_phase1.FilePanel.refused

    def request(self, op, path, expect="completed", **params):
        result = self.tool("ssh_file_" + op, session_id=self.sid, path=str(path), **params)
        if result["status"] in ("running", "queued"):
            result = self.tool("ssh_file_poll", session_id=self.sid, id=result["id"], wait=15)
        self.assertEqual(result["status"], expect, result.get("error", ""))
        return result

    def test_write_read_diff_and_conflict(self):
        self.connect_fixture()
        path = self.root / "计划 $(echo nope).txt"
        text = 'name: example\n小明😀\n'
        initial = self.request("write", path, text=text)
        self.assertTrue(initial["verified"])
        self.assertEqual(path.read_text(), text)
        self.assertEqual([e["name"] for e in self.request("list", self.root, query='计划')["result"]["entries"]], [path.name])
        self.request("write", path, text="cannot replace", expect="failed")
        self.assertEqual(path.read_text(), text)
        read = self.request("read", path)["result"]
        self.assertEqual(read["text"], text)
        self.assertEqual(read["sha256"], hashlib.sha256(text.encode()).hexdigest())
        edited = self.request("write", path, text="name: example\n张三\n", sha256=read["sha256"])
        self.assertEqual((self.root / edited["result"]["backup"]).read_text(), text)
        self.assertTrue(edited["verified"])
        view = self.action("snapshot", session_id=self.sid)["agent_files"][0]
        self.assertEqual(view["id"], edited["id"])
        self.assertTrue(view["has_diff"])
        self.assertNotIn("diff", view)
        detail = self.action("file-task", **self.target, id=edited["id"])
        self.assertIn("-小明😀\n+张三\n", detail["diff"])
        self.request("write", path, text="stale", sha256=read["sha256"], expect="failed")
        self.assertEqual(path.read_text(), "name: example\n张三\n")
        with self.assertRaises(ValueError):
            self.request("read", "relative")
        self.action("takeover", session_id=self.sid)
        with self.assertRaises(ValueError):
            self.request("read", path)

    def test_verified_transfers_only_in_enabled_directories(self):
        self.connect_fixture()
        folder = self.dir / "exchange" / "default"
        name = "demo.测试"
        path = self.root / name
        self.request("upload", path, local_name=name, expect="failed")
        self.assertFalse(folder.exists())
        (folder / "upload").mkdir(parents=True)
        source = folder / "upload" / name
        data = os.urandom(180000)
        source.write_bytes(data)
        for bad in ("../credentials.json", r"D:\file", "file:stream"):
            with self.assertRaises(ValueError):
                self.request("upload", path, local_name=bad)
        (folder / "upload" / "link").symlink_to(source)
        self.request("upload", path, local_name="link", expect="failed")
        sent = self.request("upload", path, local_name=name)
        self.assertTrue(sent["verified"])
        self.assertEqual(sent["bytes"], len(data))
        self.assertEqual(path.read_bytes(), data)
        self.request("download", path, local_name=name, expect="failed")
        (folder / "download").mkdir()
        arrived = self.request("download", path, local_name=name)
        self.assertTrue(arrived["verified"])
        self.assertEqual(arrived["result"]["sha256"], hashlib.sha256(data).hexdigest())
        self.assertEqual((folder / "download" / name).read_bytes(), data)
        self.request("download", path, local_name=name, expect="failed")
        bad = self.root / "mismatch"
        begin = self.remote("upload", bad)
        self.refused("finish", None, id=begin["id"], expected_sha256="f"*64)
        self.assertFalse(bad.exists())

    def test_cancel_queued_task_without_interrupting_command(self):
        self.connect_fixture()
        path = self.root / "cancelled"
        cmd = self.tool("ssh_execute", session_id=self.sid, command="sleep 1; printf done", wait=0)
        job = self.tool("ssh_file_write", session_id=self.sid, path=str(path), text="not sent", wait=0)
        self.assertEqual(job["status"], "queued")
        self.tool("ssh_file_cancel", session_id=self.sid, id=job["id"])
        final = self.tool("ssh_file_poll", session_id=self.sid, id=job["id"], wait=3)
        self.assertEqual(final["status"], "cancelled")
        self.assertEqual(self.tool("ssh_poll", session_id=self.sid, id=cmd["id"], wait=4)["output"], "done")
        self.assertFalse(path.exists())

    def test_transfer_ownership_and_cancellation(self):
        self.connect_fixture()
        upload = self.dir / "exchange" / "default" / "upload"
        upload.mkdir(parents=True)
        (upload / "large").write_bytes(os.urandom(5 * 1024 * 1024))
        admin = json.loads((self.dir / "service.json").read_bytes())["admin"]
        req = Request(self.url + "/api/agents", data=json.dumps({
            "op": "save", "id": "", "revision": 0, "name": "other", "all": True, "targets": [],
        }).encode(), headers={"Content-Type": "application/json", "Origin": self.url,
                              "X-Terminal-Token": self.token, "X-MCP-Admin": admin})
        with self.opener.open(req, timeout=5) as res:
            other = json.load(res)["mcp_config"]["mcpServers"]["baoleiji-pty"]["headers"]
        path = self.root / "unfinished"
        job = self.tool("ssh_file_upload", session_id=self.sid, path=str(path), local_name="large", wait=0)
        original = self.mcp_token
        try:
            self.mcp_token = other["Authorization"].removeprefix("Bearer ")
            self.assertEqual(self.tool("ssh_status", session_id=self.sid)["session_id"], self.sid)
            for action in ("ssh_file_poll", "ssh_file_cancel"):
                with self.assertRaises(ValueError):
                    self.tool(action, session_id=self.sid, id=job["id"])
        finally:
            self.mcp_token = original
        for _ in range(100):
            progress = self.action("file-task", **self.target, id=job["id"])
            if progress["bytes"]:
                break
            time.sleep(.03)
        self.assertGreater(progress["bytes"], 0)
        self.assertEqual(progress["status"], "running")
        self.action("file-task", **self.target, id=job["id"], cancel=True)
        final = self.tool("ssh_file_poll", session_id=self.sid, id=job["id"], wait=5)
        self.assertEqual(final["status"], "cancelled")
        self.assertFalse(path.exists())
        self.assertEqual(list(self.root.glob(".bastionterm-*")), [])
        self.assertEqual(self.tool("ssh_execute", session_id=self.sid, command="printf ok")["output"], "ok")

    def test_foreground_preview_and_paging(self):
        self.connect_fixture()
        for name in ("head", "tail"):
            (self.dir / "remote-bin" / name).symlink_to(shutil.which(name))
        path = self.root / "日志.log"
        text = "a😀中文\nb\n" + "x" * (1024*1024+50) + "\n日志尾部"
        path.write_text(text)
        page = self.request("read", path, length=8)["result"]
        self.assertNotIn("sha256", page)
        second = self.request("read", path, length=8, offset=page["next_offset"])["result"]
        self.assertTrue(text.startswith(page["text"] + second["text"]))
        first = self.remote("preview", path, line=2, length=12)
        self.assertEqual(first["start_line"], 2)
        self.assertTrue(first["text"].startswith("b\n"))
        tail = self.remote("preview", path, mode="tail", length=18)
        self.assertTrue(tail["text"].endswith("日志尾部"))
        self.assertIsNone(tail["next_offset"])
        self.assertLessEqual(tail["length"], 18)
        png = self.root / 'pixel.png'
        image = ('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk'
                 '+A8AAQUBAScY42YAAAAASUVORK5CYII=')
        png.write_bytes(base64.b64decode(image))
        preview = self.remote("preview", png, length=15)
        self.assertEqual(preview["kind"], "image")
        self.assertEqual(preview["data"], image)
        self.request("read", png, expect="failed")
        (self.root / 'bin').write_bytes(b'ab\x00cd')
        self.refused("preview", self.root / "bin")


if __name__ == "__main__":
    unittest.main(verbosity=2)
