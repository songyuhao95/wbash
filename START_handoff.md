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

- 本批用内建命令权威清单验证帮助覆盖，修复 `builtin` 对工具及禁用内建的 `--help` 错误分派，新增回归。
- 本批 fmt、Clippy、release、完整 Windows 串行测试（entry 542/542、interactive 66/66）、package、133/133、OpenSSH 均通过。发布 `wbash.exe` SHA-256 为 `595d93832d4427b7e865ae120a46186520c49b2b947f217524b94b04786d229a`。
- 当前固定差分矩阵 `target/centos-help-audit-20270102-{0,16,32,48,64}` 的 79 组双端退出 0，报告及 P0-DATA/P0-END 完整；平台适配不等同于原始官方断言全部通过，正式基线仍为 76/79。

- 本批为交互式直接前台命令接入 Windows 作业控制，支持 Ctrl+Z 停止和 `fg` 恢复；内部工具进程保留原有控制台输入，避免与分页器争抢输入。新增 ConPTY 回归。
- 本批 fmt、Clippy、release、完整 Windows 串行测试（entry 541/541、interactive 66/66）、package、133/133 和 OpenSSH 均通过。发布 `wbash.exe` SHA-256 为 `0f69fa3f6c300a063b9871800ba578c8926ebaae3ee50bda4697608bd40ca5fc`。
- 本批固定 CentOS 报告位于 `target/centos-foreground-20270102-{0,16,32,48,64}`；`trap` 首轮参考端因管道调度差异退出 1，独立重跑 `target/centos-foreground-20270102-79` 双端退出 0。其余组双端退出 0，各报告及串口 P0-DATA/P0-END 已核验。正式状态按原验收口径登记，长期目标仍未完成。

- 上批补齐提示符时间和 Shell 名称转义；固定矩阵全组已在本批重新复核。
- 上一版本 `29343b6` 的 79 组分批报告位于 `target/centos-audit-29343b6-{0,16,32,48,64}`；`trap` 首轮参考端因管道 trace 顺序差异返回 1，单独重跑 `target/centos-trap-recheck-29343b6-2` 双端 status=0。未将首轮参考端非零计为零退出。长期目标仍未完成。

- 本批修复固定参考夹具 `recho` 对控制字符的可见输出，避免辅助函数局部变量与官方只读变量冲突。`array` 不再以双端失败作为匹配条件，现要求零退出且不留下输出文件；官方断言未修改。
- 定向 `array`、`assoc` 固定 CentOS 对比均通过，双端 status=0，`target/centos-array-visible-v2-20270101` 含完整报告和 P0 标记。fmt、Clippy、release、完整 Windows 串行测试（entry 541/541、interactive 64/64）、package、133/133 和 OpenSSH 均通过；发布 SHA-256 为 `7a5b978f6ccedb7bc95050782d9107877697b9bf1f80db9c8cdc8523f74ef688`。
- 固定 CentOS 三组 `target/centos-array-baseline-20270101/report.json` 均通过、双端 status=0，日志含 P0-DATA/P0-END。修正夹具后全组复核待重新执行；长期目标未完成。

- 本批将 Bash 5 的 localvar 扩展选项与 Bash 4.4 的默认 `shopt` 枚举分离；显式设置仍可用。新增枚举和扩展回归，修复官方 `shopt` 输出差异。
- 本批定向回归、fmt、Clippy、release、完整 Windows 串行测试（entry 541/541、interactive 64/64）、package、133/133 和 OpenSSH 均通过。发布 `wbash.exe` SHA-256 为 `7a5b978f6ccedb7bc95050782d9107877697b9bf1f80db9c8cdc8523f74ef688`。
- 固定 CentOS `target/centos-shopt-version-20270101/report.json` 中 shopt、execscript、nameref、new-exp 均 passed=true、双端 status=0；日志含 P0-DATA 和 P0-END。全组须在本版本重新复核，长期目标仍未完成。

- 本批修复含 here-document 的历史记录与 `fc` 回放：即使未启用 `lithist` 也保留必要的行边界。新增带引号分隔符回归。先前全组复核的 `history` 差异已修复；完整固定全组复核仍待完成，不将旧版本结果当作当前证据。
- 本批定向回归、fmt、Clippy、release、完整 Windows 串行测试（entry 540/540、interactive 64/64）、package、133/133 发布入口和 OpenSSH 验证通过。发布 `wbash.exe` SHA-256 为 `584b17052cd5162c08f1094914b9f85330ddd4ff2f0a9729f31845b9ab06eb20`。
- 固定 CentOS `target/centos-history-replay-20270101/report.json` 中 history、execscript、nameref、new-exp 均 passed=true、双端 status=0；串口日志含 P0-DATA 和 P0-END。长期目标仍未完成。

- 本批实现 `suspend` 的真实暂停，支持登录 Shell 的 `-f`，接入 `-l`/ `--login` 登录状态并修正 `logout` 判断；更新帮助和指南。新增外部 CONT 恢复、登录保护和 logout 回归。
- 本批定向测试、fmt、Clippy、release、完整 Windows 串行测试（entry 539/539、interactive 64/64）、package、verify-package 133/133 和 OpenSSH 验证均通过。wbash.exe SHA-256 为 `504ce40a4a5fea9c4c511fd4b766630cd5b9996a7840a5edc832dbb4fbc2fc51`。
- 固定 CentOS 三组 `target/centos-login-suspend-20270101-{execscript,nameref,new-exp}/report.json` 均 passed=true、双端 status=0；各日志均含 P0-DATA 和 P0-END。长期目标仍未完成。

- 本批支持 Shell 自发 STOP 后由外部 CONT 恢复，新增独立进程回归。旧作业测试原先断言自暂停失败，首次全量运行因此挂起；调整为检查自 CONT，自暂停由新回归验证，随后完整验收通过。
- 定向测试、fmt、Clippy、release、完整 Windows 串行测试（entry 536/536、interactive 64/64）、package、verify-package 133/133 和 OpenSSH 验证均通过。wbash.exe SHA-256 为 `06420b29bb15e7accc56e561a1b667bc3843e54ee94870843c419a306c11f6ea`。
- 固定 CentOS 三组 `target/centos-self-stop-20270101-{execscript,nameref,new-exp}/report.json` 均 passed=true、双端 status=0；各日志均含 P0-DATA 和 P0-END。长期目标仍未完成。

- 本批补齐非作业 PID 的 Windows STOP/CONT 暂停与恢复，使用进程句柄和系统挂起/恢复操作；新增真实子进程输入阻塞回归。定向测试、fmt、Clippy、release、完整 Windows 串行测试（entry 535/535、interactive 64/64）、package、verify-package 133/133 和 OpenSSH 验证均通过。wbash.exe SHA-256 为 `4c171b41c49ecbbdd167fa1ad1b1eaaee17c7a40866961a7920f8366e3d71677`。
- 固定 CentOS 三组 `target/centos-pid-stop-20270101-{execscript,nameref,new-exp}/report.json` 均 passed=true、双端 status=0；各日志均含 P0-DATA 和 P0-END。长期目标仍未完成。

- 本批为 `help` 增加主题 glob 模式匹配，保留字面 `[` 主题并报告未匹配模式；帮助单元测试通过。定向测试、fmt、Clippy、release、完整 Windows 串行测试（entry 534/534、interactive 64/64）、package、verify-package 133/133 和 OpenSSH 验证均通过。wbash.exe SHA-256 为 `90af3539398cae4a5af49107c0b2c8a5b71c94e73b4935d972d644a1896e685d`。
- 固定 CentOS 三组 `target/centos-help-pattern-20270101-{execscript,nameref,new-exp}/report.json` 均 passed=true、双端 status=0；各日志均含 P0-DATA 和 P0-END。长期目标仍未完成。

