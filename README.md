# wbash

wbash 用 Rust 和 Win32 在 Windows x64 上原生实现 Bash。兼容基准是 CentOS Linux 8.5.2111 x86_64 的 Bash `4.4.20-2.el8`。目标覆盖启动与调用、脚本语法、展开、内建命令、交互、作业控制和 Bash 运行语义。现有 113 个外部工具入口继续作为发布回归对象，新增 CentOS 工具移植另行跟踪。

本页是仓库唯一的权威项目文档。当前仍有已知差异和未验收能力。固定 CentOS 客体给出共同语义的预期，GNU 驱动给出上游覆盖，Windows 发布版和 ConPTY 验证本机行为。

## 接手顺序

1. 在仓库根目录运行 `git status --short --branch`，审阅所有本地差异，再看[架构导航](#架构导航)、[已知缺口](#已知缺口)和[验收](#验收)。复验报告和构建产物可按本页命令重建。
2. 按 `ask-matt` 流程从已确认的决策进入规格，选取有固定基准和公共入口可复验的一项行为。平台差异、循环和 `case` 分别查关联问题。[决策图 #28](https://github.com/songyuhao95/wbash/issues/28) · [总规格 #32](https://github.com/songyuhao95/wbash/issues/32) · [Windows 平台 #31](https://github.com/songyuhao95/wbash/issues/31) · [循环 #39](https://github.com/songyuhao95/wbash/issues/39) · [case #40](https://github.com/songyuhao95/wbash/issues/40)
3. 按[验收](#验收)重建发布包和测试驱动，再生成当前源码的固定 CentOS 差分。先看 `upstream-run-array`。组驱动的 stdout 包含 `diff` 对 `.right` 文件的输出，块头描述的是输出行。回到 `array.tests` 或对应的 `.sub` 脚本，将第一个真实差异缩成公共入口用例，再对照固定 CentOS 的 stdout、stderr、退出码和副作用。
4. 每批依次做针对性验证、完整验收、规范及规格审阅，再更新本页。继续登记 GNU 默认 79 组的驱动、辅助程序、运行条件和逐项结果。交互、输入超时和作业控制按总规格使用 Windows 原生入口及 ConPTY 验收。

## 构建与使用

使用 Windows x64 MSVC 工具链。构建机验收环境为 Windows 10 x64 22H2、Rust 1.98.1 MSVC 和 Python 3.12。

```powershell
.\scripts\package.ps1
& .\target\wbash-windows-x64\wbash.exe
& .\target\wbash-windows-x64\wbash.exe -c 'printf "%s\n" "$1"' wbash 'two words'
& .\target\wbash-windows-x64\wbash.exe .\example.sh 'two words'
```

无参数入口启动 Windows 终端会话，也可双击 `wbash.exe`。在 `wbash$` 提示符中使用原名命令，例如 `cat "D:/Build Logs/build log.txt" | grep -Ein "^error:"`。输入阶段的 Ctrl+C 取消当前行，运行阶段中断命令并返回 `130`。

公共 `-c 命令 [名称 [参数 ...]]` 默认为 `$0=wbash`，可用名称参数覆盖。文件模式 `[--] 脚本路径 [参数 ...]` 用传入路径作 `$0`。两者保留 stdin 供脚本内的命令使用。`-s [参数 ...]` 从 stdin 读脚本到 EOF。脚本使用 UTF-8，版本库中的 Bash 夹具保持 LF。传递空值、双引号和换行时，用 Python `subprocess.run([...])` 等结构化 argv 接口避免 PowerShell 调用端转义影响观测。

发布脚本把同一个可执行文件复制为 `cat.exe`、`sed.exe` 等原名入口，供独立调用、`find -exec`、`xargs` 和子进程使用。路径处理在文件系统边界完成，常规 Windows `/` 与 `\` 均可用。双引号内以反斜杠结尾的路径需转义，或改用 `/` 收尾。

## 架构导航

公共调用从 `main` 进入 `lib`，经 `interactive` 选调用模式，再由 `shell` 解析和 `pipeline` 执行。排查一项行为时，依次核对 argv 或读入边界、词和引用结构、展开时机、执行状态、进程及文件副作用。

| 入口或模块 | 职责 |
| --- | --- |
| [`src/main.rs`](src/main.rs)、[`src/lib.rs`](src/lib.rs) | 按可执行文件名、公共参数或内部工作进程标记分派。`Utility` 接受 `OsString` 参数和三个字节流，返回退出码。 |
| [`src/interactive.rs`](src/interactive.rs) | 控制台读取、历史、次级提示和非交互入口。公共 `-c`、`-s`、文件与 `source` 按完整语法输入单元推进。`wbash-test-driver -c` 走既有单行解析，`--wbash-test-session` 用于既有逐行夹具。测试多行公共调用时使用 `CARGO_BIN_EXE_wbash`。 |
| [`src/shell.rs`](src/shell.rs) | 词法、复合命令、输入单元边界、引用和 Shell 词展开。为未引用与引用列表保留字段边界。 |
| [`src/glob.rs`](src/glob.rs)、[`src/shell_arithmetic.rs`](src/shell_arithmetic.rs) | 模式匹配、locale 字符类、路径展开，以及含副作用的整数表达式和数组下标求值。 |
| [`src/pipeline.rs`](src/pipeline.rs)、[`src/shell_builtins.rs`](src/shell_builtins.rs)、[`src/type_builtin.rs`](src/type_builtin.rs) | `Session` 持有调用模式、退出状态和控制流。执行复合命令、内建、重定向、管道及命令替换。直接运行的内建可修改会话，隔离执行的阶段使用会话快照。 |
| [`src/shell_state.rs`](src/shell_state.rs) | `ShellState` 保存变量和属性、函数、位置参数、别名、选项及作业。索引数组使用按真实下标排序的映射，并区分已声明未赋值和显式空数组。可继承状态通过序列化传给工作进程，活动作业句柄由父进程持有。 |
| [`src/children.rs`](src/children.rs)、[`src/children/windows.rs`](src/children/windows.rs)、[`src/external.rs`](src/external.rs) | Win32 进程、句柄继承、Job Object 和 Ctrl+C。外部 `.exe` 按显式路径或 `PATH` 解析，文本脚本回退到 Shell 解析。 |
| [`src/files.rs`](src/files.rs)、[`src/file_management.rs`](src/file_management.rs)、[`src/windows_metadata.rs`](src/windows_metadata.rs) | 路径转换、文件身份、替换、重解析点和 Windows 文件属性。权限和落盘使用 `windows_acl`、`windows_permissions`、`windows_attributes`、`windows_sync`。 |
| [`src/upstream.rs`](src/upstream.rs)、[`Cargo.toml`](Cargo.toml)、[`Cargo.lock`](Cargo.lock) | 工具注册及锁定的 Rust 依赖，含 uutils Coreutils 和 `awk-rs`。`sed`、`grep` 与 `regex_tools` 有各自模块，`sed/in_place.rs` 处理原地替换与失败恢复。 |
| [`tests/`](tests/)、[`scripts/`](scripts/) | 发布入口、ConPTY、字节流、外部进程、文件和工具回归。打包与验证脚本分别为 `package.ps1`、`verify-package.py`，固定参考矩阵在 `centos-reference.py`。 |

## 当前行为

| 能力 | 已实现并有回归覆盖的部分 |
| --- | --- |
| 调用与控制流 | 公共命令串、文件及 stdin，位置参数、`set --`、`shift` 和基础 `BASH_ENV`。支持多行 `if`、`for`、算术 `for`、`while`、`until`、`case`、函数、分组和子 Shell，以及 `break`、`continue`、`return`、`exit`。 |
| 展开 | 参数默认值、赋值、模式移除、替换、长度、切片、部分间接引用，`IFS` 分词，波浪号、大括号、路径名、命令和算术展开。支持 ANSI-C 引用、here-document、`<<-` 和 here-string。 |
| 变量与数组 | 标量导出、只读、整数属性和索引数组。覆盖带算术下标的稀疏和复合赋值、空状态、负下标、键列表、稀疏切片、模式运算、`declare -p`、`read -a` 及部分预置数组。预置元素取决于调用方式，函数和加载文件的完整栈行为仍待实现。 |
| 内建与选项 | `source`/`.`、`eval`、`let`、`test`/`[`、`[[`、`alias`、`unalias`、`type`、`read`、`unset`、`readonly`、`declare` 的部分行为。支持 `nounset`、`allexport`、有限的 `posix` 及 `shopt` 选项 `dotglob`、`expand_aliases`、`extglob`、`failglob`、`globstar`、`nocasematch`、`nocaseglob`、`nullglob`、`sourcepath`。 |
| 目录状态 | 启动时初始化 `PWD`，并保留能定位到目录的外部 `OLDPWD`。`cd` 成功后更新两者，`cd -` 打印目标目录。操作系统拒绝切换时保留状态，管道和子 Shell 中的目录变更相互隔离。Windows 入口在 `HOME` 缺失时使用 `USERPROFILE` 作为初值。 |
| 执行 | `;`、`&&`、`||`、`!`、管道和按先后顺序应用的基础重定向。异步列表支持 `&`、`$!`、`jobs` 和 `wait PID`。交互已有历史、多行续读、次级提示和 Ctrl+C 回归。 |

差分默认使用 `LC_ALL=C`。显式 C/POSIX locale 的模式按字节匹配，`C.UTF-8` 使用 Unicode 字符和固定 CentOS 字符类。高位 ANSI-C 八进制和十六进制字节在 Windows 当前转成对应 Unicode 字符并以 UTF-8 输出。管道字节流与 Shell 文本变量是两个边界，参数或模式处理切断多字节序列时仍有差异。

现有外部工具清单以 `scripts/package.ps1` 和 `scripts/verify-package.py` 为准。重定向目标 `/dev/null` 在 Windows 映射为 `NUL`。`pwd`、`find` 等输出 Windows 路径，目录遍历默认停在符号链接和 junction。`stat` 投影文件 ID 和 SID，`chmod` 将所有者写入位映射为文件只读属性，`getfacl`/`setfacl` 对应 DACL，`getfattr`/`setfattr` 用命名数据流保存 `user.*`。平台边界由文件系统与固定差分夹具锁定。

## 已知缺口

- **变量与数组**。GNU `array` 组仍有未通过的行为，具体差分可用最近一次复验命令重新生成。当前只实现索引数组；关联数组、引用属性、声明和属性组合、部分诊断、预置变量的动态值及函数作用域功能仍需实现或验收。空数组和越界负下标读取已有诊断回归，部分 `declare` 诊断前缀仍与 Bash 不同。当前索引数组的文本类型也无法保留含未配对 UTF-16 代理项的 Windows 路径。
- **目录与进程变量**。`cd`/`PWD`/`OLDPWD` 和 `$$` 已有公共回归及固定客体验收。后续仍需补齐 `pwd` 的逻辑与物理路径、链接遍历、`CDPATH` 和诊断格式，并持续核对当前 Shell、子 Shell、工作进程和新启动外部脚本进程的 PID 语义。
- **展开、语法和运行边界**。逐组补齐完整引号与字节语义、展开顺序、复杂重定向和描述符、管道状态与错误传播、`[[` 全语法、`case` 和 extglob 的边界，以及非 C locale 的排序与等价类。
- **内建、启动与状态**。完整启动选项及启动文件、`local`、完整 `declare -f`、`trap`、`mapfile`、`getopts`、Shell 选项、`read -t` 与其他 `read` 选项、函数环境和函数体重定向都需逐项对照规格和参考行为。
- **交互和作业控制**。作业状态变化及通知、`fg`、`bg`、终端控制、提示符配置、编辑与补全需 Windows 原生验收。责任和记录格式见 [#31](https://github.com/songyuhao95/wbash/issues/31)。
- **覆盖范围**。GNU 默认 79 组中只登记了 `alias`、`arith-for`、`array`、`array2`、`braces`、`case`、`invert`、`strip` 八组。其余组和 CentOS 构建配方未覆盖的行为需逐项登记。固定客体对 GNU `.right` 的已知差异也需保留可复验的解释。

## 验收

### Windows

在仓库根目录依次运行。串行运行集成测试以复现本次验收条件。符号链接用例需要足够的 Windows 权限。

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

`tests/entry.rs` 验证正常调用、状态和副作用。`tests/interactive.rs` 用 ConPTY 验证多行输入、分页和中断。`tests/streams.rs` 验证管道和字节重定向。手动性能基准使用 `cargo test --locked --release --target $native --test performance -- --ignored --nocapture`。

### CentOS 与 GNU

本机参考缓存位于 `%LOCALAPPDATA%\wbash\centos-8.5-reference`。迁移机器时从 CentOS 8.5.2111 Vault 取得 `scripts/centos-reference.py` 在 `VERSIONS`、`RELEASE`、`ED_RPM`、`EXT4_RPMS` 中列出的 x86_64 RPM，并提供可运行的 QEMU x86_64。脚本验证固定客体版本，输出 RPM 哈希清单。GNU 4.4 归档的固定 SHA-256 为 `d86b3392c1202e8ff5a423b302e6284db7f8f435ea9f39b5b1b20fd3ac36dfcb`，两份 GNU 测试脚本都会校验归档。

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

建议先重建发布包和驱动，再对照新报告。`report.json` 以用例名为键，含两侧退出状态、原始输出和诊断及文件断言结果。显式平台约定由脚本内对应断言验证。可用 `tar -xOf $archive bash-4.4/tests/array.tests` 查看 GNU 的原始行号和用例。数组夹具用 `BASH_ENV` 提供 `recho`/`zecho` 支持函数，Windows 将 `cd /tmp` 映射到用例自己的临时目录，原始驱动和行号保持不变。固定 CentOS 的 `array` 驱动记录三处 DEL 显示与 `.right` 不同。

```powershell
$report = Get-Content .\target\centos-reference-run\report.json -Raw | ConvertFrom-Json -AsHashtable
$report.Keys | Where-Object { -not $report[$_].passed }
$array = $report['upstream-run-array']
$array.centos | Select-Object status,stdout,stderr
$array.windows | Select-Object status,stdout,stderr
```

`src/pattern-ctype.bin` 是编译时输入。需要重建时，从 `glibc-common-2.28-164.el8.x86_64.rpm` 提取 `usr/lib/locale/C.utf8/LC_CTYPE`，用 `python .\scripts\generate-pattern-ctype.py .\target\LC_CTYPE .\src\pattern-ctype.bin` 校验并生成。

### 2026-12-04 最近一次完整复验

Windows x64 release 串行通过 298 项，1 项手动性能基准未运行。`cargo fmt --check`、`cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc -- -D warnings` 和 113 个原名发布入口均通过。

固定 CentOS 全量矩阵通过 786/787 项，唯一失败是 `upstream-run-array`。矩阵覆盖 GNU Bash 4.4 默认 79 组中的 8 组，以及项目自己的固定平台差分。最近通过的回归覆盖空数组和超出范围的负下标诊断，以及 `declare` 的空下标处理。该次数组组运行在两侧均返回 `1`，CentOS 的首个输出差异块是 `311c311`，Windows 是 `71,72c71,72`。固定 CentOS 和 GNU 随附的 `.right` 有三处 DEL 显示差异，定位 Windows 行为时以固定 CentOS 为比较基准。可按上方命令重新生成报告。

## 2026-12-04 当前交接快照

- 工作区是 `D:\syh_code\dsh-shell`。当前源码和回归夹具均已纳入唯一根提交，本地 `main` 与 `origin/main` 同步。接手时先检查实际工作区状态，按正常开发流程继续。
- 最近完成的是索引数组的越界负下标读取和 `declare` 空下标诊断。行为位于 `src/shell_state.rs` 与 `src/pipeline.rs`，公共入口及固定 CentOS 回归位于 `tests/entry.rs` 与 `scripts/centos-reference.py`。
- 从 `upstream-run-array` 的首个可复现差异着手。涉及数据表示时，先沿声明、复合赋值、展开、`unset` 和工作进程序列化核对索引数组与关联数组各自的语义，再决定改动落在哪一层。
- 完整兼容目标仍在推进。除数组差分外，还需补齐剩余 GNU 测试组、项目规格覆盖和 Windows 原生交互及作业控制验收。用已有矩阵衡量当前覆盖，并在补齐验收后判定目标完成。

## 开发习惯

- 先用固定 CentOS 锁定 stdout、stderr、状态、输入单元边界和副作用，再从公共入口写最小回归。涉及进程或终端时加对应的 Windows 原生断言。夹具修改须能解释差异并保留 Bash 语义，避免通过放宽断言消除差异。
- 沿用现有解析、状态、管道、路径和 Win32 句柄抽象。保持引用与字段边界，系统参数用 `OsString`，管道保留原始字节。状态改动同时检查父会话、函数、`source`、管道、命令替换与子 Shell 中受影响的路径。文件改动检查失败恢复、元数据和临时文件。
- 保留完整源码、锁文件、许可证、编译时数据、复验脚本及测试夹具。构建输出、Python 缓存、报告和虚拟机产物留在忽略的 `target/`、缓存目录或工作区外。更新本页时用本次源码的复验结果替换旧计数。

### 建议技能

按任务选用 `diagnosing-bugs` 定位解析、字节或进程差异，`tdd` 锁定公共入口行为，`codebase-design` 检查模块职责，`code-review` 分别审阅编码规范和兼容规格，`handoff` 更新本页。
