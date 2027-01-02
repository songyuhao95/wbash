# wbash 使用指南

wbash 是面向 Windows x64 的原生 Bash 兼容 Shell。它使用 Rust 和 Win32 API
实现 Shell 解析、变量状态、重定向、管道、作业和终端交互，不会把每条命令
简单转发给 PowerShell。

本指南介绍常用的安装、启动、脚本和 Windows 集成方式。命令的完整参数说明
以 `wbash --help`、`wbash <command> --help` 和发布包中的帮助文本为准。

## 安装与启动

### 发布包

解压 Windows x64 发布包后，将包含 `wbash.exe` 的目录加入 `PATH`，然后运行：

```powershell
wbash
```

wbash 会打开交互式终端。也可以直接执行命令字符串或脚本文件：

```powershell
wbash -c 'printf "hello %s\n" world'
wbash .\build.sh
wbash -- .\build.sh first second
```

脚本文件不要求 Unix 可执行位；在 Windows 上，明确传给 wbash 的文本脚本会按
Shell 脚本读取。脚本的 `$0` 是脚本路径，后续参数依次成为 `$1`、`$2` 等。

请将 Bash 脚本保存为 UTF-8、LF 换行。Windows 编辑器若默认保存为 CRLF，
回车可能被当作命令或参数的一部分；在编辑器中切换行尾为 LF 后重新运行。

### 从标准输入运行

使用 `-s` 或省略脚本路径即可从标准输入读取脚本：

```powershell
Get-Content .\build.sh -Raw | wbash -s first second
@'
printf 'stdin script: %s %s\n' "$1" "$2"
'@ | wbash -s one two
```

脚本模式会保留标准输入脚本中尚未读取的内容，供 `read` 和后续命令继续使用。

### 常用启动选项

- `-c command`：执行命令字符串。
- `-s`：从标准输入读取脚本。
- `-e`：未被条件结构处理的命令失败时退出。
- `-u`：展开未设置的参数时报告错误。
- `-x`：将展开后的命令写入跟踪输出。
- `-E`：让函数和子 Shell 继承 `ERR` trap。
- `--help`：显示启动帮助。

在 PowerShell 中，单引号字符串可以避免 PowerShell 提前展开 Bash 的
`$变量`。`-c` 后的第一个额外参数设置 Bash 的 `$0`，其余为位置参数：

```powershell
wbash -c 'printf "%s: %s\n" "$0" "$1"' report example
wbash -o pipefail -c 'false | true; printf "status=%s\n" "$?"'
```

在脚本中用 `set -o` 和 `shopt` 查看选项；用 `set +o pipefail`
或 `shopt -u name` 关闭对应选项。需要非交互运行时，可通过环境变量
`BASH_ENV` 指定启动文件；仅指向可信脚本，不要将不可信目录加入启动路径。

查看内建和工具的参数说明：

```bash
help
help read
read --help
grep --help
```

## Shell 基础

wbash 支持 Bash 风格的引号、变量、数组、函数、条件、循环、管道、重定向、
命令替换和进程替换。例如：

```bash
name="Windows Shell"
items=(one "two words" three)

for item in "${items[@]}"; do
    printf '<%s>\n' "$item"
done

if [[ -n $name ]]; then
    printf '%s\n' "$name"
fi
```

使用双引号包住参数扩展通常是最安全的写法。`${array[@]}` 在双引号中保留
数组元素边界，`${array[*]}` 则按 `IFS` 合并元素。

### 变量、数组和 nameref

标量变量使用普通赋值，索引数组使用括号初始化，关联数组使用 `declare -A`：

```bash
count=3
values=(zero one two)
declare -A colors=([red]=rouge [blue]=bleu)

declare -n selected=values
printf '%s\n' "${selected[1]}"
```

`declare -p name` 或 `typeset -p name` 可查看变量属性和值。`readonly`、`export`、
整数属性和 nameref 属性会按 Bash 规则参与赋值和子进程环境传递。

