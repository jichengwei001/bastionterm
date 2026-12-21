"""Host directory integration checks. All SSH connections go to local test fixtures."""
import csv
import io
import json
import os
import socket
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError

import loopback


class HostDirectory(unittest.TestCase):
    def setUp(self):
        # Isolate both the application and the SSH client's system known_hosts.
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        env = patch.dict(os.environ, {"HOME": home.name})
        env.start()
        self.addCleanup(env.stop)
        self.fixture = loopback.NativeParity()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.action = self.fixture.action
        self.tool = self.fixture.tool

    def test_metadata_and_legacy_clients(self):
        p = self.fixture.profile(0)
        directory = self.fixture.dir
        secrets = (directory / "credentials.json").read_bytes()
        self.assertEqual((p["group"], p["notes"], p["favorite"], p["last_used"]), ("", "", False, 0))
        new = dict(p, group=" 研发 / 测试 / 华东 ", notes="仅在本机查看", favorite=True,
                   password="", remember_password=True, last_used=300)
        self.action("profile-save", **new)
        old = {k: p[k] for k in ("id", "host", "port", "user", "name")}
        updated = self.action("profile-save", **old, remember_password=True)
        self.assertEqual(updated["group"], "研发/测试/华东")
        self.assertEqual(updated["notes"], "仅在本机查看")
        self.assertEqual(updated["last_used"], 0)
        self.assertTrue(updated["favorite"])
        updated = self.action("profile-favorite", id=p["id"], favorite=False)
        self.assertFalse(updated["favorite"])
        self.assertEqual((directory / "credentials.json").read_bytes(), secrets)
        report = self.tool("ssh_list_profiles")["profiles"][0]
        self.assertTrue({"group", "notes", "favorite", "last_used", "password"}.isdisjoint(report))
        for group in ["开发//生产", "/test", "team/../qa", "a/" * 12 + "a"]:
            with self.assertRaises(HTTPError):
                self.action("profile-save", **dict(new, group=group))
        old = self.action("profiles")["profiles"][0]
        for key in ("group", "notes", "favorite", "last_used", "has_password"):
            old.pop(key)
        (directory / "profiles.json").write_text(json.dumps({"profiles": [old], "default_id": old["id"]}))
        migrated = self.action("profiles")["profiles"][0]
        self.assertEqual(migrated["group"], "")
        self.assertTrue(migrated["has_password"])

    def test_safe_round_trip_and_duplicates(self):
        p = self.action("profile-save", name="=1+2", host="127.0.0.1", port=self.fixture.servers[0].port,
                        user="fixture", group="研发/测试", notes='@张三, "重点"', favorite=True,
                        password="fixture-secret", remember_password=True, key_path="~/private/test-key")
        portable = {key:p[key] for key in ("name", "user", "host", "port", "favorite", "group", "notes")}
        for fmt in ("csv", "json"):
            with self.subTest(fmt=fmt):
                data = self.action("profiles-export", format=fmt)
                self.assertEqual(data["count"], 1)
                content = data["content"]
                for private in ("fixture-secret", "test-key", "password", "key_path", "last_used", p["id"]):
                    self.assertNotIn(private, content)
                if fmt == "csv":
                    item = next(csv.DictReader(io.StringIO(content.removeprefix("\ufeff"))))
                    self.assertEqual(item["name"], "'=1+2")
                    self.assertEqual(item["notes"], "'" + p["notes"])
                else:
                    self.assertEqual(json.loads(content), [portable])
                duplicate = self.action("profiles-import", format=fmt, content=content)
                self.assertEqual((duplicate["imported"], duplicate["skipped"]), (0, 1))
                self.assertEqual(duplicate["profiles"][0]["id"], p["id"])
                self.action("profile-delete", id=p["id"])
                p = self.action("profiles-import", format=fmt, content=content)["profiles"][0]
                self.assertFalse(p["has_password"])
                self.assertNotIn("key_path", p)
                self.assertEqual({k:p[k] for k in portable}, portable)

    def test_import_allowlist_and_atomicity(self):
        untrusted = dict(host="::1", user="fixture", id="forged", password="never-save",
                         remember_password=True, favorite=True, last_used=1234,
                         key_path="~/arbitrary", name="导入", group="机房/机柜")
        data = json.dumps({"profiles":[untrusted, untrusted]})
        result = self.action("profiles-import", format="json", content=data)
        self.assertEqual((result["imported"], result["skipped"]), (1, 1))
        saved = result["profiles"][0]
        self.assertNotEqual(saved["id"], "forged")
        self.assertFalse(saved["has_password"])
        self.assertNotIn("key_path", saved)
        self.assertEqual(saved["last_used"], 0)
        self.assertEqual(self.tool("ssh_list_sessions")["sessions"], [])
        for fmt, content in [
            ("json", json.dumps([dict(untrusted, name="新增"), dict(untrusted, port=0)])),
            ("csv", 'host,user\n127.0.0.1,user\n"unclosed'),
            ("csv", "host,user,user\n127.0.0.1,user,user"),
            ("csv", "host,user,port\n127.0.0.1,user"),
            ("csv", 'host,user\n"127.0.0.1"bad,user'),
            ("csv", "host,user\n" + "127.0.0.1,user\n" * 5001),
        ]:
            with self.assertRaises(HTTPError):
                self.action("profiles-import", format=fmt, content=content)
        self.assertEqual(self.action("profiles")["profiles"], [saved])
        valid = 'host,user,notes,password\r\n127.0.0.1,alice,"A, B\n""C""",never-save\r\n'
        result = self.action("profiles-import", format="csv", content=valid)
        self.assertEqual(result["profiles"][1]["notes"], 'A, B "C"')
        self.assertNotIn("never-save", (self.fixture.dir / "profiles.json").read_text())
        self.assertFalse((self.fixture.dir / "credentials.json").exists())

    def test_probe_and_recency_leave_shell_intact(self):
        p = self.fixture.profile(0)
        with self.assertRaises(HTTPError):
            self.action("profile-test", **dict(p, profile_id=p["id"], port=self.fixture.servers[1].port))
        self.assertEqual(sum(server.password_attempts for server in self.fixture.servers), 0)
        failed = self.action("profile-test", profile_id=p["id"], password="bad")
        self.assertFalse(failed["ok"])
        self.assertIn("认证", failed["message"])
        self.assertNotIn("bad", failed["message"])
        success = self.action("profile-test", profile_id=p["id"])
        self.assertTrue(success["ok"], success)
        for key in ("network_ms", "ssh_ms", "auth_ms", "total_ms"):
            self.assertGreaterEqual(success[key], 0)
        self.assertEqual(self.tool("ssh_list_sessions")["sessions"], [])
        self.assertEqual(self.action("profiles")["profiles"][0]["last_used"], 0)
        with socket.socket() as closed:
            closed.bind(("127.0.0.1", 0))
            fail = self.action("profile-test", host="127.0.0.1", port=closed.getsockname()[1], user="fixture")
            self.assertFalse(fail["ok"])
            self.assertIn("网络", fail["message"])
        session = self.tool("ssh_connect", profile_id=p["id"])
        sid = session["session_id"]
        recent = self.action("profiles")["profiles"][0]["last_used"]
        self.assertGreater(recent, 0)
        self.action("takeover", session_id=sid)
        self.assertTrue(self.action("profile-test", profile_id=p["id"])["ok"])
        actual = self.tool("ssh_status", session_id=sid)
        self.assertEqual(actual["connection_id"], session["connection_id"])
        self.assertEqual(actual["owner"], "human")
        self.assertEqual(self.action("profiles")["profiles"][0]["last_used"], recent)
        self.action("release", session_id=sid)
        outcome = self.tool("ssh_execute", session_id=sid, command="printf intact")
        self.assertIn("intact", outcome["output"])
        edited = self.action("profile-save", **dict(p, port=self.fixture.servers[1].port))
        self.assertEqual(edited["last_used"], 0)

    def test_probe_uses_temporary_key_and_keyboard_interactive(self):
        import paramiko

        key_server, interactive_server = self.fixture.servers
        key_server.authorized_key = paramiko.RSAKey.generate(2048)
        key_path = self.fixture.dir / "temporary key"
        key_server.authorized_key.write_private_key_file(str(key_path))
        interactive_server.interactive = True
        target = dict(host="127.0.0.1", user="fixture")
        result = self.action("profile-test", **target, port=key_server.port, key_path=str(key_path))
        self.assertTrue(result["ok"], result)
        self.assertEqual(key_server.password_attempts, 0)
        result = self.action("profile-test", **target, port=interactive_server.port,
                             password=interactive_server.password)
        self.assertTrue(result["ok"], result)
        self.assertEqual(self.action("profiles")["profiles"], [])
        self.assertFalse((self.fixture.dir / "credentials.json").exists())
        self.assertEqual(self.tool("ssh_list_sessions")["sessions"], [])

    @unittest.skipUnless(os.getenv("BASTION_HOST_BROWSER"), "Set BASTION_HOST_BROWSER=chrome or chromium with Python Playwright")
    def test_browser_directory(self):
        from playwright.sync_api import sync_playwright, expect

        p = self.fixture.profile(0, "研发应用")
        self.action("profile-save", **dict(p, group="研发/测试", notes="华东节点", remember_password=True))
        self.fixture.profile(1, "网关")
        with sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True, channel=os.environ["BASTION_HOST_BROWSER"])
            try:
                page = browser.new_page(viewport={"width": 1100, "height": 800})
                errors = []
                page.on("pageerror", lambda e: errors.append(str(e)))
                # The app deliberately keeps an EventSource request open.
                page.goto(self.fixture.url, wait_until="load")
                expect(page.locator("#connection-settings")).to_be_enabled()
                panel = page.locator("#hosts-panel")
                page.locator("#hosts-toggle").click()
                expect(panel).to_be_visible()
                expect(panel.locator(".host-branch")).to_have_count(2)
                expect(panel.locator(".host-open")).to_have_count(2)
                panel.locator(".host-branch").first.click()
                expect(panel.locator(".host-open")).to_have_count(1)
                search = panel.locator("#hosts-search")
                for query in ["研发应用", str(p["port"]), "华东"]:
                    search.fill(query)
                    expect(panel.locator(".host-open")).to_have_count(1)
                    expect(panel.locator(".host-open")).to_contain_text(p["name"])
                panel.locator(".host-favorite").click()
                expect(panel.locator(".host-favorite")).to_have_attribute("aria-pressed", "true")
                search.clear()
                panel.locator('[data-filter="favorite"]').click()
                expect(panel.locator(".host-open")).to_contain_text(p["name"])
                panel.locator(".host-edit").click()
                expect(page.locator('#login input[name="group"]')).to_have_value("研发/测试")
                expect(page.locator('#login input[name="favorite"]')).to_be_checked()
                page.locator("#test-profile").click()
                expect(page.locator(".host-probe-note")).to_contain_text("认证成功", timeout=25000)
                self.assertEqual(self.tool("ssh_list_sessions")["sessions"], [])
                page.locator('#login input[name="notes"]').fill("更新备注")
                page.locator("#save-profile").click()
                expect(page.locator("#login-error")).to_contain_text("已保存")
                page.locator("#close-settings").click()
                search.fill("更新备注")
                expect(panel.locator(".host-open")).to_have_count(1)
                panel.locator(".host-open").click()
                expect(page.locator(".session-tab")).to_have_count(1, timeout=20000)
                search.clear()
                panel.locator('[data-filter="recent"]').click()
                expect(panel.locator(".host-open")).to_contain_text(p["name"])
                with page.expect_download() as download:
                    panel.get_by_text("导出 JSON", exact=True).click()
                exported = download.value.path().read_text()
                self.assertNotIn("fixture-secret", exported)
                self.assertEqual(len(json.loads(exported)), 2)
                panel.locator('input[type="file"]').set_input_files({
                    "name": "test.csv", "mimeType": "text/csv",
                    "buffer": b"name,host,user\nimported,127.0.0.1,other",
                })
                expect(panel.locator(".host-status")).to_contain_text("已导入 1")
                self.assertEqual(errors, [])
            finally:
                browser.close()


if __name__ == "__main__":
    unittest.main(verbosity=2)
