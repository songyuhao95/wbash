# wbash 项目交接文档

wbash 用 Rust 和 Win32 在 Windows x64 上原生实现 Bash。兼容基准是 CentOS Linux 8.5.2111 x86_64 的 Bash `4.4.20-2.el8`。目标覆盖启动与调用、脚本语法、展开、内建命令、交互、作业控制和 Bash 运行语义；113 个外部工具入口继续作为发布回归对象。

本文件是仓库唯一的权威项目文档，也是新会话的交接文档。固定 CentOS 客体给出共同语义的预期，GNU Bash 4.4 默认测试组给出上游覆盖，Windows 发布包与 ConPTY 验证本机行为。历史验证记录只保留结论性数字；任何新发现都应先更新本文件。

## 1. 当前状态快照（2026-12-10）

| 验收项 | 当前结果 |
| --- | --- |
| 固定 CentOS 全量差分矩阵 | 839/840 通过（`acl-named` 环境 ACL 受限） |
| GNU Bash 4.4 默认 79 组 | 已登记 31 组，全部通过 |
| Windows x64 release 串行测试 | 360 通过 / 0 失败（entry 250，ConPTY 24，其余分散在各集成测试） |
| 数组定向 / 别名定向测试 | 68 / 4 通过 |
| 手动性能基准 | 1 项，未运行 |
| 113 个原名发布入口 | 113/113 通过（package 重建后由 verify-package 校验 SHA-256） |
| `cargo fmt --check` / Clippy（-D warnings，all targets） | 通过 |

仓库只有 `main` 一个分支，本地与 `origin/main` 同步；工作区干净。上面的数字来自本文件生成时的完整复跑。

## 2. 环境与参考缓存

- 构建机验收环境：Windows 10 x64 22H2、Rust 1.98.1 MSVC（`x86_64-pc-windows-msvc`）、Python 3.12、Git、PowerShell 5+。
- CentOS 参考缓存位于 `%LOCALAPPDATA%\wbash\centos-8.5-reference`，内含 QEMU、CentOS RPM、ext4 镜像、`bash-4.4.tar.gz`。迁移机器时按 `scripts/centos-reference.py` 的 `VERSIONS`、`RELEASE`、`ED_RPM`、`EXT4_RPMS` 从 CentOS 8.5.2111 Vault 取 RPM，并提供可运行的 QEMU x86_64；脚本会校验客体版本并输出 RPM 哈希清单。
- GNU Bash 4.4 归档固定 SHA-256：`d86b3392c1202e8ff5a423b302e6284db7f8f435ea9f39b5b1b20fd3ac36dfcb`，两个 GNU 测试脚本都会校验归档。

## 3. 快速开始

```powershell
.\scripts\package.ps1
& .\target\wbash-windows-x64\wbash.exe
& .\target\wbash-windows-x64\wbash.exe -c 'printf "%s\n" "$1"' wbash 'two words'
& .\target\wbash-windows-x64\wbash.exe .\example.sh 'two words'
```

无参数入口启动 Windows 终端会话；也可双击 `wbash.exe`。在 `wbash$` 提示符中使用原名命令，例如 `cat "D:/Build Logs/build log.txt" | grep -Ein "^error:"`。输入阶段的 Ctrl+C 取消当前行，运行阶段中断命令并返回 `130`。

公共 `-c 命令 [名称 [参数 ...]]` 默认为 `$0=wbash`，可用名称参数覆盖；文件模式 `[--] 脚本路径 [参数 ...]` 用传入路径作 `$0`；`-s [参数 ...]` 从 stdin 读脚本到 EOF。脚本使用 UTF-8，Bash 夹具保持 LF。传递空值、双引号和换行时，用 Python `subprocess.run([...])` 等结构化 argv 接口，避免 PowerShell 调用端转义影响观测。

发布脚本把同一个可执行文件复制为 `cat.exe`、`sed.exe` 等原名入口，供独立调用、`find -exec`、`xargs` 和子进程使用。

## 4. 架构导航

公共调用从 `main` 进入 `lib`，经 `interactive` 选调用模式，再由 `shell` 解析、`pipeline` 执行。排查一项行为时依次核对 argv / 输入边界、词与引用结构、展开时机、执行状态、进程与文件副作用。

