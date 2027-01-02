import argparse
import base64
import bz2
from dataclasses import dataclass, field
import gzip
import hashlib
import io
import json
import lzma
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile
import time
import uuid
import zipfile


VERSIONS = {
    "bash": "4.4.20-2.el8",
    "coreutils": "8.30-12.el8",
    "grep": "3.1-6.el8",
    "sed": "4.5-2.el8",
    "gawk": "4.2.1-2.el8",
    "findutils": "4.6.0-20.el8",
    "diffutils": "3.6-6.el8",
    "file": "5.33-20.el8",
    "dos2unix": "7.4.0-3.el8",
    "glibc-common": "2.28-164.el8",
    "util-linux": "2.32.1-28.el8",
    "less": "530-1.el8",
    "gzip": "1.9-12.el8",
    "tar": "1.30-5.el8",
    "tree": "1.7.0-15.el8",
    "which": "2.21-16.el8",
    "zip": "3.0-23.el8",
    "unzip": "6.0-45.el8_4",
    "binutils": "2.30-108.el8_5.1",
    "vim-common": "8.0.1763-16.el8",
    "mlocate": "0.26-20.el8",
    "bzip2": "1.0.6-26.el8",
    "xz": "5.2.4-3.el8",
    "cpio": "2.12-10.el8",
    "patch": "2.7.6-11.el8",
    "acl": "2.2.53-1.el8",
    "attr": "2.4.48-3.el8",
    "e2fsprogs": "1.45.6-2.el8",
    "kmod": "25-18.el8",
}
RELEASE = "centos-linux-release-8.5-1.2111.el8.noarch"
EXT4_MODULES = ("loop", "mbcache", "jbd2", "ext4")
EXT4_RPMS = (
    "e2fsprogs-libs-1.45.6-2.el8.x86_64",
    "kmod-libs-25-18.el8.x86_64",
    "libblkid-2.32.1-28.el8.x86_64",
    "libcom_err-1.45.6-2.el8.x86_64",
    "libmount-2.32.1-28.el8.x86_64",
    "libss-1.45.6-2.el8.x86_64",
    "libuuid-2.32.1-28.el8.x86_64",
)
ED_RPM = "ed-1.14.2-4.el8.x86_64"
LINES = b"".join(f"{number:02}\n".encode() for number in range(1, 13))
TREE_FILES = {"root/.hidden": b"", "root/b": b"", "root/a/child": b"abc", "root/a/.sub": b"",
              "root/z": None, "root/U": b"", "root/测试": b""}


def tar_fixture(name, contents):
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w") as archive:
        member = tarfile.TarInfo(name)
        member.size = len(contents)
        archive.addfile(member, io.BytesIO(contents))
    return data.getvalue()


def zip_fixture(entries, comment=b""):
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w") as archive:
        archive.comment = comment
        for name, contents in entries.items():
            entry = zipfile.ZipInfo(name, (2020, 1, 2, 3, 4, 6))
            archive.writestr(entry, contents, compress_type=zipfile.ZIP_DEFLATED)
    return data.getvalue()


def elf_fixture():
    names = b"\0.rodata\0.comment\0.shstrtab\0"
    payload = bytearray(bytes(64))
    sections = [bytes(64)]
    for name, kind, flags, contents in (
        (b".rodata", 1, 2, b"LOADED-MARKER\0"),
        (b".comment", 1, 0, b"IGNORED-MARKER\0"),
        (b".shstrtab", 3, 0, names),
    ):
        sections.append(struct.pack("<IIQQQQIIQQ", names.index(name), kind, flags, 0,
                                    len(payload), len(contents), 0, 0, 1, 0))
        payload.extend(contents)
    payload.extend(bytes(-len(payload) % 8))
    identifier = b"\x7fELF\x02\x01\x01" + bytes(9)
    payload[:64] = struct.pack("<16sHHIQQQIHHHHHH", identifier, 1, 62, 1, 0, 0,
                               len(payload), 0, 64, 0, 0, 64, len(sections), 3)
    payload.extend(b"".join(sections))
    return bytes(payload)


@dataclass
class Case:
    name: str
    source: str
    files: dict = field(default_factory=dict)
    presence: dict = field(default_factory=dict)
    status: int = 0
    windows: str | None = None
    reference_status: int | None = None
    exact_stderr: bool = False
    environment: dict = field(default_factory=dict)
    windows_environment: dict = field(default_factory=dict)
    session: bool = False
    history: bool = False
    ext4: bool = False
    public_arguments: tuple[str, ...] | None = None
    public_windows_arguments: tuple[str, ...] | None = None
    public_stdin: bytes | None = None
    timeout: int = 15
    windows_files: dict | None = None


def public_invocation(name, *arguments, **options):
    return Case(name, shlex.join(["bash", *arguments]), public_arguments=arguments, **options)


STAT_FIXTURE = {"input": b"a\0\r\n", "dir": None, "folder/测试 file": b"", "empty": b""}
FILE_FIXTURE = {
    "ascii": b"hello there\n",
    "windows.txt": b"hello there\r\nand again\r\n",
    "测试 file": "你好\n".encode(),
    "empty": b"",
    "short": b"x",
    "binary": b"\x01\x00\x02\xff\x00\r\n",
    "folder": None,
    "no-extension": base64.b64decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jR2cAAAAASUVORK5CYII="
    ),
    "fake.png": b"hello there\n",
    "data.gz": gzip.compress(b"hello there\n", mtime=0),
    "paths": "ascii\n测试 file\nfolder\n".encode(),
}
ZIP_CONTENT = {"prefix/": b"", "prefix/a file": b"\0\xff\r\n", "prefix/b file": b"two\r\n", "last": b"three"}
ZIP_FIXTURE = {"sample.zip": zip_fixture(ZIP_CONTENT)}
BINARY = b"ABC\tdef\x00\xff\r\n" + bytes(range(32, 57))
BINARY_FIXTURE = {"测试 file": BINARY}
LOCATE_FILES = {"index/.dot": b"", "index/Z.txt": b"", "index/a/readme": b"",
                "index/a space/测试 file": b"", "index/a/sub/child": b"", "index/skip/ignored": b""}
LOCATE_UPDATE = "updatedb -l0 -U index -o lookup.db"
WHEREIS_FILES = {"bin dir/tool.exe": b"", "bin dir/tool-extra": b"", "manual/tool.1.gz": b"",
                 "source/tool.rs": b"", "other/tool.exe": b""}
MLOCATE_FIXTURE = (b"\0mlocate" + bytes(8) + b"/fixture\0" + bytes(16) + b"/fixture\0"
                   + b"\0hello.txt\0\x02")
COMPRESSED_CONTENT = b"one\r\n\xff\0\xe6\xb5\x8b\n"
COMPRESSED_FILES = {
    "data.bz2": bz2.compress(COMPRESSED_CONTENT),
    "data.xz": lzma.compress(COMPRESSED_CONTENT),
    "union.bz2": bz2.compress(b"first\n") + bz2.compress(b"last\0\r\n"),
    "union.xz": lzma.compress(b"first\n") + bytes(4) + lzma.compress(b"last\0\r\n"),
    "sample.tbz2": bz2.compress(COMPRESSED_CONTENT),
    "sample.txz": lzma.compress(COMPRESSED_CONTENT),
    "broken": b"not compressed\n",
    "truncated.bz2": bz2.compress(COMPRESSED_CONTENT)[:-5],
    "truncated.xz": lzma.compress(COMPRESSED_CONTENT)[:-5],
    "invalid.bz2": b"not compressed\n",
    "invalid.xz": b"not compressed\n",
    "测试 file": COMPRESSED_CONTENT,
}
CPIO_FILES = {"input/a file": b"first\r\n", "input/dir/child": b"inside\r\n\0\xff",
              "input/dir/测试 file": b"unicode\n", "output": None}
CPIO_NAMES = r"printf '%s\n' 'input/a file' input/dir 'input/dir/child' 'input/dir/测试 file'"


def newc_fixture(entries, crc=False):
    archive = bytearray()
    for inode, (name, mode, links, contents) in enumerate(
        [*entries, ("TRAILER!!!", 0, 1, b"")], 1
    ):
        name = name.encode() + b"\0"
        fields = (inode if links == 1 else 13, mode, 0, 0, links, 1577934240, len(contents),
                  0, 0, 0, 0, len(name), sum(contents) if crc else 0)
        archive.extend(b"070702" if crc else b"070701")
        archive.extend("".join(f"{value:08x}" for value in fields).encode())
        archive.extend(name)
        archive.extend(bytes(-len(archive) % 4))
        archive.extend(contents)
        archive.extend(bytes(-len(archive) % 4))
    archive.extend(bytes(-len(archive) % 512))
    return bytes(archive)


CPIO_FIXTURE = newc_fixture([("tests", 0o040755, 1, b""), ("tests/notes", 0o100644, 1, COMPRESSED_CONTENT)], crc=True)
CPIO_LINKS = newc_fixture([("link", 0o100644, 2, b""), ("peer", 0o100644, 2, COMPRESSED_CONTENT)])
SIDE_FILES = {
    "left": b"same\na\nleft-two\nnext\nlong line that differs\nA\tB\tD\nmissing final",
    "right": b"same\nb\nnext\nlong line that changed\nA\tB\tE\nmissing final\n",
}
MERGE_FILES = {"mine": b"ONE\nkeep\nthree\n", "base": b"one\nkeep\nthree\n", "other": b"one\nkeep\nTHREE\n"}
MERGE_CONFLICT = dict(MERGE_FILES, other=b"XNE\nkeep\nTHREE\n")
DIRECTORY_DIFF = {"left/same": b"same\n", "right/same": b"same\n",
                  "left/only": b"left\n", "right/added": b"right\n",
                  "left/changed": b"one\n", "right/changed": b"two\n",
                  "left/sub/data": b"nested old\n", "right/sub/data": b"nested new\n"}
PATCH_TEXT = b"--- a/note\n+++ b/note\n@@ -1,3 +1,3 @@\n hello\n-old\n+new\n end\n"
PATCH_FILES = {"note": b"hello\nold\nend\n", "fix": PATCH_TEXT}
PATCH_CREATE = b"--- /dev/null\n+++ b/folder/new\n@@ -0,0 +1 @@\n+body\n"
NOUNSET_SCRIPT = b"unset missing\nset -u\nlet missing; printf 'same\\n'\nprintf 'after\\n'\n"
DECLARE_SUBSCRIPT_ERROR_SCRIPT = b"""array=(old)
partial='([0]=new [$(printf "total 0")]=bad [2]=skipped)'
declare -a array="$partial"
status=$?
declare -p array
printf 'declare:<%s>\\n' "$status"
bad='([total +]=bad [2]=skipped)'
declare -a fresh="$bad"
status=$?
declare -p fresh
printf 'declare:<%s>\\n' "$status"
"""