### 函数和脚本复用

函数在当前 Shell 中运行，可以修改当前 Shell 的变量和目录：

```bash
say() {
    printf 'hello, %s\n' "$1"
}

say wbash
```

使用 `source file` 或 `. file` 在当前 Shell 中读取另一个脚本；使用括号创建
子 Shell，使目录、变量和选项变更隔离：

```bash
source ./common.sh
(cd ./out && printf '%s\n' *)
```

## 输入输出

### 重定向和管道

wbash 支持标准的输入、输出、错误输出、here-document、here-string、文件描述符
复制和动态文件描述符：

```bash
printf '%s\n' hello > output.txt
cat < output.txt | tr a-z A-Z
read -r value <<< 'one line'
cat <<'EOF'
literal $value
EOF
```

`2>&1`、`&>` 等重定向按书写顺序生效。需要长期保存的动态描述符可以使用：

```bash
exec {output}>output.txt
printf 'saved\n' >&$output
exec {output}>&-
```

`shopt -s varredir_close` 可让命令结束时自动关闭动态描述符。

### 命令替换和进程替换

命令替换会移除结果末尾的换行，并在独立 Shell 状态中执行：

```bash
version=$(printf '%s\n' wbash)
printf 'version=%s\n' "$version"
```

`<(command)` 和 `>(command)` 可用于需要文件名参数的工具：

```bash
diff <(sort first.txt) <(sort second.txt)
printf '%s\n' data > >(tee copy.txt)
```

Windows 下进程替换使用 wbash 的命名管道适配层；消费者应尽快读取输入并正常
关闭描述符，避免让生产者一直等待未使用的管道。

## 错误处理和 trap

常用的错误处理选项包括 `set -e`、`set -u`、`set -o pipefail` 和 `set -x`：

```bash
set -euo pipefail
trap 'printf "failed: %s\n" "$BASH_COMMAND" >&2' ERR
trap 'printf "cleanup\n"' EXIT
```

`ERR` 不会因为 `if`、`while`、`until`、`&&`、`||` 或条件中的反转命令而无条件
触发；编写脚本时应明确检查需要恢复的状态。`DEBUG` 和 `RETURN` 适合调试函数
调用顺序，`EXIT` 适合清理临时文件和动态资源。

查看当前 trap：

```bash
trap -p
trap -p EXIT ERR DEBUG RETURN
```

Windows 控制台的 Ctrl+C 会映射到 Shell 的中断处理路径。对后台任务发送信号时，
优先使用 `kill`、`wait` 和作业规格，不要依赖 Unix 专有的进程组编号。

## 作业控制

在交互式 Shell 中，`&` 启动后台作业，`jobs` 查看作业，`fg` 和 `bg` 在前后台间
切换，`wait` 等待并取得退出状态：

```bash
long_task &
job=$!
jobs -l
wait "$job"
printf 'status=%s\n' "$?"
```

作业规格可以使用 `%1`、`%+` 和 `%-`。`kill -STOP %1`、`kill -CONT %1` 可用于
暂停和恢复支持该语义的 Windows 作业；实际行为受 Windows 终端和目标进程类型影响。

在 Windows Terminal/ConPTY 中，前台作业运行时按 `Ctrl+Z` 会由 wbash 的输入代理
识别为停止请求，不会把 `0x1A` 字符写入子进程。作业会保留在作业表中并显示为
`Stopped`；随后可以使用 `fg %1` 恢复并重新连接前台输入，或使用 `bg %1` 恢复为
后台作业：

```bash
{ read value; printf 'value=%s\n' "$value"; } &
fg %1
# 按 Ctrl+Z
jobs -s
bg %1
fg %1
wait-for-input
```

