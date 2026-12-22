# START_handoff — wbash 项目唯一权威交接文档

> 生成时间：2026-12-22（Asia/Shanghai）  
> 项目根目录：`D:\syh_code\dsh-shell`  
> 文档地位：本文件是 wbash 唯一的权威项目文档、架构说明、开发规则与交接文档。`README.md` 只是入口指针，不承载状态或验收口径。发现新事实时先更新本文件，再开展下一批工作。

## 1. 项目目标

wbash 用 **Rust + Win32 原生**在 Windows x64 上实现一个与 Linux Bash 兼容的 Shell，不依赖 WSL、Cygwin、MSYS 或外部翻译层。

- 兼容基准：CentOS Linux 8.5.2111 x86_64 的 **GNU Bash 4.4.20-2.el8**。
- 不仅要覆盖脚本语法，还要覆盖启动/调用方式、展开、内建命令、管道/重定向、Shell 状态、作业控制、交互控制台与 Windows 语义投影。
- 同一可执行文件以自身文件名分派为 `cat.exe`、`grep.exe`、`sed.exe` 等 **114 个发布工具入口**（113 个既有工具入口 + 原生 `ps.exe`），同时支持作为 Shell 子进程、`find -exec`、`xargs` 与 Shell 内建调用。
- 长期质量目标：持续登记并跑通 GNU Bash 4.4 默认 **79 个测试组**，保持固定 CentOS 全量差分矩阵不新增失败、Windows 原生串行测试通过、发布入口校验通过、fmt/clippy 干净。
- 当前阶段用户要求：**不再新增其他命令**；除已经完成的原生 `ps` 外，只深化已经实现的命令和共享前置能力（例如 `printf`、`read`、`exec`、`type`/`command`、`kill`/`trap`、`xargs`、`ps` 等）。若用户未明确授权，不要添加新的对外命令或发布入口。

## 2. 当前基线快照

交接前最后一次完整验收基于功能提交 `da43539`，随后所有历史已压缩为 `main` 上的单一干净基线提交；本文件不再写死旧提交哈希。请以 `git log`、`git status` 和本文件数字为准。

| 验收项 | 交接时已实测结果 |
| --- | --- |
| Git | 仅 `main` 分支；本地/远程 `origin/main` 同步；历史压缩为单一基线提交；工作区干净 |
| Windows x64 release 串行测试 | **361 通过 / 0 失败** |
| 固定 CentOS 全量差分矩阵 | **856 / 857 通过** |
| 矩阵唯一失败 | `acl-named`，环境 ACL 权限限制，历史已知非回归 |
| GNU Bash 4.4 默认 79 组 | **48 组已登记，全部通过；剩余 31 组** |
| 上游差分组 | **48 / 48 通过** |
| 发布工具入口 | **114 / 114 通过**（`scripts/verify-package.py`，含 `ps.exe`） |
| `cargo fmt --check` | 通过 |
| Clippy（`-D warnings`，all targets） | 通过 |
| 最后一次发布包 SHA-256 | `1adcc1120c033cb2741c247c3f04d816aec183cec5cbe4e4bbf6757171c8fe6c` |

说明：
- 交接清理时已删除 `target/` 与 `scripts/__pycache__/`。发布包、测试驱动、矩阵输出、临时试跑脚本均属于可重建产物，不进入版本库；首次接手需按第 4 节重建并确认上述基线。
- 上面的发布包哈希是最后一次构建实测值；不同机器/工具链重建可能产生不同哈希，以新构建后的 `verify-package.py` 输出为准。

## 3. 环境与安全边界

### 3.1 构建环境
- Windows 10 x64 22H2 或兼容 Windows x64。
- Rust 1.98.1 MSVC，target `x86_64-pc-windows-msvc`。
- Python 3.12（脚本与测试夹具生成/校验）。
- Git、PowerShell 5+；打包由 `scripts/package.ps1` 完成。
- GNU Bash 4.4 归档固定 SHA-256：`d86b3392c1202e8ff5a423b302e6284db7f8f435ea9f39b5b1b20fd3ac36dfcb`。
- 固定 CentOS 参考缓存通常位于 `%LOCALAPPDATA%\wbash\centos-8.5-reference`，内含 QEMU、CentOS RPM、ext4 镜像与 `bash-4.4.tar.gz`。迁移机器时参考 `scripts/centos-reference.py` 的 `VERSIONS`、`RELEASE`、`ED_RPM`、`EXT4_RPMS` 从 CentOS 8.5.2111 Vault 准备 RPM，并提供可运行 QEMU x86_64；脚本会校验客体版本并生成 RPM 哈希清单。

