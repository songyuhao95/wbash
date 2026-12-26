# START_handoff — wbash 项目唯一权威交接文档

> 更新日期：2026-12-26（Asia/Shanghai）
> 项目根目录：`D:\syh_code\dsh-shell`  
> 文档地位：本文件是 wbash 唯一的权威项目文档、架构说明、开发规则与交接文档。`README.md` 只是入口指针，不承载状态或验收口径。发现新事实时先更新本文件，再开展下一批工作。

## 1. 项目目标

wbash 用 **Rust + Win32 原生**在 Windows x64 上实现一个与 Linux Bash 兼容的 Shell，不依赖 WSL、Cygwin、MSYS 或外部翻译层。

- 兼容基准：CentOS Linux 8.5.2111 x86_64 的 **GNU Bash 4.4.20-2.el8**。
- 不仅要覆盖脚本语法，还要覆盖启动/调用方式、展开、内建命令、管道/重定向、Shell 状态、作业控制、交互控制台与 Windows 语义投影。
- 同一可执行文件以自身文件名分派为 `cat.exe`、`grep.exe`、`sed.exe` 等 **133 个发布工具入口**，同时支持作为 Shell 子进程、`find -exec`、`xargs` 与 Shell 内建调用。
- 长期质量目标：持续登记并跑通 GNU Bash 4.4 默认 **79 个测试组**，保持固定 CentOS 全量差分矩阵不新增失败、Windows 原生串行测试通过、发布入口校验通过、fmt/clippy 干净。
- 当前目标覆盖 Bash 作业控制、进程信号、P0～P2 Shell 能力、Windows 交互、全命令 `--help` 和第 11 节列出的新工具。用户已授权为这批工具增加发布入口。功能交付后编写面向用户的 Markdown 使用指南。

## 2. 当前验收快照

本表记录 `posixpipe`/`time`、`intl`/UTF-8 字节语义、历史状态/`fc`、脚本历史展开、重定向/进程替换、Win32 额外描述符继承、目录栈内建、`DIRSTACK`/目录栈展开、trap 比较器平台差异、`test` 文件谓词、`getopts` 局部状态、`unset` 变量优先级、只读函数、`umask`/`enable`、`hash`/`shift`/`source` 诊断、脚本内建诊断位置、nameref 目标声明/数组保护与间接默认展开、`set -n`、`set -T/+T`、source 调用帧、`BASH_SUBSHELL`、`execfail`、参数模式替换性能和本批共享参数诊断修复后的验收结果。

| 验收项 | 当前实测结果 |
| --- | --- |
| Git | 仅 `main` 分支，本地与 `origin/main` 同步，工作区干净 |
| Windows x64 release 串行测试 | **476 通过 / 0 失败**，1 项测试忽略 |
| 固定 CentOS 全量差分矩阵 | **888 / 889 通过** |
| 矩阵唯一失败 | `acl-named`，环境 ACL 权限限制，历史已知非回归 |
| GNU Bash 4.4 默认 79 组 | **74 组已登记，全部通过，剩余 5 组** |
| 上游差分组 | **74 / 74 通过** |
| 发布工具入口 | **133 / 133 通过**（`scripts/verify-package.py`） |
| `cargo fmt --check` | 通过 |
| Clippy（`-D warnings`，all targets） | 通过 |
| 最后一次发布包 SHA-256 | `68db52b229afee2561c43924469c7577852dbba91915042a4292c7c90dce610e` |

说明：
- 发布包、测试驱动、矩阵输出和临时试跑脚本均为可重建产物，按第 4 节生成。
- 上面的发布包哈希是最后一次构建实测值；不同机器/工具链重建可能产生不同哈希，以新构建后的 `verify-package.py` 输出为准。
- 本批固定 CentOS 客体增加 proc 挂载和 `/dev/fd -> /proc/self/fd` 链接，修复参考环境中 Bash 进程替换的 `/dev/fd/N` 缺失；同时移除因该环境缺陷遗留的 `redir` 状态特判。官方比较器完成 **883** 项组合验证，唯一失败仍为 `acl-named`，`upstream-run-*` 为 **68/68** 通过。
- 矩阵比较使用独立的临时根目录以避开 ACL 回归用例对旧 `target/tmp` 的拒绝删除权限；这不会改变客体或功能断言。
- 本批完成 GNU `builtins` 组：补齐 `exec -c/-a/-l` 的环境与 `$0` 语义、数组默认展开、`xpg_echo`、`CDPATH` 搜索输出、source 缺失文件 Bash 诊断、`declare -f -p` 查询行为，并同步 Windows 平台夹具与官方环境警告。固定 CentOS 客体共完成 **882** 项比较，唯一失败仍为 `acl-named`，`upstream-run-*` 为 **67/67** 通过。
- 本批修复历史状态边界：`history -c` 在交互逐行夹具中不再误删下一条命令；脚本/标准输入记录器只抑制当前 `history -c` 单元。`fc -l` 范围编号、无替换规则的 `fc -s` 回放、`history -c` 自身回写、历史关闭状态抑制残留和 `shopt -q -o history` 查询语义均有回归覆盖。完整 Windows release 串行测试 **445/0/1**、发布入口 **133/133**、固定 CentOS 矩阵 **881/882**，唯一失败为 `acl-named`，`upstream-run-*` **67/67** 通过；包 SHA-256 为 `eca9a6c22389af6a673fd3b6a98f3579cac7729d3092efaf3c76504efef7fc02`。
- 本批登记 GNU `history` 并完成最新闭环：官方 `history` 组 **1/1** 通过，Windows release 串行 **446/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **882/883**，唯一失败仍为 `acl-named`，`upstream-run-*` **68/68** 通过；最新包 SHA-256 为 `73dc51720865038c6de1ebf74476fadf9c9c0d09bfb9907d5239212fd4b8a4f2`。
- 本批登记并通过 GNU `intl` 组：将 CentOS 缺失的 UTF-8 locale 映射到 `C.UTF-8`，仅移除 Windows 无法提供的 ISO-8859-1、Big5、SJIS codepage 子测试，并同步 `intl2.sub` 的 `/usr/bin/printf` 路径；`read -n/-N` 按 UTF-8 字符计数且不截断最后一个多字节字符，`test` 字符串比较、参数模式删除和错误/xtrace 显示统一按 Shell 字节语义处理。新增原始字节比较与 UTF-8 `read -n` 回归各 **1/1**。Windows release 串行测试 **448/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **883/884**，唯一失败仍为环境 ACL 限制 `acl-named`，`upstream-run-*` **69/69**；`cargo fmt --check`、Clippy 均通过；包 SHA-256 为 `03b6bc23ed62dabbbf7166ca37cf32cedcacdc15b0eccf9d6d12db95238fa890`。
- 本批登记并通过 GNU `posixpipe` 组：支持空反转命令 `!`/`! !`、`time`/`time -p`/`time --`、`time ! command`、嵌套 `time` 的单组计时输出和 `TIMEFORMAT` 的 `%R/%U/%S/%P` 基础格式；空 pipeline 在脚本行号更新时不再触发 panic，函数规范化打印也保留独立 `time` 的 Bash 形式。新增 Windows 回归 `timed_and_empty_negated_commands_match_bash_statuses`。Windows release 串行测试 **449/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **883/884**，唯一失败仍为环境 ACL 限制 `acl-named`，`upstream-run-*` **70/70**；`cargo fmt --check`、Clippy 均通过；包 SHA-256 为 `09e24c18a7c6a7029cc8154940f4fa3b763f25f9dd213f46fab498ed6f41fa78`。
- 本批修复普通 `declare/typeset` 对 nameref 目标的属性操作：`-a/-A/-i/-x` 和元素赋值先解析引用目标，再执行声明、数组元素写入和属性更新；复合数组下标保持原始表达式，既有引用链、数组元素和 `for` nameref 回归继续通过。新增 `declarations_follow_nameref_targets_for_array_and_integer_attributes`，Windows release 串行测试 **453/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **886/887**，唯一失败仍为环境 ACL 限制 `acl-named`，`upstream-run-*` **72/72**；`cargo fmt --check`、Clippy 均通过；包 SHA-256 为 `b96cce68154910d378881d9fe82f1e7976b791e85aa89914037c6330fa075488`。GNU 官方 `nameref` 组仍未登记，避免把未通过的长尾差分混入正式矩阵。
- 本批补齐 `set -n`/`set +n` 到 `noexec` 选项，并在运行阶段跳过命令；为 Shell 快照、显式子 Shell 和管道 worker 暴露正确的 `BASH_SUBSHELL` 深度；`shopt -s execfail` 下失败的 `exec` 保留脚本执行并返回失败状态。新增 3 项 Windows 回归，release 串行测试 **458/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 通过；固定 CentOS 矩阵 **886/887**，唯一失败仍为环境 ACL 限制 `acl-named`，所有 `upstream-run-*` **72/72** 通过；包 SHA-256 为 `7b147173ff0f01c8cc6b56fe1ff46d969b2d08b8b0f15cfe4c51d95b363c93f6`。GNU `execscript` 仍未登记：完整官方组在 Windows 上涉及 Unix 执行位、`/bin/*`、设备文件和终端语义，不能通过削弱 `.right` 断言或单侧夹具伪造。
- 本批完成 GNU `exportfunc` 组：支持非标准函数名的 `function` 定义与打印、`export -f`/`declare -fx` 的函数导出、子 Shell 函数导入、here-document 函数体保留，以及超过 16 个 here-document 的 Bash 风格诊断。同步修复参数全局替换的数组边界、脚本位置/行号诊断和 Windows 缺失文件错误；Windows release 串行测试 **458/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 通过；固定 CentOS 矩阵 **887/888**，唯一失败仍为环境 ACL 限制 `acl-named`，所有 `upstream-run-*` **73/73** 通过；包 SHA-256 为 `df12cf5b1af6f63cdabf7d7a8f8987715b59a9e64183133e2068531e785dd290`。GNU `dbg-support`、`dbg-support2`、`errors`、`execscript`、`nameref`、`new-exp` 仍未登记为通过。
- 本批实现 `caller` 会话内建和可序列化函数调用帧；支持调用层级输出、Bash 风格 `invalid number` 诊断，并让函数内 `FUNCNAME`、`BASH_SOURCE`、`BASH_LINENO` 共享调用帧数据。新增嵌套函数/源码数组回归。完整 Windows release 串行测试 **458/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 通过；固定 CentOS 矩阵 **887/888**，唯一失败仍为环境 ACL 限制 `acl-named`，所有 `upstream-run-*` **73/73**；发布包 SHA-256 为 `2976c79f9e42b94b04d01fbc3fb20cdb5e9f7d2817778ef8e506c71e3cc883e3`。GNU `dbg-support`、`dbg-support2`、`errors`、`execscript`、`nameref`、`new-exp` 仍未登记为通过。
- 本批将 `source` 纳入统一调用帧，补充嵌套 source 的 `FUNCNAME`、`BASH_SOURCE`、`BASH_LINENO` 动态数组上下文；`set -T/+T` 现在切换既有 `functrace` 选项，并新增短选项回归。针对 `dbg-support` 的官方单组试跑仍暴露 DEBUG/RETURN 触发时机、行号和 `BASH_ARGV/BASH_ARGC` 长尾差异，因此未登记该组，也未修改官方断言。完整 Windows release 串行测试 **458/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **887/888**，唯一失败仍为环境 ACL 限制 `acl-named`，所有正式 `upstream-run-*` **73/73**；发布包 SHA-256 为 `148707c0e6b06ceaade6301ef2bc873913699b66a518fc82fc5c8ddab4e02d11`。剩余 GNU 组仍为 `dbg-support`、`dbg-support2`、`errors`、`execscript`、`nameref`、`new-exp`。
- 本批补齐 Bash 参数转换共享能力：`${var@E}` 反斜杠转义、`${var@a}` 属性、数组与位置参数的 `@Q/@E/@A` 转换，以及 `${!prefix@}`/`${!prefix*}` 前缀变量名枚举；新增 Windows 回归覆盖转义、只读属性、数组声明和 Unicode-safe 变量名展开。完整 Windows release 串行测试 **465/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 均通过；固定 CentOS 矩阵 **887/888**，唯一失败仍为环境 ACL 限制 `acl-named`，所有正式 `upstream-run-*` **73/73**；最新包 SHA-256 为 `e90ab928e67ccb84b7889aa5d42ce3c6a81b2f769e5131a8cbdd04a7f8b3d819`。GNU `new-exp` 官方组仍因平台路径、历史/模式替换和临时路径等非本批差异未登记，正式通过组仍为 **73/79**。
- 本批完成 GNU `dbg-support2` 组的 DEBUG trap 返回码语义：DEBUG 处理器返回 `2` 时跳过当前命令，并覆盖被追踪函数入口的清理与状态恢复；新增 Windows 回归。Windows release 串行测试 **466/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 均通过；固定 CentOS 矩阵 **888/889**，唯一失败仍为环境 ACL 限制 `acl-named`，所有正式 `upstream-run-*` **74/74**；最新包 SHA-256 为 `430eb8659c3440c0b3d0e20157a49c8350e83a20ef9ba6b54764bfd32b307c4e`。`dbg-support` 仍因 DEBUG/RETURN 触发时机、行号和调用帧长尾差异未登记，正式通过组为 **74/79**。

