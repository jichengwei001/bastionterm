"""Real HTTP MCP credentials and SSH PTYs, isolated from the user's hosts and tokens."""
from concurrent.futures import ThreadPoolExecutor
import json
import time
import unittest
from urllib.error import HTTPError
from urllib.request import Request

import loopback


class Access(unittest.TestCase):
    def setUp(self):
        self.t = loopback.NativeParity()
        self.addCleanup(self.t.doCleanups)
        self.t.setUp()
        self.default = self.t.mcp_token
        self.revision = 0

    def manage(self, op, id="", **params):
        t = self.t
        admin = json.loads((t.dir / "service.json").read_bytes())["admin"]
        data = dict(op=op, id=id, revision=self.revision)
        data.update(params)
        req = Request(t.url + "/api/agents", data=json.dumps(data).encode(), headers={
            "Content-Type": "application/json", "Origin": t.url,
            "X-Terminal-Token": t.token, "X-MCP-Admin": admin})
        with t.opener.open(req, timeout=5) as response:
            result = json.load(response)
        self.revision = result["revision"]
        self.assertNotIn(admin, json.dumps(result))
        for entry in result["clients"]:
            self.assertNotIn("token", entry)
        return result

    def credential(self, result):
        def server(key):
            return result[key]["mcpServers"]["baoleiji-pty"]
        pi = server("pi_config")
        config = server("mcp_config")
        self.assertEqual(config["url"], self.t.url + "/mcp")
        self.assertEqual(config["headers"], pi["headers"])
        self.assertEqual(pi["httpTransport"], "streamable-http")
        return result["selected"], config["headers"]["Authorization"].removeprefix("Bearer ")

    def save(self, name, *targets, id="", all=False):
        result = self.manage("save", id, name=name, targets=targets, all=all)
        return self.credential(result)

    def invalid(self, token):
        self.t.mcp_token = token
        with self.assertRaises(HTTPError) as denied:
            self.t.rpc("initialize", {})
        self.assertEqual(denied.exception.code, 401)

    def test_legacy_rotation_revoke_and_restart(self):
        t = self.t
        t.stop()
        path = t.dir / "mcp-http.json"
        settings = json.loads(path.read_bytes())
        path.write_text(json.dumps({k: settings[k] for k in ("port", "token")}))
        t.start()
        with self.assertRaises(HTTPError) as denied:
            t.action("agents", op="list")
        self.assertEqual(denied.exception.code, 403)
        self.assertNotIn(self.default, json.dumps(t.action("desktop-info")))
        listing = self.manage("list")
        self.assertEqual(self.credential(listing), ("default", self.default))
        self.assertTrue(listing["clients"][0]["all"])
        p = t.profile(0)
        self.assertEqual(len(t.tool("ssh_list_profiles")["profiles"]), 1)
        self.assertEqual(self.save("旧客户端", id="default")[1], self.default)
        self.assertEqual(t.tool("ssh_list_profiles")["profiles"], [])
        agent, old = self.save("Codex", p)
        with self.assertRaises(HTTPError):
            self.save("codex", p)
        with self.assertRaises(HTTPError):
            self.manage("revoke", agent, revision=self.revision - 1)
        _, new = self.credential(self.manage("rotate", agent))
        self.invalid(old)
        self.manage("revoke", "default")
        self.invalid(self.default)
        t.stop()
        t.start()
        self.invalid(self.default)
        self.invalid(old)
        t.mcp_token = new
        self.assertEqual(t.tool("ssh_list_profiles")["default_id"], p["id"])
        empty = self.manage("revoke", agent)
        self.assertEqual(empty["clients"], [])
        self.assertNotIn("mcp_config", empty)
        t.stop()
        t.start()
        self.invalid(new)
        self.assertEqual(self.manage("list")["clients"], [])
        _, t.mcp_token = self.save("重新签发", all=True)
        self.assertEqual(len(t.tool("ssh_list_profiles")["profiles"]), 1)

    def test_disjoint_hosts_and_executing_identity(self):
        t = self.t
        p, q = t.profile(0), t.profile(1)
        _, codex = self.save("Codex", p)
        _, pi = self.save("Pi", q)
        _, empty = self.save("Empty")
        t.mcp_token = codex
        visible = t.tool("ssh_list_profiles")
        self.assertIsNone(visible["default_id"])
        self.assertEqual([v["id"] for v in visible["profiles"]], [p["id"]])
        for private in ("notes", "password", "key_path"):
            self.assertNotIn(private, visible["profiles"][0])
        sid = t.tool("ssh_connect", profile_id=p["id"])["session_id"]
        with self.assertRaises(ValueError):
            t.tool("ssh_execute", session_id=sid, command="true", agent_name="Pi")
        job = t.tool("ssh_execute", session_id=sid, command="sleep 1; printf done", wait=0)
        self.assertEqual(job["agent_name"], "Codex")
        self.assertEqual(t.tool("ssh_status", session_id=sid)["agent_name"], "Codex")
        for t.mcp_token in (empty, pi):
            self.assertFalse(t.tool("ssh_list_sessions")["sessions"])
            for tool, args in (
                ("ssh_connect", dict(profile_id=p["id"])),
                ("ssh_status", dict(session_id=sid)),
                ("ssh_execute", dict(session_id=sid, command="true")),
                ("ssh_cancel", dict(session_id=sid, id=job["id"])),
                ("ssh_poll", dict(session_id=sid, id=job["id"])),
                ("ssh_disconnect", dict(session_id=sid)),
            ):
                with self.assertRaisesRegex(ValueError, "未授权"):
                    t.tool(tool, **args)
        other = t.tool("ssh_connect", profile_id=q["id"])["session_id"]
        self.assertEqual(t.tool("ssh_execute", session_id=other, command="true")["agent_name"], "Pi")
        t.mcp_token = codex
        self.assertEqual([s["session_id"] for s in t.tool("ssh_list_sessions")["sessions"]], [sid])
        result = t.tool("ssh_poll", session_id=sid, id=job["id"], wait=4)
        self.assertEqual(result["output"], "done")
        self.assertEqual(result["agent_name"], "Codex")
        self.assertEqual(t.action("snapshot", session_id=sid)["jobs"][0]["agent_name"], "Codex")

    def test_mcp_credential_is_not_a_web_or_admin_credential(self):
        t = self.t
        p = t.profile(0)
        sid = t.tool("ssh_connect", profile_id=p["id"])["session_id"]
        _, scoped = self.save("Restricted")
        payload = dict(session_id=sid, op="list", name="ssh_list_profiles", arguments={})
        for path in (
            "/", "/health", "/api/events?token=" + scoped, "/api/events?token=" + t.token,
            "/api/agents", "/api/agents?op=list", "/api//agents", "/api/%61gents",
            "/mcp/../api/agents", "/api/mcp-call", "/api/profiles-export", "/api/snapshot",
            "/api/file-list", "/api/file-open", "/api/file-download", "/api/file-save",
        ):
            # Even a request with both kinds of tokens must not be routed
            # from MCP into the trusted operator interface.
            get = path == "/" or path == "/health" or path.startswith("/api/events?")
            request = Request(t.url + path, data=None if get else json.dumps(payload).encode(),
                headers={"Origin": t.url, "Authorization": "Bearer " + scoped,
                         "Content-Type": "application/json", "X-Terminal-Token": t.token})
            with self.assertRaises(HTTPError) as denied:
                t.opener.open(request, timeout=2).close()
            self.assertEqual(denied.exception.code, 403)
        for path in ("/api/events?token=" + scoped, "/api/agents", "/api/file-read", "/api/snapshot"):
            request = Request(t.url + path, headers={"Origin": t.url, "X-Terminal-Token": scoped},
                              data=None if "?" in path else json.dumps(payload).encode())
            with self.assertRaises(HTTPError) as denied:
                t.opener.open(request, timeout=2).close()
            self.assertEqual(denied.exception.code, 403)

    def test_changed_target_and_alias_fail_closed(self):
        t = self.t
        original = t.profile(0, "One")
        alias = t.profile(0, "Two")
        sid = t.tool("ssh_connect", profile_id=original["id"])["session_id"]
        agent, t.mcp_token = self.save("Pi", alias)
        with self.assertRaisesRegex(ValueError, "未授权"):
            t.tool("ssh_connect", profile_id=alias["id"])
        self.assertFalse(t.tool("ssh_list_sessions")["sessions"])
        t.action("connect", profile_id=alias["id"])
        self.assertEqual(t.tool("ssh_status", session_id=sid)["profile_id"], alias["id"])
        changed = t.action("profile-save", **dict(alias, port=t.servers[1].port,
            password="fixture-secret", remember_password=True))
        self.assertFalse(t.tool("ssh_list_profiles")["profiles"])
        self.assertFalse(t.tool("ssh_list_sessions")["sessions"])
        with self.assertRaises(ValueError):
            t.tool("ssh_status", session_id=sid)
        with self.assertRaises(ValueError):
            t.tool("ssh_connect", profile_id=alias["id"])
        with self.assertRaises(HTTPError):
            self.save("Pi", alias, id=agent)
        self.save("Pi", changed, id=agent)
        moved = t.tool("ssh_connect", profile_id=changed["id"])["session_id"]
        self.assertNotEqual(moved, sid)
        with self.assertRaises(ValueError):
            t.tool("ssh_execute", session_id=sid, command="true")
        t.action("profile-delete", id=changed["id"])
        with self.assertRaises(ValueError):
            t.tool("ssh_execute", session_id=moved, command="true")

    def test_operator_changes_alias_during_wait(self):
        t = self.t
        first = t.profile(0, "Alpha")
        second = t.profile(0, "Beta")
        _, t.mcp_token = self.save("Worker", first)
        sid = t.tool("ssh_connect", profile_id=first["id"])["session_id"]
        job = t.tool("ssh_execute", session_id=sid, command="sleep .6; printf done", wait=0)
        with ThreadPoolExecutor(max_workers=1) as pool:
            result = pool.submit(t.tool, "ssh_poll", session_id=sid, id=job["id"], wait=5)
            time.sleep(.1)
            t.action("connect", profile_id=second["id"])
            with self.assertRaisesRegex(ValueError, "授权"):
                result.result()
        t.mcp_token = self.default
        self.assertEqual(t.tool("ssh_poll", session_id=sid, id=job["id"], wait=2)["output"], "done")

    def test_revoke_during_wait(self):
        t = self.t
        p = t.profile(0)
        agent, t.mcp_token = self.save("Worker", p)
        sid = t.tool("ssh_connect", profile_id=p["id"])["session_id"]
        with ThreadPoolExecutor(max_workers=1) as pool:
            job = pool.submit(t.tool, "ssh_execute", session_id=sid, command="sleep .6; printf completed", wait=5)
            for _ in range(50):
                state = t.action("snapshot", session_id=sid)
                if state.get("active_id"):
                    break
                time.sleep(.01)
            self.assertTrue(state.get("active_id"))
            self.manage("revoke", agent)
            with self.assertRaisesRegex(ValueError, "令牌已失效"):
                job.result()
        t.mcp_token = self.default
        result = t.tool("ssh_poll", session_id=sid, id=state["active_id"], wait=2)
        self.assertEqual(result["output"], "completed")
        self.assertEqual(result["agent_name"], "Worker")


if __name__ == "__main__":
    unittest.main()
