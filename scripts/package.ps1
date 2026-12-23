param([string]$OutputDirectory)

$ErrorActionPreference = 'Stop'

$workspace = Split-Path -Parent $PSScriptRoot
$targetDirectory = Join-Path $workspace 'target'
$architecture = 'x86_64-pc-windows-msvc'
$usingDefaultDirectory = -not $OutputDirectory
if ($usingDefaultDirectory) {
    $OutputDirectory = Join-Path $targetDirectory 'wbash-windows-x64'
}

cargo build --manifest-path (Join-Path $workspace 'Cargo.toml') --release --target $architecture --target-dir $targetDirectory --locked --bin wbash
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$executable = Join-Path $targetDirectory "$architecture/release/wbash.exe"
[IO.Directory]::CreateDirectory($outputDirectory) | Out-Null
$commands = 'cat', 'head', 'tail', 'grep', 'sed', 'awk',
            'cd', 'pwd', 'echo', 'printf', 'cut', 'sort', 'uniq',
            'wc', 'tr', 'tee', 'find', 'xargs', 'expr', 'seq', 'sleep', 'yes', 'date', 'env', 'uname', 'timeout', 'id', 'clear', 'pgrep', 'pkill', 'ssh', 'scp', 'watch', 'nohup', 'top', 'bc', 'jq',
            'ls', 'ps', 'touch', 'mkdir', 'rmdir', 'cp', 'mv', 'rm',
            'du', 'df', 'diff', 'sdiff', 'diff3', 'patch',
            'base32', 'base64', 'basename', 'cksum', 'comm', 'csplit',
            'dd', 'dirname', 'egrep', 'expand', 'fgrep', 'fmt', 'fold',
            'join', 'less', 'll', 'md5sum', 'mktemp', 'more', 'nl', 'od', 'paste', 'pr',
            'readlink', 'realpath', 'sha1sum', 'sha224sum', 'sha256sum',
            'sha384sum', 'sha512sum', 'shuf', 'split', 'sum', 'tac',
            'truncate', 'unexpand', 'cmp', 'rev',
            'gzip', 'gunzip', 'zcat', 'zgrep', 'tar', 'rename', 'which',
            'dos2unix', 'unix2dos', 'iconv', 'tree', 'stat', 'file',
            'zip', 'unzip', 'hexdump', 'strings', 'xxd', 'ln', 'install',
            'locate', 'updatedb', 'whereis',
            'bzip2', 'bunzip2', 'bzcat', 'xz', 'unxz', 'xzcat', 'zless', 'zmore', 'zipinfo', 'cpio',
            'chmod', 'chown', 'chgrp', 'chattr', 'lsattr', 'getfacl', 'setfacl',
            'getfattr', 'setfattr', 'shred', 'sync'
if ($usingDefaultDirectory) {
    foreach ($entry in $commands) {
        Remove-Item -LiteralPath (Join-Path $OutputDirectory "w$entry.exe") -Force -ErrorAction SilentlyContinue
    }
    foreach ($entry in 'wbash-pr.exe', 'wbash-test-driver.exe') {
        Remove-Item -LiteralPath (Join-Path $OutputDirectory $entry) -Force -ErrorAction SilentlyContinue
    }
}
foreach ($entry in @('wbash') + $commands) {
    Copy-Item -LiteralPath $executable -Destination (Join-Path $OutputDirectory "$entry.exe") -Force
}

Write-Output $OutputDirectory
