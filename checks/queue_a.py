"""One encrypted PTY, one queue, no external host or saved profile."""
from concurrent.futures import ThreadPoolExecutor
import time
import unittest
from urllib.error import HTTPError

import access


class SharedQueue(unittest.TestCase):
    def setUp(self):
        self.admin = access.Access()
        self.addCleanup(self.admin.doCleanups)
        self.admin.setUp()
        self.t = self.admin.t
        self.profile = self.t.profile(0)
        session = self.t.tool("ssh_connect", profile_id=self.profile["id"])
        self.sid = session["session_id"]
        self.conn = session["connection_id"]
        self.directory = self.t.dir.resolve() / "work '校验' $(false)"
        self.directory.mkdir()

    def tool(self, name, **kw):
        return self.t.tool("ssh_" + name, session_id=self.sid, **kw)

    def action(self, name, **kw):
        return self.t.action(name, session_id=self.sid, connection_id=self.conn, **kw)

    def submit(self, command, **kw):
        return self.tool("execute", command=command, wait=0, **kw)["id"]

    def until(self, check):
        for _ in range(160):
            if check():
                return
            time.sleep(.025)
        self.fail("PTY state did not converge")

    def test_pause_mixed_fifo_and_checked_cwd(self):
        work = str(self.directory)
        self.action("pause", paused=True)
        first = self.submit("printf first > before; export HOLD=one", cwd=work)
        with ThreadPoolExecutor() as pool:
            listing = pool.submit(self.action, "file-list", path=work)
            self.until(lambda: self.tool("status")["queue_depth"] == 2)
            last = self.submit('printf "%s" "$HOLD"; printf last > after')
            self.assertEqual([r["kind"] for r in self.tool("status")["queue"]],
                             ["command", "file", "command"])
            self.assertFalse(listing.done())
            self.assertFalse((self.directory / "before").exists())
            self.assertEqual(self.tool("poll", id=last)["position"], 3)
            self.action("pause", paused=False)
            self.assertEqual([e["name"] for e in listing.result(6)["entries"]], ["before"])
            self.assertEqual(self.tool("poll", id=last, wait=4)["output"], "one")
        self.assertEqual(self.tool("poll", id=first)["cwd"], work)
        self.assertEqual(self.tool("status")["cwd"], work)
        self.assertIn("[cwd " + work + "]", self.action("snapshot")["data"])
        failed = self.tool("execute", command="touch never", cwd=work + "/missing")
        self.assertNotEqual(failed["exit_code"], 0)
        self.assertFalse((self.directory / "never").exists())
        self.assertEqual(len(self.t.servers[0].transports), 1)

    def test_takeover_continues_exact_program_and_handoff(self):
        job = self.submit('printf "Input?"; IFS= read -r value; printf "[%s]" "$value"')
        self.until(lambda: self.tool("poll", id=job)["output"] == "Input?")
        follow = self.submit('printf %s "$PWD"')
        self.assertEqual(self.action("takeover")["active_id"], job)
        self.assertFalse(self.tool("status")["can_release"])
        with self.assertRaises(HTTPError):
            self.action("release", note="too early")
        self.assertEqual(self.tool("poll", id=job)["status"], "running")
        self.action("input", data="继续\r")
        self.until(lambda: self.tool("status")["can_release"])
        self.assertEqual(self.tool("poll", id=job)["output"], "Input?[继续]")
        self.assertEqual(self.tool("poll", id=follow)["status"], "queued")
        self.action("input", data="cd /tmp\r")
        self.until(lambda: self.tool("status")["can_release"])
        self.action("release", note="已选继续")
        done = self.tool("poll", id=follow, wait=4)
        self.assertEqual(done["output"], "/tmp")
        self.assertEqual(done["handoff"]["note"], "已选继续")
        self.assertEqual(done["handoff"]["cwd"], "/tmp")
        self.assertEqual(self.tool("status")["last_finished"]["id"], follow)
        self.assertEqual(len(self.t.servers[0].transports), 1)

    def test_ownership_recheck_and_disconnect_drop(self):
        self.action("pause", paused=True)
        agent, self.t.mcp_token = self.admin.save("Pi", self.profile)
        blocked = self.submit("touch revoked", cwd=str(self.directory))
        self.t.mcp_token = self.admin.default
        with self.assertRaises(ValueError):
            self.tool("cancel", id=blocked)
        self.admin.manage("revoke", agent)
        self.action("pause", paused=False)
        self.assertEqual(self.tool("poll", id=blocked, wait=4)["status"], "cancelled")
        self.assertFalse((self.directory / "revoked").exists())
        self.action("pause", paused=True)
        cancelled = self.submit("touch cancelled", cwd=str(self.directory))
        pending = self.submit("touch stale", cwd=str(self.directory))
        self.assertEqual(self.tool("cancel", id=cancelled)["status"], "cancelled")
        self.tool("disconnect")
        fresh = self.t.tool("ssh_connect", profile_id=self.profile["id"])
        self.assertNotEqual(fresh["connection_id"], self.conn)
        self.assertEqual(fresh["queue_depth"], 0)
        self.assertEqual(self.tool("poll", id=pending)["status"], "cancelled")
        self.assertEqual(list(self.directory.iterdir()), [])
        with self.assertRaises(HTTPError):
            self.action("pause", paused=True)

    def test_wait_reasons_and_suppressed_verification_echo(self):
        job = self.tool("execute", command=(
            'printf "Continue [Y/n]? "; IFS= read -r answer; '
            'if [[ "$answer" == y ]]; then printf "Verification code: "; '
            'IFS= read -r otp; printf "echoed=<%s>" "$otp"; unset otp; fi'))
        self.assertEqual(job["waiting_for"], "confirmation")
        self.assertEqual(self.tool("status")["waiting_for"], "confirmation")
        self.action("takeover")
        self.action("input", data="y\r")
        self.until(lambda: self.tool("status")["waiting_for"] == "verification")
        for part in ["fixture-", "only-2345", "\r"]:
            self.action("input", data=part)
        self.until(lambda: self.tool("status")["can_release"])
        result = self.tool("poll", id=job["id"])
        self.assertEqual(result["exit_code"], 0)
        for response in (result, self.action("snapshot"), self.tool("output", id=job["id"])):
            self.assertNotIn("fixture-only-2345", str(response))
            self.assertNotIn("echoed=<fixture", str(response))
        self.action("release")

    def test_output_pages_search_tail_and_offsets(self):
        completed = self.tool("execute", command=r"""printf '%s\n' 一 二 命中A 四 命中B 六 七""")
        job = completed["id"]
        snapshot = self.action("snapshot")
        row = snapshot["jobs"][0]
        self.assertEqual(snapshot["data"][row["start_offset"]:row["end_offset"]], completed["output"])
        self.action("pause", paused=True)
        page = self.tool("output", id=job, query="命中", context=1, limit=2)
        self.assertEqual([r["line"] for r in page["lines"]], [1, 2])
        page = self.tool("output", id=job, query="命中", context=1, line=page["next_line"])
        self.assertEqual([r["line"] for r in page["lines"]], [3, 4, 5])
        self.assertIsNone(page["next_line"])
        tail = self.tool("output", id=job, tail=2)
        self.assertEqual([r["text"] for r in tail["lines"]], ["六", "七"])
        self.assertEqual(self.tool("status")["queue_depth"], 0)
        self.assertEqual(self.action("snapshot")["offset"], snapshot["offset"])


if __name__ == "__main__":
    unittest.main()
