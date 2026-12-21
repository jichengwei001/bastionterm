"""B workspace, real MCP + local Bash PTYs, no GUI or saved user data.

Set BASTION_TEST_EXE to the compiled executable and run this file directly.
All profiles, windows, services and filesystem writes belong to NativeParity.
"""
import json
import shlex
import time
import unittest
from urllib.error import HTTPError

import loopback


class Workspace(unittest.TestCase):
    def setUp(self):
        self.t = loopback.NativeParity()
        self.addCleanup(self.t.doCleanups)
        self.t.setUp()

    def host(self, i):
        profile = self.t.profile(i, ["设备 A", "设备 B"][i])
        s = self.t.tool("ssh_connect", profile_id=profile["id"])
        return {k: s[k] for k in ("session_id", "connection_id")}

    def snapshot(self, host):
        return self.t.action("snapshot", **host)

    def workspace(self, op="read", **kw):
        return self.t.action("workspace", op=op, **kw)["recipes"]

    def until(self, host, predicate):
        for _ in range(160):
            state = self.snapshot(host)
            if predicate(state):
                return state
            time.sleep(.025)
        self.fail("SSH terminal did not reach the expected state")

    def execute(self, host, command, wait=4):
        return self.t.tool("ssh_execute", session_id=host["session_id"], command=command, wait=wait)

    def test_tab_move_alias_pin_survive_restart_without_login_or_replay(self):
        a, b = self.host(0), self.host(1)
        aid, bid = a["session_id"], b["session_id"]
        self.workspace("move", session_id=bid, target=aid)
        self.assertEqual([x["session_id"] for x in self.snapshot(a)["sessions"]], [bid, aid])
        self.workspace("alias", session_id=aid, name="  显卡  ")
        self.workspace("pin", session_id=aid, pinned=True)
        tabs = self.snapshot(b)["sessions"]
        self.assertEqual([x["session_id"] for x in tabs], [aid, bid])
        self.assertTrue(tabs[0]["pinned"])
        self.assertEqual((tabs[0]["tab_name"], tabs[0]["name"]), ("显卡", "设备 A"))
        self.assertEqual(self.t.tool("ssh_status", session_id=aid)["connection_id"], a["connection_id"])
        for args in (dict(op="move", session_id=aid, target=bid),
                     dict(op="alias", session_id=aid, name="bad\nname"),
                     dict(op="pin", session_id="unknown", pinned=True)):
            with self.subTest(args=args), self.assertRaises(HTTPError):
                self.workspace(**args)
        self.workspace("pin", session_id=bid, pinned=True)
        self.workspace("move", session_id=bid, target=aid)
        once = self.t.dir / "once"
        self.execute(a, f"printf x >> {shlex.quote(str(once))}")
        self.t.stop()
        self.t.start()
        state = self.t.action("snapshot", session_id=aid)
        self.assertEqual([x["session_id"] for x in state["sessions"]], [bid, aid])
        self.assertEqual([x["tab_name"] for x in state["sessions"]], ["设备 B", "显卡"])
        self.assertTrue(all(x["pinned"] and x["state"] == "disconnected" for x in state["sessions"]))
        self.assertEqual(state["jobs"], [])
        self.assertEqual(state["bridge"]["requests"], [])
        self.assertEqual(once.read_text(), "x")
        self.assertEqual([len(s.transports) for s in self.t.servers], [1, 1])

    def test_shortcuts_validate_quote_preview_edit_and_remove(self):
        a = self.host(0)
        cmd = "printf %s {{目录}} {{服务}} {{目录}}"
        data = dict(project="项目 A", name="巡检", command=cmd)
        initial = self.workspace("save", **data)
        key = initial[0]["id"]
        with self.assertRaises(HTTPError):
            self.workspace("save", **data)
        other = dict(data, project="项目 B")
        self.assertEqual(len(self.workspace("save", **other)), 2)
        preview = self.t.action("workspace", op="render", command=cmd)
        self.assertEqual(preview["keys"], ["目录", "服务"])
        self.assertIsNone(preview["command"])
        values = {"目录": "a' b {{服务}}", "服务": "$(false)"}
        rendered = self.t.action("workspace", op="render", command=cmd, values=values)["command"]
        self.assertEqual(shlex.split(rendered), ["printf", "%s", values["目录"], values["服务"], values["目录"]])
        self.assertEqual(self.snapshot(a)["jobs"], [])
        self.assertNotIn("$(false)", self.snapshot(a)["data"])
        for bad in ('printf "{{服务}}"', 'echo {{}}', 'echo {{目录', 'echo {{a}}\nfalse'):
            with self.subTest(command=bad), self.assertRaises(HTTPError):
                self.workspace("save", project="项目 C", name="非法", command=bad)
        for value in ("", "bad\r", "bad\x03", "x" * 513):
            with self.subTest(value=value), self.assertRaises(HTTPError):
                self.t.action("workspace", op="render", command=cmd, values=dict(values, 服务=value))
        edited = self.workspace("save", id=key, **dict(data, command="pwd"))
        self.assertEqual(edited[0]["id"], key)
        self.t.stop()
        self.t.start()
        self.assertEqual(self.workspace(), edited)
        self.assertEqual(self.workspace("remove", id=key), edited[1:])
        self.assertNotIn(values["服务"], (self.t.dir / "workspace.json").read_text())

    def test_history_and_manual_completion_are_scoped_and_never_auto_submit(self):
        a, b = self.host(0), self.host(1)
        marker = self.t.dir / "history"
        command = f"printf 好 >> {shlex.quote(str(marker))}"
        first = self.execute(a, command)
        other = self.execute(b, "printf other")
        history = self.t.action("history")["jobs"]
        self.assertEqual([j["id"] for j in history], [other["id"], first["id"]])
        entry = history[1]
        self.assertEqual((entry["session_id"], entry["command"], entry["exit_code"]),
                         (a["session_id"], command, 0))
        self.assertEqual(entry["status"], "completed")
        self.assertTrue(entry["started_at"] and entry["agent_name"] and entry["name"])
        self.assertNotIn("output", entry)
        self.assertEqual(self.t.action("job-command", **a, id=first["id"])["command"], command)
        with self.assertRaises(HTTPError):
            self.t.action("job-command", **b, id=first["id"])
        self.t.action("takeover", **a)
        self.until(a, lambda s: s["manual_file_ready"])
        self.t.action("input", **a, data="p", require_idle=True)
        self.assertNotIn("suggestion", self.snapshot(a))
        self.t.action("input", **a, data="r")
        hint = self.snapshot(a)["suggestion"]
        self.assertEqual(hint["suffix"], command[2:])
        self.t.action("input", **a, data="intf 好")
        with self.assertRaises(HTTPError):
            self.t.action("complete", **a, key=hint["key"])
        latest = self.snapshot(a)["suggestion"]
        self.assertEqual(latest["suffix"], command[len("printf 好"):])
        self.t.action("complete", **a, key=latest["key"])
        self.assertNotIn("suggestion", self.snapshot(a))
        with self.assertRaises(HTTPError):
            self.t.action("complete", **a, key=latest["key"])
        self.assertEqual(marker.read_text(), "好")
        self.t.action("input", **a, data="\r")
        self.until(a, lambda s: s["manual_file_ready"])
        self.assertEqual(marker.read_text(), "好好")
        self.assertEqual(len(self.t.action("history")["jobs"]), 2)
        self.assertEqual([len(s.transports) for s in self.t.servers], [1, 1])

    def test_history_full_command_and_no_completion_inside_foreground_prompt(self):
        a = self.host(0)
        cmd = "printf ok #" + "x" * 2100
        first = self.t.tool("ssh_execute", session_id=a["session_id"], cwd=str(self.t.dir.resolve()),
                            command=cmd, wait=4)
        summary = self.t.action("history")["jobs"][0]
        self.assertEqual(summary["command"], cmd[:2000])
        job = self.t.action("job-command", **a, id=first["id"])
        self.assertEqual(job["command"], cmd)
        self.assertEqual(job["cwd"], str(self.t.dir.resolve()))
        self.execute(a, "printf hello")
        waiting = self.execute(a, 'printf "Verification code: "; IFS= read -r response', wait=0)
        self.until(a, lambda state: "Verification code:" in state["data"])
        self.t.action("takeover", **a)
        self.t.action("input", **a, data="pr")
        state = self.snapshot(a)
        self.assertEqual(state["risk"]["active"], waiting["id"])
        self.assertNotIn("suggestion", state)
        self.t.action("input", **a, data="\r")
        self.until(a, lambda state: state["manual_file_ready"])
        self.assertEqual(len(self.t.action("history")["jobs"]), 3)

    def test_conflict_reread_and_transfer_risk_stay_in_the_same_window(self):
        a = self.host(0)
        source = self.t.dir.resolve() / "example.txt"
        source.write_text("before")
        path = str(source)
        opened = self.t.action("file-open", **a, path=path)
        self.assertEqual(opened["text"], "before")
        self.execute(a, f"printf updated > {shlex.quote(path)}")
        with self.assertRaises(HTTPError) as denied:
            self.t.action("file-save", **a, path=path, sha256=opened["sha256"], text="draft")
        self.assertIn("远端文件已变化", json.load(denied.exception)["error"])
        latest = self.t.action("file-open", **a, path=path)
        self.assertEqual(latest["text"], "updated")
        self.assertNotEqual(latest["sha256"], opened["sha256"])
        idle = self.snapshot(a)["risk"]
        transfer = self.t.action("file-download", **a, path=path)
        try:
            self.assertEqual(self.snapshot(a)["risk"]["transfer"], transfer["id"])
            with self.assertRaises(HTTPError):
                self.t.action("close-session", **a, risk=idle)
        finally:
            self.t.action("file-abort", **a, id=transfer["id"])
        self.assertEqual(source.read_text(), "updated")
        self.assertEqual(len(self.t.servers[0].transports), 1)

    def test_reconnect_rejects_stale_input_completion_and_confirmation(self):
        old = self.host(0)
        sid = old["session_id"]
        idle = self.snapshot(old)["risk"]
        self.execute(old, "printf hello")
        self.t.tool("ssh_disconnect", session_id=sid)
        ended = self.snapshot(old)["quality"]
        self.assertTrue(ended["reason"] and ended["ended_at"])
        fresh = self.t.action("reconnect", session_id=sid)
        a = dict(session_id=sid, connection_id=fresh["connection_id"])
        self.assertNotEqual(a["connection_id"], old["connection_id"])
        self.t.action("takeover", **a)
        self.until(a, lambda s: s["manual_file_ready"])
        for name, args in [("input", {"data": "printf stale\r"}), ("input-bytes", {"base64": "eA=="}),
                           ("complete", {"key": "old"}), ("release", {}), ("pause", {"paused": True}),
                           ("job-command", {"id": "old"}), ("close-session", {"risk": idle})]:
            with self.subTest(action=name), self.assertRaises(HTTPError):
                self.t.action(name, **old, **args)
        self.t.action("input", **a, data="echo fresh", require_idle=True)
        self.assertTrue(self.snapshot(a)["risk"]["manual"])
        with self.assertRaises(HTTPError):
            self.t.action("input", **a, data="echo more", require_idle=True)
        self.t.action("input", **a, data="\r")
        state = self.until(a, lambda s: s["manual_file_ready"])
        self.assertIn("fresh", state["data"])
        self.assertNotIn("printf stale", state["data"])

    def test_quality_bridge_metadata_and_risk_recheck(self):
        a = self.host(0)
        before = self.snapshot(a)
        self.assertTrue(before["quality"]["connected_at"])
        self.assertIsNone(before["quality"]["ended_at"])
        self.t.action("pause", **a, paused=True)
        job = self.execute(a, "printf fixture_marker", wait=0)
        state = self.snapshot(a)
        self.assertEqual(job["status"], "queued")
        self.assertTrue(state["risk"]["queue"])
        with self.assertRaises(HTTPError):
            self.t.action("close-session", **a, risk=before["risk"])
        self.t.action("pause", **a, paused=False)
        result = self.t.tool("ssh_poll", session_id=a["session_id"], id=job["id"], wait=4)
        self.assertEqual(result["output"], "fixture_marker")
        state = self.snapshot(a)
        self.assertGreaterEqual(state["quality"]["last_response"], before["quality"]["last_response"])
        bridge = state["bridge"]
        self.assertEqual(bridge["url"], self.t.url + "/mcp")
        self.assertTrue(bridge["version"] and bridge["windows"])
        self.assertNotIn("fixture_marker", json.dumps(bridge))
        self.assertNotIn(self.t.mcp_token, json.dumps(bridge))
        latest = bridge["requests"][0]
        self.assertEqual((latest["tool"], latest["session_id"]), ("ssh_poll", a["session_id"]))
        self.assertTrue(latest["at"] and latest["agent"] and latest["status"])
        self.assertTrue(self.t.action("close-session", **a, risk=state["risk"])["closed"])
        self.assertEqual(self.snapshot(a)["sessions"], [])


if __name__ == "__main__":
    unittest.main()