- 本批修复作业规格 `%?substring` 错误忽略大小写的问题；新增大小写敏感回归。定向测试、fmt、Clippy、release、完整 Windows 串行测试（entry 534/534、interactive 64/64）、package、verify-package 133/133 和 OpenSSH 验证均通过。wbash.exe SHA-256 为 `b8eca645c364734a3048e17aee14e685b0ba00a07fc2c750de6b82549b74b44b`。
- 固定 CentOS 三组 `target/centos-job-case-20270101-{execscript,nameref,new-exp}/report.json` 均 passed=true、双端 status=0；各自日志均含 P0-DATA 和 P0-END。长期目标仍未完成，继续第 3 节路线。

- 本批修复交互提示符仅在 PWD 实际匹配 HOME 前缀时缩写；新增 ConPTY 回归。修复 Windows 作业进程退出后的存活判断，避免对仍持有句柄的已退出进程重复终止。
- 本批定向嵌套作业信号测试、fmt、Clippy、release 和完整 Windows 串行测试通过（interactive 64/64、entry 533/533）；package、verify-package 133/133 和 OpenSSH 端到端验证通过。发布包 wbash.exe SHA-256 为 `22a9d586cf3f15202ec164443f9f111356da43bfbacc3d1f4e5869bb8c2f8318`。
- 固定 CentOS 三组 `target/centos-home-job-20270101-{execscript,nameref,new-exp}/report.json` 均 passed=true、双端 status=0；各自 centos-serial.log 包含 P0-DATA 和 P0-END。长期目标仍未完成，继续第 3 节路线。

