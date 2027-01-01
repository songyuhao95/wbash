import argparse
import bz2
import gzip
import hashlib
import io
import lzma
import os
from pathlib import Path
import shlex
import subprocess
import tarfile
import tempfile
import zipfile


CASES = {
    "cat": (["rows"], b""),
    "head": (["-n", "1", "rows"], b""),
    "tail": (["-n", "1", "rows"], b""),
    "grep": (["-En", "^ok", "rows"], b""),
    "sed": (["-i.bak", "s/ok/new/g", "rows"], b""),
    "awk": (["-F", ",", '$1 == "ok" {sum += $2} END {print sum}', "rows"], b""),
    "echo": (["-n", r"a\tb"], b""),
    "printf": (["%s:%03d\\n", "seven", "7"], b""),
    "cut": (["-d", ",", "-f", "2", "rows"], b""),
    "sort": (["-u", "rows"], b""),
    "uniq": (["-c", "rows"], b""),
    "wc": (["-l", "-w", "-c", "rows"], b""),
    "tr": (["a-z", "A-Z"], b"abc\r\n"),
    "tee": (["-a", "out"], b"new\r\n"),
    "ls": (["-a"], b""),
    "ps": (["-o", "pid,comm", "-p", "0"], b""),
    "pwd": ([], b""),
    "cd": (["child dir"], b""),
    "touch": (["touched"], b""),
    "mkdir": (["-p", "nested/new"], b""),
    "rmdir": (["empty"], b""),
    "cp": (["rows", "copy"], b""),
    "mv": (["rows", "moved"], b""),
    "rm": (["-rf", "tree"], b""),
    "find": (["tree", "-type", "f", "-print0"], b""),
    "xargs": (["-0", "-n", "1", "cat"], b"child dir/file\0"),
    "du": (["-sh", "tree"], b""),
    "df": (["-h", "tree"], b""),
    "diff": (["rows", "other"], b""),
    "sdiff": (["-tw", "38", "rows", "other"], b""),
    "diff3": (["rows", "other", "labels"], b""),
    "patch": (["-s", "other"], b"--- other\n+++ other\n@@ -1 +1 @@\n-one\n+two\n"),
    "bc": (["-q"], b"2+3*4\n"),
    "jq": (["-c", ".value"], b'{"value":14}\n'),
    "base32": ([], b"a\0b"),
    "base64": ([], b"a\0b"),
    "basename": ([r"child dir\file.txt", ".txt"], b""),
    "cksum": (["rows"], b""),
    "clear": (["-x"], b""),
    "chmod": (["u-w", "rows"], b""),
    "chown": (["--reference=rows", "other"], b""),
    "chgrp": (["--reference=rows", "other"], b""),
    "chattr": (["+i", "rows"], b""),
    "lsattr": (["-d", "rows"], b""),
    "getfacl": (["--windows-sddl", "rows"], b""),
    "setfacl": (["--test", "-m", "u:S-1-5-11:r--", "rows"], b""),
    "getfattr": (["-d", "rows"], b""),
    "setfattr": (["-n", "user.note", "-v", "0x00ff", "rows"], b""),
    "shred": (["-n0", "-z", "-x", "rows"], b""),
    "sync": (["-d", "rows"], b""),
    "cmp": (["rows", "other"], b""),
    "comm": (["other", "rows"], b""),
    "csplit": (["rows", "2"], b""),
    "date": (["-u", "-d", "@0", "+%Y-%m-%d"], b""),
    "cpio": (["-oHnewc", "--quiet"], b"rows\nchild dir\nchild dir/file\n"),
    "dd": (["status=none", "of=copy"], b"a\0b"),
    "dirname": ([r"child dir\file.txt"], b""),
    "dos2unix": (["-q", "child dir/file"], b""),
    "egrep": (["ok|skip", "rows"], b""),
    "env": (["-i", "WBASH_TEST=value"], b""),
    "expand": (["-t", "4"], b"a\tb\n"),
    "expr": (["2", "+", "3", "*", "4"], b""),
    "seq": (["-s", ",", "-w", "12", "-2", "6"], b""),
    "scp": (["--help"], b""),
    "ssh": (["--help"], b""),
    "sleep": (["0.001s", "0.002"], b""),
    "yes": (["--help"], b""),
    "fgrep": (["ok.*", "literal"], b""),
    "file": (["-i", "child dir/file", "rows.gz", "-"], b"abc\0xyz"),
    "gunzip": (["-c", "rows.gz"], b""),
    "gzip": (["-n", "-k", "rows"], b""),
    "bzip2": (["-k", "rows"], b""),
    "bunzip2": (["-c", "sample.bz2"], b""),
    "bzcat": ([], bz2.compress(b"a\0b\r\n")),
    "xz": (["-k", "rows"], b""),
    "unxz": (["-c", "sample.xz"], b""),
    "xzcat": ([], lzma.compress(b"a\0b\r\n")),
    "hexdump": (["-C"], b"\x00\xff\r\nabc"),
    "iconv": (["-f", "ISO-8859-1", "-t", "UTF-16LE"], b"\x80\xe9"),
    "id": (["-u"], b""),
    "install": (["-D", "rows", "child dir/bin/copy"], b""),
    "updatedb": (["-l0", "-U", "tree", "-o", "lookup.db"], b""),
    "locate": (["-d", "lookup.db", "-b", "file"], b""),
    "whereis": (["-b", "-B", "tree", "-f", "file"], b""),
    "fmt": (["-w", "8"], b"one two three\n"),
    "fold": (["-w", "3", "rows"], b""),
    "join": (["-t", ",", "rows", "labels"], b""),
    "ll": (["rows"], b""),
    "ln": (["rows", "copy"], b""),
    "md5sum": (["rows"], b""),
    "mktemp": (["temporary.XXXXXXXX"], b""),
    "more": (["rows"], b""),
    "less": (["rows"], b""),
    "nl": (["-ba", "rows"], b""),
    "nohup": (["--help"], b""),
    "od": (["-An", "-tx1"], b"a\0b"),
    "paste": (["rows", "other"], b""),
    "pgrep": (["--help"], b""),
    "pkill": (["--help"], b""),
    "pr": (["-t", "rows"], b""),
    "readlink": (["-f", "rows"], b""),
    "realpath": (["rows"], b""),
    "rename": (["rows", "renamed", "rows"], b""),
    "rev": ([], "é中🙂\nabc\r\nend".encode()),
    "sha1sum": (["rows"], b""),
    "sha224sum": (["rows"], b""),
    "sha256sum": (["rows"], b""),
    "sha384sum": (["rows"], b""),
    "sha512sum": (["rows"], b""),
    "shuf": (["-e", "only"], b""),
    "split": (["-l", "1", "rows", "part"], b""),
    "stat": (["--printf=%n %s %F\\n", "child dir/file"], b""),
    "strings": (["-n", "3"], b"\x00\xff\r\nabc\x00"),
    "sum": (["rows"], b""),
    "tac": ([], b"one\ntwo\n"),
    "tar": (["-tf", "sample.tar"], b""),
    "timeout": (["5", "cmd.exe", "/d", "/c", "exit", "0"], b""),
    "top": (["--help"], b""),
    "tree": (["-L", "1", "tree"], b""),
    "truncate": (["-s", "2", "rows"], b""),
    "uname": (["-s"], b""),
    "watch": (["--help"], b""),
    "unexpand": (["-a", "-t", "4"], b"a   b\n"),
    "unzip": (["-p", "sample.zip", "example"], b""),
    "unix2dos": ([], b"a\nb\r\n"),
    "which": (["cat"], b""),
    "xxd": (["-r", "-p"], b"0001ff0d0a\n"),
    "zcat": ([], gzip.compress(b"a\0b", mtime=0)),
    "zgrep": (["-n", "ok", "rows.gz"], b""),
    "zless": (["rows.gz", "other"], b""),
    "zmore": (["rows.gz", "other"], b""),
    "zip": (["-q0", "packed", "child dir/file"], b""),
    "zipinfo": (["-lT", "sample.zip"], b""),
}