### 3.2 临时目录
在 Windows 上运行 wbash、测试驱动、矩阵前，先设置并导出临时目录，避免系统临时目录权限/路径问题：

```powershell
$env:TEMP = 'D:\syh_code\dsh-shell\target\tmp'
$env:TMP = $env:TEMP
$env:TMPDIR = $env:TEMP
```

### 3.3 用户环境文件与机密
- `Linux_test.txt` 是**用户自行维护的测试环境信息**，不属于本项目源码，也不是交接文档。若在项目外发现该文件，只能只读查看并遵守其中规则；**严禁修改、移动、发送、复制到仓库或聊天/提交/日志中，严禁泄露其中任何账号、密码、地址、凭据**。不要把它纳入 Git，也不要覆盖用户文件。当前项目根目录没有该文件。
- 任何 API key、密码、token、私有环境凭据都不得写入源码、README、START_handoff、测试夹具、提交信息或外部请求。

## 4. 快速开始与验收流程

### 4.1 重建发布包与冒烟

```powershell
$env:TEMP = 'D:\syh_code\dsh-shell\target\tmp'
$env:TMP = $env:TEMP
$env:TMPDIR = $env:TEMP
Get-Process wbash -ErrorAction SilentlyContinue | Stop-Process -Force
cargo fmt --check
.\scripts\package.ps1
& .\target\wbash-windows-x64\wbash.exe -c 'printf "%s\n" "$1"' wbash 'two words'
```

`target\wbash-windows-x64\wbash.exe` 是主发布包；`scripts/package.ps1` 把同一二进制复制为各原名入口（含 `ps.exe`）。输入阶段的 Ctrl+C 取消当前行，运行阶段中断命令并返回 `130`。公共调用：`-c 命令 [名称 [参数...]]`、`[--] 脚本路径 [参数...]`、`-s [参数...]`（stdin 脚本到 EOF）；`wbash-test-driver` 用于测试。

### 4.2 Windows 原生全量验收

```powershell
$native = 'x86_64-pc-windows-msvc'
cargo fmt --check
cargo clippy --locked --all-targets --target $native -- -D warnings
cargo test --locked --release --target $native -- --test-threads=1
Get-Process wbash -ErrorAction SilentlyContinue | Stop-Process -Force
.\scripts\package.ps1
cargo build --locked --release --target $native --bin wbash-test-driver
python .\scripts\verify-package.py .\target\wbash-windows-x64 --shell-driver ".\target\$native\release\wbash-test-driver.exe"
```

- 测试串行运行以复现验收条件；`tests/entry.rs` 覆盖正常调用、状态与副作用，`tests/interactive.rs` 用 ConPTY 覆盖多行/分页/中断，`tests/streams.rs` 覆盖管道与字节重定向。
- 数组定向测试：`cargo test --locked --release --target $native --test entry array -- --test-threads=1`。
- 手动性能基准（非默认门槛）：`cargo test --locked --release --target $native --test performance -- --ignored --nocapture`。
- 期望：361 通过、0 失败；发布入口 114/114。受限文件系统下 ACL 用例可能受环境权限影响，真实验收环境需允许 ACL 操作。

### 4.3 固定 CentOS 全量差分矩阵

先重建发布包与 `wbash-test-driver.exe`，再运行：

```powershell
$reference = Join-Path $env:LOCALAPPDATA 'wbash\centos-8.5-reference'
$qemu = Join-Path $reference 'qemu\qemu-system-x86_64.exe'
$archive = Join-Path $reference 'bash-4.4.tar.gz'
if (-not (Test-Path -LiteralPath $archive)) {
    curl.exe --fail --location https://ftp.gnu.org/gnu/bash/bash-4.4.tar.gz --output $archive
}
python .\scripts\bash-upstream-inventory.py $archive --output .\target\bash-4.4-upstream-inventory.json
python .\scripts\centos-reference.py `
  --rpm-dir $reference --qemu $qemu `
  --shell-driver .\target\x86_64-pc-windows-msvc\release\wbash-test-driver.exe `
  --package .\target\wbash-windows-x64 `
  --output .\target\centos-reference-run `
  --bash-upstream-archive $archive