- 本批增加提示符 `\!` 历史编号与 `\#` 交互命令编号；历史清空重置历史编号而不重置命令编号。新增 ConPTY 回归。
- 本批定向测试 `1/1`、fmt、Clippy、release 和完整 Windows 串行测试通过；interactive `63/63`、entry `533/533`，其余测试组通过，性能基准按约定忽略。
- 本批 package、verify-package `133/133` 和 OpenSSH 端到端验收通过；`wbash.exe` SHA-256 为 `f2d5435e7f67c354783c5acd9d4a35cdfb5509ba826ff17ed41843bba152dd33`。
- 本批固定 CentOS 三组分别见 `target/centos-prompt-number-20270101-execscript/report.json`、`target/centos-prompt-number-20270101-nameref/report.json`、`target/centos-prompt-number-20270101-new-exp/report.json`；均 `passed: true`、双端 status 为 `0`，对应 `centos-serial.log` 均包含 P0-DATA 和 P0-END。
- 本批将 PS1/PS2 的 `promptvars` 展开接入共享执行器，支持参数、上一命令状态和命令替换；关闭 `promptvars` 时保留字面量，POSIX 模式仍展开。新增 ConPTY 回归覆盖动态变量、状态与开关。
- 本批定向测试 `1/1`、fmt、Clippy、release 和完整 Windows 串行测试通过；interactive `62/62`，entry `533/533`，其余测试组通过，性能基准按约定忽略。
- 本批 package、verify-package `133/133` 和 OpenSSH 端到端验收通过；`wbash.exe` SHA-256 为 `83f5e225316f4aa3960d1deaebb6cf51fd2c700a5b689682ca7dcdb6df7747c5`。
- 本批固定 CentOS 三组分别见 `target/centos-promptvars-20270101-execscript/report.json`、`target/centos-promptvars-20270101-nameref/report.json`、`target/centos-promptvars-20270101-new-exp/report.json`；均 `passed: true`、双端 status 为 `0`，对应 `centos-serial.log` 均包含 P0-DATA 和 P0-END。
- 本批区分提示符 `\h`/`\H` 的短主机名和完整主机名，增加 `\V` 完整 Bash 版本（`\v` 保留主次版本）；新增 ConPTY 回归覆盖带域名主机和版本展开。
- 本批定向测试 `1/1`、fmt、Clippy、release 和完整 Windows 串行测试均通过；interactive `61/61`，entry `533/533`，其余测试组通过，性能基准按约定忽略。首次编译因已退出父进程遗留的项目测试 worker 占用 `wbash.exe` 而失败，清理该孤儿进程后重跑通过。
- 本批 package、verify-package `133/133` 与 OpenSSH 端到端验收通过；`wbash.exe` SHA-256 为 `2132d6483dacf1e2d57b64a5b3b1b66185747ea8340530b1867f1190741c8ea2`。
- 本批固定 CentOS 三组分别见 `target/centos-host-version-20270101-execscript/report.json`、`target/centos-host-version-20270101-nameref/report.json`、`target/centos-host-version-20270101-new-exp/report.json`；均 `passed: true`、双端 status 为 `0`，对应 `centos-serial.log` 均包含 P0-DATA 和 P0-END。
- 本批补齐交互提示符作业计数转义 `\j`：统计当前 Shell 可见的非内部后台作业，随后台作业创建和 `wait` 回收实时更新；新增 `job_count_prompt_escape_tracks_visible_background_jobs` ConPTY 回归。
- 本批扩展交互提示符动态展开：`\u` 读取 `USERNAME`/`USER`，`\h` 读取 `COMPUTERNAME`/`HOSTNAME`，`\w` 将当前 `PWD` 的 HOME 前缀显示为 `~`，`\W` 显示当前目录 basename；新增 `dynamic_prompt_escapes_follow_shell_identity_and_directory` ConPTY 回归。
- 本批接入交互 `PS1` 和 `PS2`：Windows ConPTY 主提示符与不完整命令续行提示符现在读取 ShellState 中的变量，默认仍为 `wbash$ ` 与 `> `；统一支持 `\a`、`\e`、`\n`、`\r`、`\t`、`\v`、`\$`、`\\` 以及 `\[...\]` 标记。新增 `ps1_and_ps2_customize_interactive_prompts` 与 `prompt_escapes_are_expanded_in_the_interactive_prompt` 两条 ConPTY 回归。
- 本批定向提示符测试通过 `3/3`；完整 Windows release 串行测试通过：单元测试 `7/7`、entry `533/533`、interactive `59/59`、awk `5/5`、external `7/7`、file_management `10/10`、regex_tools `24/24`、search `12/12`、storage `5/5`、streams `26/26`、text `8/8`；性能测试 `1` 个通过、`1` 个按约定忽略，Doc-tests `0/0`。
- 本批 `cargo fmt --check`、Clippy（`-D warnings`）和 release 构建通过；`scripts/package.ps1` 与 `scripts/verify-package.py` 通过，发布入口验证为 `133/133`，发布包 `wbash.exe` SHA-256 为 `049326669703235c2651f58cfb425072bf385fe073871ed60ec9845edbaeb16a`。
- 本批定向提示符测试通过 `4/4`；完整 Windows release 串行测试通过：单元测试 `7/7`、entry `533/533`、interactive `60/60`、awk `5/5`、external `7/7`、file_management `10/10`、regex_tools `24/24`、search `12/12`、storage `5/5`、streams `26/26`、text `8/8`；性能测试 `1` 个通过、`1` 个按约定忽略，Doc-tests `0/0`。
- 本批 `cargo fmt --check`、Clippy（`-D warnings`）、release 构建、`scripts/package.ps1` 与 `scripts/verify-package.py` 通过，发布入口验证为 `133/133`，发布包 `wbash.exe` SHA-256 为 `2ce7fc2af788d4b1e2476febb800c83719dee4a0c9d8e42917d60ff97b65f436`。
- 本批 `scripts/verify-openssh.py` 真实通过 Windows OpenSSH SSH、SCP、公钥认证、严格 `known_hosts`、TTY、Unicode/NUL 数据和 `wbash` 转发检查。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-ps1-20270101-execscript/report.json` 完整且 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-ps1-20270101-nameref/report.json` 完整且 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-ps1-20270101-new-exp/report.json` 完整且 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥认证、严格 `known_hosts`、TTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-dynamic-prompt-20270101-execscript/report.json` 完整且对应 case `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-dynamic-prompt-20270101-nameref/report.json` 完整且对应 case `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-dynamic-prompt-20270101-new-exp/report.json` 完整且对应 case `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥认证、严格 `known_hosts`、TTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-job-count-20270101-execscript/report.json` 完整且对应 case `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-job-count-20270101-nameref/report.json` 完整且对应 case `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-job-count-20270101-new-exp/report.json` 完整且对应 case `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。

- 本批修正 `cmdhist` 关闭语义：多行交互命令现在按输入行分别记录；`cmdhist` 开启时继续合并为单条历史，`lithist` 开启时保留嵌入换行。新增 `history::tests::cmdhist_disabled_records_each_input_line` 和 `history::tests::cmdhist_and_lithist_keep_the_expected_entry_shape`，直接验证条目边界。
- 本批定向历史单元测试通过 `2/2`；完整 Windows release 串行测试通过：单元测试 `7/7`、entry `533/533`、interactive `56/56`、awk `5/5`、external `7/7`、file_management `10/10`、regex_tools `24/24`、search `12/12`、storage `5/5`、streams `26/26`、text `8/8`；性能测试 `1` 个通过、`1` 个按约定忽略，Doc-tests `0/0`。
- 本批 `cargo fmt --check`、Clippy（`-D warnings`）、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 `133/133`，当前发布包 `wbash.exe` SHA-256 为 `59fa8d45a6283fa7f6d19390bbe203f82a2fdf141a37d86648eba74bf1183cbb`。
- 本批 `scripts/verify-openssh.py` 真实通过 Windows OpenSSH 的 SSH、SCP、公钥认证、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-cmdhist-lines-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-cmdhist-lines-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-cmdhist-lines-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。

- 本批实现交互历史的 Bash `cmdhist`/`lithist` 语义：`cmdhist` 默认启用，多行命令默认保存为单行；启用 `lithist` 时保留换行；关闭 `cmdhist` 时仍保留逐行历史。历史展开失败路径也使用相同选项控制，新增 `multiline_history_honors_cmdhist_and_lithist` ConPTY 回归。
- 本批定向多行历史测试通过 `1/1`，完整 Windows release 串行测试通过：单元测试 `5/5`、entry `533/533`、interactive `56/56`、awk `5/5`、external `7/7`、file_management `10/10`、regex_tools `24/24`、search `12/12`、storage `5/5`、streams `26/26`、text `8/8`；性能测试 `1` 个通过、`1` 个按约定忽略，Doc-tests `0/0`。
- 本批 `cargo fmt --check`、Clippy（`-D warnings`）、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 `133/133`，当前发布包 `wbash.exe` SHA-256 为 `3a73333b0d0f5607a21276204f3dad71c08ad61166b2495d4c17870e69d7e646`。
- 本批 `scripts/verify-openssh.py` 真实通过 Windows OpenSSH 的 SSH、SCP、公钥认证、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-cmdhist-20270101b-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-cmdhist-20270101b-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-cmdhist-20270101b-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。首次矩阵命令曾误把 `wbash.exe` 文件传给要求目录的 `--package` 参数，比较阶段立即报路径错误，未计入通过；随后以正确的包目录完整重跑。

- 本批修复 Windows 控制台 HUP：ConPTY 输入等待优先保留 HUP，不再被 SIGCHLD/子进程唤醒吞掉；交互层把 HUP 交给 pipeline 统一分发；无 HUP trap 时返回 Bash 信号状态 `129`，有 trap 时执行 trap 并保留 trap 后的正常状态。新增 `public_hup_trap_runs_without_replacing_the_default_signal_status` 回归。
- 本批定向 HUP trap 回归通过 `1/1`；Ctrl-Break streams 回归通过 `3/3`；完整 Windows release 串行测试通过：单元测试 `5/5`、entry `533/533`、interactive `55/55`、awk `5/5`、external `7/7`、file_management `10/10`、regex_tools `24/24`、search `12/12`、storage `5/5`、streams `26/26`、text `8/8`；性能测试 `1` 个通过、`1` 个按约定忽略，Doc-tests `0/0`。
- 本批完整 Windows 测试中的 `kill_jobspec_signals_nested_members_of_an_inherited_job_group` 曾出现一次偶发 `ERROR_ACCESS_DENIED`；定向连续重跑 `3/3` 通过，随后完整串行重跑无失败，未将首次偶发失败登记为通过证据。
- 本批 `cargo fmt --check`、Clippy（`CARGO_BUILD_JOBS=1`）、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 `133/133`，当前发布包 `wbash.exe` SHA-256 为 `1a2d3f75e97a44323f7cdf78e53c9412a88aafff5cc47ebacfe5d42322b7ad46`。
- 本批 `scripts/verify-openssh.py` 真实通过 Windows OpenSSH 的 SSH、SCP、公钥认证、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-console-hup-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-console-hup-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-console-hup-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 `0`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，`1/1` 通过。

- 本批补齐 `shopt -s/-u extquote` 的解析语义：parser 线程状态现在随每个带 ShellState 的解析入口传递；双引号参数默认词在关闭 `extquote` 时保留 `$'...'` 字面量，重新开启后恢复 ANSI-C 引号展开。新增 `public_command_string_honors_extquote_in_parameter_defaults` 回归，覆盖关闭后重新解析与恢复启用两条路径。
- 本批定向 `extquote` 测试通过 `1/1`；完整 Windows release 串行测试通过：单元测试 `5/5`、entry `532/532`、interactive `55/55`、awk `5/5`、external `7/7`、file_management `10/10`、regex_tools `24/24`、search `12/12`、storage `5/5`、streams `26/26`、text `8/8`；性能测试 `1` 个通过、`1` 个按约定忽略，Doc-tests `0/0`。
- 本批 `cargo fmt --check`、Clippy（串行 MSVC 编译）和 release 构建均通过；`scripts/package.ps1`、`scripts/verify-package.py` 通过，发布入口验证为 `133/133`，当前发布包 `wbash.exe` SHA-256 为 `c988b97cd9c8d28fb7f13a427f4b434335d33291ca65ed1375603db24fdc7e13`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 的 SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-extquote-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-extquote-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-extquote-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批修复 `SIGCHLD` 触发边界：真实前台外部程序、子 Shell、管道 Shell 和命令替换子进程完成时各排队一次 `CHLD`；wbash 内部 builtin worker 不伪造父 Shell 子进程事件；Windows 进程替换内部作业仅在真实等待完成时记录；空动作 `trap '' CHLD` 不产生伪事件。新增 5 条 `entry` 回归，覆盖前台子进程、命令替换和忽略 trap。
- 本批定向 CHLD 测试 5/5 通过；完整 Windows release 串行测试通过：单元测试 5/5、entry 530/530、interactive 55/55、awk 5/5、external 7/7、file_management 10/10、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8；性能测试 1 个通过、1 个按约定忽略，Doc-tests 0/0。
- 本批 `cargo fmt --check`、Clippy、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `3494328db15c60113a3ac75284664802bb23f6f73659c6b255e90efeb07775de`。
- 本批 `scripts/verify-openssh.py` 真实通过 Windows OpenSSH 的 SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-chld-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-chld-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-chld-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。
- 本批实现 `shopt -s globasciiranges` 的共享 bracket range 语义：范围比较仅在启用时采用 ASCII/C 传统范围，字面量、字符类、UTF-8 字符边界和其他 locale 行为保持不变；pathname glob、`case`、`[[ ]]`、参数模式删除/替换以及 `nocasematch` 共享路径均接入该开关。新增 `public_command_string_shopt_globasciiranges_uses_ascii_ranges` 回归，覆盖默认、`case`、参数、`[[ ]]` 和 pathname 五个结果。
- 本批定向 `globasciiranges` 测试通过 `1/1`；相邻 locale 回归通过；完整 Windows release 串行测试通过：单元测试 `5/5`、entry `531/531`、interactive `55/55`、awk `5/5`、external `7/7`、file_management `10/10`、regex_tools `24/24`、search `12/12`、storage `5/5`、streams `26/26`、text `8/8`；性能测试 `1` 个通过、`1` 个按约定忽略，Doc-tests `0/0`。
- 本批 `cargo fmt --check`、Clippy、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 `133/133`，当前发布包 `wbash.exe` SHA-256 为 `b7ac85d4de60a36d85760561ca81c1400a62a69e2be7ed68c30dbffb3645ef77`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-globasciiranges-20270101b-execscript/report.json` 完整且 `1/1` 通过，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-globasciiranges-20270101b-nameref/report.json` 完整且 `1/1` 通过，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-globasciiranges-20270101b-new-exp/report.json` 完整且 `1/1` 通过，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。