对显式停止的作业，`wait %1` 会返回 `128 + SIGTSTP`（通常为 `148`），而不会把
停止作业从作业表中删除。`suspend` 暂停当前 Shell，登录 Shell 需要显式使用
`suspend -f`。请先在另一个终端准备好恢复命令：`kill -CONT PID`；PID 可通过
`printf '%s\n' "$$"` 获取。暂停整个 Shell 时，其后台线程也会暂停。

## 交互体验

交互模式提供命令历史、历史搜索、快捷键、Tab 补全、可编程补全和 Unicode/中文
路径支持。常用操作包括：

- `Up`、`Down`：浏览历史命令。
- `Ctrl+R`：反向搜索历史；重复按键查找更早的匹配，不会循环回到最新记录。
- `Ctrl+S`：在搜索中向较新的记录查找；`Esc` 保留当前匹配供编辑，`Ctrl+G` 取消搜索。
- `Ctrl+U`、`Ctrl+K`、`Ctrl+W`：剪切光标前的内容、光标后的内容或前一个词；`Ctrl+Y` 粘贴，随后按 `Alt+Y` 切换剪切记录。
- `Tab`：补全命令、路径、变量和已注册的补全函数。
- `Ctrl+C`：中断当前前台命令。
- `Ctrl+D`：在空输入行退出 Shell。

可通过 `PS1` 和 `PS2` 自定义提示符，例如：

```bash
PS1='\s [\A] \w> '
PS2='continue> '
```

常用提示符转义包括 `\s`（Shell 名称）、`\d`（日期）、`\t`（24 小时时间）、
`\T`（12 小时时间）、`\@`（带 AM/PM 的时间）、`\A`（小时和分钟），以及
`\D{格式}`（如 `\D{%Y-%m-%d}`）。`\w` 显示当前目录，`\j` 显示作业数。

如果 Windows Terminal 没有正确显示颜色或宽字符，请确认终端使用 UTF-8、字体
包含所需字符，并从同一个终端窗口启动 wbash。

### 自定义补全

在交互 Shell 中，可以为命令注册固定候选词或补全函数。以下配置仅在当前
Shell 中生效；重新打开窗口后需重新执行：

```bash
complete -W 'start stop status' mytool
complete -p mytool
compgen -W 'start stop status' -- st
complete -r mytool
```

使用 Tab 时需要根据上下文计算候选项，可用 `complete -F`。函数通过
`COMP_WORDS`、`COMP_CWORD` 读取当前词，通过 `COMPREPLY` 返回候选：

```bash
mytool() { printf 'argument: %s\n' "$1"; }
_mytool_complete() {
    local current=${COMP_WORDS[COMP_CWORD]}
    COMPREPLY=( $(compgen -W 'start stop status' -- "$current") )
}
complete -F _mytool_complete mytool
```

输入 `mytool st` 后按 Tab 测试。补全函数可使用 `compopt -o nospace`
控制候选后是否自动加空格。检查注册内容用 `complete -p`，删除指定注册用
`complete -r mytool`。`compgen` 无匹配时返回非零状态。

### 历史与快捷键

用 `history` 查看记录，`history -d N` 删除指定编号，`history -c`
清空当前内存历史。用 `history -a` 追加新记录、`history -r` 读取历史文件；
操作前检查 `HISTFILE`，避免意外写入其他文件。多个窗口共享历史时可启用
`shopt -s histappend`，在需要时显式读取其他窗口追加的记录。

方向键浏览历史，Ctrl+R 搜索，Ctrl+A / Ctrl+E 移动到行首 / 行尾，
Ctrl+B / Ctrl+F 左右移动，Ctrl+K / Ctrl+U 删除到行尾 / 行首。
Ctrl+W 删除前一个词，Ctrl+T 交换相邻字符。终端可能截获快捷键；
遇到冲突时先检查 Windows Terminal 的键绑定。

## 脚本实用模式

### 参数、退出状态和管道

脚本应引用包含空格或中文的参数，并将错误信息写入标准错误。将脚本保存为
`report.sh` 后，可用 `wbash ./report.sh input.txt` 运行：