```

- 结果解析：`target\centos-reference-run\report.json`，键为用例名，含两侧状态、stdout/stderr/base64 与文件断言。`upstream-run-*` 即 GNU 组。
- 期望：总计 **857** 项、通过 **856**，唯一失败 `acl-named`。矩阵退出码因该环境失败通常为 1；必须确认失败集合只有 `acl-named` 且 `upstream-run-*` 全部 passed。
- GNU 归档固定 SHA-256 由两个脚本校验；`WBASH_GUEST_TIMEOUT`（秒，默认 180）可调大慢机超时；比较阶段临时清理失败不影响结论。
- 矩阵必须使用**最新源码重建的发布包**运行，否则测到旧二进制。
- 试跑单个 GNU 组时，从 `bash-4.4.tar.gz` 解出完整 `tests/` 到临时目录，设 `THIS_SH`、`BASH_TSTOUT`、`TMPDIR`、`TEMP/TMP`，按组设置 `BASH_ENV` helper；`scripts/centos-reference.py::upstream_bash_tests` 是正式夹具与 helper 的唯一权威来源。临时试跑脚本/辅助文件不要提交；现在 `target/` 已清理，需自行重建临时联调工具。

## 5. 架构导航

入口顺序：`src/main.rs` → `src/lib.rs`（按 argv0、公共参数、内部工作进程标记分派）→ `src/interactive.rs`（调用模式/输入单元）→ `src/shell.rs`（解析/词/引用/复合命令）→ `src/pipeline.rs`（执行/展开/管道/重定向/状态）→ `src/shell_state.rs`（变量/函数/选项/作业/内建）。

| 模块 | 职责与接手要点 |
| --- | --- |
| `src/main.rs`、`src/lib.rs` | 程序入口；`builtin(name)` 工具分派、`Utility` 签名（`&[OsString]` + 输入/输出/错误流 → i32）；`run()` 初始化 `printf_time` 的 Shell 启动时间；内部工作进程标记包括 builtin、session builtin、stage、expansion、source 等。 |
| `src/interactive.rs` | 控制台读取、历史、次级提示、非交互入口、启动参数；`wbash-test-driver -c` 单行解析、`--wbash-test-session` 逐行夹具。 |
| `src/shell.rs` | 词法、复合命令、输入单元边界、引用与 Shell 词展开；区分引用/未引用字段边界；`eval`/POSIX 模式解析细节。 |
| `src/shell_text.rs` | Shell 文本、原始字节与 Win32 参数转换；内部私用区编码不可解码字节；`FieldSeparators` 等 locale 敏感工具。 |
| `src/glob.rs`、`src/shell_arithmetic.rs` | 模式匹配、locale 字符类、路径展开、GLOBIGNORE/globstar/nullglob/failglob；带副作用整数表达式与数组下标求值。 |
| `src/pipeline.rs` | `Session` 持有模式、退出状态、控制流、持久 `exec_streams`；执行复合命令、内建、重定向、管道、命令替换、worker 快照；`Streams` 管理 0/1/2 与 extra fd；`execute_prepared` 是命令分派核心。 |
| `src/shell_state.rs` | `ShellState` 可序列化快照：变量绑定、函数、位置参数、别名、选项、作业、命令缓存、trap；`execute` 分派内建；`read` 重写后的转义/IFS/timeout 实现；`kill` 信号表与内置；`trap` 列表；`hash` 表与 BASH_CMDS。 |
| `src/shell_builtins.rs` | `cd` 等共享内建、`BuiltinDiagnostics` 相关诊断、部分 shell builtin 辅助。 |
| `src/type_builtin.rs` | `type` 分类/输出与哈希感知查找；与 `command -v/-V` 共享分类；函数打印仍待完善。 |
| `src/printf.rs` | 格式解析、整数/浮点/字符串/`%b`/`%q`/`%n`、长度修饰符、诊断与输出缓冲；`printf_with_location_and_assignment` 供 ShellState 注入位置与 `%n` 赋值回调。 |
| `src/printf_time.rs` | `%(fmt)T` 的 strftime 常用指令、POSIX TZ/US DST、ISO/UTC 时间、Shell 启动时间记录。 |
| `src/ps.rs` | 原生 `ps`：Tool Help 进程快照、`OpenProcess`、映像路径、CPU/创建时间、会话 ID、内存计数、过滤/字段选择/排序；仅 Windows 语义子集。 |
| `src/children.rs`、`src/children/windows.rs`、`src/external.rs` | Win32 进程/句柄继承/Job Object/Ctrl+C；`Process::terminate`、`terminate_process`、`process_exists`；外部 `.exe` PATH 解析与文本脚本回退。 |
| `src/command_cache.rs`、`src/aliases.rs`、`src/history.rs` | 外部命令哈希表（bucket/entries/hits/搜索递增）、别名表、历史。 |
| `src/upstream.rs`、`Cargo.toml`、`Cargo.lock` | 工具注册与锁定依赖（uutils Coreutils、`awk-rs` 等）；`sed`、`grep`、`regex_tools` 有独立模块。 |
| `src/files.rs`、`src/file_management.rs`、`src/windows_*`、`src/stat.rs` | 路径转换、文件身份、替换/重解析点、Windows ACL/属性/元数据/权限/同步；`ps` 与 `kill` 依赖系统进程 API。 |
| `src/awk.rs`、`src/sed.rs`、`src/grep.rs`、`src/search.rs` 等 | 工具实现；`search.rs` 含 `xargs`（`-0/-d/-I/-i/-n/-N/-L/-E/-s/-x/-r/-t/-P?` 现状见下）；其余工具保持独立职责。 |
| `tests/`、`scripts/` | 发布入口/ConPTY/字节流/外部进程/文件/工具回归；打包、参考矩阵、GNU 归档清单、字符类生成脚本。 |

重点语义与内部约定：
- 差分默认 `LC_ALL=C`；显式 C/POSIX locale 按字节，`C.UTF-8` 按 Unicode 字符及固定 CentOS 字符类/大小写映射；ANSI-C 八进制/十六进制转义保留原始字节。
- Windows 重定向 `/dev/null` 映射 `NUL`；`stat` 投影文件 ID/SID；`chmod`/`getfacl`/`setfacl`/`getfattr`/`setfattr` 映射到 Windows ACL、属性或命名数据流。
- `Session` 的 `exec_streams`/`exec_redirected` 保存 `exec >file`/`2>file`/`<file`/`3>file`/`>>file` 的持久流；`exec command` 执行后退出当前 Shell；未真正替换进程映像，`-c/-a/-l` 仅部分解析/行为。
- `read` 用带转义标记的输入队列做反斜杠/续行、`-r`、IFS 空白/非空白切分、数组尾部空字段、标量首尾规则；`-u` 通过 `BuiltinDiagnostics.extra` 的 fd 表；`-t` 通过 Windows `PeekNamedPipe` 轮询与 `Job`/控制流集成（超时返回 142，`-t 0` 仅轮询）。
- `printf` 直接路径由 `pipeline.rs` 在非交互脚本中注入脚本位置和 `%n` 赋值回调；交互控制台仍走 `start_builtin` 以保留控制台渲染；`session_builtin_required` 只对 `printf -v` 返回 true，避免破坏交互。
- `command -v/-V` 与 `type` 使用命令缓存快照/可变缓存；ShellState 中 `type` 命中会递增 hits；外部工具入口 `ps` 通过 `src/lib.rs` 注册并打包为 `ps.exe`。

## 6. 当前能力与测试覆盖

### 6.1 GNU 已登记并全部通过的 48 组
`alias`、`appendop`、`arith`、`arith-for`、`array`、`array2`、`assoc`、`attr`、`braces`、`case`、`casemod`、`comsub`、`comsub-eof`、`dollars`、`extglob`、`extglob2`、`extglob3`、`getopts`、`glob-test`、`globstar`、`herestr`、`ifs`、`input-test`、`invert`、`iquote`、`mapfile`、`more-exp`、`nquote`、`nquote1`、`nquote2`、`nquote3`、`nquote4`、`nquote5`、`parser`、`posix2`、`posixexp`、`posixexp2`、`posixpat`、`precedence`、`printf`、`quote`、`read`、`rhs-exp`、`rsh`、`shopt`、`strip`、`tilde`、`tilde2`。

### 6.2 剩余 31 组（按改造量粗分，仓库不保留过期路线图文件）
- 小修复/中等（12）：`cond`、`cprint`、`exp-tests`、`func`、`heredoc`、`ifs-posix`、`intl`、`redir`、`set-e`、`test`、`type`、`vredir`。
- 大特性（19）：`builtins`、`comsub-posix`、`coproc`、`dbg-support`、`dbg-support2`、`dirstack`、`errors`、`execscript`、`exportfunc`、`histexpand`、`history`、`jobs`、`lastpipe`、`nameref`、`new-exp`、`posixpipe`、`set-x`、`trap`、`varenv`。

### 6.3 共享前置能力与关键缺口
1. **非 0/1/2 描述符与动态 fd**：数字描述符 3<、3>、N>&M 已有支持且 `mapfile` 通过；`{fd}>` 动态分配、向外部子进程传递 extra fd、`exec {v}>&-` 等仍不完整，阻塞 `redir`/`vredir`/`coproc`/`new-exp`。
2. **Shell 选项行为引擎**：`set -o` 27 项、`shopt` 48 项表/默认值/开关/列表/受限 `set -r` 与 `shopt` 组已通过；`PIPESTATUS`、`pipefail`、`xtrace`、`lastpipe` 等行为未完整，是 `set-e`/`set-x`/`lastpipe`/`trap` 等的前置。
3. **`type`/函数系统**：关键字/内建/别名/哈希查找分类已改进；完整函数规范化打印（here-document、coproc、缩进/分号格式）、here-doc 行续行解析（如 `EO\`）与 `type1-4.sub` 仍阻塞 `type`、`heredoc` 等组。
4. **`nameref`**：已有基础引用与诊断，但整数组/元素目标、循环引用、`declare -n` 与数组组合仍大量差异，未登记。
5. **其他大特性**：`coproc`、作业状态通知/`fg`/`bg`、历史扩展、`export -f`、完整 `trap` 语义、`eval`/here-doc 复杂解析、`varenv`、`errors` 等。

### 6.4 已实现命令的深水区现状（本次周期新增/完善）
- **`ps`**：原生 Windows 实现；`-e/-A/-a`、`-p`、`-q`、`--ppid`、`-C`、`-o/--format`、`--no-headers`、`-f`、`-h`、`--sort=KEY`/`-r`；字段 `pid/ppid/sid/sess/session/nlwp(thcount)/pri/rss/vsz/etime/time/comm/command(args)`；ToolHelp + OpenProcess/QueryFullProcessImageNameW/GetProcessTimes/ProcessIdToSessionId/GetProcessMemoryInfo；`ps.exe` 独立入口已打包。限制：Windows 语义子集，无 Unix UID/TTY/进程组；受保护进程内存可能为 0；未实现全部 procps 选项。
- **`printf`**：GNU `printf` 组已登记；支持标准整数/字符串/字符/`%b`/`%q`、`%f/%F/%e/%E/%g/%G`、长度修饰符、`%n`、`%(fmt)T`（TZ/DST、-1/-2、字段/嵌套括号）、主要诊断/行号/缓冲顺序。限制：`%a/%A`、更广多字节/时间长尾等仍可继续补齐。
- **`read`**：GNU `read` 组已登记；支持 `-a/-d/-n/-N/-p/-r/-s/-t/-u`、续行/转义、IFS 多字节 C.UTF-8 数组切分、超时和位置诊断。限制：更复杂多字节 IFS 标量切分等 Bash 长尾仍可收敛。
- **`exec`**：支持持久重定向（标准输入/输出/错误、追加、额外 fd）与命令执行后退出。限制：真正 `execve` 式进程替换、完整 `-c/-a/-l`、跨函数/管道所有持久化边界仍需核对。
- **`type`/`command`**：关键字/内建/函数/别名分类、`expand_aliases` 开关、脚本行号诊断、hash-aware `type -p/-t/-a/描述` 与 `command -v/-V`、`command -p` 基础分派。限制：完整函数规范化打印/here-doc/coprocess、部分路径与哈希交互细节。
- **`kill`/`trap`**：`kill -l`/`trap -l` 共享信号表，`trap`/`trap -p [signal]` 显示 `SIG` 前缀并过滤；`kill` 支持 `-l/-s/-n/-信号`、PID、`%job`、`-0`、终止返回 128+signal。限制：Windows 进程终止投影，不含 Unix 进程组/STOP/CONT；trap 完整信号行为仍缺。
- **`xargs`**：在 `-0/-r/-n/-I/-i/-t` 基础上新增 `-d/--delimiter`、附加式 `-nN/--max-args=N`、`-E/--eof`、`-L/--max-lines`、`-s/--max-chars`、`-x/--exit`；`-t` 在普通批量/`-L` 回显；`-L` 续行/空行规则、`-E` 标记、`-r` 空输入；限制：`-P` 并发、`-p` 交互、`--show-limits`、`-L` 与 `-n/-s/-x` 的完整组合仍未实现。
- **`command` 哈希/缓存**：`command_cache` 分桶、hits、BASH_CMDS；`type`/`command` hash-aware；外部执行 PATH 解析与缓存已在主流程接入。

## 7. 工程规则与常见坑（必须遵守）

1. **唯一权威文档**：只维护 `START_handoff.md`；`README.md` 只做入口指针。每批完成后更新本文件的当前基线、能力/缺口、验证记录（结论性数字即可，不堆积旧历史日志）。不要把测试报告/临时分析写进仓库。
2. **批次闭环**：先针对性测试 → `cargo fmt --check` / Clippy → 最新源码重建 release → 完整 Windows 串行（361）→ package + `verify-package.py`（114）→ 固定 CentOS 全量矩阵（期望 856/857，仅 acl-named）→ 更新 START_handoff → 英文提交并推 `origin/main`。矩阵不得新增失败；不要提交旧二进制得出的结论。
3. **良好代码习惯**：改前读代码/夹具；用最小范围补丁；保持模块边界；不加与任务无关的依赖/文件；不提交 `target/`、`__pycache__`、临时脚本、报告、日志、凭据。提交信息简短英文（例：`Add xargs max-lines logical grouping`）。保持 `main` 单分支、工作区干净。
4. **不削弱测试**：GNU 测试的 `.right` 与断言是基线；Windows 平台差异只允许适配路径/临时目录/宿主机工具/控制台可见化等，且必须两侧 helper 语义一致，不能为了过测试删断言或单侧“凑输出”。新增行为优先补公共入口或针对性回归。
5. **禁止修改用户环境文件**：`Linux_test.txt`（若存在）只读、用户所有；不得修改、移动、发送或泄露。
6. **沙箱/工作规则**：当前会话文件策略为 `danger-full-access`，审批默认禁用；不设置 `sandbox_permissions`。AI 代理若用保留 mtime 的编辑方式，构建前需 `touch` 源文件；普通 apply_patch 不需要。运行 wbash/驱动前设置 `TEMP/TMP/TMPDIR`。打包前停止残留 `wbash` 进程；若发布目录被占用则清理后重打。QEMU 慢机可设 `WBASH_GUEST_TIMEOUT`。`git push` 认证失败可执行一次 `gh auth setup-git`。
7. **测试夹具补充**：向 GNU 组登记需在 `scripts/centos-reference.py` 的 `explicit_group_files` 添加组文件、在 `helper_groups`/专用 helper/BASH_ENV 接线；`.right` 二进制比对可能含控制字节。`printf` 的 Windows 适配仅替换外部时间来源（固定时间戳）并使用 `C.UTF-8`；`read` 适配 `/tmp/IN`→相对文件、`delay` helper（Linux `sleep` / Windows PowerShell `Start-Sleep`）、`cat`、超时示例初值；两端 helper 与超时预算必须都评估。
8. **Windows 交互注意**：`printf` 非交互脚本需注入脚本位置和 `%n` 赋值回调，但交互控制台仍走既有 `start_builtin` 路径；不要粗暴让所有 `printf` 都进 `session_builtin_required`，否则会破坏 ConPTY 测试。
9. **未追踪产物**：`.gitignore` 已忽略 `/target/`、`__pycache__/`；交接前仍需删除以保持项目干净。

## 8. 最近验证记录（交接基线）

- 2026-12-20（功能提交 `da43539` 最终验收）：Windows release 串行测试 361 通过 / 0 失败；固定 CentOS 全量矩阵 856/857（唯一失败 `acl-named`，环境 ACL）；GNU 默认 79 组登记 48 组且全部通过（含新增 `printf`、`read`）；114/114 发布入口匹配（SHA-256 `1adcc1120c033cb2741c247c3f04d816aec183cec5cbe4e4bbf6757171c8fe6c`）；fmt/clippy 干净。
- 本轮交接清理（2026-12-22）：删除 `target/`（约 9.2 GB 构建/矩阵/历史试跑产物）与 `scripts/__pycache__/`；将本地/远程历史压缩为 `main` 单一基线提交；`README.md` 改为指向本文件；本文件重写为唯一权威文档与交接说明。上述历史验收数字来自清理前最后一次完整验收；接手后按第 4 节重建复跑确认。
- 注意：`acl-named` 是已知测试环境 ACL 权限限制，不是允许的新回归；任何批次后失败集合必须仍只有该项，且 `upstream-run-*` 数量与通过数应覆盖当前登记的 48 组。

## 9. 接手第一步

1. 阅读本文件，执行 `git status --short --branch`、`git log --oneline --decorate -5`、`git ls-remote --heads origin`，确认 `main` 单分支、单一基线提交、与 `origin/main` 同步、工作区干净。
2. 按第 4 节重建 `target\wbash-windows-x64` 与 `wbash-test-driver.exe`，跑完整 Windows 测试、`verify-package.py` 与固定 CentOS 矩阵，复现基线（361/0、114/114、856/857 仅 acl-named）。
3. 向用户确认/按用户指定选择下一批目标；默认优先从第 6.2/6.3 的共享前置能力或剩余 GNU 组中选一组，先试跑 `run-<group>` 做差异定位，再实现并登记。
4. 每批遵守“针对性测试 → fmt/clippy → 全量 Windows → package/verify → CentOS 矩阵 → 更新本文件 → 英文提交推送”的闭环；收工前清理未追踪产物（至少不留 `target/` 内的试跑垃圾），保持项目干净。

## 10. 新会话提示词（可直接复制）

```text
你接手 D:\syh_code\dsh-shell 的 wbash 项目（Rust/Win32 原生 Bash 4.4 兼容层）。开始先完整阅读根目录唯一权威交接文档 START_handoff.md，并执行 git status --short --branch、git log、git ls-remote 确认基线。

