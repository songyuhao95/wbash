# START_handoff — wbash 唯一权威交接文档

> 更新基准：2027-01-01。本文档是项目唯一权威的目标、架构、当前状态、验收标准和会话交接说明。README.md 只负责项目入口；不要在其他文件维护项目历史或当前状态。

## 1. 项目目标

wbash 是 Rust + Win32 实现的 Windows x64 原生 Shell，目标是成为 **GNU Bash 4.4.20-2.el8 的可靠兼容层**，不是把 Bash 命令转发给 PowerShell。

长期目标名称：wbash Bash 4.4 Windows compatibility

长期目标仍未完成。不得因为一批测试通过、一个官方测试组通过或一个功能看起来完整，就把长期目标标记为完成。

最终必须同时达到：

- 完成剩余 GNU Bash 官方测试组，并保持原始官方断言不变；
- 完善解析、展开、变量、数组、nameref、算术、函数、重定向、exec、命令替换和进程替换；
- 完善 trap、DEBUG、RETURN、ERR、EXIT、SIGCHLD、Windows 控制台事件、信号映射和错误状态传播；
- 完善真实 Windows 终端作业控制，包括 jobs、fg、bg、wait、kill、前后台进程、停止/恢复和控制键；
- 提供稳定的 Tab/可编程补全、历史搜索、快捷键、中文路径和 Windows Terminal/ConPTY 体验；
- 保持 133 个发布工具入口全部可用，并为所有内建和发布工具提供详细、易懂的 --help；
- 完成 Windows OpenSSH 的 ssh/scp 真实远程端到端验证；
- 完成全面、清晰、易懂的 Markdown 使用指南；
- 所有结论都有真实、可核验的 Windows 和 CentOS 证据；
- 最终本地 main 与 origin/main 同步，工作区干净，仓库只保留一个根提交。

## 2. 当前状态

- 本批让行编辑器和历史搜索复用前台输入的 UTF-16 解码，修复 ConPTY 补充平面字符丢失。fmt、Clippy、release、完整 Windows 串行测试（entry 549/549、interactive 68/68）、package、verify-package 133/133、OpenSSH 通过。发布 SHA-256：`8a40ac6b1dc2c092672cffe256d58851c453fea75786e793c147f4c01a45e4b2`。
- 固定矩阵 `target/centos-editor-unicode-20270102-{0,16,32,48,64}` 共 79 组 passed=true、双端 status=0，五份报告及 P0-DATA/P0-END 完整。正式基线仍为 76/79，长期目标未完成。

- 本批修复前台控制台 UTF-16 代理对与 ConPTY 抬键事件的转发，支持按键重复，新增前台中文及补充平面字符回归。fmt、Clippy、release、完整 Windows 串行测试（entry 549/549、interactive 67/67）、package、verify-package 133/133、OpenSSH 通过。发布 SHA-256：`fa76997f83ee50951bba1df09615b0f3174ae81fa7ddfcf496e32b80e139ebd9`。
- 固定矩阵 `target/centos-console-unicode-20270102-{0,16,32,48,64}` 五份报告及 P0-DATA/P0-END 完整，79 组 passed=true。trap 参考端因 trace 调度返回 1，Windows 为 0；独立复测 `target/centos-console-unicode-trap-recheck-20270102` 仍为参考端 1、Windows 0，其余组双端 0。正式基线仍为 76/79，长期目标未完成。

- 本批修复显式目录执行的 Bash 风格诊断、source 二进制文件状态与 NUL 处理，并增加原始 `.right` 断言审计开关。fmt、Clippy、release、完整 Windows 串行测试（entry 549/549、interactive 66/66）、package、verify-package 133/133 和 OpenSSH 通过。发布 SHA-256：`f5f5279a11f718113cdd89f0ce6253860f7163750b1ec6bafa665cf6a1e990d9`。
- 固定矩阵 `target/centos-source-binary-final-20270102-{0,16,32,48,64}` 共 79 组 passed=true、双端 status=0，五份报告及 P0-DATA/P0-END 完整。`--original-assertions` 使用原始 `.right` 及现有 Windows 输入夹具，nameref、new-exp 双端 0，execscript 仍失败（路径、Shell 身份和 Linux 二进制差异）。适配差分通过不等于官方原始测试全部通过，正式基线仍为 76/79，长期目标未完成。

