"""Exercise file permissions, paging, actions and editing over isolated SSH PTYs.

BASTION_TEST_EXE points to the built executable, as in checks/loopback.py.
The fixture runs in a temporary user data directory. It never touches
the normal desktop's sessions or configured servers.
"""
import base64
import hashlib
import json
import os
import shlex
import shutil
import stat
import time
import unittest
from urllib.error import HTTPError

import loopback


class FilePanel(unittest.TestCase):
    # Share the isolated fixture and authenticated HTTP transport without
    # inheriting tests unrelated to this suite.
    setUp = loopback.NativeParity.setUp
    start = loopback.NativeParity.start
    stop = loopback.NativeParity.stop
    rpc = loopback.NativeParity.rpc
    action = loopback.NativeParity.action
    tool = loopback.NativeParity.tool
    profile = loopback.NativeParity.profile

    def connect_fixture(self, manual=False):
        self.root = self.dir.resolve() / "文件 'a' $ test"
        self.root.mkdir()
        tools = self.dir / 'remote-bin'
        tools.mkdir()
        # Prove the remote side only needs Bash and common system commands.
        for name in ('bash', 'env', 'stty', 'base64', 'mktemp', 'mkdir', 'rm',
                     'rmdir', 'ln', 'cat', 'dd', 'wc', 'sha256sum', 'shasum',
                     'cp', 'mv', 'stat', 'find', 'sleep'):
            path = shutil.which(name)
            if path:
                (tools / name).symlink_to(path)
        self.servers[0].shell_path = str(tools)
        status = self.tool("ssh_connect", profile_id=self.profile(0)["id"])
        self.target = {k: status[k] for k in ('session_id', 'connection_id')}
        self.sid = status['session_id']
        self.assertEqual(self.tool('ssh_execute', session_id=self.sid,
                         command="! command -v python3 && cd " + shlex.quote(str(self.root)))['exit_code'], 0)
        if manual:
            self.action('takeover', session_id=self.sid)
        for _ in range(120):
            snap = self.action('snapshot', session_id=self.sid)
            if snap.get("cwd") == str(self.root) and (not manual or snap["manual_file_ready"]):
                break
            time.sleep(.04)
        else:
            self.fail('directory tracking or manual shell not ready')

    def remote(self, op, path=None, **extra):
        if path is not None:
            extra["path"] = str(path)
        return self.action('file-' + op, **self.target, **extra)

    def refused(self, op, path, **extra):
        with self.assertRaises(HTTPError) as cm:
            self.remote(op, path, **extra)
        self.assertEqual(cm.exception.code, 400)
        return json.load(cm.exception)['error']

    def test_listing_search_and_mutations(self):
        self.connect_fixture()
        directory = self.root / 'deep' / "a b"
        self.remote('mkdir', directory, parents=True)
        self.remote('mkdir', directory, parents=True)
        self.refused('mkdir', directory)
        name = '$(echo nope)\n带空格 *[x] "quoted"\n'
        original = directory / name
        self.remote('create', original)
        original.write_bytes(b'data')
        original.chmod(0o640)
        self.refused('create', original)
        self.assertEqual(original.read_bytes(), b'data')
        (directory / "a link").symlink_to(original)
        (directory / "loop").symlink_to(self.root)
        entries = {e['name']: e for e in self.remote('list', directory)['entries']}
        self.assertEqual(entries[name]['mode'], '-rw-r-----')
        self.assertEqual(entries[name]['size'], 4)
        self.assertEqual(entries[name]['mtime'], int(original.stat().st_mtime))
        self.assertTrue(entries[name]['owner'])
        self.assertFalse(entries[name]['link'])
        self.assertTrue(entries["a link"]['link'])
        self.assertTrue(entries["loop"]['link'])
        for query in ('QUOTED', '*[x]', '空格'):
            result = self.remote('search', self.root, query=query)
            self.assertEqual([e['name'] for e in result['entries']], ['deep/a b/' + name])
        self.refused('search', self.root, query='')
        self.refused('delete', directory)
        self.refused('delete', self.root, recursive=True)
        self.refused('delete', str(directory)+'/..', recursive=True)
        self.refused('copy', directory, destination=str(directory/'nested'))
        second = self.root / '-copy'
        renamed = self.root / '重命名'
        self.remote('copy', original, destination=str(second))
        self.assertEqual(second.read_bytes(), b'data')
        self.refused('copy', original, destination=str(second))
        self.refused('move', original, destination=str(second))
        self.remote('move', second, destination=str(renamed))
        self.assertFalse(second.exists())
        self.assertEqual(renamed.read_bytes(), b'data')
        self.remote('delete', renamed)
        self.remote('copy', directory, destination=str(self.root / 'sibling'))
        self.assertTrue((self.root / 'sibling' / 'loop').is_symlink())
        self.assertEqual((self.root / 'sibling' / name).read_bytes(), b'data')
        self.remote('delete', directory, recursive=True)
        self.assertTrue((self.root / 'sibling' / name).exists())
        self.assertEqual(self.tool('ssh_execute', session_id=self.sid,
                                   command='printf %s "$PWD"')['output'], str(self.root))

    def test_pages_and_cwd(self):
        self.connect_fixture()
        for i in range(2062):
            (self.root / f'item-{i:04}').touch()
        first = self.remote('list', self.root)
        self.assertTrue(first['limited'])
        self.assertEqual(first['next_offset'], 2048)
        second = self.remote('list', self.root, offset=first['next_offset'])
        self.assertFalse(second['limited'])
        self.assertIsNone(second['next_offset'])
        names = {e['name'] for e in first['entries'] + second['entries']}
        self.assertEqual(names, {p.name for p in self.root.iterdir()})
        search = self.remote('search', self.root, query='item', offset=2048)
        self.assertEqual(len(search['entries']), 14)
        self.assertEqual(self.remote('list', follow=True), first)

    def test_text_versions_and_recovery(self):
        self.connect_fixture(manual=True)
        path = self.root / "配置 'x'.yml"
        text = 'mapping:\r\n  name: "Hello"\r\n'
        path.write_bytes(text.encode())
        path.chmod(0o640)
        opened = self.remote('open', path)
        self.assertEqual(opened['text'], text)
        self.assertEqual(opened['sha256'], hashlib.sha256(text.encode()).hexdigest())
        new = '中文 test \n' * 8100
        saved = self.remote('save', path, text=new, sha256=opened['sha256'])
        self.assertEqual(path.read_bytes(), new.encode())
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o640)
        self.assertEqual(saved['sha256'], hashlib.sha256(new.encode()).hexdigest())
        backup = self.root / saved['backup']
        self.assertEqual(backup.read_bytes(), text.encode())
        self.assertEqual(stat.S_IMODE(backup.parent.stat().st_mode), 0o700)
        self.refused('save', path, text="stale", sha256=opened['sha256'])
        self.refused('restore', path, backup=str(path), sha256=saved['sha256'])
        self.assertEqual(path.read_bytes(), new.encode())
        restored = self.remote('restore', path, backup=saved['backup'], sha256=saved['sha256'])
        self.assertEqual(restored['text'], text)
        self.assertEqual(restored['sha256'], opened['sha256'])
        self.assertEqual(path.read_bytes(), text.encode())
        self.assertEqual((self.root/restored['backup']).read_bytes(), new.encode())
        self.remote('save', path, text='', sha256=restored['sha256'])
        self.assertEqual(path.stat().st_size, 0)
        path.write_bytes(b'bin\x00ary')
        self.refused('open', path)
        path.write_bytes(b'x' * (1024 * 1024 + 1))
        self.refused('open', path)
        self.assertTrue(self.tool("ssh_status", session_id=self.sid)["manual_file_ready"])
        self.assertEqual(self.action("release", session_id=self.sid)["owner"], "agent")

    def test_upload_conflicts(self):
        self.connect_fixture(manual=True)
        path = self.root / 'résumé.txt'
        path.write_bytes(b'old')
        path.chmod(0o640)
        self.refused('upload', path)
        self.assertTrue(self.remote('upload', path, conflict='ask')['conflict'])
        self.assertTrue(self.remote('upload', path, conflict='skip')['skipped'])
        self.assertEqual(path.read_bytes(), b'old')
        self.refused('upload', self.root, conflict='overwrite')
        (self.root / 'symlink').symlink_to(path)
        self.refused('upload', self.root / 'symlink', conflict='overwrite')
        data = os.urandom(4000)
        encoded = base64.b64encode(data).decode()
        for policy, finish in [('rename', 'finish'), ('overwrite', 'abort'), ('overwrite', 'finish')]:
            begin = self.remote('upload', path, conflict=policy)
            self.remote('write', id=begin['id'], data=encoded)
            self.assertEqual(path.read_bytes(), b'old')
            self.remote(finish, id=begin['id'])
            if policy == 'rename':
                self.assertEqual(begin['path'], str(self.root / "résumé (1).txt"))
                self.assertEqual((self.root / "résumé (1).txt").read_bytes(), data)
            if finish == 'abort':
                self.assertEqual(path.read_bytes(), b'old')
        self.assertEqual(path.read_bytes(), data)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o640)
        download = self.remote('download', path)
        self.assertEqual(download['size'], len(data))
        self.remote('abort', id=download['id'])
        self.assertEqual(list(self.root.glob('.bastionterm-*')), [])
        self.assertEqual(self.action("release",session_id=self.sid)["owner"], "agent")


if __name__ == "__main__":
    unittest.main(verbosity=2)
