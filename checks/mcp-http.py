"""Exercise authenticated Streamable HTTP and relocation against a packaged binary."""
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile


def check(binary, root):
    home = root / "data"
    env = dict(os.environ, BASTION_GPUI_HOME=str(home))
    binary = Path(binary).resolve()

    def run(arg, check=True):
        return subprocess.run([binary, arg], env=env, capture_output=True, text=True,
                              timeout=20, check=check)

    try:
        assert run("--mcp", check=False).returncode != 0
        assert not (home / "service.json").exists()
        url = json.loads(run("--ensure").stdout)["url"]
        settings = json.loads((home / "mcp-http.json").read_bytes())
        port = settings["port"]
        assert url == f"http://127.0.0.1:{port}"
        headers = {"Authorization": "Bearer " + settings["token"],
                   "Accept": "application/json, text/event-stream", "Content-Type": "application/json"}

        def request(data=None, extra=None, method="POST", path="/mcp"):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            try:
                body = json.dumps(data).encode() if not isinstance(data, bytes) else data
                conn.request(method, path, body=body if method == "POST" else None,
                             headers={**headers, **(extra or {})})
                response = conn.getresponse()
                return response.status, response.read()
            finally:
                conn.close()

        def frame(method, params=None):
            return {"jsonrpc": "2.0", "id": "abc", "method": method, "params": params or {}}

        init = frame("initialize", {"protocolVersion": "2025-11-25"})
        assert request(init, {"Authorization": ""})[0] == 401
        assert request(init, {"Authorization": "Bearer wrong"})[0] == 401
        assert request(init, {"Origin": "https://other.invalid"})[0] == 403
        assert request(init, {"Host": "other.invalid"})[0] == 403
        assert request(init, {"MCP-Protocol-Version": "invalid"})[0] == 400
        assert request(init, {"Content-Type": "text/plain"})[0] == 415
        status, body = request(init)
        assert status == 200 and json.loads(body)["result"]["protocolVersion"] == "2025-11-25"
        assert request(method="GET")[0] == 405
        assert request(method="DELETE")[0] == 405
        assert request({"jsonrpc": "2.0", "method": "notifications/initialized"}) == (202, b"")
        assert json.loads(request(b"bad")[1])["error"]["code"] == -32700
        assert request([])[0] == 400
        assert json.loads(request(frame("unknown"))[1])["error"]["code"] == -32601
        tools = json.loads(request(frame("tools/list"))[1])["result"]["tools"]
        assert len(tools) == 17 and {"ssh_output","ssh_file_list","ssh_file_write","ssh_file_upload","ssh_file_poll"} <= {t["name"] for t in tools}
        for name, args in [("ssh_connect", {"profile_id": "fixture"}),
                           ("ssh_execute", {"session_id":"fixture", "command":"pwd"}),
                           ("ssh_file_read", {"session_id":"fixture", "path":"/example"})]:
            blocked = frame("tools/call", {"name": name, "arguments": args})
            denied = json.loads(request(blocked)[1])["result"]
            assert denied["isError"] and denied["structuredContent"]["guidance"]["code"] == "window_required"
        assert request({"window_id":"spoof","open":True}, path="/api/window")[0] == 403
        query = frame("tools/call", {"name": "ssh_list_sessions"})
        value = json.loads(request(query)[1])
        assert json.loads(value["result"]["content"][0]["text"]) == {"sessions": []}
        web = json.loads((home / "service.json").read_bytes())
        origin = {"Origin": url, "X-Terminal-Token": web["token"]}
        assert request(query, {"Authorization": "Bearer " + web["token"]})[0] == 401
        assert request({}, path="/api/desktop-info")[0] == 403
        status, body = request({}, origin, path="/api/desktop-info")
        assert status == 200 and settings["token"].encode() not in body
        assert json.loads(body)["pi_config"]["mcpServers"]["baoleiji-pty"]["url"] == url + "/mcp"

        run("--stop")
        moved = root / "relocated" / binary.name
        moved.parent.mkdir()
        shutil.copy2(binary, moved)
        binary = moved
        # An occupied port must never silently send clients to a different URL.
        with socket.socket() as occupied:
            if os.name != "nt":
                occupied.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            occupied.bind(("127.0.0.1", port))
            occupied.listen(1)
            assert run("--ensure", check=False).returncode != 0
            assert not (home / "service.json").exists()
        assert json.loads(run("--ensure").stdout)["url"] == url
        assert json.loads((home / "mcp-http.json").read_bytes()) == settings
        assert request(query)[0] == 200
    finally:
        run("--stop")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        check(sys.argv[1], Path(directory))
    print("PASS HTTP MCP auth, protocol, tool calls, port collision and app relocation")
