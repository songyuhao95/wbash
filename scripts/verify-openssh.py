"""Verify the Windows OpenSSH integration against an in-process SSH server."""

from __future__ import annotations

import argparse
import getpass
import logging
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading

import paramiko


logging.getLogger("paramiko").setLevel(logging.CRITICAL)


class TestServer(paramiko.ServerInterface):
    def __init__(self, expected_key: paramiko.PKey) -> None:
        self.expected_key = expected_key
        self.command: bytes | None = None
        self.pty_requested = False
        self.command_ready = threading.Event()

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


class SshFixture:
    def __init__(self, expected_key: paramiko.PKey) -> None:
        self.expected_key = expected_key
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
        try:
            transport.start_server(server=server)
            channel = transport.accept(5)
            if channel is None:
                return
            server.command_ready.wait(5)
            if server.command is not None:
                response = (
                    f"auth=publickey;pty={server.pty_requested};"
                    f"command={server.command.decode('utf-8', 'replace')}\n"
                )
                channel.send(response.encode())
                channel.send_exit_status(0)
            channel.close()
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
    if not args.wbash.is_file() or not ssh.is_file():
        raise RuntimeError(f"missing wbash or OpenSSH client: {args.wbash}, {ssh}")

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

        with SshFixture(client_key) as server:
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

    print("OpenSSH public-key, known_hosts, TTY, and wbash forwarding checks passed")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (RuntimeError, paramiko.SSHException) as error:
        print(f"verify-openssh.py: {error}", file=sys.stderr)
        raise SystemExit(1)
