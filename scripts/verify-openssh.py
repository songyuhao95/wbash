"""Verify the Windows OpenSSH integration against an in-process SSH server."""

from __future__ import annotations

import argparse
import hashlib
import getpass
import logging
import os
from pathlib import Path
from pathlib import PurePosixPath
import socket
import subprocess
import sys
import tempfile
import threading
import time

import paramiko


logging.getLogger("paramiko").setLevel(logging.CRITICAL)


class TestServer(paramiko.ServerInterface):
    def __init__(self, expected_key: paramiko.PKey) -> None:
        self.expected_key = expected_key
        self.command: bytes | None = None
        self.pty_requested = False
        self.command_ready = threading.Event()
        self.subsystem: str | None = None
        self.subsystem_ready = threading.Event()

    def check_auth_publickey(self, username: str, key: paramiko.PKey) -> int:
        if key.get_base64() == self.expected_key.get_base64():
            return paramiko.AUTH_SUCCESSFUL
        return paramiko.AUTH_FAILED

    def get_allowed_auths(self, username: str) -> str:
        return "publickey"

    def check_channel_request(self, kind: str, chanid: int) -> int:
        if kind == "session":
            return paramiko.OPEN_SUCCEEDED
        return paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def check_channel_pty_request(
        self,
        channel: paramiko.Channel,
        term: bytes,
        width: int,
        height: int,
        pixelwidth: int,
        pixelheight: int,
        modes: bytes,
    ) -> bool:
        self.pty_requested = True
        return True

    def check_channel_exec_request(self, channel: paramiko.Channel, command: bytes) -> bool:
        self.command = command
        self.command_ready.set()
        return True

    def check_channel_subsystem_request(self, channel: paramiko.Channel, name: str) -> bool:
        if name == "sftp":
            self.subsystem = name
            self.subsystem_ready.set()
        return super().check_channel_subsystem_request(channel, name)


class SftpServer(paramiko.SFTPServerInterface):
    def __init__(self, server: paramiko.ServerInterface, root: Path) -> None:
        super().__init__(server)
        self.root = root.resolve()

    def _path(self, path: str) -> Path | None:
        parts = [part for part in PurePosixPath(path).parts if part not in ("/", ".")]
        if any(part == ".." for part in parts):
            return None
        candidate = (self.root / Path(*parts)).resolve()
        if candidate != self.root and self.root not in candidate.parents:
            return None
        return candidate

    def stat(self, path: str) -> paramiko.SFTPAttributes | int:
        candidate = self._path(path)
        if candidate is None:
            return paramiko.SFTP_PERMISSION_DENIED
        try:
            return paramiko.SFTPAttributes.from_stat(candidate.stat())
        except OSError as error:
            return paramiko.SFTPServer.convert_errno(error.errno)

    def open(
        self,
        path: str,
        flags: int,
        attr: paramiko.SFTPAttributes,
    ) -> paramiko.SFTPHandle | int:
        candidate = self._path(path)
        if candidate is None:
            return paramiko.SFTP_PERMISSION_DENIED
        try:
            if flags & os.O_CREAT:
                candidate.parent.mkdir(parents=True, exist_ok=True)
            if flags & os.O_WRONLY or flags & os.O_RDWR:
                if flags & os.O_APPEND:
                    mode = "a+b"
                elif flags & os.O_TRUNC:
                    mode = "w+b"
                elif candidate.exists():
                    mode = "r+b"
                else:
                    mode = "w+b"
            else:
                mode = "rb"
            handle = SftpHandle(flags)
            file = candidate.open(mode)
            if flags & os.O_WRONLY or flags & os.O_RDWR:
                handle.writefile = file
            if flags & os.O_RDWR or not flags & os.O_WRONLY:
                handle.readfile = file
            return handle
        except OSError as error:
            return paramiko.SFTPServer.convert_errno(error.errno)


class SftpHandle(paramiko.SFTPHandle):
    def chattr(self, attr: paramiko.SFTPAttributes) -> int:
        return paramiko.SFTP_OK


class SftpSubsystem(paramiko.SFTPServer):
    def finish_subsystem(self) -> None:
        try:
            self.sock.send_exit_status(0)
        except (OSError, paramiko.SSHException):
            pass
        super().finish_subsystem()