- 本批补齐函数和 `source` 返回前的 `RETURN` trap 调度：处理器在返回前运行，恢复原命令状态与 `return` 请求，并新增函数/源码双路径回归。Windows release 串行测试 **467/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 均通过；固定 CentOS 矩阵 **888/889**，唯一失败仍为环境 ACL 权限限制 `acl-named`，所有正式 `upstream-run-*` **74/74**；最新包 SHA-256 为 `e69ab33d50c74ac7701430bcd967df990b02b44a2ecc3aa4d952a2026d417155`。`dbg-support`、`nameref`、`errors`、`execscript`、`new-exp` 仍未登记为通过，正式通过组为 **74/79**。
- 本批深化 `nameref` 的共享解析：引用环路检测改为基于已访问节点，避免固定步数后把赋值落到错误变量；已有 indexed/associative 数组不能被 `typeset -n` 错误替换，返回 Bash 风格的 `reference variable cannot be an array` 诊断。新增循环引用和数组保护回归。Windows release 串行测试 **470/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 均通过；固定 CentOS 矩阵 **888/889**，唯一失败仍为环境 ACL 权限限制 `acl-named`，所有正式 `upstream-run-*` **74/74**；最新包 SHA-256 为 `506f0c1fb98fcb5c772a26c20a7e2c9c20ba746bb6cb81b2eb12a101350863c1`。GNU 官方 `nameref` 组仍未登记，长尾差异集中在动态下标、复杂属性传播、readonly/诊断格式和 mapfile/read/coproc 目标。