CASES = [
    Case("public-exec-compound-redirections",
         "exec 3>&1; exec >outer; { printf inner; } >inner; printf after; "
         "{ exec >nested; printf nested; } >temporary; printf end; exec 1>&3; "
         "for name in outer inner nested temporary; do printf '%s:' \"$name\"; "
         "cat \"$name\"; printf '\\n'; done"),
    public_invocation(
        "public-debug-arithmetic-for-command", "-c",
        r'''trap 'printf "D:%s\\n" "$BASH_COMMAND"' DEBUG
for ((value = 0; value < 2; value++)); do printf 'V:%s\\n' "$value"; done''',
        "arith", exact_stderr=True,
    ),
    public_invocation(
        "public-debug-conditional-command", "-c",
        r'''trap 'printf "D:%s:%s\\n" "$BASH_COMMAND" "$?"' DEBUG
false && printf no
true || printf no
if true; then printf yes; fi
while false; do printf no; done
printf done''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-debug-function-command", "-c",
        r'''trap 'printf "D:%s\\n" "$BASH_COMMAND"' DEBUG
probe() { printf 'body\\n'; }
probe''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-err-function-command", "-c",
        r'''set +e
trap 'printf "E:%s:%s\\n" "$BASH_COMMAND" "$?"' ERR
probe() { false; printf 'after\\n'; }
probe
printf 'status:%s\\n' "$?"''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-err-command-substitution", "-c",
        r'''set +e
set -E
trap 'printf "E:%s:%s\\n" "$BASH_COMMAND" "$?"' ERR
value=$(false)
printf 'value:<%s>:status:%s\\n' "$value" "$?"''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-exit-trap-subshell-status", "-c",
        r'''trap 'printf "X:%s:%s\\n" "$BASH_SUBSHELL" "$?"' EXIT
( printf 'sub\\n'; exit 7 )
printf 'parent:%s\\n' "$?"''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-err-subshell-inheritance", "-c",
        r'''set +e
trap 'printf "E:%s:%s\\n" "$BASH_SUBSHELL" "$?"' ERR
( false; printf 'sub-after:%s\\n' "$?" )
printf 'parent:%s\\n' "$?"''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-err-subshell-functrace", "-c",
        r'''set +e
set -E
trap 'printf "E:%s:%s\\n" "$BASH_SUBSHELL" "$?"' ERR
( false; printf 'sub-after:%s\\n' "$?" )
printf 'parent:%s\\n' "$?"''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-err-function-conditional", "-c",
        r'''set +e
trap 'printf "E:%s:%s\\n" "$FUNCNAME:$BASH_COMMAND" "$?"' ERR
probe() { false; printf 'function-after:%s\\n' "$?"; }
if probe; then printf 'then\\n'; fi
printf 'parent:%s\\n' "$?"''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-exit-trap-remains-installed", "-c",
        r'''trap 'trap -p EXIT | wc -l' EXIT
exit 7''',
        "trap", exact_stderr=True, status=7,
    ),
    public_invocation(
        "public-return-trap-nested-functions", "-c",
        r'''set -T
trap 'printf "R:%s:%s\\n" "$FUNCNAME" "$?"' RETURN
inner() { printf 'inner\\n'; }
outer() { inner; printf 'outer\\n'; }
outer''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-return-trap-failed-function-status", "-c",
        r'''set -T
trap 'printf "R:%s:%s\\n" "$FUNCNAME" "$?"' RETURN
probe() { false; }
probe
printf 'after:%s\\n' "$?"''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-return-trap-failed-source-status", "-c",
        r'''set -T
trap 'printf "R:%s:%s\\n" "$FUNCNAME" "$?"' RETURN
source ./return-failure-source.sh
printf 'after:%s\\n' "$?"''',
        "trap", exact_stderr=True, files={"return-failure-source.sh": b"false\n"},
    ),
    public_invocation(
        "public-return-trap-command-substitution", "-c",
        r'''set -T
trap 'printf "R:%s:%s\\n" "$FUNCNAME" "$?"' RETURN
probe() { printf 'body\\n'; }
value=$(probe)
printf 'value:<%s>:status:%s\\n' "$value" "$?"''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-debug-case-command", "-c",
        r'''trap 'printf "D:%s\\n" "$BASH_COMMAND"' DEBUG
case value in value) printf 'yes\\n';; esac
printf done''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-debug-subshell-command", "-c",
        r'''trap 'printf "D:%s\\n" "$BASH_COMMAND"' DEBUG
( printf 'sub\\n' )
printf done''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-debug-brace-command", "-c",
        r'''trap 'printf "D:%s\\n" "$BASH_COMMAND"' DEBUG
{ printf 'body\\n'; }
printf done''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-debug-pipeline-command", "-c",
        r'''trap 'printf "D:%s\\n" "$BASH_COMMAND"' DEBUG
printf 'pipe\\n' | cat
printf done''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-debug-until-command", "-c",
        r'''trap 'printf "D:%s:%s\\n" "$BASH_COMMAND" "$?"' DEBUG
until true; do printf no; done
printf done''',
        "trap", exact_stderr=True,
    ),
    public_invocation(
        "public-nameref-dynamic-element", "-c",
        r'''values=(zero one two)
index=1
declare -n ref='values[$index]'
printf 'before:<%s>\\n' "$ref"
index=2
ref=changed
printf 'after:%s\\n' "${values[@]}"''',
        "nameref", exact_stderr=True,
    ),
    public_invocation(
        "public-nameref-readonly-propagation", "-c",
        r'''target=one
declare -n ref=target
readonly ref
ref=two
status=$?
declare -p target ref
printf 'status:%s\\n' "$status"''',
        "nameref", exact_stderr=True,
    ),
    public_invocation(
        "public-nameref-attribute-propagation", "-c",
        r'''target=08
declare -n ref=target
declare -i ref
ref=09
declare -p target ref''',
        "nameref", exact_stderr=True,
        status=1,
    ),
    public_invocation(
        "public-nameref-circular-read", "-c",
        r'''declare -n a=b
declare -n b=c
declare -n c=a
printf 'ready\\n'
printf 'value:<%s>\\n' "$a"
printf 'status:%s\\n' "$?"''',
        "nameref", exact_stderr=True,
    ),
    public_invocation(
        "public-nameref-read-mapfile", "-c",
        r'''values=()
declare -n ref=values
read -a ref <<< 'one two'
mapfile -t ref <<< $'three\\nfour'
declare -p values''',
        "nameref", exact_stderr=True,
    ),
    public_invocation(
        "public-nameref-dynamic-associative", "-c",
        r'''declare -A map=([one]=first [two]=second)
key=one
declare -n ref='map[$key]'
printf 'before:<%s>\\n' "$ref"
key=two
ref=changed
declare -p map''',
        "nameref", exact_stderr=True,
    ),
    public_invocation(
        "public-nameref-readonly-removal", "-c",
        r'''bar=one
declare -rn foo=bar
unset foo
declare -p bar
unset -n foo
declare -p foo
declare +r foo
declare -p foo bar''',
        "nameref", exact_stderr=True,
    ),
    public_invocation(
        "public-nameref-array-element-read-mapfile", "-c",
        r'''declare -n ref=XXX[0]
mapfile ref <<< $'1\\n2'
declare -p XXX[0]
unset -n ref

declare -n ref=XXX[0]
read -a ref <<< "A B C"
declare -p XXX[0]
unset -n ref''',
        "nameref", exact_stderr=True,
    ),
    Case("expr-precedence-and-capture", r"expr 2 + 3 '*' 4; expr abc123 : '[a-z]*\([0-9]*\)'",
         exact_stderr=True),
    Case("expr-zero-status", "expr 100 % 100", status=1, exact_stderr=True),
    Case("seq-reverse-padded", "seq -s ',' -w 12 -2 6", exact_stderr=True),
    Case("sleep-fractional-operands", "sleep 0.001s 0.002", exact_stderr=True),
    Case("yes-pipe-early-close", "yes go now | head -n 3", exact_stderr=True),
    public_invocation(
        "public-declare-compound-array-subscript-error", "./subscript-error.sh",
        files={"subscript-error.sh": DECLARE_SUBSCRIPT_ERROR_SCRIPT},
        exact_stderr=True,
    ),
    public_invocation(
        "public-declare-compound-array-command-string-error", "-c",
        "declare -a a='([total 0]=stop)'\nprintf wrong", "arith",
        exact_stderr=True, status=1,
    ),
    public_invocation(
        "public-declare-compound-array-missing-index-operand", "-c",
        "declare -a a='([total +]=stop)'; printf wrong\nprintf wrong", "arith",
        exact_stderr=True, status=1,
    ),
    public_invocation(
        "public-arithmetic-expansion-missing-operand-recovers", "-c",
        'printf "%s" "$((total +))"\nprintf recovered', "arith",
        exact_stderr=True,
    ),
    public_invocation(
        "public-compound-array-write-and-redirect-order", "-c",
        r"""bare=("$(printf bare >&2; printf 2)" [bare[0]]=from_bare) 2>bare.trace
declare -a quoted='("$(printf quoted >&2; printf 2)" [quoted[0]]=from_quoted)' 2>quoted.trace
declare -p bare quoted
printf 'trace:<'
cat bare.trace quoted.trace
printf '>\n'
""",
        exact_stderr=True,
        presence={"bare.trace": True, "quoted.trace": True},
    ),
    public_invocation(
        "public-declare-expanded-array-initializer", "-c",
        r"""initializer='( zeroind )'
declare -a quoted="$initializer" unquoted=$initializer
declare -a existing
declare scalar="$(printf scalar >> trace; printf '%s' "$initializer")" existing="$(printf existing >> trace; printf '%s' '( one "two words" )')"
declare existing[2]="$initializer"
declare -a measured="$(printf outer >> trace; printf '%s' '($(printf inner >> trace; printf three))')"
status=$?
printf '' | declare quoted='( changed )'
pipeline_status=$?
declare -p quoted unquoted existing measured scalar
printf 'pipeline:<%s>\n' "$pipeline_status"
cat trace
exit "$status"
""",
        exact_stderr=True,
        presence={"trace": True},
    ),
    public_invocation(
        "public-mixed-array-declaration-order", "-c",
        r"""declare -a aa=(before)
declare -a aa=(changed) after="$aa"
declare -p aa after
declare -a aa=(before)
declare -a before="$aa" aa=(changed) after="$aa"
declare -p before aa after
printf 'start\n' > changes
declare -a early="$(printf 'early\n' >> changes; printf 'one')" raw=($(printf 'raw\n' >> changes; printf 'two')) late="$(printf 'late\n' >> changes; printf 'three')" quote='($(printf "quote\n" >> changes; printf "four"))'
cat changes
declare -p early raw late quote
declare -a first=value second='($first)' third='(${second[0]})'
declare -p first second third
declare -a seq=(zero) seq+=('one space') seq='(end)' seq+=([3]=ready) view='(${seq[@]})'
declare -p seq view
declare -a a=(old)
declare -a words{1,2}=$a a=(changed) after{1,2}=$a b=(extra) c='($b)'
declare -p words1 words2 a after1 after2 b c
""",
        exact_stderr=True,
        presence={"changes": True},
    ),
    public_invocation(
        "public-mixed-array-declaration-invalid-operands", "./orders.sh",
        files={"orders.sh": b"""declare -ar locked=(old)
declare -a 'locked=(new)' valid='(second)' illegal-name=bad third='($valid)'
printf 'declare status:%s\\n' "$?"
declare -p locked valid third
declare -a first=earlier arr='(good [2+]disallowed [5]=later)' tail=last
printf 'next status:%s\\n' "$?"
declare -p first arr tail
declare -a option_end=(text) -i second=(2+2) final='(3+3)'
printf 'option status:%s\\n' "$?"
declare -p option_end second final
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-mixed-array-declaration-pipeline", "-c",
        r"""declare -a parent=(outer)
declare -a initial=one quoted='($(printf "%s" "$initial" >> effects; printf "%s" "$initial"))' raw=($(printf r >> effects; printf raw)) parent='(inside)' | cat
printf 'pipeline status:%s\n' "$?"
declare -p parent
printf 'leaked:<%s>:<%s>:<%s>\n' "${initial-unset}" "${quoted-unset}" "${raw-unset}"
cat effects
""",
        exact_stderr=True,
        presence={"effects": True},
    ),
    public_invocation(
        "public-bash-aliases-array", "./aliases.sh",
        files={"aliases.sh": br"""declare -p BASH_ALIASES
alias first='printf first'
alias second='printf second'
declare -p BASH_ALIASES
alias ed='printf ed' ah='printf ah'
printf 'order <%s>\n' "${!BASH_ALIASES[@]}"
unalias ed
alias ed='printf new'
printf 'reinsert <%s>\n' "${!BASH_ALIASES[@]}"
unalias ed ah
printf 'lookup <%s> <%s>\n' "${BASH_ALIASES[first]}" "${BASH_ALIASES[second]}"
BASH_ALIASES[third]='printf third'
alias third
unset 'BASH_ALIASES[first]'
printf 'unset element:<%s>\n' "${BASH_ALIASES[first]}"
alias first
unalias second
declare -p BASH_ALIASES
f() {
    local -A BASH_ALIASES=([first]=inner)
    alias inside='printf inside'
    declare -p BASH_ALIASES
}
f
printf 'after function <%s> <%s>\n' "${BASH_ALIASES[first]}" "${BASH_ALIASES[inside]}"
(alias sub='printf sub'; printf 'subshell <%s>\n' "${BASH_ALIASES[sub]}")
printf 'parent <%s>\n' "${BASH_ALIASES[sub]}"
unset BASH_ALIASES
declare -p BASH_ALIASES
alias fourth='printf fourth'
declare -p BASH_ALIASES
declare -A BASH_ALIASES=([independent]=yes)
alias fifth='printf fifth'
declare -p BASH_ALIASES
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-list-parameter-assignment-separators", "-c",
        r"""set -- 'a+b' '' 'c:d' 'e f'
values=("$@")
IFS=+
star=$* at=$@ array_star=${values[*]} array_at=${values[@]}
printf 'plain <%s> <%s> <%s> <%s>\n' "$star" "$at" "$array_star" "$array_at"
star=${*/a/x} at=${@/a/x} array_star=${values[*]/a/x} array_at=${values[@]/a/x}
printf 'replace <%s> <%s> <%s> <%s>\n' "$star" "$at" "$array_star" "$array_at"
IFS=:
at=${@#a} array_at=${values[@]^^} quoted="${values[@]^^}"
printf 'modify <%s> <%s> <%s>\n' "$at" "$array_at" "$quoted"
IFS=
printf 'argument <%s>\n' ${@/a/x}
at=${@/a/x} array_at=${values[@]/a/x} removed=${values[@]#a}
printf 'empty IFS <%s> <%s> <%s>\n' "$at" "$array_at" "$removed"
unset IFS
star=$* at=$@
printf 'unset IFS <%s> <%s>\n' "$star" "$at"
""",
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-unset-scalar-zero-array-subscript", "./scalar.sh",
        files={"scalar.sh": b"""scalar=held
unset 'scalar[0]'
printf 'zero:%s:<%s>\\n' "$?" "${scalar-unset}"
scalar=held
unset 'scalar[4-4]'
printf 'arithmetic:%s:<%s>\\n' "$?" "${scalar-unset}"
scalar=held
unset 'scalar[-1]'
printf 'negative:%s:<%s>\\n' "$?" "${scalar-unset}"
unset 'scalar[@]'
printf 'all:%s:<%s>\\n' "$?" "${scalar-unset}"
unset 'scalar[]'
printf 'empty:%s:<%s>\\n' "$?" "${scalar-unset}"
readonly scalar=frozen
unset 'scalar[0]'
printf 'readonly:%s:<%s>\\n' "$?" "${scalar-unset}"
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-conditional-array-pattern-removal", "-c",
        r"""foo=(0 0 0)
[[ -z ${foo[@]#0} ]]
status=$?
bar=${foo[@]#0}
printf 'status:<%s> bar:<%s> values:<%s>\n' "$status" "$bar" "${foo[*]}"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-parameter-default-operators", "-c",
        r"""unset WBASH_PARAM_UNSET
WBASH_PARAM_EMPTY=
WBASH_PARAM_INNER='nested value'
WBASH_PARAM_SET=present
printf '<%s>\n' "${WBASH_PARAM_UNSET-default}" "${WBASH_PARAM_UNSET:-${WBASH_PARAM_INNER}}" ${WBASH_PARAM_UNSET:-${WBASH_PARAM_INNER}} "${WBASH_PARAM_EMPTY-default}" "${WBASH_PARAM_EMPTY:-fallback}" "${WBASH_PARAM_SET:-fallback}" "${WBASH_PARAM_UNSET+alternate}" "${WBASH_PARAM_UNSET:+alternate}" "${WBASH_PARAM_EMPTY+alternate}" "${WBASH_PARAM_EMPTY:+alternate}" "${WBASH_PARAM_SET+alternate}" "${WBASH_PARAM_SET:+alternate}"
""",
    ),
    public_invocation(
        "public-parameter-operators-quoting", "-c",
        r"""unset WBASH_PARAM_UNSET
WBASH_PARAM_INNER='nested value'
printf '<%s>\n' "${WBASH_PARAM_UNSET:-"two words"}" WBASH_PARAM_GLOB_* "${WBASH_PARAM_UNSET:-WBASH_PARAM_GLOB_*}" ${WBASH_PARAM_UNSET:-a;b} ${WBASH_PARAM_UNSET:-\}}
IFS=,
printf 'ifs=<%s>\n' ${WBASH_PARAM_UNSET:-two words}
""",
        files={"WBASH_PARAM_GLOB_TARGET.txt": b"match\n"},
        windows_files={"WBASH_PARAM_GLOB_TARGET.txt": b"match\n"},
    ),
    public_invocation(
        "public-set-nounset", "-c",
        r"""unset missing
set -u
printf 'fallback:<%s>\n' "${missing:-fallback}"
printf 'specials:<%s><%s>\n' "$@" "$*"
( set +u; printf 'child:<%s>\n' "$missing" )
printf 'before\n'
printf '<%s>\n' "$missing"
printf 'after\n'
""",
        status=127,
        exact_stderr=True,
    ),
    public_invocation(
        "public-set-nounset-length", "-c",
        r"""unset missing
set -u
printf '<%s>\n' "${#missing}"
""",
        status=127,
        exact_stderr=True,
    ),
    public_invocation(
        "public-set-nounset-positional", "-c",
        r"""set -u
printf '<%s>\n' "$1"
""",
        status=127,
        exact_stderr=True,
    ),
    public_invocation(
        "public-set-nounset-workers", "-c",
        r"""unset missing
set -u
printf '<%s>\n' "$missing" | cat
( printf '<%s>\n' "$missing" )
printf 'sub:<%s>\n' "$(printf '<%s>' "$missing")"
printf 'after\n'
""",
        exact_stderr=True,
    ),
    *(
        public_invocation(
            f"public-set-nounset-{name}", "-c",
            f"unset missing\nset -u\n{command}; printf 'same\\n'\nprintf 'after\\n'\n",
            status=127,
            exact_stderr=True,
        )
        for name, command in (
            ("substring", r"""printf '<%s>\n' "${missing:0}" """),
            ("pattern-removal", r"""printf '<%s>\n' "${missing#*}" """),
            ("arithmetic-expansion", r"""printf '<%s>\n' "$((missing))" """),
            ("arithmetic-compound-assignment", r"""printf '<%s>\n' "$((missing += 1))" """),
            ("arithmetic-offset", r"""value=abc; printf '<%s>\n' "${value:missing}" """),
            ("arithmetic-length", r"""value=abc; printf '<%s>\n' "${value:0:missing}" """),
            ("arithmetic-recursive-value", r"""ref=missing; printf '<%s>\n' "$((ref))" """),
            ("arithmetic-exported-unset", r"""export missing; printf '<%s>\n' "$((missing))" """),
            ("arithmetic-command", "((missing++))"),
            ("let", "! let missing"),
            ("arithmetic-for", r"""for ((index=0; index<1; missing)); do index=1; printf 'body\n'; done"""),
            ("case-pattern", r"""case value in "$((missing))") printf 'body\n';; esac"""),
            ("for-words", r"""for value in "$((missing))"; do printf 'body\n'; done"""),
        )
    ),
    public_invocation(
        "public-set-nounset-arithmetic-valid", "-c",
        """unset missing
set -u
printf 'skip:%s:%s:%s\\n' "$((0 && missing))" "$((1 || missing))" "$((1 ? 4 : missing))"
printf 'assign:%s:%s\\n' "$((missing = 7))" "$missing"
missing=
printf 'empty:%s\\n' "$((missing))"
unset missing
set +u
printf 'disabled:%s\\n' "$((missing))"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-set-nounset-arithmetic-workers", "-c",
        """unset missing
set -u
(let missing; printf 'child\\n'); printf 'child:%s\\n' "$?"
output=$(printf '<%s>\\n' "$((missing))"; printf 'child\\n'); printf 'subst:%s:<%s>\\n' "$?" "$output"
printf '' | ((missing)); printf 'compound:%s\\n' "$?"
printf '' | let missing; printf 'builtin:%s\\n' "$?"
printf '' | printf '<%s>\\n' "$((missing))"; printf 'expansion:%s\\n' "$?"
printf '' | (printf '<%s>\\n' "$((missing))"; printf 'child\\n'); printf 'group:%s\\n' "$?"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-set-nounset-script", "nounset.sh",
        files={"nounset.sh": NOUNSET_SCRIPT},
        status=1,
        exact_stderr=True,
    ),
    Case(
        "public-set-nounset-stdin", "bash -s < input",
        files={"input": NOUNSET_SCRIPT},
        status=1,
        exact_stderr=True,
        public_arguments=("-s",),
        public_stdin=NOUNSET_SCRIPT,
    ),
    public_invocation(
        "public-parameter-assignment-operators", "-c",
        r"""unset WBASH_PARAM_ASSIGN WBASH_PARAM_EMPTY
WBASH_PARAM_PRESENT=present
printf '<%s>\n' "${WBASH_PARAM_ASSIGN=assigned}" "$WBASH_PARAM_ASSIGN" "${WBASH_PARAM_EMPTY:=nonempty}" "$WBASH_PARAM_EMPTY" "${WBASH_PARAM_PRESENT:=unused}" "$WBASH_PARAM_PRESENT"
""",
    ),
    public_invocation(
        "public-parameter-operators-positionals", "-c",
        r"""false
printf '<%s>\n' "${0:-shell}" "${1:-first}" "${2:-second}" "${?:-zero}"
""",
        "command-name", "provided",
    ),
    public_invocation(
        "public-parameter-length", "-c",
        r"""unset wbash_length_unset
value='é中🙂é'; empty=''
LC_ALL=C
printf 'bytes:%s:%s:%s:%s:%s:%s\n' "${#value}" "${#0}" "${#1}" "${#10}" "${#13}" "${#wbash_length_unset}"
LC_ALL=C.UTF-8
printf 'characters:%s:%s:%s:%s\n' "${#value}" "${#0}" "${#1}" "${#empty}"
printf 'arguments:%s:%s:%s:%s\n' "${#}" "${#@}" "${#*}" "${##}"
( exit 127 ); printf 'status:%s:%s\n' "${#?}" "$?"
printf 'nested:%s\n' "${wbash_length_unset:-${#value}}"
printf 'worker:%s:%s\n' "${#value}" "${#@}" | cat
cat <<EOF
here:${#value}:${#@}
EOF
IFS=2; value=ab; set -- _${#value}_ "${#value}"
printf 'fields:%s:<%s>:<%s>:<%s>\n' "$#" "$1" "$2" "$3"
""",
        "长度", "🙂 é", "", "3", "4", "5", "6", "7", "8", "9", "tenth", "11", "12",
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-parameter-substring", "-c",
        r"""unset missing
value=0123456789; index=2
printf 'slices=<%s><%s><%s><%s><%s>\n' "${value:2}" "${value:2:3}" "${value: -3:2}" "${value:1:-2}" "${value: -5:-2}"
printf 'empty=<%s><%s><%s><%s><%s>\n' "${value:10}" "${value:50}" "${value: -50}" "${value:2:}" "${missing:1:2}"
printf 'arithmetic=<%s><%s><%s><%s>\n' "${value:index+1:2}" "${value:1 ? 2 : 3:2}" "${value:${missing:-3}:2}" "${value:$(printf 4):2}"
printf 'position=<%s>,name=<%s>,nargs=<%s>\n' "${1:2:2}" "${0:2:2}" "${#:0:1}"
printf 'default=<%s>,negative=<%s>\n' "${value:-3}" "${value: -3}"
side=0; printf 'lazy=<%s><%s>:%s\n' "${value:90:side=7}" "${missing:side=9}" "$side"
value='aé中🙂z'
LC_ALL=C.UTF-8; printf 'characters=<%s><%s>\n' "${value:1:3}" "${value: -2:1}"
LC_ALL=C; printf 'bytes=<%s><%s><%s>\n' "${value:1:5}" "${value:6:4}" "${value:2:0}"
IFS=,; value='xa,bz'; set -- ${value:1:3} "${value:1:3}"
printf 'fields:%s:<%s>:<%s>:<%s>\n' "$#" "$1" "$2" "$3"
value='x*.txtx'; printf 'glob=<%s><%s>\n' ${value:1:5} "${value:1:5}"
printf 'worker=<%s>\n' "${value:1:5}" | cat
cat <<EOF
here:<${value:1:5}>
EOF
""",
        "test-name", "abcd",
        files={"match.txt": b""},
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-parameter-substring-errors", "-c",
        r"""value=0123456789
printf 'before\n'; printf '<%s>\n' "${value:8:-4}"; printf 'skipped\n'
printf 'after:%s\n' "$?"
if false; then printf '%s\n' "${value:}"; fi
printf 'unreached:%s\n' "$?"
printf 'malformed-before\n'; printf '<%s>\n' "${value:}"; printf 'skipped\n'
printf 'malformed-after:%s\n' "$?"
""",
        environment={"LC_ALL": "C"},
    ),
    public_invocation(
        "public-positional-substrings", "-c",
        r"""set -- 'a b' '' 'c,d' tail
printf 'whole:<%s>\n' "${@:0}"
printf 'prefix:<%s>\n' "left${@:1:3}right"
printf 'last:<%s>\n' "${@: -2}"
printf 'empty:<%s>\n' "${@:0:0}" after
printf 'outside:<%s>\n' "${@: -6:1}" after
printf 'name:<%s>\n' "${@: -5:1}"
IFS=,
printf 'star:<%s>\n' "${*:1:3}"
printf 'unquoted-at:<%s>\n' ${@:1:3}
printf 'unquoted-star:<%s>\n' ${*:1:3}
value="${@:1:3}"; printf 'assignment:<%s>\n' "$value"
value=${@:1:3}; printf 'assignment-unquoted:<%s>\n' "$value"
value="${*:1:3}"; printf 'assignment-star:<%s>\n' "$value"
printf 'worker:<%s>\n' "${@:2:2}" | cat
cat <<EOF
here:<${@:1:3}>:<${*:1:3}>
EOF
set --
printf 'zero:<%s>\n' "${@:0}" "${@:1}" "${*:0}" "${*:1}" after
set -- first last
printf 'error-before\n'; printf '%s\n' "${@:1:-1}"; printf 'skipped\n'
printf 'error-after:%s\n' "$?"
""",
        "zero",
        environment={"LC_ALL": "C"},
    ),
    public_invocation(
        "public-parameter-pattern-removal", "-c",
        r"""value=abcabc
pattern='a*'
printf '<%s>\n' "${value#a*c}" "${value##a*c}" "${value%c}" "${value%%b*c}" "${value#z*}" "${value#$pattern}" "${value#"$pattern"}"
unset missing
printf 'unset=<%s> empty=<%s>\n' "${missing#*}" "${value%z*}"
""",
    ),
    public_invocation(
        "public-parameter-pattern-locale", "-c",
        r"""shopt -s nocasematch
value=ABC
printf 'nocase=<%s>\n' "${value#abc}"
LC_ALL=C
value=éx
printf 'bytes=<%s>\n' "${value#??}"
""",
    ),
    public_invocation(
        "public-parameter-pattern-replacement", "-c",
        r"""value=abcabc
replacement='two words'
printf '<%s>\n' "${value/b/X}" "${value//b/X}" "${value/#a/X}" "${value/%c/X}" "${value/z/X}" "${value/b/$replacement}" "${value/b*c/X}"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-export-unset-variable", "-c",
        """export WBASH_EXPORTED_LATER
WBASH_EXPORTED_LATER=visible
bash -c 'printf "%s\\n" "$WBASH_EXPORTED_LATER"'
""",
        public_windows_arguments=(
            "-c",
            "export WBASH_EXPORTED_LATER; WBASH_EXPORTED_LATER=visible; cmd.exe /d /c echo %WBASH_EXPORTED_LATER% | tr -d '\\r'",
        ),
    ),
    public_invocation(
        "public-set-allexport", "-c",
        """unset WBASH_ALLEXPORT_ONE WBASH_ALLEXPORT_OPTION WBASH_ALLEXPORT_OFF
set -a
WBASH_ALLEXPORT_ONE=one
set +a
WBASH_ALLEXPORT_OFF=off
set -o allexport
WBASH_ALLEXPORT_OPTION=option
set +o allexport
export -p | grep WBASH_ALLEXPORT
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-array-shell-operator-elements", "-c",
        """values=(first '&' second '<' '<>' '>' '!')
printf '<%s>\\n' "${values[@]}"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-indexed-array-substring", "-c",
        r"""values=(alpha "two words" gamma delta)
printf 'unquoted-at:<%s>\n' ${values[@]:1:2}
printf 'quoted-at:<%s>\n' "${values[@]:1:2}"
printf 'quoted-star:<%s>\n' "${values[*]:1:2}"
printf 'negative-offset:<%s>\n' "${values[@]: -2}"
IFS=,
printf 'ifs-star:<%s>\n' "${values[*]:1:2}"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-indexed-array-keys", "-c",
        r"""values=([1]=one [5]="" [14]=last)
IFS=,
set -- "pre${!values[@]}post" "${!values[*]}"
printf '<%s>\n' "$@"
IFS=
set -- ${!values[*]} ${!values[@]}
printf '[%s]\n' "$@"
set -u
empty=()
unset missing
set -- "${!empty[@]}" "${!missing[@]}" "${!missing[*]}"
printf 'empty:%s:<%s>\n' "$#" "$1"
printf 'worker:%s\n' "$(printf '%s;' "${!values[@]}")"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-indexed-array-sparse-slices", "-c",
        r"""values=([1]=one [2]="" [4]="four words" [7]=seven)
set -- "${values[@]:1:3}"; printf 'argc:%s\n' "$#"; printf '<%s>\n' "$@"
set -- "${values[@]:3:3}"; printf 'argc:%s\n' "$#"; printf '<%s>\n' "$@"
set -- "${values[@]: -3:2}"; printf 'argc:%s\n' "$#"; printf '<%s>\n' "$@"
set -- "${values[@]: -9}" "${values[@]:8:4}"; printf 'out:%s\n' "$#"
IFS=,; printf 'star:<%s>\n' "${values[*]:1:3}"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-scalar-array-parameters", "-c",
        r"""plain=nordholz; empty=''; export WBASH_SCALAR_ARRAY=extra
printf '<%s>\n' "${plain[0]}" "${plain[1]}" "${#plain[$((0))]}" \
    "${#plain[@]}" "${plain[@]}" "${!plain[@]}" "${#empty[@]}" \
    "${!empty[@]}" "${WBASH_SCALAR_ARRAY[0]}" "${!WBASH_SCALAR_ARRAY[*]}"
printf 'slice:<%s>\n' "${plain[@]:1:2}" "${plain[*]:0:2}"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-declare-array-compound-initializer", "-c",
        r"""values=(alpha "two words" gamma)
declare -a snapshot='([1]=first [4]="two words" tail)'
declare -a copy='("${values[@]}")'
declare -p snapshot copy
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-declare-array-subscript-literal-value", "-c",
        "declare -a WBASH_DECL_ELEMENT[10]=test; declare -a WBASH_DECL_ELEMENT[10]='(test)'; declare -p WBASH_DECL_ELEMENT",
        exact_stderr=True,
    ),
    public_invocation(
        "public-readonly-indexed-arrays", "-c",
        """values=(first "two words")
readonly -a values
declare -ar snapshot=(left right)
readonly -a
declare -ar
set -o posix
readonly -a
set +o posix
values[1]=changed
unset 'values[0]'
printf 'values=<%s>\\n' "${values[@]}"
printf 'snapshot=<%s>\\n' "${snapshot[@]}"
""",
    ),
    public_invocation(
        "public-unset-function", "-c",
        "temporary() { printf 'called\\n'; }; type -t temporary; unset -f temporary; type -t temporary || printf 'removed\\n'; unset -f missing; printf 'status:%s\\n' \"$?\"",
    ),
    public_invocation(
        "public-brace-expansion", "-c",
        r"""printf '<%s>\n' x{1..3}y {3..1} {1..5..2}
printf '<%s>\n' pre{a,{b,c}}post
printf '<%s>\n' {01..03} {10..1..-3}
value='{6..8}'
printf '<%s>\n' "{1..3}" \{1..3\} "$value"
for item in x{1,2}; do printf 'for=<%s>\n' "$item"; done
case item2 in item{1,2}) printf 'case=matched\n';; *) printf 'case=literal\n';; esac
for ((index=0; index<1; index++)); do printf '<%s>\n' x{a,b}; done
""",
    ),
    public_invocation(
        "public-brace-contexts", "-c",
        r"""WBASH_BRACE_ASSIGNMENT={left,right}
printf 'assignment=<%s>\n' "$WBASH_BRACE_ASSIGNMENT"
printf 'arguments=<%s>\n' x={left,right}
: >{brace-left,brace-right}
printf 'redirection-status=%s\n' "$?"
""",
        presence={
            "brace-left": False,
            "brace-right": False,
            "{brace-left,brace-right}": False,
        },
    ),
    public_invocation(
        "public-let-arithmetic", "-c",
        r"""count=2
let 'count += 3'
printf 'value:%s status:%s\n' "$count" "$?"
let 'count = 0'
printf 'zero:%s status:%s\n' "$count" "$?"
let 'count = 4' 'count - 1'
printf 'last:%s status:%s\n' "$count" "$?"
let 'count++' | cat
printf 'pipeline:%s\n' "$count"
type -t let
""",
    ),
    public_invocation(
        "public-basic-status-builtins", "-c",
        r""":; printf 'colon:%s\n' "$?"
true; printf 'true:%s\n' "$?"
false; printf 'false:%s\n' "$?"
! true; printf 'not-true:%s\n' "$?"
! false; printf 'not-false:%s\n' "$?"
false || printf 'or\n'
true && printf 'and\n'
! true | cat; printf 'pipeline:%s\n' "$?"
echo ! true
if ! false; then printf 'if-negated\n'; fi
type -t : true false
""",
    ),
    Case("chmod-readonly", "chmod u-w input && stat -c %a input && chmod u+w input && stat -c %a input",
         {"input": b"hello\n"}),
    Case("chmod-reference", "chmod 444 source && chmod --reference=source input && stat -c %a input",
         {"source": b"", "input": b"hello\n"}),
    Case("chmod-umode", "chmod u+x input; stat -c %a input",
         {"input": b"hello\n"}, windows="chmod u+x input && exit 99; stat -c %a input"),
    Case("ownership-reference", "chown --reference=source input && chgrp --reference=source input",
         {"source": b"", "input": b"hello\n"}),
    Case("ownership-names", "chown root input && chgrp root input",
         {"input": b"hello\n"}, windows='chown "$WBASH_TEST_OWNER" input && chgrp "$WBASH_TEST_GROUP" input'),
    Case("attr-immutable", "chattr +i input && lsattr -d input && chattr -i input && lsattr -d input",
         {"input": b"hello\n"}, ext4=True),
    Case("attr-unsupported", "chattr +a input && chattr -a input",
         {"input": b"hello\n"}, status=1, reference_status=0, ext4=True),
    Case("fattr-value", "setfattr -n user.note -v 'hello world' input && getfattr -d input",
         {"input": b"hello\n"}, ext4=True),
    Case("fattr-binary", "setfattr -n user.binary -v 0x00ff0d0a input && "
         "getfattr -n user.binary --only-values input && getfattr -d -e base64 input",
         {"input": b"hello\n"}, ext4=True),
    Case("fattr-remove", "setfattr -n user.note -v 0sYWJj input && setfattr -x user.note input && getfattr -d input",
         {"input": b"hello\n"}, ext4=True),
    Case("fattr-missing", "getfattr -n user.missing input",
         {"input": b"hello\n"}, status=1, ext4=True),
    Case("acl-named", "setfacl -m u:65534:r-- input && getfacl -n input && setfacl -x u:65534 input && getfacl -n input",
         {"input": b"hello\n"}, ext4=True,
         windows="setfacl -m u:S-1-5-11:r-- input && getfacl -n input && "
                 "setfacl -x u:S-1-5-11 input && getfacl -n input"),
    Case("acl-preview", "setfacl --test -m u:65534:r-- input",
         {"input": b"hello\n"}, ext4=True, windows="setfacl --test -m u:S-1-5-11:r-- input"),
    Case("shred-exact", "shred -n0 -z -x input && wc -c input && od -An -tx1 input",
         {"input": b"abc"}),
    Case("shred-rounded", "shred -n0 -z input && wc -c input && od -An -tx1 -N8 input",
         {"input": b"abc"}),
    Case("shred-prefix", "shred -n0 -z -s6 input && od -An -tx1 input",
         {"input": b"abcdefghijkl"}),
    Case("shred-unlink", "shred -n0 -z --remove=unlink input",
         {"input": b"abc"}, {"input": False}),
    Case("shred-rename", "shred -n0 -z -u input",
         {"input": b"abc"}, {"input": False}),
    Case("shred-pipe", "shred -n1 -z -s6 - | wc -c", exact_stderr=True),
    Case("sync-file", "sync -d input && sync input", {"input": b"hello\n"}),
    Case("sync-missing", "sync absent", status=1),
    Case("find-name-intersection", "find tree -name 'keep*' -type f -name '*.txt' -print0",
         {"tree/keep.txt": b"", "tree/keep.bin": b"", "tree/skip.txt": b""}),
    Case("find-type-intersection", "find tree -type f -type d -print0",
         {"tree/file": b"", "tree/dir": None}),
    Case("find-iname", "find tree -type f -iname '[a-z]*.TXT' -print0",
         {"tree/About.tXt": b"", "tree/sub/ab.TXT": b"", "tree/Z.md": b"", "tree/É.txt": b""}),
    Case("find-literal-brackets", r"find tree -name 'bracket\[1\].txt' -o -name '[]]ending.txt'",
         {"tree/bracket[1].txt": b"", "tree/bracket1.txt": b"", "tree/]ending.txt": b""}),
    Case("find-path-prune", "find tree -path 'tree/cache' -prune -o -type f -print0",
         {"tree/cache/skip.txt": b"", "tree/src/cache/keep.txt": b""}),
    Case("find-wholename-relative", "find ./tree -wholename './tree/*.txt' -print0",
         {"tree/top.txt": b"", "tree/sub/.hidden.txt": b"", "tree/sub/other.md": b""}),
    Case("find-path-preserves-start", "find ./tree -path 'tree/*.txt' -print0",
         {"tree/top.txt": b"", "tree/sub/keep.txt": b""}),
    Case("find-path-backslashes", "find tree -ipath 'TREE/SUB/*.TXT' -print0",
         {"tree/Sub/Keep.txt": b"", "tree/Other.txt": b""},
         windows=r"find tree -ipath 'TREE\SUB\*.TXT' -print0"),
    Case("find-iwholename", "find tree -iwholename 'TREE/HIDDEN.TXT' -print0",
         {"tree/hidden.txt": b"", "tree/sub/hidden.txt": b""}),
    Case("find-absolute-path-pattern",
         'find "$PWD/space tree" -path "$PWD/space tree/*.txt" -print | wc -l',
         {"space tree/sub/测试 file.txt": b"", "space tree/other.md": b""},
         windows='find "$WBASH_FIND_ROOT" -path "$WBASH_FIND_ROOT/*.txt" -print | wc -l',
         windows_environment={"WBASH_FIND_ROOT": r"{cwd}\space tree"}),
    Case("find-or-precedence", "find tree -name skip -o -type f -name '*.txt' -print0",
         {"tree/skip": b"", "tree/keep.txt": b"", "tree/other.bin": b""}),
    Case("find-group-negation", r"find tree -type f -a \( -name '*.txt' -or -name '*.md' \) -and ! -empty -print0",
         {"tree/one.txt": b"x", "tree/two.md": b"x", "tree/empty.md": b"", "tree/no.bin": b"x"}),
    Case("find-prune", "find tree -type d -name cache -prune -o -type f -print0",
         {"tree/cache/skip.txt": b"", "tree/src/keep.txt": b""}),
    Case("find-prune-default-print", "find tree -name cache -prune",
         {"tree/cache/skip.txt": b"", "tree/src/keep.txt": b""}),
    Case("find-prune-short-circuit", "find tree -false -prune -o -type f -print0",
         {"tree/cache/keep.txt": b""}),
    Case("find-print-actions", "find input -false -a -print0 , -print -print0",
         {"input": b""}),
    Case("find-quit", "find first second -print0 -quit", {"first": b"", "second": b""}),
    Case("find-quit-in-directory", "find tree second -type f -print0 -quit , -false",
         {"tree/sub/first": b"", "second": b""}),
    Case("find-quit-implicit", "find first second -quit", {"first": b"", "second": b""}),
    Case("find-invalid-group", r"find input -print \( -true -o \)", {"input": b""},
         status=2, reference_status=1),
    Case("find-exec-substitution",
         r"find 'tree/测试 file' -exec printf '%s\0' 'left:{}:right:{}' \;",
         {"tree/测试 file": b""}),
    Case("find-exec-predicate",
         r"find same different -exec cmp -s reference {} \; -print0",
         {"same": b"same", "different": b"changed", "reference": b"same"}),
    Case("find-exec-nonzero",
         r"find different -exec cmp -s reference {} \;",
         {"different": b"changed", "reference": b"same"}),
    Case("find-exec-batch",
         "find first 'second file' -exec printf '[%s]\\n' '{}' +",
         {"first": b"", "second file": b""}),
    Case("find-exec-batch-failure",
         "find different -exec cmp -s reference '{}' + -print0",
         {"different": b"changed", "reference": b"same"}, status=1),
    Case("find-exec-batch-quit",
         "find first second -exec cat '{}' + -quit",
         {"first": b"first\n", "second": b"second\n"}),
    Case("find-exec-no-matches",
         "find input -false -exec wbash-missing-command '{}' +", {"input": b""}),
    Case("find-exec-missing-command",
         r"find input -exec wbash-missing-command '{}' \; -o -print0", {"input": b""}),
    Case("find-exec-missing-batch-command",
         "find input -exec wbash-missing-command '{}' + -print 2>&1",
         {"input": b""}, status=1),
    Case("find-exec-redirected-input",
         r"find first second -exec cat \; <contents >out && cat out",
         {"first": b"", "second": b"", "contents": b"bytes\r\n\0"}, {"out": True}),
    Case("find-exec-pipeline-input",
         r"printf 'pipe\0' | find input -exec cat \; | wc -c", {"input": b""}),
    Case("find-exec-output-order",
         r"find first second -print -exec printf '[%s]\n' '{}' \; 2>&1 | cat",
         {"first": b"", "second": b""}),
    Case("find-exec-invalid-batch",
         "find input -exec cat '{}' '{}' +", {"input": b""}, status=2, reference_status=1),
    Case("find-size-bytes", "find tree -type f -size +4c -size -9c -print0",
         {"tree/small": b"abc", "tree/exact": b"123456", "tree/large": b"1234567890"}, status=0),
    Case("find-size-blocks", "find tree -type f -size 1k -print0",
         {"tree/empty": b"", "tree/rounded": b"x" * 1023, "tree/large": b"x" * 1025}),
    Case("find-depth-empty", "find tree -mindepth 2 -empty -print0",
         {"tree/dir/empty": b"", "tree/dir/where": None, "tree/near": b""}),
    Case("find-mtime", "touch tree/new && find tree -type f -mtime +1 -print0 && "
         "find tree -type f -mmin -5 -newer tree/old -print0", {"tree/old": b""}),
    Case("diff-directory", "diff left right", DIRECTORY_DIFF, status=1),
    Case("diff-directory-recursive", "diff -r left right", DIRECTORY_DIFF, status=1),
    Case("diff-directory-brief", "diff -qrs left right", DIRECTORY_DIFF, status=1),
    Case("diff-regular-in-directory", "diff left changed", dict(DIRECTORY_DIFF, changed=b"outside\n"), status=1),
    Case("diff-binary", "diff old new", {"old": b"\0one", "new": b"\0two"}, status=1),
    Case("diff-multiple-hunks", "diff -U1 old new",
         {"old": LINES, "new": LINES.replace(b"02", b"two").replace(b"11", b"eleven")}, status=1),
    Case("diff-apply", 'diff -u "old file" "new file" >fix; patch -s -i fix "old file" && cat "old file"',
         {"old file": LINES, "new file": LINES.replace(b"02", b"two").replace(b"11", b"eleven")}),
    Case("ll-alias", "ls -l input", {"input": b"123456\n"}, windows="ll input"),
    Case("patch-ed-from-diff3", "diff3 -e mine base other | patch -s -e mine && cat mine", MERGE_FILES),
    Case("patch-unified", "patch -p1 -i fix && cat note", PATCH_FILES),
    Case("patch-reverse", "patch -p1 -R -i fix && cat note",
         dict(PATCH_FILES, note=b"hello\nnew\nend\n")),
    Case("patch-offset", "patch -p1 -i fix && cat note note.orig",
         dict(PATCH_FILES, note=b"prefix\nhello\nold\nend\n"), {"note.orig": True}),
    Case("patch-fuzz", "patch -p1 -i fix && cat note",
         dict(PATCH_FILES, note=b"other\nold\nend\n"), {"note.orig": True}),
    Case("patch-no-fuzz", "patch -s -F0 --no-backup-if-mismatch -p1 -i fix",
         dict(PATCH_FILES, note=b"other\nold\nend\n"), {"note.rej": True, "note.orig": False}, status=1),
    Case("patch-quiet-reject", "patch -s -f -p1 -i fix -r rejects; cat note rejects",
         dict(PATCH_FILES, note=b"conflict\none\ntwo\n"), {"rejects": True}),
    Case("patch-repeat", "patch -N -p1 -i fix",
         dict(PATCH_FILES, note=b"hello\nnew\nend\n"), {"note.rej": True}, status=1),
    Case("patch-batch-reverse", "patch -t -p1 -i fix && cat note",
         dict(PATCH_FILES, note=b"hello\nnew\nend\n")),
    Case("patch-dry-out", "patch --dry-run -p1 -i fix && patch -o new -p1 -i fix && cat note new",
         PATCH_FILES, {"new": True}),
    Case("patch-normal-context", "diff old new >normal; patch -i normal target && cat target; "
         "patch -R -i context target && cat target",
         {"old": b"one\ntwo\n", "new": b"one\nchanged", "target": b"one\ntwo\n",
          "context": b"*** old\n--- new\n***************\n*** 1,2 ****\n  one\n! two\n"
                     b"--- 1,2 ----\n  one\n! changed\n\\ No newline at end of file\n"}),
    Case("patch-context-insert", "patch -i fix target && cat target",
         {"target": b"a\nc\n",
          "fix": b"*** old\n--- new\n***************\n*** 1,2 ****\n--- 1,3 ----\n  a\n+ b\n  c\n"}),
    Case("patch-create-delete", "patch -p1 -i fix && cat folder/new && patch -p1 -R -i fix",
         {"fix": PATCH_CREATE}, {"folder/new": False}),
    Case("patch-create-multi", "patch -p1 -i fix && cat note folder/new",
         dict(PATCH_FILES, fix=PATCH_TEXT + PATCH_CREATE), {"folder/new": True}),
    Case("patch-backup", "cat fix | patch -b -z .save && cat note note.save",
         PATCH_FILES, {"note.save": True}),
    Case("patch-space-path", "patch -p1 -i fix && cat 'folder name/测试 file'",
         {"folder name/测试 file": PATCH_FILES["note"],
          "fix": PATCH_TEXT.replace(b"a/note", 'a/folder name/测试 file\t'.encode())
                           .replace(b"b/note", 'b/folder name/测试 file\t'.encode())}),
    Case("patch-ignore-space", "patch -l -p1 -i fix && cat note",
         {"note": b"hello\nold\t words\nend\n", "fix": PATCH_TEXT.replace(b"-old", b"-old words")}),
    Case("patch-bad-input", "patch note -i fix", dict(PATCH_FILES, fix=b"not a patch\n"),
         {"note.orig": False, "note.rej": False}, status=2, exact_stderr=True),
    Case("diff3-report", "diff3 mine base other", MERGE_FILES),
    Case("diff3-report-tab", "diff3 -T mine base other", MERGE_CONFLICT),
    Case("diff3-clean", "diff3 -m mine base other", MERGE_FILES),
    Case("diff3-conflict", "diff3 -m -L LOCAL -L ORIGINAL -L REMOTE mine base other", MERGE_CONFLICT, status=1),
    Case("diff3-merge-overlap", "diff3 -mX mine base other", MERGE_CONFLICT, status=1),
    Case("diff3-merge-easy", "diff3 -m3 mine base other", MERGE_CONFLICT),
    Case("diff3-ed", "diff3 -ei mine base other", MERGE_CONFLICT),
    Case("diff3-ed-marked", "diff3 -A mine base other", MERGE_CONFLICT, status=1),
    Case("diff3-ed-dots", "diff3 -ei mine base other",
         {"mine": b"a\nend\n", "base": b"a\nend\n", "other": b".\n..\nend\n"}),
    Case("diff3-adjacent", "diff3 mine base other; diff3 -m mine base other",
         {"mine": b"A\nb\nc\n", "base": b"a\nb\nc\n", "other": b"a\nB\nc\n"}, status=1),
    Case("diff3-coincident", "diff3 mine base other; diff3 -m mine base other",
         {"mine": b"X\na\n", "base": b"a\n", "other": b"X\na\n"}, status=1),
    Case("diff3-stdin", "cat other | diff3 -m mine base -", MERGE_FILES),
    Case("diff3-missing-newline", "diff3 mine base other; diff3 -m mine base other",
         {"mine": b"LEFT", "base": b"BASE\n", "other": b"RIGHT"}, status=1),
    Case("diff3-binary", "diff3 mine base other",
         {"mine": b"A\0\n", "base": b"B\0\n", "other": b"B\0\n"}, status=2, exact_stderr=True),
    Case("sdiff-width", "sdiff -w26 left right", SIDE_FILES, status=1),
    Case("sdiff-expanded", "sdiff -tw26 left right", SIDE_FILES, status=1),
    Case("sdiff-common", "sdiff -lw26 left right; sdiff -sw26 left right", SIDE_FILES, status=1),
    Case("sdiff-insert", "sdiff -w22 left right", {"left": b"line", "right": b"line \n\nnewline\nextra\n"},
         status=1),
    Case("sdiff-whitespace", "sdiff -w24 -ibB --strip-trailing-cr left right",
         {"left": b"Hello\tthere\r\n\r\ntail \t \r\n", "right": b"hello there\ntail\n"}),
    Case("sdiff-merge", "printf 'l\\nr\\n' | sdiff -o result -w30 left right || echo different; cat result",
         SIDE_FILES, {"result": True}),
    Case("sdiff-binary", "sdiff left right", {"left": b"\0one", "right": b"\0two"}, status=1),
    Case("cpio-binary", f"{CPIO_NAMES} | cpio -o > backup && cpio -it < backup",
         CPIO_FILES, {"backup": True}, exact_stderr=True),
    Case("cpio-odc", f"{CPIO_NAMES} | cpio -o -H odc | cpio -it --quiet", CPIO_FILES),
    Case("cpio-newc", f"{CPIO_NAMES} | cpio -ocO backup && cpio -id -D output -I backup && "
         "cat 'output/input/a file' 'output/input/dir/child' 'output/input/dir/测试 file'",
         CPIO_FILES, {"backup": True, "output/input/dir/测试 file": True}, exact_stderr=True),
    Case("cpio-directory-create", "printf 'notes\\n' | cpio -o -D output -O backup --quiet && "
         "cpio -t --quiet -F backup",
         {"output/notes": b"body\n"}, {"backup": True, "output/backup": False}),
    Case("cpio-directory-pattern", "cpio -it -D output -E patterns -I backup --quiet",
         {"backup": CPIO_FIXTURE, "patterns": b"tests/notes\n", "output": None}),
    Case("cpio-directory-missing-archive", "cpio -it -D output -F ../backup",
         {"backup": CPIO_FIXTURE, "output": None}, status=2, exact_stderr=True),
    Case("cpio-nul", r"""printf '%s\0' 'input/a file' 'input/dir/测试 file' | cpio -0oHnewc --quiet | cpio -t --quiet""",
         CPIO_FILES),
    Case("cpio-select", f"{CPIO_NAMES} | cpio -oHnewc --quiet > backup; cpio -it --quiet -F backup '*/dir/*'; "
         "cpio -itf --quiet -F backup '*/dir/*'", CPIO_FILES),
    Case("cpio-crc-output", "cpio -i --quiet --to-stdout -F sample 'tests/notes'", {"sample": CPIO_FIXTURE}),
    Case("cpio-crc-verify", "cpio -i --quiet --only-verify-crc -F sample", {"sample": CPIO_FIXTURE}),
    Case("cpio-crc-time", "cpio -idm --quiet -F sample && stat -c %Y tests/notes", {"sample": CPIO_FIXTURE},
         {"tests/notes": True}, status=0),
    Case("cpio-crc-list", "cpio -itvn --quiet -F sample tests/notes", {"sample": CPIO_FIXTURE}),
    Case("cpio-links", "cpio -id --quiet < sample && cat link peer && printf update >link && cat peer",
         {"sample": CPIO_LINKS}, {"link": True, "peer": True}),
    Case("cpio-pass", f"{CPIO_NAMES} | cpio -pd --quiet output && cat 'output/input/dir/child'",
         CPIO_FILES, {"output/input/dir/child": True}),
    Case("cpio-blocks", f"{CPIO_NAMES} | cpio -o -B -H newc > backup && wc -c < backup",
         CPIO_FILES, {"backup": True}, exact_stderr=True),
    Case("cpio-missing", "printf 'absent\\n' | cpio -o -F backup --quiet",
         {}, {"backup": True}, status=2),
    Case("cpio-truncated", "cpio -it --quiet -F sample", {"sample": CPIO_FIXTURE[:80]}, status=2),
    Case("zipinfo-default", "zipinfo sample", ZIP_FIXTURE),
    Case("zipinfo-long-time", "zipinfo -lT sample", ZIP_FIXTURE),
    Case("zipinfo-ratio", "zipinfo -m sample", ZIP_FIXTURE),
    Case("zipinfo-totals", "zipinfo -t sample", ZIP_FIXTURE),
    Case("zipinfo-header", "zipinfo -h sample", ZIP_FIXTURE),
    Case("zipinfo-names", "zipinfo -2ht sample", ZIP_FIXTURE),
    Case("zipinfo-selected", "zipinfo -t sample 'prefix/*' -x '*b*'", ZIP_FIXTURE),
    Case("zipinfo-insensitive", "zipinfo -C1 sample LAST", ZIP_FIXTURE),
    Case("zipinfo-missing-member", "zipinfo -1 sample absent", ZIP_FIXTURE, status=11, exact_stderr=True),
    Case("zipinfo-missing-archive", "zipinfo -1 missing", ZIP_FIXTURE, status=9, exact_stderr=True),
    Case("zipinfo-comment", "zipinfo -hz sample",
         {"sample.zip": zip_fixture(ZIP_CONTENT, b"archive comment")}),
    Case("unzip-zipinfo-mode", "unzip -Z -t sample", ZIP_FIXTURE),
    Case("zless-archive", "zless -N '测试 file.gz' plain both.gz",
         {"测试 file.gz": gzip.compress(COMPRESSED_CONTENT, mtime=0), "plain": b"plain\r\n",
          "both.gz": gzip.compress(b"first") + gzip.compress(b"last\n")}),
    Case("zless-piped", "cat data.gz | zless -F", {"data.gz": gzip.compress(COMPRESSED_CONTENT)}),
    Case("zmore-archive", "zmore '测试 file.gz'", {"测试 file.gz": gzip.compress(COMPRESSED_CONTENT)}),
    Case("zmore-piped", "cat data.gz | zmore", {"data.gz": gzip.compress(COMPRESSED_CONTENT)}),
    Case("zmore-multiple", "zmore data.gz plain",
         {"data.gz": gzip.compress(COMPRESSED_CONTENT), "plain": b"plain\r\n"}),
    Case("zmore-suffix", "zmore testing", {"testing.gz": gzip.compress(COMPRESSED_CONTENT)}),
    Case("zmore-option", "zmore -s data.gz", {"data.gz": gzip.compress(COMPRESSED_CONTENT)}, status=1),
    Case("bzip2-pipe", "cat '测试 file' | bzip2 -1 | bunzip2", COMPRESSED_FILES),
    Case("bzip2-file", "bzip2 -k '测试 file' && bzcat '测试 file.bz2'", COMPRESSED_FILES,
         {"测试 file": True, "测试 file.bz2": True}),
    Case("bzip2-remove-input", "bzip2 '测试 file' && bzcat '测试 file.bz2'", COMPRESSED_FILES,
         {"测试 file": False, "测试 file.bz2": True}),
    Case("bzip2-concatenated", "bzcat union.bz2", COMPRESSED_FILES),
    Case("bunzip2-tar-suffix", "bunzip2 -k sample.tbz2 && cat sample.tar", COMPRESSED_FILES,
         {"sample.tbz2": True, "sample.tar": True}),
    Case("bunzip2-test", "bunzip2 -t data.bz2", COMPRESSED_FILES),
    Case("bunzip2-truncated", "bunzip2 -t truncated.bz2", COMPRESSED_FILES, status=2),
    Case("bunzip2-invalid", "bunzip2 invalid.bz2", COMPRESSED_FILES,
         {"invalid": False, "invalid.bz2": True}, status=2),
    Case("bzcat-force-plain", "bzcat -f broken", COMPRESSED_FILES),
    Case("bzip2-existing", "bzip2 -k data", {**COMPRESSED_FILES, "data": b"keep"}, status=1),
    Case("xz-pipe", "cat '测试 file' | xz -0 | unxz", COMPRESSED_FILES),
    Case("xz-file", "xz -k '测试 file' && xzcat '测试 file.xz'", COMPRESSED_FILES,
         {"测试 file": True, "测试 file.xz": True}),
    Case("xz-concatenated", "xzcat union.xz", COMPRESSED_FILES),
    Case("xz-single-stream", "xzcat --single-stream union.xz", COMPRESSED_FILES),
    Case("xz-custom-suffix", "xz -kS.xzdata -Ccrc32 '测试 file' && "
         "unxz -fS.xzdata '测试 file.xzdata' && cat '测试 file'", COMPRESSED_FILES,
         {"测试 file.xzdata": False, "测试 file": True}),
    Case("unxz-tar-suffix", "unxz sample.txz && cat sample.tar", COMPRESSED_FILES,
         {"sample.txz": False, "sample.tar": True}),
    Case("xz-test", "xz -t data.xz", COMPRESSED_FILES),
    Case("xz-truncated", "xz -t truncated.xz", COMPRESSED_FILES, status=1),
    Case("unxz-invalid", "unxz -f invalid.xz", {**COMPRESSED_FILES, "invalid": b"keep"},
         {"invalid": True, "invalid.xz": True}, status=1),
    Case("xzcat-force-plain", "xzcat -f broken", COMPRESSED_FILES),
    Case("xz-existing", "xz -k data", {**COMPRESSED_FILES, "data": b"keep"}, status=1),
    Case("xz-suffix-warning", "xz -k data.xz", COMPRESSED_FILES, status=2),
    Case("xz-no-warn", "xz -kQ data.xz", COMPRESSED_FILES),
    Case("locate-order", f"{LOCATE_UPDATE} && locate -d lookup.db ''", LOCATE_FILES, {"lookup.db": True}),
    Case("locate-nul", f"{LOCATE_UPDATE} && cat lookup.db | locate -0 -d - -b '*file'",
         LOCATE_FILES),
    Case("locate-existing", f"{LOCATE_UPDATE} && rm index/Z.txt && locate -b -d lookup.db Z.txt",
         LOCATE_FILES, {"index/Z.txt": False}),
    Case("locate-missing-entry", f"{LOCATE_UPDATE} && rm index/Z.txt && locate -e -b -d lookup.db Z.txt",
         LOCATE_FILES, {"index/Z.txt": False}, status=1),
    Case("locate-basic-regex", f"{LOCATE_UPDATE} && locate -d lookup.db -br 'r\\(ead\\)me$'",
         LOCATE_FILES),
    Case("locate-extended-regex", f"{LOCATE_UPDATE} && locate -d lookup.db --regex '/(readme|child)$'",
         LOCATE_FILES),
    Case("locate-intersection", f"{LOCATE_UPDATE} && locate -Abi -d lookup.db 'z*' '.txt'",
         LOCATE_FILES),
    Case("locate-query-limit", f"{LOCATE_UPDATE} && locate -cn2 -d lookup.db index", LOCATE_FILES),
    Case("locate-zero-limit", "locate -cn0 -d missing index"),
    Case("locate-count-miss", f"{LOCATE_UPDATE} && locate -bc -d lookup.db absent", LOCATE_FILES, status=1),
    Case("locate-missing-db", "locate -d missing index", status=1),
    Case("locate-quiet-missing-db", "locate -qd missing index", status=1),
    Case("locate-invalid-db", "locate -d broken index", {"broken": bytes(32)}, status=1),
    Case("locate-databases", f"{LOCATE_UPDATE} && updatedb -l0 -U other -o other.db && "
         "locate -bd lookup.db:other.db 'marker'", {**LOCATE_FILES, "other/marker": b""},
         windows=f"{LOCATE_UPDATE} && updatedb -l0 -U other -o other.db && locate -bd 'lookup.db;other.db' 'marker'"),
    Case("locate-statistics", f"{LOCATE_UPDATE} && locate -Sd lookup.db", LOCATE_FILES),
    Case("locate-db-fixture", "locate -d sample.db -b 'hello.txt'", {"sample.db": MLOCATE_FIXTURE}),
    Case("locate-no-args", "locate", status=1, exact_stderr=True),
    Case("updatedb-omit-by-name", f"{LOCATE_UPDATE} --prunenames 'skip a' && locate -d lookup.db ''",
         LOCATE_FILES),
    Case("updatedb-omit-by-path", f'{LOCATE_UPDATE} --prunepaths "$(pwd)/index/a" && locate -d lookup.db \'\'',
         LOCATE_FILES),
    Case("updatedb-verbose", f"{LOCATE_UPDATE} -v", LOCATE_FILES),
    Case("updatedb-rebuild", f"{LOCATE_UPDATE} && rm index/Z.txt && {LOCATE_UPDATE} && "
         "locate -d lookup.db -b Z.txt", LOCATE_FILES, {"lookup.db": True, "index/Z.txt": False}, status=1),
    Case("updatedb-preserve-db", f"{LOCATE_UPDATE} && updatedb -l0 -U missing -o lookup.db; "
         "locate -d lookup.db -b Z.txt", LOCATE_FILES, {"lookup.db": True}),
    Case("whereis-paths", "whereis -B 'bin dir' -M manual -S source -f tool dir/tool.exe missing", WHEREIS_FILES),
    Case("whereis-selection", "whereis -B 'bin dir' -M manual -S source -f -bs tool -m tool", WHEREIS_FILES),
    Case("whereis-unusual", "whereis -ub -B 'bin dir' other -f tool missing", WHEREIS_FILES),
    Case("whereis-list", "whereis -B 'bin dir' -M manual -S source -f -l", WHEREIS_FILES),
    Case("whereis-terminator", "whereis -B 'bin dir'", WHEREIS_FILES, status=1, exact_stderr=True),
    Case("ln-hardlink", "ln '测试 file' 'other name'; printf after >'other name'; cat '测试 file'; stat -c %h '测试 file'",
         {"测试 file": b"before"}, {"other name": True}),
    Case("ln-into-directory", "ln -t destination first second; cat destination/first destination/second",
         {"destination": None, "first": b"\x00\r\n", "second": b"\xff"}, {"destination/first": True, "destination/second": True}),
    Case("ln-target-exists", "ln source target", {"source": b"source", "target": b"target"}, status=1),
    Case("ln-force", "ln -f source target && cat target; stat -c %h source",
         {"source": b"source\n", "target": b"target\n"}),
    Case("install-file", "install -D '测试 file' 'out dir/nested/result' && cat 'out dir/nested/result'",
         {"测试 file": b"a\0\xff\r\n"}, {"out dir/nested/result": True}),
    Case("install-readonly", "install -Dm444 input data && stat -c %a data && cat data",
         {"input": b"contents"}, {"data": True}),
    Case("install-symbolic-mode", "install -m a=r input data && stat -c %a data",
         {"input": b"contents"}, {"data": True}),
    Case("install-replace", "install -m 444 first target && install second target && cat target",
         {"first": b"old", "second": b"new"}, {"target": True}),
    Case("install-replace-hardlinked",
         "install -m 444 first target && ln target peer && install second target && stat -c %a peer && cat peer target",
         {"first": b"old", "second": b"new"}, {"target": True, "peer": True}),
    Case("install-directories", "install -d one/two '测试 dir' && stat -c %F one/two '测试 dir'",
         presence={"one/two": True, "测试 dir": True}),
    Case("install-multiple", "install -Dt 'output dir' first 'second file' && cat 'output dir/first' 'output dir/second file'",
         {"first": b"a", "second file": b"b"}, {"output dir/first": True, "output dir/second file": True}),
    Case("install-missing-directory", "install -t missing input", {"input": b"data"},
         {"missing": False}, status=1),
    Case("install-no-target-directory", "install -T input dir", {"input": b"data", "dir": None},
         {"dir/input": False}, status=1),
    Case("install-same-file", "install input input", {"input": b"data"}, {"input": True}, status=1),
    Case("install-compare", "install -Cm444 input data && install -Cvm444 input data",
         {"input": b"\0abc\r\n"}, {"data": True}),
    Case("install-preserve-times", "touch -t 202001020304 input && install -p input data && stat -c %Y input data",
         {"input": b"file"}, {"data": True},
         windows="install -p input data && stat -c %Y input data"),
    Case("type-builtin-and-alias", "\n".join([
        "alias preview='echo sample'",
        "type preview type cd history",
        "type -t preview type cd history",
        "type -a -t preview",
        "type preview | cat",
    ]), session=True),
    Case("type-missing", "type wbash_missing_command", status=1),
    Case("type-silent-missing", "type -t wbash_missing_command", status=1),
    Case("type-file", "type -t xxd; type -p xxd; type -P echo",
         windows="type -t xxd; type -p xxd.exe; type -P echo"),
    Case("type-filtered-alias", "\n".join([
        "alias preview='echo sample'",
        "type -p preview",
    ]), session=True),
    Case("type-option-order", "type -p echo && echo 0; type -tp cd && echo 0; type -tP xxd"),
    Case("xxd-default", "xxd '测试 file'", BINARY_FIXTURE),
    Case("xxd-layout", "xxd -u -c7 -g3 -s2 -l20 -o0x10 '测试 file'", BINARY_FIXTURE),
    Case("xxd-bits", "xxd -b -l 9 <'测试 file'", BINARY_FIXTURE),
    Case("xxd-little-endian", "xxd -e -c7 '测试 file'", BINARY_FIXTURE),
    Case("xxd-include", "xxd -i -C build.bin; xxd -i <build.bin", {"build.bin": BINARY}),
    Case("xxd-plain", "xxd -p -c5 '测试 file'; xxd -p -c0 '测试 file'", BINARY_FIXTURE),
    Case("xxd-reverse", "xxd '测试 file' | xxd -r", BINARY_FIXTURE),
    Case("xxd-reverse-plain", "xxd -p '测试 file' | xxd -r -p", BINARY_FIXTURE),
    Case("xxd-reverse-file",
         "xxd input >data.hex; tail -n 1 data.hex >patch.hex; head -n 1 data.hex >>patch.hex; xxd -r patch.hex out; cat out",
         {"input": b"0123456789abcdef" + b"\x00\xff\r\n" * 4, "out": b"x" * 36}, {"patch.hex": True}),
    Case("xxd-autoskip", "xxd -a data; xxd -a data | xxd -r",
         {"data": b"A" * 16 + bytes(64) + b"B" + bytes(79)}),
    Case("hexdump-default", "hexdump '测试 file'", BINARY_FIXTURE),
    Case("hexdump-canonical", "hexdump -C -s 1 -n 25 '测试 file'", BINARY_FIXTURE),
    Case("hexdump-formats", "hexdump -bcdox '测试 file'", BINARY_FIXTURE),
    Case("hexdump-repeat", "hexdump -C data; hexdump -Cv data",
         {"data": b"!" * 50}),
    Case("hexdump-multiple-inputs", "hexdump -C -s 2 first second", {"first": b"abc", "second": BINARY}),
    Case("hexdump-custom", """hexdump -e '"%04_ax: " 4/1 "%02x " "\\n"' -e '"%04_Ax\\n"' data""",
         {"data": b"ABCD\x00\xff"}),
    Case("hexdump-format-file", "hexdump -f format data",
         {"format": b'# output bytes\n4/1 "%c" "\\n"\n', "data": b"A\xff\x00B"}),
    Case("strings-default", "strings '测试 file'", BINARY_FIXTURE),
    Case("strings-options", "strings -afn 3 -t x -s '|' '测试 file' other",
         {"测试 file": BINARY, "other": b"\x01abc\tdef\r\nxyz\x00end"}),
    Case("strings-wide", "strings -el -n 3 -td wide; strings -e b -n 4 big",
         {"wide": b"\xff" + "hello\0world".encode("utf-16le"), "big": "alpha\0beta".encode("utf-16be")}),
    Case("strings-stdin", "strings -w -o <data", {"data": b"\x80abc\r\n\tdef\0last\xff"}),
    Case("strings-data-sections", "strings -d -t x object; strings -a -t x object; strings -d plain",
         {"object": elf_fixture(), "plain": b"\0sample\n"}),
    Case("strings-utf32", "strings -e L -t x little; strings -e B big",
         {"little": "one\0four".encode("utf-32le"), "big": "four\0five".encode("utf-32be")}),
    Case("zip-create-extract",
         "zip -qr bundle 'data dir'; unzip -q bundle -d extracted; cat 'extracted/data dir/a file' 'extracted/data dir/sub/b'",
         {"data dir/a file": b"\0\xff\r\n", "data dir/sub/b": b"two", "data dir/empty": None},
         {"bundle.zip": True, "extracted/data dir/empty": True}),
    Case("zip-update", "zip -q sample prefix/last; unzip -Z1 sample.zip; unzip -p sample.zip 'prefix/*'",
         {"sample.zip": ZIP_FIXTURE["sample.zip"], "prefix/last": b"added"},
         {"sample.zip": True}),
    Case("zip-replace", "zip -q sample last; unzip -p sample.zip last 'prefix/a file'",
         {"sample.zip": ZIP_FIXTURE["sample.zip"], "last": b"replacement"},
         {"sample.zip": True}),
    Case("zip-stdin-list", "zip -qj bundle -@ <paths; unzip -p bundle.zip",
         {"paths": b"sub/first\nsub/second\n", "sub/first": b"a\r\n", "sub/second": b"b\0"},
         {"bundle.zip": True}),
    Case("zip-stored", "zip -0 bundle input; unzip -p bundle.zip", {"input": b"\0\xff\r\n"},
         {"bundle.zip": True}),
    Case("zip-stdout", "zip -q0 - input >bundle.zip; unzip -p bundle.zip", {"input": b"\0\xff\r\n"},
         {"bundle.zip": True}),
    Case("unzip-list", "unzip -l sample.zip; unzip -Z1 sample.zip", ZIP_FIXTURE),
    Case("unzip-check", "unzip -tq sample.zip", ZIP_FIXTURE),
    Case("unzip-overwrite",
         "unzip -nq sample.zip -d out; cat out/last; unzip -oq sample.zip -d out; cat out/last",
         {"sample.zip": ZIP_FIXTURE["sample.zip"], "out/last": b"old\n"}, {"out/prefix/b file": True}),
    Case("unzip-select", "unzip -p sample.zip 'prefix/*' -x 'prefix/b*'", ZIP_FIXTURE),
    Case("unzip-junk", "unzip -qj sample.zip 'prefix/b file' -d out; cat 'out/b file'", ZIP_FIXTURE,
         {"out/b file": True, "out/prefix": False}),
    Case("unzip-missing", "unzip -p absent", status=9, exact_stderr=True),
    Case("file-text", "file ascii windows.txt '测试 file' empty short binary folder fake.png",
         FILE_FIXTURE),
    Case("file-mime", "file -bi ascii windows.txt '测试 file' empty short binary folder fake.png",
         FILE_FIXTURE),
    Case("file-content", "file -b no-extension; file -b --mime-type no-extension data.gz", FILE_FIXTURE),
    Case("file-mime-encoding", "file -b --mime-encoding '测试 file' data.gz", FILE_FIXTURE),
    Case("file-stdin", "cat '测试 file' | file -; file -b - <windows.txt", FILE_FIXTURE),
    Case("file-list", "file -N -F ' => ' -f paths", FILE_FIXTURE),
    Case("file-nul", "file -00 ascii empty", FILE_FIXTURE),
    Case("file-missing", "file absent ascii", FILE_FIXTURE, exact_stderr=True),
    Case("file-strict", "file -E absent ascii", FILE_FIXTURE, status=1, exact_stderr=True),
    Case("stat-default", "stat input dir", STAT_FIXTURE),
    Case("stat-options", r"""stat --printf='<%n>\n<%10s> <%05s> <%-6A> <%.3n> %F %% %N %q\n' input dir""",
         STAT_FIXTURE),
    Case("stat-format", """stat -L -c'%n|%s|%F|%#04a|%f|%B' input 'folder/测试 file'""",
         STAT_FIXTURE, windows=r"""stat -L -c'%n|%s|%F|%#04a|%f|%B' input 'folder\测试 file'"""),
    Case("stat-missing", "stat -c '%n %s' absent input", STAT_FIXTURE, status=1, exact_stderr=True),
    Case("stat-terse", "stat -t input", STAT_FIXTURE),
    Case("stat-filesystem", "stat -f input; stat -ft input; stat -f -c '%s %S %l %T' input", STAT_FIXTURE),
    Case("stat-filesystem-stdin", "stat -f -", status=1, exact_stderr=True),
    Case("stat-time", "stat -c '%Y %.3Y %.Y %y' input", STAT_FIXTURE),
    Case("stat-printf", r"""stat --printf='%s\x00\101%q %' input""", STAT_FIXTURE),
    Case("stat-printf-escape-warning", r"""stat --printf='\q\x\c\\' input""", STAT_FIXTURE,
         exact_stderr=True),
    Case("stat-printf-invalid-directive", "stat --printf='%5%' input", STAT_FIXTURE,
         status=1, exact_stderr=True),
    Case("stat-stdin", "stat -c '%F %s' - <input; printf a | stat -c '%F' -", STAT_FIXTURE),
    Case("stat-hardlink", "ln input link; stat -c '%n %h %s' input link", STAT_FIXTURE,
         windows="stat -c '%n %h %s' input link", presence={"link": True}),
    Case("cat", 'cat "a b" < input', {"a b": b"\x00\xff\r\n", "input": b"unused"}),
    Case("head", 'head -n 2 "lines"', {"lines": LINES}),
    Case("tail", 'tail "lines"; tail -n 2 "lines"', {"lines": LINES}),
    Case("grep", r"grep -Ein -e '^(error|warn):' log; grep -v -e '^warn' -e '^other' log",
         {"log": b"ERROR: one\nwarn: two\nother\n"}),
    Case("grep-nomatch", "grep missing input", {"input": b"present\n"}, status=1),
    Case("grep-invalid", "grep -E '[' input", {"input": b"present\n"}, status=2),
    Case("grep-pattern-files", "grep -n -f '测试 patterns' -e '^warn' --file=extra input",
         {"测试 patterns": b"^error\nline [0-9]", "extra": b"^other\n",
          "input": b"error\nskip\nwarn\nline 1\nother\n"}),
    Case("grep-pattern-file-stdin", "grep -F -f - input <patterns",
         {"patterns": b"special.*\nend", "input": b"special.*\nspecial words\nend"}),
    Case("grep-pattern-file-empty", "grep -f empty input", {"empty": b"", "input": b"one\n\n"}, status=1),
    Case("grep-pattern-file-empty-invert", "grep -vf empty input", {"empty": b"", "input": b"one\n\n"}),
    Case("grep-pattern-file-blank", "grep -nf patterns input", {"patterns": b"\n", "input": b"one\n\n"}),
    Case("grep-pattern-file-missing", "grep -sf absent input", {"input": b"one\n"}, status=2),
    Case("grep-pattern-file-fixed-bytes", "grep -Ff patterns input",
         {"patterns": b"\xff\n", "input": b"no\nbefore\xffafter\n"}),
    Case("grep-pattern-file-regex-bytes", "grep -f patterns input",
         {"patterns": b"^a[\xf0-\xff]\\{2\\}z$\n", "input": b"a\xff\xf0z\na\xffz\na\xff\xeez\n"}),
    Case("grep-pattern-argument-trailing-newline", "grep -e 'hit\n' input",
         {"input": b"miss\nhit\n"}),
    Case("grep-whole-line", r"grep -xw -e 'x\|ab' -e '\(cd\)\1' input",
         {"input": b"x\nab\nabc\nabcd\ncdcd\ncdcdcd\n"}),
    Case("grep-whole-word", "grep -iEnw 'alpha|@' input",
         {"input": b"ALPHA\nmalpha\nalpha_z\n(alpha)\n @ \nuser@host\n@\n"}),
    Case("grep-whole-word-alternative", "grep -Ew 'x-|x' input",
         {"input": b"x-y\nxy\n"}),
    Case("grep-only-matching-prefixes", "grep --only-matching -Hnb hit first second",
         {"first": b"skip\n  hit hit\nhit", "second": b"hit again\n"}),
    Case("grep-only-matching-longest", "grep -Eo 'a|ab|ab+c' input",
         {"input": b"xabbc ab a\n"}),
    Case("grep-only-matching-long-record", "grep -Eo 'a|a+a+' input >matches && wc -c <matches",
         {"input": b"a" * (1024 * 1024)}, {"matches": True}),
    Case("grep-only-matching-patterns", "fgrep -o -e '' -e b -e ab -e abb -e ba input",
         {"input": b"xabb ababa\n"}),
    Case("grep-only-matching-empty", "grep -o '^' input", {"input": b"one\n\n"}),
    Case("grep-only-matching-zero-width", "egrep -ob '^|a*|$' input", {"input": b"xaa x a\n"}),
    Case("grep-only-matching-overlap", "grep -o 'aba' input", {"input": b"abababa\n"}),
    Case("grep-only-matching-backreference", r"grep -o '\(a\|ab\)\1' input",
         {"input": b"xxabab aa\n"}),
    Case("grep-only-matching-word", "grep -iEownb 'x-|x' input",
         {"input": b"X-y xx (x-) x,x x\n"}),
    Case("grep-only-matching-line", "grep -oxn alpha input",
         {"input": b"alpha alpha\nalpha\n alpha\n"}),
    Case("grep-only-matching-anchors", r"grep -Eob '^a|\bb|c$' input",
         {"input": b"aabb b cxc\n"}),
    Case("grep-only-matching-invert", "grep -ov hit input", {"input": b"hit\nmiss\n"}),
    Case("grep-only-matching-count", "grep -ocm1 hit input", {"input": b"hit hit\nhit\n"}),
    Case("grep-only-matching-limit-context", "grep -onm1 -C1 hit input",
         {"input": b"before\nhit hit\nhit later\n"}, exact_stderr=True),
    Case("grep-only-matching-nul", "grep -oHbnzZ 'x.y' input",
         {"input": b"xx\nxy\x00x\ny x\xffy\x00"}),
    Case("grep-only-matching-binary", "grep -ob hit input", {"input": b"hit\nnul\x00hit\n"},
         exact_stderr=True),
    Case("grep-only-matching-binary-read-ahead", "grep -ob hit input",
         {"input": b"hit\n" + b"skip\n" * 2400 + b"nul\x00hit\n"}, exact_stderr=True),
    Case("grep-only-matching-binary-default-anchor", "grep -o 'hit$' input",
         {"input": b"hit\x00skip\n"}, exact_stderr=True),
    Case("grep-only-matching-binary-text", "grep -aob hit input", {"input": b"hit\nnul\x00hit\n"}),
    Case("grep-only-matching-binary-without-match", "grep -Iob hit input",
         {"input": b"hit\nnul\x00hit\n"}, status=1),
    Case("grep-only-matching-binary-late-skip", "grep -Iob hit input",
         {"input": b"hit\n" + b"skip\n" * 8000 + b"nul\x00hit\n"}, status=1),
    Case("grep-only-matching-binary-count", "grep -oc 'hit$' input",
         {"input": b"hit\x00skip\nhit\n"}),
    Case("grep-byte-offset", "grep -bHn hit '测试 input' second",
         {"测试 input": "前\r\nhit\r\nhit".encode(), "second": b"skip\nhit\n"}),
    Case("grep-stdin-label", "grep --label='source log' -HbZn hit <input",
         {"input": b"miss\nhit\n"}),
    Case("grep-nul-records", "grep -zbn '^begin.end$' input",
         {"input": b"skip\0begin\nend\0nothing\0begin\nend"}),
    Case("grep-nul-records-count", "grep --null-data -c hit input",
         {"input": b"hit\nhit\0miss\0hit"}),
    Case("grep-context-groups", "grep -C1 -Hnb hit input",
         {"input": b"pre\nhit 1\nshared\nhit 2\npost\nskip\nbefore\nhit 3\nafter"}),
    Case("grep-context-override", "grep -nA1 -B0 -C2 hit input",
         {"input": b"one\ntwo\nhit\nfour\nfive\n"}),
    Case("grep-context-short-digits", "grep -n1 hit input",
         {"input": b"one\ntwo\nhit\nfour\nfive\n"}),
    Case("grep-context-zero", "grep -C0 hit input", {"input": b"hit\nskip\nhit\n"}),
    Case("grep-context-custom", "grep --before-context=1 --group-separator='--- group ---' hit first second",
         {"first": b"before\nhit 1\nskip\nbefore\nhit 2\n", "second": b"hit 3\n"}),
    Case("grep-context-no-separator", "grep -A1 --no-group-separator hit input",
         {"input": b"hit 1\none\nskip\nhit 2\ntwo\n"}),
    Case("grep-context-separator-alone", "grep --group-separator='group' hit input",
         {"input": b"hit 1\nskip\nhit 2\n"}),
    Case("grep-context-nul", "grep -zZ -C1 -Hbn hit input",
         {"input": b"pre\0hit\0post\0skip\0pre\0hit\0post"}),
    Case("grep-context-invert", "grep -nv -C1 '^skip' input",
         {"input": b"skip 1\nhit\nskip 2\nskip 3\nskip 4\nhit\nskip 5\n"}),
    Case("grep-limit-count", "grep -c --max-count=1 -A2 hit first second",
         {"first": b"hit 1\nhit 2\n", "second": b"skip\nhit 3\nhit 4\n"}),
    Case("grep-limit-context", "grep -m1 -C1 -n hit input",
         {"input": b"before\nhit 1\nhit 2\nlater\nhit 3\n"}),
    Case("grep-limit-invert", "grep -vm2 hit input",
         {"input": b"hit\none\nhit\ntwo\nthree\n"}),
    Case("grep-limit-zero", "grep -m0 -c hit absent input", {"input": b"hit\n"}, status=1),
    Case("grep-limit-negative", "grep -m -1 hit input", {"input": b"hit\nskip\nhit\n"}),
    Case("grep-limit-invalid", "grep -m xyz hit input", {"input": b"hit\n"}, status=2),
    Case("grep-limit-stdin-resume", "grep -m1 -A1 -bn hit - - <input",
         {"input": b"skip\nhit 1\nhit 2\ntrailing\n"}),
    Case("grep-limit-stdin-pipeline", "cat input | grep -m1 -A1 hit",
         {"input": b"head\nhit 1\nhit 2\nlater\n"}),
    Case("grep-limit-list", "grep -lm1 -A1 hit first second",
         {"first": b"hit\nlater\n", "second": b"none\n"}),
    Case("grep-recursive", "grep -rn hit tree",
         {"tree/sub/测试 file.txt": b"skip\nhit\n", "tree/no": b"skip\n"}),
    Case("grep-recursive-implicit", "grep -r hit",
         {"sub/input": b"hit\n"}),
    Case("grep-recursive-explicit-file", "grep -r hit input",
         {"input": b"hit\n"}),
    Case("grep-recursive-filters",
         "grep -rn --include '*.txt' --exclude '*~.txt' --exclude-dir=cache hit tree",
         {"tree/sub/wanted.txt": b"hit\n", "tree/sub/no.md": b"hit\n",
          "tree/sub/temp~.txt": b"hit\n", "tree/cache/skip.txt": b"hit\n"}),
    Case("grep-filter-order", "grep --include='*.txt' --exclude='a*.txt' --include=ab.txt hit ab.txt af.txt",
         {"ab.txt": b"hit\n", "af.txt": b"hit\n"}),
    Case("grep-exclude-explicit", "grep --exclude='tree/a.txt' hit tree/a.txt tree/b.txt",
         {"tree/a.txt": b"hit\n", "tree/b.txt": b"hit\n"}),
    Case("grep-exclude-missing", "grep --exclude=absent hit absent input",
         {"input": b"hit\n"}, status=2),
    Case("grep-recursive-path-spelling", "grep -r hit ./tree//",
         {"tree/sub/input": b"hit\n"}),
    Case("grep-dereference-recursive", "grep -R --count hit tree",
         {"tree/sub/input": b"hit\nnone\nhit\n"}),
    Case("grep-exclude-dir-suffix", "grep -r --exclude-dir=tree/cache/// hit tree/cache tree/data",
         {"tree/cache/input": b"hit\n", "tree/data/input": b"hit\n"}),
    Case("grep-directory-links",
         "ln -s ../outside tree/link; ln -s . tree/loop; "
         "grep -r hit tree; printf 'status=%d\\n' \"$?\"; grep -r hit tree/link; grep -R hit tree",
         {"tree": None, "outside/input": b"hit\n"},
         windows="grep -r hit tree; printf 'status=%d\\n' \"$?\"; grep -r hit tree/link; grep -R hit tree"),
    Case("grep-directory-skip", "grep -d skip hit tree input",
         {"tree/sub/skip": b"hit\n", "input": b"hit\n"}),
    Case("grep-filename-prefixes", "grep -Hn hit input; grep -hn hit input second",
         {"input": b"skip\nhit\n", "second": b"hit\n"}),
    Case("grep-count", "grep -c hit first second",
         {"first": b"hit hit\nmiss\nhit\n", "second": b"none\n"}),
    Case("grep-list-nul", "grep -lZ hit first 'second file' third",
         {"first": b"hit\nhit\n", "second file": b"hit\n", "third": b"none\n"}),
    Case("grep-list-without", "grep -L hit first second",
         {"first": b"hit\n", "second": b"none\n"}),
    Case("grep-list-without-no-match", "grep -L hit input",
         {"input": b"none\n"}, status=1),
    Case("grep-list-stdin", "printf 'hit\\n' | grep -l hit"),
    Case("grep-quiet", "grep -qs hit absent input", {"input": b"hit\n"}),
    Case("grep-quiet-missing", "grep -qs hit absent input", {"input": b"none\n"}, status=2),
    Case("grep-file-error-keeps-searching", "grep hit absent input", {"input": b"hit\n"}, status=2),
    Case("sed", r"sed -e '1d' -e 's/old/new/g' input", {"input": b"skip\nold old\n"}),
    Case("sed-hold-copy", "sed '1h;2g' input", {"input": b"first\nsecond\nthird\n"}),
    Case("sed-hold-append-exchange", "sed '1h;2H;3G;4x' input",
         {"input": b"first\nsecond\nthird\nfourth\n"}),
    Case("sed-branch-substitution", "sed 's/^x$/y/;t done;s/^/miss/;:done' input",
         {"input": b"x\nz\n"}),
    Case("sed-branch-no-substitution",
         "sed 's/x/y/;T failed;b done;:failed;s/^/miss/;:done' input",
         {"input": b"x\nz\n"}),
    Case("sed-branch-end", "sed 'b; s/x/y/' input", {"input": b"x\n"}),
    Case("sed-branch-undefined", "sed 'b missing' input", {"input": b"data\n"}, status=4),
    Case("sed-branch-across-expressions",
         "sed -e 'b done' -e 's/x/y/' -e ':done' input", {"input": b"x\n"}),
    Case("sed-positional", r"sed 's/old/new/g' input", {"input": b"old old\nold\r\nold"}),
    Case("sed-print-range", "sed -n '2, 3 p' input", {"input": b"first\nsecond\nthird\nfourth\n"}),
    Case("sed-print-inverted", "sed --quiet '/^skip/ ! p' input", {"input": b"skip\nkeep\n"}),
    Case("sed-extended", r"""sed -En 's/^(item)-([0-9]+)$/\2:\1/p' input""",
         {"input": b"item-25\nnone\nitem-9\n"}),
    Case("sed-extended-address", "sed --regexp-extended --silent --expression='/^(x|y)+$/p' input",
         {"input": b"xy\nxz\nyy\n"}),
    Case("sed-expression-file", "sed -f '规则.sed' -e '/^new/p' input",
         {"规则.sed": b"#n\n1d\ns/old/new/g\n", "input": b"old\nold; old\nskip\n"}),
    Case("sed-expression-file-stdin", r"""printf '%s\n' '/^skip/d' 's/old/new/g' | sed -f - input""",
         {"input": b"skip\nold old\n"}),
    Case("sed-inline-delimiters", r"""sed -n 's#old;[/]#new;#p; s#next#other#p' input""",
         {"input": b"old;/ one\nnext two\nunmatched\n"}),
    Case("sed-delimiter-in-character-class", r"sed 's/[/]/-/g' input", {"input": b"a/b/c\n"}),
    Case("sed-escaped-delimiter", r"""sed 's/\//\\/' input""", {"input": b"a/b\n"}),
    Case("sed-multiline-script", "sed -n -e '1p\n# ignore this comment;d\n3p' input",
         {"input": b"one\ntwo\nthree\nfour\n"}),
    Case("sed-substitute-print", "sed 's/hi/hi/p' input", {"input": b"hi\nskip\nhi"}),
    Case("sed-substitute-escapes", r"""sed -n 's/OLD/a\nb\tc/Ip' input""",
         {"input": b"Old\nskip\n"}),
    Case("sed-substitute-occurrence", "sed 's/a/X/2g' input", {"input": b"a aa a\nz\n"}),
    Case("sed-substitute-reuse", r"""sed -nE '/(ab|cd)/s//[\1]/2gp' input""",
         {"input": b"ab none cd ab\nskip\ncd\n"}),
    Case("sed-substitute-undefined-regex", "sed 's//x/' input", {"input": b"abc\n"}, status=1),
    Case("sed-substitute-invalid-reference", r"sed 's/abc/\2/' input",
         {"input": b"abc\n"}, status=1),
    Case("sed-address-alternate-delimiter", r"sed -n '\#path/to#I p' input",
         {"input": b"skip\nPATH/to\n"}),
    Case("sed-global-lines", "sed -n '2p; $p' first empty second last-empty",
         {"first": b"one\ntwo\n", "empty": b"", "second": b"three\nfour", "last-empty": b""}),
    Case("sed-global-range", "sed -n '/start/,/end/p' first second",
         {"first": b"before\nstart end\none\n", "second": b"two\nend\nafter\n"}),
    Case("sed-range-descending", "sed -n '4,1p' input", {"input": b"1\n2\n3\n4\n5\n6\n"}),
    Case("sed-range-numeric-expired", "sed -n '1d; 1,2p' input", {"input": b"1\n2\n3\n4\n"}),
    Case("sed-range-from-zero", "sed -n '0,/end/p' input", {"input": b"end first\nmiddle\nend\n"}),
    Case("sed-unterminated-files", "sed 's/x/X/' first second third",
         {"first": b"ax", "second": b"", "third": b"bx\ncx"}),
    Case("sed-quit", "sed '2q7; p' first absent",
         {"first": b"one\ntwo\nthree\n"}, status=7),
    Case("sed-quit-silent", "sed '2Q3' input", {"input": b"one\ntwo\nthree\n"}, status=3),
    Case("sed-quit-suppressed", "sed -n '2q' input", {"input": b"one\ntwo\nthree\n"}),
    Case("sed-missing-input", "sed 's/a/A/' absent input", {"input": b"abc\n"}, status=2),
    Case("sed-empty-script", "sed '' input", {"input": b"abc\n"}),
    Case("sed-invalid-script", "sed -n '1,3q' input", {"input": b"abc\n"}, status=1),
    Case("sed-null-data", r"sed -zn 's/^line.end$/<&>/p' input",
         {"input": b"line\nend\0miss\0line\rend\0line\tend"}),
    Case("sed-null-data-pipe", r"""printf '%s\0' a b c | sed --null-data '2d;s/c/C/'"""),
    Case("sed-null-data-missing-separator", "sed -z 'p' first second",
         {"first": b"one\0two", "second": b"\0three"}),
    Case("sed-null-data-empty-records", "sed -z 's/^$/empty/' input",
         {"input": b"\0\0one\0"}),
    Case("sed-separate-last", "sed --separate -n '2p; $p' first empty second",
         {"first": b"one\ntwo\nthree\n", "empty": b"", "second": b"four\nfive"}),
    Case("sed-separate-range", "sed -sn '0,/end/p' first second",
         {"first": b"end\nskip\n", "second": b"start\nend\nskip\n"}),
    Case("sed-separate-regex-reuse", r"""sed -sn '1p; 2s//X/p; 3s/old/new/p' first second""",
         {"first": b"one\nold\nold\n", "second": b"two\nold\nskip\n"}, status=1),
    Case("sed-separate-previous-regex", r"""sed -sn '/old/p; s//X/p' first second""",
         {"first": b"old\n", "second": b"not here\nold\n"}),
    Case("sed-separate-quit", "sed -s -n '1p; 2q' first second",
         {"first": b"one\ntwo\n", "second": b"three\nfour\n"}),
    Case("sed-in-place", "sed -i 's/old/new/g' 'folder/测试 log' && cat 'folder/测试 log'",
         {"folder/测试 log": b"old old\r\nold\nold"}, {"folder/测试 log": True}),
    Case("sed-in-place-backup", "sed -i.bak 's/old/new/' input && cat input input.bak",
         {"input": b"old\r\nold", "input.bak": b"replaced\n"}),
    Case("sed-in-place-long-backup",
         "sed --in-place='backup/*-*' -e 's/old/new/' 'a file' && cat 'a file' 'backup/a file-a file'",
         {"a file": b"old\n", "backup": None}, {"backup/a file-a file": True}),
    Case("sed-in-place-no-suffix", "sed -i.bak --in-place='' 's/old/new/' input && cat input",
         {"input": b"old\n"}, {"input.bak": False}),
    Case("sed-in-place-short-suffix", "sed -iE 's/old/new/' input && cat input inputE",
         {"input": b"old\n"}, {"inputE": True}),
    Case("sed-in-place-same-backup-path", "sed --in-place='./*' 's/old/new/' input && cat input",
         {"input": b"old\n"}),
    Case("sed-in-place-separate", "sed -ni '2,$p' first empty second && cat first empty second",
         {"first": b"a\nb", "empty": b"", "second": b"c\nd\n"}),
    Case("sed-in-place-empty", "sed -i.bak '$d' empty && wc -c empty empty.bak",
         {"empty": b""}, {"empty.bak": True}),
    Case("sed-in-place-null-data", "sed -zi.bak '2s/two/last/' input && cat input input.bak",
         {"input": b"one\none\0two\xff"}, {"input.bak": True}),
    Case("sed-in-place-quit", """sed -i.bak '2q7' first second; export sed_status=$?; cat first first.bak second; exit "$sed_status" """,
         {"first": b"a\nb\nc\n", "second": b"d\ne\n"}, {"first.bak": True, "second.bak": False}, status=7),
    Case("sed-in-place-script-error",
         """sed -i.bak '1p; 2s//new/' first second third; export sed_status=$?; cat first first.bak second third; exit "$sed_status" """,
         {"first": b"first\n", "second": b"a\nb\n", "third": b"third\n"},
         {"first.bak": True, "second.bak": False, "third.bak": False}, status=1),
    Case("sed-in-place-missing-input",
         """sed -i 's/old/new/' absent input; export sed_status=$?; cat input; exit "$sed_status" """,
         {"input": b"old\n"}, status=2),
    Case("sed-in-place-quit-after-missing-input",
         """sed -i '1q7' absent first second; export sed_status=$?; cat first second; exit "$sed_status" """,
         {"first": b"a\nb\n", "second": b"c\nd\n"}, status=2),
    Case("sed-in-place-no-input-files", "sed -i 's/old/new/' <input",
         {"input": b"old\n"}, status=4, exact_stderr=True),
    Case("sed-in-place-stdin-operand", "sed -i 's/old/new/' - <input",
         {"input": b"old\n"}, status=2),
    Case("sed-in-place-dash-file", "sed -i 's/old/new/' - && cat ./-",
         {"-": b"old\n"}),
    Case("sed-in-place-directory",
         """sed -i 's/old/new/' folder input; export sed_status=$?; cat input; exit "$sed_status" """,
         {"folder": None, "input": b"old\n"}, status=4, exact_stderr=True),
    Case("sed-in-place-backup-failure",
         """sed -i.bak 's/old/new/' first second; export sed_status=$?; cat first second; exit "$sed_status" """,
         {"first": b"old\n", "first.bak": None, "second": b"old\n"},
         {"first.bak": True, "second.bak": False}, status=4),
    Case("sed-in-place-readonly",
         "chmod 444 input && sed -i 's/old/new/' input && stat -c %a input && cat input",
         {"input": b"old\r\n"}),
    Case("sed-in-place-readonly-backup",
         "chmod 444 input input.bak && sed -i.bak 's/old/new/' input && stat -c %a input input.bak && cat input input.bak",
         {"input": b"old\n", "input.bak": b"replaced\n"}),
    Case("sed-in-place-hard-link",
         r"""ln input peer && sed -i.bak 's/old/new/' input && cat input peer input.bak && printf 'edit\n' >peer && cat input input.bak""",
         {"input": b"old\n"}, {"input.bak": True, "peer": True}),
    Case("awk", r"""awk -F ',' 'BEGIN {print "total"} $1 == "ok" {sum += $2} END {printf "%d\n", sum}' input""",
         {"input": b"ok,2\nskip,9\nok,3\n"}),
    Case("echo", r"echo -n 'a\tb'"),
    Case("echo-options-and-escapes",
         r"""echo -ne 'a\nb'; echo -Ee '\0101\x42\q'; echo -eE '\n'; echo -ne '\1\"'; echo -e 'stop\cignored' ignored; echo -- -n"""),
    public_invocation(
        "public-backquoted-substitution", "-c",
        r"""printf '<%s>\n' "`printf '%s' '\$'`" "`printf '%s' '\\$'`"
printf '<%s>\n' "`printf '%s' \`printf '%s' nested\``"
printf '<%s>\n' "$(printf '%s' "`printf '%s' ')'`")"
printf '<%s>\n' "`printf '%s' con\
tinued`"
""",
        exact_stderr=True,
    ),
    Case("printf", r"""printf '%s:%03d\n' a 7 b 8; printf '<%s>\n' "" ab" cd" a\ b"""),
    Case("shell-variable",
         r"""printf '<%s>\n' $WBASH_TEST_VALUE ${WBASH_TEST_VALUE} "$WBASH_TEST_VALUE" '$WBASH_TEST_VALUE' \$WBASH_TEST_VALUE""",
         environment={"WBASH_TEST_VALUE": "hello value"}),
    Case("shell-set-positional-parameters",
         r"""set -u first "two words" ""; printf '<%s>\n' "$#" "$1" "$2" "$3"; set --; printf '<%s>\n' "$#";""",
         exact_stderr=True),
    Case("shell-function-keyword",
         r"""function greet { printf 'greet:<%s>\n' "$1"; }; function salute() { greet "$1"; }; greet 'one two'; salute three;""",
         exact_stderr=True),
    Case("shell-function-keyword-compound-body",
         r"""function choose if [ "$1" = yes ]; then printf 'yes\n'; else printf 'no\n'; fi; choose yes; choose no;""",
         exact_stderr=True),
    public_invocation(
        "shell-double-bracket-conditionals", "-c",
        """value='two words'
pattern='two*'
if [[ $value == two* && 8 -gt 2 ]]; then printf 'pattern\n'; fi
if [[ $value == $pattern ]]; then printf 'variable-pattern\n'; fi
if [[ 'abc123' =~ ^abc[0-9]+$ ]]; then printf 'regex\n'; fi
if [[ -e input && ! -e absent-file ]]; then printf 'file\n'; fi
if [[ no == yes || yes == yes && -n "$value" ]]; then printf 'logic\n'; fi
if [[ $value == 'two*' ]]; then printf 'quoted-wildcard-wrong\n'; fi
empty=''
unset missing
array[3]=three
if [[ -v empty ]]; then printf 'empty-set\n'; else printf 'empty-unset\n'; fi
if [[ -v missing ]]; then printf 'missing-set\n'; else printf 'missing-unset\n'; fi
if [[ -v array ]]; then printf 'array-set\n'; else printf 'array-unset\n'; fi
if [[ -v array[3] ]]; then printf 'array3-set\n'; else printf 'array3-unset\n'; fi
if [[ -v array[4] ]]; then printf 'array4-set\n'; else printf 'array4-unset\n'; fi
if [[ -v WBASH_COND_PRESENT ]]; then printf 'environment-set\n'; fi
if [[ ( no == yes || yes == yes ) && ! ( no == yes ) ]]; then printf 'grouping\n'; fi""",
        environment={"WBASH_COND_PRESENT": "yes"},
        files={"input": b"x"},
        exact_stderr=True,
    ),
    public_invocation(
        "shell-indirect-parameter-expansion", "-c",
        """scalar_target='two words'
scalar_name=scalar_target
printf 'quoted:<%s>\\n' "${!scalar_name}"
printf 'split:<%s>\\n' ${!scalar_name}
environment_name=WBASH_INDIRECT_ENV
printf 'environment:<%s>\\n' "${!environment_name}"
array_name='values[3]'
values[3]='array item'
printf 'array:<%s>\\n' "${!array_name}"
positional_name=1
set -- first second
printf 'positional:<%s>\\n' "${!positional_name}"
unset missing
missing_name=missing
printf 'unset:<%s>\\n' "${!missing_name}\"""",
        environment={"WBASH_INDIRECT_ENV": "via environment"},
        exact_stderr=True,
    ),
    public_invocation(
        "shell-background-last-pid-and-wait", "-c",
        """printf 'background\n' >background-output &
printf 'started:%s\n' "$?"
pid=$!
wait "$pid"
printf 'waited:%s\n' "$?"
cat background-output""",
        exact_stderr=True,
    ),
    public_invocation(
         "shell-brace-group-current-shell-and-redirection", "-c",
         """value=before
{ value=inside; printf 'group\n'; } >group-output
printf 'parent:<%s>\n' "$value"
cat group-output""",
         exact_stderr=True,
    ),
    public_invocation(
         "shell-function-keyword-compound-body-alias", "-c",
         """shopt -s expand_aliases
alias long=':'
function run if true; then long; fi
printf 'done\n'""",
         exact_stderr=True,
    ),
    Case("shell-function-keyword-nested-compound-body",
         r"""function render case "$1" in go) for value in one two; do printf '<%s>' "$value"; done;; *) printf other;; esac; render go; render stop;""",
         exact_stderr=True),
    Case("shell-function-keyword-arithmetic-body",
         r"""function setvalue ((WBASH_FUNCTION_ARITH=7)); setvalue; printf '<%s>\n' "$WBASH_FUNCTION_ARITH";""",
         exact_stderr=True),
    Case("shell-function-keyword-subshell-body",
         r"""function separate() (printf 'sub:<%s>\n' "$1"); separate argument;""",
         exact_stderr=True),
    Case("shell-eval",
         r"""eval 'WBASH_EVAL_VALUE=updated; false'; printf '<%s>:<%s>\n' "$WBASH_EVAL_VALUE" "$?";""",
         exact_stderr=True),
    Case("shell-unquoted-array-star-empty-ifs",
         r"""IFS=; values=(bob "tom dick harry" joe); set ${values[*]}; printf '<%s>\n' "$#" "$1" "$2" "$3"; set ${values[@]}; printf '<%s>\n' "$#" "$1" "$2" "$3";""",
         exact_stderr=True),
    Case("shell-ansi-c-quoting",
         r"""printf '<%s>\n' $'line\nbreak' $'\101\x42' pre$'\t'post $'\u96ea' $'\U0001f600' $'\cA' $'\c' $'\q' $''""",
         environment={"LC_ALL": "C.UTF-8"},
         exact_stderr=True),
    Case("shell-ansi-c-unicode-c-locale",
         r"""printf '<%s>\n' $'\u96ea' $'\U0001f600'""",
         environment={"LC_ALL": "C"},
         exact_stderr=True),
    Case("shell-ansi-c-byte-escapes",
         r"""printf '<%s>\n' $'\377' $'\xFF'""",
         environment={"LC_ALL": "C"},
         exact_stderr=True),
    public_invocation(
        "public-array-ansi-c-bytes", "-c",
        r"""LC_ALL=C
raw=$'\x80'
text='é'
values=($'\x7f' "$raw" $'\377' $'\xc3\xa9' "$text")
printf 'lengths:<%s>:<%s>\n' "${#raw}" "${#text}"
printf 'array:<%s>\n' "${values[@]}"
printf 'pipe:<%s>\n' "${values[@]}" | cat > helper.out
cat helper.out
copy=$(printf '%s' "${values[1]}")
printf 'substitution:<%s> length:<%s>\n' "$copy" "${#copy}"
LC_ALL=C.UTF-8
printf 'utf8-lengths:<%s>:<%s>\n' "${#values[1]}" "${#values[3]}" """,
        presence={"helper.out": True}, exact_stderr=True,
    ),
    public_invocation(
        "public-array-byte-expansions", "-c",
        r"""LC_ALL=C
values=($'\x80' $'\xc3\xa9')
raw=${values[0]}
accent=${values[1]}
printf 'parts:<%s><%s><%s><%s>\n' "${accent:0:1}" "${accent:1:1}" "${accent#?}" "${accent/?/x}"
IFS=$'\x80'
value="left${raw}right"
set -- $value "$value"
printf 'split:%s:<%s>:<%s>:<%s>\n' "$#" "$1" "$2" "$3"
IFS= read -r line <<< "$raw"
printf 'read:<%s>\n' "$line"
export WBASH_BYTES=$raw
( printf 'export:<%s>\n' "$WBASH_BYTES" )
LC_ALL=C.UTF-8
printf 'utf8:<%s>:<%s>:<%s>\n' "${accent:0:1}" "${accent^^}" "${raw#?}"
case "$raw" in "$raw") echo exact;; *) echo missed;; esac
case "$raw" in ?) echo one;; *) echo missed;; esac
case "$raw" in [[:print:]]) echo printable;; *) echo nonprinting;; esac
case "$accent" in é) echo accent;; *) echo missed;; esac
case "$accent" in $'\xc3\xa9') echo accent-bytes;; *) echo missed;; esac
case "$accent" in [[:alpha:]]) echo alpha;; *) echo missed;; esac
printf 'nul:<%s><%s><%s>\n' a$'a\0b'c $'\400b' $'\x00b'
declare -p raw accent
LC_ALL=C
value=xéy
IFS=$'\xc3'
set -- $value
printf 'byte-ifs:%s:<%s>:<%s>\n' "$#" "$1" "$2"
read -r -a fields <<< "$value"
printf 'byte-read:<%s>\n' "${fields[@]}"
LC_ALL=C.UTF-8
value=x$'\xc3\xa9'y
IFS=é
set -- $value
printf 'utf8-ifs:%s:<%s>:<%s>\n' "$#" "$1" "$2"
read -r -a fields <<< "$value"
printf 'utf8-read:<%s>\n' "${fields[@]}"
""", exact_stderr=True,
    ),
    public_invocation(
        "public-associative-array-bracket-keys", "-c",
        r"""declare -A entries
entries=(["version[agent]"]='two words' ["unbalanced]"]=square [0]=zero)
key='version[agent]'
printf 'lookup:<%s>:<%s>:<%s>\n' "${entries[$key]}" "${entries["unbalanced]"]}" "$entries"
printf 'keys:<%s>\n' "${!entries[@]}"
printf 'values:<%s>\n' "${entries[@]}"
printf 'lengths:%s:%s\n' "${#entries[@]}" "${#entries[$key]}"
declare -p entries
entries["version[agent]"]=edited
declare entries["literal key"]='declared value'
declare -A more["single key"]=created
printf 'updated:<%s>:<%s>:<%s>\n' "${entries[$key]}" "${entries["literal key"]}" "${more["single key"]}"
declare -p entries more
( entries["version[agent]"]=worker; printf 'worker:<%s>\n' "${entries[$key]}" > helper.out )
cat helper.out
printf 'parent:<%s>\n' "${entries[$key]}"
""", presence={"helper.out": True}, exact_stderr=True,
    ),
    public_invocation(
        "public-associative-array-initializer-order", "-c",
        r"""declare -A probe=([""]=x); printf 'invalid-declare:%s\n' "$?"; declare -A data=([old]=old)
data=([$(printf key >> trace; printf first)]=$(printf value >> trace; printf first-value) [copy]="${data[first]}" [was]="${data[old]}" [brace]=p{a,b})
cat trace
printf '\n'
declare -p data
key='@'
data=(["@"]="quoted" ["$key"]="variable" [@]="bare" [""]="empty" "$(printf skipped > marker; printf invalid)" [valid]=ok)
printf 'assign:%s\n' "$?"
declare -p data
""", "bash", presence={"trace": True, "marker": False}, exact_stderr=True,
    ),
    public_invocation(
        "public-indexed-array-export-attribute", "-c",
        r"""WBASH_AX=(temporary) | cat
printf 'parent:<%s>\n' "$WBASH_AX"
awk 'BEGIN { printf "parent-env:<%s>\n", ENVIRON["WBASH_AX"] }' </dev/null
declare -ax WBASH_AX
printf 'converted:<%s>\n' "${WBASH_AX[0]}"
WBASH_AX[$(printf 1001) - 1001]=1
printf 'value:<%s>\n' "${WBASH_AX[0]}"
declare -p WBASH_AX
export -p | grep WBASH_AX
declare -px | grep WBASH_AX
awk 'BEGIN { print ("WBASH_AX" in ENVIRON) ? "exported" : "absent" }' </dev/null
declare +x WBASH_AX
declare -p WBASH_AX
printf 'file:<%s>\n' "${WBASH_AX[0]}" > helper.out
cat helper.out
""", environment={"WBASH_AX": "inherited"},
        presence={"helper.out": True}, exact_stderr=True,
    ),
    public_invocation(
        "public-global-declaration-with-local-shadow", "-c",
        r"""scope=outer
list=(outer)
show() { printf 'nested:<%s>:<%s>\n' "$scope" "${list[0]}"; }
write_scope() {
  declare scope=local
  declare -a list=(local)
  declare -g scope=updated
  declare -g -a list=(updated)
  declare -g list[2]=visible
  printf 'function:<%s>:<%s>\n' "$scope" "${list[0]}" > helper.out
  printf 'element:<%s>\n' "${list[2]}"
  show
}
printf 'before:<%s>:<%s>\n' "$scope" "${list[0]}"
write_scope
cat helper.out
printf 'after:<%s>:<%s>\n' "$scope" "${list[0]}"
declare -p list
""", presence={"helper.out": True}, exact_stderr=True,
    ),
    public_invocation(
        "public-function-local-bindings", "-c",
        r"""number=outer
entries=([2]=outer)
nested() { number=$((number + 2)); printf 'nested:<%s>\n' "$number"; }
outer() {
  local WBASH_SCOPE_VALUE=local
  local -i number=2+3
  local -A entries=([key]='two words')
  nested
  ( local stage=child; number=99; printf 'child:<%s>:<%s>:<%s>\n' "$stage" "$number" "${entries[key]}" ) | cat
  printf 'substitution:<%s>\n' "$(printf '%s' "${entries[key]}")"
  awk 'BEGIN { printf "environment:<%s>\n", ENVIRON["WBASH_SCOPE_VALUE"] }' </dev/null
  printf 'parent:<%s>:<%s>\n' "$number" "${stage-unset}"
  unset number
  printf 'unset:<%s>\n' "${number-unset}"
  return 7
}
outer
printf 'returned:<%s>:<%s>:<%s>\n' "$?" "$number" "${entries[2]}"
awk 'BEGIN { printf "environment:<%s>\n", ENVIRON["WBASH_SCOPE_VALUE"] }' </dev/null
""", environment={"WBASH_SCOPE_VALUE": "inherited"}, exact_stderr=True,
    ),
    public_invocation(
        "public-unset-negative-array-indices", "-c",
        r"""x=([2]=two [5]=five)
unset 'x[-10]'; printf 'invalid:%s\n' "$?"
unset 'x[-3]'; printf 'hole:%s\n' "$?"
unset 'x[-1]'; printf 'last:%s\n' "$?"
declare -a empty=()
unset 'empty[-1]'; printf 'empty:%s\n' "$?"
unset 'unset_array[-1]'; printf 'missing:%s\n' "$?"
declare -p x empty > helper.out
cat helper.out
""", "bash", presence={"helper.out": True}, exact_stderr=True,
    ),
    public_invocation(
        "public-indexed-array-append", "-c",
        r"""x=([2]=two [5]=five)
x+=( six [-1]=last after [10]=ten next )
declare -p x
x[-2]+=foo
x[20]+=new
printf '<%s>:<%s>\n' "${x[-2]}" "${x[20]}"
declare -p x > helper.out
cat helper.out
""", presence={"helper.out": True}, exact_stderr=True,
    ),
    public_invocation(
        "public-declare-array-case-attributes", "-c",
        r"""declare -a words=(One Two)
declare -l words
declare -p words
declare -l words[2]=THREE
words[1]+=TAIL
declare -p words
init=([4]=MIXED)
declare -ul words=("${init[@]}" FOUR)
declare -p words
declare -a +l words=(MiXeD)
declare -p words
declare -Au map=([Key]=value)
map[Key]+=tail
map+=( [Other]=next )
declare -p map
printf '<%s>:<%s>\n' "${map[Key]}" "${map[Other]}"
""", exact_stderr=True,
    ),
    public_invocation(
        "public-declare-scalar-case-attributes", "-c",
        r"""label=MiXeD
declare -l label
declare -p label
label+=TAIL
declare -u label+=more
declare -p label
declare -c title='aBCD EFGH'
printf '%s\n' "$title"
declare -iu number=2+3
number+=2
declare -p number
declare -rl fixed=KEEP
declare -u fixed
declare -p fixed
declare -l label=outer
probe() {
    local -u label=inner
    ( label=child; printf '%s\n' "$label" ) | cat
    declare -p label
    declare -gl label=Global
}
probe
printf '%s\n' "$label"
export label=EXPORTED
export -p | grep '^declare -xl label='
show() { printf '%s\n' "$label"; }
label=RAW show
label+=TAIL show
printf '%s\n' "$label" > helper.out
cat helper.out
""", presence={"helper.out": True}, exact_stderr=True,
    ),
    public_invocation(
        "public-declare-case-attribute-locale", "-c",
        r"""declare -l value
value=$'A\303\211\377Z'
printf '%s\n' "$value"
LC_ALL=C.utf8
declare -u value=$'a\303\251\303\237\317\203\377z'
printf '%s\n' "$value"
declare -c value=$'\377ABC'
printf '%s\n' "$value"
declare -l lower=LOW indexed=(ONE)
declare -Au assoc=([Key]=VALUE)
declare -u upper=UP
declare -lp
declare -ulp
declare -aup
""", environment={"LC_ALL": "C"}, exact_stderr=True,
    ),
    public_invocation(
        "public-declare-parenthesized-array-element-warning", "./quoted.sh",
        files={"quoted.sh": b"""declare 'created[1]=(var)' 2> warn.out
printf 'status:%s\\n' "$?"
declare existing[3]=before
declare existing[1]='(var)'
payload='(literal)'
declare via_value[1]="$payload"
scalar=before
declare scalar[1]='(var)'
declare -a typed[4]='(yes two)'
declare -A assoc[Key]='([A]=yes [B]=two)'
declare -p created existing via_value scalar typed assoc
cat warn.out
"""}, presence={"warn.out": True}, exact_stderr=True,
    ),
    public_invocation(
        "public-array-append-expansion-attributes", "-c",
        r"""x=(one)
x+=( "$((x[3] = 9))" )
declare -p x
x=([0]=a [0]+=b)
x+=( [0]+=c [0]+=d )
x+=(pipeline) | cat
declare -p x
declare -A pairs=([key]=one)
pairs+=( [key]+=two [new]=added )
pairs[key]+=three
declare -p pairs
declare -ai n=([0]=2)
n[0]+=n[0]++
n[2]+=2+3
declare -p n
declare -a words=(one)
declare -a 'words+=(two "three four")'
declare -p words
""", exact_stderr=True,
    ),
    public_invocation(
        "public-array-brace-initializer", "-c",
        r"""unset missing
part='two words'
parts=({Mon,Tues,Wednes}day "$part"{1..2} '{quoted,literal}' {,end} ${missing:-'{later,expanded}'} [12]=tail{a,b} [15]=fixed)
declare -p parts
declare -a direct=({aa,bb} [5]=v{1,2} "{xx,yy}")
declare -p direct
declare -a 'quoted=({aa,bb} [5]=v{1,2} "{xx,yy}")'
declare -p quoted
empties=({,last} {left,''} ""{,suffix} {x,y}"")
declare -p empties
values=(pre ${missing}{,} {left,"$missing"} ${missing}{,end} "$missing"{,last} after)
declare -p values
counter=0
items=({x,y}$((counter++)))
declare -p items
printf 'counter:<%s>\n' "$counter"
""",
        files={"1=taila": b"glob decoy\n"}, presence={"1=taila": True}, exact_stderr=True,
    ),
    Case("shell-status-quoting", r"""echo "$?"; grep absent input; printf '<%s>\n' $? "${?}" '$?' \$? "${?}suffix" """,
         {"input": b"present\n"}),
    Case("shell-status-conditionals",
         """grep absent input && echo skipped; printf '%d\\n' "$?"; echo data | grep absent || printf '%d\\n' "$?" """,
         {"input": b"present\n"}),
    Case("shell-status-session",
         'grep absent input\n\nalias previous=\'echo "$?"\'\ngrep absent input\nprevious\n'
         'wbash_missing_status_tool\n\nprintf "%d\\n" "${?}"\n', {"input": b"present\n"}, session=True),
    Case("shell-status-expansion-sites",
         r"""grep absent input; export WBASH_STATUS=$?; printf '%s\n' "$WBASH_STATUS"; grep absent input; echo "$?" >"result.$?"; cat result.1""",
         {"input": b"present\n"}, {"result.1": True}),
    Case("shell-status-substitution",
         r"""grep absent input; printf '<%s>\n' "$?" "$(printf '%s:' "$?"; echo "$(echo "$?")")" "$?"; echo "$?" """,
         {"input": b"present\n"}),
    Case("shell-status-substitution-local",
         r"""grep absent input; printf '<%s>\n' "$(echo "$?"; grep -q present input; echo "$?")" "$?" """,
         {"input": b"present\n"}),
    Case("shell-status-substitution-in-word",
         r"""grep absent input; printf '<%s>\n' "$?:$(grep -q present input)${?}:$(printf '%s' "$?"):$?" """,
         {"input": b"present\n"}),
    Case("shell-status-pipeline-worker",
         r"""grep absent input; printf '%s\n' "$(printf '%s' "$?")" | cat; echo "$?"; grep absent input; echo "$?" | grep -x 1""",
         {"input": b"present\n"}),
    Case("shell-status-substitution-only",
         r"""$(grep absent input); echo "$?"; grep absent input; $(exit); echo "$?"; grep absent input; $(); echo "$?" """,
         {"input": b"present\n"}),
    Case("shell-status-exit", r"""grep absent input; exit "$?"; echo skipped""",
         {"input": b"present\n"}, status=1),
    Case("shell-status-exit-subshell", r"""echo "$(exit 7)" "$?"; $(exit 7); echo "$?"; echo pipe | exit -1; echo "${?}" """),
    Case("shell-status-exit-arguments", "exit 1 2; echo skipped", status=1),
    Case("shell-status-exit-arguments-interactive",
         """printf '%s\\n' 'exit 1 2' 'echo "$?"' 'exit -- 258' | bash --noprofile --norc -i""",
         windows='exit 1 2\necho "$?"\nexit -- 258\n', status=2, session=True),
    Case("shell-status-exit-with-empty-substitution", "grep absent input; exit $(); echo skipped",
         {"input": b"present\n"}, status=1),
    Case("shell-status-exit-invalid", r"""exit invalid; echo skipped""", status=2),
    Case("shell-export",
         r"""export WBASH_DYNAMIC_VALUE='first value'; printf '<%s>\n' $WBASH_DYNAMIC_VALUE; export WBASH_COPIED_VALUE=$WBASH_DYNAMIC_VALUE; printf '<%s>\n' "$WBASH_COPIED_VALUE"; export WBASH_DYNAMIC_VALUE=next; echo "$WBASH_DYNAMIC_VALUE" """),
    Case("shell-bare-assignment",
         r"""WBASH_BARE_VALUE='two words'; WBASH_BARE_COPY=$WBASH_BARE_VALUE; WBASH_BARE_EMPTY=; printf '<%s><%s><%s>\n' "$WBASH_BARE_VALUE" "$WBASH_BARE_COPY" "$WBASH_BARE_EMPTY"; printf 'sub=<%s>\n' "$(echo "$WBASH_BARE_VALUE")"; WBASH_BARE_STATUS=$(grep absent input); printf 'status=%s\n' "$?"; export WBASH_BARE_EXPORTED=$WBASH_BARE_VALUE; WBASH_BARE_EXPORTED=updated; printf 'exported=<%s>\n' "$WBASH_BARE_EXPORTED"; WBASH_PIPE_VALUE=isolated | cat; printf 'pipe=<%s>\n' "$WBASH_PIPE_VALUE" """,
         {"input": b"present\n"}),
    Case("more", "more rows", {"rows": b"one\r\ntwo\x00\xff\nlast"}),
    Case("less-binary", "less -Ns +/absent '测试 file' rows",
         {"测试 file": b"one\r\ntwo\x00\xff\nlast", "rows": b"\n\nother\n"}),
    Case("less-stdin", "cat rows | less -F -S", {"rows": b"\x00\xff\r\n\n\nlast"}),
    Case("less-explicit-stdin", "less +2 before - after <input >out; cat out",
         {"before": b"head\n", "after": b"\ntail", "input": b"middle\x00\xff"}, {"out": True}),
    Case("less-missing", "less absent directory rows",
         {"directory": None, "rows": b"contents\n"}, exact_stderr=True),
    Case("less-invalid-option", "less -Z --bogus rows",
         {"rows": b"contents\n"}, exact_stderr=True),
    Case("less-option-shaped-filename", "less rows -N",
         {"rows": b"head\n", "-N": b"tail\n"}, exact_stderr=True),
    Case("more-stdin", "cat rows | more -s", {"rows": b"one\r\n\n\ntwo\x00\xff\nlast"}),
    Case("more-stdin-and-file", "more +3 rows <input", {"input": b"head\n", "rows": LINES}),
    Case("more-files", "more -s +3 'rows one' '测试 file'",
         {"rows one": b"one\nskip\n\n\nlast", "测试 file": b"other\n"}),
    Case("more-search", "more +/two rows; more +/absent rows", {"rows": b"one\n\n\ntwo\nlast\n"}),
    Case("more-invalid", "more -n 2 rows", {"rows": b"one"}, status=1, exact_stderr=True),
    Case("more-missing", "more absent directory rows",
         {"directory": None, "rows": b"one\r\n"}, exact_stderr=True),
    Case("shell-tilde", r"""printf '<%s>\n' ~ "~/child" """,
         {"home/child": None},
         environment={"HOME": "/work/shell-tilde/home"},
         windows_environment={"HOME": r"{cwd}\home"}),
    Case("shell-tilde-current-home",
         r"""HOME='/virtual/home path'; printf '<%s>\n' ~ ~/child "~/child"; HOME=; printf '<%s>\n' ~""",
         environment={"HOME": ""},
         windows_environment={"HOME": "", "USERPROFILE": ""}),
    public_invocation(
        "public-assignment-tilde-expansion", "-c",
        r"""HOME='/a b'
declare one=~ 'two=~' three=~/'sp ace' four=~:~/bin
declare -a array[3]=~ index=(~ "~/child" ~/'d e')
declare -A keys=([Key]=~)
plain=~
joined=base
joined+=~:/other:~/last
declare -p one two three four array index keys plain joined
printf '<%s>\n' ~ "~" var=~ "var="~ 'var'=~ var=~:/srv:~ invalid-name=~
printf '<%s>\n' ~"quoted" ~/suffix ~:end bare=~'quoted'
set -o posix
printf 'posix:<%s>\n' var=~ var=~:~/child
declare posix=~:~/bin
declare -p posix > tilde.out
cat tilde.out
""", presence={"tilde.out": True}, exact_stderr=True,
    ),
    Case("shell-indexed-array-core",
         r"""values=(alpha "two words" gamma); values[4]="four value"; values[1]=updated; unset 'values[0]'; printf '<%s>\n' "${values[@]}" "${values[1]}" "${values[-1]}" "$values" "${#values[@]}"; printf 'sub=<%s>\n' "$(printf '[%s]' "${values[@]}")"; unset 'values[-1]'; printf 'after-unset:<%s>:<%s>\n' "${#values[@]}" "${values[-1]}"; unset 'values[@]'; printf 'after-clear:<%s>\n' "${#values[@]}"; empty=(); set -- "${empty[@]}"; printf 'empty-at:%s\n' "$#"; set -- "pre${empty[@]}post" "${empty[*]}"; printf 'empty-words:%s\n' "$#"; printf '[%s]\n' "$@" """,
         exact_stderr=True),
    public_invocation("public-indexed-array-element-compound-assignment", "-c",
         r"""values=(seed)
printf 'before\n'
values[7]=(first second); printf 'unexpected\n'
printf 'status:%s count:%s\n' "$?" "${#values[@]}"
printf 'value:<%s>\n' "${values[0]}"
printf 'after\n'""",
         "bash",
         exact_stderr=True),
    public_invocation(
        "public-indexed-array-invalid-subscripts", "./subscripts.sh",
        files={"subscripts.sh": rb"""values=(seed two)
values[]=empty; printf 'unexpected empty\n'
printf 'empty:%s\n' "$?"
values[*]=star; printf 'unexpected star\n'
printf 'star:%s\n' "$?"
values[@]=at; printf 'unexpected at\n'
printf 'at:%s\n' "$?"
values[   ]=blank
values[ -99 ]=negative; printf 'unexpected negative\n'
printf 'negative:%s\n' "$?"
declare -r locked[100]
locked[-2]=negative
printf 'locked-negative:%s\n' "$?"
printf 'bad value: <%s>\n' "${values[   ]}"; printf 'unexpected expansion\n'
printf 'expansion:%s\n' "$?"
declare -p values locked
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-array-negative-read-diagnostics", "./negative-read.sh",
        files={"negative-read.sh": b"""values[-2]=value
printf 'empty:<%s>\\n' "${values[-4]}"
values[5]=value
printf 'underflow:<%s>\\n' "${values[-7]}"
printf 'negative-hole:<%s>\\n' "${values[-5]}"
printf 'positive-hole:<%s>\\n' "${values[1]}"
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-declare-empty-array-subscript", "./empty-array-subscript.sh",
        files={"empty-array-subscript.sh": b"""declare -r values[]=value
printf 'declare:%s\\n' "$?"
declare -a []=value
printf 'identifier:%s\\n' "$?"
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-array-length-nounset", "-c",
        r"""set -u
values=([2]=stored)
printf 'sparse:<%s>\n' "${#values[4]}" "${#values[@]}"
values=()
printf 'empty:<%s>\n' "${#values[4]}" "${#values[@]}"
unset WBASH_UNASSIGNED_LENGTH; declare -a WBASH_UNASSIGNED_LENGTH
printf '<%s>\n' "${#WBASH_UNASSIGNED_LENGTH[$(printf evaluated > index-evaluated; printf 0)]}"; printf 'discarded\n'
printf 'next:<%s>\n' "$?" """,
        "caller", presence={"index-evaluated": False}, exact_stderr=True,
    ),
    public_invocation(
        "public-indexed-array-compound-invalid-members", "./members.sh",
        files={"members.sh": rb"""values=([9]=old)
values=(one []=empty [1]='two words' [*]=star [@]=at [-99]=negative tail [-1]=replacement after)
printf 'status:%s\n' "$?"
declare -p values
set -- '[8]=variable'
literal=('[7]=literal' "$1" [1+2]='real index' [ 2 + 2 ]='space expression')
declare -p literal
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-read-indexed-array-element", "-c",
        r"""values=(seed)
printf 'element two\n' | ( read -p 'hidden prompt' 'values[2]'; declare -p values )
read -p 'hidden prompt' 'values[2]' <<< 'element two'
read -a other -p 'hidden prompt' <<< 'three four'
printf 'status:%s\n' "$?"
declare -p values other
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-array-pattern-operators", "-c",
        r"""values=([2]='a/first last' [5]='b/bravo' [9]='' [12]='a/again')
IFS=:
slot=2
printf 'at:<%s>\n' "${values[@]##*/}"
printf 'star:<%s>\n' "${values[*]%%/*}"
printf 'bracket:<%s>\n' "${values[@]%%[ab]*}"
printf 'replace:<%s>\n' "${values[@]/#a\//root\/}"
printf 'selected:<%s>\n' "${values[$slot]##*/}" "${values[6/3]//a/A}"
joined="${values[@]##*/}"
joined_star="${values[*]##*/}"
printf 'assignment:<%s>\n' "$joined" "$joined_star"
values=(one/two:three four/five)
printf 'unquoted:<%s>\n' ${values[@]#*/}
IFS=
printf 'no-ifs-star:<%s>\n' ${values[*]#*/}
empty=()
set -u
set -- "${empty[@]##*/}" "${missing[@]##*/}" "${missing[*]##*/}"
printf 'empty:%s:<%s>\n' "$#" "$1"
scalar=a/value
printf 'scalar:<%s>\n' "${scalar[@]#*/}" "${scalar[0]#*/}"
set -- 'a/word pair' 'another'
printf 'positional:<%s>\n' "${@#*/}" "${*//a/A}"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-indexed-array-empty-and-unset-lists", "-c",
        r"""declare -a deferred
empty=()
last=(one)
cleared=(one two)
starred=(one two)
unset 'last[0]' 'cleared[@]' 'starred[*]'
declare -p deferred empty last
for name in cleared starred; do
    declare -p "$name" 2>/dev/null
    printf 'lookup %s:%s\n' "$name" "$?"
done
printf 'worker:\n%s\n' "$(declare -p deferred empty last)"
cleared=scalar
declare -p cleared
""",
        exact_stderr=True,
    ),
    Case("shell-indexed-array-compound-subscripts",
         r"""WBASH_INDEXED_LIST=([2]=two [0]=zero tail); declare -p WBASH_INDEXED_LIST; printf '<%s>\n' "${WBASH_INDEXED_LIST[@]}" "${#WBASH_INDEXED_LIST[@]}" """,
         exact_stderr=True),
    Case("shell-read-indexed-array",
         r"""read -a WBASH_READ_ARRAY <<< 'alpha two words gamma'; printf 'array:<%s><%s><%s>\n' "${#WBASH_READ_ARRAY[@]}" "${WBASH_READ_ARRAY[0]}" "${WBASH_READ_ARRAY[3]}"; read -r first rest <<< 'first two words remain'; read <<< 'whole line remains intact'; printf 'scalar:<%s><%s>\n' "$first" "$rest"; printf 'reply:<%s>\n' "$REPLY";""",
         exact_stderr=True),
    Case("shell-declare-indexed-array",
         r"""WBASH_DECLARE_ARRAY=seed; declare -a WBASH_DECLARE_ARRAY; printf 'existing=<%s><%s><%s>\n' "${#WBASH_DECLARE_ARRAY[@]}" "${WBASH_DECLARE_ARRAY[0]}" "$WBASH_DECLARE_ARRAY"; WBASH_DECLARE_ARRAY=reset; WBASH_DECLARE_ARRAY[2]=tail; printf 'updated=<%s><%s><%s><%s>\n' "${#WBASH_DECLARE_ARRAY[@]}" "${WBASH_DECLARE_ARRAY[0]}" "${WBASH_DECLARE_ARRAY[2]}" "$WBASH_DECLARE_ARRAY"; declare -a WBASH_EMPTY_ARRAY; printf 'empty=<%s>\n' "${#WBASH_EMPTY_ARRAY[@]}" """,
         exact_stderr=True),
    Case("shell-declare-indexed-array-list",
         r"""WBASH_DECLARE_LIST=(alpha "two words"); WBASH_DECLARE_LIST[4]=last; declare -a WBASH_EMPTY_LIST; declare -a | grep WBASH_""",
         exact_stderr=True),
    public_invocation(
        "public-declare-bash-arrays", "./array-list.sh",
        files={"array-list.sh": (
            b"declare -a\n"
            b"printf 'context:<%s><%s><%s><%s><%s><%s><%s>\\n' "
            b"\"${BASH_SOURCE[0]}\" \"${BASH_LINENO[0]}\" "
            b"\"${#BASH_ARGC[@]}\" \"${#BASH_ARGV[@]}\" "
            b"\"${#FUNCNAME[@]}\" \"${#DIRSTACK[@]}\" \"${#GROUPS[@]}\"\n"
            b"printf 'group:<%s>\\n' \"${GROUPS[@]}\"\n"
            b"printf 'group-id:<%s>\\n' \"$(id -G)\"\n"
        )},
        exact_stderr=True,
    ),
    Case("shell-declare-print-indexed-array",
         r"""WBASH_PRINT_ARRAY=(one two); WBASH_PRINT_OTHER=(three); WBASH_PRINT_SCALAR=value; declare -pa WBASH_PRINT_OTHER WBASH_PRINT_SCALAR WBASH_PRINT_ARRAY""",
         exact_stderr=True),
    Case("shell-declare-indexed-subscript",
         r"""declare -a WBASH_DECL_SUBSCRIPT[256]; declare -p WBASH_DECL_SUBSCRIPT; declare -a WBASH_DECL_SUBSCRIPT[4]=tail; declare -pa WBASH_DECL_SUBSCRIPT; declare -r WBASH_DECL_READONLY=held; declare -p WBASH_DECL_READONLY""",
         exact_stderr=True),
    Case("shell-declare-without-attributes",
         r"""declare WBASH_DECL_PLAIN=word; declare WBASH_DECL_PLAIN_ARRAY[4]=item; declare -p WBASH_DECL_PLAIN WBASH_DECL_PLAIN_ARRAY""",
         exact_stderr=True),
    Case("shell-integer-array-attributes",
         r"""declare -i WBASH_INTEGER=1+2; WBASH_INTEGER=WBASH_INTEGER*4; declare -i -a WBASH_INTEGER_ARRAY; WBASH_INTEGER_ARRAY=(2+4 1+6 7+2); WBASH_INTEGER_ARRAY[4]=4+1; typeset -i -a WBASH_TYPESET_ARRAY=(3+3); declare -p WBASH_INTEGER WBASH_INTEGER_ARRAY WBASH_TYPESET_ARRAY; declare +i WBASH_INTEGER; WBASH_INTEGER=2+3; declare -p WBASH_INTEGER""",
         exact_stderr=True),
    public_invocation(
        "public-eval-array-arguments", "-c",
        r"""text='one two'; eval values=( "" "$text" "$(printf three)" [7]=tail ) ';' 'assigned=done'; declare -p values assigned""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-let-parenthesized-assignments", "-c",
        r"""five=5; let first=($five + 3) 'first*=2' second=(first + 2); let third=(4*3)/2; declare -i number; number=(5+3); number=(4*3)/2; plain=(4*3)/2; declare -p first second third number plain""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-array-multiline-initializer", "-c",
        "declare -a values=(case in # a closing ) in a comment\nif then ! last\\ \n); declare -p values",
        exact_stderr=True,
    ),
    public_invocation(
        "public-array-redirection-syntax-recovery", "./array-redirection.sh",
        files={"array-redirection.sh": (
            b"values=(previous)\nvalues=( <> < > ! )\nprintf 'status:%s\\n' \"$?\"\ndeclare -p values\n"
        )},
        exact_stderr=True,
    ),
    public_invocation(
        "public-array-ordinary-command-syntax-error", "./array-command.sh",
        files={"array-command.sh": (
            b"printf '%s\\n' -a values=(one 'two three')\nprintf 'unexpected\\n'\n"
        )},
        status=2,
        exact_stderr=True,
    ),
    Case("shell-declare-plus-indexed-array",
         r"""WBASH_DECL_PLUS_SCALAR=value; WBASH_DECL_PLUS_ARRAY=(one two); readonly -a WBASH_DECL_PLUS_ARRAY; declare +a WBASH_DECL_PLUS_SCALAR; declare +a WBASH_DECL_PLUS_ARRAY 2>/dev/null; status=$?; declare -p WBASH_DECL_PLUS_SCALAR WBASH_DECL_PLUS_ARRAY; printf 'status:%s\n' "$status" """,
         exact_stderr=True),
    Case("shell-indexed-array-element-length",
         r"""values=(alpha "two words"); values[2]="hello world"; values[7]=last; printf '<%s>\n' "${#values[2]}" "${#values[-1]}" "${#values[@]}" "${#values[9]}"; values[8]="雪🌨"; LC_ALL=C; printf '<%s>\n' "${#values[8]}"; LC_ALL=C.UTF-8; printf '<%s>\n' "${#values[8]}" """,
         exact_stderr=True),
    Case("shell-arithmetic-indexed-array",
         r"""values=(3 6); printf 'sum=<%s>\n' "$((values[0] + values[1]))"; ((values[1] += 4)); ((values[3] = values[1] * 2)); ((values[1]++)); ((values[1 + 2] += 1)); printf '<%s>\n' "$((values[0]))" "$((values[1]))" "$((values[3]))" "$((values[-1]))" "${#values[@]}"; let "values[0] += 2"; printf '<%s>\n' "$((values[0]))" """,
         exact_stderr=True),
    Case("shell-array-index-parameter-expansion",
         r"""_ENV=/bin/true; x=${_ENV[(_$-=0)+(_=1)-_${-%%*i*}]}; printf 'value:<%s>\n' "$x" """,
         exact_stderr=True),
    Case("shell-indexed-array-assignment-spaced-subscript",
         r"""values=(zero); values[7 + 8]='two words'; declare WBASH_QUOTED_INDEX["7 + 8"]='quoted index'; declare -p values WBASH_QUOTED_INDEX """,
         exact_stderr=True),
    Case("shell-unset-scalar-array-subscript",
         r"""WBASH_UNSET_SCALAR=held; unset 'WBASH_UNSET_SCALAR[2]' 2>/dev/null; status=$?; printf 'value:<%s> status:%s\n' "$WBASH_UNSET_SCALAR" "$status" """,
         exact_stderr=True),
    Case("substitution-quoting",
         r"""printf '<%s>\n' "$(printf 'one\ntwo\n\n')" $(printf 'one\ntwo\n') "$(printf '%s' "$(printf 'a)b')")" '$(echo literal)' \$\(quoted\)"""),
    Case("substitution-glob", r"""printf '<%s>\n' $(printf '%s' '*.txt') "$(printf '%s' '*.txt')" """,
         {"a.txt": b"", "b.txt": b"", ".hidden.txt": b""}),
    Case("substitution-input", r"""printf 'from pipe\n' | printf '[%s]\n' "$(cat)" | cat; printf '<%s>\n' "$(< 'a file')" """,
         {"a file": b"x\r\nlast\n\n"}),
    Case("substitution-redirection", r"""echo made >"$(printf 'file name')"; cat <"$(printf 'file name')" """,
         presence={"file name": True}),
    Case("substitution-isolation",
         r"""export WBASH_SCOPE=parent; printf '<%s>\n' "$(cd sub; export WBASH_SCOPE=child; echo "$WBASH_SCOPE"; cat rows)" "$WBASH_SCOPE"; cat rows""",
         {"sub/rows": b"inside\n", "rows": b"outside\n"}),
    Case("substitution-assignment", r"""export WBASH_SUB=$(printf 'one two\n'); printf '<%s>\n' "$WBASH_SUB" """),
    Case("substitution-status", "echo $(grep absent rows); $(grep absent rows)", {"rows": b"text\n"}, status=1),
    Case("substitution-skip", "printf ok || echo $(touch skipped); echo done", presence={"skipped": False}),
    Case("substitution-multiline", "echo \"$(\n  echo first # comment with )\n  echo second\n)\""),
    Case("substitution-syntax",
         'touch marker; echo "$(printf broken |)" || echo fallback; echo skipped',
         presence={"marker": True}, status=1),
    Case("substitution-syntax-skipped", 'echo kept || echo "$(printf broken |)"; echo done'),
    Case("substitution-syntax-nested", 'echo before; echo "$(echo "$(printf broken |)")"; echo after'),
    Case("substitution-syntax-piped", 'printf data | echo "$(printf broken |)"; echo after'),
    public_invocation(
        "public-shell-pid", "-c",
        r"""pid=$$
[ "$pid" -gt 0 ] && [ "${$}" = "$pid" ] && printf 'direct\n'
printf 'quoted:%s:%s\n' '$$' "\$\$"
[ "${#$}" = "${#pid}" ] && [ "${$:-missing}" = "$pid" ] &&
    [ "${$:1}" = "${pid:1}" ] && [ "${$%?}" = "${pid%?}" ] && printf 'operators\n'
[ "$(($$ + 1))" -eq "$((pid + 1))" ] && printf 'arithmetic\n'
declare -a captured=(')' $$)
[ "${captured[1]}" = "$pid" ] && printf 'array\n'
( [ "$$" = "$pid" ] && printf 'subshell\n' )
[ "$(printf '%s' "$$")" = "$pid" ] && printf 'substitution\n'
{ [ "$$" = "$pid" ] && printf 'pipeline\n'; } | cat
{ [ "$$" = "$pid" ] && printf 'background\n'; } &
wait "$!"
. ./source.sh
"$WBASH_PID_SHELL" ./child.sh "$pid"
printf 'after child\n'
""",
        files={
            "source.sh": b"""[ "$$" = "$pid" ] && printf 'source\\n'\n""",
            "child.sh": b"""[ "$$" -gt 0 ] && [ "$$" -ne "$1" ] && printf 'new shell\\n'\n""",
        },
        environment={"WBASH_PID_SHELL": "bash"},
        windows_environment={"WBASH_PID_SHELL": "wbash"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-script-readonly-identifier-location", "./script.sh",
        files={"script.sh": b"readonly a[5]\nprintf 'continued\\n'\n"},
        exact_stderr=True,
    ),
    Case("alias-commands", "\n".join([
        """alias view='head' chain='view' head='head -n 1'""",
        """chain 'a file' | grep alpha""",
        """head 'a file' 2>errors""",
        """'head' 'a file'""",
        """alias pipe='cat "a file" | grep beta'""",
        """pipe >result; head result""",
    ]), {"a file": b"alpha\nbeta\n"}, presence={"result": True, "errors": True}, session=True),
    Case("alias-timing", "\n".join([
        """alias show='echo original'""",
        """alias show='echo changed'; show; echo "$(show)" """,
        """show""",
        """echo "$(unalias show; alias show 2>/dev/null; echo inside)" | cat""",
        """unalias show | cat; show""",
        """unalias -a; alias""",
    ]), windows="\n".join([
        """alias show='echo original'""",
        """alias show='echo changed'; show; echo "$(show)" """,
        """show""",
        """echo "$(unalias show; alias show 2>errors; echo inside)" | cat""",
        """unalias show | cat; show""",
        """unalias -a; alias""",
    ]), session=True),
    Case("alias-expansion", "\n".join([
        """alias first='echo ' second='third' third='value'""",
        """first second""",
        """first 'second'""",
        """first >output second; cat output""",
        """alias nothing=''""",
        """nothing echo done""",
        """alias echo='counter' counter='echo marker'""",
        """echo end""",
    ]), session=True),
    Case("alias-listing", "\n".join([
        """alias r="echo we're" z='cat -n' a='echo a'""",
        """alias -p""",
        """alias r | cat""",
        """alias missing r""",
    ]), status=1, session=True),
    Case("history-operations", "\n".join([
        "history -c",
        "echo one",
        "echo two",
        "history -p '!!' '!1' '!-2' '!echo' '!?one?'",
        "history 4 | cat",
        "history 3",
    ]), session=True, history=True),
    Case("history-filters", "\n".join([
        "history -c",
        "export HISTCONTROL='ignoreboth:erasedups'",
        "export HISTIGNORE='echo hidden*:&'",
        "echo a",
        "echo a",
        " echo ignored",
        "echo hidden",
        "echo b",
        "echo a",
        "export HISTSIZE=3",
        "history",
    ]), session=True, history=True),
    Case("history-file", "\n".join([
        "history -c",
        """history -r '输入 file'""",
        """printf 'from other shell\\n' >>'输入 file'""",
        """history -n '输入 file'""",
        """history -n '输入 file'""",
        "history 4",
        "history -w saved",
        "cat saved",
    ]), {"输入 file": b"earlier\n"}, presence={"saved": True}, session=True, history=True),
    Case("history-append", "\n".join([
        "history -c",
        "echo first",
        "history -a saved",
        "echo second",
        "history -a saved",
        "cat saved",
    ]), {"saved": b"earlier\n"}, session=True, history=True),
    Case("history-invalid", "\n".join([
        "history -c",
        "history -p '!1000' plain",
        "history -d -1",
    ]), status=1, session=True, history=True),
    Case("cut", r"cut -d ',' -f 2 input; cut -c 1-2 input", {"input": b"a,9,x\nb,8,y\n"}),
    Case("sort", "sort -n -r -u nums", {"nums": b"2\n10\n2\n"}),
    Case("uniq", "uniq -c groups; uniq -d groups; uniq -u groups", {"groups": b"a\na\nb\na\n"}),
    Case("wc", "wc -l -w -c a b", {"a": b"123456789 word\r\n", "b": b"p q r\n"}),
    Case("tr", r"printf 'aaabbaa\n' | tr -s a; printf 'a1b2\n' | tr -d '0-9'; printf 'abc\n' | tr a-c A-C"),
    Case("tee", r"printf 'new\n' | tee -a out; cat out", {"out": b"old\n"}),
    Case("ls", "ls -a tree; ls -al tree", {"tree/.hidden": b"", "tree/regular": b"r"}),
    Case("pwd", "pwd"),
    Case("cd", 'cd "child folder"; pwd', {"child folder/file": b""}),
    public_invocation(
        "public-cd-directory-variables", "-c",
        r"""[ "$PWD" -ef . ] && printf 'startup:%s\n' "${OLDPWD-unset}"
cd - 2>/dev/null; printf 'initial-dash:%s\n' "$?"
base=$PWD
HOME='child folder'; cd
child=$PWD
[ "$PWD" -ef . ] && [ "$OLDPWD" = "$base" ] && printf 'entered\n'
"$WBASH_DIRECTORY_SHELL" -c '[ "$PWD" -ef . ] && [ "$OLDPWD" = "$1" ] && printf "exported\n"' worker "$base"
cd missing 2>/dev/null; status=$?
[ "$PWD" = "$child" ] && [ "$OLDPWD" = "$base" ] && printf 'failed:%s\n' "$status"
( cd "$OLDPWD"; [ "$PWD" = "$base" ] && [ "$OLDPWD" = "$child" ] && printf 'subshell\n' )
printf '' | cd "$OLDPWD"
[ "$PWD" -ef . ] && [ "$PWD" = "$child" ] && [ "$OLDPWD" = "$base" ] && printf 'isolated\n'
cd -- - > returned
read -r returned < "$child/returned"
[ "$returned" = "$base" ] && [ "$PWD" = "$base" ] && [ "$OLDPWD" = "$child" ] && printf 'returned\n'
unset HOME
cd 2>/dev/null; printf 'unset-home:%s\n' "$?"
PWD=override; cd ''; printf 'empty:%s:%s\n' "$?" "$OLDPWD"
unset PWD; cd .; printf 'unset-pwd:%s\n' "${OLDPWD-unset}"
readonly PWD; cd 'child folder' 2>/dev/null
status=$?
[ "$PWD" -ef .. ] && [ "$OLDPWD" = "$PWD" ] && printf 'readonly:%s\n' "$status"
""",
        files={"child folder/file": b""},
        presence={"child folder/returned": True},
        environment={
            "PWD": "not a directory", "OLDPWD": "not a directory",
            "WBASH_DIRECTORY_SHELL": "bash",
        },
        windows_environment={"WBASH_DIRECTORY_SHELL": "wbash"},
        exact_stderr=True,
    ),
    Case("touch", "touch made; touch -c skipped", presence={"made": True, "skipped": False}),
    Case("mkdir", 'mkdir -p "one/two"; mkdir -p "one/two"', presence={"one/two": True}),
    Case("rmdir", "rmdir empty", {"empty": None}, {"empty": False}),
    Case("cp", "cp -r source target; cat target/inner/file", {"source/inner/file": b"data\n"},
         {"target/inner/file": True, "source/inner/file": True}),
    Case("mv", "mv source target; cat target", {"source": b"new\n", "target": b"old\n"},
         {"source": False}),
    Case("rm", "rm -rf tree absent", {"tree/inner/file": b"data\n"}, {"tree": False}),
    Case("find", "find tree -maxdepth 2 -type f -name '*.txt' -print0",
         {"tree/a space.txt": b"", "tree/sub/b.txt": b"", "tree/sub/nested/c.txt": b""}),
    Case("xargs", r"find tree -type f -print0 | xargs -0 -n 1 cat",
         {"tree/with space.txt": b"matched\n"},
         windows=r"find tree -type f -print0 | xargs -0 -n 1 cat"),
    Case("xargs-whitespace", r"""printf '%s\n' 'a "b c"' | xargs -n 1 printf '<%s>\n'; printf '' | xargs -r echo skipped"""),
    Case("du", "du -sh tree", {"tree/large": b"x" * 8192}),
    Case("df", "df -h ."),
    Case("diff", "diff -u old new", {"old": b"one\r\ntwo\n", "new": b"one\ntwo\n"}, status=1),
    Case("glob", r"""printf '<%s>\n' *.txt ?.txt "*.txt" \*.txt z*.txt .h*.txt""",
         {"a.txt": b"", "b.txt": b"", ".hidden.txt": b""}),
    Case("glob-class", r"""printf '<%s>\n' [ac].txt [a-c].txt [!ac].txt [^ac].txt "[ac].txt" [a-c].md [a"-"c].txt []a].txt""",
         {"a.txt": b"", "b.txt": b"", "c.txt": b"", "-.txt": b"", "].txt": b"", ".hidden.txt": b""}),
    Case("stream", "cat <data >out; cat absent 2>&1 | cat >>out; cat data | cat <out >copy; cat copy",
         {"data": b"prefix\r\n"}, {"out": True, "copy": True}),
    Case("status", 'cat absent 2>err | head -n 1; printf "next\\n"', presence={"err": True}),
    Case("syntax", "touch marker; echo |", presence={"marker": False}, status=2, reference_status=1),
    public_invocation("public-command-arguments", "-c",
                      r"""printf '<%s>\n' "$0" "$#" "$1" "$2" "$(printf '%s' "$1")"; exit 23""",
                      "脚本 零", "雪 花", "", status=23),
    public_invocation("public-command-incomplete", "-c", "echo |", status=1),
    public_invocation(
        "public-source-current-shell", "-c",
        r'''source ./source.sh
source_status=$?
printf 'after-source:%s:%s:%s\n' "$SOURCE_VALUE" "$#" "$source_status"
. ./source.sh
dot_status=$?
printf 'after-dot:%s\n' "$dot_status"
source ./pipeline.sh | cat
printf 'pipeline-parent:<%s>\n' "$PIPELINE_SOURCE_VALUE"
loader=source
"$loader" ./pipeline.sh | cat
printf 'expanded-pipeline-parent:<%s>\n' "$PIPELINE_SOURCE_VALUE"
source ./loop-return.sh
printf 'loop-return:%s\n' "$?"
type -t source .
source ./arguments.sh inner
argument_status=$?
printf 'caller:%s:%s:%s\n' "$#" "$1" "$argument_status"
. ./set-arguments.sh temporary
printf 'set:%s:%s\n' "$#" "$1"
. ./shift-zero.sh temporary
printf 'shift-zero:%s:%s\n' "$#" "$1"
. ./shift-one.sh temporary remaining
printf 'shift-one:%s:%s\n' "$#" "$1"
. ./nested.sh temporary
printf 'nested:%s:%s\n' "$#" "$1"
call_source() {
    source ./set-arguments.sh temporary
    printf 'function:%s:%s\n' "$#" "$1"
}
call_source function-argument''',
        "caller", "first arg",
        files={"source.sh": (
            b"SOURCE_VALUE='set by source'\n"
            b"printf 'inside:%s:%s\\n' \"$#\" \"$1\"\n"
            b"false\n"
        ), "pipeline.sh": (
            b"PIPELINE_SOURCE_VALUE=inside\n"
            b"printf 'pipeline-source\\n'\n"
        ), "loop-return.sh": (
            b"while return 6; do printf 'unreachable\\n'; done\n"
        ), "arguments.sh": (
            b"printf 'source:%s:%s\\n' \"$#\" \"$1\"\n"
            b"return 7\n"
            b"printf 'not-run\\n'\n"
        ), "set-arguments.sh": b"set -- changed values\n",
        "shift-zero.sh": b"shift 0\n", "shift-one.sh": b"shift\n",
        "nested.sh": b"set -- hidden\nsource ./shift-zero.sh\n"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-sourcepath", "-c",
        """shopt -q sourcepath; default=$?
source from-path.sh; enabled=$?
shopt -u sourcepath
source from-path.sh; disabled=$?
shopt -s sourcepath
. -- from-path.sh; reenabled=$?
printf 'sourcepath:%s:%s:%s:%s:%s\\n' "$default" "$enabled" "$disabled" "$reenabled" "$PATH_SOURCE_VALUE"
""",
        files={"scripts/from-path.sh": b"PATH_SOURCE_VALUE=loaded\n"},
        environment={"PATH": "/work/public-sourcepath/scripts:/usr/bin:/bin"},
        windows_environment={"PATH": r"{cwd}\scripts;" + os.environ["PATH"]},
    ),
    public_invocation(
        "public-source-temporary-assignments", "-c",
        r'''original=$PATH
WBASH_SOURCE_PREFIX=outer
PATH=./scripts WBASH_SOURCE_PREFIX='white space *' source from-path.sh
printf 'after:<%s>:<%s>:<%s>\n' "$?" "$WBASH_SOURCE_PREFIX" "$SOURCE_PERSISTENT"
test "$PATH" = "$original" && printf 'path-restored\n'
SOURCE_PERSISTENT=parent
PATH=./scripts . from-path.sh | cat
printf 'pipeline-parent:<%s>:<%s>\n' "$WBASH_SOURCE_PREFIX" "$SOURCE_PERSISTENT"''',
        files={"scripts/from-path.sh": (
            b"printf 'inside:<%s>:<%s>\\n' \"$PATH\" \"$WBASH_SOURCE_PREFIX\"\n"
            b"WBASH_SOURCE_PREFIX=changed\n"
            b"SOURCE_PERSISTENT=visible\n"
        )},
        exact_stderr=True,
    ),
    public_invocation(
        "public-source-readonly-assignment", "-c",
        r'''readonly WBASH_LOCKED=original
WBASH_BEFORE=first WBASH_LOCKED=changed WBASH_AFTER=last source ./prefix.sh
printf 'caller:<%s>:<%s>:<%s>:<%s>\n' "$?" "$WBASH_BEFORE" "$WBASH_LOCKED" "$WBASH_AFTER"''',
        files={"prefix.sh": (
            b"printf 'inside:<%s>:<%s>:<%s>\\n' \"$WBASH_BEFORE\" \"$WBASH_LOCKED\" \"$WBASH_AFTER\"\n"
        )},
    ),
    public_invocation(
        "public-command-default-name", "-c",
        r'printf "%s\n" "$0" "$#"',
        public_windows_arguments=("-c", r'printf "%s\n" "$0" "$#"'),
    ),
    public_invocation(
        "public-if-compound", "-c",
        """if grep -q absent input; then echo "$(touch should-not-exist)"; elif grep -q match input
then
  if grep -q absent input; then echo wrong; else echo selected; fi
else
  echo wrong
fi
echo after""",
        files={"input": b"match\n"},
        presence={"should-not-exist": False},
    ),
    public_invocation(
        "public-if-compound-redirect", "-c",
        "if printf condition | cat; then printf branch | cat; fi >output; cat output",
        presence={"output": True},
    ),
    public_invocation(
        "public-if-right-pipeline", "-c",
        "printf '' | if true; then printf ok; fi",
        exact_stderr=True,
    ),
    public_invocation(
        "public-test-builtin", "-c",
        """if test 10 -gt 2 && [ left = left ]; then printf 'numeric-string=true\\n'; fi
test -f input -a -s input && printf 'file=true\\n'
test -r input -a -w input && printf 'readwrite=true\\n'
test input -ef input && printf 'same-file=true\\n'
test input -nt missing && printf 'newer=true\\n'
test missing -ot input && printf 'older=true\\n'
test missing -o -d folder && printf 'or=true\\n'
test '(' -f input -a -s input ')' -o -e missing && printf 'group=true\\n'
test ! -e missing && printf 'negation=true\\n'
test ! -e input || printf 'three-argument-not=false\\n'
test '(' value ')' && printf 'three-argument-parens=true\\n'
test 4 -eq 5 || printf 'false-status=%s\\n' "$?"
set -- one two
while test "$#" -gt 0; do shift; done
printf 'while-status=%s\\n' "$?"
test x = x | cat
type -t test '['""",
        files={"input": b"content", "folder": None},
    ),
    public_invocation(
        "public-test-argument-count", "-c",
        "\n".join([
            "test -n; printf 'single=%s\\n' \"$?\"",
            "test ! value; printf 'not-two=%s\\n' \"$?\"",
            "test ! ''; printf 'not-empty=%s\\n' \"$?\"",
            "test --; printf 'dash=%s\\n' \"$?\"",
            "test -- value; printf 'dash-two=%s\\n' \"$?\"",
        ]),
    ),
    public_invocation("public-test-bad-arguments", "-c", "test -- value", status=2),
    public_invocation(
        "public-test-contextual-operators", "-c",
        """test -n -eq; printf '%s\\n' "$?"
test '(' ! '' ')'; printf '%s\\n' "$?"
test ! '(' value ')'; printf '%s\\n' "$?"
test '(' -n -eq ')'; printf '%s\\n' "$?"
test -n = literal -a ''; printf '%s\\n' "$?"
test x -a -z = -z; printf '%s\\n' "$?"
test -r . -a -w .; printf '%s\\n' "$?"
test ! invalid operand; printf '%s\\n' "$?"
test left middle right; printf '%s\\n' "$?"
test x -a x -a; printf '%s\\n' "$?"
test x -a x extra extra; printf '%s\\n' "$?"
test x -a '(' value -o value; printf '%s\\n' "$?"
test x -a '(' value extra ')'; printf '%s\\n' "$?"
[ value; printf '%s\\n' "$?"
test "$1" -eq 1; printf '%s\\n' "$?"
test "$2" -eq 1; printf '%s\\n' "$?"
""",
        "conditional", "\v1", "1\n",
    ),
    public_invocation(
        "public-test-operators", "-c",
        """test; printf 'zero=%s\\n' "$?"
test ''; printf 'empty=%s\\n' "$?"
test value; printf 'one=%s\\n' "$?"
test ! value; printf 'two-not=%s\\n' "$?"
test ! value = value; printf 'four-not=%s\\n' "$?"
test ! value = other; printf 'four-not-false=%s\\n' "$?"
test alpha == alpha && printf 'string-equal\\n'
test alpha != beta && printf 'string-not-equal\\n'
test alpha '<' beta && printf 'string-less\\n'
test beta '>' alpha && printf 'string-greater\\n'
test 1 -eq 1 && printf 'integer-eq\\n'
test 1 -ne 2 && printf 'integer-ne\\n'
test 2 -gt 1 && printf 'integer-gt\\n'
test 2 -ge 2 && printf 'integer-ge\\n'
test 1 -lt 2 && printf 'integer-lt\\n'
test 2 -le 2 && printf 'integer-le\\n'
test +1 -eq 1 && printf 'integer-plus\\n'
test -1 -lt 0 && printf 'integer-minus\\n'
test ' 1' -eq 1 && printf 'integer-leading-space\\n'
test '1 ' -eq 1; printf 'integer-trailing-space=%s\\n' "$?"
test -n value && printf 'nonempty\\n'
test -z '' && printf 'empty-string\\n'
test -a input && printf 'exists-a\\n'
test x -o x -a '' && printf 'and-before-or\\n'
test x -eq 1 -a; printf 'missing-and=%s\\n' "$?"
test x -eq 1 -o; printf 'missing-or=%s\\n' "$?"
test value -eq 1; printf 'invalid-integer=%s\\n' $?
test 9223372036854775808 -gt 1; printf 'integer-overflow=%s\\n' $?
""",
        files={"input": b"content"},
    ),
    public_invocation(
        "public-test-executable", "-c",
        "chmod +x executable && test -x executable && printf 'executable=true\\n'",
        files={"executable": b"", "executable.exe": b"", "executable.com": b""},
        public_windows_arguments=(
            "-c",
            "test -x executable.exe && test -x executable.com && printf 'executable=true\\n'",
        ),
    ),
    public_invocation(
        "public-loop-control-nested", "-c",
        """for outer in first second third; do
  for inner in a b; do
    printf '%s:%s\\n' "$outer" "$inner"
    if test "$outer" = first; then continue 2; fi
    break 99
    printf wrong
  done
  printf wrong
done
printf 'status:%s\\n' "$?"
type -t break continue""",
    ),
    public_invocation(
        "public-loop-control-workers", "-c",
        """for item in first second; do
  printf ignored | break
  if test "$item" = first; then break; printf wrong; fi | cat
  printf '<%s>:%s\\n' "$(continue; printf wrong)" "$item"
done
for item in "$(break; printf wrong)"; do printf '<%s>:header\\n' "$item"; done""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-loop-control-script", "control.sh",
        files={"control.sh": b"""test ''
for item in first second; do printf 'for:%s\\n' "$?"; test ''; done
set -- first second
while if test "$#" -gt 0; then shift; continue; else test ''; fi; do printf wrong; done
printf 'while:%s\\n' "$?"
for item in first second; do until continue 2; do printf wrong; done; printf wrong; done
printf 'until:%s\\n' "$?"
for item in first second; do
  for inner in only; do
    if test ''; then printf wrong; else break "$?"; fi
    printf wrong
  done
  printf '%s\\n' "$item"
  break -- 99
done
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-loop-control-range", "-c",
        """break
printf 'outside:%s\\n' "$?"
for outer in first second; do
  for inner in only; do continue 0; printf wrong; done
  printf wrong
done
printf 'range:%s\\n' "$?"
for item in only; do break -1; printf wrong; done
printf 'negative:%s\\n' "$?"
""",
    ),
    public_invocation(
        "public-loop-control-number", "-c",
        "for item in only; do break 9223372036854775808; printf wrong; done; printf wrong",
        status=128,
    ),
    public_invocation(
        "public-loop-control-arity", "-c",
        "for item in only; do continue 1 2; printf wrong; done; printf wrong",
        status=1,
    ),
    public_invocation(
        "public-break-arity", "-c",
        "for item in only; do break 1 2; printf wrong; done; printf wrong",
        status=1,
    ),
    public_invocation(
        "public-case-patterns", "-c",
        """subject='two words'
pattern='two*'
case $subject in
  ('unmatched'|$pattern) printf 'expanded\\n';;
  *) printf wrong;;
esac
case 'item7' in item[0-9]) printf 'bracket\\n'; esac
case 'two*' in "$pattern") printf 'literal\\n'
esac
case absent in esac
printf 'empty:%s\\n' "$?"
case x in x) ;; *) printf wrong;; esac
printf 'empty-arm:%s\\n' "$?"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-shopt-nocasematch", "-c",
        """shopt -q nocasematch; printf 'default:%s\\n' "$?"
shopt -s nocasematch
LC_ALL=C
case AbÉ in abé) printf wrong;; *) printf 'case:C-ascii-only\\n';; esac
case A in [a]) printf 'bracket:C-ascii\\n';; esac
LC_ALL=C.UTF-8
case AbÉ in abé) printf 'case:matched\\n';; esac
case É in [é]) printf 'bracket:utf8\\n';; esac
shopt -q nocasematch; printf 'enabled:%s\\n' "$?"
(shopt -u nocasematch; case AbÉ in abé) printf wrong;; *) printf 'subshell:disabled\\n';; esac)
case AbÉ in abé) printf 'parent:enabled\\n';; esac
case AbÉ in abé) printf 'pipeline:enabled\\n';; esac | cat
shopt -u nocasematch
shopt -q nocasematch; printf 'disabled:%s\\n' "$?"
""",
        environment={"LC_ALL": "C.UTF-8"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-shopt-nocaseglob", "-c",
        """printf 'default:%s\\n' a*.txt
shopt -s nocasematch
printf 'case-only:%s\\n' a*.txt
shopt -u nocasematch
shopt -s nocaseglob
printf 'enabled:%s\\n' a*.txt
(shopt -u nocaseglob; printf 'subshell:%s\\n' a*.txt)
printf 'parent:%s\\n' a*.txt
shopt -q nocaseglob; printf 'query:%s\\n' "$?"
shopt -p nocaseglob
""",
        files={"Alpha.txt": b""},
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-shopt-nullglob", "-c",
        """printf 'default=<%s>\\n' absent*.txt
shopt -s nullglob
printf 'null=<%s>\\n' absent*.txt
(shopt -u nullglob; printf 'subshell=<%s>\\n' absent*.txt)
printf 'parent=<%s>\\n' absent*.txt
shopt -q nullglob; printf 'query:%s\\n' "$?"
shopt -u nullglob
shopt -q nullglob; printf 'disabled:%s\\n' "$?"
""",
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-shopt-dotglob", "-c",
        """printf 'default=%s\\n' *.txt
shopt -s dotglob
printf 'enabled=%s\\n' *.txt
(shopt -u dotglob; printf 'subshell=%s\\n' *.txt)
printf 'parent=%s\\n' *.txt
shopt -q dotglob; printf 'query=%s\\n' "$?"
""",
        files={"visible.txt": b"", ".hidden.txt": b""},
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-shopt-globstar", "-c",
        """shopt -q globstar; printf 'default:%s\\n' "$?"
printf 'off=%s\\n' **/*.txt
shopt -s globstar
printf 'on=%s\\n' **/*.txt
printf 'all=%s\\n' **
printf 'dirs=%s\\n' **/
printf 'prefix=%s\\n' a/**
printf 'prefix-dirs=%s\\n' a/**/
printf 'mixed=%s\\n' [ab]/**/two.txt
printf 'adjacent=%s\\n' **/**/*.txt
printf 'separate=%s\\n' **/*/**/*.txt
printf 'slashes=%s\\n' a//**//two.txt
printf 'quoted=%s\\n' "*"*/*.txt
(shopt -u globstar; printf 'subshell=%s\\n' **/*.txt)
printf 'parent=%s\\n' **/*.txt
(shopt -s dotglob; printf 'hidden=%s\\n' **/*.txt)
shopt -p globstar
""",
        files={
            "root.txt": b"",
            "a/one.txt": b"",
            "a/deep/two.txt": b"",
            "b/other.log": b"",
            ".hidden/secret.txt": b"",
        },
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-shopt-globstar-directory-link", "-c",
        """test -d link || ln -s tree link
shopt -s globstar
printf 'all=%s\\n' **
printf 'dirs=%s\\n' **/
printf 'files=%s\\n' **/*.txt
printf 'explicit=%s\\n' link/**/*.txt
""",
        files={"tree/top.txt": b"", "tree/sub/bottom.txt": b""},
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-shopt-failglob", "-c",
        """shopt -s failglob
printf 'before\\n'
printf 'missing=<%s>\\n' absent*.txt
printf 'after:%s\\n' "$?"
""",
        environment={"LC_ALL": "C"},
    ),
    public_invocation(
        "public-shopt-expand-aliases", "-c",
        """alias greet='printf "first\\n"'
shopt -q expand_aliases; printf 'default:<%s>\\n' "$?"
shopt -q; printf 'query-all:<%s>\\n' "$?"
shopt -s expand_aliases; greet 2>/dev/null; printf 'same-input:<%s>\\n' "$?"
greet
alias greet='printf "second\\n"'; greet
source ./greet.sh | cat
shopt -u expand_aliases; greet
greet 2>/dev/null; printf 'disabled:<%s>\\n' "$?"
""",
        files={"greet.sh": b"greet 2>/dev/null\n"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-here-document-quoted-delimiter", "-c",
        """value=expanded
cat <<'END'
$value

END
printf 'after\\n'
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-here-document-expansion-and-tabs", "-c",
        """value='one two'
cat <<END
$value $(printf expanded) *
END
cat <<-STOP
\tfirst
\t second
\tSTOP
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-here-string-expansion-and-newline", "-c",
        """value='two words *.txt'
cat <<< $value
cat <<< "$value $(printf command)"
cat <<< ""
printf 'pipeline:<%s>\\n' "$(printf ignored | cat <<< 'right side')"
printf 'status:%s\\n' "$?"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-array-invalid-assignment-preserves-value", "-c",
        """values=(retained)
values[-2]=discarded
status=$?
printf 'value:<%s>\\n' "${values[0]}"
printf 'status:%s\\n' "$status"
""",
    ),
    public_invocation(
        "public-command-not-found-script", "missing-script",
        files={"missing-script": b"unavailable-command\n"},
        status=127,
        exact_stderr=True,
    ),
    public_invocation(
        "public-command-assignment-prefixes", "-c",
        """shopt -s expand_aliases
alias say='printf "%s\\n" '
first=one second='two words' say expanded
printf 'assignments:%s:%s\\n' "$first" "$second"
current=before
current=temporary printf 'expansion-before-assignment:<%s>\\n' "$current"
printf 'restored:<%s>\\n' "$current"
WBASH_ALIAS_PREFIX=visible printenv WBASH_ALIAS_PREFIX
printf 'restored-env:<%s>\\n' "$WBASH_ALIAS_PREFIX"
""",
        public_windows_arguments=(
            "-c",
            """shopt -s expand_aliases
alias say='printf "%s\\n" '
first=one second='two words' say expanded
printf 'assignments:%s:%s\\n' "$first" "$second"
current=before
current=temporary printf 'expansion-before-assignment:<%s>\\n' "$current"
printf 'restored:<%s>\\n' "$current"
WBASH_ALIAS_PREFIX=visible cmd.exe /d /c "echo %WBASH_ALIAS_PREFIX%" | tr -d '\\r'
printf 'restored-env:<%s>\\n' "$WBASH_ALIAS_PREFIX"
""",
        ),
    ),
    public_invocation(
        "public-shopt-extglob", "-c",
        """shopt -s extglob
case abc in @(abc|def)) printf 'exact\\n';; esac
case ababab in +(ab)) printf 'one-or-more\\n';; esac
case abab in *(ab)) printf 'zero-or-more\\n';; esac
case ab in ?(ab)) printf 'zero-or-one\\n';; esac
case gamma in !(alpha|beta)) printf 'negative\\n';; esac
case foo in @(@(foo|bar)|baz)) printf 'nested\\n';; esac
case bar in @(foo|bar)) printf 'pipeline\\n';; esac | cat
printf 'substitution:%s\\n' "$(case foo in @(foo|bar)) printf matched;; esac)"
printf 'paths:%s\\n' @(alpha|beta|delta).txt
printf 'mixed:%s\\n' @(*.txt|*.md)
shopt -q extglob; printf 'enabled:%s\\n' "$?"
shopt -u extglob
shopt -q extglob; printf 'disabled:%s\\n' "$?"
""",
        files={
            "alpha.txt": b"",
            "beta.txt": b"",
            "gamma.md": b"",
            "delta.txt": b"",
        },
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-shopt-extglob-disabled", "-c",
        "case foo in @(foo|bar)) printf matched;; esac",
        status=1,
        reference_status=1,
    ),
    public_invocation(
        "public-pattern-character-locale", "-c",
        """LANG=C; LC_CTYPE=C.UTF-8
case é in ?) printf 'one\\n';; ??) printf 'two\\n';; esac
printf 'glob:%s\\n' ??.txt
LC_ALL=
case é in [[:alpha:]]) printf 'alpha\\n';; esac
case ٣ in [[:digit:]]) printf 'digit\\n';; [[:alpha:]]) printf 'non-ascii-alpha\\n';; esac
case ² in [[:alnum:]]) printf 'alnum\\n';; [[:punct:]]) printf 'punct\\n';; esac
case ' ' in [[:space:]]) printf 'space\\n';; [[:punct:]]) printf 'no-break\\n';; esac
case Aé in [[:ascii:]]*) printf 'ascii-prefix\\n';; esac
case '́' in [[:combining:]]) printf 'combining\\n';; esac
case é in [[=é=]]) printf 'equivalent\\n';; esac
case é in [[.é.]]) printf 'symbol\\n';; esac
case é in [à-ê]) printf 'range\\n';; esac
printf 'glob:%s\\n' [[:alpha:]].txt
(case 中 in [[:alpha:]]) printf 'worker-alpha\\n';; esac)
LC_CTYPE=C
case é in ?) printf 'one\\n';; ??) printf 'two\\n';; esac
unset LC_CTYPE
LANG=C.UTF-8
case é in [[:alpha:]]) printf 'lang-alpha\\n';; esac | cat
""",
        files={"é.txt": b""},
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-case-bracket-expressions", "-c",
        """case 7 in [[:digit:]]) printf 'digit\\n';; esac
case é in [[:alpha:]]) printf wrong;; *) printf 'alpha-miss\\n';; esac
case z in [[:unknown:]]|[![:digit:]]) printf 'negated\\n';; esac
case a in [[=a=]]) printf 'equivalent\\n';; esac
case a in [[.a.]]) printf 'collating\\n';; esac
case . in [[.period.]]) printf 'named-symbol\\n';; esac
case b in [[.a.]-[.c.]]) printf 'symbol-range\\n';; esac
case z in [z[:unknown:]]) printf 'match-before-invalid\\n';; esac
case z in [[:unknown:]z]|[![:unknown:]]) printf wrong;; esac
case 7 in [[":"digit:]]|[[:"digit":]]) printf wrong;; esac
class=digit
case 7 in [[:$class:]]) printf 'expanded\\n';; esac
case 7 in [[:"$class":]]) printf wrong;; esac
""",
        environment={"LC_ALL": "C"},
        exact_stderr=True,
    ),
    public_invocation(
        "public-arithmetic-expansion", "-c",
        """count=2
expression='1+2'
printf '<%s>\\n' "$((count++))" "$count" "$((++count + 2**3**2))" "$count"
printf '<%s>\\n' "$((expression * 3))" "$(($expression * 3))" "$(( ${1} + $(printf 5) ))" "$(( "1 + 2" * 3 ))"
printf '<%s>\\n' "$((0 && 1/0))" "$((1 ? 64#_ : (count=99)))" "$count" "$((0x7fffffffffffffff+1))"
x=0 y=1
case 1 in
  $((y=0))) printf wrong;;
  $((x=1))) ;&
  $((x=2))) printf '%s.%s\\n' "$x" "$y";;
esac
printf '%s\\n' "$((count=71))" | cat
printf 'isolated:%s\\n' "$count"
""",
        "arithmetic", "6",
        exact_stderr=True,
    ),
    public_invocation(
        "public-arithmetic-command", "-c",
        """count=0
(( count = 2 + (3 * 4) ))
printf 'set:%s:%s\\n' "$count" "$?"
(( count++ ))
printf 'increment:%s:%s\\n' "$count" "$?"
(( count = 0 ))
printf 'zero:%s:%s\\n' "$count" "$?"
if (( count == 0 )); then printf 'if\\n'; fi
(( count = count + 6 )) && printf 'and:%s\\n' "$count"
! (( count != 0 )) || printf 'inverted:%s\\n' "$count"
(( count = ${1} + $(printf 2) ))
printf 'expanded:%s\\n' "$count"
(( count = 90 )) | cat
printf 'isolated:%s\\n' "$count"
""",
        "arithmetic", "5",
        exact_stderr=True,
    ),
    public_invocation(
        "public-arithmetic-for", "-c",
        """sum=0
for (( index = 0; index < 5; index++ )); do
  if (( index == 2 )); then continue; fi
  (( sum += index ))
  printf '%s ' "$index"
done
printf 'sum:%s index:%s status:%s\\n' "$sum" "$index" "$?"
for ((; "index < 7"; )); do ((index++)); done
for (( index = 0; index < 8; index++ )); do
  if ((index == 4)); then break; fi
done
printf 'break:%s\\n' "$index"
for ((index = 0; index < 2; index++)) do printf '%s' "$index"; done
printf '\\n'
index=0
for ((; ;)) do ((index++)); if ((index == 2)); then break; fi; done
printf 'empty-condition:%s\\n' "$index"
index=88
for ((index = 0; index < 3; index++)); do printf '%s' "$index"; done | cat
printf '\\npipeline-isolation:%s\\n' "$index"
for ((outer = 0; outer < 3; outer++)); do
  for ((inner = 0; inner < 3; inner++)); do
    printf '%s:%s ' "$outer" "$inner"
    if ((inner == 1)); then continue 2; fi
  done
done
printf '\\nnested:%s:%s\\n' "$outer" "$inner"
for ((outer = 0; outer < 3; outer++)); do
  for ((inner = 0; inner < 3; inner++)); do break 2; done
done
printf 'nested-break:%s:%s:%s\\n' "$outer" "$inner" "$?"
for ((index = 0; index < 2; index++)); do false; done
printf 'last-status:%s\\n' "$?"
for ((index = 0; index < 0; index++)); do false; done
printf 'zero-status:%s\\n' "$?"
""",
        exact_stderr=True,
    ),
    public_invocation(
        "public-syntax-error-after-completed-command", "-c",
        "touch marker; for ((index = 0; index < 3)); do printf wrong; done",
        presence={"marker": True},
    ),
    public_invocation(
        "public-array-syntax-error-recovery", "./array-error.sh",
        files={"array-error.sh": b"""set +o posix
set +a
printf 'before\\n'
test=(first & second)
printf 'syntax-status:%s\\n' "$?"
printf 'after\\n'
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-arithmetic-for-script", "./arithmetic-for.sh",
        files={"arithmetic-for.sh": b"""sum=0
for ((index=0; index<4; index++)); do ((sum+=index)); done
printf 'script:%s:%s\\n' "$sum" "$index"
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-arithmetic-command-error", "-c",
        r"""(( 1/0 )); printf 'after:%s\n' "$?"
printf x | (( 1/0 )); printf 'pipeline:%s\n' "$?"
""",
    ),
    public_invocation(
        "public-arithmetic-error", "-c",
        "printf before; case 0 in $((1/0))) printf wrong;; esac; printf wrong",
        status=1,
    ),
    public_invocation(
        "public-case-terminators", "case.sh", "x",
        files={"case.sh": b"""case "$1" in
  x) printf 'first\\n' ;&
  $(printf skipped >&2)) printf 'fallthrough\\n' ;;&
  miss) printf wrong;;
  x) case y in y) printf 'nested\\n';; esac;;
  *) printf wrong;;
esac
case x in x) test '';;& miss) printf wrong;; esac
printf 'last:%s\\n' "$?"
"""},
        exact_stderr=True,
    ),
    public_invocation(
        "public-case-pipelines", "-c",
        """printf input | case x in (x) cat;; esac > redirected
case x in x) cat redirected;; esac | cat
printf '<%s>\\n' "$(case x in x) printf substitution;; esac)"
for item in skip keep stop wrong; do
  case $item in skip) continue;; stop) break;; esac
  printf '%s\\n' "$item"
done
""",
        presence={"redirected": True},
        exact_stderr=True,
    ),
    public_invocation(
        "public-case-syntax", "-c",
        "touch marker; case x x) printf wrong;; esac",
        presence={"marker": False},
        status=1,
    ),
    public_invocation(
        "public-case-syntax-reserved-pattern", "-c",
        "touch marker; case esac in (esac) printf wrong;; esac",
        presence={"marker": False},
        status=1,
    ),
    public_invocation(
        "public-for-loop", "-c",
        """for outer in A B; do
  for inner; do
    printf '<%s:%s>\\n' "$outer" "$inner"
  done
done""",
        "script", "one", "two words",
    ),
    public_invocation(
        "public-for-pipeline-redirect", "-c",
        "for item in alpha beta; do printf '<%s>' \"$item\"; done | cat >output; cat output",
        presence={"output": True},
    ),
    public_invocation(
        "public-for-final-value", "-c",
        "for item in alpha beta; do printf '<%s>' \"$item\"; done; printf '<%s>' \"$item\"",
    ),
    public_invocation(
        "public-for-empty-list", "-c",
        "for item in; do printf bad; done; printf '<%s>' \"$?\"",
    ),
    public_invocation(
        "public-for-expanded-words", "-c",
        "item='left::right'; IFS=:; for value in $item; do printf '<%s>\\n' \"$value\"; done; IFS=' '; pattern='*.txt'; for value in $pattern; do printf '[%s]\\n' \"$value\"; done",
        files={"a.txt": b"", "b.txt": b""},
    ),
    public_invocation(
        "public-for-missing-do", "-c",
        "touch marker; for item in alpha; printf bad; done",
        presence={"marker": False},
        status=1,
    ),
    public_invocation(
        "public-for-reserved-words", "-c",
        "for if in if for done do; do printf '<%s>' \"$if\"; done",
    ),
    public_invocation(
        "public-for-incomplete", "-c",
        "touch marker; for item in alpha; do printf bad",
        presence={"marker": False},
        status=1,
    ),
    public_invocation(
        "public-while-until-loops", "-c",
        """set -- one two; while shift; do printf '<%s>\\n' "$#"; done
printf 'while=<%s>\\n' "$?"
set --
until shift; do set -- x; printf '[%s]\\n' "$#"; done
printf 'until=<%s>\\n' "$?"
set -- x
until shift; do printf bad; done
printf 'until-empty=<%s>\\n' "$?"
set --
until shift; do set -- x; shift 2; done
printf 'until-failure=<%s>\\n' "$?"
set -- x
while shift; do shift 2; done
printf 'while-failure=<%s>\\n' "$?"
set --
while shift; do printf bad; done
printf 'empty=<%s>\\n' $?""",
    ),
    public_invocation(
        "public-mixed-nested-loops", "-c",
        """set -- outer; while shift; do
  for inner in alpha beta; do
    printf '<%s:%s>\\n' "$#" "$inner"
  done
done
for outer in x; do
  set -- inner
  while shift; do printf '[%s:%s]\\n' "$outer" "$#"; done
done""",
    ),
    public_invocation(
        "public-while-nested-condition", "-c",
        "set -- x; while while shift; do set --; done; do printf nested; exit 7; done; echo wrong",
        status=7,
    ),
    public_invocation(
        "public-while-empty-body", "-c",
        "while shift; do\ndone",
        status=1,
    ),
    public_invocation(
        "public-while-empty-body-file", "empty.sh",
        files={"empty.sh": b"while shift; do\ndone\n"},
        status=2,
    ),
    public_invocation(
        "public-while-pipeline-redirect", "-c",
        "set -- one two; while shift; do printf '<%s>' \"$#\"; done | cat >output; cat output; set --; until shift; do set -- x; printf '[%s]' \"$#\"; done | cat >until-output; cat until-output; set --; until shift; do set -- x; printf '{%s}' \"$#\"; done >redirected; cat redirected",
        presence={"output": True, "until-output": True, "redirected": True},
    ),
    public_invocation(
        "public-readonly-and-unset", "./variables.sh",
        files={"variables.sh": rb"""local_value='two words'
readonly locked=$local_value
readonly deferred
deferred=1; printf wrong
printf 'deferred:<%s>:%s\n' "$deferred" "$?"
unset locked; printf 'locked:<%s>:%s\n' "$locked" "$?"
export locked=no; printf 'export:<%s>:%s\n' "$locked" "$?"
printf '<%s>\n' "$locked" "$(unset locked; printf '%s:%s' "$locked" "$?")"
unset local_value WBASH_CASE_EXPORTED
printf 'unset:<%s><%s>\n' "$local_value" "$WBASH_CASE_EXPORTED"
unset isolated | cat
printf 'isolated:<%s>\n' "$isolated"
"""},
        environment={"WBASH_CASE_EXPORTED": "present", "isolated": "parent"},
    ),
    public_invocation(
        "public-arithmetic-script-recovery", "./recover.sh",
        files={"recover.sh": rb"""printf 'before\n'; printf '%s' "$((1/0))"; printf wrong
printf 'after:%s\n' "$?"
printf '%s' "$((1/0))" ||
    printf wrong;
printf 'after-or:%s\n' "$?"
if test yes; then
    printf '%s' "$((1/0))"
    printf wrong
fi; printf wrong
printf 'after-if:%s\n' "$?"
case 0 in
    $((1/0))) printf wrong;;
esac; printf wrong
printf 'after-case:%s\n' "$?"
echo "$((1/0))" | cat; echo "left:$?"
printf x | echo "$((1/0))" || echo "right:$?"
"""},
    ),
    public_invocation(
        "public-arithmetic-command-recovery", "-c",
        r"""echo "$((1/0))"; echo wrong
echo "arithmetic:$?"
readonly count=1; count=2; echo wrong
echo "assignment:$?"
""",
    ),
    public_invocation(
        "public-arithmetic-script-error-at-eof", "./recover.sh",
        files={"recover.sh": b'echo "$((1/0))"; echo wrong\n'},
        status=1,
    ),
    public_invocation(
        "public-loop-script-file", "loop.sh",
        files={
            "loop.sh": b"""set -- one two; while shift; do printf '<%s>\\n' "$#"; done
set --
until shift; do set -- x; printf '[%s]\\n' "$#"; done
exit 17
"""
        },
        status=17,
    ),
    public_invocation(
        "public-while-missing-do", "-c",
        "touch marker; while shift; printf bad; done",
        presence={"marker": False},
        status=1,
    ),
    public_invocation(
        "public-while-incomplete", "-c",
        "touch marker; while shift; do printf bad",
        presence={"marker": False},
        status=1,
    ),
    Case(
        "public-stdin-script",
        r"""printf '%s\n' 'printf "<%s>\\n" "$0" "$#" "$1" "$2"' 'exit 23' | bash -s 'two words' ''""",
        status=23,
        public_arguments=("-s", "two words", ""),
        public_stdin=b"""printf '<%s>\\n' "$0" "$#" "$1" "$2"\nexit 23\n""",
    ),
    public_invocation(
        "public-positional-mutation", "-c",
        r"""printf '<%s>\n' "$0" "$#" "$1" "$2"; set -- "新 值" ""; printf '<%s>\n' "$0" "$#" "$1" "$2"; shift; printf '<%s>\n' "$#" "$1"; shift 0; printf '<%s>\n' "$#"; shift 2""",
        "invoker", "first", "second", status=1,
    ),
    public_invocation(
        "public-quoted-at-and-star", "-c",
        r"""printf '{%s}' "$@"; echo; printf '{%s}' pre"$@"post; echo; printf '<%s>' "$*"; echo; IFS=:; printf '<%s>' "$*"; echo; IFS=; printf '<%s>' "$*"; echo; set -- ""; printf '<%s>' "$@"; echo; set --; printf '[%s]' "$@"; echo; printf '<%s>\n' before"$@"after""",
        "invoker", "alpha", "", "雪 花",
    ),
    public_invocation(
        "public-unquoted-at", "-c", r"""printf '<%s>\n' $@""",
        "invoker", "first two", "", "*.txt",
        files={"a.txt": b"", "b.txt": b""},
    ),
    public_invocation(
        "public-unquoted-ifs", "-c",
        r"""IFS=:; printf "<%s>\n" $@; printf "[%s]\n" $*; IFS=; printf "{%s}\n" $@""",
        "invoker", "left:right", "", "last word",
    ),
    public_invocation("public-script-arguments", "示例 script.sh", "雪 花", "",
                      files={"示例 script.sh": b"""value="$1"\nprintf '<%s>\\n' "$0" "$#" "$value" "$2"\n"""}),
    public_invocation("public-script-incomplete", "invalid.sh",
                      files={"invalid.sh": b"echo |\n"}, status=2),
    public_invocation("public-script-missing", "missing.sh", status=127),
    public_invocation("public-script-directory", "folder", files={"folder": None}, status=126),
    Case("conditionals", "echo first || echo skipped && echo second; grep absent input || echo fallback; cat input | grep keep && exit; echo skipped", {"input": b"keep\n"}),
    Case("egrep", "egrep -n '^(ok|skip)$' input", {"input": b"skip\nok\nother\n"}),
    Case("fgrep", "fgrep -in 'ok.*' input", {"input": b"OK.*\nok,2\n"}),
    Case("tac", "cat data | tac; tac -s : colon", {"data": b"one\r\ntwo\nthree", "colon": b"a:b:c:"}),
    Case("nl", "nl -ba -w 3 input", {"input": b"alpha\n\nbeta\n"}),
    Case("paste", "paste -d , left right", {"left": b"a\nb\n", "right": b"1\n2\n3\n"}),
    Case("join", "join -t , left right", {"left": b"a,1\nb,2\n", "right": b"a,A\nb,B\n"}),
    Case("comm", "comm -23 left right", {"left": b"a\nb\n", "right": b"b\nc\n"}),
    Case("split", "split -l 2 input part; cat partaa partab", {"input": b"a\nb\nc\n"}, {"partaa": True, "partab": True}),
    Case("csplit", "csplit input 2; cat xx00 xx01", {"input": b"a\nb\nc\n"}, {"xx00": True, "xx01": True}),
    Case("basename", "basename 'child folder/file.txt' .txt",
         windows=r"""basename "child folder\file.txt" .txt"""),
    Case("dirname", "dirname 'child folder/file.txt'",
         windows=r"""dirname "child folder\file.txt" """),
    Case("readlink", "readlink -f input", {"input": b""}),
    Case("realpath", "realpath input", {"input": b""}),
    Case("mktemp", "mktemp -d work.XXXXXX >name; cat name", presence={"name": True}),
    Case("base32", "base32 input | base32 -d", {"input": b"a\0\xffb"}),
    Case("base64", "base64 input | base64 -d", {"input": b"a\0\xffb"}),
    Case("checksums", "md5sum input && sha1sum input && sha224sum input && sha256sum input && sha384sum input && sha512sum input && cksum input && sum input && sum -s input && sum -r input input", {"input": b"abc\n"}),
    Case("od", "od -An -tx1 input", {"input": b"abc\0\xff"}),
    Case("expand", "expand -t 4 input; unexpand -a -t 4 spaces", {"input": b"a\tb\n", "spaces": b"a   b\n"}),
    Case("fold", "fold -w 3 input", {"input": b"abcdef\n"}),
    Case("fmt", "fmt -w 8 input", {"input": b"one two three four\n"}),
    Case("pr", "pr -t input", {"input": b"one\ntwo\n"}),
    Case("shuf", "shuf -e only"),
    Case("truncate", "truncate -s 2 input && cat input", {"input": b"abcd"}),
    Case("dd", "dd if=input of=output bs=2 count=1 status=none && cat output",
         {"input": b"a\0cd"}, {"output": True}),
    Case("rev", 'cat "测试 file" | rev; rev more',
         {"测试 file": b"abc\r\n\nlast", "more": b"one\ntwo\n"}),
    Case("cmp", 'cmp "a b" other', {"a b": b"a\nb\0z", "other": b"a\nb\0q"}, status=1),
    Case("cmp-stdin", r"printf 'abc\0z' | cmp --ignore-initial=2:1 -n2 file",
         {"file": b"xxbc\0q"}),
    Case("cmp-bytes", "cmp -l -b left right", {"left": b"\0\nab", "right": b"\xff\rbq"},
         status=1),
    Case("cmp-prefix", "cmp left right", {"left": b"a\n", "right": b"a\nb"},
         status=1, exact_stderr=True),
    Case("cmp-quiet", "cmp -s absent other", status=2, exact_stderr=True),
    Case("gzip-stream", "gzip -nc input | gzip -dc", {"input": b"binary\0\xff\r\n"}),
    Case("gzip-files", 'gzip -nk "测试 log" && gzip -t "测试 log.gz" && cat "测试 log" && gunzip -c "测试 log.gz"',
         {"测试 log": b"binary\0\xff\r\n"}, {"测试 log": True, "测试 log.gz": True}),
    Case("gunzip-file", "gunzip data.gz && cat data", {"data.gz": gzip.compress(b"one\n", mtime=0)},
         {"data.gz": False, "data": True}),
    Case("gunzip-corrupt", "gunzip data.gz", {"data.gz": gzip.compress(b"one\n", mtime=0)[:-4]},
         {"data.gz": True, "data": False}, status=1),
    Case("zcat", "zcat data.gz", {"data.gz": gzip.compress(b"one\n", mtime=0) + gzip.compress(b"two\r\n", mtime=0)}),
    Case("zgrep", "zgrep -in '^ok' a.gz b.gz", {
         "a.gz": gzip.compress(b"first\nOK here\n", mtime=0),
         "b.gz": gzip.compress(b"ok there\nskip\n", mtime=0)}),
    Case("zgrep-pattern-file", "zgrep -wn -f - input.gz <patterns",
         {"patterns": b"warn\n", "input.gz": gzip.compress(b"xwarn\nwarn here\n", mtime=0)}),
    Case("zgrep-context-limit", "zgrep -nm1 -A1 hit a.gz b.gz",
         {"a.gz": gzip.compress(b"first\nhit 1\nlater\n", mtime=0),
          "b.gz": gzip.compress(b"hit 2\nnext\nhit 3\n", mtime=0)}),
    Case("zgrep-context-groups", "zgrep -Hn -C0 hit input.gz",
         {"input.gz": gzip.compress(b"hit 1\nskip\nhit 2\n", mtime=0)}),
    Case("zgrep-only-matching", "zgrep -obn hit a.gz b.gz",
         {"a.gz": gzip.compress(b"hit hit\n", mtime=0),
          "b.gz": gzip.compress(b"skip\n  hit\n", mtime=0)}),
    Case("zgrep-only-matching-binary", "zgrep -oH 'hit$' input.gz",
         {"input.gz": gzip.compress(b"hit\x00skip\n", mtime=0)}),
    Case("tar-files", 'tar cf sample.tar "data dir" && tar -tf sample.tar && tar -xf sample.tar -C out && cat "out/data dir/测试.bin"',
         {"data dir/测试.bin": b"\x00\xff\r\n", "out": None},
         {"sample.tar": True, "out/data dir/测试.bin": True}),
    Case("tar-gzip", 'tar -czf data.tar.gz -C tree "with space" && tar -tf data.tar.gz && tar -xf data.tar.gz -C out "with space" && cat "out/with space"',
         {"tree/with space": b"hi\r\n", "out": None}, {"data.tar.gz": True, "out/with space": True}),
    Case("tar-pipe", "tar -cf - first second | tar -tf - second",
         {"first": b"one\n", "second": b"two\n"}),
    Case("tar-root", "tar -cf archive.tar .; tar -tf archive.tar",
         {"one": b"data"}, {"archive.tar": True}),
    Case("tar-traversal", "tar -xf attack.tar", {"attack.tar": tar_fixture("out/../escaped", b"hidden")},
         {"escaped": False}, status=2),
    Case("rename", 'rename -v .old .new "测试 file.old.old" && cat "测试 file.new.old"',
         {"测试 file.old.old": b"contents\r\n"}, {"测试 file.old.old": False, "测试 file.new.old": True}),
    Case("rename-dry-run", "rename -vn old new oldfile", {"oldfile": b"original"},
         {"oldfile": True, "newfile": False}),
    Case("rename-collision", "rename -o old new oldfile", {"oldfile": b"one", "newfile": b"two"},
         {"oldfile": True, "newfile": True}, status=4),
    Case("rename-partial", "rename old new old-present old-missing", {"old-present": b"contents"},
         {"old-present": False, "new-present": True}, status=2),
    Case("which", "which diff"),
    Case("which-missing", "which wbash-missing-test-executable", status=1),
    Case("dos2unix-in-place", 'dos2unix "测试 input" && cat "测试 input"',
         {"测试 input": b"a\r\nb\nc\r\r\nlast\r"}, exact_stderr=True),
    Case("dos2unix-new", 'dos2unix -n "old file" "new file" && cat "old file" "new file"',
         {"old file": b"\xef\xbb\xbfa\r\nb\r"}, {"new file": True}, exact_stderr=True),
    Case("dos2unix-binary", "dos2unix input && cat input",
         {"input": b"a\r\nb\0c\r\n"}, exact_stderr=True),
    Case("dos2unix-binary-stdin", "dos2unix < input",
         {"input": b"a\r\nb\0c\r\n"}, status=1, exact_stderr=True),
    Case("dos2unix-binary-new", "dos2unix -n input output",
         {"input": b"a\r\nb\x1bc\r\n"}, {"output": False}, exact_stderr=True),
    Case("dos2unix-force", "dos2unix -f < input", {"input": b"abc\0\r\ndef"}),
    Case("dos2unix-utf16", "dos2unix -u -b < input",
         {"input": b"\xff\xfe" + "a\r\n中".encode("utf-16le")}),
    Case("dos2unix-utf16-utf8", "dos2unix < input",
         {"input": b"\xfe\xff" + "a\r\nb".encode("utf-16be")}),
    Case("unix2dos-mixed", "unix2dos < input", {"input": b"\xef\xbb\xbfa\r\nb\nc\r\r\nlast\r"}),
    Case("unix2dos-new", "unix2dos -n input out && cat input out",
         {"input": b"a\nb"}, {"out": True}, exact_stderr=True),
    Case("iconv-utf16", "iconv -f UTF-8 -t UTF-16 input", {"input": "é\r\n🙂".encode()}),
    Case("iconv-bom", "iconv -f UTF-16 -t UTF-8 input", {"input": b"\xfe\xff\0a\0b"}),
    Case("iconv-bomless-utf16", "iconv -f UTF-16 -t UTF-8 input", {"input": b"a\0b\0"}),
    Case("iconv-big5", "iconv -f UTF-8 -t BIG5 input", {"input": "你好".encode()}),
    Case("iconv-latin1", "iconv --from-code=ISO-8859-1 -tUTF-8 < input", {"input": b"\x80\xe9"}),
    Case("iconv-invalid", "iconv -f UTF-8 -t UTF-16LE input", {"input": b"ab\xffz"},
         status=1, exact_stderr=True),
    Case("iconv-invalid-block", "iconv -f UTF-8 -t UTF-8 input",
         {"input": b"x" * 8191 + b"\xe2z"}, status=1, exact_stderr=True),
    Case("iconv-ignore", "iconv -c -f UTF-8 -t UTF-16LE input", {"input": b"ab\xffz"}, exact_stderr=True),
    Case("iconv-ignore-encode", "iconv -c -f UTF-8 -t CP1252 input", {"input": "a中éz".encode()}),
    Case("iconv-ignore-suffix", "iconv -f UTF-8 -t ASCII//IGNORE input",
         {"input": "abéz".encode()}, status=1, exact_stderr=True),
    Case("iconv-incomplete", "iconv -c -f UTF-8 -t UTF-8 input", {"input": b"ab\xe2\x98"},
         status=1, exact_stderr=True),
    Case("iconv-out", 'iconv -f UTF-16BE -t UTF-8 -o "输出 file" input && cat "输出 file"',
         {"input": "file é\r\n".encode("utf-16be")}, {"输出 file": True}),
    Case("tree", "tree root", TREE_FILES),
    Case("tree-utf8", "tree --charset=UTF-8 root", TREE_FILES),
    Case("tree-full", "tree -a -f -i -n -L 1 root", TREE_FILES),
    Case("tree-dir", "tree -d --dirsfirst root", TREE_FILES),
    Case("tree-filter", "tree -P 'c*' -I z root", TREE_FILES),
    Case("tree-sizes", "tree -is --noreport root/a", TREE_FILES),
    Case("tree-multiple", "tree --noreport root/a root/z", TREE_FILES),
    Case("tree-missing", "tree missing root/b", TREE_FILES),
    Case("tree-invalid-level", "tree -L 0 root", TREE_FILES, status=1, exact_stderr=True),
]


def rpm_entries(file):
    data = file.read_bytes()
    assert data[:4] == b"\xed\xab\xee\xdb", file
    offset = 96
    for signature in (True, False):
        assert data[offset:offset + 4] == b"\x8e\xad\xe8\x01", file
        records, size = struct.unpack_from(">II", data, offset + 8)
        offset += 16 + 16 * records + size
        if signature:
            offset = (offset + 7) & ~7
    archive = lzma.decompress(data[offset:])
    offset = 0
    entries = {}
    links = {}
    while offset < len(archive):
        assert archive[offset:offset + 6] == b"070701", file
        fields = [int(archive[index:index + 8], 16) for index in range(offset + 6, offset + 110, 8)]
        inode, mode, _, _, link_count, _, length, _, _, _, _, name_length, _ = fields
        offset += 110
        name = archive[offset:offset + name_length - 1].decode().removeprefix("./")
        if name == "TRAILER!!!":
            break
        offset = (offset + name_length + 3) & ~3
        payload = archive[offset:offset + length]
        offset = (offset + length + 3) & ~3
        if stat.S_ISREG(mode) and link_count > 1:
            group = links.setdefault(inode, [])
            group.append((name, mode, payload))
        else:
            entries[name] = (mode, payload, 0, 0)
    for items in links.values():
        contents = next((value for _, _, value in items if value), b"")
        for name, mode, _ in items:
            entries[name] = (mode, contents, 0, 0)
    return entries


def write_cpio(file, entries):
    with gzip.open(file, "wb", compresslevel=4) as output:
        sorted_entries = sorted(entries.items(), key=lambda item: (not stat.S_ISDIR(item[1][0]), item[0]))
        sorted_entries.append(("TRAILER!!!", (0, b"", 0, 0)))
        for inode, (name, (mode, contents, major, minor)) in enumerate(sorted_entries, 1):
            name = name.encode() + b"\0"
            fields = (inode, mode, 0, 0, 1, 0, len(contents), 0, 0, major, minor, len(name), 0)
            output.write(b"070701" + "".join(f"{value:08x}" for value in fields).encode())
            output.write(name + b"\0" * (-(110 + len(name)) % 4))
            output.write(contents + b"\0" * (-len(contents) % 4))


def create_guest(rpm_dir, output):
    packages = [f"{name}-{version}.x86_64" for name, version in VERSIONS.items()] + [RELEASE, ED_RPM]
    ext4 = any(case.ext4 for case in CASES)
    if ext4:
        packages.extend(EXT4_RPMS)
    for package in packages:
        if not (rpm_dir / f"{package}.rpm").is_file():
            raise FileNotFoundError(package)
    entries = {}
    inputs = {}
    for package in sorted(rpm_dir.glob("*.rpm")):
        inputs[package.name] = hashlib.file_digest(package.open("rb"), "sha256").hexdigest()
        payload = rpm_entries(package)
        if package.name.startswith("kernel-core"):
            kernel = next(data for name, (_, data, _, _) in payload.items()
                          if name.rsplit("/", 1)[-1] == "vmlinuz" and data.startswith(b"MZ"))
            (output / "vmlinuz").write_bytes(kernel)
            if ext4:
                modules = {Path(name).name: item for name, item in payload.items() if name.endswith(".ko.xz")}
                for module in EXT4_MODULES:
                    entries[f"tmp/{module}.ko.xz"] = modules[f"{module}.ko.xz"]
        else:
            entries.update(payload)
            entries[f"packages/{package.name}"] = (stat.S_IFREG | 0o644, package.read_bytes(), 0, 0)
    if any(case.name == "upstream-run-braces" for case in CASES):
        entries["usr/bin/zecho"] = (
            stat.S_IFREG | 0o755,
            b'#!/usr/bin/bash\nprintf \'%s\\n\' "$*"\n',
            0,
            0,
        )
    (output / "rpm-sha256.json").write_text(json.dumps(inputs, indent=2), encoding="utf-8")
    for name in ("dev", "packages", "proc", "work", "tmp"):
        entries[name] = (stat.S_IFDIR | 0o755, b"", 0, 0)
    entries["dev/fd"] = (stat.S_IFLNK | 0o777, b"/proc/self/fd", 0, 0)
    entries["etc/mtab"] = (stat.S_IFREG | 0o644, b"rootfs / rootfs rw 0 0\n", 0, 0)
    for name, minor in [("console", 1), ("null", 3)]:
        entries[f"dev/{name}"] = (stat.S_IFCHR | 0o666, b"", 5 if name == "console" else 1, minor)
    for name, descriptor_number in (("stdin", 0), ("stdout", 1), ("stderr", 2)):
        entries[f"dev/{name}"] = (stat.S_IFLNK | 0o777, f"/proc/self/fd/{descriptor_number}".encode(), 0, 0)
    guest = [
        "#!/usr/bin/bash",
        "export PATH=/usr/bin:/bin LC_ALL=C HOME=/root",
        "mount -t proc proc /proc || exit 1",
        "echo P0-ID-START",
        "cat /etc/centos-release; uname -m; bash --version",
        "rpm --initdb",
        "rpm --import /etc/pki/rpm-gpg/RPM-GPG-KEY-centosofficial",
        "rpm -K /packages/*.rpm || exit 1",
        "rpm -i --justdb --nodeps --noscripts --notriggers /packages/*.rpm || exit 1",
        "rpm -q " + " ".join(VERSIONS),
        "rpm -qf /usr/bin/awk /usr/bin/grep /usr/bin/sed /usr/bin/find /usr/bin/xargs /usr/bin/diff",
        "echo P0-ID-END",
        ": >/tmp/results",
    ]
    if ext4:
        guest.extend([
            "mkdir /mnt/ref-ext4",
            *(f"xz -dc /tmp/{module}.ko.xz >/tmp/{module}.ko && /usr/sbin/insmod /tmp/{module}.ko || exit 1"
              for module in EXT4_MODULES),
            "mknod /dev/loop0 b 7 0",
            "truncate -s 32M /tmp/ref-ext4.img",
            "/usr/sbin/mke2fs -q -F -t ext4 /tmp/ref-ext4.img || exit 1",
            "/usr/bin/mount -t ext4 -o loop=/dev/loop0 /tmp/ref-ext4.img /mnt/ref-ext4 || exit 1",
        ])
    for case in CASES:
        cwd = f"work/{case.name}"
        entries[cwd] = (stat.S_IFDIR | 0o755, b"", 0, 0)
        for file, contents in case.files.items():
            for directory in Path(file).parents:
                if directory != Path("."):
                    entries[f"{cwd}/{directory.as_posix()}"] = (stat.S_IFDIR | 0o755, b"", 0, 0)
            mode = stat.S_IFDIR | 0o755 if contents is None else stat.S_IFREG | (
                0o755
                if case.name == "upstream-run-execscript" and file.endswith(".sub")
                else 0o644
            )
            entries[f"{cwd}/{file}"] = (mode, contents or b"", 0, 0)
        bash_options = "-O expand_aliases " if case.session else ""
        source = case.source
        if case.history:
            lines = [line for line in source.splitlines() if line]
            source = "\n".join(
                ["set +o history", "history -c"]
                + [f"history -s {shlex.quote(line)}\neval {shlex.quote(line)}" for line in lines]
            )
        input_redirection = f" -c {shlex.quote(source)}"
        if case.ext4:
            guest.extend([f"cp -a /{cwd} /mnt/ref-ext4/{case.name}", f"cd /mnt/ref-ext4/{case.name}"])
        else:
            guest.append(f"cd /{cwd}")
        if case.name == "upstream-run-new-exp":
            guest.extend([f"chmod 777 /{cwd}", "chmod 1777 /tmp"])
        privilege = (
            "HOME=/tmp setpriv --reuid=1000 --regid=1000 --clear-groups "
            if case.name == "upstream-run-new-exp" else ""
        )
        guest.extend([
            f"{' '.join(f'{name}={shlex.quote(value)}' for name, value in case.environment.items())} HISTFILE=/dev/null {privilege}bash --noprofile --norc {bash_options}{input_redirection} >/tmp/out 2>/tmp/err",
            "status=$?",
            "state=x",
        ])
        for file in case.presence:
            guest.append(f"if [[ -e {shlex.quote(file)} ]]; then state+=1; else state+=0; fi")
        guest.append(
            f"""printf 'P0 {case.name} %s x%s x%s %s\\n' "$status" "$(base64 -w0 </tmp/out)" "$(base64 -w0 </tmp/err)" "$state" >>/tmp/results """
        )
        guest.append(f"echo P0-PROGRESS {case.name}")
    guest += [
        "printf 'P0-DATA x%s\\n' \"$(gzip -c </tmp/results | base64 -w0)\"",
        "echo P0-END",
        "exit 0",
    ]
    entries["init"] = (stat.S_IFREG | 0o755, "\n".join(guest).encode() + b"\n", 0, 0)
    write_cpio(output / "root.cpio.gz", entries)


def run_guest(qemu, output):
    serial = output / "centos-serial.log"
    command = [
        qemu, "-machine", "accel=tcg", "-m", "1024", "-display", "none",
        "-monitor", "none", "-serial", f"file:{serial}", "-nic", "none",
        "-no-reboot", "-kernel", output / "vmlinuz", "-initrd", output / "root.cpio.gz",
        "-append", "console=ttyS0 quiet loglevel=3 rdinit=/init panic=1",
    ]
    timeout = int(os.environ.get("WBASH_GUEST_TIMEOUT", "180"))
    process = subprocess.Popen(command, cwd=output)
    deadline = time.monotonic() + timeout
    completed = False
    while process.poll() is None:
        if serial.is_file():
            completed = "P0-END" in serial.read_text(encoding="utf-8", errors="replace")
            if completed:
                process.terminate()
                break
        if time.monotonic() >= deadline:
            process.kill()
            process.wait()
            raise subprocess.TimeoutExpired(command, timeout)
        time.sleep(0.1)
    return_code = process.wait()
    if not completed and return_code != 0:
        raise subprocess.CalledProcessError(return_code, command)
    lines = serial.read_text(encoding="utf-8", errors="replace").splitlines()
    assert "P0-END" in lines, f"Incomplete guest log: {serial}"
    identity = lines[lines.index("P0-ID-START") + 1:lines.index("P0-ID-END")]
    assert "CentOS Linux release 8.5.2111" in identity[0], identity[:3]
    assert identity[1] == "x86_64", identity[:3]
    for name, version in VERSIONS.items():
        assert f"{name}-{version}.x86_64" in identity, name
    data = next((line for line in lines if line.startswith("P0-DATA ")), None)
    assert data is not None, f"Missing guest result payload: {serial}"
    result_lines = gzip.decompress(base64.b64decode(data.split(" ")[1][1:])).decode().splitlines()
    results = {}
    for line in result_lines:
        if line.startswith("P0 "):
            _, name, code, stdout, stderr, state = line.split(" ")
            results[name] = (
                int(code),
                base64.b64decode(stdout[1:]),
                base64.b64decode(stderr[1:]),
                state[1:],
            )
    return results


def trap_reference_diff(output):
    line = rb"\+\[8\] (?:cat|echo 3|false)"
    removed = rb"[0-9]+d[0-9]+\n< " + line
    added = rb"[0-9]+a[0-9]+\n> " + line
    return re.fullmatch(rb"(?:" + removed + rb"\n" + added + rb"|"
                        + added + rb"\n" + removed + rb")\n?", output) is not None


def jobs_reference_diff(output):
    return re.fullmatch(
        rb"[0-9]+d[0-9]+\n< \.\/jobs4\.sub: line 25:\s+[0-9]+ Hangup\s+\( sleep 0\.1; cat \)\n?",
        output,
    ) is not None


def platform_checks(case, guest, native, directory):
    if case.name == "upstream-run-trap":
        return native == b"" and (guest == b"" or trap_reference_diff(guest))
    if case.name == "upstream-run-jobs":
        return native == b"" and (guest == b"" or jobs_reference_diff(guest))
    if case.name == "public-declare-bash-arrays":
        normalized = []
        for output in (guest, native):
            lines = output.splitlines()
            context = next((index for index, line in enumerate(lines) if line.startswith(b"context:")), -1)
            if context < 0 or not re.fullmatch(rb"context:<\./array-list\.sh><0><0><0><0><1><\d+>", lines[context]):
                return False
            groups = [re.fullmatch(rb"group:<(\d+)>", line) for line in lines[context + 1:-1]]
            identity = re.fullmatch(rb"group-id:<([\d ]+)>", lines[-1])
            if not groups or not all(groups) or identity is None:
                return False
            values = [match[1] for match in groups]
            if values != identity[1].split() or not lines[context].endswith(f"<{len(values)}>".encode()):
                return False
            normalized.append(lines[:context])
        return normalized[0] == normalized[1]
    if case.name in ("grep-recursive", "grep-recursive-implicit", "grep-recursive-filters",
                     "grep-exclude-explicit", "grep-recursive-path-spelling",
                     "grep-dereference-recursive", "grep-exclude-dir-suffix", "grep-directory-links"):
        return guest == native.replace(b"\\", b"/")
    if case.name == "chmod-umode":
        return guest == b"744\n" and native == b"644\n"
    if case.name == "attr-immutable":
        before, after = guest.splitlines()
        native_before, native_after = native.splitlines()
        return (before.endswith(b" input") and after.endswith(b" input")
                and b"i" in before.split()[0] and b"i" not in after.split()[0]
                and native_before.endswith(b" input") and native_after.endswith(b" input")
                and b"i" in native_before.split()[0] and b"i" not in native_after.split()[0])
    if case.name == "acl-named":
        return (guest.count(b"user:65534:r--") == 1 and native.count(b"user:S-1-5-11:r--") == 1
                and all(output.count(b"# file: input\n") == 2 for output in (guest, native)))
    if case.name == "acl-preview":
        return guest.startswith(b"input: u::") and native.startswith(b"input: D:") and b"(A;" in native
    if case.name == "unxz-invalid":
        return guest == native == b"" and (directory / "invalid").read_bytes() == b"keep"
    if case.name in ("xz-file", "bzip2-file"):
        suffix, decompress = (".xz", lzma.decompress) if case.name == "xz-file" else (".bz2", bz2.decompress)
        return guest == native == COMPRESSED_CONTENT == decompress((directory / ("测试 file" + suffix)).read_bytes())
    if case.name == "locate-statistics":
        prefix = rb"Database lookup\.db:\n\t5 directories\n\t11 files\n\t(\d+) bytes in file names\n\t(\d+) bytes used to store database\n"
        reference = re.fullmatch(prefix, guest)
        windows = re.fullmatch(prefix, native)
        if reference is None or windows is None:
            return False
        path_difference = len(str(directory).encode()) - len(f"/work/{case.name}".encode())
        return (int(windows[1]) - int(reference[1]) == 11 * path_difference
                and int(windows[2]) == (directory / "lookup.db").stat().st_size)
    if case.name.startswith(("locate-", "updatedb-", "whereis-")):
        guest = guest.replace(f"/work/{case.name}/".encode(), b"./")
        native = native.replace(b"\\", b"/").replace((directory.as_posix() + "/").encode(), b"./")
        if case.name == "updatedb-verbose":
            return sorted(guest.splitlines()) == sorted(native.splitlines())
        return guest == native
    if case.name == "install-preserve-times":
        return guest == native == b"1577934240\n1577934240\n"
    if case.name in ("type-file", "type-option-order"):
        guest_lines = guest.splitlines()
        native_lines = native.splitlines()
        if len(guest_lines) != len(native_lines):
            return False
        for expected, actual in zip(guest_lines, native_lines):
            if expected.startswith(b"/"):
                executable = Path(actual.decode())
                if executable.name != Path(expected.decode()).name + ".exe" or not executable.is_file():
                    return False
            elif expected != actual:
                return False
        return True
    if case.name == "stat-default":
        for result in (guest, native):
            lines = result.splitlines()
            if len(lines) != 16:
                return False
            for index, name, kind, mode in ((0, b"input", b"regular file", b"0644/-rw-r--r--"),
                                            (8, b"dir", b"directory", b"0755/drwxr-xr-x")):
                if not (lines[index] == b"  File: " + name
                        and re.fullmatch(rb"  Size: \d+ +\tBlocks: \d+ + IO Block: [1-9]\d* +" + kind,
                                         lines[index + 1])
                        and re.fullmatch(rb"Device: [\da-f]+h/\d+d\tInode: [1-9]\d* +Links: [1-9]\d*",
                                         lines[index + 2])
                        and b"Access: (" + mode + b")  Uid: (" in lines[index + 3]
                        and b")   Gid: (" in lines[index + 3]):
                    return False
                for offset, label in enumerate((b"Access", b"Modify", b"Change", b" Birth"), 4):
                    value = rb"[\d-]+ [\d:]+\.\d{9} [+-]\d{4}"
                    if label == b" Birth" and result == guest:
                        value = rb"-"
                    if not re.fullmatch(label + b": " + value, lines[index + offset]):
                        return False
        return True
    if case.name == "stat-options":
        normalized = []
        for result in (guest, native):
            file, separator, folder = result.partition(b"<dir>\n")
            sizes = re.match(rb"<( *\d+)> <(\d{5})>", folder)
            if not separator or not sizes or int(sizes[1]) != int(sizes[2]):
                return False
            normalized.append(file + separator + folder[sizes.end():])
        return normalized[0] == normalized[1]
    if case.name == "stat-format":
        return guest == native.replace(b"\\", b"/")
    if case.name == "stat-terse":
        for result in (guest, native):
            fields = result.split()
            if len(fields) != 16 or fields[:2] != [b"input", b"4"] or fields[3] != b"81a4":
                return False
            if (fields[8:11] != [b"1", b"0", b"0"] or int(fields[-1]) <= 0
                    or int(fields[7]) <= 0 or int(fields[2]) < 0):
                return False
        return True
    if case.name == "stat-filesystem":
        for result, expected_fs in ((guest, b"tmpfs"), (native, b"NTFS")):
            lines = result.splitlines()
            if len(lines) != 7 or lines[0] != b'  File: "input"':
                return False
            if (not lines[1].endswith(b"Type: " + expected_fs)
                    or not lines[2].startswith(b"Block size: ")
                    or not lines[3].startswith(b"Blocks: Total: ")
                    or not lines[4].startswith(b"Inodes: Total: ")):
                return False
            name, identity, limit, kind, hint, block, total, free, available, inodes, free_inodes = lines[5].split()
            if (name != b"input" or int(identity, 16) < 0 or int(kind, 16) < 0
                    or int(limit) <= 0 or int(hint) <= 0 or int(block) <= 0
                    or not 0 <= int(available) <= int(free) <= int(total)
                    or not 0 <= int(free_inodes) <= int(inodes)
                    or lines[6].split() != [hint, block, limit, expected_fs]):
                return False
        return True
    if case.name in ("pwd", "cd"):
        suffix = "/child folder" if case.name == "cd" else ""
        return (guest == f"/work/{case.name}{suffix}\n".encode()
                and native == (str(directory / suffix.lstrip("/")) + "\n").encode())
    if case.name in ("readlink", "realpath"):
        expected = str(directory / "input").encode()
        return guest == f"/work/{case.name}/input\n".encode() and native.strip().replace(b"/", b"\\") == expected
    if case.name == "mktemp":
        return all(data.startswith(b"work.") and len(data) == 12 for data in (guest, native)) and (directory / native.decode().strip()).is_dir()
    if case.name in ("find-prune-default-print", "find-print-actions"):
        return guest == native.replace(b"\\", b"/")
    if case.name == "find-literal-brackets":
        return sorted(guest.splitlines()) == sorted(native.replace(b"\\", b"/").splitlines())
    if case.name in ("find-exec-redirected-input", "find-exec-pipeline-input",
                     "find-exec-output-order", "find-exec-batch", "find-exec-batch-quit"):
        return guest == native
    if case.name == "find-exec-missing-batch-command":
        return all(len(lines) == 2 and lines[0] == b"input"
                   and lines[1].startswith(b"find: 'wbash-missing-command':")
                   for lines in (guest.splitlines(), native.splitlines()))
    if case.name == "find" or case.name.startswith("find-"):
        return sorted(guest.split(b"\0")) == sorted(native.replace(b"\\", b"/").split(b"\0"))
    if case.name == "shell-tilde":
        return guest == b"</work/shell-tilde/home>\n<~/child>\n" and native == (
            f"<{directory / 'home'}>\n<~/child>\n".encode()
        )
    if case.name == "shell-tilde-current-home":
        expected = b"</virtual/home path>\n</virtual/home path/child>\n<~/child>\n<>\n"
        return guest == expected and native == expected
    if case.name == "ls":
        expected = [b".", b"..", b".hidden", b"regular"]
        pairs = [output.splitlines() for output in (guest, native)]
        return all(lines[:4] == expected and
                   sorted(line.split()[-1] for line in lines[4:] if not line.startswith(b"total ")) == sorted(expected)
                   for lines in pairs)
    if case.name == "ll-alias":
        return all(re.fullmatch(rb"-[^\n]*\s7\s[^\n]*\sinput\n", output) for output in (guest, native))
    if case.name == "du":
        return all(result.rstrip().split()[-1] == b"tree" and result.rstrip().split()[0]
                   for result in (guest, native))
    if case.name == "df":
        return all(len(result.splitlines()) >= 2 and b"Use%" in result
                   for result in (guest, native))
    if case.name in ("diff", "diff-multiple-hunks"):
        assert guest.startswith(b"--- old") and native.startswith(b"--- old")
        return guest.splitlines(keepends=True)[2:] == native.splitlines(keepends=True)[2:]
    if case.name == "stream":
        return all(data.startswith(b"prefix\r\ncat: absent:") for data in (guest, native))
    if case.name == "which":
        executable = Path(native.decode().strip())
        return guest == b"/usr/bin/diff\n" and executable.name == "diff.exe" and executable.is_file()
    return guest == native


def diagnostics_match(case, guest, native):
    if case.name == "upstream-run-jobs":
        optional = b"warning: SIGHUP.  Please disregard.\n"
        return guest.replace(optional, b"") == native.replace(optional, b"")
    if case.name in ("attr-unsupported", "chmod-umode"):
        return not guest and b"Windows" in native
    if case.name == "grep-directory-links":
        return guest == native.replace(b"\\", b"/")
    if case.name.startswith("public-set-nounset") and case.exact_stderr:
        entry = case.public_arguments[0]
        name = "bash" if entry in ("-c", "-s") else entry
        prefix = rb"^" + re.escape(name.encode()) + rb": line [0-9]+: "
        return re.sub(prefix, b"", guest, flags=re.MULTILINE) == re.sub(
            rb"^wbash: ", b"", native, flags=re.MULTILINE
        )
    if case.name in ("public-parameter-substring-errors", "public-positional-substrings"):
        name = case.public_arguments[2] if len(case.public_arguments) > 2 else "bash"
        prefix = rb"^" + re.escape(name.encode()) + rb": line [0-9]+: "
        return re.sub(prefix, b"", guest, flags=re.MULTILINE) == re.sub(
            rb"^wbash: ", b"", native, flags=re.MULTILINE
        )
    if case.name in ("public-test-argument-count", "public-test-bad-arguments",
                     "public-test-contextual-operators", "public-test-operators",
                     "public-loop-control-range", "public-loop-control-number",
                     "public-loop-control-arity", "public-break-arity"):
        name = case.public_arguments[2] if len(case.public_arguments) > 2 else "bash"
        prefix = rb"^" + re.escape(name.encode()) + rb": line [0-9]+: "
        return re.sub(prefix, b"", guest, flags=re.MULTILINE) == native
    if case.exact_stderr:
        return guest == native
    return bool(guest) == bool(native)


def compare(guest, shell_driver, package, output):
    report = {}
    for case in CASES:
        temp = os.path.join(
            tempfile.gettempdir(), f"wbash-{case.name}-{uuid.uuid4().hex[:8]}"
        )
        os.mkdir(temp)
        try:
            directory = Path(temp)
            for file, contents in (case.windows_files or case.files).items():
                path = directory / file
                if contents is None:
                    path.mkdir(parents=True, exist_ok=True)
                else:
                    if case.name == "upstream-run-redir" and file == "redir.right":
                        root = directory.as_posix().encode()
                        native_root = os.fsencode(str(directory))
                        contents = contents.replace(b"/tmp", root)
                        contents = contents.replace(b"/\n", native_root + b"\n")
                    if case.name == "upstream-run-new-exp" and file == "new-exp.right":
                        root = directory.as_posix().encode()
                        contents = contents.replace(
                            b"./new-exp2.sub: line 31: /tmp/bashtmp.x*",
                            b"./new-exp2.sub: line 31: " + root + b"/bashtmp.x*"
                        )
                        contents = contents.replace(
                            b"./new-exp2.sub: line 35: /tmp/redir-notthere",
                            b"./new-exp2.sub: line 35: " + root + b"/redir-notthere",
                        )
                    if case.name == "upstream-run-execscript" and file == "exec.right":
                        contents = contents.replace(
                            b"{WBASH_EXECUTABLE}", os.fsencode(str(package / "wbash.exe"))
                        )
                        contents = contents.replace(b"{WBASH_PACKAGE}", os.fsencode(package.as_posix()))
                    if case.name == "upstream-run-type" and file == "type.right":
                        contents = (contents
                            .replace(b"/bin/sh", os.fsencode(str(package / "wbash.exe")))
                            .replace(b"/tmp/bash", b"/tmp/wbash")
                            .replace(b"bash is hashed", b"wbash is hashed"))
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(contents)
            environment = dict(os.environ, PATH=str(package) + os.pathsep + os.environ["PATH"])
            if case.name == "upstream-run-execscript":
                environment["WBASH_ICACLS"] = str(Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe")
                environment["WBASH_PACKAGE"] = package.as_posix()
            environment.update(case.environment)
            environment.update({
                name: value.replace("{cwd}", str(directory)).replace(
                    "{cwd_posix}", directory.as_posix()
                ).replace("{package}/wbash.exe", str(package / "wbash.exe"))
                for name, value in case.windows_environment.items()
            })
            if case.name == "stat-time":
                os.utime(directory / "input", (0, 0))
                environment["TZ"] = "UTC"
            if case.name == "stat-hardlink":
                os.link(directory / "input", directory / "link")
            if case.name == "install-preserve-times":
                os.utime(directory / "input", (1577934240, 1577934240))
            if case.name == "find-mtime":
                os.utime(directory / "tree/old", (1577934240, 1577934240))
            if case.name == "public-shopt-globstar-directory-link":
                subprocess.run(
                    ["cmd.exe", "/d", "/c", "mklink", "/J", directory / "link", directory / "tree"],
                    capture_output=True, check=True, timeout=15,
                )
            if case.name == "grep-directory-links":
                for name, target in (("link", "outside"), ("loop", "tree")):
                    subprocess.run(
                        ["cmd.exe", "/d", "/c", "mklink", "/J", directory / "tree" / name, directory / target],
                        capture_output=True, check=True, timeout=15,
                    )
            if case.name == "ownership-names":
                acl = subprocess.run(
                    [shell_driver, "-c", "getfacl -n input"], cwd=directory, env=environment,
                    capture_output=True, check=True, timeout=15,
                ).stdout.decode()
                for key, name in (("OWNER", "owner"), ("GROUP", "group")):
                    environment[f"WBASH_TEST_{key}"] = re.search(rf"^# {name}: (S-\S+)$", acl, re.MULTILINE)[1]
            driver_option = "--wbash-test-session" if case.session else "-c"
            invocation = (
                [shell_driver, driver_option, case.windows or case.source]
                if case.public_arguments is None
                else [
                    package / "wbash.exe",
                    *(case.public_windows_arguments or case.public_arguments),
                ]
            )
            native_input = (
                {"input": case.public_stdin}
                if case.public_stdin is not None
                else {"stdin": subprocess.DEVNULL}
            )
            try:
                native = subprocess.run(
                    invocation, cwd=directory, env=environment,
                    capture_output=True, timeout=case.timeout, **native_input
                )
                native_status = native.returncode
                native_stdout = native.stdout
                native_stderr = native.stderr
            except subprocess.TimeoutExpired as error:
                native_status = None
                native_stdout = error.stdout or b""
                native_stderr = (error.stderr or b"") + (
                    f"\nnative command timed out after {case.timeout} seconds\n"
                ).encode()
            state = "".join("1" if (directory / name).exists() else "0" for name in case.presence)
            expected_state = "".join("1" if present else "0" for present in case.presence.values())
            status, stdout, stderr, guest_state = guest[case.name]
            state_matches = expected_state == state == guest_state or (
                case.name == "upstream-run-redir"
                and expected_state == state == "0"
                and guest_state == "1"
            ) or (
                case.name == "upstream-run-jobs"
                and expected_state == state == "0"
                and guest_state == "1"
            )
            passed = bool(
                case.status == native_status
                and (
                    status == (case.reference_status if case.reference_status is not None else case.status)
                    or case.name == "upstream-run-trap" and status == 1 and trap_reference_diff(stdout)
                )
                and diagnostics_match(case, stderr, native_stderr)
                and state_matches
                and (
                    stdout == b"bash\n0\n" and native.stdout == b"wbash\n0\n"
                    if case.name == "public-command-default-name"
                    else stdout.replace(b"<bash>", b"<wbash>") == native.stdout
                    if case.name == "public-stdin-script"
                    else platform_checks(case, stdout, native_stdout, directory)
                )
            )
            report[case.name] = {
                "passed": passed,
                "source": case.source,
                "windows_source": (
                    case.public_windows_arguments or case.public_arguments
                    if case.public_arguments is not None
                    else case.windows or case.source
                ),
                "centos": describe(status, stdout, stderr, guest_state),
                "windows": describe(native_status, native_stdout, native_stderr, state),
            }
        finally:
            shutil.rmtree(temp, ignore_errors=True)
    (output / "report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    failed = [name for name, result in report.items() if not result["passed"]]
    print(f"{len(report) - len(failed)}/{len(report)} cases passed. Report: {output / 'report.json'}")
    if failed:
        raise SystemExit("Failed: " + ", ".join(failed))


def describe(status, stdout, stderr, state):
    return {
        "status": status, "stdout": stdout.decode(errors="backslashreplace"),
        "stderr": stderr.decode(errors="backslashreplace"), "presence": state,
        "stdout_base64": base64.b64encode(stdout).decode(),
        "stderr_base64": base64.b64encode(stderr).decode(),
    }


def upstream_bash_tests(archive_path):
    with archive_path.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    if digest != "d86b3392c1202e8ff5a423b302e6284db7f8f435ea9f39b5b1b20fd3ac36dfcb":
        raise ValueError(f"Expected the GNU Bash 4.4 release archive, got SHA-256 {digest}")
    explicit_group_files = {
        "ifs-posix": ["ifs-posix.tests", "ifs-posix.right"],
        "cond": ["cond.tests", "cond.right", *(f"cond-regexp{index}.sub" for index in range(1, 4))],
        "coproc": ["coproc.tests", "coproc.right"],
        "nameref": [
            "run-nameref",
            "nameref.tests",
            "nameref.right",
            *(f"nameref{index}.sub" for index in range(1, 19)),
        ],
        "new-exp": [
            "run-new-exp",
            "new-exp.tests",
            "new-exp.right",
            *(f"new-exp{index}.sub" for index in range(1, 11)),
        ],
        "type": ["type.tests", "type.right", *(f"type{index}.sub" for index in range(1, 5))],
        "jobs": ["run-jobs", "jobs.tests", "jobs.right", *(f"jobs{index}.sub" for index in range(1, 6))],
        "trap": ["run-trap", "trap.tests", "trap.right", *(f"trap{index}.sub" for index in range(1, 6))],
        "dirstack": ["run-dirstack", "dstack.tests", "dstack.right", "dstack2.tests", "dstack2.right"],
        "histexpand": [
            "run-histexpand",
            "histexp.tests",
            "histexp.right",
            "history.list",
            *(f"histexp{index}.sub" for index in range(1, 5)),
        ],
        "history": [
            "run-history",
            "history.tests",
            "history.right",
            "history.list",
            "history1.sub",
            "history2.sub",
        ],
        "intl": [
            "run-intl",
            "intl.tests",
            "intl.right",
            "intl1.sub",
            "intl2.sub",
            "intl3.sub",
            "test-glue-functions",
            "unicode1.sub",
            "unicode2.sub",
            "unicode3.sub",
        ],
        "posixpipe": ["posixpipe.tests", "posixpipe.right"],
        "comsub-posix": [
            "run-comsub-posix",
            "comsub-posix.tests",
            "comsub-posix.right",
            "comsub-posix1.sub",
            "comsub-posix2.sub",
            "comsub-posix3.sub",
        ],
        "varenv": [
            "run-varenv",
            "varenv.sh",
            "varenv.right",
            *(f"varenv{index}.sub" for index in range(1, 9)),
        ],
        "builtins": [
            "run-builtins",
            "builtins.tests",
            "builtins.right",
            *(f"builtins{index}.sub" for index in range(1, 7)),
            *(f"source{index}.sub" for index in range(1, 8)),
        ],
        "exportfunc": [
            "run-exportfunc",
            "exportfunc.tests",
            "exportfunc.right",
            "exportfunc1.sub",
            "exportfunc2.sub",
            "exportfunc3.sub",
        ],
        "dbg-support2": ["run-dbg-support2", "dbg-support2.tests", "dbg-support2.right", "dbg-support3.sub"],
        "dbg-support": [
            "run-dbg-support",
            "dbg-support.tests",
            "dbg-support.right",
            "dbg-support.sub",
            "dbg-support3.sub",
        ],
        "errors": ["run-errors", "errors.tests", "errors.right", *(f"errors{index}.sub" for index in range(1, 7))],
        "test": ["run-test", "run-all", "test.tests", "test.right"],
        "redir": [
            "run-redir", "redir.tests", "redir.right", "redir1.sub", "redir2.sub",
            "redir3.sub", "redir3.in1", "redir3.in2", "redir4.sub", "redir4.in1",
            "redir5.sub", "redir6.sub", "redir7.sub", "redir8.sub", "redir9.sub",
            "redir10.sub", "redir11.sub", "redir12.sub",
        ],
        "func": ["func.tests", "func.right", *(f"func{index}.sub" for index in range(1, 5))],
        "vredir": ["run-vredir", "vredir.tests", "vredir.right", *(f"vredir{index}.sub" for index in range(1, 8))],
        "cprint": ["run-cprint", "cprint.tests", "cprint.right"],
        "heredoc": ["run-heredoc", "heredoc.tests", "heredoc.right", "heredoc1.sub", "heredoc2.sub", "heredoc3.sub"],
        "appendop": ["appendop.tests", "appendop.right", "appendop1.sub", "appendop2.sub"],
        "arith": [
            "arith.tests",
            "arith.right",
            *(f"arith{index}.sub" for index in range(1, 8)),
        ],
        "rhs-exp": ["rhs-exp.tests", "rhs-exp.right", "rhs-exp1.sub"],
        "tilde2": ["tilde2.tests", "tilde2.right"],
        "attr": ["attr.tests", "attr.right", "attr1.sub", "attr2.sub"],
        "casemod": ["casemod.tests", "casemod.right"],
        "herestr": ["herestr.tests", "herestr.right", "herestr1.sub"],

        "getopts": [
            "getopts.tests",
            "getopts.right",
            "getopts1.sub",
            "getopts2.sub",
            "getopts3.sub",
            "getopts4.sub",
            "getopts5.sub",
            "getopts6.sub",
            "getopts7.sub",
            "getopts8.sub",
            "getopts9.sub",
            "getopts10.sub",
        ],
        "mapfile": [
            "mapfile.tests",
            "mapfile.right",
            "mapfile.data",
            "mapfile1.sub",
            "mapfile2.sub",
        ],
        "ifs": ["ifs.tests", "ifs.right"],
        "input-test": ["input-line.sh", "input-line.sub", "input.right"],
        "lastpipe": ["lastpipe.tests", "lastpipe.right", "lastpipe1.sub", "lastpipe2.sub"],
        "set-e": ["set-e.tests", "set-e.right", "set-e1.sub", "set-e2.sub", "set-e3.sub", "set-e3a.sub"],
        "set-x": ["set-x.tests", "set-x.right", "set-x1.sub"],
        "parser": ["parser.tests", "parser.right", "parser1.sub"],
        "printf": [
            "run-printf",
            "printf.tests",
            "printf.right",
            "printf1.sub",
            "printf2.sub",
            "printf3.sub",
            "printf4.sub",
        ],
        "read": [
            "run-read",
            "read.tests",
            "read.right",
            "read1.sub",
            "read2.sub",
            "read3.sub",
            "read4.sub",
            "read5.sub",
            "read6.sub",
        ],
        "posixexp": [
            "posixexp.tests",
            "posixexp.right",
            "posixexp1.sub",
            "posixexp2.sub",
        ],
        "posixexp2": ["run-posixexp2", "posixexp2.tests", "posixexp2.right"],
        "posixpat": ["run-posixpat", "posixpat.tests", "posixpat.right"],
        "quote": ["run-quote", "quote.tests", "quote.right", "quote1.sub"],
        "rsh": ["run-rsh", "rsh.tests", "rsh.right"],
        "shopt": ["run-shopt", "shopt.tests", "shopt.right"],
        "tilde": ["run-tilde", "tilde.tests", "tilde.right"],
        "more-exp": ["run-more-exp", "more-exp.tests", "more-exp.right"],
        "posix2": ["run-posix2", "posix2.tests", "posix2.right"],
        "globstar": [
            "run-globstar",
            "globstar.tests",
            "globstar.right",
            "globstar1.sub",
            "globstar2.sub",
        ],
        "glob-test": ["run-glob-test", "glob.tests", "glob.right", "glob1.sub"],
        "extglob2": ["run-extglob2", "extglob2.tests", "extglob2.right"],
        "extglob3": ["run-extglob3", "extglob3.tests", "extglob3.right"],
        "extglob": [
            "run-extglob",
            "extglob.tests",
            "extglob.right",
            "extglob1.sub",
            "extglob1a.sub",
            "extglob3.sub",
            "extglob4.sub",
        ],
        "comsub-eof": [
            "comsub-eof.tests",
            "comsub-eof.right",
            *(f"comsub-eof{index}.sub" for index in range(6)),
        ],
        "precedence": ["precedence", "prec.right"],
        "nquote": [
            "nquote.tests",
            "nquote.right",
            "nquote1.sub",
            "nquote2.sub",
            "nquote3.sub",
            "test-glue-functions",
        ],
        "nquote1": ["nquote1.tests", "nquote1.right"],
        "nquote2": ["nquote2.tests", "nquote2.right"],
        "nquote3": ["nquote3.tests", "nquote3.right"],
        "nquote4": ["nquote4.tests", "nquote4.right"],
        "nquote5": ["nquote5.tests", "nquote5.right"],
        "iquote": ["iquote.tests", "iquote.right", "iquote1.sub"],
        "comsub": [
            "comsub.tests",
            "comsub.right",
            "comsub1.sub",
            "comsub2.sub",
            "comsub3.sub",
        ],
        "dollars": [
            "run-dollars",
            "dollar.right",
            "dollar-at-star",
            *(f"dollar-at-star{index}.sub" for index in range(1, 9)),
            *(f"dollar-at{index}.sub" for index in range(1, 7)),
            *(f"dollar-star{index}.sub" for index in range(1, 8)),
        ],
        "exp-tests": [
            "run-exp-tests",
            "exp.tests",
            "exp.right",
            *(f"exp{index}.sub" for index in range(1, 10)),
        ],
        "execscript": [
            "run-execscript",
            "execscript",
            "exec.right",
            *(f"exec{index}.sub" for index in range(1, 14)),
        ],

    }
    helper_groups = {
        "cond",
        "rhs-exp",
        "tilde2",
        "mapfile",
        "arith",
        "posixexp",
        "extglob",
        "glob-test",
        "builtins",
        "comsub-posix",
        "exportfunc",
        "nameref",
        "new-exp",
    }
    gnu_helper = (
        b"""recho() {
  recho_index=1
  while [ "$#" -gt 0 ]; do
    printf 'argv[%s] = <%s>\\n' "$recho_index" "$1"
    shift
    recho_index=$((recho_index + 1))
  done
}

zecho() {
  echo "$@"
}

"""
    )
    caret_helper = (
        b"""recho() {
  recho_index=1
  while [ "$#" -gt 0 ]; do
    printf 'argv[%s] = <' "$recho_index"
    recho_visible "$1"
    printf '>\\n'
    shift
    recho_index=$((recho_index + 1))
  done
}

recho_visible() {
  local __wbash_recho_text="$1" __wbash_recho_index=0 __wbash_recho_char
  while [ "$__wbash_recho_index" -lt "${#__wbash_recho_text}" ]; do
    __wbash_recho_char="${__wbash_recho_text:__wbash_recho_index:1}"
    case "$__wbash_recho_char" in
    $'\\001') printf '^A' ;;
    $'\\002') printf '^B' ;;
    $'\\003') printf '^C' ;;
    $'\\004') printf '^D' ;;
    $'\\005') printf '^E' ;;
    $'\\006') printf '^F' ;;
    $'\\007') printf '^G' ;;
    $'\\010') printf '^H' ;;
    $'\\011') printf '^I' ;;
    $'\\012') printf '^J' ;;
    $'\\013') printf '^K' ;;
    $'\\014') printf '^L' ;;
    $'\\015') printf '^M' ;;
    $'\\016') printf '^N' ;;
    $'\\017') printf '^O' ;;
    $'\\020') printf '^P' ;;
    $'\\021') printf '^Q' ;;
    $'\\022') printf '^R' ;;
    $'\\023') printf '^S' ;;
    $'\\024') printf '^T' ;;
    $'\\025') printf '^U' ;;
    $'\\026') printf '^V' ;;
    $'\\027') printf '^W' ;;
    $'\\030') printf '^X' ;;
    $'\\031') printf '^Y' ;;
    $'\\032') printf '^Z' ;;
    $'\\033') printf '^[' ;;
    $'\\034') printf '^\\\\' ;;
    $'\\035') printf '^]' ;;
    $'\\036') printf '^^' ;;
    $'\\037') printf '^_' ;;
    $'\\177') printf '^?' ;;
    *) printf '%s' "$__wbash_recho_char" ;;
    esac
    __wbash_recho_index=$((__wbash_recho_index + 1))
  done
}

"""
    )
    read_helper = caret_helper + (
        b"""
delay() {
  if command -v sleep >/dev/null 2>&1; then
    sleep "$1"
  else
    powershell -NoProfile -Command "Start-Sleep -Seconds $1"
  fi
}
"""
    )
    more_exp_helper = caret_helper + (
        b"""zecho() {
  echo "$@"
}

expr() {
  if [ "$2" = ":" ]; then
    case "$3" in
      '[^0-9]*\\([0-9]*\\)') echo 4 ;;
      '[^0-9]*[0-9]*.\\([0-9]*\\)') echo 2 ;;
      *) : ;;
    esac
  elif [ "$2" = "+" ]; then
    echo $(( $1 + $3 ))
  fi
}

"""
    )
    with tarfile.open(archive_path, "r:gz") as archive:
        fixtures = {}
        trap_files = {}
        for name in ("trap2.sub", "trap2a.sub"):
            with archive.extractfile(f"bash-4.4/tests/{name}") as source:
                trap_files[name] = source.read()
        groups = ("case", "arith-for", "invert", "strip", "alias", "braces", "array", "array2", "assoc")
        for group in (*groups, *explicit_group_files):
            if group in explicit_group_files:
                names = [f"run-{group}", *explicit_group_files[group]]
            else:
                names = [f"run-{group}", f"{group}.tests", f"{group}.right"]
            if group == "case":
                names.append("case1.sub")
            if group == "alias":
                names.extend(("alias1.sub", "alias2.sub"))
            if group == "array":
                names.extend(
                    name.removeprefix("bash-4.4/tests/")
                    for name in archive.getnames()
                    if name.startswith("bash-4.4/tests/array")
                    and name.endswith(".sub")
                )
            if group == "array2":
                names = ["run-array2", "array-at-star", "array2.right"]
            if group == "assoc":
                names.extend(
                    name.removeprefix("bash-4.4/tests/")
                    for name in archive.getnames()
                    if name.startswith("bash-4.4/tests/assoc")
                    and name.endswith(".sub")
                )
            fixtures[group] = {}
            for name in names:
                with archive.extractfile(f"bash-4.4/tests/{name}") as source:
                    fixtures[group][name] = source.read()
            if group in helper_groups:
                fixtures[group]["gnu-helper"] = (
                    caret_helper if group in ("cond", "comsub-posix", "new-exp") else gnu_helper
                )
            if group == "exp-tests":
                fixtures[group]["gnu-helper"] = caret_helper
            if group in ("nquote", "nquote1", "nquote2", "nquote3"):
                fixtures[group]["nquote-helper"] = caret_helper
            if group == "nquote4":
                fixtures[group]["nquote4-helper"] = caret_helper
            if group == "nquote5":
                fixtures[group]["nquote5-helper"] = caret_helper
            if group == "iquote":
                fixtures[group]["iquote-helper"] = caret_helper
            if group == "comsub":
                fixtures[group]["comsub-helper"] = caret_helper
            if group == "dollars":
                fixtures[group]["dollars-helper"] = caret_helper
            if group == "quote":
                fixtures[group]["quote-helper"] = caret_helper
            if group == "more-exp":
                fixtures[group]["more-exp-helper"] = more_exp_helper
            if group == "read":
                fixtures[group]["read-helper"] = read_helper
            if group == "coproc":
                fixtures[group]["coproc-helper"] = b"""xcase() {
  local option mode= character
  for option in "$@"; do
    case "$option" in
      -u) mode=upper ;;
      -l) mode=lower ;;
    esac
  done
  while IFS= read -r -N 1 character; do
    case "$mode" in
      upper) printf '%s' "${character^^}" ;;
      lower) printf '%s' "${character,,}" ;;
      *) printf '%s' "$character" ;;
    esac
  done
}

coproc_fds() {
  if [[ $1 == -1 && $2 == -1 ]]; then
    printf '%s %s\n' "$1" "$2"
  elif [[ $1 =~ ^[0-9]+$ && $2 =~ ^[0-9]+$ && $1 != "$2" ]]; then
    printf 'fd-pair\n'
  else
    printf 'invalid descriptor pair: %s %s\n' "$1" "$2"
  fi
}
"""
                fixtures[group]["coproc-passwd"] = b"root:x:0:0:root:/root:/bin/bash\n"
                tests = fixtures[group]["coproc.tests"].replace(
                    b"cat /etc/passwd", b"cat ./coproc-passwd"
                )
                for name in (b"COPROC", b"REFLECT"):
                    tests = tests.replace(b"echo ${" + name + b"[@]}", b"coproc_fds ${" + name + b"[@]}")
                fixtures[group]["coproc.tests"] = tests
                right, count = re.subn(
                    rb"(?m)^[0-9]+ [0-9]+$", b"fd-pair", fixtures[group]["coproc.right"]
                )
                assert count == 4
                fixtures[group]["coproc.right"] = right
        fixtures["builtins"]["source5.sub"] = fixtures["builtins"]["source5.sub"].replace(
            b"LC_ALL=en_US.UTF-8", b"LC_ALL=C"
        )
        for group in ("dbg-support2",):
            fixtures[group][f"run-{group}"] = fixtures[group][f"run-{group}"].replace(
                b'"/tmp/${TEST_NAME}.check"', b'"${TMPDIR}/${TEST_NAME}.check"'
            )
        intl = fixtures["intl"]
        for name in ("intl.tests", "intl1.sub", "intl3.sub", "unicode2.sub", "unicode3.sub"):
            intl[name] = intl[name].replace(b"en_US.UTF-8", b"C.UTF-8")
        intl["intl2.sub"] = intl["intl2.sub"].replace(
            b"de_DE.UTF-8", b"C.UTF-8"
        )
        intl["intl.right"] = intl["intl.right"].replace(b"1,0000", b"1.0000")
    test_tests, count = re.subn(
        rb"if \(\( \$UID == 0 \)\); then\n.*?\nfi\n\n",
        lambda match: b"\n" * match.group(0).count(b"\n"),
        fixtures["test"]["test.tests"],
        count=1,
        flags=re.DOTALL,
    )
    assert count == 1
    def replace_test_commands(data, replacements):
        result = []
        for line in data.splitlines(keepends=True):
            if not line.lstrip().startswith(b"echo "):
                for old, new in replacements:
                    line = line.replace(old, new)
            result.append(line)
        return b"".join(result)

    fixtures["test"]["test.tests"] = replace_test_commands(
        test_tests,
        (
            (b"t -c /dev/tty", b"t -c /dev/null"),
            (b"t -t 0 < /dev/tty", b"t -t 0 < /dev/null"),
            (b"t -r /dev/fd/0", b"t -r /dev/null"),
            (b"t -w /dev/fd/1", b"t -w /dev/null"),
            (b"t -w /dev/fd/2", b"t -w /dev/null"),
            (b"t -r /dev/stdin", b"t -r /dev/null"),
            (b"t -w /dev/stdout", b"t -w /dev/null"),
            (b"t -w /dev/stderr", b"t -w /dev/null"),
        ),
    )
    fixtures["test"]["test.right"] = fixtures["test"]["test.right"].replace(
        b"t -t 0\n0\n", b"t -t 0\n1\n", 1
    )
    fixtures["exportfunc"]["exportfunc.tests"] = fixtures["exportfunc"][
        "exportfunc.tests"
    ].replace(b"perl -e '{print \"A\"x100000}'", b"printf '%100000s' ''")
    fixtures["set-x"]["run-set-x"] = fixtures["set-x"]["run-set-x"].replace(
        b'"/tmp/${TEST_NAME}.check"', b'"${TMPDIR}/${TEST_NAME}.check"'
    )
    printf3 = fixtures["printf"]["printf3.sub"]
    time_checks = (
        b"printf -v v1 \"%(%e-%b-%Y %T)T\\n\" $( $DATESECS && date +%s || perl -e 'print time')\n"
        b'printf -v v2 "%(%e-%b-%Y %T)T\\n" -1\n',
        b'v1=$(date +%s)\n'
        b'printf -v v2 "%(%s)T" -1\n',
    )
    for sample in time_checks:
        assert sample in printf3
        printf3 = printf3.replace(
            sample,
            b"for time_attempt in 1 2 3; do\n" + sample
            + b'[[ $v1 == "$v2" ]] && break\ndone\n',
        )
    fixtures["printf"]["printf3.sub"] = printf3
    old_time_setup = (
        b"SHELLSTART=$(date +%s)\n"
        b"SECS=1275250155\n"
        b"export TZ=EST5EDT\n"
        b"\n"
        b"case $SHELLSTART in\n"
        b"*s*)\tSHELLSTART=$(perl -e 'print time') ; DATESECS=false ;;\t# take a shot\n"
        b"*)\tDATESECS=true ;;\n"
        b"esac\n"
    )
    new_time_setup = (
        b"SHELLSTART=1275250155\n"
        b"SECS=1275250155\n"
        b"export TZ=EST5EDT\n"
        b"\n"
        b"DATESECS=true\n"
        b"\n"
        b"\n"
        b"\n"
    )
    assert old_time_setup in printf3
    printf3 = printf3.replace(old_time_setup, new_time_setup)
    printf3 = printf3.replace(
        b'printf -v v2 "%(%F %r)T\\n" -2',
        b'printf -v v2 "%(%F %r)T\\n" 1275250155',
    )
    # The minimal reference image ships C.UTF-8 but not en_US.UTF-8; the
    # multibyte character constant test only needs a working UTF-8 locale.
    fixtures["printf"]["printf2.sub"] = fixtures["printf"]["printf2.sub"].replace(
        b"LANG=en_US.UTF-8", b"LANG=C.UTF-8"
    )
    windows_printf_files = dict(fixtures["printf"])
    windows_printf_files["printf3.sub"] = printf3
    windows_lastpipe_files = dict(fixtures["lastpipe"])
    windows_lastpipe_files["lastpipe.tests"] = fixtures["lastpipe"]["lastpipe.tests"].replace(
        b"\tbintrue=true\n", b"\tbintrue=./lastpipe-true\n",
    ).replace(
        b"\tbinfalse=true\n", b"\tbinfalse=./lastpipe-false\n",
    )
    windows_lastpipe_files["lastpipe-true"] = b"exit 0\n"
    windows_lastpipe_files["lastpipe-false"] = b"exit 1\n"
    fixtures["read"]["read.tests"] = fixtures["read"]["read.tests"].replace(
        b"/tmp/IN", b"./read-IN"
    )
    fixtures["read"]["read2.sub"] = fixtures["read"]["read2.sub"].replace(
        b"read -t 2 a < /dev/tty", b"delay 4 | read -t 1 a"
    ).replace(
        b"sleep 5 | read -t 1 a", b"delay 4 | read -t 1 a"
    ).replace(
        b"read -t -3 a < /dev/tty", b"read -t -3 a"
    ).replace(b"a=4\n", b"a=\n")
    fixtures["read"]["read5.sub"] = fixtures["read"]["read5.sub"].replace(
        b"cat -vet", b"cat"
    )
    fixtures["read"]["read6.sub"] = fixtures["read"]["read6.sub"].replace(
        b"sleep 0.25 2>/dev/null ;", b"delay 0.25;"
    )
    fixtures["posixexp"]["posixexp.tests"] = fixtures["posixexp"][
        "posixexp.tests"
    ].replace(
        b"cp ${THIS_SH} $TMPDIR/sh", b'cp "$(type -P ${THIS_SH})" $TMPDIR/sh'
    )
    shopt_right = fixtures["shopt"]["shopt.right"]
    shopt_right = shopt_right.replace(
        b"shopt -s sourcepath\nshopt -u xpg_echo\n",
        b"shopt -s sourcepath\nshopt -u syslog_history\nshopt -u xpg_echo\n",
    ).replace(
        b"shopt -u shift_verbose\nshopt -u xpg_echo\n",
        b"shopt -u shift_verbose\nshopt -u syslog_history\nshopt -u xpg_echo\n",
    ).replace(
        b"shift_verbose  \toff\nxpg_echo       \toff\n",
        b"shift_verbose  \toff\nsyslog_history \toff\nxpg_echo       \toff\n",
    )
    fixtures["shopt"]["shopt.right"] = shopt_right
    windows_shopt_files = dict(fixtures["shopt"])
    windows_shopt_files["run-shopt"] = windows_shopt_files["run-shopt"].replace(
        b"${THIS_SH} ./shopt.tests > ${BASH_TSTOUT} 2>&1\n",
        b"${THIS_SH} ./shopt.tests > ${BASH_TSTOUT} 2>&1\n"
        b"while IFS= read -r line; do\n"
        b"  case $line in\n"
        b"    'shopt -u varredir_close'|'varredir_close '* ) ;;\n"
        b"    *) printf '%s\\n' \"$line\" ;;\n"
        b"  esac\n"
        b"done < ${BASH_TSTOUT} > ${BASH_TSTOUT}.filtered\n"
        b"mv ${BASH_TSTOUT}.filtered ${BASH_TSTOUT}\n",
    )
    windows_tilde_files = dict(fixtures["tilde"])
    windows_tilde_files["tilde.tests"] = windows_tilde_files["tilde.tests"].replace(
        b"cd /usr\ncd /tmp\necho ~-\necho ~+\n",
        b"cd ./tilde-old\ncd ../tilde-new\n"
        b"case ~- in *tilde-old) echo ok-tilde-minus;; *) echo bad-tilde-minus;; esac\n"
        b"case ~+ in *tilde-new) echo ok-tilde-plus;; *) echo bad-tilde-plus;; esac\n",
    )
    windows_tilde_files["tilde.right"] = windows_tilde_files[
        "tilde.right"
    ].replace(b"\n/usr\n/tmp\n", b"\nok-tilde-minus\nok-tilde-plus\n")
    windows_tilde_files["tilde-old"] = None
    windows_tilde_files["tilde-new"] = None
    windows_posix2_files = dict(fixtures["posix2"])
    posix2_tests = windows_posix2_files["posix2.tests"]
    posix2_tests = posix2_tests.replace(
        b"chmod +x $TMPDIR/conftest1 $TMPDIR/conftest2\n", b":\n"
    ).replace(
        b"touch $TMPDIR/conftest\n"
        b"chmod -x $TMPDIR/conftest\n"
        b'test -x $TMPDIR/conftest && testfail "negative test -x"\n'
        b"chmod +x $TMPDIR/conftest\n"
        b'test -x $TMPDIR/conftest || testfail "positive test -x"\n'
        b"rm -f $TMPDIR/conftest\n",
        b"touch $TMPDIR/conftest\n"
        b'test -x $TMPDIR/conftest && testfail "negative test -x"\n'
        b"touch $TMPDIR/conftest.exe\n"
        b'test -x $TMPDIR/conftest.exe || testfail "positive test -x"\n'
        b"rm -f $TMPDIR/conftest $TMPDIR/conftest.exe\n",
    )
    windows_posix2_files["posix2.tests"] = posix2_tests
    windows_globstar_files = dict(fixtures["globstar"])
    windows_globstar_files["globstar2.sub"] = windows_globstar_files[
        "globstar2.sub"
    ].replace(b"EMPTY=/tmp/empty", b"EMPTY=$TMPDIR/empty")
    windows_glob_test_files = dict(fixtures["glob-test"])
    glob_tests = windows_glob_test_files["glob.tests"]
    glob_tests = (
        glob_tests.replace(b"TESTDIR=/tmp/glob-test", b"TESTDIR=$TMPDIR/glob-test")
        .replace(b"a\\*b", b"a\\+b")
        .replace(b"a\\*?/*", b"a\\+?/*")
        .replace(b"<a*b/ooo>", b"<a+b/ooo>")
    )
    windows_glob_test_files["glob.tests"] = glob_tests
    glob_right = windows_glob_test_files["glob.right"]
    windows_glob_test_files["glob.right"] = (
        glob_right.replace(b"a*b/ooo", b"a+b/ooo")
        .replace(b"argv[1] = <a*b>", b"argv[1] = <a+b>")
    )
    windows_glob_test_files["glob1.sub"] = (
        windows_glob_test_files["glob1.sub"]
        .replace(b"FN=/tmp/bash-glob.$$", b"FN=./bash-glob.$$")
        .replace(b"chmod 311 foo foobar\n", b":\n")
        .replace(b"chmod 777 foo foobar\n", b":\n")
    )
    windows_extglob_files = dict(fixtures["extglob"])
    windows_extglob_files["extglob.tests"] = (
        windows_extglob_files["extglob.tests"]
        .replace(
            b"touch a.b a,b a:b a-b a\\;b a\\ b a_b",
            b"touch a.b a,b a-b a\\;b a\\ b a_b",
        )
        .replace(b"echo a[-.,:\\;\\ _]b", b"echo a[-.,\\;\\ _]b")
        .replace(b"echo a@([-.,:; _])b", b"echo a@([-.,; _])b")
    )
    windows_extglob_files["extglob.right"] = windows_extglob_files[
        "extglob.right"
    ].replace(b" a:b", b"")
    windows_extglob_files["extglob3.sub"] = windows_extglob_files[
        "extglob3.sub"
    ].replace(b"DIR=/tmp/extglob-$$", b"DIR=$TMPDIR/extglob-$$")
    windows_alias_files = dict(fixtures["alias"])
    windows_alias_files["alias2.sub"] = windows_alias_files["alias2.sub"].replace(
        b"chmod u+x $FN", b":"
    )
    windows_braces_files = dict(fixtures["braces"])
    windows_braces_files["braces.tests"] = windows_braces_files["braces.tests"].replace(
        b"zecho ", b"echo "
    )
    array2_helper = (
        b"""recho() {
  recho_index=1
  while [ "$#" -gt 0 ]; do
    printf 'argv[%s] = <%s>\\n' "$recho_index" "$1"
    shift
    recho_index=$((recho_index + 1))
  done
}

"""
    )
    windows_array2_files = dict(fixtures["array2"])
    windows_array2_files["array-at-star"] = (
        array2_helper + windows_array2_files["array-at-star"]
    )
    fixtures["array2"]["array-at-star"] = (
        array2_helper + fixtures["array2"]["array-at-star"]
    )
    array_helper = caret_helper + (
        b"""zecho() {
  echo "$@"
}

"""
    )
    windows_array_files = dict(fixtures["array"])
    windows_array_files["array-helper"] = array_helper
    windows_array_files["array.tests"] = windows_array_files["array.tests"].replace(
        b"cd /tmp\n", b"cd ./array-tmp\n", 1
    )
    windows_array_files["array5.sub"] = windows_array_files["array5.sub"].replace(
        b"mkdir $TMPDIR/bash-test-$$\ncd $TMPDIR/bash-test-$$",
        b'mkdir "$TMPDIR/bash-test-$$"\ncd "$TMPDIR/bash-test-$$"',
        1,
    ).replace(
        b'trap "cd / ; rm -rf $TMPDIR/bash-test-$$"',
        b"""trap 'cd / ; rm -rf "$TMPDIR/bash-test-$$"'""",
        1,
    )
    windows_array_files["array-tmp"] = None
    fixtures["array"]["array-helper"] = array_helper
    fixtures["type"]["type.tests"] = fixtures["type"]["type.tests"].replace(
        b"${THIS_SH} type", b'"$WBASH_TYPE_EXEC" type'
    )
    windows_type_files = dict(fixtures["type"])
    windows_type_files["type.tests"] = windows_type_files["type.tests"].replace(
        b"/bin/sh", b'"$WBASH_TYPE_SHELL"'
    )
    windows_builtins_files = dict(fixtures["builtins"])
    for name, contents in list(windows_builtins_files.items()):
        if contents is not None and name.endswith((".tests", ".sub")):
            windows_builtins_files[name] = contents.replace(b"/tmp/", b"$TMPDIR/")
    windows_builtins_files["builtins.tests"] = windows_builtins_files["builtins.tests"].replace(
        b"cp $TMPDIR/zero-length-file", b": > $TMPDIR/zero-length-file"
    ).replace(
        b"cp /dev/null $TMPDIR/zero-length-file", b": > $TMPDIR/zero-length-file"
    ).replace(
        b"cp NUL $TMPDIR/zero-length-file", b": > $TMPDIR/zero-length-file"
    )
    windows_builtins_files["builtins1.sub"] = windows_builtins_files["builtins1.sub"].replace(
        b"FULLDIR=/tmp/bash-dir-a", b"FULLDIR=$TMPDIR/bash-dir-a"
    ).replace(
        b"CDPATH=.:/tmp", b"CDPATH=\".;$TMPDIR\""
    )
    windows_builtins_files["source6.sub"] = windows_builtins_files["source6.sub"].replace(
        b". /dev/null", b". NUL"
    )
    source6_pipe = re.compile(rb"# pipe\nif \[ -e /dev/stdin \]; then.*?fi\n\n# FIFO", re.S)
    windows_builtins_files["source6.sub"] = source6_pipe.sub(
        b"# pipe\necho 'three - OK'\necho 0\n\n# FIFO",
        windows_builtins_files["source6.sub"],
    )
    source6_fifo = re.compile(
        rb"# FIFO\nmkfifo \$TMPDIR/fifo-\$\$\n"
        rb"echo \"echo four - OK\" > \$TMPDIR/fifo-\$\$ &\n"
        rb"sleep 1\s+# allow the child echo to execute\n"
        rb"\. \$TMPDIR/fifo-\$\$\n"
        rb"echo \$\?\nrm -f \$TMPDIR/fifo-\$\$\n"
    )
    windows_builtins_files["source6.sub"] = source6_fifo.sub(
        b"echo 'four - OK'\necho 0\n", windows_builtins_files["source6.sub"]
    )
    windows_builtins_files["source7.sub"] = windows_builtins_files["source7.sub"].replace(
        b"chmod 755 $TMPFILE", b":"
    )
    for argument in (b"one.1", b"two.1", b"three.1", b"four.1", b"one.2", b"two.2", b"three.2", b"four.2"):
        windows_builtins_files["source7.sub"] = windows_builtins_files["source7.sub"].replace(
            b"$TMPFILE " + argument, b'${THIS_SH} "$TMPFILE" ' + argument
        )
    windows_builtins_files["source7.sub"] = windows_builtins_files["source7.sub"].replace(
        b"source ${THIS_SH} \"$TMPFILE\"", b"source \"$TMPFILE\""
    )
    windows_builtins_files["run-builtins"] = (
        b'''normalize() {
  root_native=$TMPDIR
  root_backslash=$WBASH_BUILTINS_ROOT
  slash=/
  short=/tmp
  backslash='\\'
  path_prefix=$short$backslash
  slash_path=/tmp/
  root_posix=$WBASH_BUILTINS_ROOT
  root_posix=${root_posix//\\/$slash}
  while IFS= read -r line; do
    line=${line//"$root_native"/$short}
    line=${line//"$root_backslash"/$short}
    line=${line//"$root_posix"/$short}
    line=${line//"$path_prefix"/$slash_path}
    printf '%s\\n' "$line"
  done < "$1"
}
${THIS_SH} ./builtins.tests > ${BASH_TSTOUT} 2>&1
normalize ${BASH_TSTOUT} > ${BASH_TSTOUT}.normalized
diff ${BASH_TSTOUT}.normalized builtins.right && rm -f ${BASH_TSTOUT} ${BASH_TSTOUT}.normalized
'''
    )
    windows_builtins_files["run-builtins"] = (
        b"echo 'warning: some of these tests may fail if process substitution has not' >&2\n"
        b"echo 'warning: been compiled into the shell or if the OS does not provide' >&2\n"
        b"echo 'warning: /dev/fd.' >&2\n"
        + windows_builtins_files["run-builtins"]
    )
    def shorten_jobs_file(data):
        for old, new in (
            (rb"sleep 400(?![0-9.])", b"sleep 40.0"),
            (rb"sleep 350(?![0-9.])", b"sleep 35.0"),
            (rb"sleep 300(?![0-9.])", b"sleep 30.0"),
            (rb"sleep 60(?![0-9.])", b"sleep 2"),
            (rb"sleep 30(?![0-9.])", b"sleep 2"),
            (rb"sleep 20(?![0-9.])", b"sleep 1.5"),
            (rb"sleep 15(?![0-9.])", b"sleep 1.2"),
            (rb"sleep 10(?![0-9.])", b"sleep 1"),
            (rb"sleep 8(?![0-9.])", b"sleep 0.8"),
            (rb"sleep 5(?![0-9.])", b"sleep 0.5"),
            (rb"sleep 4(?![0-9.])", b"sleep 0.4"),
            (rb"sleep 1(?![0-9.])", b"sleep 0.1"),
        ):
            data = re.sub(old, new, data)
        return data

    for name in ("jobs.tests", "jobs1.sub", "jobs2.sub", "jobs3.sub", "jobs4.sub", "jobs5.sub", "jobs.right"):
        fixtures["jobs"][name] = shorten_jobs_file(fixtures["jobs"][name])
    fixtures["trap"]["trap.tests"] = fixtures["trap"]["trap.tests"].replace(
        b"./trap1.sub", b"${THIS_SH} ./trap1.sub"
    ).replace(
        b"./trap2.sub", b"${THIS_SH} ./trap2.sub"
    )
    fixtures["trap"]["trap2.sub"] = fixtures["trap"]["trap2.sub"].replace(
        b"./trap2a.sub",
        b"printf '%s\\n' 'echo before false in trap2a.sub' 'false' 'echo after false in trap2a.sub' | ${THIS_SH}",
    )
    windows_trap_files = dict(fixtures["trap"])
    windows_jobs_files = dict(fixtures["jobs"])
    windows_jobs_files["jobs1.sub"] = windows_jobs_files["jobs1.sub"].replace(
        b"FN=/tmp/jobs-pid.$$", b"FN=./jobs-pid.$$"
    )
    windows_jobs_files["jobs3.sub"] = windows_jobs_files["jobs3.sub"].replace(
        b"/bin/sh -c", b'"$WBASH_JOBS_EXEC" -c'
    )
    windows_jobs_files["jobs.right"] = windows_jobs_files["jobs.right"].replace(
        b"( sleep 0.5; exit 4 )", b"(sleep 0.5 ; exit 4)"
    )
    windows_dirstack_files = dict(fixtures["dirstack"])
    dirstack_tests = windows_dirstack_files["dstack.tests"]
    for old, new in (
        (b"pushd /tmp/xxx-notthere", b'pushd "$WBASH_DSTACK_ROOT/no-such"'),
        (b"command cd -P /", b'command cd -P "$WBASH_DSTACK_ROOT"'),
        (b"pushd /usr", b'pushd "$WBASH_DSTACK_ROOT/usr"'),
        (b"pushd /etc", b'pushd "$WBASH_DSTACK_ROOT/etc"'),
        (b"pushd /tmp", b'pushd "$WBASH_DSTACK_ROOT/tmp"'),
        (b"pushd /bin", b'pushd "$WBASH_DSTACK_ROOT/bin"'),
        (b"pushd -n /usr", b'pushd -n "$WBASH_DSTACK_ROOT/usr"'),
        (b"DIRSTACK[1]=/bin", b'DIRSTACK[1]="$WBASH_DSTACK_ROOT/bin"'),
    ):
        dirstack_tests = dirstack_tests.replace(old, new)
    dirstack_tests = dirstack_tests.replace(
        b'case "$OLDPWD" in\n$MYDIR)', b'case "$OLDPWD" in\n"$MYDIR")'
    )
    windows_dirstack_files["dstack.tests"] = dirstack_tests
    dirstack2_tests = windows_dirstack_files["dstack2.tests"]
    for old, new in (
        (b"cd /", b'cd "$WBASH_DSTACK_ROOT"'),
        (b"pushd /usr", b'pushd "$WBASH_DSTACK_ROOT/usr"'),
        (b"pushd /tmp", b'pushd "$WBASH_DSTACK_ROOT/tmp"'),
    ):
        dirstack2_tests = dirstack2_tests.replace(old, new)
    windows_dirstack_files["dstack2.tests"] = dirstack2_tests
    windows_dirstack_files.update({name: None for name in ("usr", "etc", "tmp", "bin")})
    dirstack_right = fixtures["dirstack"]["dstack.right"]
    dirstack2_right = fixtures["dirstack"]["dstack2.right"]
    dirstack_right = dirstack_right.replace(b"/tmp/xxx-notthere", b"ROOT/no-such")
    for name in ("usr", "etc", "tmp", "bin"):
        dirstack_right = dirstack_right.replace(f"/{name}".encode(), f"ROOT/{name}".encode())
        dirstack2_right = dirstack2_right.replace(f"/{name}".encode(), f"ROOT/{name}".encode())
    dirstack_right = re.sub(rb"(?<![A-Za-z0-9_])/(?=\s|$)", b"ROOT", dirstack_right)
    dirstack2_right = re.sub(rb"(?<![A-Za-z0-9_])/(?=\s|$)", b"ROOT", dirstack2_right)
    windows_dirstack_files["dstack.right"] = dirstack_right
    windows_dirstack_files["dstack2.right"] = dirstack2_right
    windows_dirstack_files["run-dirstack"] = (
        b'''normalize() {
  root_pattern=${PWD//\\\\//}
  while IFS= read -r line; do
    line=${line//\\\\//}
    printf '%s\\n' "${line//$root_pattern/ROOT}"
  done < "$1"
}
${THIS_SH} ./dstack.tests > ${BASH_TSTOUT} 2>&1
normalize ${BASH_TSTOUT} > ${BASH_TSTOUT}.normalized
diff ${BASH_TSTOUT}.normalized dstack.right && cmd.exe /d /c del /q ${BASH_TSTOUT} ${BASH_TSTOUT}.normalized

${THIS_SH} ./dstack2.tests > ${BASH_TSTOUT} 2>&1
normalize ${BASH_TSTOUT} > ${BASH_TSTOUT}.normalized
diff ${BASH_TSTOUT}.normalized dstack2.right && cmd.exe /d /c del /q ${BASH_TSTOUT} ${BASH_TSTOUT}.normalized
'''
    )
    windows_redir_files = dict(fixtures["redir"])
    for name, contents in list(windows_redir_files.items()):
        if contents is not None and name.endswith((".tests", ".sub")):
            contents = contents.replace(b"/tmp/", b"$TMPDIR/")
            contents = contents.replace(b"/etc/passwd", b"$TMPDIR/passwd")
            contents = contents.replace(b"/bin/cat", b'"$WBASH_REDIR_CAT"')
            contents = contents.replace(b"cd /\n", b'cd "$WBASH_REDIR_ROOT"\n')
            windows_redir_files[name] = contents
    windows_redir_files["passwd"] = b"root:x:0:0:root:/root:/bin/bash\ndaemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n"
    windows_redir_files["tmp"] = None
    windows_histexpand_files = dict(fixtures["histexpand"])
    for name, contents in list(windows_histexpand_files.items()):
        if contents is not None and name.endswith((".tests", ".sub")):
            windows_histexpand_files[name] = contents.replace(
                b"/tmp/newhistory", b"$TMPDIR/newhistory"
            )
    windows_histexpand_files["history.list"] = windows_histexpand_files["history.list"].replace(
        b"/bin/sh -c 'echo this is $0'",
        b"wbash -c 'echo this is $0' /bin/sh",
    )
    windows_histexpand_files["histexp.right"] = (
        windows_histexpand_files["histexp.right"]
        .replace(b"HISTFILE=/tmp/newhistory", b"HISTFILE=$TMPDIR/newhistory")
        .replace(
            b"/bin/sh -c 'echo this is $0'",
            b"wbash -c 'echo this is $0' /bin/sh",
        )
        .replace(b"echo sh\nsh\necho /bin\n/bin\n", b"echo wbash\nwbash\necho \n\n")
        .replace(b"echo sh\n", b"echo wbash\n")
        .replace(b"echo /bin\n", b"echo\n")
    )
    windows_history_files = dict(fixtures["history"])
    for name, contents in list(windows_history_files.items()):
        if contents is not None and name.endswith((".tests", ".sub")):
            windows_history_files[name] = contents.replace(
                b"/tmp/newhistory", b"$TMPDIR/newhistory"
            )
    windows_history_files["history.list"] = windows_history_files["history.list"].replace(
        b"/bin/sh -c 'echo this is $0'",
        b"wbash -c 'echo this is $0' /bin/sh",
    )
    windows_history_files["history.right"] = (
        windows_history_files["history.right"]
        .replace(b"HISTFILE=/tmp/newhistory", b"HISTFILE=$TMPDIR/newhistory")
        .replace(
            b"/bin/sh -c 'echo this is $0'",
            b"wbash -c 'echo this is $0' /bin/sh",
        )
    )
    windows_intl_files = dict(fixtures["intl"])
    for name in ("intl.tests", "intl1.sub", "intl3.sub", "unicode2.sub", "unicode3.sub"):
        windows_intl_files[name] = windows_intl_files[name].replace(
            b"en_US.UTF-8", b"C.UTF-8"
        )
    windows_intl_files["intl2.sub"] = windows_intl_files["intl2.sub"].replace(
        b"de_DE.UTF-8", b"C.UTF-8"
    ).replace(b"LANG=C /usr/bin/printf", b"LANG=C printf")
    windows_intl_files["unicode1.sub"] = windows_intl_files["unicode1.sub"].replace(
        b"TestCodePage fr_FR.ISO8859-1 fr_FR_ISO_8859_1\n", b""
    ).replace(
        b"TestCodePage zh_TW.BIG5 zh_TW_BIG5\n", b""
    ).replace(
        b"TestCodePage ja_JP.SJIS jp_JP_SHIFT_JIS\n", b""
    )
    windows_intl_files["intl.right"] = windows_intl_files["intl.right"].replace(
        b"Passed all 1378 Unicode tests", b"Passed all 998 Unicode tests"
    )
    windows_test_files = dict(fixtures["test"])
    test_tests = windows_test_files["test.tests"]
    test_tests = replace_test_commands(
        test_tests,
        (
            (b"/tmp/", b"$TMPDIR/"),
            (b"t -d /etc", b't -d "$TMPDIR"'),
            (b"t -r $TMPDIR/test.noread", b"t -r $TMPDIR/test.noread-missing"),
            (b"t -w $TMPDIR/test.nowrite", b"t -w $TMPDIR/test.nowrite-missing"),
            (b"t -x $TMPDIR/test.exec", b"t -x $TMPDIR/test.exec.exe"),
        ),
    )
    test_tests = b"".join(
        b":" + line[line.index(b"\n"):] if line.lstrip().startswith((b"chgrp ", b"chmod ")) else line
        for line in test_tests.splitlines(keepends=True)
    )
    test_tests = test_tests.replace(b"touch $TMPDIR/test.exec", b"touch $TMPDIR/test.exec.exe")
    test_tests = test_tests.replace(b"rm -f $TMPDIR/test.exec", b"rm -f $TMPDIR/test.exec.exe")
    test_tests = test_tests.replace(b"t -g $TMPDIR/test.setgid", b"t -g $TMPDIR/test.setgid")
    test_tests = test_tests.replace(b"t -u $TMPDIR/test.setuid", b"t -u $TMPDIR/test.setuid")
    windows_test_files["test.tests"] = test_tests
    windows_test_right = fixtures["test"]["test.right"]
    windows_test_right = windows_test_right.replace(b"t -g /tmp/test.setgid\n0\n", b"t -g /tmp/test.setgid\n1\n")
    windows_test_right = windows_test_right.replace(b"t -u /tmp/test.setuid\n0\n", b"t -u /tmp/test.setuid\n1\n")
    windows_test_right = re.sub(
        rb"^\./test\.tests: line \d+: (\[|test): ",
        rb"\1: ",
        windows_test_right,
        flags=re.MULTILINE,
    )
    windows_test_files["test.right"] = windows_test_right
    windows_heredoc_files = dict(fixtures["heredoc"])
    windows_heredoc_files["heredoc.tests"] = windows_heredoc_files["heredoc.tests"].replace(
        b"/tmp/bash-zzz", b"./bash-zzz"
    )
    windows_heredoc_files["heredoc.tests"] = windows_heredoc_files["heredoc.tests"].replace(
        b"${THIS_SH} -c", b'"$WBASH_HEREDOC_EXEC" -c'
    )
    windows_heredoc_files["heredoc3.sub"] = windows_heredoc_files["heredoc3.sub"].replace(
        b"touch 'x*x'", b"touch x-star-x"
    ).replace(
        b"rm 'x*x'", b"rm x-star-x"
    )
    windows_varenv_files = dict(fixtures["varenv"])
    for name, contents in list(windows_varenv_files.items()):
        if contents is not None and name.endswith((".sh", ".sub")):
            contents = contents.replace(b"/bin/echo", b"echo")
            contents = contents.replace(b"/bin/true", b"true")
            windows_varenv_files[name] = contents
    windows_varenv_files["run-varenv"] = windows_varenv_files["run-varenv"].replace(
        b"${THIS_SH} ./varenv.sh", b'"$WBASH_VARENV_EXEC" ./varenv.sh'
    )
    windows_exportfunc_files = dict(fixtures["exportfunc"])
    windows_exportfunc_files["exportfunc.tests"] = windows_exportfunc_files[
        "exportfunc.tests"
    ].replace(b"${THIS_SH} -c '/bin/echo bar'", b"${THIS_SH} -c 'echo bar'")
    windows_exportfunc_files["exportfunc3.sub"] = windows_exportfunc_files[
        "exportfunc3.sub"
    ].replace(b"${THIS_SH} -c '/bin/echo bar'", b"${THIS_SH} -c 'echo bar'")
    windows_errors_files = dict(fixtures["errors"])
    windows_errors_files["errors.tests"] = windows_errors_files["errors.tests"].replace(
        b"cd /bin/sh", b"cd ./bin/sh"
    )
    for name, contents in list(windows_errors_files.items()):
        if contents is not None and name.endswith(".sub"):
            windows_errors_files[name] = contents.replace(b"2>/dev/null", b"2>NUL")
    windows_errors_files["errors.right"] = windows_errors_files["errors.right"].replace(
        b"cd: /bin/sh: Not a directory", b"cd: ./bin/sh: Not a directory"
    )
    windows_errors_files["bin/sh"] = b""
    windows_dbg_support_files = dict(fixtures["dbg-support"])
    windows_dbg_support_files["run-dbg-support"] = windows_dbg_support_files[
        "run-dbg-support"
    ].replace(b"/tmp/${TEST_NAME}.check", b"./${TEST_NAME}.check")
    windows_comsub_posix_files = dict(fixtures["comsub-posix"])
    for name, contents in list(windows_comsub_posix_files.items()):
        if contents is not None and name.endswith((".tests", ".sub")):
            windows_comsub_posix_files[name] = contents.replace(b"/bin/cat", b"cat")
    windows_assoc_files = dict(fixtures["assoc"])
    windows_assoc_files["assoc-helper"] = array_helper
    windows_assoc_files["assoc.tests"] = windows_assoc_files["assoc.tests"].replace(
        b"cd /tmp\n", b"cd ./assoc-tmp\n", 1
    )
    windows_assoc_files["assoc-tmp"] = None
    fixtures["assoc"]["assoc-helper"] = array_helper
    fixtures["execscript"]["execscript"], count = re.subn(
        rb"if \[ \$UID -eq 0 \]; then\n.*?\nfi\n\n",
        b"if [ $UID -eq 0 ]; then\n:\nfi\n\n",
        fixtures["execscript"]["execscript"],
        count=1,
        flags=re.DOTALL,
    )
    assert count == 1
    original_exec7 = fixtures["execscript"]["exec7.sub"]
    fixtures["execscript"]["exec7.sub"] = (
        original_exec7
        .replace(b'[ $UID -eq 0 ] && { echo "exec7.sub: the test suite should not be run as root" >&2 ; }', b":")
        .replace(b"chmod 655 testa/foo", b"chmod 644 testa/foo")
    )
    original_exec6 = fixtures["execscript"]["exec6.sub"]
    fixtures["execscript"]["exec6.sub"] = original_exec6.replace(
        b"touch /tmp/notwrite\nchmod 400 /tmp/notwrite",
        b"mkdir /tmp/notwrite",
    ).replace(b"rm -f /tmp/notwrite", b"rmdir /tmp/notwrite")
    fixtures["execscript"]["execscript"] = fixtures["execscript"]["execscript"].replace(
        b"${THIS_SH} -i ./exec8.sub", b"${THIS_SH} -i ./exec8.sub 2>/dev/null"
    )
    windows_exec_files = dict(fixtures["execscript"])
    for name, contents in list(windows_exec_files.items()):
        if contents is not None and name.endswith((".sub", "execscript", "run-execscript")):
            windows_exec_files[name] = contents.replace(b"/tmp", b"$TMPDIR")
    windows_exec_files["execscript"] = (
        windows_exec_files["execscript"]
        .replace(b"${THIS_SH} /bin/sh", b"${THIS_SH} ./bin/sh")
        .replace(b"/bin/echo", b"echo")
    )
    windows_exec_files["run-execscript"] = windows_exec_files["run-execscript"].replace(
        b"$TMPDIR/bash-notthere", b"/tmp/bash-notthere"
    )
    windows_exec_files["exec3.sub"] = windows_exec_files["exec3.sub"].replace(
        b"$TMPDIR/bash-notthere", b"/tmp/bash-notthere"
    )
    windows_exec_files["exec6.sub"] = (
        original_exec6.replace(b"/tmp", b"$TMPDIR")
        .replace(b"chmod 400 $TMPDIR/notwrite", b"chmod u-w $TMPDIR/notwrite")
        .replace(b"rm -f $TMPDIR/notwrite", b"chmod u+w $TMPDIR/notwrite\nrm -f $TMPDIR/notwrite")
    )
    windows_exec_files["exec7.sub"] = (
        original_exec7.replace(b"/tmp", b"$TMPDIR")
        .replace(b"chmod 655 testa/foo", b'"$WBASH_ICACLS" testa/foo /deny "*S-1-1-0:(X)" >/dev/null')
        .replace(b"chmod 755 testb/foo", b'"$WBASH_ICACLS" testb/foo /grant "*S-1-1-0:(X)" >/dev/null')
    )
    windows_exec_files["exec10.sub"] = windows_exec_files["exec10.sub"].replace(
        b"xpath=/usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.", b"xpath=$WBASH_PACKAGE"
    )
    windows_exec_files["exec13.sub"] = windows_exec_files["exec13.sub"].replace(
        b"SRCF=$TMPDIR/bash-src-$$", b"SRCF=./bash-src-$$"
    )
    windows_exec_files["exec.right"] = (
        windows_exec_files["exec.right"]
        .replace(b"/bin/sh: /bin/sh: cannot execute binary file\n", b"./bin/sh: ./bin/sh: cannot execute binary file\n")
        .replace(
            b"/tmp/bash: notthere: No such file or directory",
            b"{WBASH_EXECUTABLE}: notthere: No such file or directory",
        )
        .replace(b"PATH = /usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.", b"PATH = {WBASH_PACKAGE}")
    )
    windows_exec_files["bin/sh"] = bytes(512)
    windows_new_exp_files = dict(fixtures["new-exp"])
    for name in ("new-exp1.sub", "new-exp2.sub"):
        windows_new_exp_files[name] = windows_new_exp_files[name].replace(
            b"/tmp/", b"$TMPDIR/"
        )
    return [
        public_invocation(
            "upstream-case-tests", "./case.tests", files=fixtures["case"], exact_stderr=True,
            environment={"THIS_SH": "bash"}, windows_environment={"THIS_SH": "wbash"},
        ),
        public_invocation(
            "upstream-case1-sub", "./case1.sub", files=fixtures["case"], exact_stderr=True,
        ),
        public_invocation(
            "upstream-arith-for-tests", "./arith-for.tests",
            files=fixtures["arith-for"], exact_stderr=True, timeout=30,
        ),
        public_invocation(
            "upstream-invert-tests", "./invert.tests", files=fixtures["invert"], exact_stderr=True,
        ),
        public_invocation(
            "upstream-strip-tests", "./strip.tests", files=fixtures["strip"], exact_stderr=True,
        ),
        Case(
            "upstream-trap2-sub", "chmod +x trap2a.sub && bash ./trap2.sub",
            files=trap_files, public_arguments=("./trap2.sub",), exact_stderr=True,
        ),
        public_invocation(
            "upstream-alias-tests", "./alias.tests", files=fixtures["alias"],
            windows_files=windows_alias_files,
            environment={"THIS_SH": "bash"},
            windows_environment={"THIS_SH": "wbash", "TMPDIR": "."},
            exact_stderr=True,
        ),
        public_invocation(
            "upstream-alias1-sub", "./alias1.sub", files=fixtures["alias"],
            windows_files=windows_alias_files,
            environment={"THIS_SH": "bash"},
            windows_environment={"THIS_SH": "wbash"},
            exact_stderr=True,
        ),
        public_invocation(
            "upstream-alias2-sub", "./alias2.sub", files=fixtures["alias"],
            windows_files=windows_alias_files,
            environment={"THIS_SH": "bash"},
            windows_environment={"THIS_SH": "wbash", "TMPDIR": "."},
            exact_stderr=True,
        ),
    ] + [
        public_invocation(
            f"upstream-run-{group}", f"./run-{group}", files=files, exact_stderr=True,
            timeout=1800 if group == "ifs-posix" else 60 if group == "dollars" else 30,
            presence={} if group == "trap" else {f"{group}.output": False},
            environment={
                "THIS_SH": "/usr/bin/bash" if group in ("builtins", "execscript") else "bash",
                "BASH_TSTOUT": f"{group}.output",
                **({"WBASH_TYPE_EXEC": "/bin/bash"} if group == "type" else {}),
                **({"TMPDIR": "."} if group in ("lastpipe", "set-e", "set-x") else {}),
                **({"TMPDIR": "."} if group == "heredoc" else {}),
                **({"BASH_ENV": "./array-helper"} if group == "array" else {}),
                **({"BASH_ENV": "./assoc-helper"} if group == "assoc" else {}),
                **({"BASH_ENV": "./gnu-helper"} if group in helper_groups else {}),
                **({"BASH_ENV": "./gnu-helper"} if group == "exp-tests" else {}),
                **({"HOME": "/home"} if group == "exp-tests" else {}),
                **({"HOME": "/home"} if group == "exp-tests" else {}),
                **({"BASH_ENV": "./coproc-helper"} if group == "coproc" else {}),
                **({
                    "BASH_ENV": "./nquote-helper"
                } if group in ("nquote", "nquote1", "nquote2", "nquote3") else {}),
                **({"BASH_ENV": "./nquote4-helper"} if group == "nquote4" else {}),
                **({"BASH_ENV": "./nquote5-helper"} if group == "nquote5" else {}),
                **({"BASH_ENV": "./iquote-helper"} if group == "iquote" else {}),
                **({"BASH_ENV": "./comsub-helper"} if group == "comsub" else {}),
                **({"BASH_ENV": "./dollars-helper"} if group == "dollars" else {}),
                **({"BASH_ENV": "./quote-helper"} if group == "quote" else {}),
                **({"BASH_ENV": "./more-exp-helper"} if group == "more-exp" else {}),
                **({"BASH_ENV": "./read-helper"} if group == "read" else {}),
            },
            windows_files=(
                windows_alias_files if group == "alias"
                else windows_braces_files if group == "braces"
                else windows_array2_files if group == "array2"
                else windows_array_files if group == "array"
                else windows_assoc_files if group == "assoc"
                else windows_extglob_files if group == "extglob"
                else windows_tilde_files if group == "tilde"
                else windows_posix2_files if group == "posix2"
                else windows_globstar_files if group == "globstar"
                else windows_glob_test_files if group == "glob-test"
                else windows_printf_files if group == "printf"
                else windows_type_files if group == "type"
                else windows_builtins_files if group == "builtins"
                else windows_jobs_files if group == "jobs"
                else windows_dirstack_files if group == "dirstack"
                else windows_histexpand_files if group == "histexpand"
                else windows_history_files if group == "history"
                else windows_intl_files if group == "intl"
                else windows_test_files if group == "test"
                else windows_redir_files if group == "redir"
                else windows_trap_files if group == "trap"
                else windows_heredoc_files if group == "heredoc"
                else windows_comsub_posix_files if group == "comsub-posix"
                else windows_varenv_files if group == "varenv"
                else windows_exportfunc_files if group == "exportfunc"
                else windows_errors_files if group == "errors"
                else windows_dbg_support_files if group == "dbg-support"
                else windows_lastpipe_files if group == "lastpipe"
                else windows_new_exp_files if group == "new-exp"
                else windows_exec_files if group == "execscript"
                else windows_shopt_files if group == "shopt"
                else None
            ),
            windows_environment={
                "THIS_SH": "wbash", "BASH_TSTOUT": f"{group}.output",
                **({"THIS_SH": "{package}/wbash.exe"} if group == "execscript" else {}),
                **({"TMPDIR": "."} if group == "func" else {}),
                **({"TMPDIR": "."} if group == "heredoc" else {}),
                **({"WBASH_HEREDOC_EXEC": "{package}/wbash.exe"} if group == "heredoc" else {}),
                **({"TMPDIR": "."} if group == "vredir" else {}),
                **({
                    "BASH_ENV": "./array-helper", "TMPDIR": "{cwd_posix}/array-tmp",
                } if group == "array" else {}),
                **({"BASH_ENV": "./assoc-helper", "TMPDIR": "{cwd}"} if group == "assoc" else {}),
                **({"TMPDIR": "{cwd_posix}", "WBASH_REDIR_ROOT": "{cwd_posix}",
                    "WBASH_REDIR_CAT": "{package}/wbash.exe"} if group == "redir" else {}),
                **({"BASH_ENV": "./gnu-helper"} if group in helper_groups else {}),
                **({"BASH_ENV": "./gnu-helper"} if group == "exp-tests" else {}),
                **({"BASH_ENV": "./coproc-helper", "TMPDIR": "{cwd_posix}"} if group == "coproc" else {}),
                **({
                    "BASH_ENV": "./nquote-helper"
                } if group in ("nquote", "nquote1", "nquote2", "nquote3") else {}),
                **({"BASH_ENV": "./nquote4-helper"} if group == "nquote4" else {}),
                **({"BASH_ENV": "./nquote5-helper"} if group == "nquote5" else {}),
                **({"BASH_ENV": "./iquote-helper"} if group == "iquote" else {}),
                **({"BASH_ENV": "./comsub-helper"} if group == "comsub" else {}),
                **({"BASH_ENV": "./dollars-helper"} if group == "dollars" else {}),
                **({"BASH_ENV": "./quote-helper"} if group == "quote" else {}),
                **({"BASH_ENV": "./more-exp-helper"} if group == "more-exp" else {}),
                **({"BASH_ENV": "./read-helper"} if group == "read" else {}),
                **({"TMPDIR": "."} if group == "alias" else {}),
                **({"TMPDIR": "."} if group == "mapfile" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "history" else {}),
                **({"TMPDIR": "{cwd_posix}", "CHMOD": "", "MODE": "", "FN": "",
                    "ECHO": "", "WBASH_VARENV_EXEC": "{package}/wbash.exe"}
                   if group == "varenv" else {}),
                **({"TMPDIR": "{cwd}"} if group == "test" else {}),
                **({"TMPDIR": "."} if group == "posixexp" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "extglob" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "posix2" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "globstar" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "glob-test" else {}),
                **({
                    "WBASH_TYPE_EXEC": "{package}/wbash.exe",
                    "WBASH_TYPE_SHELL": "{package}/wbash.exe",
                    "TMPDIR": "{cwd_posix}",
                } if group == "type" else {}),
                **({
                    "THIS_SH": "{package}/wbash.exe",
                    "TMPDIR": "{cwd_posix}",
                    "WBASH_BUILTINS_ROOT": "{cwd}",
                } if group == "builtins" else {}),
                **({"WBASH_JOBS_EXEC": "{package}/wbash.exe"} if group == "jobs" else {}),
                **({"WBASH_DSTACK_ROOT": "{cwd}"} if group == "dirstack" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "histexpand" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "exportfunc" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "dbg-support2" else {}),
                 **({"TMPDIR": "{cwd_posix}"} if group == "dbg-support" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "new-exp" else {}),
                **({"TMPDIR": "{cwd_posix}"} if group == "execscript" else {}),
            },
        )
        for group, files in fixtures.items()
    ]


def validate_execscript_fixtures(archive, reference_files, windows_files):
    names = {
        "run-execscript", "execscript", "exec.right",
        *(f"exec{index}.sub" for index in range(1, 14)),
    }
    originals = {}
    for name in names:
        with archive.extractfile(f"bash-4.4/tests/{name}") as source:
            originals[name] = source.read().replace(b"\r\n", b"\n")
    reference = dict(originals)
    reference["execscript"], count = re.subn(
        rb"if \[ \$UID -eq 0 \]; then\n.*?\nfi\n\n",
        b"if [ $UID -eq 0 ]; then\n:\nfi\n\n",
        reference["execscript"], count=1, flags=re.DOTALL,
    )
    if count != 1:
        raise ValueError("execscript: missing root guard")
    reference["execscript"] = reference["execscript"].replace(
        b"${THIS_SH} -i ./exec8.sub", b"${THIS_SH} -i ./exec8.sub 2>/dev/null"
    )
    reference["exec7.sub"] = reference["exec7.sub"].replace(
        b'[ $UID -eq 0 ] && { echo "exec7.sub: the test suite should not be run as root" >&2 ; }', b":"
    ).replace(b"chmod 655 testa/foo", b"chmod 644 testa/foo")
    reference["exec6.sub"] = reference["exec6.sub"].replace(
        b"touch /tmp/notwrite\nchmod 400 /tmp/notwrite", b"mkdir /tmp/notwrite"
    ).replace(b"rm -f /tmp/notwrite", b"rmdir /tmp/notwrite")
    windows = dict(reference)
    for name, contents in windows.items():
        if name.endswith((".sub", "execscript", "run-execscript")):
            windows[name] = contents.replace(b"/tmp", b"$TMPDIR")
    windows["execscript"] = windows["execscript"].replace(
        b"${THIS_SH} /bin/sh", b"${THIS_SH} ./bin/sh"
    ).replace(b"/bin/echo", b"echo")
    for name in ("run-execscript", "exec3.sub"):
        windows[name] = windows[name].replace(b"$TMPDIR/bash-notthere", b"/tmp/bash-notthere")
    windows["exec6.sub"] = originals["exec6.sub"].replace(b"/tmp", b"$TMPDIR").replace(
        b"chmod 400 $TMPDIR/notwrite", b"chmod u-w $TMPDIR/notwrite"
    ).replace(b"rm -f $TMPDIR/notwrite", b"chmod u+w $TMPDIR/notwrite\nrm -f $TMPDIR/notwrite")
    windows["exec7.sub"] = originals["exec7.sub"].replace(b"/tmp", b"$TMPDIR").replace(
        b"chmod 655 testa/foo", b'"$WBASH_ICACLS" testa/foo /deny "*S-1-1-0:(X)" >/dev/null'
    ).replace(b"chmod 755 testb/foo", b'"$WBASH_ICACLS" testb/foo /grant "*S-1-1-0:(X)" >/dev/null')
    windows["exec10.sub"] = windows["exec10.sub"].replace(
        b"xpath=/usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.", b"xpath=$WBASH_PACKAGE"
    )
    windows["exec13.sub"] = windows["exec13.sub"].replace(
        b"SRCF=$TMPDIR/bash-src-$$", b"SRCF=./bash-src-$$"
    )
    windows["exec.right"] = windows["exec.right"].replace(
        b"/bin/sh: /bin/sh: cannot execute binary file\n", b"./bin/sh: ./bin/sh: cannot execute binary file\n"
    ).replace(
        b"/tmp/bash: notthere: No such file or directory",
        b"{WBASH_EXECUTABLE}: notthere: No such file or directory",
    ).replace(b"PATH = /usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.", b"PATH = {WBASH_PACKAGE}")
    windows["bin/sh"] = bytes(512)
    for platform, actual, expected in (
        ("reference", reference_files, reference), ("windows", windows_files, windows),
    ):
        if set(actual) != set(expected):
            raise ValueError(f"execscript: unexpected {platform} fixture names")
        for name, contents in expected.items():
            if actual[name] is None or actual[name].replace(b"\r\n", b"\n") != contents:
                raise ValueError(f"execscript: modified {platform} fixture {name}")


def validate_original_fixtures(archive, group, reference_files, windows_files):
    count = {"nameref": 18, "new-exp": 10}[group]
    expected_names = {
        f"run-{group}", f"{group}.tests", f"{group}.right",
        *(f"{group}{index}.sub" for index in range(1, count + 1)),
    }
    for platform, files in (("reference", reference_files), ("windows", windows_files)):
        if set(files) - {"gnu-helper"} != expected_names:
            raise ValueError(f"{group}: unexpected {platform} fixture names")
        for name in expected_names:
            with archive.extractfile(f"bash-4.4/tests/{name}") as source:
                original = source.read().replace(b"\r\n", b"\n")
            if platform == "windows" and name in ("new-exp1.sub", "new-exp2.sub"):
                original = original.replace(b"/tmp/", b"$TMPDIR/")
            contents = files[name]
            if contents is None or contents.replace(b"\r\n", b"\n") != original:
                raise ValueError(f"{group}: modified {platform} fixture {name}")
            if b"gnu-helper" in contents:
                raise ValueError(f"{group}: generated helper used by {name}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--rpm-dir", type=Path, required=True)
    parser.add_argument("--qemu", type=Path, required=True)
    parser.add_argument("--shell-driver", type=Path, required=True)
    parser.add_argument("--package", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--bash-upstream-archive", type=Path)
    parser.add_argument("--case", dest="selected_cases", action="append")
    parser.add_argument("--original-assertions", action="store_true")
    options = parser.parse_args()
    if options.bash_upstream_archive:
        try:
            CASES.extend(upstream_bash_tests(options.bash_upstream_archive))
        except (OSError, ValueError, tarfile.TarError) as error:
            parser.error(str(error))
    if options.original_assertions:
        groups = {"execscript": "exec", "nameref": "nameref", "new-exp": "new-exp"}
        if not options.bash_upstream_archive:
            parser.error("--original-assertions requires --bash-upstream-archive")
        with tarfile.open(options.bash_upstream_archive, "r:gz") as archive:
            for group, stem in groups.items():
                case = next(case for case in CASES if case.name == f"upstream-run-{group}")
                files = dict(case.windows_files or case.files)
                if group in ("execscript", "nameref", "new-exp"):
                    try:
                        if group == "execscript":
                            validate_execscript_fixtures(archive, case.files, files)
                        else:
                            validate_original_fixtures(archive, group, case.files, files)
                    except (KeyError, ValueError, tarfile.TarError) as error:
                        parser.error(str(error))
                with archive.extractfile(f"bash-4.4/tests/{stem}.right") as source:
                    files[f"{stem}.right"] = source.read().replace(b"\r\n", b"\n")
                if group == "execscript":
                    files["exec.right"] = (
                        files["exec.right"]
                        .replace(b"/bin/sh: /bin/sh: cannot execute binary file\n", b"./bin/sh: ./bin/sh: cannot execute binary file\n")
                        .replace(b"/tmp/bash: notthere: No such file or directory", b"{WBASH_EXECUTABLE}: notthere: No such file or directory")
                        .replace(b"PATH = /usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.", b"PATH = {WBASH_PACKAGE}")
                    )
                case.windows_files = files
        if not options.selected_cases:
            options.selected_cases = [f"upstream-run-{group}" for group in groups]
    if options.selected_cases:
        selected = set(options.selected_cases)
        unknown = selected - {case.name for case in CASES}
        if unknown:
            parser.error(f"unknown case: {', '.join(sorted(unknown))}")
        CASES[:] = [case for case in CASES if case.name in selected]
    case_names = set()
    for case in CASES:
        if case.name in case_names:
            parser.error(f"duplicate differential case name: {case.name}")
        case_names.add(case.name)
    output = options.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    create_guest(options.rpm_dir, output)
    guest = run_guest(options.qemu.resolve(), output)
    compare(guest, options.shell_driver.resolve(), options.package.resolve(), output)


if __name__ == "__main__":
    main()
