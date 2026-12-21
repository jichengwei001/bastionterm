"""Workspace UI on an isolated Chrome profile with the real local MCP and PTY.

Set BASTION_HOST_BROWSER=chrome and BASTION_TEST_EXE to the built executable.
The only authenticated window during each test is its Playwright page.
"""
import os
import sys
import unittest

import files_phase1


@unittest.skipUnless(os.environ.get("BASTION_HOST_BROWSER"), "Optional browser regression")
class WorkspaceWindow(unittest.TestCase):
    def setUp(self):
        from playwright.sync_api import sync_playwright

        self.t = files_phase1.FilePanel()
        self.addCleanup(self.t.doCleanups)
        self.t.setUp()
        self.t.connect_fixture()
        self.t.window_stop.set()
        self.t.window_thread.join(timeout=2)
        self.t.action("window", window_id=self.t.window_id, open=False)

        pw = sync_playwright().start()
        self.addCleanup(pw.stop)
        browser = pw.chromium.launch(channel=os.environ["BASTION_HOST_BROWSER"])
        self.addCleanup(browser.close)
        self.page = browser.new_page(viewport={"width": 1280, "height": 800})
        self.page.set_default_timeout(8000)
        errors = []
        self.page.on("pageerror", lambda e: errors.append(str(e)))
        self.addCleanup(self.assertEqual, errors, [])
        self.page.goto(self.t.url)
        self.page.wait_for_function("sid => activeSessionId===sid && state.state==='ready'", arg=self.t.sid)
        self.dialog = self.page.locator("#work-dialog")

    def open_section(self, title):
        self.page.click("#work-tools")
        self.dialog.wait_for()
        self.button(title).click()

    def button(self, name):
        return self.dialog.get_by_role("button", name=name, exact=True)

    def takeover(self):
        self.page.click("#takeover")
        self.page.wait_for_function("() => state.owner==='human' && state.manual_file_ready")

    def test_tab_alias_pin_and_mcp_details(self):
        p = self.page
        second = self.t.profile(1, name="Other")
        second_id = self.t.tool("ssh_connect", profile_id=second["id"])["session_id"]
        p.wait_for_function("id=>sessions.some(s=>s.session_id===id && s.state==='ready')", arg=second_id)
        p.get_by_role("tab", name="Other").wait_for()
        tabs = p.locator("#session-tabs .session-tab")
        tabs.last.locator(".tab-name").drag_to(tabs.first.locator(".tab-name"))
        p.wait_for_function("sid=>sessions[0].session_id===sid", arg=second_id)
        self.assertEqual(p.evaluate("activeSessionId"), self.t.sid)
        tabs.first.locator(".tab-name").drag_to(tabs.last.locator(".tab-name"))
        p.wait_for_function("sid=>sessions[0].session_id===sid", arg=self.t.sid)
        p.get_by_role("tab", name="Other").click()
        p.wait_for_function("sid=>activeSessionId===sid && state.state==='ready'", arg=second_id)
        self.open_section("标签")
        self.dialog.get_by_label("短名称").fill("演示节点")
        self.button("保存名称").click()
        self.dialog.wait_for(state="hidden")
        p.get_by_role("tab", name="演示节点").wait_for()
        self.open_section("标签")
        self.button("固定标签").click()
        self.dialog.wait_for(state="hidden")
        p.wait_for_function("sid=>sessions[0].session_id===sid && sessions[0].pinned", arg=second_id)
        self.assertIn("演示节点", p.get_by_role("tab").first.inner_text())
        self.assertEqual(p.evaluate("activeSessionId"), second_id)
        self.assertEqual(self.t.tool("ssh_status", session_id=second_id)["name"], "Other")
        self.open_section("连接与 MCP")
        self.dialog.get_by_text(self.t.url + "/mcp", exact=False).first.wait_for()
        info = self.dialog.inner_text()
        self.assertIn("ssh_connect", info)
        self.assertIn("连接时长", info)
        self.assertIn("最近响应", info)
        self.assertNotIn(self.t.mcp_token, info)
        self.assertNotIn(self.t.token, info)
        self.button("Test").first.click()
        p.wait_for_function("sid=>activeSessionId===sid && state.state==='ready'", arg=self.t.sid)
        p.click("#history-toggle")
        p.reload()
        p.wait_for_function("sid=>activeSessionId===sid && state.state==='ready'", arg=self.t.sid)
        p.locator("#history-panel").wait_for()
        self.assertIn("演示节点", p.get_by_role("tab").first.inner_text())
        self.assertEqual([len(s.transports) for s in self.t.servers], [1, 1])

    def test_queue_change_invalidates_the_open_close_prompt(self):
        p = self.page
        p.click("#pause-agent")
        p.wait_for_function("() => state.paused")
        first = self.t.tool("ssh_execute", session_id=self.t.sid, command="printf first", wait=0)
        p.wait_for_function("() => state.queue_depth===1")
        p.click(".session-tab.active .close-session")
        self.assertIn("1 项等待执行", p.inner_text("#confirm-detail"))
        second = self.t.tool("ssh_execute", session_id=self.t.sid, command="printf second", wait=0)
        p.wait_for_function("() => state.queue_depth===2")
        p.click("#confirm-accept")
        p.locator("#message").filter(has_text="重新确认").wait_for()
        p.click(".session-tab.active .close-session")
        self.assertIn("2 项等待执行", p.inner_text("#confirm-detail"))
        p.click("#confirm-cancel")
        p.click("#pause-agent")
        for job, expected in ((first, "first"), (second, "second")):
            result = self.t.tool("ssh_poll", session_id=self.t.sid, id=job["id"], wait=4)
            self.assertEqual(result["output"], expected)
        self.assertEqual(len(self.t.servers[0].transports), 1)

    def test_parameterized_shortcut_fills_but_never_submits(self):
        p = self.page
        self.takeover()
        marker = self.t.root / "web-shortcut"
        source = "printf %s {{内容}} > web-shortcut"
        literal = "a'b 中文 $(false)"
        self.open_section("快捷命令")
        self.button("新建快捷命令").click()
        self.dialog.get_by_label("项目").fill("演示")
        self.dialog.get_by_label("名称").fill("文本写入")
        self.dialog.get_by_label("命令").fill(source)
        self.button("保存").click()
        self.dialog.get_by_role("button", name="文本写入").click()
        self.dialog.get_by_label("内容").fill(literal)
        self.dialog.locator("pre").filter(has_text="$(false)").wait_for()
        self.button("填入终端").click()
        self.dialog.wait_for(state="hidden")
        p.wait_for_function("() => state.owner==='human' && !state.manual_file_ready")
        self.assertFalse(marker.exists())
        p.click("#terminal")
        p.keyboard.press("Enter")
        p.wait_for_function("() => state.manual_file_ready")
        self.assertEqual(marker.read_text(), literal)
        self.assertEqual(len(self.t.action("history")["jobs"]), 1)
        self.assertEqual(len(self.t.servers[0].transports), 1)

    def test_right_arrow_accepts_only_the_suggested_suffix(self):
        p = self.page
        command = "printf x >> web-complete"
        marker = self.t.root / "web-complete"
        result = self.t.tool("ssh_execute", session_id=self.t.sid, command=command, wait=4)
        self.assertEqual(result["exit_code"], 0)
        self.takeover()
        p.click("#terminal")
        p.keyboard.type("pr")
        ghost = p.locator("#terminal-ghost")
        ghost.wait_for(state="visible")
        self.assertIn(command[2:], ghost.inner_text())
        p.keyboard.press("ArrowRight")
        ghost.wait_for(state="hidden")
        p.wait_for_function("() => !state.suggestion && !state.manual_file_ready")
        self.assertEqual(marker.read_text(), "x")
        p.keyboard.press("Enter")
        p.wait_for_function("() => state.manual_file_ready")
        self.assertEqual(marker.read_text(), "xx")
        self.assertEqual(len(self.t.servers[0].transports), 1)

    def test_terminal_zoom_shortcuts_and_reset(self):
        p = self.page
        self.open_section("字体")
        default = p.evaluate("terminal.options.fontSize")
        self.dialog.get_by_label("字号").fill("16")
        self.dialog.get_by_label("行高").fill("1.5")
        self.dialog.get_by_label("光标").select_option("underline")
        self.button("应用").click()
        self.dialog.wait_for(state="hidden")
        p.reload()
        p.wait_for_function("() => state.state==='ready' && terminal.options.fontSize===16")
        self.assertEqual(p.evaluate("terminal.options.lineHeight"), 1.5)
        self.assertEqual(p.evaluate("terminal.options.cursorStyle"), "underline")
        p.click("#terminal")
        initial = p.evaluate("terminal.options.fontSize")
        modifier = "Meta" if sys.platform == "darwin" else "Control"
        p.keyboard.press(modifier + "+=")
        p.wait_for_function("n=>terminal.options.fontSize===n+1", arg=initial)
        p.keyboard.press(modifier + "+0")
        p.wait_for_function("n=>terminal.options.fontSize===n", arg=default)
        self.assertEqual(len(self.t.action("history")["jobs"]), 1)


if __name__ == "__main__":
    unittest.main()
