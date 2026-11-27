"""Small, temporary-root SFTP subsystem for the loopback SSH fixture."""
import os
from pathlib import Path
import paramiko


class TestSftp(paramiko.SFTPServerInterface):
    def __init__(self, server, root):
        super().__init__(server)
        self.root = Path(root).resolve()

    def local(self, path):
        result = (self.root / path.lstrip("/")).resolve()
        result.relative_to(self.root)
        return result

    def stat(self, path):
        try:
            return paramiko.SFTPAttributes.from_stat(self.local(path).stat())
        except OSError as error:
            return paramiko.SFTPServer.convert_errno(error.errno)

    lstat = stat

    def list_folder(self, path):
        return [paramiko.SFTPAttributes.from_stat(p.stat(), p.name) for p in self.local(path).iterdir()]

    def open(self, path, flags, attr):
        try:
            fd = os.open(self.local(path), flags, 0o600)
            handle = paramiko.SFTPHandle(flags)
            stream = os.fdopen(fd, "wb" if flags & os.O_WRONLY else "rb")
            handle.readfile = handle.writefile = stream
            return handle
        except OSError as error:
            return paramiko.SFTPServer.convert_errno(error.errno)

    def rename(self, old, new):
        if self.local(new).exists():
            return paramiko.SFTP_FAILURE
        self.local(old).rename(self.local(new))
        return paramiko.SFTP_OK

    def remove(self, path):
        self.local(path).unlink()
        return paramiko.SFTP_OK