基线与环境：
- 当前为 main 单一干净基线提交，本地与 origin/main 同步；仓库只保留 main 分支，target/ 等构建/测试产物已清理，按文档重建。
- 已实测基线：Windows release 串行 361 通过/0 失败；固定 CentOS 全量矩阵 856/857（唯一失败 acl-named，属环境 ACL 限制）；GNU Bash 4.4 默认 79 组已登记并通过 48 组；114/114 发布工具入口通过；fmt/clippy 干净。
- 环境：Windows x64、Rust 1.98.1 MSVC（x86_64-pc-windows-msvc）、Python 3.12、PowerShell；运行 wbash/驱动前设置 TEMP/TMP/TMPDIR 到 target/tmp。固定 CentOS 参考缓存/归档位置与完整命令见 START_handoff.md 第 3、4 节。
- Linux_test.txt 若在项目外存在，是用户维护的测试环境信息，只有只读权限；严禁修改、移动、发送、复制或泄露其中凭据与禁止项。项目根目录当前没有该文件。

工作规则：
- START_handoff.md 是唯一权威文档，README.md 只是指针。每批结束更新 START_handoff.md 而不是堆积历史日志；不要提交 target/、__pycache__、临时测试脚本/报告/日志/凭据。
- 用户当前要求：不再新增命令；只深化已实现命令与共享前置能力（优先 printf/read/exec/type/command/kill/trap/xargs/ps 等，或按用户指定选择剩余 GNU 组），除非用户明确授权新增命令或发布入口。
- 每批闭环：先针对性测试 → cargo fmt --check 与 Clippy(-D warnings, all targets) → 最新源码重建 release → 完整 Windows 串行测试(361) → scripts/package.ps1 + verify-package.py(114 入口) → 固定 CentOS 全量矩阵（必须确认仅 acl-named 失败、upstream-run-* 全部通过）→ 更新 START_handoff.md → 英文提交并推送 origin/main。矩阵不得新增失败，不提交构建产物。
- 保持良好代码习惯：先读后改、最小补丁、正确模块边界、不硬编码/削弱测试断言；Windows 夹具只做平台适配且两侧 helper 语义一致；工作区结束保持干净。
- 沙箱当前为 danger-full-access、审批禁用；不要设置 sandbox_permissions。遇到构建/权限问题按 START_handoff.md 第 7 节常见坑处理。

最终目标：
把 wbash 推进为完整可靠的 CentOS Bash 4.4.20-2.el8 兼容 Windows 原生 Shell：从 48/79 已登记组继续推进剩余组与共享能力（选项行为引擎、动态描述符、函数规范化打印、nameref、coproc/jobs/trap 等），保持 114 个发布入口与现有验收基线不退化，同时持续完善已有命令并严格更新唯一权威文档 START_handoff.md。接手后先复现基线，再从用户指定目标或 START_handoff.md 第 6.2/6.3 节候选开始实施。
```