- 本批恢复子 Shell 自建 CHLD trap 对自身子进程完成事件的调度，新增回归。fmt、Clippy、release、完整 Windows 串行测试（entry 547/547、interactive 66/66）、package、133/133 和 OpenSSH 通过。发布 SHA-256：`f0e3a881c96cde5d56a3ae60a52b0143c2a426af17eb0a71273b7a57bf84d885`。
- 固定矩阵 `target/centos-chld-final-20270102-{0,16,32,48,64}` 报告和 P0 标记完整；trap 参考端首轮因 trace 顺序返回 1，单独复核 `target/centos-chld-trap-recheck-20270102` 双端 0。其余组双端 0。正式基线仍为 76/79，长期目标未完成。

- 本批分离子 Shell 捕获信号的实际处理器与 `trap` 自省列表：保留忽略信号，按 functrace/errtrace 继承 DEBUG、RETURN、ERR，允许子 Shell 重新设置相同 EXIT 动作。新增回归。
- 定向回归、fmt、Clippy、release、完整 Windows 串行测试（entry 546/546、interactive 66/66）、package、verify-package 133/133 和 OpenSSH 均通过。发布 wbash.exe SHA-256：`797ec0c425f144ca7d51441ca1bd994aaa1906d2367141227569bd9d321b2338`。
- 固定矩阵 `target/centos-traps-verified-20270102-{0,16,32,48,64}` 共 79 组均 passed=true、双端 status=0，报告及串口 P0-DATA/P0-END 完整。此前矩阵曾出现 execscript 自省差异，已修复。正式 GNU 基线仍为 76/79，差分结果不等于原始官方断言全通过；长期目标未完成。

- 上批修复脚本子 Shell、命令替换和负子串诊断来源及行号，恢复 new-exp 三处原始诊断期望，仅映射临时路径。

### 当前实现亮点

- Bash 词法和解析：复合命令、函数、if/case/for/while/until、算术 for、管道、子 Shell、命令替换、here-document、here-string、重定向和 time。
- 展开：引号、ANSI-C 引号、tilde、brace、glob/extglob/globstar、字段分割、算术展开、参数默认/替换/长度/子串/模式删除/替换、间接展开和 Bash 4.4 参数转换。
- 状态：标量、索引数组、关联数组、位置参数、函数帧、环境导出、BASH_SOURCE、BASH_LINENO、FUNCNAME、BASH_ARGC、BASH_ARGV、DIRSTACK、BASH_SUBSHELL、BASHPID、PPID、BASHOPTS、SHELLOPTS 等动态变量。
- nameref：基础引用、数组目标、动态下标、属性传播、循环引用诊断、复合赋值，以及 read/mapfile/coproc 的部分组合语义。
- Shell 选项和内建：set、shopt、alias、目录栈、printf、read、mapfile、declare/local/typeset、export、readonly、unset、eval、source、exec、trap、kill、jobs、fg、bg、wait、history、complete/compgen/compopt、type、command、函数和测试命令等。
- 进程与 I/O：动态文件描述符、管道、句柄继承、后台作业、部分停止/继续、wait -n、动态重定向清理、Windows Job Object 和 ConPTY 输入代理。
- Windows 进程替换：<(...) 和 >(...) 通过 Win32 命名管道交付数据，覆盖消费者提前关闭、未消费输入取消和内部进程可见性边界。
- 交互与发布：Unicode/中文路径、历史、快捷键、Tab/可编程补全、ConPTY 基础能力，以及 src/commands.txt 规定的 133 个发布入口。
- trap 近期修复：普通循环和算术循环的 DEBUG 调度、复合命令 DEBUG 事件、RETURN 继承和状态传播、ERR/RETURN 临时帧、命令串 EXIT 生命周期、EXIT trap 保留、source 诊断，以及算术属性错误恢复。

## 3. 未完成路线

按优先级继续推进，不要把路线改写成“已完成”：

1. **trap/信号**：系统化验证 DEBUG/RETURN/ERR/EXIT/SIGCHLD 的继承、触发顺序、状态传播和命令替换/子 Shell 行为，补齐 Windows 控制台事件与信号映射。
2. **作业控制**：完善真实 Windows 前台进程组、终端输入、控制键、停止/恢复以及 jobs/fg/bg/wait/kill 的 Bash 语义。
3. **动态 fd/exec/重定向**：继续处理动态描述符生命周期、exec、进程替换、重定向失败恢复和句柄继承的组合长尾。
4. **交互体验**：深化可编程补全、历史搜索、快捷键、特殊键、中文路径和 Windows Terminal 行为。
5. **帮助和文档**：审计全部内建和发布工具的 --help，校审 WBASH_GUIDE.md，补充安装、脚本、交互、平台差异和故障排查示例。