class SshFixture:
    def __init__(self, expected_key: paramiko.PKey, root: Path) -> None:
        self.expected_key = expected_key
        self.root = root
        self.host_key = paramiko.RSAKey.generate(2048)
        self.socket = socket.socket()
        self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.socket.bind(("127.0.0.1", 0))
        self.socket.listen(8)
        self.socket.settimeout(0.2)
        self.port = self.socket.getsockname()[1]
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self._serve, daemon=True)

    def __enter__(self) -> "SshFixture":
        self.thread.start()
        return self

    def __exit__(self, exception_type, exception, traceback) -> None:
        self.stop.set()
        self.thread.join(timeout=5)
        self.socket.close()

    def _serve(self) -> None:
        while not self.stop.is_set():
            try:
                client, _ = self.socket.accept()
            except socket.timeout:
                continue
            self._serve_client(client)

    def _serve_client(self, client: socket.socket) -> None:
        transport = paramiko.Transport(client)
        server = TestServer(self.expected_key)
        transport.add_server_key(self.host_key)
        transport.set_subsystem_handler("sftp", SftpSubsystem, SftpServer, root=self.root)
        try:
            transport.start_server(server=server)
            channel = transport.accept(5)
            if channel is None:
                return
            deadline = time.monotonic() + 5
            while (
                time.monotonic() < deadline
                and not server.command_ready.is_set()
                and not server.subsystem_ready.is_set()
            ):
                time.sleep(0.01)
            if server.command is not None:
                response = (
                    f"auth=publickey;pty={server.pty_requested};"
                    f"command={server.command.decode('utf-8', 'replace')}\n"
                )
                channel.send(response.encode())
                channel.send_exit_status(0)
            elif server.subsystem == "sftp":
                deadline = time.monotonic() + 30
                while transport.is_active() and time.monotonic() < deadline:
                    time.sleep(0.05)
        except (OSError, paramiko.SSHException):
            pass
        finally:
            transport.close()


def run(command: list[str], environment: dict[str, str]) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(command, capture_output=True, env=environment, check=False)


def require_success(result: subprocess.CompletedProcess[bytes], label: str) -> None:
    if result.returncode != 0:
        raise RuntimeError(
            f"{label} failed with {result.returncode}: "
            f"stdout={result.stdout!r} stderr={result.stderr!r}"
        )


def require_failure(result: subprocess.CompletedProcess[bytes], label: str) -> None:
    if result.returncode == 0:
        raise RuntimeError(f"{label} unexpectedly succeeded: {result.stdout!r}")


def secure_private_key(path: Path) -> None:
    result = subprocess.run(
        [
            "icacls",
            str(path),
            "/inheritance:r",
            "/remove:g",
            "*S-1-3-4",
            "/grant:r",
            f"{getpass.getuser()}:F",
        ],
        capture_output=True,
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"could not secure private key {path}: {result.stdout!r} {result.stderr!r}"
        )