```bash
if [[ $# -ne 1 ]]; then
    printf 'usage: %s file\n' "$0" >&2
    exit 2
fi
if [[ ! -f $1 ]]; then
    printf 'not a regular file: %s\n' "$1" >&2
    exit 1
fi
wc -l < "$1"
```

默认管道状态来自最后一段；启用 `set -o pipefail` 后，失败时返回最右侧
非零状态。紧接管道读取 `${PIPESTATUS[@]}` 可以检查各阶段，执行其他命令
会覆盖它。需要捕获失败而继续时，使用 `if command; then ...; else ...; fi`。

### 资源清理

用 EXIT trap 清理脚本创建的资源，先保存原始退出状态：

```bash
cleanup() {
    local status=$?
    exec 3>&-
    printf 'exit status: %s\n' "$status" >&2
}
trap cleanup EXIT
exec 3>session.log
printf 'started\n' >&3
```

`trap -p` 显示处理器，`trap - SIGNAL` 恢复默认处理，`trap '' SIGNAL`
表示忽略信号。使用 `set -E` 控制 ERR 继承、`set -T` 控制 DEBUG 和
RETURN 继承；调试 trap 中运行命令也会改变可见状态，建议先用小脚本验证顺序。
Windows 信号由控制台事件和 wbash 的进程控制适配实现，不等同于 Unix 内核信号。

### 重定向作用域

```bash
exec 3>&1
exec >all.log
printf 'outer\n'
{ printf 'group\n'; } >group.log
eval 'printf "eval\n"' >eval.log
exec 1>&3
exec 3>&-
```

无命令的 `exec` 在当前 Shell 保留描述符变更；复合命令、函数、`eval` 和
`source` 上的局部重定向结束后恢复被覆盖的描述符。其他由 `exec` 修改的
描述符仍保留。描述符复制按从左到右的顺序进行，`>file 2>&1` 与
`2>&1 >file` 不等价。

## 发布工具

发布包中的工具入口由 `commands.txt` 定义，并由同一个 `wbash.exe` 根据启动文件名
分派。可直接使用以下形式：

```powershell
cat .\input.txt
grep pattern .\input.txt
find . -name '*.rs'
tar -czf archive.tar.gz .\src
sha256sum .\archive.tar.gz
```

工具入口覆盖文本处理、文件管理、归档压缩、校验、搜索、进程、差异、元数据、
OpenSSH 和常用 GNU 工具。每个发布入口都支持独立的 `--help`；需要确认实际选项
时请运行 `command --help`，不要假设 Linux 发行版中的扩展选项一定存在。

### SSH 和 SCP

`ssh` 和 `scp` 使用 Windows OpenSSH 集成。请先在 PowerShell 中确认系统能独立
运行 `ssh.exe` 或 `scp.exe`，并完成密钥、known_hosts 和代理配置：

```powershell
ssh user@host
scp .\local.txt user@host:/tmp/local.txt
```

默认使用 `%SystemRoot%\System32\OpenSSH` 下的客户端；需要测试其他受信任安装时，
可设置 `WBASH_OPENSSH_DIR` 指向包含 `ssh.exe` 和 `scp.exe` 的目录。`scp` 的两个本地
路径会由 wbash 直接处理，包含远程 `USER@HOST:PATH` 的参数才转交 OpenSSH。真实远程
验收必须连接可控的 SSH 服务端并检查远程命令、TTY、Unicode 路径、退出状态和密钥
验证；本地 `scp source target` 成功不能代替远程传输验收。

已在 Windows OpenSSH 9.5p1 上对可控 Paramiko SSH/SFTP 服务端完成一次真实数据验收：
远程 `ssh` 命令返回 0，包含 Unicode 文件名和 NUL 字节的二进制文件通过 `scp` 上传、
下载均返回 0，远端和下载文件的 SHA-256 均为
`be248008ed447b44f6c2e8ddd41a7beaf98231765e2143327d3a956883ebea66`；同一服务端的
`wbash -c 'ssh ...'` 转发也返回 0。该证据覆盖远程命令和 SFTP 数据路径，不替代
TTY、密钥认证、known_hosts 策略和生产凭据验收。