def populate(root):
    for folder in ("child dir", "empty", "tree"):
        (root / folder).mkdir()
    (root / "rows.gz").write_bytes(gzip.compress(b"ok,2\n", mtime=0))
    (root / "sample.bz2").write_bytes(bz2.compress(b"one\0\r\n"))
    (root / "sample.xz").write_bytes(lzma.compress(b"one\0\r\n"))
    with tarfile.open(root / "sample.tar", "w") as archive:
        entry = tarfile.TarInfo("example")
        entry.size = 4
        archive.addfile(entry, io.BytesIO(b"data"))
    with zipfile.ZipFile(root / "sample.zip", "w", zipfile.ZIP_DEFLATED) as archive:
        entry = zipfile.ZipInfo("example", (2020, 1, 2, 3, 4, 6))
        archive.writestr(entry, b"data", compress_type=zipfile.ZIP_DEFLATED)
    for name, data in {
        "rows": b"ok,2\nok,2\nskip,9\n",
        "other": b"one\n",
        "labels": b"ok,label\n",
        "literal": b"ok.*\nok,2\n",
        "out": b"old\n",
        "child dir/file": b"inside\r\n",
        "tree/file": b"x" * 8192,
    }.items():
        (root / name).write_bytes(data)


def snapshot(root):
    return {
        file.relative_to(root).as_posix(): file.read_bytes() if file.is_file() else None
        for file in root.rglob("*")
    }


def run(arguments, root, data):
    return subprocess.run(arguments, cwd=root, input=data, capture_output=True, timeout=10)