### 正式 GNU 状态

- 按用户指定的正式基线登记 76/79；execscript、nameref、new-exp 的固定差分矩阵虽有通过记录，但包含平台夹具适配，不能仅凭差分报告将其登记为正式通过。须复核原始官方断言及适配范围。长期目标未完成。

- 本批实现交互 `shopt -s histverify`：历史展开结果回填到 ConPTY 编辑缓冲区，等待用户确认或修改；实现 `shopt -s histreedit`：历史展开失败时保留原输入并回到编辑器；新增两条 ConPTY 回归，并将双 Shell 默认覆盖历史的退出顺序固定化以消除测试竞态。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 527/527、interactive 55/55、awk 5/5、external 7/7、file_management 10/10、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8；性能测试 1 个通过、1 个按约定忽略，Doc-tests 0/0。
- 本批 `cargo fmt --check`、Clippy、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `9d206d95e9c4ac6f9a2a4a83fb576cd28156e7f88b5d94a70088f4f562bb2adc`。
- 本批运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-histreedit-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-histreedit-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-histreedit-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批实现交互历史的真实 `histappend` 语义：默认关闭时退出覆盖 `HISTFILE`，启用 `shopt -s histappend` 时追加，并在两种路径都遵守 `HISTFILESIZE`；新增 `histappend_disabled_replaces_history_on_exit` 回归，并更新共享历史回归显式启用 `histappend`。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 527/527、interactive 52/52、awk 5/5、external 7/7、file_management 10/10、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8；性能测试 1 个通过、1 个按约定忽略，Doc-tests 0/0。
- 本批 `cargo fmt --check`、Clippy、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `57e0e2f825b819347667375679120c5ed36a1ea8ef5946cd18177b056fc7b65f`。
- 本批运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-histappend-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-histappend-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-histappend-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批补齐交互 `set -o ignoreeof`：空行上的 EOF/Ctrl-D 按 `IGNOREEOF` 计数暂不退出，执行普通命令后重置计数，达到配置次数才结束交互 Shell；新增 `ignoreeof_requires_exit_after_the_configured_number_of_eofs` ConPTY 回归。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 527/527、interactive 53/53、awk 5/5、external 7/7、file_management 10/10、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8；性能测试 1 个通过、1 个按约定忽略，Doc-tests 0/0。
- 本批 `cargo fmt --check`、Clippy、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `447844baa0381dbb4fdc86f143066b875b999a891b01a84657ce593aa502566e`。
- 本批运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-ignoreeof-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-ignoreeof-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-ignoreeof-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批使交互可编程补全尊重 `progcomp`：`shopt -u progcomp` 时 `complete_line` 直接回退，不执行已注册的 programmable completion；新增 `progcomp_option_disables_programmable_completion` ConPTY 回归，定向测试通过。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 527/527、interactive 49/49，awk 5/5、external 7/7、file_management 10/10、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8；性能测试 1 个通过、1 个按约定忽略，Doc-tests 0/0。
- 本批 `cargo fmt --check`、Clippy、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `03a03e51c3573bcc0604b48804be997ae62b50cb9dc8c398cf6f1129d4d86df6`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-progcomp-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-progcomp-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-progcomp-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批补齐文件补全的 `complete_fullquote` 开关：默认继续为文件名中的 `$` 等元字符添加反斜杠，`shopt -u complete_fullquote` 时允许 `$` 按 Bash 语义不加反斜杠；新增 `file_completion_honors_complete_fullquote` ConPTY 回归，定向测试通过。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 527/527、interactive 51/51、awk 5/5、external 7/7、file_management 10/10、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8；性能测试 1 个通过、1 个按约定忽略，Doc-tests 0/0。
- 本批 `cargo fmt --check`、Clippy、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `bf3c6785cdfda39b6f75572f896f99a6f4ec82e2e1ff3825df0e7a151971db06`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-complete-fullquote-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-complete-fullquote-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-complete-fullquote-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批实现交互目录补全的 `direxpand` 和 `dirspell`：启用 `direxpand` 时 `~/` 目录前缀替换为实际 Windows 目录，启用 `dirspell` 时对最后一级目录进行唯一最近拼写纠正；新增 `directory_completion_honors_direxpand_and_dirspell` ConPTY 回归，定向测试通过。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 527/527、interactive 50/50、awk 5/5、external 7/7、file_management 10/10、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8；性能测试 1 个通过、1 个按约定忽略，Doc-tests 0/0。
- 本批 `cargo fmt --check`、Clippy、release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `438020b5902dafb1a8b2905e6f621210e530406c034cc0087b41a77cee3751ec`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-directory-completion-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-directory-completion-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-directory-completion-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批将 `FIGNORE` 与 `force_fignore` 过滤下沉到共享 `file_matches`，因此 `complete -f`、`compgen -f`、`dirnames`/`plusdirs` 与交互文件补全保持一致；新增 `programmable_file_completion_honors_fignore_and_force_fignore` 回归，定向测试通过。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 527/527、interactive 48/48，其他发布与工具测试组全部通过；性能基准按约定 1 个通过、1 个忽略。
- 本批 `cargo fmt --check`、Clippy、最新 release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `f4fa96dcfe6c4cd74306d89e9817d402ca8fad6c9c8b2efe9848a9ff5364d95e`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-fignore-prog-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-fignore-prog-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-fignore-prog-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批实现文件名补全的 `FIGNORE` 与 `force_fignore` 语义：匹配后缀的普通文件默认被过滤，目录不受影响；关闭 `force_fignore` 且没有非忽略候选时保留唯一忽略候选；新增 `file_completion_honors_fignore_and_force_fignore` ConPTY 回归，定向测试通过。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 526/526、interactive 48/48，其他发布与工具测试组全部通过；性能基准按约定 1 个通过、1 个忽略。
- 本批 `cargo fmt --check`、Clippy、最新 release 构建和 `scripts/package.ps1` 均通过；修复 `scripts/verify-package.py` 在受保护发布目录中重复覆盖重定向文件的验证器缺陷后，`verify-package.py` 通过，发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `4968da0f5951078bbbd0d6bcf2f9c1fc1bee4ad9e4c675e9dcf8a9448e2e6689`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-fignore-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-fignore-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-fignore-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批实现交互 `shopt -s no_empty_cmd_completion`：空命令行不再搜索 PATH 候选，但显式 EMPTY programmable completion 仍保留；新增 `no_empty_cmd_completion_skips_path_candidates` ConPTY 回归，定向测试通过。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 526/526、interactive 47/47，其他发布与工具测试组全部通过；性能基准按约定 1 个通过、1 个忽略。
- 本批 `cargo fmt --check`、Clippy、最新 release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `53acb32fa588f011f1a1e108266ee723668de802b263f0842bfc0dca1e411e4a`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-no-empty-cmd-20270101-execscript/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-no-empty-cmd-20270101-nameref/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-no-empty-cmd-20270101-new-exp/report.json` 中对应 case 的 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批实现交互 `shopt -s checkwinsize`：每条命令完成后从 Win32 控制台窗口更新 `COLUMNS` 和 `LINES`，并新增 `checkwinsize_updates_columns_and_lines_after_a_command` ConPTY 回归；非交互模式不改变。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、集成非忽略测试 669/669，性能基准按约定 1 个通过、1 个忽略；定向交互测试通过。
- 本批 `cargo fmt --check`、Clippy、最新 release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `7004afd67e60343bc7a98af734b8e164e367005bfc931f1396b4b80ec66eb74f`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-checkwinsize-20270101-execscript/report.json` 为 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-checkwinsize-20270101-nameref/report.json` 为 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-checkwinsize-20270101-new-exp/report.json` 为 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批实现 `shopt -s checkhash`：命令缓存命中但路径已消失时清除过期缓存并重新搜索当前 `PATH`；新增 `shopt_checkhash_researches_path_after_a_cached_executable_disappears` 回归。
- 本批定向 `checkhash` 回归通过；完整 Windows release 串行测试无失败：单元测试 5/5、集成非忽略测试 668/668，性能基准按约定 1 个通过、1 个忽略。
- 本批 `cargo fmt --check`、Clippy、最新 release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `c20e42139244ddd35042c09d433ed764cd94432edd53bfa9fdd123938330cbd3`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-checkhash-20270101-execscript/report.json` 为 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-checkhash-20270101-nameref/report.json` 为 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-checkhash-20270101-new-exp/report.json` 为 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批补齐可编程补全函数的 `COMP_WORDBREAKS`：继承用户自定义值，未设置时提供 Bash 默认分隔符，并在 `compgen -F` 和交互补全函数中以局部上下文可见；新增 `programmable_completion_exports_wordbreaks_to_functions` 回归。
- 本批完整 Windows release 串行测试无失败：单元测试 5/5、entry 523/523、interactive 44/44，其他发布与工具测试组全部通过；性能基准按约定 1 个通过、1 个忽略。
- 本批 `cargo fmt --check`、串行 Clippy、最新 release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `fe008d9a2fc7002859a17bb4892213cd88450624cd6c5609b6cff384dd472e09`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-comp-wordbreaks-20270101-execscript/report.json` 完整且 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-comp-wordbreaks-20270101-nameref/report.json` 完整且 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-comp-wordbreaks-20270101-exp/report.json` 完整且 `passed: true`，CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