可用仓库内的回归脚本复验 `ssh`/`scp` 公钥认证、严格 `known_hosts`、PTY 请求、Unicode
路径和二进制数据、错误密钥、错误主机密钥，以及 `wbash -c` 的 `ssh` 转发：

```powershell
python .\scripts\verify-openssh.py
```

脚本在本机回环地址启动一次性 Paramiko SSH/SFTP 服务端，上传和下载包含 NUL 字节的
Unicode 文件并校验 SHA-256；所有私钥只存在临时目录，并通过 `icacls` 收紧为当前用户
可读，脚本结束时临时目录和凭据都会删除。它不需要生产账号、密码、代理或远程主机，
且失败的认证和主机密钥检查必须真实返回非零状态。

wbash 不会在脚本中打印或保存密码。生产环境应使用 Windows OpenSSH 支持的密钥
代理和主机密钥验证，并将远程路径按目标系统的 Shell 语法传递。

## 调试与故障排查

### 查看命令解析和展开

使用 `set -x` 或启动选项 `-x` 查看执行轨迹：

```bash
PS4='+${BASH_SOURCE}:${LINENO}: '
set -x
command arg
set +x
```

需要稳定诊断时，优先把错误输出单独保存：

```bash
command >output.txt 2>error.txt
status=$?
```

### 脚本退出状态

`$?` 是上一条命令的状态，`$PIPESTATUS` 保存最近一条管道各阶段的状态，`$!`
保存最近后台作业的进程 ID。不要在读取这些变量前执行会覆盖状态的额外命令。

### Windows 路径

脚本中可以使用 Windows 路径，也可以使用带 `/` 的 Shell 风格路径。涉及空格时
始终引用路径：

```bash
file='C:/Program Files/example/input.txt'
cat "$file"
```

`/dev/null`、`/dev/stdin`、`/dev/stdout` 和 `/dev/stderr` 由 wbash 的 Windows
设备适配层处理。真实设备文件、权限位和 Unix 域进程控制在 Windows 上可能有平台
差异；脚本应检查命令状态，而不是只检查诊断文本。

## 从源码构建

开发环境需要 Windows x64、Rust MSVC 工具链、Python 3.12 和 PowerShell。构建前
为测试临时文件指定项目内目录：

```powershell
$env:TEMP = Join-Path $PWD.Path 'target\tmp'
$env:TMP = $env:TEMP
$env:TMPDIR = $env:TEMP
[IO.Directory]::CreateDirectory($env:TEMP) | Out-Null
```

常用命令：

```powershell
cargo build --locked --release --target x86_64-pc-windows-msvc --bins
cargo test --locked --release --target x86_64-pc-windows-msvc -- --test-threads=1
.\scripts\package.ps1
python .\scripts\verify-package.py .\target\wbash-windows-x64 `
  --shell-driver '.\target\x86_64-pc-windows-msvc\release\wbash-test-driver.exe'
```

构建产物只应保留在 `target/`，不应提交到 Git。固定 CentOS 参考矩阵由
`scripts/centos-reference.py` 运行；只有获得完整且可核验的 `P0-END` 和比较结果
后，才能把 GNU 测试组登记为正式通过。

## 安全建议

- 不要把未经信任的文本直接拼接进 `wbash -c`；使用数组或可靠的引用方式传递参数。
- 不要在脚本中回显密码、私钥、访问令牌或 SSH 代理凭据。
- 对外部命令的输入、输出和退出状态进行明确检查。
- 发布前运行 `scripts/verify-package.py`，确认所有发布入口仍由预期的 Shell 驱动。
