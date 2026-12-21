"""Isolated browser regression for file operations over the fixture Bash PTY.

Set BASTION_HOST_BROWSER=chrome (or chromium), BASTION_TEST_EXE to the new
executable, and run with Python Playwright and the loopback test dependencies.
"""
import os
from pathlib import Path
import shlex
import shutil
import unittest
import zipfile

import files_phase1


@unittest.skipUnless(os.environ.get('BASTION_HOST_BROWSER'), 'Optional browser regression')
class BrowserFiles(unittest.TestCase):
    def setUp(self):
        from playwright.sync_api import sync_playwright

        self.fixture = files_phase1.FilePanel()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.fixture.connect_fixture()
        self.root = self.fixture.root
        (self.root / 'example.txt').write_text('hello: true\n')
        (self.root / 'blue' / 'subdir').mkdir(parents=True)
        (self.root / 'blue' / 'test.cfg').write_text('name="hello"')
        (self.root / 'green').mkdir()
        (self.root / 'green' / 'test.cfg').write_text('two')
        pw = sync_playwright().start()
        self.addCleanup(pw.stop)
        browser = pw.chromium.launch(channel=os.environ['BASTION_HOST_BROWSER'])
        self.addCleanup(browser.close)
        self.page = browser.new_page(viewport={'width': 1200, 'height': 760})
        self.page.set_default_timeout(10000)
        errors = []
        self.page.on('pageerror', lambda e: errors.append(str(e)))
        self.addCleanup(self.assertEqual, errors, [])
        # Exercise the fallback with an observable browser download, without
        # requiring a native file-picker or writing to the user's Downloads.
        self.page.add_init_script('window.showSaveFilePicker=undefined')
        # Do not enumerate the test machine's real /, /tmp etc. Only ancestors
        # above the disposable remote root are simulated. Everything inside
        # that root still goes through the encrypted fixture PTY.
        self.listed = []
        def listing(route):
            request = route.request.post_data_json
            path = Path(request['path'])
            self.listed.append(path)
            if path not in self.root.parents:
                return route.continue_()
            if path == self.root.parent.parent:
                return route.fulfill(status=400, json={'error':'测试无权访问'})
            name = self.root.relative_to(path).parts[0]
            route.fulfill(json={'path':str(path), 'limited':False, 'next_offset':None,
                                'entries':[{'name':name,'directory':True}]})
        self.page.route('**/api/file-list',listing)
        self.page.goto(self.fixture.url)
        self.page.wait_for_function("()=>state.state==='ready' && !!state.cwd")
        self.page.click('#files-toggle')
        self.page.click('#files-refresh')
        self.page.wait_for_function("()=>!$('files-list').textContent.includes('读取目录…')")
        self.idle()

    def idle(self):
        self.page.wait_for_function("()=>!$('files-refresh').disabled")

    def row(self, name):
        return self.page.locator('.file-row').filter(has=self.page.get_by_text(name, exact=True))

    def select(self, name):
        self.row(name).locator('input').check()

    def branch(self, name):
        self.row(name).locator('.tree-arrow').click()
        self.idle()

    def command(self, command):
        result = self.fixture.tool('ssh_execute', session_id=self.fixture.sid, command=command)
        self.assertEqual(result['exit_code'], 0)
        return result['output']

    def test_tree(self):
        p = self.page
        self.assertEqual(p.get_attribute('#files-tree','aria-pressed'), 'true')
        self.assertEqual(p.locator('#files-list [aria-current]').get_attribute('data-path'), str(self.root))
        self.assertIn('测试无权访问',p.inner_text('#files-list'))
        self.assertNotIn(self.root / 'blue', self.listed)
        self.branch('blue')
        self.branch('green')
        self.assertEqual(self.row('test.cfg').count(),2)
        self.assertEqual(p.input_value('#files-address'), str(self.root))
        self.branch('blue')
        self.assertEqual(self.row('test.cfg').count(),1)
        self.branch('blue')
        self.assertEqual(self.listed.count(self.root / 'blue'),1)
        p.click('#files-flat')
        self.assertTrue(self.row('blue').locator('small').is_visible())
        self.assertFalse(self.row('test.cfg').count())
        p.click('#files-tree')
        self.assertEqual(self.row('test.cfg').count(),2)
        p.click('#files-collapse')
        self.assertFalse(self.row('blue').count())
        p.click('#files-terminal')
        self.row('blue').wait_for()
        p.click('#files-edit-path')
        p.fill('#files-address','blue/subdir')
        p.press('#files-address','Enter')
        self.idle()
        self.assertEqual(p.input_value('#files-address'),str(self.root / 'blue' / 'subdir'))
        self.assertEqual(self.command('printf %s "$PWD"'),str(self.root))
        self.command('cd ' + shlex.quote(str(self.root / 'green')))
        p.wait_for_function("path=>$('files-address').value===path", arg=str(self.root / 'green'))
        self.assertEqual(self.row('test.cfg').count(),2)

    def test_branch_operations(self):
        p = self.page
        self.branch('blue')
        self.branch('green')
        blue,green = self.row('test.cfg').all()
        green.locator('.file-name').dblclick()
        p.locator('#editor-input').wait_for()
        self.assertEqual(p.input_value('#editor-input'),'two')
        p.click('#editor-close')
        for row in (blue,green):
            row.locator('input').check()
        with p.expect_download() as event:
            p.click('#files-download')
        self.finish()
        with zipfile.ZipFile(event.value.path()) as archive:
            self.assertEqual(archive.read('blue/test.cfg'), b'name="hello"')
            self.assertEqual(archive.read('green/test.cfg'), b'two')
        green.click(button='right')
        p.get_by_role('menuitem',name='重命名').click()
        p.fill('#file-answer','renamed.cfg')
        p.press('#file-answer','Enter')
        self.row('renamed.cfg').wait_for()
        self.assertEqual((self.root / 'green' / 'renamed.cfg').read_text(),'two')
        self.assertEqual((self.root / 'blue' / 'test.cfg').read_text(),'name="hello"')
        self.select('renamed.cfg')
        p.click('#files-delete')
        p.click('#confirm-accept')
        self.row('renamed.cfg').wait_for(state='detached')
        self.assertFalse((self.root / 'green' / 'renamed.cfg').exists())
        self.assertTrue((self.root / 'blue' / 'test.cfg').exists())

    def test_tree_paging(self):
        p = self.page
        for i in range(160):
            (self.root / 'green' / f'file-{i:03}').touch()
        self.branch('green')
        self.assertFalse(self.row('file-159').count())
        p.get_by_role('button',name='显示更多').click()
        self.row('file-159').wait_for()
        self.assertEqual(self.listed.count(self.root / 'green'),1)

    def test_tree_session_switch(self):
        p = self.page
        self.branch('blue')
        other_id = self.fixture.profile(1, name="Other")['id']
        other = self.fixture.tool("ssh_connect", profile_id=other_id)['session_id']
        result = self.fixture.tool('ssh_execute', session_id=other,
                                   command='cd ' + shlex.quote(str(self.root / 'green')))
        self.assertEqual(result['exit_code'],0)
        p.get_by_role('tab',name='Other').click()
        p.wait_for_function("path=>$('files-address').value===path",arg=str(self.root / 'green'))
        self.assertEqual(self.row('test.cfg').count(),1)
        self.assertEqual(self.row('test.cfg').get_attribute('data-path'),str(self.root / 'green' / 'test.cfg'))
        p.get_by_role('tab',name='Test').click()
        p.wait_for_function("path=>$('files-address').value===path",arg=str(self.root))
        self.assertEqual(self.row('test.cfg').count(),1)
        self.assertEqual(self.row('test.cfg').get_attribute('data-path'),str(self.root / 'blue' / 'test.cfg'))
        self.assertEqual(self.listed.count(self.root / 'blue'),1)

    def test_keyboard_tree_navigation(self):
        p = self.page
        blue = self.row('blue').locator('.file-name')
        blue.focus()
        p.keyboard.press('ArrowRight')
        self.row('subdir').wait_for()
        self.idle()
        p.keyboard.press('ArrowRight')
        self.assertEqual(p.evaluate('document.activeElement.textContent'),'subdir')
        p.keyboard.press('ArrowLeft')
        self.assertEqual(p.evaluate('document.activeElement.textContent'),'blue')
        p.keyboard.press('ArrowLeft')
        self.assertFalse(self.row('subdir').count())

    def test_preview_and_output_location(self):
        p = self.page
        for name in ("head", "tail"):
            (self.fixture.dir / "remote-bin" / name).symlink_to(shutil.which(name))
        log = self.root / 'blue' / 'test.cfg'
        log.write_text("first\nerror: 配置\n" + "x" * 72000 + "\n结束")
        self.row('example.txt').locator('.file-name').press("Space")
        p.locator('.preview-content pre').wait_for()
        self.assertIn('hello: true', p.inner_text('.preview-content'))
        p.keyboard.press('Escape')
        p.click('#files-toggle')
        p.evaluate("cwd=>revealRemotePath('../blue/test.cfg',cwd,2)",str(self.root / 'green'))
        self.assertEqual(p.inner_text('.preview-content mark'),'error: 配置')
        self.assertEqual(p.input_value('#files-address'),str(self.root / 'blue'))
        p.get_by_role('button',name='开头',exact=True).click()
        p.wait_for_function("()=>document.querySelector('.preview-content pre').textContent.startsWith('first')")
        p.get_by_role('button',name='下一段').click()
        p.wait_for_function("()=>document.querySelector('.preview-content pre').textContent.endsWith('结束')")
        p.get_by_role('button',name='日志末尾').click()
        p.wait_for_function("()=>document.querySelector('.preview-content pre').textContent.length>50000")
        p.keyboard.press('Escape')
        self.assertEqual(p.locator(".file-row:has(:checked)").get_attribute('data-path'),str(log))
        self.assertEqual(self.command('printf %s "$PWD"'),str(self.root))

    def test_fill_without_return(self):
        p = self.page
        p.evaluate("navigator.clipboard.writeText = async text=>{window.copiedPath = text}")
        self.row("example.txt").click(button="right")
        self.assertEqual(p.get_by_role("menuitem", name="填入路径").count(), 0)
        p.get_by_role("menuitem", name="复制带引号路径").click()
        self.assertEqual(p.evaluate('window.copiedPath'),"'" + str(self.root / 'example.txt').replace("'","'\\''") + "'")
        p.click('#takeover')
        p.wait_for_function("()=>state.manual_file_ready")
        self.row('blue').click(button="right")
        with p.expect_request("**/api/input") as action:
            p.get_by_role('menuitem',name='填入 cd').click()
        command = action.value.post_data_json
        self.assertEqual(command['data'],"cd -- '" + str(self.root / 'blue').replace("'","'\\''") + "'")
        self.assertEqual(command['connection_id'],self.fixture.target['connection_id'])
        self.assertTrue(command['require_idle'])
        p.wait_for_function("()=>!state.manual_file_ready")
        self.assertEqual(p.evaluate('state.cwd'),str(self.root))
        p.keyboard.press('Enter')
        p.wait_for_function("cwd=>state.cwd===cwd",arg=str(self.root / 'blue'))

    def test_click_relative_output_after_cwd_changes(self):
        p = self.page
        for name in ("head", "tail"):
            (self.fixture.dir / "remote-bin" / name).symlink_to(shutil.which(name))
        (self.root / 'blue' / 'test.cfg').write_text('line one\nline two\n')
        self.command(r"printf 'blue/test.cfg:2:3: warning\n'")
        self.command("cd green")
        p.wait_for_function("path=>state.cwd===path",arg=str(self.root / 'green'))
        # Use real pointer activation on a rendered terminal cell, including
        # xterm's link hit testing, after subsequent output has been drawn.
        point = p.wait_for_function("""()=>{
            const buf=terminal.buffer.active,
                  r=document.querySelector('.xterm-screen').getBoundingClientRect();
            for(let i=0; i<terminal.rows; i++) {
                const line=buf.getLine(i+buf.viewportY)?.translateToString(true);
                if(line?.startsWith("blue/test.cfg:2:3: warning"))
                    return [r.left+r.width*2.5/terminal.cols,r.top+r.height*(i+.5)/terminal.rows];
            }
        }""").json_value()
        p.mouse.move(*point)
        p.wait_for_function("()=>!!document.querySelector('.xterm-cursor-pointer')")
        p.mouse.click(*point)
        p.locator('.preview-content mark').wait_for()
        self.assertEqual(p.inner_text('.preview-content mark'),'line two')
        self.assertEqual(p.input_value('#files-address'),str(self.root / 'blue'))

    def test_drop_to_busy_branch(self):
        p = self.page
        job = self.fixture.tool('ssh_execute', session_id=self.fixture.sid,command="sleep 2; printf done", wait=0)
        p.wait_for_function("()=>state.state==='busy'")
        blue = self.row('blue')
        blue.evaluate("""el=>{
          const dt = window.testDrop = new DataTransfer();
          dt.items.add(new File(['ok'],'branch.txt'));
          el.dispatchEvent(new DragEvent('dragover',{bubbles:true,dataTransfer:dt}));
        }""")
        self.assertIn('drop-folder',blue.get_attribute('class'))
        self.assertIn(str(self.root / 'blue'),p.inner_text('.drop-hint'))
        self.assertIn('127.0.0.1',p.inner_text('.drop-hint'))
        blue.evaluate("el=>el.dispatchEvent(new DragEvent('drop',{bubbles:true,dataTransfer:window.testDrop}))")
        p.wait_for_function("()=>$('transfers-list').textContent.includes('等待终端空闲')")
        self.assertFalse((self.root / 'blue' / 'branch.txt').exists())
        self.finish()
        self.assertEqual((self.root / 'blue' / 'branch.txt').read_text(),'ok')
        self.assertFalse((self.root / 'branch.txt').exists())
        self.assertEqual(self.fixture.tool("ssh_poll",session_id=self.fixture.sid,id=job['id'])['output'],'done')

    def test_pending_drop_expires_on_tab_switch(self):
        p = self.page
        self.fixture.tool("ssh_connect",profile_id=self.fixture.profile(1, name="Other")['id'])
        p.click('#pause-agent')
        p.wait_for_function("()=>state.paused")
        self.row('green').evaluate("""el=>{
          const dt = new DataTransfer();
          dt.items.add(new File(['cancel'],'stale.txt'));
          el.dispatchEvent(new DragEvent('dragover',{bubbles:true,dataTransfer:dt}));
          el.dispatchEvent(new DragEvent('drop',{bubbles:true,dataTransfer:dt}));
        }""")
        p.wait_for_function("()=>$('transfers-list').textContent.includes('等待终端空闲')")
        p.get_by_role('tab',name='Other').click()
        p.wait_for_function("()=>$('transfers-list').textContent.includes('连接已切换')")
        p.get_by_role('tab',name='Test').click()
        p.wait_for_function("()=>state.paused")
        p.click('#pause-agent')
        p.wait_for_function("()=>!state.paused")
        self.assertFalse((self.root / 'green' / 'stale.txt').exists())

    def finish(self):
        p = self.page
        p.locator('#transfers-list .transfer-row').first.wait_for()
        p.wait_for_function("()=>$('transfers-badge').hidden")
        self.assertEqual(p.locator('#transfers-list .error').all_text_contents(), [])
        p.click('#transfers-clear')
        p.click('#files-toggle')
        self.idle()

    def test_edit(self):
        p = self.page
        p.click('#files-favorite')
        p.click('#files-bookmarks')
        p.get_by_role('menuitem').first.click()
        self.idle()
        self.row('blue').locator('button').first.dblclick()
        self.row('test.cfg').wait_for()
        p.click('#files-up')
        self.idle()
        self.row('example.txt').locator('button').first.dblclick()
        p.locator('#editor-input').wait_for()
        self.assertGreater(p.locator('#editor-highlight .keyword').count(), 0)
        p.fill('#editor-find', 'hello')
        p.fill('#editor-replacement', 'hey')
        p.click('#editor-all')
        p.click('#editor-compare')
        p.locator('#editor-diff').wait_for()
        self.assertIn('+ hey:', p.inner_text('#editor-diff'))
        p.click('#editor-compare')
        p.click('#editor-save')
        p.wait_for_function("()=>$('editor-status').textContent.includes('已保存')")
        self.assertEqual((self.root / 'example.txt').read_text(), 'hey: true\n')
        p.click('#editor-restore')
        p.click('#confirm-accept')
        p.wait_for_function("()=>$('editor-status').textContent.includes('已恢复')")
        self.assertEqual((self.root / 'example.txt').read_text(), 'hello: true\n')
        p.click('#editor-close')

    def test_upload_download(self):
        p = self.page
        with p.expect_file_chooser() as pick:
            p.click('#files-upload')
        pick.value.set_files([{'name': name, 'mimeType': 'text/plain', 'buffer': b'backup'}
                              for name in ('new.txt', 'example.txt', 'example.txt')])
        p.check('#conflict-batch')
        p.get_by_role('button', name='自动重命名').click()
        self.finish()
        for name in ('new.txt', 'example (1).txt', 'example (2).txt'):
            self.assertEqual((self.root / name).read_bytes(), b'backup')
        self.select('blue')
        self.select('example.txt')
        with p.expect_download() as event:
            p.click('#files-download')
        self.finish()
        with zipfile.ZipFile(event.value.path()) as archive:
            self.assertEqual(archive.read('blue/test.cfg'), b'name="hello"')
            self.assertEqual(archive.read('example.txt'), b'hello: true\n')
            self.assertIn('blue/subdir/', archive.namelist())
        p.click('#takeover')
        p.wait_for_function('()=>state.manual_file_ready')
        with p.expect_file_chooser() as pick:
            p.click('#files-folder')
        pick.value.set_files(self.root / 'blue')
        p.get_by_role('button', name='跳过').click()
        self.finish()
        self.assertEqual(p.evaluate('state.owner'), 'human')
        p.click('#release')
        p.click('#confirm-handoff')
        p.wait_for_function("()=>state.state==='ready'")

    def test_cancel_retry(self):
        p = self.page
        p.evaluate("""()=>{
          const dt=new DataTransfer();
          dt.items.add(new File(['abc'],'drop.txt'));
          $('files-panel').dispatchEvent(new DragEvent('drop',{bubbles:true,dataTransfer:dt}));
        }""")
        self.finish()
        self.assertEqual((self.root / 'drop.txt').read_text(), 'abc')
        with p.expect_file_chooser() as pick:
            p.click('#files-upload')
        data = b'x' * 400000
        pick.value.set_files([{'name': 'cancel.txt', 'mimeType': 'text/plain', 'buffer': data}])
        p.locator('.transfer-row').get_by_role('button', name='取消').click()
        p.wait_for_function("()=>$('transfers-badge').hidden && $('transfers-list').textContent.includes('已取消')")
        self.assertFalse((self.root / 'cancel.txt').exists())
        self.assertIn('重试',p.inner_text('#transfers-list .error'))
        self.idle()
        p.locator('.transfer-row').get_by_role('button', name='重试').click()
        self.finish()
        self.assertEqual((self.root / 'cancel.txt').read_bytes(), data)

    def test_recursive_selection(self):
        p = self.page
        (self.root / 'overlap').mkdir()
        (self.root / 'overlap' / 'overlap').write_text('abc')
        (self.root / 'other').mkdir()
        sibling = self.root / 'other' / 'overlap'
        sibling.write_text('123')
        p.fill('#files-filter', 'overlap')
        p.click('#files-search')
        self.select('overlap')
        self.select('overlap/overlap')
        p.click('#files-delete')
        p.click('#confirm-accept')
        p.wait_for_function("()=>!$('files-list').textContent.includes('overlap/overlap')")
        self.assertEqual(sibling.read_text(), '123')
        self.assertFalse((self.root / 'overlap').exists())
        self.assertFalse(p.locator('#files-status.error').count())


    def test_b_navigation_and_preferences(self):
        p = self.page
        (self.root / '.hidden').write_text('hidden')
        short = self.root / 'a.txt'
        short.write_text('a')
        os.utime(short,(1,1))
        p.click('#files-refresh')
        self.idle()
        self.row('.hidden').wait_for()
        p.click('#files-hidden')
        self.assertEqual(self.row('.hidden').count(),0)
        p.click('#files-flat')
        def order():
            return [n for n in p.locator('.file-name b').all_text_contents() if n in ('a.txt','example.txt')]
        self.assertEqual(order(),['a.txt','example.txt'])
        p.select_option('#files-sort','size')
        self.assertEqual(order(),['example.txt','a.txt'])
        p.click('#files-direction')
        self.assertEqual(order(),['a.txt','example.txt'])
        p.select_option('#files-sort','mtime')
        self.assertEqual(order(),['example.txt','a.txt'])
        self.row('blue').locator('.file-name').dblclick()
        self.idle()
        p.click('#files-back')
        self.idle()
        self.assertEqual(p.input_value('#files-address'),str(self.root))
        p.click('#files-forward')
        self.idle()
        self.assertEqual(p.input_value('#files-address'),str(self.root / 'blue'))
        p.click('#files-recent')
        p.get_by_role('menuitem',name=str(self.root),exact=True).click()
        self.idle()
        self.assertTrue(p.is_disabled('#files-forward'))
        self.row('green').locator('.file-name').dblclick()
        self.idle()
        p.reload()
        p.wait_for_function("()=>state.state==='ready' && !!state.cwd")
        if not p.is_visible('#files-panel'):
            p.click('#files-toggle')
        p.wait_for_function("path=>$('files-address').value===path",arg=str(self.root / 'green'))
        self.assertEqual(p.get_attribute('#files-flat','aria-pressed'),'true')
        self.assertEqual(p.get_attribute('#files-hidden','aria-pressed'),'false')
        self.assertEqual(p.input_value('#files-sort'),'mtime')
        self.assertEqual(self.command('printf %s "$PWD"'),str(self.root))

    def test_b_rename_and_escape(self):
        p = self.page
        self.row('example.txt').locator('.file-name').press('F2')
        self.assertEqual(p.input_value('#file-answer'),'example.txt')
        p.fill('#file-answer','after.txt')
        p.press('#file-answer','Enter')
        self.row('after.txt').wait_for()
        self.idle()
        self.assertEqual((self.root / 'after.txt').read_text(),'hello: true\n')
        p.keyboard.press('Space')
        p.locator('#file-preview').wait_for()
        p.keyboard.press('Escape')
        p.locator('#file-preview').wait_for(state='hidden')
        p.keyboard.press('Escape')
        p.wait_for_function("()=>$('terminal').contains(document.activeElement)")
        p.keyboard.press('F2')
        self.assertFalse(p.is_visible('#file-question'))

    def test_b_preserve_draft(self):
        p = self.page
        source = self.root / 'example.txt'
        self.row('example.txt').locator('.file-name').dblclick()
        p.fill('#editor-input','local draft\n')
        self.assertIn('未保存',' '.join(p.evaluate('window.fileRisks(activeSessionId)')))
        self.assertEqual(p.evaluate("window.fileRisks('unknown')"),[])
        source.write_text('remote changed\n')
        p.click('#editor-save')
        p.locator('#editor-diff').wait_for()
        self.assertIn('- remote changed',p.inner_text('#editor-diff'))
        self.assertIn('+ local draft',p.inner_text('#editor-diff'))
        self.assertEqual(source.read_text(),'remote changed\n')
        p.evaluate("navigator.clipboard.writeText = async text=>{window.testClipboard = text}")
        p.get_by_role('button',name='复制草稿',exact=True).click()
        self.assertEqual(p.evaluate('window.testClipboard'),'local draft\n')
        with p.expect_download() as event:
            p.get_by_role('button',name='另存草稿',exact=True).click()
        self.assertEqual(event.value.path().read_text(),'local draft\n')
        self.assertTrue(event.value.suggested_filename.endswith('.draft'))
        p.click('#editor-compare')
        self.assertTrue(p.is_disabled('#editor-save'))
        self.assertEqual(p.input_value('#editor-input'),'local draft\n')
        p.click('#editor-close')
        p.click('#confirm-accept')
        self.assertEqual(source.read_text(),'remote changed\n')

    def test_b_transfer_result(self):
        p = self.page
        with p.expect_file_chooser() as pick:
            p.click('#files-upload')
        pick.value.set_files({'name':'example.txt','mimeType':'text/plain','buffer':b'second'})
        p.get_by_role('button',name='自动重命名').wait_for()
        self.assertIn('上传 example.txt',' '.join(p.evaluate('window.fileRisks(activeSessionId)')))
        p.get_by_role('button',name='自动重命名').click()
        p.wait_for_function("()=>$('transfers-badge').hidden")
        p.get_by_role('button',name='定位',exact=True).click()
        p.wait_for_function("()=>document.activeElement.textContent==='example (1).txt'")
        self.assertTrue(self.row('example (1).txt').locator('input').is_checked())
        self.assertEqual((self.root/'example (1).txt').read_bytes(),b'second')
        with p.expect_download() as event:
            p.click('#files-download')
        self.assertEqual(event.value.path().read_bytes(),b'second')
        p.get_by_role('button',name='查找下载',exact=True).click()
        self.assertIn('文件夹中显示',p.inner_text('#transfers-list'))

    def enable_tools(self, *tools):
        for name in tools:
            path = shutil.which(name)
            if not path:
                self.skipTest('missing ' + name)
            (self.fixture.dir / 'remote-bin' / name).symlink_to(path)

    def show_plan(self, name, action):
        p = self.page
        self.row(name).locator('.file-name').click(button='right')
        p.get_by_role('menuitem',name=action + '…',exact=True).click()
        p.locator('#file-plan').wait_for()
        p.wait_for_function("()=>!$('file-plan').querySelector('fieldset').disabled")

    def preview_plan(self):
        p = self.page
        p.locator('#file-plan').get_by_role('button',name='预览范围').click()
        p.wait_for_function("()=>!$('file-plan').querySelector('fieldset').disabled")
        self.assertTrue(p.locator('#file-plan ol').is_visible(),p.inner_text('#file-plan'))

    def apply_plan(self):
        p = self.page
        p.click('#file-plan .primary')
        p.wait_for_function("()=>!$('file-plan')?.open || !$('file-plan').querySelector('fieldset').disabled")
        if p.is_visible('#file-plan'):
            self.fail(p.inner_text('#file-plan'))
        self.idle()

    def test_b_permissions(self):
        self.enable_tools('chmod','chown')
        p = self.page
        source = self.root / 'blue' / 'test.cfg'
        source.chmod(0o600)
        self.show_plan('blue','权限与属主')
        self.assertTrue(p.get_attribute('#plan-owner','placeholder'),p.inner_text('#file-plan'))
        self.assertTrue(p.get_attribute('#plan-group','placeholder'))
        p.check('#plan-recursive')
        p.fill('#plan-mode','750')
        self.preview_plan()
        self.assertIn('test.cfg',p.inner_text('#file-plan ol'))
        self.assertEqual(source.stat().st_mode & 0o777,0o600)
        p.fill('#plan-mode','700')
        self.assertTrue(p.is_disabled('#file-plan .primary'))
        self.preview_plan()
        self.apply_plan()
        self.assertEqual(source.stat().st_mode & 0o777,0o700)
        self.assertEqual(self.command('printf %s "$PWD"'),str(self.root))

    def test_b_archives(self):
        self.enable_tools('tar','gzip','head')
        p = self.page
        self.show_plan('blue','压缩')
        p.fill('#plan-destination',str(self.root/'example.txt'))
        self.preview_plan()
        self.assertTrue(p.is_disabled('#file-plan .primary'))
        self.assertIn('已存在',p.inner_text('#file-plan'))
        archive = self.root/'packed.tar.gz'
        p.fill('#plan-destination',str(archive))
        self.preview_plan()
        self.assertIn('test.cfg',p.inner_text('#file-plan ol'))
        self.assertFalse(archive.exists())
        self.apply_plan()
        self.assertTrue(archive.is_file())
        self.show_plan('packed.tar.gz','解压')
        self.preview_plan()
        self.assertIn('test.cfg',p.inner_text('#file-plan ol'))
        self.apply_plan()
        self.assertEqual((self.root/'packed'/'blue'/'test.cfg').read_text(),'name="hello"')
        self.assertEqual(self.command('printf %s "$PWD"'),str(self.root))


    def test_b_agent_history(self):
        p = self.page
        source = 'printf visible-reuse'
        self.command(source)
        other_id = self.fixture.profile(1,name='Other')['id']
        other = self.fixture.tool('ssh_connect',profile_id=other_id)['session_id']
        self.fixture.tool('ssh_execute',session_id=other,command='printf other-reuse')
        p.evaluate("navigator.clipboard.writeText = async text=>{window.testClipboard = text}")
        p.click('#history-toggle')
        p.locator('#jobs .job').filter(has_text=source).get_by_role('button',name='复制命令').click()
        p.wait_for_function("s=>window.testClipboard===s",arg=source)
        p.click('#takeover')
        p.wait_for_function('()=>state.manual_file_ready')
        p.click('#history-search')
        p.fill('#reuse-keyword','-reuse')
        p.locator('#reuse-results .job').filter(has_text=source).wait_for()
        self.assertEqual(p.locator('#reuse-results .job').count(),2)
        p.select_option('#reuse-host',other)
        self.assertEqual(p.locator('#reuse-results .job').count(),1)
        p.locator('#reuse-results .job').get_by_role('button',name='填入').click()
        self.assertIn('原主机',p.inner_text('#reuse-history [role=status]'))
        self.assertFalse(p.is_visible('#reuse-confirm'))
        p.select_option('#reuse-host',self.fixture.sid)
        p.select_option('#reuse-actor',index=1)
        p.fill('#reuse-date','2000-01-01')
        self.assertEqual(p.locator('#reuse-results .job').count(),0)
        p.fill('#reuse-date','')
        p.locator('#reuse-results .job').get_by_role('button',name='填入').click()
        self.assertEqual(p.inner_text('#reuse-confirm pre'),source)
        with p.expect_request("**/api/input") as action:
            p.click('#reuse-confirm .primary')
        command = action.value.post_data_json
        self.assertEqual(command['data'],source)
        self.assertEqual(command['session_id'],self.fixture.sid)
        self.assertEqual(command['connection_id'],self.fixture.target['connection_id'])
        self.assertTrue(command['require_idle'])
        p.wait_for_function("()=>!state.manual_file_ready")

    def test_b_selection_handoff(self):
        p = self.page
        self.command('printf selection-test')
        p.evaluate("navigator.clipboard.writeText = async text=>{window.testClipboard = text}")
        p.evaluate("navigator.clipboard.writeText('unchanged')")
        p.wait_for_function("""()=>{
          const screen=terminal.buffer.active;
          // Select the actual output, not an echoed command after a wide prompt.
          for (let i=screen.length-1;i>=0;--i) {
            if (screen.getLine(i).translateToString().startsWith('selection-test')) {
              terminal.select(0,i,14);
              return true;
            }
          }
          return false;
        }""")
        p.click('#selection-handoff')
        text = p.input_value('#selection-review textarea')
        self.assertIn('127.0.0.1',text)
        self.assertIn(str(self.root),text)
        self.assertIn('selection-test',text)
        self.assertEqual(p.evaluate('window.testClipboard'),'unchanged')
        p.fill('#selection-review textarea','redacted')
        p.click('#selection-review .primary')
        p.wait_for_function("()=>window.testClipboard==='redacted'")


if __name__ == '__main__':
    unittest.main()