| 模块 | 职责 |
| --- | --- |
| `src/main.rs`、`src/lib.rs` | 按可执行文件名、公共参数或内部工作进程标记分派；`Utility` 接受 `OsString` 参数和三个字节流并返回退出码。 |
| `src/interactive.rs` | 控制台读取、历史、次级提示与非交互入口；公共 `-c`、`-s`、文件与 `source` 按完整语法输入单元推进。`wbash-test-driver -c` 走单行解析，`--wbash-test-session` 用于逐行夹具。 |
| `src/shell.rs` | 词法、复合命令、输入单元边界、引用与 Shell 词展开；为未引用与引用列表保留字段边界。 |
| `src/shell_text.rs` | Shell 文本、原始字节与 Win32 参数转换；内部私用区编码不可解码字节。 |
| `src/glob.rs`、`src/shell_arithmetic.rs` | 模式匹配、locale 字符类、路径展开，含副作用的整数表达式与数组下标求值。 |
| `src/pipeline.rs`、`src/shell_builtins.rs`、`src/type_builtin.rs` | `Session` 持有调用模式、退出状态与控制流；执行复合命令、内建、重定向、管道与命令替换。 |
| `src/shell_state.rs` | 变量与属性、函数、位置参数、别名、选项与作业；变量绑定按函数调用入栈，数组按参考 Bash 行为排序/枚举。 |
| `src/children.rs`、`src/children/windows.rs`、`src/external.rs` | Win32 进程、句柄继承、Job Object 与 Ctrl+C；外部 `.exe` 按显式路径或 `PATH` 解析，文本脚本回退到 Shell 解析。 |
| `src/files.rs`、`src/file_management.rs`、`src/windows_metadata.rs` | 路径转换、文件身份、替换、重解析点与 Windows 文件属性；权限与落盘使用 `windows_acl`、`windows_permissions`、`windows_attributes`、`windows_sync`。 |
| `src/upstream.rs`、`Cargo.toml`、`Cargo.lock` | 工具注册与锁定的 Rust 依赖（uutils Coreutils、`awk-rs`）；`sed`、`grep`、`regex_tools` 有各自模块。 |
| `tests/`、`scripts/` | 发布入口、ConPTY、字节流、外部进程、文件与工具回归，以及打包、参考矩阵和字符类生成脚本。 |

重点能力现状：调用与控制流、展开（参数、`IFS`、波浪号、大括号、路径名、命令、算术、ANSI-C 引用、here-document、here-string）、变量与数组（标量、只读、整数属性、索引/关联数组、`declare -p`、`local`/`declare -g`）、内建与选项（`source`、`eval`、`let`、`test`、`[[`、`alias`、`type`、`read`、`unset`、`readonly`、`declare`、`trap` 基础、`getopts`、`mapfile`/`readarray`、`shopt` 的 9 个选项、`set -f` 的 noglob）、目录状态（`PWD`/`OLDPWD`/`cd -`）、执行（管道、基础重定向、数字描述符、异步列表与 `wait`）。详见下节缺口。

差分默认 `LC_ALL=C`；显式 C/POSIX locale 按字节处理，`C.UTF-8` 使用 Unicode 字符和固定 CentOS 的字符类与大小写映射。ANSI-C 八进制/十六进制转义保留原始字节。重定向目标 `/dev/null` 在 Windows 映射为 `NUL`；`stat` 投影文件 ID 与 SID，`chmod`/`getfacl`/`setfacl`/`getfattr`/`setfattr` 映射到 Windows ACL、属性和命名数据流。

## 5. 验收流程

### Windows 本机

在仓库根目录依次运行；集成测试串行运行以复现验收条件。符号链接用例需要足够的 Windows 权限。

```powershell
$native = 'x86_64-pc-windows-msvc'
cargo fmt --check
cargo test --locked --release --target $native --test entry array -- --test-threads=1
cargo test --locked --release --target $native -- --test-threads=1
cargo clippy --locked --all-targets --target $native -- -D warnings
.\scripts\package.ps1
cargo build --locked --release --target $native --bin wbash-test-driver
$driver = ".\target\$native\release\wbash-test-driver.exe"
$package = '.\target\wbash-windows-x64'
python .\scripts\verify-package.py $package --shell-driver $driver
```

`tests/entry.rs` 验证正常调用、状态和副作用；`tests/interactive.rs` 用 ConPTY 验证多行输入、分页和中断；`tests/streams.rs` 验证管道和字节重定向。手动性能基准：`cargo test --locked --release --target $native --test performance -- --ignored --nocapture`。