- 本批新增 `localvar_inherit` shell option：函数中的新 `local` binding 继承外层同名变量的值和非-nameref 属性，默认保持关闭；新增 `localvar_inherit_copies_values_and_attributes` 回归，未将 nameref 继承语义扩大为已完成。
- 本批完整 Windows release 串行测试通过，0 失败：658 个集成非忽略测试、单元测试 5/5；entry 521/521、interactive 44/44，性能基准按约定 1 个通过、1 个忽略。
- 本批 `cargo fmt --check`、Clippy、最新 release 构建均通过；`scripts/package.ps1` 和 `scripts/verify-package.py` 通过，发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `508de60c227e8e3ec66319fff146b285130bed3926ed7c1d87960b969cc805cc`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-20270101-localvar-inherit-execscript/report.json` 中 CentOS/Windows status 均为 0、`passed: true`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-20270101-localvar-inherit-nameref/report.json` 中 CentOS/Windows status 均为 0、`passed: true`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-20270101-localvar-inherit-new-exp/report.json` 中 CentOS/Windows status 均为 0、`passed: true`，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批新增 `localvar_unset` shell option：从嵌套函数 `unset` 调用命中前一动态作用域时保留该作用域的未设置 binding，直到声明它的函数返回；新增 `localvar_unset_keeps_previous_scope_unset_until_return` 回归。
- 本批完整 Windows release 串行测试通过，0 失败：659 个集成非忽略测试、单元测试 5/5；entry 522/522、interactive 44/44，性能基准按约定 1 个通过、1 个忽略。
- 本批 `cargo fmt --check`、Clippy、最新 release 构建均通过；`scripts/package.ps1` 和 `scripts/verify-package.py` 通过，发布入口验证为 133/133，当前发布包 `wbash.exe` SHA-256 为 `73e635b99bbab96854f9e595eab8c5207db0838a90fc90a58364d2b1b5570f42`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 数据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-20270101-localvar-unset-execscript/report.json` 中 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-20270101-localvar-unset-nameref/report.json` 中 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-20270101-localvar-unset-new-exp/report.json` 中 `passed: true`、CentOS/Windows status 均为 0，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

### 最近可靠验收证据