def check_zip_extraction():
    with tempfile.TemporaryDirectory(prefix="wbash-package-zip-safety-") as fixture:
        root = Path(fixture)
        output = root / "output"
        outside = root / "outside"
        output.mkdir()
        outside.mkdir()
        junction = output / "junction"
        created = subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", junction, outside],
                                 capture_output=True, timeout=10)
        assert created.returncode == 0, created
        try:
            with zipfile.ZipFile(root / "unsafe.zip", "w") as archive:
                archive.writestr("../escaped", b"outside")
                archive.writestr("reserved/NUL.txt", b"device")
                archive.writestr("junction/escaped", b"outside")
                archive.writestr("测试 folder/a.txt", b"a\0b\r\n")
            result = run(["unzip.exe", "-oq", "unsafe.zip", "-d", "output"], root, b"")
            assert result.returncode == 2, result
            assert all(name in result.stderr for name in (b"../escaped", b"NUL.txt", b"junction/escaped"))
            assert not (root / "escaped").exists() and not list(outside.iterdir())
            assert (output / "测试 folder/a.txt").read_bytes() == b"a\0b\r\n"
        finally:
            junction.rmdir()


def check_locate_index(directory):
    with tempfile.TemporaryDirectory(prefix="wbash-package-locate-index-") as fixture:
        root = Path(fixture)
        (root / "index").mkdir()
        (root / "outside").mkdir()
        (root / "outside" / "marker").touch()
        (root / "index" / "本地 file").touch()
        junction = root / "index" / "junction"
        created = subprocess.run(
            ["cmd.exe", "/d", "/c", "mklink", "/J", junction, root / "outside"],
            capture_output=True, timeout=10,
        )
        assert created.returncode == 0, created
        environment = dict(os.environ, LOCALAPPDATA=str(root / "profile"), LOCATE_PATH="")
        try:
            updated = subprocess.run(
                [directory / "updatedb.exe"], cwd=root / "index", env=environment,
                capture_output=True, timeout=10,
            )
            assert updated.returncode == 0 and updated.stderr == b"", updated
            assert (root / "profile" / "wbash" / "mlocate.db").is_file()
            found = subprocess.run(
                [directory / "locate.exe", "-b", ""], cwd=root, env=environment,
                capture_output=True, timeout=10,
            )
            assert found.returncode == 0 and found.stderr == b"", found
            assert found.stdout.decode().splitlines() == [
                str(root / "index"), str(junction), str(root / "index" / "本地 file"),
            ], found
        finally:
            junction.rmdir()


def check_windows_metadata(directory):
    with tempfile.TemporaryDirectory(prefix="wbash-package-metadata-") as fixture:
        root = Path(fixture)
        path = root / "属性 file.txt"
        name = path.name
        path.write_bytes(b"payload\n")

        def command(program, *arguments, expected_status=0):
            result = run([directory / f"{program}.exe", *arguments], root, b"")
            assert result.returncode == expected_status, result
            if expected_status == 0:
                assert result.stderr == b"", result
            return result

        command("chmod", "u-w", name)
        assert path.stat().st_file_attributes & 1
        command("chmod", "u+w", name)
        assert not path.stat().st_file_attributes & 1
        command("chattr", "+i", name)
        assert path.stat().st_file_attributes & 1
        assert b"i" in command("lsattr", "-d", name).stdout.split()[0]
        command("chattr", "-i", name)
        command("chattr", "+c", name)
        assert path.stat().st_file_attributes & 0x800
        assert b"c" in command("lsattr", "-d", name).stdout.split()[0]
        command("chattr", "-c", name)
        assert not path.stat().st_file_attributes & 0x800

        command("setfattr", "-n", "user.Key", "-v", "0x00ff0d0a", name)
        command("setfattr", "-n", "user.key", "-v", "distinct", name)
        alias = root / "alternate"
        os.link(path, alias)
        assert command("getfattr", "-n", "user.Key", "--only-values", alias.name).stdout == b"\0\xff\r\n"
        assert command("getfattr", "-n", "user.key", "--only-values", name).stdout == b"distinct"
        command("setfattr", "-x", "user.Key", alias.name)
        assert b"No such attribute" in command("getfattr", "-n", "user.Key", name, expected_status=1).stderr
        assert path.read_bytes() == b"payload\n"
        alias.unlink()

        acl = command("getfacl", "--windows-sddl", name).stdout
        entry = "u:S-1-5-11:r--"
        assert b"D:" in command("setfacl", "--test", "-m", entry, name).stdout
        assert command("getfacl", "--windows-sddl", name).stdout == acl
        command("setfacl", "-m", entry, name)
        assert b"user:S-1-5-11:r--" in command("getfacl", "-n", name).stdout
        command("setfacl", "-x", "u:S-1-5-11", name)
        expected_entries = acl[acl.index(b"("):]
        edited = command("getfacl", "--windows-sddl", name).stdout
        assert edited[edited.index(b"("):] == expected_entries
        command("setfacl", "--windows-sddl", acl.decode().strip(), name)
        restored = command("getfacl", "--windows-sddl", name).stdout
        assert restored[restored.index(b"("):] == expected_entries

        command("sync", name)
        command("sync", "-d", name)
        command("shred", "-n0", "-z", "-x", "-s3", name)
        assert path.read_bytes() == b"\0\0\0load\n"
        command("shred", "-n0", "-z", "-u", name)
        assert not path.exists() and not list(root.iterdir())