### 固定 CentOS 客体与 GNU 组

```powershell
$reference = Join-Path $env:LOCALAPPDATA 'wbash\centos-8.5-reference'
$qemu = Join-Path $reference 'qemu\qemu-system-x86_64.exe'
$archive = Join-Path $reference 'bash-4.4.tar.gz'
if (-not (Test-Path -LiteralPath $archive)) {
    curl.exe --fail --location https://ftp.gnu.org/gnu/bash/bash-4.4.tar.gz --output $archive
}
python .\scripts\bash-upstream-inventory.py $archive --output .\target\bash-4.4-upstream-inventory.json
python .\scripts\centos-reference.py --rpm-dir $reference --qemu $qemu --shell-driver $driver --package $package --output .\target\centos-reference-run --bash-upstream-archive $archive
```

先重建发布包和驱动，再跑矩阵。`report.json` 以用例名为键，含两侧退出状态、原始输出/诊断和文件断言结果，失败时先看该文件。GNU 原始行号可用 `tar -xOf $archive bash-4.4/tests/array.tests` 查看。数组与 `assoc` 夹具用 `BASH_ENV` 提供 `recho`/`zecho`；`comsub`、`nquote` 家族各有专用 helper 复刻 `support/recho.c` 的脱字符可见化约定；`nquote4`、`comsub`、`nquote`/`nquote1-3` 已因此通过固定客体差分。`dollars` 的 caret helper 把局部计数变量改名为 `recho_index`，避免覆盖测试里名为 `i` 的数组，并为该组单独放宽 60 秒超时。

GNU 组登记位置：`scripts/centos-reference.py` 的 `explicit_group_files`（逐组显式列出 `.tests`、`.right`、`.sub`）与 `helper_groups`（共享 gnu-helper）以及各组的专用 helper 与 `BASH_ENV` 接线。新增一组时先试跑 `run-<group>` 驱动，比较两侧 stdout/stderr/状态，再决定 helper 方式。caret helper 内的局部变量赋值与 `case` 词必须加引号（`local t="$1"`、`c="${t:n:1}"`、`case "$c" in`）：当 IFS 被设为控制字符时，不加引号的赋值和 `case` 词会被字段切分，helper 自己会吞掉控制字节，`nquote5` 曾因此在两侧同时表现为“丢字符”。

字符类重建：`src/pattern-ctype.bin` 与 `src/pattern-case.bin` 是编译时输入；需要时从 `glibc-common-2.28-164.el8.x86_64.rpm` 提取 `usr/lib/locale/C.utf8/LC_CTYPE`，运行 `python .\scripts\generate-pattern-ctype.py .\target\LC_CTYPE .\src\pattern-ctype.bin --case-maps .\src\pattern-case.bin`。

## 6. 工程约定与常见坑

- 改动后先跑针对性用例，再跑完整验收；每批结束更新本文件的数字与进度，提交并推送到 `origin/main`（仓库只保留 `main` 一个分支）。
- 用 AI 代理的 `ops_edit_file` 改源码会保留 mtime，构建前需 `find src tests -name '*.rs' -exec touch {} +`；普通编辑器无需。
- 在 Windows 上跑 wbash / 测试驱动时导出 `TEMP`、`TMP`、`TMPDIR` 到工作区或本地临时目录（例如 `D:\syh_code\dsh-shell\target\test-tmp`），避免系统临时目录权限或路径问题；矩阵子进程同样依赖。
- 打包前先结束残留的 `wbash` 进程（`Get-Process wbash | Stop-Process -Force`）；若 `target\wbash-windows-x64` 被占用，删除该目录后重跑 `scripts/package.ps1`。
- 受限沙箱下 `sed_in_place_keeps_a_protected_windows_dacl` 会因 `setfacl` 被拒绝而报 `os error 5`，完整验收需在允许 ACL 操作的环境中运行。
- QEMU 客户机内的用例执行受 `WBASH_GUEST_TIMEOUT`（秒，默认 180）限制；机器较慢或并行构建时可调大，比较阶段的临时目录清理失败不会影响结果。
- 矩阵必须在**最新源码重建的发布包**上运行，否则复现的是旧二进制；`target\centos-reference-run\report.json` 的 `upstream-run-*` 键就是每组结果。
- GNU `.right` 文件按二进制比对（可能含原始控制字节）；辅助程序（recho/zecho/printenv 等）必须两侧一致，不能只改 Windows 侧来“凑过”`.right`。
- `git push` 认证失败时执行一次 `gh auth setup-git`。