- Windows release 全量串行测试：658 个集成非忽略测试通过，0 失败，单元测试 5/5；性能基准按约定忽略。
- cargo fmt --check：通过。
- cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc -- -D warnings：通过。
- 最新 Windows x64 release 构建：通过。
- scripts/package.ps1：通过。
- scripts/verify-package.py：133/133 发布工具入口通过。
- 最新发布包 wbash.exe SHA-256：ee5ac1ea4e7b444cdb25930dbed388f89e2241970c18f6dc59c780a831c80c7f。
- 本批在 Shell 初始状态创建时初始化 Bash 特殊参数 `$_`；因此 `-u` 启动的第一条命令可以安全读取 `$_`，并新增 `underscore_special_parameter_is_initialized_before_nounset_commands` 回归。
- 本批修复 `exec -l` 在没有显式 `-a` 时的命令名：自动使用 `-<可执行文件名>` 作为子 wbash 的 `argv[0]`，并新增 `exec_l_sets_the_login_command_name_for_wbash_children` 回归。
- 本批让无参数 `trap` 与 `trap -p` 共用可复用 Shell 引号输出，含单引号动作不再生成不可重新解析的结果；新增 `trap_without_options_reuses_actions_containing_single_quotes` 回归。
- 本批完整 Windows release 串行测试最终通过，0 失败：658 个集成非忽略测试、单元测试 5/5，性能基准按约定忽略；其中 entry 520/520、interactive 44/44，未将此前一次交互 Job Object 竞态失败当作通过。
- 本批 `cargo fmt --check`、Clippy、最新 release 构建、`scripts/package.ps1` 和 `scripts/verify-package.py` 均通过；发布入口验证为 133/133，发布包 `wbash.exe` SHA-256 为 `ee5ac1ea4e7b444cdb25930dbed388f89e2241970c18f6dc59c780a831c80c7f`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 9.5p1 的 SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 二进制数据、错误凭据和 wbash 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-20270101-final-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-20270101-final-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-20270101-final-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批补齐 Bash 特殊参数 `$_` 的命令边界更新：命令展开读取上一条命令的最后参数，命令执行前保存当前展开后的最后参数；覆盖普通命令、函数调用、外部命令、无参数命令和赋值-only 命令的回归语义。
- 本批完整 Windows release 串行测试通过，0 失败：658 个集成非忽略测试、单元测试 5/5，性能基准按约定忽略；新增 `underscore_special_parameter_tracks_the_previous_command_argument` 回归通过；`cargo fmt --check`、Clippy、release 构建均通过。
- 本批 package 和 `verify-package.py` 均通过，发布入口验证为 133/133，发布包 wbash.exe SHA-256 为 `744fd31a1387b9e2736c78372fa928e2c209c5a6e1acaf203fd41783297ddb52`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 9.5p1 的 SSH、SCP、公钥、严格 `known_hosts`、PTY、Unicode/NUL 二进制数据、错误凭据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-20270101-underscore-upstream-run-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-20270101-underscore-upstream-run-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-20270101-underscore-upstream-run-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批修复 `trap -p` 的动作序列化：使用可复用的 Shell 引号输出含单引号、控制字符或其他特殊字符的 trap 动作；新增 `trap_print_reuses_actions_containing_single_quotes` 回归。
- 本批完整 Windows release 串行测试通过，0 失败：658 个集成非忽略测试、单元测试 5/5，性能基准按约定忽略；`cargo fmt --check`、Clippy、release 构建均通过。
- 本批 package 和 `verify-package.py` 均通过，发布入口验证为 133/133，发布包 SHA-256 为 `e014d53e82cbe15569fcfb27a4c6c27a7c69ea15a9b8006acc4541f41d496006`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 9.5p1 的 `ssh`、`scp`、公钥、严格 `known_hosts`、PTY、Unicode/NUL 二进制数据、错误凭据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-20270101-trap-quote-upstream-run-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-20270101-trap-quote-upstream-run-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-20270101-trap-quote-upstream-run-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批按 Bash 4.4 `trap` 语义恢复单独 `trap SIGNAL_SPEC` 的默认处理：非 POSIX 模式下 `trap INT`、`trap EXIT`、`trap ERR`、`trap DEBUG` 和 `trap RETURN` 清除对应现有 trap；POSIX 模式仍要求显式 `-`；新增 `trap_single_signal_spec_reverts_the_existing_trap` 回归。
- 本批完整 Windows release 串行测试通过，0 失败：657 个集成非忽略测试、单元测试 5/5，性能基准按约定忽略；`cargo fmt --check`、Clippy、release 构建均通过。
- 本批 package 和 `verify-package.py` 均通过，发布入口验证为 133/133，发布包 SHA-256 为 `ad4e742e61cd216538100e8b886e9a74d648d500dc72723ecc1ffb4d09fe0dea`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 9.5p1 的 `ssh`、`scp`、公钥、严格 `known_hosts`、PTY、Unicode/NUL 二进制数据、错误凭据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-20270101-trap-default-upstream-run-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-20270101-trap-default-upstream-run-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-20270101-trap-default-upstream-run-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批为 `help -m` 实现 man-style 帮助输出，包含 `NAME`、`SYNOPSIS`、`DESCRIPTION`、`OPTIONS` 和 `EXAMPLE` 命名段；新增 `man_help_uses_named_sections` 回归，定向测试通过。
- 本批完整 Windows release 串行测试通过，0 失败：654 个集成非忽略测试、单元测试 5/5，性能基准按约定忽略；`cargo fmt --check`、Clippy、release 构建均通过。
- 本批 package 和 `verify-package.py` 均通过，发布入口验证为 133/133，发布包 SHA-256 为 `d2c02161606a485d86a0563157aa41cab95ddcf53168c96ca6371660902f4a29`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 9.5p1 的 `ssh`、`scp`、公钥、严格 `known_hosts`、PTY、Unicode/NUL 二进制数据、错误凭据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-help-m-20270101-upstream-run-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-help-m-20270101-upstream-run-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-help-m-20270101-upstream-run-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批按 Bash 4.4 `trap.def` 语义补齐 `trap` 组合选项解析：支持 `-lp`，支持 `trap -p -- SIGNAL`，并保持 `-l` 优先列出信号表；新增 `trap_accepts_combined_options_and_option_terminator` 回归。
- 本批完整 Windows release 串行测试通过，0 失败：655 个集成非忽略测试、单元测试 5/5，性能基准按约定忽略；`cargo fmt --check`、Clippy、release 构建均通过。
- 本批 package 和 `verify-package.py` 均通过，发布入口验证为 133/133，发布包 SHA-256 为 `19274c65804a64dbe2f49b2baf9c4e6a2c2c369852126d212132b74817e0a75c`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 9.5p1 的 `ssh`、`scp`、公钥、严格 `known_hosts`、PTY、Unicode/NUL 二进制数据、错误凭据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-trap-options-20270101-upstream-run-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-trap-options-20270101-upstream-run-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-trap-options-20270101-upstream-run-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批修复 Windows 交互行编辑器对异步 trapped signal 的唤醒：等待控制台输入时轮询待处理信号，返回空输入单元让主循环按正常 trap 生命周期处理；新增 `asynchronous_traps_wake_the_line_editor` 回归。
- 本批为普通异步后台作业增加退出监视器：当 `SIGCHLD` trap 已订阅且作业在交互提示符空闲期间完成时，唤醒行编辑器并交给既有作业刷新逻辑生成逐作业 trap；新增 `asynchronous_sigchld_wakes_the_line_editor` 回归，未改变进程替换和 coprocess 的内部作业过滤。
- 本批新增 `help`、`times`、`suspend` 内建分派、帮助主题和回归覆盖；Windows `suspend` 对当前 Shell 明确报告不支持，不伪造暂停成功。
- 本批新增作业控制回归：`disown -h` 保留作业登记，交互 `huponexit` 只挂断未标记作业；新增 entry/ConPTY 测试均通过。
- 本批让 `kill -- -PID` 支持本 Shell 管理的 Windows Job Object：匹配非内部后台作业时向该 Job Object 的进程发送信号；未知外部进程组仍明确报告 Windows 不支持；新增 `kill_negative_pid_signals_a_managed_job_group` 回归，验证 `kill` 成功且 `wait` 得到 143。
- 本批扩展 `kill -- -PID` 的 Windows Job Object 组信号回归：枚举托管组的全部成员并向每个成员发送可映射信号，保留未托管进程组的明确不支持诊断；新增 `kill_negative_pid_signals_all_members_of_a_managed_job_group`，验证 leader trap、leader wait 状态和子进程终止结果。
- 本批完整 Windows release 串行测试新增回归后仍为 639 个非忽略测试通过、0 失败；`cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过，包验证为 `133/133`。
- 本批统一 `kill %jobspec` 与负 PID 的托管 Job Object 语义：jobspec 现在也向全部成员发送信号；新增 `kill_jobspec_signals_all_members_of_a_managed_job_group`，并通过全部 509 个 entry 测试及 639 个非忽略 Windows 测试。
- 本批修复嵌套 Job Object 信号竞态：枚举托管及继承组的后代 PID，先向全部可处理成员广播信号，再保护已收到信号成员的祖先，重试 Windows 终止竞态，并保留原始继承句柄回退；新增 `kill_jobspec_signals_nested_members_of_an_inherited_job_group`。
- 本批将 `huponexit` 改为组信号路径，避免只挂断作业 leader；定向交互回归、全部 509 个 entry 测试、639 个非忽略 Windows 测试和三个固定 upstream 组均通过。
- 本批实现 `checkjobs` 交互退出语义：首次 `exit` 列出运行/停止作业并延迟退出，后续确认才退出；新增 `checkjobs_defers_interactive_exit_until_confirmed` 回归。
- 本批实现 `set -o notify` 的异步后台作业通知：Windows 子进程完成 watcher 唤醒空闲行编辑器，报告 Done/Exit/Stopped 状态并去重；与 `trap CHLD` 唤醒路径共存；新增 `notify_reports_completed_background_jobs_without_a_new_command` 回归。
- 本批完整 Windows release 串行测试为 641 个集成非忽略测试通过、0 失败；两条新增交互回归均通过，性能基准按约定忽略；fmt、Clippy、release 构建、package 和 `verify-package.py` 均通过，包验证为 `133/133`。
- 本批修复默认作业通知语义：提示符前始终报告已完成或停止的普通后台作业，`set -o notify` 仍只负责作业完成时唤醒空闲行编辑器；新增 `completed_background_jobs_are_reported_before_the_next_prompt` 回归，并与异步通知回归共同通过。
- 本批修复 `wait -n` 在交互提示符已报告完成作业后的错误过滤：作业通知状态不再阻止 `wait -n` 消费仍登记在作业表中的已完成作业；新增 `wait_n_consumes_a_job_after_prompt_notification` 交互回归。
- 本批完整 Windows release 串行测试通过，0 失败；entry 509/509、interactive 40/40，其他集成组及单元测试均通过，性能基准按约定忽略；`cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过，包验证为 `133/133`，新包 SHA-256 为 `5a21186ae2909e6fa9646678d9bd13dab79f8857ab5d49fffc35db859038675e`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-wait-n-notification-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-wait-n-notification-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-wait-n-notification-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-notify-nameref-20270101/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-notify-new-exp-20270101/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-notify-execscript-20270101/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-default-notify-20270101-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-default-notify-20270101-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-default-notify-20270101-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-nameref-inherited-group-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-new-exp-inherited-group-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-execscript-inherited-group-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批修复 Job Object 后代枚举和祖先保护的错误吞掉问题：进程快照失败现在显式传播，禁止在无法确认进程树时猜测并强杀；定向回归、全量 Windows 串行测试和 Clippy 均通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-nameref-error-propagation-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-new-exp-error-propagation-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-execscript-error-propagation-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-nameref`：1/1 通过；`target/centos-nameref-jobspec-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：1/1 通过；`target/centos-new-exp-jobspec-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：1/1 通过；`target/centos-execscript-jobspec-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-nameref`：1/1 通过；`target/centos-nameref-job-group-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：1/1 通过；`target/centos-new-exp-job-group-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：1/1 通过；`target/centos-execscript-job-group-20261231/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-nameref`：1/1 通过；`target/centos-nameref-disown-next/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。
- 本批固定 CentOS `upstream-run-new-exp`：1/1 通过；`target/centos-new-exp-disown-next/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。
- 本批固定 CentOS `upstream-run-execscript`：1/1 通过；`target/centos-execscript-disown-next/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END。
- 本批新增信号回归：trapped signal 中断后台 `wait` 时 trap 观察到 `138`；三个后台作业分别触发一次 `SIGCHLD` trap；定向测试均通过。
- 本批固定 CentOS 重跑：`target/centos-nameref-next/report.json`、`target/centos-new-exp-next/report.json` 和 `target/centos-execscript-next/report.json` 均完整，三个 `centos-serial.log` 均同时包含 P0-DATA 和 P0-END，均为 1/1 通过。
- 本批回归覆盖 here-string 命令替换、`/dev/stdin`、脚本模式重定向和越界 I/O 编号；全部通过。Windows here-document 临时文件优先使用 `TMPDIR`，并通过可共享、立即删除目录项的 Win32 文件句柄避免系统临时目录 ACL 差异。
- 本批固定 CentOS 重跑（同一 PowerShell 进程设置 `TEMP`、`TMP`、`TMPDIR`）：`target/centos-nameref-signal-corrected/report.json`、`target/centos-new-exp-signal-corrected/report.json` 和 `target/centos-execscript-signal-corrected/report.json` 均完整，三个 `centos-serial.log` 均同时包含 P0-DATA 和 P0-END，均为 1/1 通过；这是真实环境修正后的证据，不改变正式 GNU 状态。
- 本批固定 CentOS 重跑（同一 PowerShell 进程设置 `TEMP`、`TMP`、`TMPDIR`）：`target/centos-nameref-sigchld-wake/report.json`、`target/centos-new-exp-sigchld-wake/report.json` 和 `target/centos-execscript-sigchld-wake/report.json` 均完整，三个 `centos-serial.log` 均同时包含 P0-DATA 和 P0-END，均为 1/1 通过；这是真实环境修正后的证据，不改变正式 GNU 状态。
- 本批固定 CentOS 重跑（同一 PowerShell 进程设置 `TEMP`、`TMP`、`TMPDIR`）：`target/centos-nameref-kill-group/report.json`、`target/centos-new-exp-kill-group/report.json` 和 `target/centos-execscript-kill-group/report.json` 均完整，三个 `centos-serial.log` 均同时包含 P0-DATA 和 P0-END，均为 1/1 通过；这是真实环境修正后的证据，不改变正式 GNU 状态。
- 本批修复 ConPTY 行编辑器 `Ctrl-T` 字符转置：行尾交换最后两个 Unicode 字符，行中交换光标两侧字符，单字符和起始光标保持不变；新增 `line_editor_transposes_characters_with_ctrl_t` 回归。
- 本批补齐行编辑器 `Meta-b`/`Meta-f`：支持 ESC 前缀和左 Alt 组合键，按 Unicode 字符边界跳转到前后单词；新增 `line_editor_moves_by_words_with_meta_b` 回归覆盖前后移动与单词删除。
- 本批补齐行编辑器 `Meta-d`：从光标处删除后续单词，复用 Unicode 字符边界逻辑并保持未知 Meta 快捷键不插入控制字符；同一 ConPTY 回归覆盖删除语义。
- 本批定向 `interactive` 测试为 42/42，完整 Windows release 串行为 0 失败；entry 509/509，streams 23/23，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `5384c2fcf46ff69e9049a91cbcaf8d22dcae3d9d080a747b05af86a86ec7269e`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-meta-delete-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-meta-delete-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-meta-delete-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批定向 `interactive` 测试为 42/42，完整 Windows release 串行为 0 失败；entry 509/509，streams 23/23，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `d9473b7a1a461d014f0a6a8b76ae7d4819feba9033be997418da70ff8f663a06`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-meta-word-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-meta-word-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-meta-word-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批定向 `interactive` 测试为 41/41，完整 Windows release 串行为 0 失败；entry 509/509，streams 23/23，trap 定向 29/29，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `8372ad33f770c8bfc0bd3021fcde35c6a0977719dd80c6c4777d89e6e02bf160`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-ctrl-t-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-ctrl-t-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-ctrl-t-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批修复 ConPTY 前台输入代理的 `Ctrl-Z` 语义：控制台输入和管道输入均识别 `0x1A`，不再把停止字符转发给前台子进程；前台等待检测暂停请求后停止 Windows Job Object，保留作业登记并返回 Bash 风格的 148 状态，后续 `fg` 可恢复作业。新增 `ctrl_z_stops_a_foregrounded_job_and_fg_resumes_it` 回归。
- 本批定向交互测试为 43/43；完整 Windows release 串行测试通过，0 失败：entry 509/509、external 7/7、file_management 10/10、interactive 43/43、regex_tools 24/24、search 12/12、storage 5/5、streams 23/23、text 8/8，单元测试 3/3，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `1054dadd2b910e9ef4e484f4dc96a909d240080d3c6fcdefd0d5f589588dcce6`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-ctrl-z-20261231b-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-ctrl-z-20261231b-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-ctrl-z-20261231b-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批补充 `WBASH_GUIDE.md`：记录 Windows Terminal/ConPTY 下 `Ctrl-Z` 的真实停止/恢复语义、`fg`/`bg`/`wait` 行为、`suspend` 的明确不支持诊断，以及 `WBASH_OPENSSH_DIR` 和真实 OpenSSH `ssh`/`scp` 远程验收边界。
- 本批完整 Windows release 串行测试通过，0 失败：entry 509/509、external 7/7、file_management 10/10、interactive 43/43、regex_tools 24/24、search 12/12、storage 5/5、streams 23/23、text 8/8，单元测试 3/3，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `69662bc85c367afa56417415fe5222f1c3b7c5774682584191bbe84a06eca720`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-guide-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-guide-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-guide-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批修复前台输入代理的 `Ctrl-Z` 尾部输入丢失：Windows 管道输入现在先窥视缓冲区，只消费到停止字符为止，停止字符后的字节留给恢复后的交互 Shell；新增 `ctrl_z_preserves_input_after_the_stop_character` 回归，并与原有停止/恢复回归共同通过。
- 本批定向 `interactive` 的 Ctrl-Z 回归为 2/2；完整 Windows release 串行测试通过，0 失败：647 个集成非忽略测试（含 awk 5/5、entry 509/509、external 7/7、file_management 10/10、interactive 44/44、regex_tools 24/24、search 12/12、storage 5/5、streams 23/23、text 8/8），单元测试 3/3，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `11ec42ddc9cf0e9fc54168feb08e25bf70cd211d56199b7c024db09017e998b6`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-ctrl-z-tail-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-ctrl-z-tail-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-ctrl-z-tail-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批新增 Windows `CTRL_BREAK_EVENT` 信号映射：控制台 Ctrl-Break 记录为 `SIGQUIT`，默认退出状态为 131，托管 Job Object 以相同状态终止；新增 `ctrl_break_returns_quit_status_for_a_console_job` 回归，Ctrl-C 130 语义保持不变。
- 本批完整 Windows release 串行测试通过，0 失败：649 个集成非忽略测试（含 awk 5/5、entry 509/509、external 7/7、file_management 10/10、interactive 44/44、regex_tools 24/24、search 12/12、storage 5/5、streams 25/25、text 8/8），单元测试 3/3，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `c42a19f848d2e4e4ccd3bea7b65d6e0245a11905fd8e1aaea389ebe696b4aeb8`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-ctrl-break-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-ctrl-break-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-ctrl-break-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批新增真实 Windows `CTRL_BREAK_EVENT` trapped `QUIT` 回归：前台作业被终止后执行 `QUIT` trap，并继续完成后续命令序列；新增 `ctrl_break_runs_quit_trap_and_continues_command_sequence`，默认 Ctrl-Break 131 回归和 Ctrl-C 130 回归保持通过。
- 本批完整 Windows release 串行测试通过，0 失败：650 个集成非忽略测试（含 awk 5/5、entry 509/509、external 7/7、file_management 10/10、interactive 44/44、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8），单元测试 3/3，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `0b29fd4f64593a64d3902f446207a373e3e0e89a6a8879ae6fb06153a0a21dc0`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-ctrl-break-trap-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-ctrl-break-trap-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-ctrl-break-trap-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批扩展 Windows 控制台事件映射：`CTRL_CLOSE_EVENT`、`CTRL_LOGOFF_EVENT` 和 `CTRL_SHUTDOWN_EVENT` 统一映射为 Bash `SIGHUP`，并保留 Ctrl-C=`SIGINT`、Ctrl-Break=`SIGQUIT`；新增 `maps_windows_console_events_to_bash_signals` 单元回归。
- 本批完整 Windows release 串行测试通过，0 失败：650 个集成非忽略测试（含 awk 5/5、entry 509/509、external 7/7、file_management 10/10、interactive 44/44、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8），单元测试 4/4，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `aa0e95d3d5ac04a5e9d0d850f7e5085d2e9d2c431c2478f41e86a2356c82b42e`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-hup-events-20261231-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-hup-events-20261231-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-hup-events-20261231-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批完成一次真实 Windows OpenSSH 9.5p1 远程数据验收：可控 Paramiko SSH/SFTP 服务端上的 `ssh` 远程命令返回 0；包含 Unicode 文件名和 NUL 字节的二进制文件通过 `scp` 上传、下载均返回 0；远端和下载文件 SHA-256 均为 `be248008ed447b44f6c2e8ddd41a7beaf98231765e2143327d3a956883ebea66`；同一服务端的 `wbash -c 'ssh ...'` 转发返回 0。此证据覆盖远程命令和 SFTP 数据路径，但不替代 TTY、密钥认证、known_hosts 策略和生产凭据验收。
- 本批新增动态 fd 回归：显式 `exec {fd}` 的持久化与关闭、`varredir_close` 的自动回收、以及嵌套 `wbash` 的动态描述符继承；三个定向测试均通过。
- 本批新增发布基线回归 `every_published_entry_provides_help`：真实运行 `src/commands.txt` 中全部 133 个入口的 `--help`，均返回 0、无 stderr 且包含入口名、Usage 和 `--help`。
- 本批完整 Windows release 串行测试通过，0 失败：654 个集成非忽略测试（含 awk 5/5、entry 513/513、external 7/7、file_management 10/10、interactive 44/44、regex_tools 24/24、search 12/12、storage 5/5、streams 26/26、text 8/8），单元测试 4/4，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy、release 构建、package 和 `verify-package.py` 均通过；发布入口验证为 133/133，发布包 SHA-256 为 `443cf7db6fba8d6d25a876962a331579ae4b5a373e2d27f5d831e3e5368d2041`。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-help-20270101-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-help-20270101-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-help-20270101-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-final-20270101-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-final-20270101-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-final-20270101-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，CentOS/Windows status 均为 0。
- 本批新增并扩展 `scripts/verify-openssh.py`：在 Windows OpenSSH 9.5p1 上对本机一次性 Paramiko SSH/SFTP 服务端真实验证 `ssh`/`scp` 公钥认证、严格 `known_hosts`、`ssh -tt` PTY 请求、Unicode 路径和含 NUL 字节的二进制上传下载及 SHA-256、错误密钥和错误主机密钥失败，以及 `wbash -c` 的 `ssh` 转发；脚本通过 `icacls` 收紧临时私钥 ACL，并在退出时删除凭据和临时目录。
- SSH/SCP 验收现在由永久脚本和远程数据断言共同覆盖；不使用生产凭据，不把本地 `scp` 成功冒充远程验收。
- 本批定向 `entry` OpenSSH 测试为 1/1；`scripts/verify-openssh.py` 真实运行通过。
- 本批完整 Windows release 串行测试通过，0 失败：654 个集成非忽略测试、单元测试 4/4，性能基准按约定忽略；`cargo fmt --check`、Clippy 和 release 构建均通过。
- 本批 package 和 `verify-package.py` 均通过，发布入口验证为 133/133，发布包 SHA-256 为 `92e99c940edd7b6e002abc28c6b852980c411dc0bccc62cb1aa4602f03e778e9`。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-openssh-20270101-upstream-run-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-openssh-20270101-upstream-run-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-openssh-20270101-upstream-run-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 9.5p1 的 `ssh`、`scp`、公钥、严格 `known_hosts`、PTY、Unicode/NUL 二进制数据、错误凭据和 `wbash` 转发检查全部通过。
- 本批完整 Windows release 串行测试再次通过，0 失败：654 个集成非忽略测试、单元测试 4/4，性能基准按约定忽略；`cargo fmt --check`、Clippy 和 release 构建均通过。
- 本批 package 和 `verify-package.py` 均通过，发布入口验证为 133/133，发布包 SHA-256 为 `2ac7cd96cb2d17b56586b91e7a381c8d67d60334f561f5de89d95b86c444b20a`。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-openssh-scp-20270101-upstream-run-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-openssh-scp-20270101-upstream-run-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-openssh-scp-20270101-upstream-run-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 最近的 RETURN 聚焦差分：2/2 通过；定向 Rust RETURN 回归：10/10 通过。
- 最近完整扩展 CentOS 矩阵曾以 WBASH_GUEST_TIMEOUT=600 完成 915/915；扩展超时不替代固定矩阵，也不改变正式 GNU 状态。
- 先前固定 WBASH_GUEST_TIMEOUT=180 矩阵超时的记录已由 `nameref`、`new-exp` 和 `execscript` 的新固定矩阵证据取代；旧输出仍不作为通过依据。
- 本批实现 `shopt -s autocd` 的目录命令自动切换，以及 `shopt -s cdable_vars` 的变量目录解析；新增 `entry` 回归覆盖 `PWD`/`OLDPWD` 状态，定向测试通过。
- 本批完成 `COMP_WORDBREAKS` 的共享默认值和交互补全分隔符语义；完整 Windows release 串行测试通过，0 失败：654 个集成非忽略测试、单元测试 5/5，性能基准按约定忽略。
- 本批 `cargo fmt --check`、Clippy 和 release 构建均通过；package 与 `verify-package.py` 通过，发布入口验证为 133/133，发布包 SHA-256 为 `d40b5e563785d4b30295c06a86a49d81b013fedd637ea2f5ecdc63f968395700`。
- 本批再次运行 `scripts/verify-openssh.py`：Windows OpenSSH 的 ssh/scp、公钥、严格 `known_hosts`、PTY、Unicode/NUL 二进制数据、错误凭据和 `wbash` 转发检查全部通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-options-20270101-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-options-20270101-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-options-20270101-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批实现 `shopt -s cdspell` 的唯一目录拼写修正：支持单字符编辑错误和相邻换位，歧义候选保持失败；新增 `entry` 回归通过。
- 本批完整 Windows release 串行测试通过，0 失败：655 个集成非忽略测试、单元测试 5/5，性能基准按约定忽略；`cargo fmt --check`、Clippy 和 release 构建均通过。
- 本批 package 与 `verify-package.py` 通过，发布入口验证为 133/133，发布包 SHA-256 为 `93e3388bba53ad79520b1ef51be6764dd4e22d757e6a037d3514fdb692322241`；`scripts/verify-openssh.py` 通过。
- 本批固定 CentOS `upstream-run-execscript`：`target/centos-cdspell-20270101-execscript/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-nameref`：`target/centos-cdspell-20270101-nameref/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。
- 本批固定 CentOS `upstream-run-new-exp`：`target/centos-cdspell-20270101-new-exp/report.json` 完整，`centos-serial.log` 同时包含 P0-DATA 和 P0-END，1/1 通过。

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
