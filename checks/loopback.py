"""End-to-end parity check on macOS/Linux with two real encrypted Bash PTYs.
Run from the development checkout with the desktop test dependencies.
"""
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import shutil
import shlex
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from urllib.error import HTTPError
from urllib.request import Request, ProxyHandler, build_opener

ROOT = Path(__file__).resolve().parents[1]
from ssh_fixture import BashFixture

EXE = Path(os.environ.get("BASTION_TEST_EXE", ROOT / "target/release/bastion-bridge-gpui")).resolve()


class NativeParity(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.env = dict(os.environ, BASTION_GPUI_HOME=tmp.name)
        self.servers = [BashFixture(), BashFixture()]
        for server in self.servers:
            self.addCleanup(server.close)
        self.addCleanup(self.stop)
        self.opener = build_opener(ProxyHandler({}))
        self.start()

    def start(self):
        started = subprocess.check_output([EXE, "--ensure"], env=self.env, timeout=20)
        self.url = json.loads(started)["url"]
        self.mcp_token = json.loads((self.dir / "mcp-http.json").read_bytes())["token"]
        self.token = json.loads((self.dir / "service.json").read_text())["token"]

        # Simulate the authenticated open desktop window while running these
        # isolated PTY protocol checks without a graphical desktop.
        self.window_id = "fixture-ui"
        self.window_stop = threading.Event()
        self.action("window",window_id=self.window_id,open=True)
        def pulse(stop):
            while not stop.wait(1):
                try: self.action("window",window_id=self.window_id,open=True)
                except OSError: return
        self.window_thread = threading.Thread(target=pulse,args=(self.window_stop,),daemon=True)
        self.window_thread.start()

    def stop(self):
        if hasattr(self, "window_stop"):
            self.window_stop.set()
            self.window_thread.join(timeout=2)
        subprocess.run([EXE, "--stop"], env=self.env, check=True, capture_output=True, timeout=10)
        for _ in range(100):
            if not (self.dir / "service.json").exists():
                return
            time.sleep(.03)
        self.fail("test daemon did not stop")

    def rpc(self, method, params):
        req = dict(jsonrpc="2.0", id=1, method=method, params=params)
        request = Request(self.url + "/mcp", data=json.dumps(req).encode(), headers={
            "Authorization": "Bearer " + self.mcp_token, "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream"})
        with self.opener.open(request, timeout=65) as response:
            return json.load(response)["result"]

    def tool(self, name, **args):
        result = self.rpc("tools/call", dict(name=name, arguments=args))
        if result.get("isError"):
            raise ValueError(result["content"][0]["text"])
        return json.loads(result["content"][0]["text"])

    def action(self, method, origin=None, **args):
        req = Request(self.url+"/api/"+method, data=json.dumps(args).encode(), headers={
            "Content-Type":"application/json", "Origin":origin or self.url, "X-Terminal-Token":self.token})
        with self.opener.open(req, timeout=60) as res:
            return json.load(res)

    def profile(self, i, name="Test"):
        return self.action("profile-save", name=name, host="127.0.0.1", port=self.servers[i].port,
                           user="fixture", password="fixture-secret", remember_password=True)

    def sudo_session(self):
        # Stub only sudo's binary in the disposable Bash. Real SSH, PTY,
        # credential prompt framing, streams, retries and shell all stay live.
        sid = self.tool("ssh_connect", profile_id=self.profile(0)["id"])["session_id"]
        init = r"""
__test_sudo() {
    local answer prompt
    prompt=${SUDO_PROMPT//%p/fixture}
    if [[ $1 == -n ]]; then return 1; fi
    while true; do
        printf '%s' "${prompt:0:13}" >/dev/tty
        sleep .05
        printf '%s' "${prompt:13}" >/dev/tty
        if [[ $1 == timeout ]]; then sleep .35; return 1; fi
        IFS= read -rs answer </dev/tty || return 1
        printf '\n'
        if [[ $answer == fixture"-only" ]]; then printf 'authenticated\n'; return 0; fi
        printf 'Sorry, try again.\n'
    done
}
__test_fn=$(declare -f sudo)
eval "${__test_fn//builtin command -p sudo/__test_sudo}"
"""
        self.assertEqual(self.tool("ssh_execute", session_id=sid, command=init)["exit_code"], 0)
        return sid

    def test_sudo_dialog(self):
        sid = self.sudo_session()
        def run(command):
            return self.tool("ssh_execute", session_id=sid, command=command, wait=3)
        def pending(session_id=sid):
            for _ in range(80):
                v = self.action("snapshot", session_id=session_id)
                if v.get("sudo_prompt"):
                    self.assertEqual(v["sudo_prompt"]["user"], "fixture")
                    return dict(session_id=session_id, connection_id=v["connection_id"],
                                prompt_id=v["sudo_prompt"]["id"])
                time.sleep(.03)
            self.fail("missing password prompt")
        self.assertEqual(run("printf '[sudo] password for fixture: '")["status"], "completed")
        self.assertEqual(run("sudo -n true")["exit_code"], 1)
        job = run("printf 'began once\\n'; sudo true && printf 'continued'")
        self.assertEqual(job["status"], "waiting_for_password")
        first = pending()
        self.assertNotIn(first['prompt_id'], json.dumps(job))
        self.assertTrue(self.tool("ssh_status", session_id=sid)["waiting_for_password"])
        with self.assertRaises(HTTPError):
            self.action("sudo-reply", **first, password="invalid\ncommand")
        with self.assertRaises(HTTPError):
            self.action("sudo-reply", **dict(first, connection_id="stale"), password="rejected")
        other = self.tool("ssh_connect", profile_id=self.profile(1)["id"])["session_id"]
        with self.assertRaises(HTTPError):
            self.action("sudo-reply", **dict(first, session_id=other), password="rejected")
        self.assertEqual(self.tool("ssh_execute",session_id=other,command="printf ok")["output"],"ok")
        self.action("sudo-reply", **first, password="wrong-test-answer")
        retry = pending()
        self.assertNotEqual(first, retry)
        self.assertTrue(self.action("snapshot",session_id=sid)["sudo_prompt"]["retry"])
        with self.assertRaises(HTTPError):
            self.action("sudo-reply", **first, password="stale")
        self.action("sudo-reply", **retry, password="fixture-only")
        result = self.tool("ssh_poll", session_id=sid, id=job["id"], wait=3)
        self.assertEqual(result["exit_code"], 0)
        self.assertEqual(result["output"].count("began once"), 1)
        self.assertIn("continued", result["output"])
        self.assertIn("Sorry", result["output"])
        snapshot = self.action("snapshot", session_id=sid)
        for secret in ("wrong-test-answer", "fixture-only"):
            self.assertNotIn(secret, json.dumps(result))
            self.assertNotIn(secret, json.dumps(snapshot))
            self.assertNotIn(secret, (self.dir/"credentials.json").read_text())
        self.assertFalse(snapshot["waiting_for_password"])
        interrupted = run("sudo true")
        self.action("sudo-reply", **pending(), cancel=True)
        stopped = self.tool("ssh_poll", session_id=sid, id=interrupted["id"], wait=3)
        self.assertEqual(stopped["status"],"completed")
        self.assertNotEqual(stopped["exit_code"], 0)
        self.assertEqual(run("sudo timeout; sleep .5")["status"],"waiting_for_password")
        expired = pending()
        time.sleep(.5)
        with self.assertRaises(HTTPError):
            self.action("sudo-reply", **expired, password="late")
        time.sleep(.5)
        self.action("takeover", session_id=sid)
        self.action("input", session_id=sid, data="sudo true\r")
        manual = pending()
        with self.assertRaises(HTTPError):
            self.action("release", session_id=sid)
        self.action("sudo-reply", **manual, password="fixture-only")
        for _ in range(50):
            if self.tool("ssh_status", session_id=sid)["manual_file_ready"]: break
            time.sleep(.04)
        else: self.fail("manual shell did not recover")
        self.assertEqual(self.action("release", session_id=sid)["owner"], "agent")
        self.assertEqual(run("printf restored")["output"], "restored")

    def test_ipv6_rsa_key(self):
        import paramiko
        server = BashFixture(ipv6=True)
        self.addCleanup(server.close)
        server.authorized_key = paramiko.RSAKey.generate(2048)
        path = self.dir / "rsa test"
        server.authorized_key.write_private_key_file(str(path))
        p = self.action("profile-save", name="IPv6", host="[::1]", port=server.port,
                        user="fixture", key_path=str(path))
        self.assertEqual(p["host"], "::1")
        session = self.tool("ssh_connect", profile_id=p["id"])
        self.assertEqual(self.tool("ssh_execute", session_id=session["session_id"],
                                   command="printf ipv6")["output"], "ipv6")
        self.assertEqual(server.password_attempts, 0)

    def test_private_key_login_and_reconnect(self):
        import io
        import paramiko
        from cryptography.hazmat.primitives import serialization as enc
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

        for index, secret in enumerate(["", "temporary passphrase"]):
            server = self.servers[index]
            key = Ed25519PrivateKey.generate()
            data = key.private_bytes(enc.Encoding.PEM, enc.PrivateFormat.OpenSSH,
                enc.BestAvailableEncryption(secret.encode()) if secret else enc.NoEncryption())
            path = self.dir / f"本机 private {index}"
            path.write_bytes(data)
            server.authorized_key = paramiko.Ed25519Key.from_private_key(io.StringIO(data.decode()), password=secret or None)
            args = dict(name="key", host="127.0.0.1", port=server.port, user="fixture",
                        key_path=str(path), password=secret, remember_password=bool(secret))
            profile = self.action("profile-save", **args)
            self.assertNotIn("password", profile)
            self.assertNotIn("temporary passphrase", (self.dir/"profiles.json").read_text())
            self.assertNotIn("PRIVATE KEY", (self.dir/"credentials.json").read_text())
            listing = self.tool("ssh_list_profiles")["profiles"][-1]
            self.assertEqual(listing["auth_method"], "publickey")
            self.assertNotIn("key_path", listing)
            if secret:
                with self.assertRaises(HTTPError):
                    self.action("profile-save", **dict(args,id=profile["id"],password="",key_path=""))
                with self.assertRaises(HTTPError):
                    self.action("connect",profile_id=profile["id"],password="wrong")
            status = self.tool("ssh_connect",profile_id=profile["id"])
            sid = status["session_id"]
            self.assertEqual(self.tool("ssh_execute",session_id=sid,command="printf connected")["output"], "connected")
            self.tool("ssh_disconnect",session_id=sid)
            again = self.action("reconnect",session_id=sid)
            self.assertEqual(again["state"],"ready")
            self.action("takeover",session_id=sid)
            with self.assertRaises(HTTPError):
                self.action("input",session_id=sid,connection_id=status["connection_id"],data="stale")
            self.action("release",session_id=sid)
            self.tool("ssh_disconnect",session_id=sid)
            if secret:
                self.action("profile-save",**dict(args,id=profile["id"],password="",remember_password=False))
                self.assertTrue(self.action("reconnect",session_id=sid)["needs_credentials"])
            self.assertEqual(server.password_attempts, 0)

    def test_file_panel_transfers(self):
        import base64
        remote = self.dir.resolve() / "shell files"
        remote.mkdir()
        tools = self.dir / "remote-bin"
        tools.mkdir()
        for name in ("bash","env","stty","base64","mktemp","mkdir","rm","rmdir","ln","cat","dd","wc","sleep","sha256sum","shasum"):
            exe = shutil.which(name)
            if exe:
                (tools/name).symlink_to(exe)
        self.servers[0].shell_path = str(tools)
        (remote / "子目录").mkdir()

        def connect(index):
            status = self.tool("ssh_connect", profile_id=self.profile(index)["id"])
            return {k:status[k] for k in ("session_id","connection_id")}
        target = connect(0)
        def action(op, **args):
            return self.action("file-"+op, **target, **args)
        self.tool("ssh_execute", session_id=target["session_id"], command="cd " + shlex.quote(str(remote)))
        for _ in range(100):
            if self.action("snapshot", session_id=target["session_id"]).get("cwd") == str(remote.resolve()): break
            time.sleep(.05)
        python_check = self.tool("ssh_execute",session_id=target["session_id"],command="! command -v python3 && ! command -v python")
        self.assertEqual(python_check["exit_code"],0)
        listing = action("list", follow=True)
        self.assertEqual(listing["path"],str(remote.resolve()))
        self.assertTrue(listing["entries"][0]["directory"])
        sid = target["session_id"]
        self.action("takeover", session_id=sid)
        self.action("input", session_id=sid, data="cd 子目录\r")
        for _ in range(100):
            if self.action("snapshot",session_id=sid).get("cwd") == str(remote/"子目录"): break
            time.sleep(.05)
        self.assertEqual(action("list", follow=True)["path"],str(remote/"子目录"))
        self.action("input",session_id=sid,data="echo pending")
        with self.assertRaises(HTTPError):
            action("upload",path=str(remote/"unwanted"))
        self.action("input",session_id=sid,data="\r")
        for _ in range(100):
            if self.tool("ssh_status",session_id=sid)["manual_file_ready"]: break
            time.sleep(.02)
        self.assertEqual(action("list",path=str(remote))["path"],str(remote))
        self.action("input", session_id=sid, data="sleep .4\r")
        with self.assertRaises(HTTPError):
            action("list",path=str(remote))
        for _ in range(100):
            if self.tool("ssh_status",session_id=sid)["manual_file_ready"]: break
            time.sleep(.02)
        contents = os.urandom(310491)
        path = str(remote / "子目录" / "binary 'data'\n.bin")
        strange = remote/"子目录"/"换行\n和 \"引号\""
        strange.touch()
        self.assertIn(strange.name, [e["name"] for e in action("list",path=str(strange.parent))["entries"]])
        upload = action("upload", path=path)
        self.assertTrue(self.tool("ssh_status",session_id=sid)["file_operation"])
        with self.assertRaises(ValueError):
            self.tool("ssh_execute",session_id=sid,command="echo concurrent")
        for op,kwargs in [("release",{}),("input",{"data":"echo wrong\r"})]:
            with self.assertRaises(HTTPError): self.action(op,session_id=sid,**kwargs)
        step = upload["chunk_size"]
        for i in range(0,len(contents),step):
            action("write", id=upload["id"], data=base64.b64encode(contents[i:i+step]).decode())
        action("finish", id=upload["id"])
        self.assertEqual(Path(path).read_bytes(),contents)
        with self.assertRaises(HTTPError):
            action("upload", path=path)
        transfer = action("download",path=path)
        output = bytearray()
        while True:
            block = action("read",id=transfer["id"])
            if block["eof"]: break
            output.extend(base64.b64decode(block["data"]))
        self.assertEqual(output,contents)
        unfinished = action("upload",path=str(remote/"cancelled"))
        action("abort",id=unfinished["id"])
        self.assertEqual(list(remote.iterdir()),[remote/"子目录"])
        self.assertEqual(self.tool("ssh_status",session_id=sid)["owner"],"human")
        self.action("release",session_id=sid)
        other = connect(1)
        with self.assertRaises(HTTPError):
            self.action("file-read",**other,id=transfer["id"])
        with self.assertRaises(HTTPError):
            self.action("file-list",session_id=target["session_id"],connection_id="stale")
        self.assertEqual(self.tool("ssh_execute",session_id=other["session_id"],command="echo ok")["exit_code"],0)

    def test_routing_control_history_and_recovery(self):
        defs=self.rpc("tools/list", {})["tools"]
        self.assertEqual(len(defs), 17)
        a,b=self.profile(0,"Host A"),self.profile(1,"Host B")
        alias=self.profile(0,"Alias")
        self.assertNotIn("fixture-secret",(self.dir/"profiles.json").read_text())
        with concurrent.futures.ThreadPoolExecutor(6) as pool:
            connections=list(pool.map(lambda p:self.tool("ssh_connect",profile_id=p["id"]),[a,b,alias,a,b,alias]))
        aid,bid=(r["session_id"] for r in connections[:2])
        self.assertNotEqual(aid,bid)
        self.assertEqual(connections[0]["connection_id"],connections[2]["connection_id"])
        self.assertEqual([len(s.transports) for s in self.servers],[1,1])
        execute=lambda id,cmd,wait=5:self.tool("ssh_execute",session_id=id,command=cmd,wait=wait)
        run=execute(aid,'export PARITY=一; cd /tmp; printf start; sleep 30',0)
        self.assertEqual(run["status"],"running")
        for _ in range(40):
            seen=self.tool("ssh_poll",id=run["id"],session_id=aid)
            if seen["output"]=="start":break
            time.sleep(.03)
        self.assertEqual(seen["output"],"start")
        queued=execute(aid,"false",0)
        self.assertEqual(queued["status"],"queued")
        self.assertEqual(execute(bid,'printf %s "${PARITY:-different}"')["output"],"different")
        taken=self.action("takeover",session_id=aid)
        self.assertEqual(taken["state"],"manual")
        self.assertEqual(self.tool("ssh_poll",session_id=aid,id=run["id"])["status"],"running")
        self.assertFalse(taken["can_release"])
        self.assertEqual(self.tool("ssh_connect",profile_id=a["id"])["owner"],"human")
        for name,args in [("ssh_disconnect",{}),("ssh_execute",{"command":"false"}),("ssh_cancel",{"id":run["id"]})]:
            with self.assertRaises(ValueError):self.tool(name,session_id=aid,**args)
        self.action("input",session_id=aid,data="\x03")
        self.assertEqual(self.tool("ssh_poll",session_id=aid,id=run["id"],wait=4)["exit_code"],130)
        for _ in range(100):
            if self.tool("ssh_status",session_id=aid)["manual_file_ready"]: break
            time.sleep(.03)
        else: self.fail("Bash did not return to manual control")
        self.action("input",session_id=aid,data="export MANUAL=human\r")
        time.sleep(.3)
        self.action("release",session_id=aid)
        self.assertEqual(self.tool("ssh_poll",session_id=aid,id=queued["id"],wait=4)["exit_code"],1)
        self.assertEqual(execute(aid,'printf "%s:%s:%s" "$PWD" "$PARITY" "$MANUAL"')["output"],"/tmp:一:human")
        run=execute(aid,"sleep 20",0)
        self.assertEqual(self.tool("ssh_cancel",session_id=aid,id=run["id"])["exit_code"],130)
        bigcmd="printf 好; false\n#"+"x"*50000
        result=execute(aid,bigcmd)
        self.assertEqual((result["exit_code"],result["output"],result["offset"]),(1,"好",1))
        run=execute(aid,"yes a | head -c 2100000 | tr -d '\\n' | tr a b; printf END")
        self.assertTrue(run["output"].endswith("END"))
        large=execute(aid,"head -c 2050000 /dev/zero | tr '\\0' x",25)
        self.assertEqual((len(large["output"]),large["offset"],large["truncated"]),(2_000_000,2_050_000,True))
        self.assertEqual(self.tool("ssh_poll",session_id=aid,id=large["id"],offset=2049999)["output"],"x")
        with self.assertRaises(ValueError):self.tool("ssh_poll",session_id=bid,id=run["id"])
        self.action("resize",session_id=aid,cols=99,rows=37)
        self.assertEqual(execute(aid,"stty size")["output"].strip(),"37 99")
        first=execute(aid,"echo once")
        self.tool("ssh_disconnect",session_id=aid)
        reconnected=self.action("reconnect",session_id=aid)
        self.assertNotEqual(reconnected["connection_id"],connections[0]["connection_id"])
        self.assertEqual(self.tool("ssh_poll",session_id=aid,id=first["id"])["output"],"once\r\n")
        self.action("profile-delete",id=a["id"])
        self.assertEqual(self.tool("ssh_status",session_id=aid)["state"],"ready")
        self.action("close-session",session_id=aid)
        self.assertEqual([s["session_id"] for s in self.tool("ssh_list_sessions")["sessions"]],[bid])
        self.stop();self.start()
        self.assertEqual(self.tool("ssh_status",session_id=bid)["state"],"disconnected")
        self.assertEqual(len(self.servers[1].transports),1)

    def test_old_terminal_offset_after_closing_and_reopening_host(self):
        profile = self.profile(0)
        first = self.tool("ssh_connect", profile_id=profile["id"])
        sid = first["session_id"]
        identity = json.dumps(["127.0.0.1", self.servers[0].port, "fixture"]).encode()
        self.assertEqual(sid, "s_" + hashlib.sha256(identity).hexdigest()[:20])
        self.tool("ssh_execute", session_id=sid, command="printf '%2048s' OLD")
        old_offset = self.action("snapshot", session_id=sid)["offset"]
        self.action("close-session", session_id=sid)
        second = self.tool("ssh_connect", profile_id=profile["id"])
        self.assertEqual(second["session_id"], sid)
        self.assertNotEqual(second["connection_id"], first["connection_id"])
        job = self.tool("ssh_execute", session_id=sid, command="printf '新😀'")
        current = self.action("snapshot", session_id=sid)
        self.assertLess(current["offset"], old_offset)
        self.assertIn("新😀", current["data"])
        self.assertNotIn("OLD", current["data"])
        recovered = self.action("snapshot", session_id=sid, offset=old_offset)
        self.assertEqual(recovered["data"], current["data"])
        self.assertFalse(recovered["truncated"])
        self.assertEqual(self.action("snapshot", session_id=sid, offset=recovered["offset"])["data"], "")
        self.assertEqual(self.tool("ssh_poll", session_id=sid, id=job["id"], offset=old_offset)["output"], "")

    def test_upgrade_keeps_existing_session_id(self):
        profile = self.profile(0)
        current = self.tool("ssh_connect", profile_id=profile["id"])
        self.stop()
        path = self.dir / "sessions.json"
        entries = json.loads(path.read_text())
        legacy_id = "s_91cb90aea3b74f56ada6fb6f655d698b"
        self.assertEqual(entries[0]["session_id"], current["session_id"])
        entries[0]["session_id"] = legacy_id
        path.write_text(json.dumps(entries))
        self.start()
        self.assertEqual(self.tool("ssh_status", session_id=legacy_id)["state"], "disconnected")
        reopened = self.tool("ssh_connect", profile_id=profile["id"])
        self.assertEqual(reopened["session_id"], legacy_id)
        self.assertEqual(len(self.tool("ssh_list_sessions")["sessions"]), 1)

    def test_foreground_program_keeps_output_and_control_after_failed_handoff(self):
        import shlex
        session = self.tool("ssh_connect", profile_id=self.profile(0)["id"])
        sid = session["session_id"]

        def transcript():
            return self.action("snapshot", session_id=sid)["data"]

        def wait_for(text):
            for _ in range(100):
                if text in transcript():
                    return
                time.sleep(.04)
            self.fail(f"Missing foreground output {text!r}")

        initial = transcript()
        self.assertIn("--- SSH connected ---", initial)
        self.action("takeover", session_id=sid)
        program = (
            'trap "" INT; stty -echo; printf "APP_%s\\n" READY; '
            'while IFS= read -r line; do '
            '[ -z "$line" ] && continue; [ "$line" = leave ] && break; '
            'printf "DROP_%s" PRELUDE; head -c 140000 /dev/zero | tr "\\000" "."; '
            'printf "HANDOFF_%s\\n" PENDING; done; stty echo; printf "APP_%s\\n" CLOSED'
        )
        self.action("input", session_id=sid, data="bash -c " + shlex.quote(program) + "\r")
        wait_for("APP_READY")
        with self.assertRaises(HTTPError):
            self.action("release", session_id=sid)
        self.assertEqual(self.tool("ssh_status", session_id=sid)["owner"], "human")
        retained = transcript()
        # Refusing handoff must not send a sync line into the running program.
        self.assertNotIn("HANDOFF_PENDING", retained)
        self.assertNotIn("DROP_PRELUDE", retained)
        self.assertNotIn("--- Agent control ---", initial)
        self.assertNotIn("--- Agent control ---", transcript())
        self.action("input", session_id=sid, data="leave\r")
        wait_for("APP_CLOSED")
        self.action("release", session_id=sid)
        self.assertEqual(transcript().count("--- Agent control ---"), 1)
        self.assertEqual(self.tool("ssh_execute", session_id=sid, command="printf resumed")["output"], "resumed")

    def test_outstanding_polls_follow_the_job_across_reconnect(self):
        profile = self.profile(0)
        first = self.tool("ssh_connect", profile_id=profile["id"])
        sid = first["session_id"]
        job = self.tool("ssh_execute", session_id=sid, command="printf early; sleep 15", wait=0)["id"]
        for _ in range(200):
            seen = self.action("mcp-call", name="ssh_poll", arguments={"session_id": sid, "id": job})
            if seen["output"] == "early":
                break
            time.sleep(.01)
        self.assertEqual(seen["output"], "early")
        start = threading.Barrier(13)

        def poll():
            start.wait(timeout=5)
            return self.action("mcp-call", name="ssh_poll", arguments={
                "session_id": sid, "id": job, "wait": 5, "offset": 1})

        with concurrent.futures.ThreadPoolExecutor(12) as pool:
            pending = [pool.submit(poll) for _ in range(12)]
            start.wait(timeout=5)
            time.sleep(.12)
            self.action("mcp-call", name="ssh_disconnect", arguments={"session_id": sid})
            second = self.action("mcp-call", name="ssh_connect", arguments={"profile_id": profile["id"]})
            self.assertEqual(second["session_id"], sid)
            self.assertNotEqual(second["connection_id"], first["connection_id"])
            for future in pending:
                result = future.result(timeout=8)
                self.assertEqual((result["status"], result["output"], result["offset"]),
                                 ("disconnected", "arly", 5))
                self.assertIn("error", result)
        retained = self.tool("ssh_poll", session_id=sid, id=job, offset=-1)
        self.assertEqual((retained["output"], retained["truncated"]), ("early", True))

    def test_form_switches_reconnect_profile_without_replacing_shell(self):
        first = self.profile(0, "First")
        second = self.profile(0, "Second")
        session = self.tool("ssh_connect", profile_id=first["id"])
        sid = session["session_id"]
        self.action("takeover", session_id=sid)
        probe = self.tool("ssh_connect", profile_id=second["id"])
        self.assertEqual((probe["next_action"], probe["profile_id"]), ("wait_for_user", first["id"]))
        selected = self.action("connect", profile_id=second["id"])
        self.assertEqual((selected["name"], selected["profile_id"]), ("Second", second["id"]))
        self.assertEqual((selected["session_id"], selected["connection_id"], selected["owner"]),
                         (sid, session["connection_id"], "human"))
        self.assertEqual(len(self.servers[0].transports), 1)
        self.action("profile-delete", id=first["id"])
        self.servers[0].transports[0].close()
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            offline = self.tool("ssh_status", session_id=sid)
            if offline["state"] == "disconnected":
                break
        self.assertEqual((offline["state"], offline["owner"]), ("disconnected", "human"))
        with self.assertRaises(ValueError):
            self.tool("ssh_disconnect", session_id=sid)
        with self.assertRaises(HTTPError):
            self.action("takeover", session_id=sid)
        self.stop()
        self.start()
        self.assertEqual(self.tool("ssh_status", session_id=sid)["profile_id"], second["id"])
        resumed = self.action("reconnect", session_id=sid)
        self.assertEqual((resumed["state"], resumed["owner"], resumed["session_id"]), ("ready", "agent", sid))
        self.assertNotEqual(resumed["connection_id"], session["connection_id"])
        self.assertEqual(self.tool("ssh_execute", session_id=sid, command="printf resumed")["output"], "resumed")

    def test_keyboard_interactive_and_changed_host_key(self):
        import paramiko
        self.servers[0].interactive=True
        profile=self.profile(0)
        session=self.tool("ssh_connect",profile_id=profile["id"])
        self.tool("ssh_disconnect",session_id=session["session_id"])
        self.servers[0].key=paramiko.RSAKey.generate(2048)
        with self.assertRaises(ValueError):
            self.tool("ssh_connect",profile_id=profile["id"])
        self.assertEqual(self.tool("ssh_status",session_id=session["session_id"])["state"],"disconnected")

    def test_six_hosts_and_twelve_mcp_clients(self):
        for _ in range(4):
            server=BashFixture()
            self.servers.append(server)
            self.addCleanup(server.close)
        profiles=[self.profile(i,"Node "+str(i)) for i in range(6)]
        with concurrent.futures.ThreadPoolExecutor(12) as pool:
            connections=list(pool.map(lambda p:self.tool("ssh_connect", profile_id=p["id"]), profiles*2))
            ids=[s["session_id"] for s in connections]
            self.assertEqual(ids[:6],ids[6:])
            self.assertEqual(len(set(ids)),6)
            def start(i):
                r=self.tool("ssh_execute",session_id=ids[i],command=f"export PER_HOST={i}; sleep .8; printf %s $PER_HOST",wait=0)
                return i,r["id"]
            started=[job for job in pool.map(start,range(12)) if job]
            self.assertEqual({ids[i] for i,_ in started},set(ids))
            self.assertEqual(len(started),12)
            for i,job in started:
                self.assertEqual(self.tool("ssh_poll",session_id=ids[i],id=job,wait=5)["output"],str(i))
        self.assertEqual([len(s.transports) for s in self.servers],[1]*6)

    def test_profile_target_binding_and_local_web(self):
        p=self.profile(0)
        for invalid in [None, False, 22, [], {}, "密"*1366]:
            with self.subTest(password_type=type(invalid).__name__):
                with self.assertRaises(HTTPError) as caught:
                    self.action("profile-save",**dict(p,password=invalid,remember_password=False))
                self.assertEqual(json.load(caught.exception)["error"],"密码格式无效或长度超过限制")
                self.assertTrue(self.action("profiles")["profiles"][0]["has_password"])
        with self.assertRaises(HTTPError) as denied:
            self.action("profiles", origin="https://example.invalid")
        self.assertEqual(denied.exception.code, 403)
        self.assertEqual(json.load(denied.exception)["error"], "Invalid origin or token")
        self.assertEqual(self.action("profile-save",**dict(p,password="",remember_password=True))["has_password"],True)
        with self.assertRaises(HTTPError):self.action("profile-save",**dict(p,port=self.servers[1].port,password="",remember_password=True))
        self.action("profile-save",**dict(p,password="",remember_password=False))
        self.assertFalse(self.tool("ssh_list_profiles")["profiles"][0]["has_password"])
        self.assertNotIn("fixture-secret",(self.dir/"credentials.json").read_text())
        with self.assertRaises(HTTPError) as missing:
            self.action("connect",profile_id=p["id"])
        self.assertIn("已保存密码",json.load(missing.exception)["error"])
        self.assertEqual(self.servers[0].transports,[])
        self.servers[0].password=""
        direct=self.action("connect",name="临时",host="127.0.0.1",port=p["port"],user="fixture",password="")
        self.assertEqual(self.tool("ssh_connect",profile_id=p["id"])["connection_id"],direct["connection_id"])
        self.assertEqual(self.tool("ssh_execute",session_id=direct["session_id"],command="printf direct")["output"],"direct")
        deleted=self.action("profile-delete",id=p["id"])
        self.assertEqual((deleted["profiles"],deleted["default_id"]),([],None))
        self.assertEqual(self.tool("ssh_status",session_id=direct["session_id"])["state"],"ready")
        html=self.opener.open(self.url).read().decode()
        self.assertIn(self.token,html)
        self.assertIn('id="history-sidebar"',html)
        for asset in ["style.css","skins.js","vendor/xterm.js","vendor/fit.js","fonts/JetBrainsMono-Regular.woff2"]:
            with self.opener.open(self.url+"/"+asset) as r:self.assertEqual(r.status,200)
        with self.assertRaises(ValueError):self.tool("ssh_execute",command="false")
        with self.assertRaises(ValueError):self.tool("ssh_cancel",session_id="s",id="i",source="human")


if __name__=="__main__":unittest.main()