## 7. GNU 组进度与路线图

已登记并通过固定客体差分的 31 组：`alias`、`appendop`、`arith-for`、`array`、`array2`、`assoc`、`attr`、`braces`、`case`、`casemod`、`comsub`、`comsub-eof`、`dollars`、`getopts`、`herestr`、`ifs`、`input-test`、`invert`、`iquote`、`mapfile`、`nquote`、`nquote1`、`nquote2`、`nquote3`、`nquote4`、`nquote5`、`parser`、`precedence`、`rhs-exp`、`strip`、`tilde2`。

规格与决策记录在 GitHub：决策图 [#28](https://github.com/songyuhao95/wbash/issues/28)、总规格 [#32](https://github.com/songyuhao95/wbash/issues/32)、Windows 平台 [#31](https://github.com/songyuhao95/wbash/issues/31)、循环 [#39](https://github.com/songyuhao95/wbash/issues/39)、`case` [#40](https://github.com/songyuhao95/wbash/issues/40)。剩余 48 组按改造量分桶（详见历史分析，当前仓库不保留 `target/` 内的路线图文件）：

- **夹具/接线为主（约 7 组）**：`arith`、`posixexp`、`posixexp2`、`quote` 等。先试跑 `run-<group>`，多数可能已能通过，只需登记与 helper；`iquote`、`nquote5` 已按此路径完成。
- **小修复（约 24 组）**：`cond`、`cprint`、`exp-tests`、`extglob`、`extglob2`、`extglob3`、`func`、`glob-test`、`globstar`、`heredoc`、`ifs-posix`、`intl`、`more-exp`、`posixpat`、`printf`、`read`、`redir`、`set-e`、`shopt`、`test`、`tilde`、`type`、`vredir` 等。
- **大特性（约 17 组）**：`builtins`、`comsub-posix`、`coproc`、`dbg-support`、`dirstack`、`errors`、`execscript`、`exportfunc`、`histexpand`、`history`、`jobs`、`lastpipe`、`nameref`、`new-exp`、`posix2`、`posixpipe`、`rsh`、`set-x`、`trap`、`varenv` 等。

`dollars` 已登记并通过：`dollar-at-star` 驱动从最初 268 行差异收敛到零差异。关键修复包括 `${parameter@Q}`（标量单引号复用、数组 `[@]` 保边界/`[*]` 按 IFS 首字符连接）、双引号内展开的空字段状态跟踪（`quoted_expansion_in_region` 与 `quoted_empty_positions`）、非空白 IFS 分隔符结束列表元素时的字段边界、`$@`/`$*` 默认值与 `:+` 展开按连接结果判断 `is_set`、`:=` 赋值前捕获 IFS 并用它切分回退文本，以及未引用默认词经带引号位置参数列表得到空值时的空字段保留规则。`${IFS=}` 在词内对后续 `$*` 的切分时序也按 Bash 4.4 对齐。

`posixexp`/`posixexp2`/`quote` 还依赖 POSIX 模式在解析期生效（`set -o posix` 之后双引号内 `${...}` 的单引号按字面处理）；当前实现先整段解析再执行，需要改成按完整命令增量解析才能推进，属于解析器结构调整。

共享前置能力（决定后续批次顺序）：

1. **辅助程序与驱动接线**：`explicit_group_files` 逐组手写；`recho`/`zecho` 已有共享 gnu-helper 与专用 helper 两种模式；`printenv` 等命令型 helper 需要时按同样方式补。
2. **非 0/1/2 描述符**：数字描述符 `3<`、`3>`、`N>&M` 已接入内建且 `mapfile` 组通过；`{fd}>` 动态描述符分配、向外部子进程传递 0/1/2 之外描述符仍未实现，阻塞 `redir`/`vredir`/`coproc`/`new-exp` 等组。
3. **Shell 选项引擎**：`set -o` 目前只接受 `nounset`、`allexport`、`posix`；`PIPESTATUS`、`pipefail`、`xtrace`、`restricted`、`lastpipe` 尚无实现；`shopt` 只有 9 个选项。它决定 `set-e`、`set-x`、`posix2`、`shopt`、`lastpipe`、`rsh`、`trap` 等组。

建议的下一批（一组一批或 3 个同类小组合并成批）：`posixexp`、`posixexp2`、`quote`（共用 POSIX 模式 `${...}` 扫描语义），之后 `arith`。再往后按“共享前置能力”优先级推进：先 `{fd}>`/描述符继承，再 Shell 选项引擎，再 `coproc`/`jobs`/`trap` 等大特性。

## 8. 已知缺口

- **变量与数组**：`declare -n` 已支持引用读写、`declare -p -n`、`typeset ±n`、`unset -n`、自引用/数组目标诊断与间接模式展开；整数组目标的数组读写/元素删除/关联元素访问已可用。元素目标（`x[0]`、动态下标）、循环引用告警细节、`typeset -i` 组合以及依赖 `coproc` 的子测试仍需补齐，因此 `nameref` 组未登记。索引数组与位置参数还有混合空白 `IFS`、字面前后缀、冲突的 `declare -a/-A` 类型、越界负下标长度展开差异；未配对 UTF-16 代理项的路径兼容缺口仍在。
- **展开与语法**：quote 家族 `${...}` 内引号/`}` 扫描、`printf %q` 未对齐。复杂重定向与 0/1/2 之外描述符（`{fd}>`、外部子进程继承）未完成。管道状态与错误传播、`[[` 全语法、`case`/extglob 边界、非 C locale 排序与等价类仍需逐组核对。
- **内建与状态**：完整启动选项与启动文件、`local` 选项与打印、完整 `declare -f`、`trap` 全量 `-p`/`-l`/信号语义、`read -t` 等其余 `read` 选项、函数体重定向、`set -e` 传播细节需逐项对照。`xpg_echo`、`set -o history`、`set -H` 目前为静默接受，行为尚未实现。
- **交互与作业控制**：作业状态变化通知、`fg`/`bg`、终端控制、提示符配置、编辑与补全需 Windows 原生验收（见仓库 issue #31）。历史扩展（`histexpand`）尚未实现。
- **目录与进程变量**：`cd`/`PWD`/`OLDPWD` 已有回归；`pwd` 逻辑/物理路径、链接遍历、`CDPATH`、当前 Shell 与子进程 PID 语义仍需补齐。

## 9. 最近验证记录

2026-12-10 完整复跑：Windows release 串行 360 项通过、1 项因沙箱 ACL 权限失败（`sed_in_place_keeps_a_protected_windows_dacl`，`setfacl` 报 `os error 5`）；固定 CentOS 全量矩阵 839/840，唯一失败 `acl-named` 同样受 ACL 权限限制；GNU 默认 79 组登记 31 组且全部通过（新增 `dollars`）；113/113 原名发布入口匹配（SHA-256 `652b1310fe0f1eb60941bee8688c641cb5e88f055b739a0d152e97b893cc006e`）；fmt 与 Clippy 干净。本批修复 `${parameter@Q}` 转换符、`$@`/`$*` 空字段保留与 `:+`/`:=` 展开时序、非空白 IFS 尾分隔符字段边界，并修正 `iquote` 中“未引用默认词包含带引号位置参数列表”的空字段保留；这些改动同时让 `dollars` 夹具差分归零。

## 10. 接手第一步

1. `git status --short --branch` 确认工作区干净、`main` 与 `origin/main` 同步；通读本文件。
2. 按第 5 节重建发布包、测试驱动与固定 CentOS 引用，运行一次完整 Windows 测试与矩阵，确认 Windows 测试通过、矩阵仅剩 `acl-named` 环境受限失败。
3. 从第 7 节的下一批候选开始：先试跑 `run-<group>` 驱动并做二进制差分，再决定登记组或先补共享前置能力。
4. 每批遵循：针对性用例 → 完整 Windows 验收 → 矩阵 → fmt/clippy → 更新本文件数字与进度 → 提交推送。

## 11. 建议技能

- `tdd`：为展开、内建或描述符行为先写公共入口红色测试，再实现。
- `diagnosing-bugs`：处理固定客体与 Windows 输出差异时，按证据链定位第一个真实偏差。
- `code-review`：较大批次合并前对照本文件与 issue 规格做一次审查。
  - `codebase-design`：涉及模块边界/接口调整（例如描述符继承、选项引擎）时使用。
- `grilling`：需要先确认规格边界（例如 interactive/job control 验收口径）时使用。

---

*本交接文档生成于 2026-12-10，基于当时仓库源码与完整复跑结果。仓库只保留一个 Markdown 文件（本文件）；构建产物与历史报告不进入版本库。*