## 4. 架构与模块边界

执行链路：命令行入口 → shell.rs 解析 → pipeline.rs 展开与执行 → shell_state.rs 状态管理 → children.rs/job_control.rs 进程和作业 → 内建命令或 external.rs/工具模块。

- src/main.rs：进程入口和启动参数。
- src/lib.rs：模块注册、主运行流程和测试入口。
- src/shell.rs：词法分析、解析、复合命令、函数、数组语法和源位置。
- src/pipeline.rs：展开、重定向、管道、命令/进程替换、source、子 Shell、trap 调度和诊断。
- src/shell_state.rs：变量、数组、nameref、属性、选项、别名、函数、历史、目录栈和生命周期。
- src/shell_builtins.rs：内建参数解析、状态变更和 Bash 风格错误。
- src/children.rs 及 src/children/：子进程、句柄继承、等待、信号、暂停、恢复和 Win32 细节。
- src/job_control.rs：作业表、作业规格、状态、Job Object 和前后台控制。
- src/completion.rs、src/line_editor.rs、src/history.rs、src/interactive.rs：补全、编辑、历史和终端交互。
- src/shell_help.rs、src/help_zh.txt：帮助分派和帮助文本。
- src/external.rs、src/upstream.rs 及工具模块：外部工具、uutils/自实现工具和入口分派。
- src/windows_openssh.rs、src/scp_local.rs：Windows OpenSSH 和本地 scp 适配。
- src/commands.txt：133 个发布工具入口清单。
- scripts/centos-reference.py：固定 CentOS 参考环境、QEMU 客体、Bash 归档、差分比较和测试矩阵。
- scripts/package.ps1：发布包构建；scripts/verify-package.py：包验证和入口检查。
- tests/entry.rs：Shell 和共享语义回归；tests/interactive.rs：ConPTY/终端回归；tests/support/shell_driver.rs：测试驱动。

修改必须遵守边界：解析和源位置放 shell.rs；执行语义放 pipeline.rs；持久状态放 shell_state.rs；内建行为放 shell_builtins.rs；Win32 进程细节放 children/、job_control.rs 和对应平台模块。

## 5. 环境与验收

环境要求：Windows x64、Rust 1.98.1 MSVC、Rust target x86_64-pc-windows-msvc、Python 3.12、PowerShell。固定 CentOS 参考缓存：C:\Users\SYH\AppData\Local\wbash\centos-8.5-reference。

开始任何构建、测试或运行 wbash 前执行：

~~~powershell
$env:TEMP = Join-Path $PWD.Path 'target\tmp'
$env:TMP = $env:TEMP
$env:TMPDIR = $env:TEMP
[IO.Directory]::CreateDirectory($env:TEMP) | Out-Null
~~~

标准闭环：

~~~powershell
$native = 'x86_64-pc-windows-msvc'
cargo fmt --check
cargo clippy --locked --all-targets --target $native -- -D warnings
cargo build --locked --release --target $native --bins
cargo test --locked --release --target $native -- --test-threads=1
.\scripts\package.ps1
python .\scripts\verify-package.py .\target\wbash-windows-x64 --shell-driver ".\target\$native\release\wbash-test-driver.exe"
~~~

固定 CentOS 矩阵必须使用新的 target/ 输出目录，并检查同时存在完整 P0-END、P0-DATA 和 report.json。WBASH_GUEST_TIMEOUT=600 只能作为扩展诊断证据，不能替代固定 180 秒矩阵。QEMU 超时、ACL、设备文件、路径、诊断或 Windows 环境差异必须如实记录，不能猜测为通过。

每批结束必须：定向测试 → fmt → Clippy → 最新 release 构建 → 完整 Windows 串行测试 → package → verify-package → 固定 CentOS 矩阵 → 更新本文档 → 英文提交 → 推送 origin/main → 最后确认本地/远程同步且工作区干净。

## 6. 严格工作规则

