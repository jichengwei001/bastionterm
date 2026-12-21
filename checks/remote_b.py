"""B32/39 on an isolated PTY with an allow-listed PATH, without remote Python."""

import gzip
import io
import os
import shutil
import stat
import tarfile
import unittest
import zipfile

import files_phase1


class RemoteFiles(unittest.TestCase):
    def connect_fixture(self, manual=False):
        t = self.t = files_phase1.FilePanel()
        self.addCleanup(t.doCleanups)
        t.setUp()
        t.connect_fixture(manual=manual)
        self.root = t.root
        self.bin = t.dir / "remote-bin"
        for tool in ("chmod", "chown", "tar", "gzip", "zip", "unzip", "head"):
            if path := shutil.which(tool):
                (self.bin / tool).symlink_to(path)
        return t

    def test_permissions(self):
        t = self.connect_fixture(manual=True)
        d = self.root / 'folder'
        d.mkdir()
        p = d / ".dot"
        p.write_text("abc")
        p.chmod(0o600)
        outside = self.root / "outside"
        outside.touch(mode=0o600)
        (d / 'link').symlink_to(outside)
        info = t.remote("permissions", p)
        self.assertEqual(info["mode"], "600")
        self.assertTrue(info["owner"] and info["group"])
        self.assertEqual(info["entries"], [str(p)])
        args = dict(mode="750", recursive=True)
        plan = t.remote("permissions", d, **args)
        self.assertEqual(plan["count"], 2)
        self.assertEqual(plan["skipped"], 1)
        self.assertEqual(stat.S_IMODE(p.stat().st_mode), 0o600)
        # The same preview cannot authorize a different change, path or scope.
        token = dict(fingerprint=plan["fingerprint"])
        t.refused("permissions", d, **token, mode="777", recursive=True)
        t.refused("permissions", p, **token, **args)
        (d / "new").touch()
        t.refused("permissions", d, **token, **args)
        plan = t.remote("permissions", d, **args)
        t.remote("permissions", d, fingerprint=plan["fingerprint"], **args)
        for item in (d, d / "new", p):
            self.assertEqual(stat.S_IMODE(item.stat().st_mode), 0o750)
        self.assertEqual(stat.S_IMODE(outside.stat().st_mode), 0o600)
        change = dict(owner=str(p.stat().st_uid), group=str(p.stat().st_gid))
        plan = t.remote("permissions", p, **change)
        t.remote("permissions", p, fingerprint=plan["fingerprint"], **change)
        t.refused("permissions", p, mode="808")
        t.refused("permissions", p, owner="--help")
        t.refused("permissions", p, group="g|bad")
        t.refused("permissions", d / 'link', mode="700")
        os.link(p, d / 'alias')
        t.refused("permissions", d, **args)
        snap = t.action("snapshot", session_id=t.sid)
        self.assertEqual(snap["owner"], "human")
        self.assertEqual(snap["cwd"], str(self.root))
        self.assertEqual(len(t.servers[0].transports), 1)

    def test_archives(self):
        t = self.connect_fixture()
        d = self.root / "目录 with space"
        d.mkdir()
        p = d / ".data"
        p.write_bytes(bytes(range(256)))
        for fmt, source in (("tar", d), ("tgz", d), ("zip", d), ("gz", p)):
            with self.subTest(fmt=fmt):
                if fmt=="zip" and not (self.bin / "zip").exists():
                    self.skipTest("zip not installed")
                packed = self.root / ("packed." + fmt)
                args = dict(operation="pack", destination=str(packed), format=fmt)
                plan = t.remote("archive", source, **args)
                self.assertIn(str(p), plan["entries"])
                self.assertFalse(plan["conflict"])
                self.assertFalse(packed.exists())
                t.refused("archive", source, **dict(args, destination=str(self.root/'other')), fingerprint=plan["fingerprint"])
                t.remote("archive", source, **args, fingerprint=plan["fingerprint"])
                conflict = t.remote("archive", source, **args)
                self.assertTrue(conflict["conflict"])
                t.refused("archive", source, fingerprint=conflict["fingerprint"], **args)
                dest = self.root / ("out-" + fmt)
                args = dict(operation="unpack", destination=str(dest), format=fmt)
                plan = t.remote("archive", packed, **args)
                self.assertFalse(dest.exists())
                self.assertTrue(plan["count"])
                t.remote("archive", packed, fingerprint=plan["fingerprint"], **args)
                result = dest if fmt == "gz" else dest / d.name / p.name
                self.assertEqual(result.read_bytes(),p.read_bytes())
                t.refused("archive", packed, fingerprint=plan["fingerprint"], **args)
        self.assertEqual(len(t.servers[0].transports),1)
        self.assertEqual(t.tool("ssh_execute", session_id=t.sid, command='printf %s "$PWD"')["output"], str(self.root))
        self.assertFalse(list(self.root.glob(".bastionterm-archive-*")))

    def test_unsafe_archives(self):
        t = self.connect_fixture(manual=True)
        dest = self.root / "output"
        args = dict(operation="unpack", destination=str(dest), format="tar")
        archive = self.root / "test.tar"
        for name, member_type in (("../escape",tarfile.REGTYPE), (str(self.root/"escape"),tarfile.REGTYPE),
                                  ("link", tarfile.SYMTYPE), ("hard", tarfile.LNKTYPE), ("pipe", tarfile.FIFOTYPE)):
            with self.subTest(name=name, member_type=member_type):
                with tarfile.open(archive,"w") as bundle:
                    node = tarfile.TarInfo(name)
                    node.type = member_type
                    if member_type in (tarfile.SYMTYPE, tarfile.LNKTYPE):
                        node.linkname = "../escape"
                    node.size = 1 if node.isreg() else 0
                    bundle.addfile(node,io.BytesIO(b"a"))
                t.refused("archive",archive, **args)
        with zipfile.ZipFile(archive,"w") as z:
            z.writestr("../escape","oops")
        t.refused("archive",archive, **dict(args,format="zip"))
        self.assertFalse((self.root/"escape").exists())
        self.assertFalse(dest.exists())
        d = self.root / "source"
        d.mkdir()
        args.update(operation="pack")
        t.refused("archive", d, **dict(args,destination=str(d / "inside")))
        (d / "link").symlink_to(archive)
        t.refused("archive", d, **args)
        (d / "link").unlink()
        dest.symlink_to(d)
        self.assertTrue(t.remote("archive", d, **args)["conflict"])
        dest.unlink()
        (self.bin / "tar").unlink()
        self.assertIn("tar", t.refused("archive", d, **args))
        self.assertFalse(dest.exists())
        self.assertEqual(len(t.servers[0].transports),1)

    @unittest.skipUnless(shutil.which("unzip"), "requires Info-ZIP")
    def test_unzip_without_bsdtar(self):
        t = self.connect_fixture()
        (self.bin / "tar").unlink()
        dest = self.root / "output"
        archive = self.root / "test.zip"
        args = dict(operation="unpack", destination=str(dest), format="zip")
        with zipfile.ZipFile(archive, "w") as z:
            node = zipfile.ZipInfo("link")
            node.create_system = 3
            node.external_attr = (stat.S_IFLNK | 0o777) << 16
            z.writestr(node, "../escape")
        t.refused("archive", archive, **args)
        with zipfile.ZipFile(archive, "w") as z:
            z.writestr("name/child", "first")
            z.writestr("name", "second")
        self.assertIn("冲突", t.refused("archive", archive, **args))
        with zipfile.ZipFile(archive, "w") as z:
            z.writestr("folder/text", "abc")
            z.writestr("other", "xyz")
        plan = t.remote("archive", archive, **args)
        self.assertEqual(plan["count"], 2)
        t.remote("archive", archive, fingerprint=plan["fingerprint"], **args)
        self.assertEqual((dest / "folder/text").read_text(), "abc")
        self.assertEqual((dest / "other").read_text(), "xyz")

    def test_scope_limits(self):
        t = self.connect_fixture()
        dest = self.root / "output"
        archive = self.root / "test.gz"
        args = dict(operation="unpack", destination=str(dest), format="gz")
        with gzip.open(archive, "wb", compresslevel=1) as stream:
            block = bytes(1024 * 1024)
            for _ in range(65):
                stream.write(block)
        self.assertIn("64 MiB", t.refused("archive", archive, **args))
        d = self.root / "many"
        d.mkdir()
        for n in range(512):
            (d / str(n)).touch()
        self.assertIn("512", t.refused("permissions", d, recursive=True))
        self.assertFalse(dest.exists())


if __name__ == "__main__":
    unittest.main()
