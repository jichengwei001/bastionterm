"""Exercise the real HTTP window lease, controls and job results in isolation."""
import os
import unittest

import files_phase1


class Window(unittest.TestCase):
    def setUp(self):
        self.t = files_phase1.FilePanel()
        self.addCleanup(self.t.doCleanups)
        self.t.setUp()
        self.t.connect_fixture()
        self.t.window_stop.set()
        self.t.window_thread.join(timeout=2)
        self.t.action('window', window_id=self.t.window_id, open=False)

    def run_tool(self, name, **kw):
        return self.t.tool('ssh_' + name, session_id=self.t.sid, **kw)

    def test_window_required_at_dispatch(self):
        t = self.t
        with self.assertRaisesRegex(ValueError, '终端窗口'):
            self.run_tool('execute', command='touch forbidden')
        t.action('window', window_id='a', open=True)
        t.action('window', window_id='b', open=True)
        t.action('window', window_id='a', open=False)
        work = self.run_tool('execute', command='printf ok', cwd=str(t.root))
        self.assertEqual(work['output'], 'ok')
        self.assertEqual(work['cwd'], str(t.root))
        for cmd, reason in [('not_installed_example', 'missing_tool'),
                             ('echo "Permission denied" >&2; false', 'permission_denied')]:
            self.assertEqual(self.run_tool('execute', command=cmd)['guidance']['code'], reason)
        t.action('pause', **t.target, paused=True)
        queued = self.run_tool('execute', command='touch forbidden', wait=0)
        self.assertEqual(queued['status'], 'queued')
        t.action('window', window_id='b', open=False)
        t.action('pause', **t.target, paused=False)
        self.assertEqual(self.run_tool('poll', id=queued['id'])['status'], 'cancelled')
        self.assertEqual(self.run_tool('output', id=work['id'], tail=1)['lines'][0]['text'], 'ok')
        self.assertFalse((t.root / 'forbidden').exists())

    @unittest.skipUnless(os.environ.get('BASTION_HOST_BROWSER'), 'Optional browser regression')
    def test_web_window_and_handoff(self):
        from playwright.sync_api import sync_playwright
        pw = sync_playwright().start()
        self.addCleanup(pw.stop)
        browser = pw.chromium.launch(channel=os.environ['BASTION_HOST_BROWSER'])
        self.addCleanup(browser.close)
        p = browser.new_page(viewport={'width': 1280, 'height': 800})
        p.set_default_timeout(6000)
        errors = []
        p.on('pageerror', lambda e: errors.append(str(e)))
        p.goto(self.t.url)
        p.wait_for_function("()=>state.state === 'ready'")
        p.click('#pause-agent')
        p.wait_for_function('()=>state.paused')
        active = self.run_tool('execute', command="printf 'Proceed? [y/N] '; read -r v; printf 'ok-%s' \"$v\"", wait=0)
        next_job = self.run_tool('execute', command='printf second', wait=0)
        self.assertEqual(active['status'], 'queued')
        p.wait_for_function('()=>state.queue_depth===2')
        p.click('#pause-agent')
        p.wait_for_function("()=>state.waiting_for==='confirmation'")
        p.click('#takeover')
        p.wait_for_function("()=>state.owner==='human' && state.state==='manual'")
        self.assertTrue(p.is_disabled('#release'))
        p.click('#terminal')
        p.keyboard.type('y')
        p.keyboard.press('Enter')
        p.wait_for_function("()=>state.can_release")
        self.assertIn('ok-y',self.run_tool('poll',id=active['id'])['output'])
        self.assertEqual(self.run_tool('poll',id=next_job['id'])['status'], 'queued')
        p.click('#release')
        p.fill('#handoff-note', '已确认')
        p.click('#confirm-handoff')
        p.wait_for_function("()=>state.owner==='agent' && state.queue_depth===0 && state.state==='ready'")
        self.assertEqual(self.run_tool('poll', id=next_job['id'])['handoff']['note'], '已确认')
        p.click('#history-toggle')
        p.locator('.job').first.locator('code').click()
        p.wait_for_function("()=>terminal.getSelection().includes('second')")
        changed = self.run_tool('file_write',path=str(self.t.root / 'trial'),text='new content')
        self.assertEqual(changed['status'], 'completed')
        p.click('#show-tasks')
        p.locator('#task-body button').first.click()
        self.assertIn('new content',p.inner_text('#task-body pre'))
        self.assertEqual(errors,[])
        self.assertEqual(len(self.t.servers[0].transports),1)


if __name__ == '__main__':
    unittest.main()