- START_handoff.md 是项目内唯一权威交接文档；每批更新它，删除过时状态，不堆积历史日志。
- 项目外的 Linux_test.txt 只由用户维护，是只读测试环境信息。严禁读取、修改、移动、复制、发送、提交、泄露其内容，也不得违反其中禁止项。
- 先读后改，保持最小补丁，优先修复共享根因。
- 所有代码和文档修改使用 apply_patch；不创建无关脚本或产物。
- 不削弱测试断言，不过滤官方失败，不伪造结果；Windows 夹具只做必要的路径、设备文件、宿主工具和终端适配。
- 不新增未经授权的命令，不创建额外分支，不提交无关修复，不重新引入多余 Git 历史。
- 不提交 target/、__pycache__/、测试报告、QEMU 日志、临时脚本、凭据或其他构建产物。
- 不添加无必要的版权头或行内注释，不使用一字母变量名。
- 长期目标完成前不得标记完成；“定向通过”必须和“完整验收”明确区分。

## 7. 建议下一会话使用的技能

按任务需要调用：diagnosing-bugs、tdd、code-review、grilling、writing-for-agents、git-guardrails-claude-code。

## 8. 可直接复制的新会话提示词

你接手 D:\syh_code\dsh-shell 的 wbash 项目。请持续开发，直到最终目标真正完成；长期目标未完成前不得停止，不得把单批测试通过误认为整体目标完成，不得提前标记长期目标完成。

### 开始项目

1. 完整阅读项目根目录唯一权威交接文档：D:\syh_code\dsh-shell\START_handoff.md。
2. 在项目根目录执行并确认：

~~~powershell
git status --short --branch
git log --oneline --decorate --all
git branch -a -vv
git rev-list --count --all
git rev-parse HEAD
git ls-remote --heads origin
~~~

3. 必须确认只有本地 main、远程 origin/main、一个根提交、本地和远程指向同一提交、工作区干净，并且仓库没有构建产物、报告、日志、临时脚本或凭据。
4. 绝不读取项目外的 Linux_test.txt。它只能由用户维护；严禁读取、修改、移动、复制、发送、提交、泄露或违反其中禁止项。

### 基线

- 正式 GNU Bash 状态从实际证据重新确认；基线为 76/79，剩余 execscript、nameref、new-exp。
- src/commands.txt 的 133 个发布工具入口是不可退化的发布基线。
- 不依赖旧提交哈希、旧测试目录或对话记忆；以 Git 命令、本文档和新生成的验收证据为准。

### 环境

Windows x64、Rust 1.98.1 MSVC、target x86_64-pc-windows-msvc、Python 3.12、PowerShell；固定参考缓存为 C:\Users\SYH\AppData\Local\wbash\centos-8.5-reference。开始构建或测试前设置：

~~~powershell
$env:TEMP = Join-Path $PWD.Path 'target\tmp'
$env:TMP = $env:TEMP
$env:TMPDIR = $env:TEMP
[IO.Directory]::CreateDirectory($env:TEMP) | Out-Null
~~~

### 工作规则

- START_handoff.md 是唯一权威文档，每批结束更新；README.md 不记录历史和当前状态。
- 先读后改，最小补丁，修根因，保持 parser/state/executor/Win32 模块边界。
- 所有修改使用 apply_patch；不读取或接触 Linux_test.txt；不削弱断言、不伪造或过滤结果。
- 不提交构建产物、报告、日志、临时文件、凭据；不创建额外分支。
- 每批执行完整验收闭环，并诚实记录固定 CentOS 矩阵是否拥有 P0-END、P0-DATA 和 report.json。
- 使用英文提交信息；提交并推送后确认 main 与 origin/main 同步、git status --short --branch 干净。

### 最终目标

完成可靠的 Windows 原生 Bash 4.4.20-2.el8 兼容层：完成剩余 GNU 组；完善 Shell 选项、诊断、函数、数组、nameref、动态 fd、exec、重定向、trap、信号、作业控制、补全、历史、快捷键、中文路径和 Windows Terminal；保持 133 个发布入口；完成详细帮助、OpenSSH ssh/scp 真实端到端验证和全面 Markdown 使用指南；所有结论有真实验收证据，最终仓库单根提交、干净且本地/远程同步。

### 创建长期目标

创建或确认长期目标：wbash Bash 4.4 Windows compatibility。目标内容是完成本文件“项目目标”“未完成路线”和本提示词中的全部最终目标，直到所有功能和验收证据真实完成。新会话开始时不要把目标标记为完成；恢复开发的第一步仍是阅读本文档、复现 Git 基线、设置临时目录、运行目标定向测试，然后继续实施。