- 本批修正 `readonly ref` 的 nameref 语义：只读属性落到引用目标，写目标时报告 Bash 风格的 `readonly variable`，同时保留 `for` 循环修改引用目标名称的既有行为；新增 `readonly_nameref_protects_the_target` 回归。临时 `nameref` 官方组试跑仍因动态下标、复杂属性传播、循环引用诊断和 `mapfile`/`read` 目标差异未登记。完整 Windows release 串行测试 **471/0/1**，发布入口 **133/133**，`cargo fmt --check`、Clippy `-D warnings` 均通过；固定 CentOS 全量矩阵 **888/889**，唯一失败仍为环境 ACL 限制 `acl-named`，正式 `upstream-run-*` **74/74** 通过；最新包 SHA-256 为 `3656fc55670e212709327f68d0436bee57197302fb33e63ed1149adc95d7dfd5`。
- 本批修复 `read -a` 与 `mapfile` 对 nameref 数组元素目标的 Bash 兼容诊断：先解析最终引用目标，拒绝 `values[0]` 这类数组元素作为整体数组名，并统一使用反引号诊断；新增 `read_and_mapfile_reject_nameref_array_element_targets` 回归。完整 Windows release 串行测试 **472/0/1**，发布入口 **133/133**，`cargo fmt --check`、Clippy `-D warnings` 均通过；固定 CentOS 全量矩阵 **888/889**，唯一失败仍为环境 ACL 限制 `acl-named`，正式 `upstream-run-*` **74/74** 通过；最新包 SHA-256 为 `d03c5c86d0e4cf712dfb7287fe1a3b75d95f3d64c7d3585503e2f8325229eeae`。GNU 官方 `nameref` 组仍未登记，剩余差异集中在循环引用、动态下标、复杂属性传播、readonly 诊断及 `coproc` 长尾语义。
- 本批深化内建错误兼容：只读函数持久化并禁止重定义/`unset -f`，补齐 `declare -fr`/`readonly -f` 查询；`unset` 支持函数/变量模式组合及变量优先级；`hash`、`shift`、`break`/`continue`、`source`/`.`、`declare`、`let`、`enable`、`umask` 等错误路径统一 Bash 风格诊断，且命令字符串不错误附加 `line 0`。`source` 与 `.` 现在使用正确的命令名、usage 和脚本位置；新增只读函数、错误选项和循环控制回归。完整 Windows release 串行测试 **474/0/1**，发布入口 **133/133**，`cargo fmt --check`、Clippy `-D warnings` 均通过；固定 CentOS 全量矩阵 **888/889**，唯一失败仍为环境 ACL 限制 `acl-named`，所有正式 `upstream-run-*` **74/74** 通过；最新包 SHA-256 为 `e4b6fa11217ecf4f6e07dee968dd30cf0695da48128d15d2563f10fdccab16b9`。GNU `errors` 仍未登记，官方单组差异主要集中在完整命令诊断格式、历史展开、信号/作业长尾和 Windows/Unix 路径语义。
- 本批继续收敛共享错误诊断：`exec`、`eval`、`command`、`set`、`shopt`、`export`、`read`、`kill` 和非交互 `bg`/`fg` 的非法选项、无效标识符、信号参数、usage 与脚本位置按 Bash 4.4 形式输出；`shopt -s -u` 明确拒绝同时设置和取消选项，`read` 的 command-string 路径不再泄露 `line 0`。新增差分试跑仍未登记 GNU `errors`，其余差异集中在 malformed command substitution、历史展开、复杂 nounset/数组诊断及 Windows/Unix 路径语义。Windows release 串行测试 **476/0/1**，发布入口 **133/133**，`cargo fmt --check`、Clippy `-D warnings` 均通过；固定 CentOS 全量矩阵 **888/889**，唯一失败仍为环境 ACL 限制 `acl-named`，所有正式 `upstream-run-*` **74/74** 通过；最新包 SHA-256 为 `68db52b229afee2561c43924469c7577852dbba91915042a4292c7c90dce610e`。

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
[IO.Directory]::CreateDirectory($env:TEMP) | Out-Null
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
cargo build --locked --release --target $native --bins
cargo test --locked --release --target $native -- --test-threads=1
Get-Process wbash -ErrorAction SilentlyContinue | Stop-Process -Force
.\scripts\package.ps1
cargo build --locked --release --target $native --bin wbash-test-driver
python .\scripts\verify-package.py .\target\wbash-windows-x64 --shell-driver ".\target\$native\release\wbash-test-driver.exe"
```

- 测试串行运行以复现验收条件；`tests/entry.rs` 覆盖正常调用、状态与副作用，`tests/interactive.rs` 用 ConPTY 覆盖多行/分页/中断，`tests/streams.rs` 覆盖管道与字节重定向。
- 数组定向测试：`cargo test --locked --release --target $native --test entry array -- --test-threads=1`。
- 手动性能基准（非默认门槛）：`cargo test --locked --release --target $native --test performance -- --ignored --nocapture`。
- Windows 测试数量和发布入口数量以第 2 节为基线。受限文件系统下 ACL 用例可能受环境权限影响，真实验收环境需允许 ACL 操作。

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
- 当前基线为 **889** 项中通过 **888** 项，唯一失败为 `acl-named`。矩阵因该环境失败通常返回 1，须确认失败集合只有该项且 `upstream-run-*` 全部通过。`upstream-run-redir` 的 CentOS 参考客体保留官方 `redir10` 进程替换差异和失败后遗留输出文件，Windows 侧必须无差异；比较器只对该已知客体状态做定点兼容。
- GNU 归档固定 SHA-256 由两个脚本校验；`WBASH_GUEST_TIMEOUT`（秒，默认 180）可调大慢机超时；比较阶段临时清理失败不影响结论。
- 矩阵必须使用**最新源码重建的发布包**运行，否则测到旧二进制。
- 试跑单个 GNU 组时，从 `bash-4.4.tar.gz` 解出完整 `tests/` 到临时目录，设 `THIS_SH`、`BASH_TSTOUT`、`TMPDIR`、`TEMP/TMP`，按组设置 `BASH_ENV` helper；`scripts/centos-reference.py::upstream_bash_tests` 是正式夹具与 helper 的唯一权威来源。临时试跑脚本和辅助文件留在构建目录。

## 5. 架构导航

入口顺序：`src/main.rs` → `src/lib.rs`（按 argv0、公共参数、内部工作进程标记分派）→ `src/interactive.rs`（调用模式/输入单元）→ `src/shell.rs`（解析/词/引用/复合命令）→ `src/pipeline.rs`（执行/展开/管道/重定向/状态）→ `src/shell_state.rs`（变量/函数/选项/作业/内建）。

| 模块 | 职责与接手要点 |
| --- | --- |
| `src/main.rs`、`src/lib.rs` | 程序入口；`builtin(name)` 工具分派、`Utility` 签名（`&[OsString]` + 输入/输出/错误流 → i32）；`run()` 初始化 `printf_time` 的 Shell 启动时间；内部工作进程标记包括 builtin、session builtin、stage、expansion、source 等。 |
| `src/interactive.rs` | 控制台读取、历史、次级提示、非交互入口、启动参数；`wbash-test-driver -c` 单行解析、`--wbash-test-session` 逐行夹具。 |
| `src/line_editor.rs`、`src/commands.txt` | Windows 原生行编辑、Tab 补全、历史搜索和快捷键；发布工具清单同时供打包与命令补全使用。 |
| `src/shell_help.rs`、`src/help_zh.txt` | 命令帮助目录和输出逻辑，供 Shell 内建与独立入口共用。 |
| `src/shell.rs` | 词法、复合命令、输入单元边界、引用与 Shell 词展开；区分引用/未引用字段边界；`eval`/POSIX 模式解析细节。 |
| `src/shell_text.rs` | Shell 文本、原始字节与 Win32 参数转换；内部私用区编码不可解码字节；`FieldSeparators` 等 locale 敏感工具。 |
| `src/glob.rs`、`src/shell_arithmetic.rs` | 模式匹配、locale 字符类、路径展开、GLOBIGNORE/globstar/nullglob/failglob；带副作用整数表达式与数组下标求值。 |
| `src/pipeline.rs` | `Session` 持有模式、退出状态、控制流、持久 `exec_streams`；执行复合命令、内建、重定向、管道、命令替换、worker 快照；`Streams` 管理 0/1/2 与 extra fd；`execute_prepared` 是命令分派核心。 |
| `src/shell_state.rs` | `ShellState` 可序列化快照：变量绑定、函数、位置参数、别名、选项、作业、命令缓存、trap；`execute` 分派内建；`read` 重写后的转义/IFS/timeout 实现；`kill` 信号表与内置；`trap` 列表；`hash` 表与 BASH_CMDS。 |
| `src/shell_builtins.rs` | `cd` 等共享内建、`BuiltinDiagnostics` 相关诊断、部分 shell builtin 辅助。 |
| `src/type_builtin.rs` | `type` 分类/输出与哈希感知查找；与 `command -v/-V` 共享分类；函数打印仍待完善。 |
| `src/function_print.rs` | 使用解析后的复合命令结构打印函数。对暂不支持的语法回退到既有打印逻辑。 |
| `src/printf.rs` | 格式解析、整数/浮点/字符串/`%b`/`%q`/`%n`、长度修饰符、诊断与输出缓冲；`printf_with_location_and_assignment` 供 ShellState 注入位置与 `%n` 赋值回调。 |
| `src/printf_time.rs` | `%(fmt)T` 的 strftime 常用指令、POSIX TZ/US DST、ISO/UTC 时间、Shell 启动时间记录。 |
| `src/ps.rs` | 原生 `ps`：Tool Help 进程快照、`OpenProcess`、映像路径、CPU/创建时间、会话 ID、内存计数、过滤/字段选择/排序；仅 Windows 语义子集。 |
| `src/windows_openssh.rs`、`src/scp_local.rs` | 调用系统 OpenSSH 并防止递归。`scp` 对本地路径提供 Unicode 复制、递归和时间/权限保留。 |
| `src/watch.rs` | 重复运行命令，管理终端显示、键盘控制、输出变化检测和文本截图。 |
| `src/nohup.rs` | Windows 控制台脱离、终端流重定向与作业脱离。 |
| `src/top.rs` | Windows 进程与系统资源采样、批处理输出和交互刷新。 |
| `src/bc.rs`、`src/jq.rs` | 十进制计算及 JSON 查询入口。分别使用任意精度整数和十进制数学库、jaq 过滤器引擎。 |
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
- 普通 `printf` 在当前 Shell 中同步执行，注入脚本位置和 `%n` 赋值回调，并在返回前刷新输出，避免交互行编辑擦除序列与输出交错。管道和 `find -exec` 仍走工作进程路径。
- `command -v/-V` 与 `type` 使用命令缓存快照/可变缓存；ShellState 中 `type` 命中会递增 hits；外部工具入口 `ps` 通过 `src/lib.rs` 注册并打包为 `ps.exe`。

## 6. 当前能力与测试覆盖

### 6.1 GNU 已登记并全部通过的 74 组
`cprint` 组已通过。
`vredir` 组已通过。
`cond` 组已通过。
`coproc` 组已通过。
`ifs-posix` 组已通过。
`func` 组已通过。
`builtins`、`dbg-support2`、`dirstack`、`heredoc`、`histexpand`、`history`、`intl`、`jobs`、`trap` 组已通过。
`alias`、`appendop`、`arith`、`arith-for`、`array`、`array2`、`assoc`、`attr`、`braces`、`case`、`casemod`、`comsub`、`comsub-eof`、`comsub-posix`、`dollars`、`exp-tests`、`exportfunc`、`extglob`、`extglob2`、`extglob3`、`getopts`、`glob-test`、`globstar`、`herestr`、`ifs`、`input-test`、`invert`、`iquote`、`lastpipe`、`mapfile`、`more-exp`、`nquote`、`nquote1`、`nquote2`、`nquote3`、`nquote4`、`nquote5`、`parser`、`posix2`、`posixexp`、`posixexp2`、`posixpat`、`posixpipe`、`precedence`、`printf`、`quote`、`read`、`redir`、`rhs-exp`、`rsh`、`set-e`、`set-x`、`shopt`、`strip`、`test`、`tilde`、`tilde2`、`type`、`varenv`。

### 6.2 剩余 5 组
- 大特性（5）包括 `dbg-support`、`errors`、`execscript`、`nameref`、`new-exp`。

### 6.3 共享前置能力与关键缺口
1. **非 0/1/2 描述符与动态 fd**：支持数字描述符、`{fd}` 分配、复制、移动和关闭，支持数组元素及 `read -u`、`mapfile`。Shell 子进程通过显式继承的 Win32 句柄恢复描述符，覆盖子 Shell、命令替换、管道、后台任务和脚本；stdin/`-c` Shell 入口也会恢复继承描述符。原生 Windows 程序没有 POSIX fd 编号映射。GNU `vredir` 与 `redir` 已通过。重定向支持 `<>`、`>|`、`noclobber`、`&>`、`&>>`、`|&`、POSIX 输入路径规则和输入进程替换；命令替换 worker 的内建错误保留父脚本名与行号。`ulimit -n` 的软硬限制由 Shell 状态保存并用于动态描述符分配。其他资源限制和数字描述符的完整上限语义仍待完善。Bash 4.4 未提供 `varredir_close` 选项。
2. **Shell 选项行为引擎**支持 `set -e`、`set -o errexit`、`wbash -ce` 和 `set -euo pipefail`。失败退出遵循 `if`/`while`/`until` 的条件、`&&`/`||` 的短路判断和 `!` 的例外规则，子 Shell 和命令替换按各自执行上下文处理。`inherit_errexit` 和 POSIX 模式可让命令替换继承 `-e`。前台管道按阶段记录 `PIPESTATUS`，启用 `pipefail` 时取最右侧非零状态。开启 `lastpipe` 且关闭 `monitor` 时，末段在当前 Shell 中运行，结束后恢复管道输入。`set -x`、`set -o xtrace` 和 `wbash -x` 支持输出展开后的命令、赋值、算术、条件和循环跟踪。跟踪默认写入标准错误。`PS4` 可引用 Shell 变量，命令替换与 `eval` 按嵌套层级重复前缀首字符。`BASH_XTRACEFD` 可将跟踪导向脚本中由 `exec` 持久打开的描述符，取消变量会关闭它并恢复默认跟踪目标。`shopt`、`lastpipe`、`set-e` 和 `set-x` 已纳入固定矩阵。额外描述符跨 worker 或交互输入继承、全部 `PS4` 提示符转义和完整作业控制仍待完善。
3. **`type`/函数系统**：关键字、内建、别名和哈希查找分类已接入。函数打印覆盖常见循环、here-document、嵌套函数、复合命令及 ANSI-C 引用。函数和 `source` 共用可序列化调用帧，动态维护 `FUNCNAME`、`BASH_SOURCE`、`BASH_LINENO`，`set -T/+T` 映射 `functrace`；DEBUG trap 返回 `2` 时会跳过当前命令。`type`、`func`、`heredoc` 和 `dbg-support2` 组已通过。复杂语法格式、DEBUG/RETURN 触发时机和更广的复合重定向长尾仍需继续推进。
4. **`nameref`**：支持标量引用、多级引用、数组和关联数组元素目标的读写、`unset`，并在 `for` 循环中维护 nameref 控制变量的目标名称；间接默认展开、Bash 风格 `declare -p` 转义和前缀临时赋值目标解析也已覆盖。引用环路按已访问节点检测，已有数组不能被错误转换为 nameref。已增加 Windows 回归覆盖。GNU 官方 `nameref` 组仍未登记，属性传播、动态下标、循环引用诊断和复杂 `declare -n` 组合仍有差异。
5. **其他大特性**：作业状态通知的长尾、历史扩展、`RETURN` trap 与更广的信号长尾、`eval`/here-doc 复杂解析、`errors` 等。
6. **locale 与原始字节**：`C`/`C.UTF-8` 的参数长度、模式删除、`read` 计数、`test` 字符串比较和诊断显示已统一覆盖主要 UTF-8/不可解码字节场景；Windows 不提供的 legacy codepage 测试仅做明确平台适配，剩余 locale 长尾仍需在 `intl` 之外继续验证。

### 6.4 已实现命令的深水区现状（本次周期新增/完善）

- **函数调用**维护 `FUNCNAME` 调用栈，支持正数 `FUNCNEST` 限制。递归调用按需扩展栈，避免固定深度限制。函数定义尾部的重定向在调用时求值，导出和导入函数时保留重定向。`declare -F/-f/-xf` 与 `type` 共享函数信息。POSIX 模式下函数调用前的赋值按 Bash 规则保留。GNU `func` 组已通过，另有 600 层递归回归。

- **函数导出**支持 `export -f`、`export -nf`、`declare -fx`、重定义和 `unset -f`。子 Shell 通过 `BASH_FUNC_name%%` 导入函数，支持连字符名称、非标准 `function` 名称及 here-document。导入只接受单个函数定义，拒绝附加命令。GNU `exportfunc` 组已通过；Windows 夹具以 `printf` 替代参考环境缺失的 Perl 生成器，不改变官方输出断言。
- **IFS 与 `read`** 保留混合空白和非空白分隔符产生的空字段，处理位置参数及数组展开。`read` 的最后一个变量保留应有的剩余分隔符和转义空白。GNU `ifs-posix` 与 `read` 组均通过。
- **`test`、`[`** 在 Shell 中读取当前选项、变量与 nameref 状态，支持 `-o/-v/-R`，包括数组元素和已设置的数组引用。`-O/-G` 比较 Windows 文件安全描述符和当前令牌。`-r/-w/-x` 检查 Windows 访问权限，`-x` 也支持目录。`-t` 根据当前重定向和额外描述符检查终端。`-c/-p` 检查 Windows 设备类型，`-N` 比较访问和修改时间。`/dev/fd/N`、`/dev/stdin`、`/dev/stdout` 和 `/dev/stderr` 在 Shell 重定向与文件谓词中使用当前描述符，`/dev/tty` 重定向连接原生控制台。Windows 不提供 Unix 块设备、套接字和特殊权限位，`-b/-S/-u/-g/-k` 返回假。GNU `test` 组已通过；特殊权限位仍按 Windows 平台语义返回假，夹具使用 Windows 可验证的路径和权限条件。
- **局部声明与 `getopts`**：普通函数局部声明继承外层标量值、整数属性和导出属性；`local OPTIND` 按 Bash 语义从空状态开始，避免嵌套 `getopts` 跳过选项，同时不破坏局部整数变量的继承。官方 `getopts` 组与 `test` 组均通过。
- **`UID`、`EUID`、`GROUPS`** 从 Windows 进程令牌投影，数字使用与 `id` 相同的 SID 末级 RID。`UID/EUID` 为只读，`GROUPS` 展开返回主组和启用组。不同 SID 的末级 RID 可能重复。声明打印保留 Bash 特殊数组的显示方式。
- **工作进程快照** 在命令替换和管道完成后释放对应快照，避免长脚本持续累积。

- **目录栈**：新增会话内建 `dirs`、`pushd`、`popd`，支持 `-c/-l/-p/-v`、`+N/-N` 旋转与删除、`pushd -n`、`DIRSTACK` 数组读写、`~N`/`~+N`/`~-N` 展开、`cd -L/-P` 和 `PWD`/`OLDPWD` 联动。路径处理保留中文 Windows 路径，诊断包含正确的内建名称、符号索引和边界错误。目录栈在未使用时懒加载，避免给普通复合管道强制创建 Shell 状态快照；已通过 GNU `dirstack` 组和 Windows rotation 回归。

- **历史与 `fc`**：脚本和标准输入模式在 `set -o history` 后自动记录命令，遵守 `cmdhist`/`lithist`、`HISTCONTROL` 和 `HISTIGNORE`；`HISTFILE` 使用 Shell 变量路径，支持中文路径、`history -a/-n/-r/-w` 和历史文件懒加载。新增 `fc -l/-n/-r/-s` 基础列表、逆序、范围、替换和命令回放，生成命令按实际回放文本进入历史；`history`、`fc` 均有公共 `--help`。历史展开支持 `!!`、事件编号/相对编号/前缀/包含匹配、词选择、修饰符、替换、`histchars`、`set -H/+H`、`:p` 和脚本行号诊断；按 Bash 输入行边界展开，脚本中的换行命令可回放上一条历史。`history` 组已通过：直接执行 `history` 内建时预先记录当前命令，`history -c` 仍只抑制当前记录，here-document 历史项保留 Bash 所需的尾换行，普通历史项去除尾部空白；非交互 Shell 初始化 `BASH_VERSION=4.4.20(1)-release`。`history -c` 在交互逐行模式清除当前已记录行而不吞掉下一条输入，脚本/标准输入模式显式跳过当前记录；`fc -l`、`fc -s` 和 `shopt -q -o history` 的状态/编号语义均有 Windows 回归。Windows 回归覆盖历史文件、`fc -s` 和脚本历史展开；`history_words` 还按 Bash 规则分隔重定向词（如 `2> /dev/null`）。`fc -e` 完整编辑器语义和更广脚本诊断前缀差异继续保留。

- **`umask` 与 `logout`**：新增会话内建 `umask`，支持八进制掩码、`-S` 符号权限显示、`-p` 可重放输出、符号模式修改和 Bash 风格错误诊断；Windows 下掩码保存在 Shell 状态中，用于脚本兼容语义，不虚构 Unix ACL。`logout` 在非登录 Shell 中报告 `not login shell: use \`exit\`` 并继续脚本执行，登录 Shell 路径复用退出请求。两者均加入 `--help` 公共帮助目录和 Windows 回归。
- **`enable` 与 `umask` 格式**：新增会话内建 `enable`，支持 `-n` 禁用/恢复内建、`-a/-p/-s` 列表输出，并让 `type`、`command -v/-V`、实际分派和补全共享禁用状态；`enable --help` 纳入公共帮助。`umask` 的数字输出统一为 Bash 四位八进制（例如 `0022`），`set -p/+p` 接受 Bash 兼容的 privileged 选项。新增 Windows 回归覆盖内建禁用恢复及四位输出。

- **条件表达式**支持 `[[ ... ]]` 的算术比较、短路求值、扩展模式与 `nocasematch`。正则匹配更新 `BASH_REMATCH`，保留引用与字符类语义，非法正则返回 2。已通过 GNU `cond` 组。正则实现仍受底层引擎和 Windows locale 支持范围限制。

- **`jobs`、`wait`、`kill`、`fg`、`bg`、`disown`** 共享作业规格解析，支持 `%编号`、`%+`、`%%`、`%-`、命令前缀、`%?子串` 和交互式 `%编号` 前台快捷语法，并报告歧义。支持 `jobs -l/-p/-n/-r/-s/-x`、`wait -n`、无参等待返回 0，以及按 PID 查询已等待的退出状态。作业编号复用空位，作业状态诊断保留脚本名和行号。受控后台作业可用 STOP/TSTP 等停止，通过 CONT、`bg` 或 `fg` 恢复。Windows 通过动态加载的 NT 进程操作暂停作业内进程，失败时恢复已暂停的进程。外部进程和当前 Shell 的停止仍受限制。由后台启动的作业继承空输入，`fg` 目前负责恢复和等待，尚未接管终端输入。
- **Windows 信号与后台作业**为每个后台作业创建独立 Job Object，终止作业时同时结束其受控后代。前台 Ctrl+C 不影响后台作业。Shell 可通过 `trap` 订阅信号，其他 wbash 进程可用 PID 或作业规格投递。等待期间收到已订阅的信号会中断 `wait` 并执行处理器。未订阅且无法映射的停止和继续信号返回错误。后台状态文件由子进程读取后清理，保证交互命令结束后仍可加载。

- **命令帮助**通过 `命令 --help` 显示中文用途、常用选项和示例。133 个发布入口与现有 Shell 内建共用帮助目录，发布校验逐一比较 Shell 和独立入口的输出。同名函数仍优先执行。各命令的其他选项和平台限制以实现为准。

- **Windows 行编辑**使用原生控制台输入事件和屏幕缓冲区，支持 Tab 补全命令、变量、Unicode 文件与目录，支持上下键浏览历史和 Ctrl+R 反向搜索。常用编辑键包括 Home、End、方向键和 Ctrl+A/E/B/F/U/K/W。Ctrl+C 取消当前输入，空行 Ctrl+D 退出。多行命令和 here-document 使用次级提示符。Windows Terminal 启动失败时回退到原生控制台。Tab 连按可列出多个候选项。补全使用当前 Shell 的别名、函数、变量和 PATH，命令清单与打包共用。
- **可编程补全**新增 Shell 内建 `complete`、`compgen`、`compopt`，规则随 Shell 状态传递。支持词表、函数、命令、文件模式、常用动作、过滤及前后缀，支持默认和空行规则。Tab 可调用 Shell 函数，提供 `COMP_LINE`、`COMP_POINT`、`COMP_WORDS`、`COMP_CWORD` 和 `COMPREPLY`，并读取动态 `compopt` 设置。已验证规则隔离、词表展开、命令生成及 ConPTY 补全。用户组、服务、绑定等动作仍受 Windows 数据源与行编辑能力限制，复杂引用和 Bash 补全长尾需继续验证。
- **`bc`** 支持流式输入、文件、变量赋值、十进制运算、精度控制、平方根和 `-l` 数学函数。指数、精度和部分数学参数设有资源上限。当前仍缺少用户定义函数、数组、循环、条件语句和完整进制转换；`-s/-w/-i` 尚未实现完整 GNU 行为。继续补充语言语义与参考测试。
- **`jq`** 通过 jaq 编译和执行 JSON 过滤器。支持文件和标准输入、原始输入输出、聚合、常用格式选项、变量绑定、`$ARGS`、`$ENV`、`input/inputs` 和退出状态。GNU jq 与 jaq 的过滤器细节可能有差异，模块搜索等功能仍需补充。
- **`top`** 支持批处理、刷新次数和间隔、PID 筛选、常用字段排序、命令行显示、空闲过滤及宽度限制。交互支持退出、刷新和排序切换。CPU 使用率根据采样差值计算，首帧使用进程生命周期均值。Windows 不提供完整 Linux 任务状态和 procps 字段。已验证双帧采样、PID 筛选、Shell 入口与无效字段。
- **`nohup`** 在无控制台的进程中运行命令并返回其退出状态。终端输入设为不可读，终端输出追加到 `nohup.out`，必要时回退到 HOME。终端错误输出重定向到标准输出。允许子进程显式脱离 wbash 作业，已验证 Shell 被终止后子进程继续运行。外层 Windows 作业策略可能禁止脱离，此时发出警告并在该作业内运行。脱离的进程也不受 wbash 作业终止操作控制。
- **`watch`** 支持间隔、直接执行、标题、变化和稳定退出、失败退出、差异高亮、换行、跟随、颜色及文本截图。默认通过 wbash 执行命令，`-x` 直接查找可执行文件。交互时可用 `q` 退出、空格重跑、`s` 保存截图。重定向输出可用 `-g`、`-q` 或 `-e` 结束。当前差异按显示行高亮，终端按可见区域裁剪。已测试重复执行、变化退出、命令失败和选项冲突。
- **`ssh`、`scp`** 使用 Windows 系统 OpenSSH，默认从系统 OpenSSH 目录查找客户端。可通过 `WBASH_OPENSSH_DIR` 指定可信安装目录。两者提供 `--help`，远程参数交给 OpenSSH。`scp` 的纯本地复制原生支持 Unicode、`-r`、`-p`、`-q`、`-C`。已验证客户端版本、参数转发、中文路径和 Shell 重定向。真实远程连接尚未进行端到端验证。
- **`pgrep`、`pkill`** 共享 Windows 进程快照、正则匹配、父进程和会话筛选。支持精确匹配、忽略大小写、反选、最新和最旧进程。`pgrep` 可输出名称、命令行或计数。`pkill` 支持 0、TERM、KILL，发送前核对进程创建时间以防 PID 重用。完整命令行通过动态加载的 `NtQueryInformationProcess` 查询，受保护进程可能不可见。该信息类属于 Windows 内部接口，查询失败时跳过对应进程。
- **`id`、`clear`** 使用 Windows 原生接口。`id` 从进程令牌读取用户、主组和启用的组，支持 `-u/-g/-G/-n/-r/-z`。数字 ID 使用 SID 的末级 RID，跨域可能重复。其他账户可用 `-u` 查询，组查询需要该账户的令牌。`clear` 启用控制台 VT 输出并恢复原模式，`-x` 保留滚动缓冲。两者均支持 `--help`。
- **`uname`、`timeout`** 接入 uutils 0.13.0。`uname` 报告 Windows 平台信息；`timeout` 使用 Windows 进程组与 Job Object 管理超时。定向测试覆盖平台名称、子命令状态、超时状态和无效时长；两种入口均支持 `--help`。
- **`date`、`env`** 接入 uutils 0.13.0，支持 Shell 调用、独立入口和 `--help`。公共测试覆盖 UTC 固定时间、无效日期、清空环境及子命令退出码；发布校验覆盖固定输出与帮助。
- **`expr`、`seq`、`sleep`、`yes`** 接入现有 uutils 0.13.0 分派，支持 Shell 调用、独立 `.exe` 和 `--help`。差分覆盖表达式优先级、模式捕获和零值退出码，递减补零序列，多个小数等待时长，以及 `yes` 管道读端提前关闭。Windows 上 `yes` 在读端关闭后静默返回 `0`，SIGPIPE 退出状态属于后续信号兼容范围。
- **`ps`**：原生 Windows 实现；`-e/-A/-a`、`-p`、`-q`、`--ppid`、`-C`、`-o/--format`、`--no-headers`、`-f`、`-h`、`--sort=KEY`/`-r`；字段 `pid/ppid/sid/sess/session/nlwp(thcount)/pri/rss/vsz/etime/time/comm/command(args)`；ToolHelp + OpenProcess/QueryFullProcessImageNameW/GetProcessTimes/ProcessIdToSessionId/GetProcessMemoryInfo；`ps.exe` 独立入口已打包。限制：Windows 语义子集，无 Unix UID/TTY/进程组；受保护进程内存可能为 0；未实现全部 procps 选项。
- **`printf`**：GNU `printf` 组已登记；支持标准整数/字符串/字符/`%b`/`%q`、`%f/%F/%e/%E/%g/%G`、长度修饰符、`%n`、`%(fmt)T`（TZ/DST、-1/-2、字段/嵌套括号）、主要诊断/行号/缓冲顺序。限制：`%a/%A`、更广多字节/时间长尾等仍可继续补齐。
- **`read`**：GNU `read` 组已登记；支持 `-a/-d/-n/-N/-p/-r/-s/-t/-u`、续行/转义、IFS 多字节 C.UTF-8 数组切分、超时和位置诊断。限制：更复杂多字节 IFS 标量切分等 Bash 长尾仍可收敛。
- **`exec`**：支持持久重定向（标准输入/输出/错误、追加、额外 fd）与命令执行后退出。限制：真正 `execve` 式进程替换、完整 `-c/-a/-l`、跨函数/管道所有持久化边界仍需核对。
- **重定向与进程替换**：补齐 `<>`、`>|`、`noclobber`、`&>`、`&>>`、`|&`，并实现输入进程替换的同步回收和临时文件清理。Windows 启动的 wbash 子进程通过显式句柄列表继承额外 fd；stdin/命令字符串入口会将其放入 Shell 描述符表。POSIX 输入重定向跳过 pathname expansion，重定向失败保留原始操作数；命令替换中的 `echo` 等内建错误带父脚本名和行号。GNU `redir` 已通过；固定 CentOS 参考客体仍按官方 `redir10` 差异记录。
- **`type`/`command`**：关键字、内建、函数和别名分类，`expand_aliases` 开关、脚本行号诊断、hash-aware `type -p/-t/-a/描述` 与 `command -v/-V`、`command -p` 基础分派。`type` 和 `declare -f` 共用打印逻辑，已通过 GNU `type` 和 `arith-for` 组。嵌套复合命令保留 here-document 原文。复杂格式及部分路径与哈希交互仍需完善。
- **`coproc`** 支持简单命令、花括号和圆括号复合命令，以及复合命令的可选名称。双向管道通过数组和 PID 变量暴露，移动或关闭描述符后更新数组。等待完成后释放对应描述符。由 wbash 发出的终止信号与正常高退出码分别处理。GNU `coproc` 组已通过。多个协同进程的通知和生命周期边界仍需继续验证。
- **`kill`/`trap`**：`kill -l` 和 `trap -l` 共享信号表。`trap -p [signal]` 可筛选已注册处理器。`kill` 支持 `-l/-s/-n/-信号`、PID、`%job` 和 `-0`，终止状态为 `128 + signal`。`ERR` 在符合失败条件时先于 `errexit` 运行，处理器可读取失败时的 `$?`、`PIPESTATUS` 与 `BASH_COMMAND`。`DEBUG` trap 已在命令、函数和 `declare -ft` 函数追踪中执行；子 Shell 的 `EXIT` trap、继承的忽略信号、后台作业完成产生的 `SIGCHLD` trap 已接入。`set -E`、`set -o errtrace` 与启动参数 `-E` 控制 `ERR` 向函数、子 Shell 和命令替换继承。GNU `trap` 组与 `trap2.sub` 已通过固定差分。`RETURN` trap、复合命令的全部 `BASH_COMMAND` 格式和更广信号长尾仍待完善。
- **`xargs`**：在 `-0/-r/-n/-I/-i/-t` 基础上新增 `-d/--delimiter`、附加式 `-nN/--max-args=N`、`-E/--eof`、`-L/--max-lines`、`-s/--max-chars`、`-x/--exit`；`-t` 在普通批量/`-L` 回显；`-L` 续行/空行规则、`-E` 标记、`-r` 空输入；限制：`-P` 并发、`-p` 交互、`--show-limits`、`-L` 与 `-n/-s/-x` 的完整组合仍未实现。
- **`command` 哈希/缓存**：`command_cache` 分桶、hits、BASH_CMDS；`type`/`command` hash-aware；外部执行 PATH 解析与缓存已在主流程接入。

## 7. 工程规则与常见坑（必须遵守）

1. **唯一工程交接文档**：工程状态、规则和验收口径统一维护在 `START_handoff.md`。`README.md` 只做入口指针。面向用户的 Markdown 使用指南在本轮功能完成后单独编写。每批完成后更新本文件的当前基线、能力和验证结论。测试报告和临时分析留在构建目录。
2. **批次闭环**按以下顺序执行。针对性测试 → `cargo fmt --check` / Clippy → 最新源码重建 release → 完整 Windows 串行 → package + `verify-package.py` → 固定 CentOS 全量矩阵 → 更新 START_handoff → 英文提交并推 `origin/main`。对照第 2 节基线，矩阵不得新增失败，验收必须使用最新二进制。
3. **良好代码习惯**：改前读代码/夹具；用最小范围补丁；保持模块边界；不加与任务无关的依赖/文件；不提交 `target/`、`__pycache__`、临时脚本、报告、日志、凭据。提交信息简短英文（例：`Add xargs max-lines logical grouping`）。保持 `main` 单分支、工作区干净。
4. **不削弱测试**：GNU 测试的 `.right` 与断言是基线；Windows 平台差异只允许适配路径/临时目录/宿主机工具/控制台可见化等，且必须两侧 helper 语义一致，不能为了过测试删断言或单侧“凑输出”。新增行为优先补公共入口或针对性回归。
5. **禁止修改用户环境文件**：`Linux_test.txt`（若存在）只读、用户所有；不得修改、移动、发送或泄露。
6. **沙箱/工作规则**：当前会话文件策略为 `danger-full-access`，审批默认禁用；不设置 `sandbox_permissions`。AI 代理若用保留 mtime 的编辑方式，构建前需 `touch` 源文件；普通 apply_patch 不需要。运行 wbash/驱动前设置 `TEMP/TMP/TMPDIR`。打包前停止残留 `wbash` 进程；若发布目录被占用则清理后重打。QEMU 慢机可设 `WBASH_GUEST_TIMEOUT`。`git push` 认证失败可执行一次 `gh auth setup-git`。
7. **测试夹具补充**：向 GNU 组登记需在 `scripts/centos-reference.py` 的 `explicit_group_files` 添加组文件、在 `helper_groups`/专用 helper/BASH_ENV 接线；`.right` 二进制比对可能含控制字节。`printf` 的 Windows 适配仅替换外部时间来源（固定时间戳）并使用 `C.UTF-8`；`read` 适配 `/tmp/IN`→相对文件、`delay` helper（Linux `sleep` / Windows PowerShell `Start-Sleep`）、`cat`、超时示例初值；两端 helper 与超时预算必须都评估。
8. **Windows 交互注意**：普通 `printf` 同步输出并刷新，保留脚本位置与 `%n` 回调。修改后需重复运行 ConPTY 函数测试，检查输出与行编辑控制序列是否交错。
9. **未追踪产物**：`.gitignore` 已忽略 `/target/`、`__pycache__/`；交接前仍需删除以保持项目干净。

## 8. 最近验证记录

- 2026-12-24，登记并通过 GNU `trap` 组，补充 `DEBUG` 命令级触发、`declare -ft` 函数追踪、子 Shell `EXIT` trap、继承的忽略信号和后台完成作业的 `SIGCHLD` 分派，同时保持管道 xtrace 顺序。Windows release 串行测试 **431 通过 / 0 失败 / 1 忽略**，发布入口 **133/133**，固定 CentOS 矩阵 **875/876**，GNU 上游组 **62/62**。矩阵唯一失败仍为环境 ACL 限制 `acl-named`，`fmt` 和 Clippy 通过；最新发布包 SHA-256 为 `4b6c7df33f7a5e9c3ad954ec8e6f6b561cedde9a6866cbcc1d004ebd021acf18`。
- 2026-12-24，补充 nameref 数组元素目标解析、引用链读写、`unset` 目标处理和 `for` 循环控制变量目标更新，新增定向回归 **3/3**。Windows release 串行测试 **432 通过 / 0 失败 / 1 忽略**，发布入口 **133/133**，固定 CentOS 矩阵 **876/877**，GNU 上游组 **62/62**。矩阵唯一失败仍为环境 ACL 限制 `acl-named`，`fmt` 和 Clippy 通过；最新发布包 SHA-256 为 `bfbfd21c9075a9bfa41186907ecc6ae2cb44df502b6bd42b46c44e40e9f9a898`。
- 2026-12-24，新增 `dirs`、`pushd`、`popd` 和持久 `DIRSTACK`，登记并通过 GNU `dirstack` 组；修复目录栈默认状态导致的复合管道快照开销及 Windows 重定向拒绝访问问题，并将 trap 参考差异限制为官方允许的空 diff 或仅行号 diff。Windows release 串行测试 **435 通过 / 0 失败 / 1 忽略**，发布入口 **133/133**，固定 CentOS 矩阵 **877/878**，GNU 上游组 **63/63**。矩阵唯一失败仍为环境 ACL 限制 `acl-named`，`fmt` 和 Clippy 通过；最新发布包 SHA-256 为 `88ad262aeba46c0989ef11ba38a41bac16547aab46b71d81b0d439266f57763a`。
- 2026-12-24，完善 GNU `redir` 组：补齐 `<>`、`>|`、`noclobber`、`&>`/`&>>`、`|&`、POSIX 输入重定向和输入进程替换；修复 Windows Shell 子进程在 stdin/`-c` 入口的额外 fd 继承，并为命令替换 worker 的 `echo` 错误恢复父脚本名与行号。Windows release 串行测试 **435 通过 / 0 失败 / 1 忽略**，发布入口 **133/133**，固定 CentOS 矩阵 **876/877**（报告共 **877** 项，唯一失败 `acl-named`），GNU 上游组 **64/64**。`cargo fmt --check`、Clippy 和全部 Windows 测试通过；最新发布包 SHA-256 为 `2d8ffa0543dffcb6771490641eeeecbd229cafdb4bc0bc4eef245bd789cfa0ab`。
- 2026-12-24，完成 GNU `test` 组并修复 `getopts` 长尾：补充 `/dev/fd/*` 与标准描述符文件谓词、`[` 的 `found ]` 诊断和 Windows 路径/权限夹具适配；普通局部声明恢复 Bash 的外层值继承，仅让 `local OPTIND` 从空状态开始。Windows release 串行测试 **435 通过 / 0 失败 / 1 忽略**，发布入口 **133/133**，固定 CentOS 矩阵 **879/880**（唯一失败 `acl-named`），GNU 上游组 **65/65**；`cargo fmt --check`、Clippy 和全部 Windows 测试通过。最新发布包 SHA-256 为 `c7d4af2cd074fa1d3c0ec47506168ebb40bac7680f5db4f913feee98d7655563`。
- 2026-12-24，完善历史与 `fc`：脚本/标准输入自动历史记录、Shell 变量 `HISTFILE`、`HISTCONTROL`/`HISTIGNORE`、`cmdhist`/`lithist`、`fc -l/-n/-r/-s`、历史命令回放和中文路径历史文件；新增 `fc` 公共帮助与 1 项 Windows 回归。`cargo fmt --check`、Clippy、Windows release 串行测试 **439/0/1** 通过，发布入口 **133/133**，固定 CentOS 矩阵 **879/880**，`upstream-run-*` **65/65**，唯一失败仍为 `acl-named`；包 SHA-256 为 `0159b818e9c0fac10068e7f26beed6c5503c8c93713549ccc2a93c5e2587964c`。官方 `history` 组试跑仍未通过，未登记入正式矩阵。
- 2026-12-24，继续完善历史展开：补齐事件/词范围/修饰符/替换、`histchars`、`set -H/+H`、`:p`、懒加载和 `HISTSIZE`/`HISTFILESIZE`，修复脚本历史诊断与 `history -c` 输出，并新增脚本模式 `!!` 回归；同时允许 trap 官方差分接受信号调度造成的 `a/d` 顺序变化。`cargo fmt --check`、Clippy、Windows release 串行测试 **441/0/1** 通过，发布入口 **133/133**，固定 CentOS 矩阵 **879/880**，`upstream-run-*` **65/65**，唯一失败仍为 `acl-named`；包 SHA-256 为 `9b16427da57fac05b0f4254d8ade2bfeb50ad1d082f6b2d5a333e0d950401b2d`。官方 `history`/`histexpand` 组仍未登记，动态 `/dev/fd` 和完整 `fc -e` 等差异保留待后续批次。
- 2026-12-24，登记并通过 GNU `histexpand` 组：补齐官方 `history.list` 夹具、Windows 临时历史路径和 Shell 入口适配；参考客体挂载 proc 并提供 `/dev/fd` 链接，使进程替换测试与 Bash 4.4 一致；历史词切分补齐带文件描述符的重定向边界。`cargo fmt --check`、Clippy、Windows release 串行测试 **441/0/1** 通过，发布入口 **133/133**，固定 CentOS 组合验证 **880/881**，`upstream-run-*` **66/66**，唯一失败仍为 `acl-named`；包 SHA-256 为 `933b39ad267267ad1e2b4b749bb727541ab60172996aa14d0d1de95501f8068c`。官方 `history` 组仍未登记，`fc -e` 完整编辑器语义和更广脚本诊断前缀继续保留。
- 2026-12-24，新增 `enable` 内建并统一禁用内建状态在 `type`、`command`、命令分派和补全中的投影；`umask` 数字输出改为 Bash 四位八进制，`set -p/+p` 接受兼容选项。定向 `enable`/`umask` 回归 **4/4**，`cargo fmt --check`、Clippy、Windows release 串行测试 **441/0/1** 通过，发布入口 **133/133**，固定 CentOS 组合验证 **880/881**，`upstream-run-*` **66/66**，唯一失败仍为环境 ACL 限制 `acl-named`；包 SHA-256 为 `d4cb27bc08b15e0b3efa5b730d26244c81bb2b316007eb1c02fd050cc8a9af93`。
- 2026-12-24，继续深化历史共享能力：`fc` 支持多重 `pat=rep`、复用上一条替换规则、负数历史规格、默认/逆序范围和 Bash 风格无编号列表；`fc -e cat` 可回放多行命令；历史/`fc` 诊断接入脚本名与行号；Windows 仅将 `/dev/null` 映射到 `NUL` 的历史文件路径，避免影响普通路径语义。定向历史回归 **2/2**，`fmt`、Clippy、Windows release 串行、发布入口 **133/133** 通过，最新包 SHA-256 为 `bb6e7ceb115e2bd95f161ef1de2ff09de8dcb011343746a879edae07e0159638`。官方 `history` 组仍未登记；固定矩阵 CentOS 侧全部通过，Windows 夹具本轮出现 `dirstack` 宿主超时与一次作业启动拒绝访问，重试后仅剩 `acl-named` 与 `dirstack` 宿主超时，未作为新的功能失败登记。
- 2026-12-25，修复 `eval` 前置赋值作用域：默认模式下 `eval` 的前置赋值仅在本次调用中可见，POSIX 模式下仍按特殊内建规则保留；`umask -p -S` 现在打印可重放的 `umask -S ...` 形式。新增针对性回归 **2/2**；`cargo fmt --check`、Clippy `-D warnings`、Windows release 串行测试 **443/0/1** 通过，发布入口 **133/133**。固定 CentOS 矩阵 **880/881**，唯一失败 `acl-named`，GNU 组 **66/66** 通过；发布包 SHA-256 为 `82ab00aed20ecf26b663f4b9ef31431c4a39262b36926231671666c4b719809a`。完整 GNU `builtins` 组试跑仍失败于多项尚未兼容的 Shell 语义及 Windows 夹具平台差异，因此未登记进正式矩阵；继续推进时需拆解这些差异并保持官方 `.right` 断言。
- 2026-12-25，完成 GNU `builtins` 组：补齐 `exec -c/-a/-l` 的环境与 `$0` 语义、数组默认展开、`xpg_echo`、`CDPATH` 搜索输出、source 缺失文件 Bash 诊断、`declare -f -p` 查询行为，并同步 Windows 平台夹具与官方环境警告。`cargo fmt --check`、Clippy `-D warnings`、Windows release 串行测试 **443/0/1** 通过，发布入口 **133/133**；固定 CentOS 矩阵 **881/882**，唯一失败仍为环境 ACL 限制 `acl-named`，`upstream-run-*` **67/67**；发布包 SHA-256 为 `c566b79707923454a9eb85ce9e2fad49e8c5b110d9cefc3f26d4d4a6821906bc`。`builtins` 夹具仅做 Windows 路径、FIFO、`/dev/null`、locale 和宿主工具适配，未削弱官方 `.right` 断言。
- 2026-12-25，修复历史清除与交互逐行记录的边界：`history -c` 不再吞掉下一条交互命令，脚本/标准输入记录器显式抑制当前命令；同时修复 `fc -l` 范围编号、无替换规则的 `fc -s`、`history -c` 回写、历史关闭状态抑制残留和 `shopt -q -o history` 查询。新增历史定向回归并通过 4 个发布矩阵历史案例。`cargo fmt --check`、Clippy `-D warnings`、Windows release 串行测试 **445/0/1** 通过，发布入口 **133/133**；固定 CentOS 矩阵 **881/882**，唯一失败仍为环境 ACL 限制 `acl-named`，`upstream-run-*` **67/67**；发布包 SHA-256 为 `eca9a6c22389af6a673fd3b6a98f3579cac7729d3092efaf3c76504efef7fc02`。官方 `history` 组仍未登记，`fc -e` 完整编辑器语义和更广脚本诊断前缀继续保留。

- 2026-12-25，登记并通过 GNU `history` 组：脚本历史在直接执行 `history` 内建时预先记录当前命令，保持 `history -c` 抑制语义；here-document 历史项保留 Bash 所需的尾换行，普通历史项继续去除尾部空白；同时初始化非交互 Shell 的 `BASH_VERSION=4.4.20(1)-release`。新增官方 `history` 夹具、Windows 临时历史路径和 `/bin/sh -c` 入口适配。Windows release 串行测试 **446/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **882/883**，唯一失败仍为环境 ACL 限制 `acl-named`，`upstream-run-*` **68/68**；`fmt`、Clippy 均通过；包 SHA-256 为 `73dc51720865038c6de1ebf74476fadf9c9c0d09bfb9907d5239212fd4b8a4f2`。`fc -e` 完整编辑器语义和更广脚本诊断前缀继续保留。
- 2026-12-25，登记并通过 GNU `comsub-posix` 组：修复 `$((...))` 与命令替换的歧义解析、跨行算术展开函数打印中的 `<<`/`>>` 保留，以及不完整 `if` 命令替换的 Bash 风格诊断行号和源码空格；新增对应 Windows 回归，夹具仅做 `/bin/cat` 路径适配。Windows release 串行测试 **449/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **886/887**，唯一失败仍为环境 ACL 限制 `acl-named`，`upstream-run-*` **72/72**；`cargo fmt --check`、Clippy 均通过；包 SHA-256 为 `6eca0828a3efafe3e0f53f36baf42d7ce5db88414225e2a2d717b5c480f472c3`。
- 2026-12-25，统一 `alias`、`unalias` 及其他会话内建的脚本诊断位置：脚本调用时错误包含脚本名和行号，交互调用仍保持 `wbash:` 前缀；新增 `alias`/`unalias` 位置回归，未将尚未通过的 GNU `errors` 组登记入正式矩阵。最新 release 串行测试各套件合计 **453 通过 / 0 失败 / 1 忽略**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 通过；固定 CentOS 矩阵 **886/887**，唯一失败仍为环境 ACL 限制 `acl-named`，所有 `upstream-run-*` **72/72** 通过；包 SHA-256 为 `b1c19e5ee48c1a55ee673810ae584f9440e8a935d501b22edb8d14da3d9059e5`。
- 2026-12-25，补齐 `declare/typeset +r` 的只读属性移除和 `+t` 的函数追踪属性移除，并新增 `declare_plus_readonly_and_trace_remove_attributes` 回归；差异较大的 GNU `nameref` 官方组仍未登记入正式矩阵。Windows release 串行测试 **453/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 通过；固定 CentOS 矩阵 **886/887**，唯一失败仍为环境 ACL 权限限制 `acl-named`，所有 `upstream-run-*` **72/72** 通过；包 SHA-256 为 `8dd9876f6ec033f8dc9a20544425c285e234e4aa56cdf1b6533b03c398f268db`。
- 2026-12-26，实现 `caller` 会话内建和可序列化函数调用帧：支持调用层级输出、错误参数诊断，并让函数内 `FUNCNAME`、`BASH_SOURCE`、`BASH_LINENO` 共享调用帧；新增嵌套函数/源码数组回归。Windows release 串行测试 **458/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **887/888**，唯一失败仍为环境 ACL 限制 `acl-named`，`upstream-run-*` **73/73**；`cargo fmt --check`、Clippy 均通过；包 SHA-256 为 `2976c79f9e42b94b04d01fbc3fb20cdb5e9f7d2817778ef8e506c71e3cc883e3`。官方 `dbg-support`/`dbg-support2` 尚未登记，下一步继续完善 `DEBUG`/`RETURN`、source 调用帧和 `caller` 长尾。
- 2026-12-26，优化参数模式替换：复用已编译的 glob matcher，增加固定长度模式和纯字面替换快速路径，修复长字符串 `${var/pattern/replacement}` 在 Windows 上的性能瓶颈；带转义字符的模式保留通用语义路径，并以 GNU `comsub` 定向差分回归防止命令替换转义回归。Windows release 串行测试 **458/0/1**，发布入口 **133/133**，固定 CentOS 矩阵 **887/888**，唯一失败仍为环境 ACL 权限限制 `acl-named`，所有正式 `upstream-run-*` **73/73**；`cargo fmt --check`、Clippy 均通过；包 SHA-256 为 `4e4ff43eec3aa56e532f77f4269fd16e3b032a7a880b49ce34ca805acb92cc35`。剩余 GNU 组仍为 `dbg-support`、`dbg-support2`、`errors`、`execscript`、`nameref`、`new-exp`。
- 2026-12-26，完善 nameref 间接展开与声明格式：`${!name-word}`、`${!name:-word}` 等默认展开现在只把合法变量、数组或位置参数名识别为间接目标，不再误判 `${!?}`、`${!-posparams}` 等 `$!` 特殊参数形式；`declare -p`/`declare -n` 使用 Bash 风格的目标转义并排除目标数组/整数属性，前缀临时赋值在 `eval` 中先解析 nameref 目标。新增 3 项 Windows 回归，`cargo fmt --check`、Clippy `-D warnings`、Windows release 串行测试 **465/0/1**、发布入口 **133/133** 均通过；固定 CentOS 全量比较 **887/888**，唯一失败为已知环境 ACL 限制 `acl-named`，所有正式 `upstream-run-*` **73/73** 通过；最新包 SHA-256 为 `5636306a84347c61544ae8eba0618cd02cdeda47dea8382f380694024a7a2049`。GNU `nameref` 官方组仍未登记，属性传播、循环引用诊断和复杂 `declare -n` 长尾继续推进。
- 2026-12-26，修复间接参数展开的解析边界：`${!foo[0]}` 在标量 nameref 场景按 Bash 4.4 产生空字段，而不再在解析阶段错误报告 `bad substitution`；新增回归覆盖标量、数组和位置参数间接展开。Windows release 串行测试 **470/0/1**，`cargo fmt --check`、Clippy `-D warnings`、发布入口 **133/133** 均通过；固定 CentOS 矩阵 **888/889**，唯一失败仍为环境 ACL 权限限制 `acl-named`，所有正式 `upstream-run-*` **74/74** 通过；最新包 SHA-256 为 `46ec6f74f68c950fa7b89c8f78897ec2492e946318cb6d9da0a148bc0755fb19`。官方 `nameref` 组单独试跑中 CentOS 侧通过，但 Windows 侧仍有复杂属性传播、readonly/循环引用诊断和动态数组目标差异，因此未登记为正式通过组。

## 9. 接手第一步

1. 阅读本文件，执行 `git status --short --branch`、`git log --oneline --decorate -5`、`git ls-remote --heads origin`，确认工作区干净且 `main` 与 `origin/main` 同步。
2. 按第 4 节重建 `target\wbash-windows-x64` 与 `wbash-test-driver.exe`，完整运行 Windows 测试、`verify-package.py` 和固定 CentOS 矩阵，对照第 2 节验证。
3. 按第 11 节和当前用户优先级选择下一批。涉及 GNU 组时先试跑 `run-<group>` 定位差异，再实现并登记。
4. 每批遵守“针对性测试 → fmt/clippy → 全量 Windows → package/verify → CentOS 矩阵 → 更新本文件 → 英文提交推送”的闭环；收工前清理未追踪产物（至少不留 `target/` 内的试跑垃圾），保持项目干净。

## 10. 新会话提示词（可直接复制）

```text
你接手 D:\syh_code\dsh-shell 的 wbash 项目（Rust/Win32 原生 Bash 4.4 兼容层）。开始先完整阅读根目录唯一权威交接文档 START_handoff.md，并执行 git status --short --branch、git log、git ls-remote 确认基线。

基线与环境：
- 核对 main 工作区干净且与 origin/main 同步，按文档重建 target/ 中的构建和测试产物。
- 以第 2 节的实测基线为准。固定 CentOS 全量矩阵的已知环境失败为 acl-named。
- 环境：Windows x64、Rust 1.98.1 MSVC（x86_64-pc-windows-msvc）、Python 3.12、PowerShell；运行 wbash/驱动前设置 TEMP/TMP/TMPDIR 到 target/tmp。固定 CentOS 参考缓存/归档位置与完整命令见 START_handoff.md 第 3、4 节。
- Linux_test.txt 若在项目外存在，是用户维护的测试环境信息，只有只读权限；严禁修改、移动、发送、复制或泄露其中凭据与禁止项。项目根目录当前没有该文件。

工作规则：
- START_handoff.md 是唯一权威文档，README.md 只是指针。每批结束更新 START_handoff.md 而不是堆积历史日志；不要提交 target/、__pycache__、临时测试脚本/报告/日志/凭据。
- 执行第 11 节的长期目标。已授权新增列出的命令和发布入口，并要求补全 Windows 日常交互与全命令 --help。功能完成后编写 Markdown 使用指南。
- 按第 4 节和第 7 节完成每批验收、交接文档更新、英文提交和推送。固定矩阵须确认仅 acl-named 失败且 upstream-run-* 全部通过。
- 保持良好代码习惯：先读后改、最小补丁、正确模块边界、不硬编码/削弱测试断言；Windows 夹具只做平台适配且两侧 helper 语义一致；工作区结束保持干净。
- 沙箱当前为 danger-full-access、审批禁用；不要设置 sandbox_permissions。遇到构建/权限问题按 START_handoff.md 第 7 节常见坑处理。

最终目标：
把 wbash 推进为完整可靠的 CentOS Bash 4.4.20-2.el8 兼容 Windows 原生 Shell。推进剩余 GNU 组与共享能力，保留已通过验收的发布入口并校验新增入口。接手后先复现第 2 节基线，再按照第 11 节推进功能与使用指南。
```

## 11. 长期目标与决策

将 wbash 做成可在 Windows 日常使用的原生 Bash 4.4 Shell。实现指定的 Shell 能力和命令，每批通过第 4 节验收。功能完成后提供易懂的完整 Markdown 使用指南。

### 已确定的范围

- 脚本兼容覆盖 `set -e`、`set -u`、`set -x`、`trap`、`exec`、动态文件描述符、`type`、`command`、函数规范化打印、`nameref`、`read`、`printf`、`jobs` 和 `coproc`，继续推进相关 GNU Bash 4.4 测试组。`errexit` 的执行规则见第 6.3 节。
- 已新增 `sleep`、`seq`、`expr`、`yes`、`date`、`env`、`uname`、`timeout`、`id`、`clear`、`pgrep`、`pkill`、`ssh`、`scp`、`watch`、`nohup`、`top`、`bc` 和 `jq` 入口。每个命令可用 `--help` 查看用法。`bc` 和 `jq` 的兼容范围见第 6.4 节。
- Windows 原生行编辑已覆盖 Tab 补全、历史搜索、中文路径和常用快捷键，Windows Terminal 启动及控制台回退沿用既有入口。交互行为用 ConPTY 测试，详细边界见第 6.4 节。

### 待定的实现决策

| 决策 | 需要确定的问题 | 依赖 |
| --- | --- | --- |
| Windows 作业控制与信号 | 前台和后台作业如何切换？支持哪些控制台事件、进程信号及停止和继续语义？ | 确认信号映射后实现作业表、`fg`、`bg`、`wait`、`kill` 和 `trap`，再接入终端快捷键及依赖作业生命周期的工具。 |
| 终端行编辑与补全 | 如何共享 UTF-16 控制台输入与 Shell 转义逻辑？Tab 补全、历史搜索和中文路径需要哪些验收场景？ | 先确定行编辑与补全接口，再验证 ConPTY 和 Windows Terminal。 |
| 全命令帮助 | `--help` 如何与现有参数解析、字面参数和 Bash 内建语义共存？ | 统一帮助信息来源，再覆盖所有命令入口并生成指南中的命令索引。 |
| 新工具兼容范围 | 各工具需要兼容哪些 GNU 或上游选项、退出码和 Windows 行为？ | `expr`、`seq`、`sleep`、`yes` 经现有 uutils 分派进入发布包。涉及进程的工具复用作业控制和信号逻辑。 |
| SSH 客户端来源 | 使用 Windows OpenSSH。纯本地 `scp` 由 wbash 处理 Unicode 路径。 | 远程连接仍需真实端点进行端到端验证。 |

使用指南以通过验收的行为为准，覆盖安装、Windows Terminal 配置、脚本与交互、命令用法和平台差异。