def main() -> int:
    if os.name != "nt":
        raise RuntimeError("verify-openssh.py requires Windows OpenSSH")

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--wbash",
        type=Path,
        default=Path("target/x86_64-pc-windows-msvc/release/wbash.exe"),
    )
    parser.add_argument(
        "--openssh-dir",
        type=Path,
        default=Path(os.environ.get("WBASH_OPENSSH_DIR", ""))
        if os.environ.get("WBASH_OPENSSH_DIR")
        else Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "OpenSSH",
    )
    args = parser.parse_args()
    ssh = args.openssh_dir / "ssh.exe"
    scp = args.openssh_dir / "scp.exe"
    if not args.wbash.is_file() or not ssh.is_file() or not scp.is_file():
        raise RuntimeError(f"missing wbash or OpenSSH clients: {args.wbash}, {ssh}, {scp}")

    environment = dict(os.environ)
    environment["WBASH_OPENSSH_DIR"] = str(args.openssh_dir)
    temporary_directory = os.environ.get("TEMP")
    with tempfile.TemporaryDirectory(prefix="wbash-openssh-", dir=temporary_directory) as name:
        fixture = Path(name)
        client_key = paramiko.RSAKey.generate(2048)
        client_path = fixture / "client.key"
        client_key.write_private_key_file(str(client_path))
        secure_private_key(client_path)
        known_hosts = fixture / "known_hosts"
        wrong_key_path = fixture / "wrong.key"
        wrong_key = paramiko.RSAKey.generate(2048)
        wrong_key.write_private_key_file(str(wrong_key_path))
        secure_private_key(wrong_key_path)

        remote_root = fixture / "remote"
        remote_root.mkdir()
        with SshFixture(client_key, remote_root) as server:
            known_hosts.write_text(
                f"[127.0.0.1]:{server.port} {server.host_key.get_name()} "
                f"{server.host_key.get_base64()}\n",
                encoding="ascii",
            )
            common = [
                "-o",
                "BatchMode=yes",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                f"UserKnownHostsFile={known_hosts}",
                "-i",
                str(client_path),
                "-p",
                str(server.port),
                "test@127.0.0.1",
            ]
            native = run([str(ssh), *common, "native"], environment)
            require_success(native, "native public-key SSH")
            if b"auth=publickey;pty=False;command=native" not in native.stdout:
                raise RuntimeError(f"native SSH response mismatch: {native.stdout!r}")

            tty = run([str(ssh), "-tt", *common, "tty"], environment)
            require_success(tty, "native SSH TTY")
            if b"auth=publickey;pty=True;command=tty" not in tty.stdout:
                raise RuntimeError(f"TTY response mismatch: {tty.stdout!r}")

            wrapped_source = (
                "ssh -o BatchMode=yes -o IdentitiesOnly=yes "
                "-o StrictHostKeyChecking=yes "
                f"-o UserKnownHostsFile='{known_hosts}' -i '{client_path}' "
                f"-p {server.port} test@127.0.0.1 wrapped"
            )
            wrapped = run([str(args.wbash), "-c", wrapped_source], environment)
            require_success(wrapped, "wbash SSH forwarding")
            if b"auth=publickey;pty=False;command=wrapped" not in wrapped.stdout:
                raise RuntimeError(f"wbash SSH response mismatch: {wrapped.stdout!r}")

            source = fixture / "本地-源.bin"
            downloaded = fixture / "下载-目标.bin"
            payload = bytes(range(256)) * 4096 + "wbash\0OpenSSH\n世界".encode("utf-8")
            source.write_bytes(payload)
            scp_common = [
                "-q",
                "-B",
                "-o",
                "BatchMode=yes",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                f"UserKnownHostsFile={known_hosts}",
                "-i",
                str(client_path),
                "-P",
                str(server.port),
            ]
            remote_path = "/远程-目标.bin"
            upload = run(
                [
                    str(scp),
                    *scp_common,
                    str(source),
                    f"test@127.0.0.1:{remote_path}",
                ],
                environment,
            )
            require_success(upload, "native SCP upload")
            if (remote_root / remote_path.lstrip("/")).read_bytes() != payload:
                raise RuntimeError("SCP upload payload mismatch")
            download = run(
                [
                    str(scp),
                    *scp_common,
                    f"test@127.0.0.1:{remote_path}",
                    str(downloaded),
                ],
                environment,
            )
            require_success(download, "native SCP download")
            if downloaded.read_bytes() != payload:
                raise RuntimeError("SCP download payload mismatch")
            digest = hashlib.sha256(payload).hexdigest()
            if hashlib.sha256(downloaded.read_bytes()).hexdigest() != digest:
                raise RuntimeError("SCP download SHA-256 mismatch")

            wrong_key_arguments = common.copy()
            wrong_key_arguments[9] = str(wrong_key_path)
            wrong_key = run([str(ssh), *wrong_key_arguments, "wrong-key"], environment)
            require_failure(wrong_key, "wrong SSH key")

            wrong_hosts = fixture / "wrong_hosts"
            wrong_hosts.write_text(
                f"[127.0.0.1]:{server.port} {server.host_key.get_name()} "
                f"{paramiko.RSAKey.generate(2048).get_base64()}\n",
                encoding="ascii",
            )
            wrong_host_arguments = common.copy()
            wrong_host_arguments[7] = f"UserKnownHostsFile={wrong_hosts}"
            wrong_host = run([str(ssh), *wrong_host_arguments, "wrong-host"], environment)
            require_failure(wrong_host, "wrong known_hosts key")

    print("OpenSSH SSH, SCP, public-key, known_hosts, TTY, and wbash forwarding checks passed")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (RuntimeError, paramiko.SSHException) as error:
        print(f"verify-openssh.py: {error}", file=sys.stderr)
        raise SystemExit(1)