def check_openssh_clients(directory, driver):
    with tempfile.TemporaryDirectory(prefix="wbash-openssh-") as fixture:
        root = Path(fixture)
        for name in ("shell", "standalone"):
            (root / name).mkdir()
            (root / name / "源 file.txt").write_bytes(b"copy\0\xff")
        shell = run([driver, "-c", "scp '源 file.txt' '目标 file.txt'"], root / "shell", b"")
        standalone = run([directory / "scp.exe", "源 file.txt", "目标 file.txt"], root / "standalone", b"")
        for result, name in ((shell, "shell"), (standalone, "standalone")):
            assert result.returncode == 0 and result.stdout == result.stderr == b"", result
            assert (root / name / "目标 file.txt").read_bytes() == b"copy\0\xff"
        system = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "OpenSSH"
        if (system / "ssh.exe").is_file():
            environment = dict(os.environ, WBASH_OPENSSH_DIR=str(system))
            for invocation in ([driver, "-c", "ssh -V"], [directory / "ssh.exe", "-V"]):
                result = subprocess.run(invocation, cwd=root, env=environment, capture_output=True, timeout=10)
                assert result.returncode == 0 and b"OpenSSH" in result.stderr, result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--shell-driver", type=Path, required=True)
    options = parser.parse_args()
    directory = options.directory.resolve(strict=True)
    driver = options.shell_driver.resolve(strict=True)
    expected = {"wbash.exe", *(f"{name}.exe" for name in CASES)}
    actual = {file.name for file in directory.glob("*.exe")}
    assert actual == expected, (expected - actual, actual - expected)
    hashes = {hashlib.sha256((directory / name).read_bytes()).hexdigest() for name in actual}
    assert len(hashes) == 1
    os.environ["PATH"] = str(directory) + os.pathsep + os.environ["PATH"]
    invoked = run(
        [directory / "wbash.exe", "-c", """printf '<%s>\\n' "$0" "$#" "$1" "$2"; exit 23""",
         "zero", "two words", ""],
        directory, b"",
    )
    assert invoked.returncode == 23 and invoked.stdout == b"<zero>\n<2>\n<two words>\n<>\n", invoked
    assert invoked.stderr == b"", invoked
    parameter_length = run(
        [directory / "wbash.exe", "-c",
         """LC_ALL=C; printf '%s:' "${#1}"; LC_ALL=C.UTF-8; printf '%s:%s\\n' "${#1}" "${#@}" """,
         "zero", "é🙂", ""],
        directory, b"",
    )
    assert parameter_length.returncode == 0, parameter_length
    assert parameter_length.stdout == b"6:2:2\n" and parameter_length.stderr == b"", parameter_length
    parameter_substring = run(
        [directory / "wbash.exe", "-c",
         """LC_ALL=C.UTF-8; n=1; printf '<%s><%s>\\n' "${1:n:2}" "${1: -2:-1}" """,
         "zero", "aé中🙂z"],
        directory, b"",
    )
    assert parameter_substring.returncode == 0, parameter_substring
    assert parameter_substring.stdout == "<é中><🙂>\n".encode() and parameter_substring.stderr == b"", parameter_substring
    streamed = run(
        [directory / "wbash.exe", "-s", "two words", ""],
        directory,
        b"""printf '<%s>\\n' "$0" "$#" "$1" "$2"\nexit 19\n""",
    )
    assert streamed.returncode == 19, streamed
    assert streamed.stdout == b"<wbash>\n<2>\n<two words>\n<>\n", streamed
    assert streamed.stderr == b"", streamed
    conditions = run(
        [directory / "wbash.exe", "-c",
         "test 10 -gt 2 && printf integer; [ left = left ] && printf string; test --; printf ' status=%s\\n' \"$?\""],
        directory,
        b"",
    )
    assert conditions.returncode == 0 and conditions.stdout == b"integerstring status=0\n", conditions
    assert conditions.stderr == b"", conditions
    compound = run(
        [directory / "wbash.exe", "-c", "if grep -q marker; then printf selected; else printf skipped; fi"],
        directory,
        b"marker\n",
    )
    assert compound.returncode == 0 and compound.stdout == b"selected", compound
    assert compound.stderr == b"", compound
    redirected = run(
        [directory / "wbash.exe", "-c", "if printf condition; then printf selected | cat; fi >condition-output; cat condition-output"],
        directory,
        b"",
    )
    assert redirected.returncode == 0 and redirected.stdout == b"conditionselected", redirected
    assert redirected.stderr == b"", redirected
    loop = run(
        [directory / "wbash.exe", "-c",
         """for outer in A B; do
  for inner; do
    printf '<%s:%s>\\n' "$outer" "$inner"
  done
done""", "script", "one", "two words"],
        directory, b"",
    )
    assert loop.returncode == 0, loop
    assert loop.stdout == b"<A:one>\n<A:two words>\n<B:one>\n<B:two words>\n", loop
    assert loop.stderr == b"", loop
    piped_loop = run(
        [directory / "wbash.exe", "-c",
         "for item in alpha beta; do printf '<%s>' \"$item\"; done | cat >piped-output; cat piped-output"],
        directory, b"",
    )
    assert piped_loop.returncode == 0 and piped_loop.stdout == b"<alpha><beta>", piped_loop
    assert piped_loop.stderr == b"", piped_loop
    loop_control = run(
        [directory / "wbash.exe", "-c",
         "for item in first second third; do if test \"$item\" = first; then continue; fi; printf '<%s>' \"$item\"; break; done; type -t break continue"],
        directory, b"",
    )
    assert loop_control.returncode == 0, loop_control
    assert loop_control.stdout == b"<second>builtin\nbuiltin\n", loop_control
    assert loop_control.stderr == b"", loop_control
    selected = run(
        [directory / "wbash.exe", "-c",
         "case item7 in (item[0-9]) printf match ;& miss) printf next ;;& item7) printf tail;; esac | cat"],
        directory, b"",
    )
    assert selected.returncode == 0 and selected.stdout == b"matchnexttail", selected
    assert selected.stderr == b"", selected
    arithmetic = run(
        [directory / "wbash.exe", "-c",
         """count=0; (( count++ )); printf '%s:%s\\n' "$count" "$?"; (( count=9 )) | cat; printf '%s\\n' "$count" """],
        directory, b"",
    )
    assert arithmetic.returncode == 0 and arithmetic.stdout == b"1:1\n1\n", arithmetic
    assert arithmetic.stderr == b"", arithmetic
    nounset = run(
        [directory / "wbash.exe", "-c",
         """unset missing; set -u
(let missing; printf 'child\\n'); printf 'child:%s\\n' "$?"
printf '<%s>\\n' "$((missing))"
printf 'after\\n'
"""],
        directory, b"",
    )
    assert nounset.returncode == 127 and nounset.stdout == b"child:1\n", nounset
    assert nounset.stderr == b"wbash: missing: unbound variable\n" * 2, nounset
    arithmetic_for = run(
        [directory / "wbash.exe", "-c",
         """sum=0; for ((i=0; i<5; i++)); do if ((i==2)); then continue; fi; ((sum+=i)); done; printf '%s:%s\\n' "$sum" "$i"; i=0; for ((;;)) do ((i++)); if ((i==2)); then break; fi; done; printf '%s\\n' "$i"; i=88; for ((i=0; i<3; i++)) do printf '%s' "$i"; done | cat; printf ':%s\\n' "$i" """],
        directory, b"",
    )
    assert arithmetic_for.returncode == 0 and arithmetic_for.stdout == b"8:5\n2\n012:88\n", arithmetic_for
    assert arithmetic_for.stderr == b"", arithmetic_for
    arithmetic_for_groups = run(
        [directory / "wbash.exe", "-c",
         """index=parent; for ((index=0; index<3; index++)) { printf '%s' "$index"; }; ( for ((index=0; index<2; index++)); do printf '%s' "$index"; done ); printf ':%s\\n' "$index" """],
        directory, b"",
    )
    assert arithmetic_for_groups.returncode == 0, arithmetic_for_groups
    assert arithmetic_for_groups.stdout == b"01201:3\n", arithmetic_for_groups
    assert arithmetic_for_groups.stderr == b"", arithmetic_for_groups
    function = run(
        [directory / "wbash.exe", "-c",
         """sum() { total=0; for ((index=0; index<3; index++)); do ((total+=index)); done; printf '%s:%s\\n' "$total" "$1"; return 7; }; sum value; printf 'status:%s kind:%s\\n' "$?" "$(type -t sum)" """],
        directory, b"",
    )
    assert function.returncode == 0, function
    assert function.stdout == b"3:value\nstatus:7 kind:function\n", function
    assert function.stderr == b"", function
    (directory / "greet.sh").write_bytes(b"greet\n")
    aliases = run(
        [directory / "wbash.exe", "-c",
         """alias greet='printf "first\\n"'
shopt -q expand_aliases; printf 'default:<%s>\\n' "$?"
shopt -q; printf 'query-all:<%s>\\n' "$?"
shopt -s expand_aliases; greet 2>/dev/null; printf 'same-input:<%s>\\n' "$?"
greet
alias greet='printf "second\\n"'; greet
source ./greet.sh | cat
shopt -u expand_aliases; greet
greet 2>/dev/null; printf 'disabled:<%s>\\n' "$?\""""],
        directory, b"",
    )
    assert aliases.returncode == 0, aliases
    assert aliases.stdout == b"default:<1>\nquery-all:<0>\nsame-input:<127>\nfirst\nfirst\nsecond\nsecond\ndisabled:<127>\n", aliases
    assert aliases.stderr == b"", aliases
    for name in ("alpha.txt", "beta.txt", "gamma.md", "delta.txt"):
        (directory / name).write_bytes(b"")
    extglob = run(
        [directory / "wbash.exe", "-c",
         """shopt -s extglob
case abc in @(abc|def)) printf 'exact\\n';; esac
case ababab in +(ab)) printf 'one-or-more\\n';; esac
case abab in *(ab)) printf 'zero-or-more\\n';; esac
case ab in ?(ab)) printf 'zero-or-one\\n';; esac
case gamma in !(alpha|beta)) printf 'negative\\n';; esac
case foo in @(@(foo|bar)|baz)) printf 'nested\\n';; esac
printf 'paths:%s\\n' @(alpha|beta|delta).txt
printf 'mixed:%s\\n' @(*.txt|*.md)"""],
        directory, b"",
    )
    assert extglob.returncode == 0, extglob
    assert extglob.stdout == b"exact\none-or-more\nzero-or-more\nzero-or-one\nnegative\nnested\npaths:alpha.txt\npaths:beta.txt\npaths:delta.txt\nmixed:alpha.txt\nmixed:beta.txt\nmixed:delta.txt\nmixed:gamma.md\n", extglob
    assert extglob.stderr == b"", extglob
    extglob_disabled = run(
        [directory / "wbash.exe", "-c", "case foo in @(foo|bar)) printf matched;; esac"],
        directory, b"",
    )
    assert extglob_disabled.returncode == 1, extglob_disabled
    assert extglob_disabled.stdout == b"", extglob_disabled
    assert b"invalid 'case' command" in extglob_disabled.stderr, extglob_disabled
    with tempfile.TemporaryDirectory(prefix="wbash-package-globstar-") as fixture:
        root = Path(fixture)
        (root / "tree/sub").mkdir(parents=True)
        (root / "tree/top.txt").write_bytes(b"")
        (root / "tree/sub/bottom.txt").write_bytes(b"")
        globstar = run(
            [directory / "wbash.exe", "-c",
             """shopt -s globstar; printf '<%s>\\n' tree/**/*.txt; (shopt -u globstar; printf '[%s]\\n' tree/**/*.txt); printf '{%s}\\n' tree/**/ """],
            root, b"",
        )
        assert globstar.returncode == 0, globstar
        assert globstar.stdout == b"<tree/sub/bottom.txt>\n<tree/top.txt>\n[tree/sub/bottom.txt]\n{tree/}\n{tree/sub/}\n", globstar
        assert globstar.stderr == b"", globstar
    malformed_arithmetic_for = run(
        [directory / "wbash.exe", "-c",
         "touch marker; for ((index = 0; index < 3)); do printf wrong; done"],
        directory, b"",
    )
    assert malformed_arithmetic_for.returncode == 0, malformed_arithmetic_for
    assert malformed_arithmetic_for.stdout == b"" and (directory / "marker").exists(), malformed_arithmetic_for
    assert b"syntax error" in malformed_arithmetic_for.stderr, malformed_arithmetic_for
    with tempfile.TemporaryDirectory(prefix="wbash-package-while-") as fixture:
        root = Path(fixture)
        while_loop = run(
            [directory / "wbash.exe", "-c",
             """set -- one two; while shift; do printf '<%s>\\n' "$#"; done; printf 'while=<%s>\\n' "$?"; set --; until shift; do set -- x; printf '[%s]\\n' "$#"; done; printf 'until=<%s>\\n' "$?"; set -- x; until shift; do printf bad; done; printf 'until-empty=<%s>\\n' "$?"; set --; until shift; do set -- x; shift 2; done; printf 'until-failure=<%s>\\n' "$?"; set -- x; while shift; do shift 2; done; printf 'while-failure=<%s>\\n' "$?"; set --; while shift; do printf bad; done; printf 'empty=<%s>\\n' $?"""],
            root, b"",
        )
        assert while_loop.returncode == 0, while_loop
        assert while_loop.stdout == b"<1>\n<0>\nwhile=<0>\n[1]\nuntil=<0>\nuntil-empty=<0>\nuntil-failure=<1>\nwhile-failure=<1>\nempty=<0>\n", while_loop
        assert while_loop.stderr == b"", while_loop
        until_pipeline = run(
            [directory / "wbash.exe", "-c",
             "set --; until shift; do set -- x; printf '[%s]' \"$#\"; done | cat >until-output; cat until-output; set --; until shift; do set -- x; printf '{%s}' \"$#\"; done >redirected; cat redirected"],
            root, b"",
        )
        assert until_pipeline.returncode == 0 and until_pipeline.stdout == b"[1]{1}", until_pipeline
        assert (root / "until-output").read_bytes() == b"[1]" and (root / "redirected").read_bytes() == b"{1}"
        assert until_pipeline.stderr == b"", until_pipeline
        nested_condition = run(
            [directory / "wbash.exe", "-c",
             "set -- x; while while shift; do set --; done; do printf nested; exit 7; done"],
            root, b"",
        )
        assert nested_condition.returncode == 7 and nested_condition.stdout == b"nested", nested_condition
        assert nested_condition.stderr == b"", nested_condition
        empty_body = run(
            [directory / "wbash.exe", "-c", "while shift; do\ndone"],
            root, b"",
        )
        assert empty_body.returncode == 1 and empty_body.stdout == b"", empty_body
        assert empty_body.stderr != b"", empty_body
    with tempfile.TemporaryDirectory(prefix="wbash-package-script-") as fixture:
        root = Path(fixture)
        script = "脚本 example.sh"
        (root / script).write_bytes(b"""printf '<%s>\\n' "$0" "$1"\ncat\n""")
        invoked = run([directory / "wbash.exe", script, "雪 花"], root, b"stdin\r\n\x00")
        assert invoked.returncode == 0, invoked
        assert invoked.stdout == f"<{script}>\n<雪 花>\n".encode() + b"stdin\r\n\x00", invoked
        assert invoked.stderr == b"", invoked
        loop_script = root / "loops.sh"
        loop_script.write_bytes(
            b"set -- one two; while shift; do printf '<%s>\\n' \"$#\"; done\n"
            b"set --; until shift; do set -- x; printf '[%s]\\n' \"$#\"; done\n"
            b"exit 17\n"
        )
        invoked = run([directory / "wbash.exe", loop_script.name], root, b"")
        assert invoked.returncode == 17, invoked
        assert invoked.stdout == b"<1>\n<0>\n[1]\n", invoked
        assert invoked.stderr == b"", invoked
        case_script = root / "case.sh"
        case_script.write_bytes(
            b'case "$1" in\n'
            b'  "two words") case x in x) printf nested;; esac;;\n'
            b'  *) exit 7;;\n'
            b'esac\n'
        )
        invoked = run([directory / "wbash.exe", case_script.name, "two words"], root, b"")
        assert invoked.returncode == 0 and invoked.stdout == b"nested", invoked
        assert invoked.stderr == b"", invoked
        (root / "scripts").mkdir()
        (root / "scripts" / "load.sh").write_bytes(
            b"SOURCED=$1\nprintf '<%s>\\n' \"$SOURCED\"\nreturn 7\n"
        )
        sourced = run(
            [directory / "wbash.exe", "-c", r'''PATH=./scripts source load.sh parent
printf 'caller:<%s>:<%s>\n' "$SOURCED" "$?"
loader=source
"$loader" ./scripts/load.sh worker | cat
printf 'parent:<%s>\n' "$SOURCED"'''],
            root, b"",
        )
        assert sourced.returncode == 0, sourced
        assert sourced.stdout == b"<parent>\ncaller:<parent>:<7>\n<worker>\nparent:<parent>\n", sourced
        assert sourced.stderr == b"", sourced
        arithmetic_for_script = root / "arithmetic-for.sh"
        arithmetic_for_script.write_bytes(
            b"sum=0; for ((index=0; index<4; index++)); do ((sum+=index)); done\n"
            b"printf 'script:%s:%s\\n' \"$sum\" \"$index\"\n"
        )
        invoked = run([directory / "wbash.exe", arithmetic_for_script.name], root, b"")
        assert invoked.returncode == 0 and invoked.stdout == b"script:6:4\n", invoked
        assert invoked.stderr == b"", invoked

    for name, (arguments, data) in CASES.items():
        with tempfile.TemporaryDirectory(prefix=f"wbash-package-{name}-") as fixture:
            root = Path(fixture)
            shell_dir = root / "shell"
            standalone_dir = root / "standalone"
            for path in (shell_dir, standalone_dir):
                path.mkdir()
                populate(path)
            shell_help = run([driver, "-c", f"{name} --help"], shell_dir, b"")
            standalone_help = run([directory / f"{name}.exe", "--help"], standalone_dir, b"")
            assert shell_help.returncode == standalone_help.returncode == 0, (name, shell_help, standalone_help)
            assert shell_help.stderr == standalone_help.stderr == b"", (name, shell_help, standalone_help)
            assert shell_help.stdout == standalone_help.stdout, (name, shell_help, standalone_help)
            help_text = shell_help.stdout.decode("utf-8")
            assert help_text.startswith(f"{name} - ") and all(
                marker in help_text for marker in ("Usage:", "--help", "Example:")
            ), (name, help_text)
            if name == "gzip":
                (shell_dir / "rows.gz").unlink()
                (standalone_dir / "rows.gz").unlink()
            if name == "locate":
                for path in (shell_dir, standalone_dir):
                    indexed = run([directory / "updatedb.exe", "-l0", "-U", "tree", "-o", "lookup.db"], path, b"")
                    assert indexed.returncode == 0 and indexed.stderr == b"", indexed
            command = shlex.join([name, *arguments])
            shell = run([driver, "-c", command], shell_dir, data)
            standalone = run([directory / f"{name}.exe", *arguments], standalone_dir, data)
            expected_status = 1 if name in ("diff", "cmp", "sdiff") else 0
            assert shell.returncode == standalone.returncode == expected_status, (name, shell, standalone)
            assert shell.stderr == standalone.stderr == b"", (name, shell.stderr, standalone.stderr)
            if name in ("date", "env", "expr", "seq", "sleep", "timeout", "uname", "yes"):
                expected_output = {"date": b"1970-01-01\n", "env": b"WBASH_TEST=value\n", "expr": b"14\n", "seq": b"12,10,08,06\n", "sleep": b"", "timeout": b"", "uname": b"Windows_NT\n"}
                if name in expected_output:
                    assert shell.stdout == standalone.stdout == expected_output[name], (name, shell, standalone)
                    help_shell = run([driver, "-c", f"{name} --help"], shell_dir, b"")
                    help_standalone = run([directory / f"{name}.exe", "--help"], standalone_dir, b"")
                else:
                    help_shell, help_standalone = shell, standalone
                assert help_shell.returncode == help_standalone.returncode == 0, (help_shell, help_standalone)
                assert help_shell.stderr == help_standalone.stderr == b"", (help_shell, help_standalone)
                assert help_shell.stdout == help_standalone.stdout, (help_shell, help_standalone)
                assert name.encode() in help_shell.stdout and b"--help" in help_shell.stdout, help_shell
            if name in ("id", "clear"):
                if name == "id":
                    assert shell.stdout == standalone.stdout and shell.stdout.strip().isdigit(), (shell, standalone)
                else:
                    assert shell.stdout == standalone.stdout == b"\x1b[H\x1b[2J", (shell, standalone)
                help_shell = run([driver, "-c", f"{name} --help"], shell_dir, b"")
                help_standalone = run([directory / f"{name}.exe", "--help"], standalone_dir, b"")
                assert help_shell.returncode == help_standalone.returncode == 0, (help_shell, help_standalone)
                assert help_shell.stderr == help_standalone.stderr == b"", (help_shell, help_standalone)
                assert help_shell.stdout == help_standalone.stdout and b"Usage:" in help_shell.stdout and b"--help" in help_shell.stdout, help_shell
            if name in ("pgrep", "pkill", "ssh", "scp", "watch", "nohup", "top"):
                assert shell.stdout == standalone.stdout and b"Usage:" in shell.stdout and b"--help" in shell.stdout, (shell, standalone)
            if name == "mktemp":
                for result, path in ((shell, shell_dir), (standalone, standalone_dir)):
                    filename = result.stdout.decode().strip()
                    assert filename.startswith("temporary.") and len(filename) == 18, filename
                    created = path / filename
                    assert created.read_bytes() == b""
                    created.unlink()
            elif name in ("pwd", "readlink", "realpath"):
                suffix = "" if name == "pwd" else os.sep + "rows"
                assert shell.stdout.decode().strip().replace("/", os.sep) == str(shell_dir) + suffix
                assert standalone.stdout.decode().strip().replace("/", os.sep) == str(standalone_dir) + suffix
            elif name == "ll":
                assert shell.stdout.endswith(b" rows\n"), shell
                assert standalone.stdout.endswith(b" rows\n"), standalone
            elif name == "df":
                for result in (shell, standalone):
                    heading, row = result.stdout.splitlines()
                    assert b"Use%" in heading and len(row.split(b"\t")) == 6, result
            elif name == "sed":
                for result, path in ((shell, shell_dir), (standalone, standalone_dir)):
                    assert result.stdout == b"", result
                    assert (path / "rows").read_bytes() == b"new,2\nnew,2\nskip,9\n"
                    assert (path / "rows.bak").read_bytes() == b"ok,2\nok,2\nskip,9\n"
            elif name in ("locate", "whereis", "updatedb"):
                for result, path in ((shell, shell_dir), (standalone, standalone_dir)):
                    if name == "updatedb":
                        assert result.stdout == b""
                        database = (path / "lookup.db").read_bytes()
                        assert database.startswith(b"\0mlocate") and database.endswith(b"\0file\0\x02")
                    else:
                        prefix = "file: " if name == "whereis" else ""
                        assert result.stdout == f"{prefix}{path / 'tree' / 'file'}\n".encode(), result
                    if name in ("locate", "updatedb"):
                        (path / "lookup.db").unlink()
            elif name == "cpio":
                for result, path in ((shell, shell_dir), (standalone, standalone_dir)):
                    restored = run([directory / "cpio.exe", "-it", "--quiet"], path, result.stdout)
                    assert restored.returncode == 0 and restored.stderr == b"", restored
                    assert restored.stdout == b"rows\nchild dir\nchild dir/file\n", restored
            elif name == "zip":
                assert shell.stdout == standalone.stdout == b""
                for path in (shell_dir, standalone_dir):
                    with zipfile.ZipFile(path / "packed.zip") as archive:
                        assert archive.namelist() == ["child dir/file"]
                        assert archive.read("child dir/file") == b"inside\r\n"
                    (path / "packed.zip").unlink()
            else:
                assert shell.stdout == standalone.stdout, (name, shell.stdout, standalone.stdout)
            assert snapshot(shell_dir) == snapshot(standalone_dir), name
    check_zip_extraction()
    check_locate_index(directory)
    check_windows_metadata(directory)
    check_openssh_clients(directory, driver)
    print(f"{len(CASES)}/{len(CASES)} standalone entries matched the shell driver via PATH. SHA-256 {hashes.pop()}")


if __name__ == "__main__":
    main()
