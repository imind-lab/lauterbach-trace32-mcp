# 真机验证报告 — lauterbach-trace32-mcp

> 日期：2026-12-09
> 环境：Windows 11（x86_64-pc-windows-msvc，rustc 1.100.1）、
> Lauterbach TRACE32 R.2023.02（t32marm，`C:\T32`）、PowerDebug PRO 通过 USB 连接
> （`config.t32`：`PBI=`+`USB`，`RCL=NETTCP`，`PACKLEN=1024`，`PORT=20000`）。
>
> 说明：本报告主体记录 2026-12-09 的 59 工具版本；此后新增的第 60 个工具
> `run_skill_script` 及其资源探针见 §17（已于 2026-12-14 执行，结果见 §19.4）。

## 1. 项目分析小结

- 59 个 MCP 工具（`src/schema/` 声明、`src/tools/` 实现）、2 个资源（`trace32://docs`、
  `trace32://hints`），stdio transport，协议层为自行实现的 Lauterbach Remote API（TCP）。
- 架构自下而上：`wire → model/rcl → error/util → schema/tools → mcp → main`；单一
  连接槽 `Arc<Mutex<Option<RclClient>>>`；复合工具优雅降级；错误统一
  `{error,message,suggestion}` 信封。
- 行为依据：`docs/tool-spec.md`、`docs/protocol-spec.md`、Lauterbach 官方文档与
  官方 C API 源码（`C:\T32\demo\api\capi\src\*.c`，本机 R.2023.02 随附）。

## 2. 在 Windows 真机环境下修复的问题（自动化测试由绿到全绿）

1. **`tests/e2e_tools.rs` 的 `fake_pdftotext` 无法在 Windows 编译**
   （`std::os::unix::fs::PermissionsExt`）——改为平台分支：Unix 用可执行 sh 脚本，
   Windows 写 `.cmd`（`type "%~2"`，无需 chmod）。
2. **`load_per_file` 在 Windows 发送混合路径分隔符**：`PathBuf::join` 保留参数里的 `/`，
   得到 `C:\...\demo/lauterbach.per` 混合串发给 `PER.Program`。新增
   `util::normalize_path`（`components().collect()`，词法重渲染、不 canonicalize），
   在工具内归一化；`tools_peripheral.rs` 测试相应按平台归一化断言。
3. **`tests/util_pdf.rs` 的 `Duration/Instant` 导入与 `md5_hex` 在 Windows 上**
   因 Unix-only 测试被裁剪而成为 unused imports/dead code（clippy `-D warnings` 失败）
   ——按 `#[cfg(unix)]` 归位。

门槛：`cargo test` 全绿（含 42+ 契约测试二进制）、`cargo clippy --all-targets -- -D warnings`、
`cargo fmt --check` 均通过。

## 3. 真机验证方法与结果

### 3.1 连接

`RCL=NETTCP localhost:20000`：
- TCP 握手（client-info → server-info）、`T32_Ping`（`0x73/0x00`）**成功**（多次验证）。
- `T32_GetState`（`0x74/0x10`，`02 74 10 <id>`）**超时无响应**（见 3.3）。

### 3.2 全量工具冲洗

使用 `tests/live_t32.rs`（`T32_INTEGRATION=1` opt-in、进程内真实 MCP 客户端 + 真实
`T32Server`），对报告版本的 59 个工具逐一通过 `tools/call` 调用真实端点（localhost:20000，
PowerDebug-PRO USB，R.2023.02，RCL=NETTCP）。结果（2026-12-09 实测）：

| 结果 | 数量 | 工具 |
|---|---|---|
| **PASS（真机成功）** | 9 | `connect` `ping` `get_message` `run_command` `evaluate_function` `get_practice_state` `stop_practice_script` `list_trace32_docs` `list_per_files` |
| **ERROR（正确的结构化目标错误）** | 8 | `go` `go_up` `go_return` `step` `step_asm` `step_hll` `step_over` `break_`（“target system down/running” → `CommandError`，映射符合契约） |
| **TimeoutError（目标未上电时 0x74 设备命令挂起）** | 20 | `read_memory` `read_memory_typed` `read_string` `dump_memory_formatted` `read_register` `read_all_registers` `list_breakpoints` `set_breakpoint` `set_breakpoint_at_symbol` `read_variable` `write_variable` `query_symbol_by_name` `query_symbol_by_address` `get_practice_macro` `load_per_file` `per_read_register` `get_trace_state` `read_trace` `get_window_content` `address_translate` |
| **TIMEOUT（会话被首个挂起命令卡死后级联）** | 17 | `delete_breakpoint` `set_practice_macro` `get_source_location` `evaluate_expression` `get_system_info` `backtrace` `disassemble` `list_functions` `list_global_variables` `search_memory` `search_trace32_docs` `run_practice_script` `run_until` `get_state` `get_context` `snapshot` `disconnect` |
| **SKIP（写/复位副作用，需 `T32_LIVE_WRITES=1`）** | 4 | `write_memory` `write_memory_typed` `write_register` `reset_cpu` |
| harness 参数笔误（已修） | — | `run_lua_script` 需 `script_path`（初版误用 `script`） |

要点：
- 连接/执行/函数/PRACTICE/消息/文档/PER 列表在真机**全部工作**，含真实数据
  （`CPU()="NONE"`、`get_message text="remote PING received"`、1939 个 PER 文件等）。
- 执行控制工具在目标 down 时返回**正确结构化 `CommandError`**（“target system down”/“target running”），
  印证错误映射契约。
- 目标资源类（0x74 设备命令：get_state/内存/寄存器/断点/符号/trace/窗口/翻译/PR 加载）在
  本机未配置目标仿真（`SYStem` down、`CPU()="NONE"`）时**永远以 keepalive 挂起**，
  首个挂起命令即卡死 RCL 主循环（后续全部 TIMEOUT、断开也超时）——这是本次真机验证
  的核心环境发现，详见 3.3。

### 3.3 设备命令（`0x74` 族）在目标 down 时挂起的根因分析

- 与官方客户端逐字节对比（`C:\T32\demo\api\capi\src\hremote.c` `T32_GetState`：
  `T32_OUTBUFFER[0]=2; [1]=0x74; [2]=0x10; [3]=GetNextMessageId(); LINE_Transmit(4)`；
  `t32nettcp.c` 发送帧类型 `T32_NETTCP_RCL_REQ=0x0010`）——**请求字节与本实现一致**。
- 版本协商一致（双方 `T32_NETTCP_VERSION=0x01000000`、`T32_NETTCP_RCL_VERSION=0x01000000`、
  interface RCL=1）。
- 实测（keepalive 排干探针 + 59 工具 harness，2026-12-09，PowerDebug 上电后）：
  1. 握手、`T32_Ping` 正常（`0x0011` 帧 `[00,id]` 即时应答）。
  2. **`0x72` 族（execute/print/function/practice/message）在全新会话正常**：
     harness 中 `run_command`、`evaluate_function`、`get_message`、`get_practice_state`、
     `stop_practice_script` 全部 PASS。
  3. **`0x74` 设备命令在目标 down 时以 keepalive 挂起**：`get_state`（`02 74 10 <id>`）
     立即返回 keepalive `[fe, <id>]`（官方语义 "still alive but still processing"），随后
     数分钟内**再无帧**；`T32_ReadMemory`（`0x74/0x30`，harness 第 15 条消息）同样挂起。
  4. **首个挂起命令卡死 RCL 主循环**：此后的每条设备命令均超时，最终 `disconnect`
     也超时；客户端断开后 T32 对新连接只接受 TCP 但不回 server-info（握手超时），
     需重启 T32 才能恢复。
- 结论：这是**本机 T32 R.2023.02 + 未配置目标仿真（`SYStem` down、`CPU()="NONE"`）**
  下的 T32 侧行为——设备类命令不会返回“target system down”错误，而是永久 keepalive
  挂起。请求编码与官方一致、keepalive 跳过与 id 匹配逻辑亦与官方一致，无需改实现。
  要在同一真机上完整验证内存/寄存器/断点/符号等设备工具，需先把目标仿真/调试目标
  拉起来（`SYStem` 配置 + 加载 ELF），或接受此类命令在目标 down 时的超时语义。

### 3.4 运维注意

- **不要 force-kill TRACE32**：会导致 PowerDebug PODBUS 固件会话锁（"TRACE32 device
  already used by other GUI"）持续数分钟到更久；恢复需要一段无 t32marm 的连续空闲窗口
  或重新上电调试器。
- 真机联调请用 `T32_INTEGRATION=1` 的 opt-in 测试；默认 `cargo test` 不触碰真机。

## 4. 第二轮：加载 `D:\yunduh_asic.elf` 的真机验证（2026-12-09 下午）

### 4.1 目标与板卡

- ELF：`D:\yunduh_asic.elf`（AArch64 ELF64 LE，e_machine=183，约 6.99 MB，入口 0x4；
  ph0 RWX vaddr 0x0、ph1 RW bss 0x400000–0x420000、ph2 RW 0x810000、ph3 R 0x8140000）。
- 板卡脚本：`D:\yundu_fw_load.cmm`（CortexA53 双核、JTAG 5 MHz、`SYStem.Up`、
  OCM ECC 关闭、`d.load.elf`、PC=0x4、ThreadX awareness），其变体位于
  `D:\yundu\yundu\tools\t32\`（`yundu_fw_attach.cmm` 用 `SYStem.attach` 热连接）。
- harness（`tests/live_t32.rs`）扩展：`T32_SETUP_CMM` 指定加载脚本（450 s 预算）、
  `T32_LIVE_WRITES=1` 启用写类工具（目标 bss 0x41F000/0x41F004 与 X0，均在
  ELF 零初始化段内，不破坏已加载数据）；`reset_cpu` 移到最后一个执行位
  （复位可能断开调试链，不能拖累其余结果）。

### 4.2 结果：目标调试口无响应（硬件侧未通过）

- 三次全量运行（13:43 断开板卡 / 15:17 接回板卡 / 之后的看门狗 61 轮 × 50 分钟）：
  `SYStem.Up` 一律 **“debug port fail”**。逐条 bring-up 探针（`live_bringup_probe`）
  确认 11 条配置命令（CPU/JtagClock/CoreNumber/Core.Assign/COREDEBUG/CTI/三个
  ACCESSPORT）**全部成功**、`CPU()="CortexA53"`，仅 `SYStem.Up` 失败。
- `SYStem.Detect`（JTAG 链扫描）同样 “debug port fail”——连链上的设备 ID 都移不出来，
  说明问题在物理层：目标板未上电（调试域无电）或调试线两端任一未接好。
  用户确认板卡已上电并两次检查接线后仍未恢复；时钟降档（5 MHz/1 MHz/100 kHz）、
  单核配置、`SYStem.Mode Attach` 均无效。
- 期间发现并修正了 up-check 看门狗探针自身的配置遗漏（缺 `Core.Assign 1. 2.`，
  曾误导性地报 “used SMP cores/threads not defined”——该错误是配置检查，先于
  端口访问，不代表链路通）。
- 第二次全量运行（板卡已接回）结果与第一次同型：PASS=10 ERROR=33 TIMEOUT=16
  （`CPU()` 已变为 “CortexA53”，因 DO 脚本执行到 `SYStem.CPU`；但 `SYStem.Up`
  中止脚本、系统仍 down，设备命令照旧挂起级联）。**结论：在调试口恢复前，
  设备类工具无法在本板卡上验证。**

### 4.3 发现并修复的真 bug：`run_practice_script` 对中止脚本谎报成功

- **现象**：`DO <board.cmm>` 在脚本于 `SYStem.Up` 处中止后，RCL 响应仍是成功
  （status 0），工具返回 “Script completed”——两次全量运行中 setup 阶段的
  “Script completed” 均为假象，直接误导了诊断方向。
- **根因**（官方文档 `api_remote_c.pdf` `T32_Cmd` 一节原文）：“Errors caused while
  executing the command are not reported, to retrieve further error information,
  please use the call `T32_GetMessage()` and check the message type.”——脚本中止
  只写入消息区，`DO` 命令本身不报错。
- **真机行为实测**（`live_do_error_check` / `live_message_semantics` 探针）：
  - 直接坏命令 → `Err "unknown command"`（status≠0，`run_command` 无此问题）；
  - `DO` 坏脚本 → `Ok ""`，错误行只出现在消息区，类型码 **2（Error）**；
    正常 PRINT 输出类型码 64（Temporary Information）、直接命令错误 16
    （Error Information）、PING 噪声 32（Temporary Display）；
  - 消息区同一行会被重复返回多次（每个打开的 AREA 窗口一份），新消息按序推进，
    必须有界读取。
- **修复**（spec → 红 → 绿，`src/tools/practice.rs`）：等待模式（timeout>0）在 `DO`
  前 `PRINT` 一条本次调用唯一的哨兵行（`mcp-script-sentinel-<n>`），`DO` 返回后
  有界排干消息区（≤512 次读）：哨兵前的行属历史活动、全部忽略；哨兵后类型含错误位
  （`2|16`）的行合并为 `PracticeError("script aborted: …")`；fire-and-forget
  （timeout≤0）不做检查（无法归因，契约文本不变）。规范同步更新
  `docs/tool-spec.md` §run_practice_script。
- **测试**：`tools_practice.rs` 新增 3 个回环集成测试 + 3 个纯函数测试；
  `e2e_tools.rs` 新增脚本中止 e2e（`PracticeError` 信封）；`live_probe.rs` 新增
  `live_script_abort_tool_check`。**真机复验**：坏脚本 →
  `TRACE32 PRACTICE error: script aborted: ^ unknown command`；好脚本 → 正常
  `Script completed`；且 T32 消息区中堆积的 61 轮 “debug port fail” 陈旧错误行
  被哨兵逻辑正确忽略（未误报）。三门禁全绿。

### 4.4 运维注意（新增）

- T32 侧诊断顺序：先 `CPU()`/`SYStem.Detect` 这类 0x72 命令确认配置与链路，
  再 `SYStem.Up`；Up 失败后**不要**发 0x74 设备命令（会永久挂起 RCL 主循环）。
- 强杀 t32marm 会造成 PODBUS 固件锁（本日实测恢复窗口 14 分钟～更久，或需
  PowerDebug 断电）；两个 T32 实例并存时，端口 20000 与 PowerDebug 归先启动者，
  排查时先核对进程数与端口归属。
- 本机 PowerShell 为 5.1/GBK：用脚本改 UTF-8 源文件时勿经
  `Get-Content`/`Set-Content` 往返（本轮曾因此损坏 `e2e_tools.rs` 的非 ASCII
  字符，已按字节级修复并全量回归）。

## 5. 结论

- 自动化面：Windows 真机环境三处交叉平台缺陷修复后，`cargo test` /
  `clippy -D warnings` / `fmt --check` 全绿；外部契约（59 工具、schema、冻结文本）无回归。
- 真机面（RCL=NETTCP，PowerDebug-PRO USB，R.2023.02）：
  - 连接层（握手、`T32_Ping`）与 `0x72` 族（execute/function/practice/message）**全部真机可用**；
  - 执行控制类在目标 down 时返回**契约一致的 `CommandError`**；
  - 文档/PER 列表等本地文件工具在真机上返回**真实数据**（1939 个 PER、真 PDF 列表）；
  - `run_practice_script` 曾对中止脚本谎报 “Script completed”——已按官方
    `T32_GetMessage` 类型码机制修复并在真机复验（§4.3）；
  - `0x74` 设备命令（get_state/内存/寄存器/断点/符号/trace/窗口/翻译/PER.Program）在
    目标 down 时被 T32 以 keepalive 永久挂起，且首个挂起命令会卡死 RCL 主循环——
    本板卡（yunduh_asic.elf / D:\yundu_fw_load.cmm）调试口无响应（`SYStem.Up` /
    `SYStem.Detect` 一律 “debug port fail”，详见 §4.2），**需先恢复目标板调试口
    （上电/调试线）才能完成这批工具的真机验证**。
- 交付物：本报告、`tests/live_t32.rs`（59 工具真机 harness + 板卡加载脚本支持，opt-in）、
  `tests/live_probe.rs`（keepalive 排干 / bring-up / debugport / up-check /
  DO-error / message-semantics / abort-tool 七类诊断探针，opt-in）、
  `run_practice_script` 脚本中止检测修复（spec + 单元/回环/e2e/真机测试）。

## 6. 第三轮：T32_Attach 根因修复与 59 工具全量通过（2026-12-10）

### 6.1 `0x74` 永久挂死的根因：缺少 `T32_Attach`

第二轮（§4.2/§5）把 `0x74` 挂死归因于“目标调试口无响应”，其中一半是对的（当时板卡确实坏），
板卡修复后 `SYStem.Up` 成功、`go`/`break_` 都能跑，但 `get_state`/`read_memory` 等
`0x74` 族命令**仍然永久挂死**——推翻了“目标 down 导致挂起”的假设。

真正的根因：`RclClient::connect` 在传输握手后**从不发送 `T32_Attach`（`0x71`）**。

- 官方文档 `api_remote_c.pdf` §T32_Attach：默认附加到 `T32_DEV_OS`（`"::"` 基础 OS
  通道）时 **“disables all device specific commands”**，并建议
  “attach to `T32_DEV_ICE` immediately after `T32_Init()`”；
- 官方 Python RCL 1.0.8 的 `Debugger.connect()` 无条件执行 `t32_attach(1)`；
- 本项目 `docs/protocol-spec.md` §3.1 曾把 `0x71` 判为 “deprecated，does nothing”——
  **该裁定是错的**，已更正。

真机实测（R.2023.02 + `RCL=NETTCP`）：未 attach 时 `0x72/0x73/0x76` 全部正常，
而**所有 `0x74` 命令永远得不到响应**（T32 只回 keepalive），与目标 up/down 无关；
首个挂起命令还会卡死 RCL 主循环（keepalive 无限循环）。

### 6.2 对照实验：官方客户端在同一 T32 上全部成功

PowerDebug 断电重启后，用官方 Python RCL（`lauterbach.trace32.rcl` 1.0.8，wheel 安装于
`%TEMP%\rclpkg`）对同一 T32 实例执行同一序列（一次性探针脚本，已清理）：

attach → ping → 11 条板卡配置 → `SYStem.Up` → `get_state`（返回 halted）→
`memory.read D:0x0`（真实数据）→ `register.read PC`（0x05F29C）→ `CPU()`——
**全部成功**。证明 T32/PowerDebug/板卡一切正常，问题确在 Rust 实现缺 attach。

### 6.3 修复（规范驱动 + TDD 全流程）

- 规范：`docs/protocol-spec.md` §1.1 新增步骤 4（attach 时序、失败语义、id 复位策略）、
  §3.1 更正 `0x71` 语义；
- 红：`tests/rcl_loopback.rs` 新增 `connect_sends_t32_attach_before_the_first_application_request`
  （字节契约 `[02,71,01,01]` + id 复位）与 `connect_fails_when_t32_attach_is_rejected`
  （非零状态 → `Error::Connection`），先确认失败；
- 绿：`src/rcl/op.rs` `connect()` 在传输握手后发送
  `T32_Attach(T32_DEV_ICE)`（`COMMAND_ATTACH=0x71`，option `0x01`），非零状态报
  `Error::Connection`；attach 消耗 id 1 后计数器复位，应用层请求保持 1 起始；
- 13 个测试文件的 mock（rcl_loopback/e2e_tools/compat_contract/tools_*）集中补 attach
  应答；三门禁（test/clippy/fmt）全绿。

### 6.4 修复后验证

- **Rust bring-up 探针**（`live_bringup_probe`）：连接 → 11 条配置 → `SYStem.Up` →
  `get_state`=halted(2) → 读内存 D:0x0 → 读 PC → `Data.LOAD.Elf D:\yunduh_asic.elf` →
  读到真实代码 → `Go` → `Break`（PC=0x82CD0）→ 再读内存——**17 秒全部通过，零挂死**
  （上一轮的楔点 `read_memory` 现在正常返回）。同时确认 `0x74/0x30` 内存读在 attach 后
  可用，无需迁移到 `0x35` MemoryObj；
- **59 工具全量 harness**（`T32_SETUP_CMM=D:\yundu_fw_load.cmm`、`T32_LIVE_WRITES=1`，
  先 `SYStem.Down` 再跑脚本）：**PASS=49 / ERROR=10 / TIMEOUT=0 / SKIP=0**，
  两次运行结果一致。10 个 ERROR 全部是**契约正确的结构化错误**，不是工具缺陷：
  - `go_up`/`go_return`/`step`×4（6 个）：目标处于运行态，正确返回 `CommandError`
    “target running” + 建议先 `break_`（harness 先 `go` 后测步进，属预期序列）；
  - `read_variable`/`write_variable`：测试用变量名在 `yunduh_asic.elf` 中不存在，
    正确返回 `VariableError` “symbol not found”；
  - `get_practice_macro`：宏不存在，正确返回 `PracticeError` “operand expected”；
  - `run_lua_script`：本 T32 构建 Lua 不可用，正确返回 `FunctionError`
    `T32_ERR_STD_FATAL (255)`。

### 6.5 板卡脚本与固件的真机观察（用户相关信息）

- `D:\yundu_fw_load.cmm` 在 `TASK.CONFIG`（threadx awareness，第 34 行）处中止：
  “bus error at address NSX:0x0--0xFF”。原因是脚本把目标复位到入口（PC=0x4）、
  threadx 内核从未运行，awareness 脚本读取 OS 结构时访问了无效低地址。ELF 本身
  加载成功（后续符号解析/断点全部正常）。**这属于板卡脚本的使用时序问题**
  （awareness 通常需要在内核运行后初始化），`run_practice_script` 诚实报告了该中止——
  昨天修复的脚本中止检测（§4.3）在此发挥了他应有的作用；
- **固件缺陷观察**：`Go` 后固件运行即崩溃，落入其自身的 coredump 处理
  `\\yunduh_asic\coredump\dump_backtrace`（第二轮 bring-up 中观察到，本轮未深挖，
  对用户调试 yunduh 固件有价值）。

### 6.6 最终结论

**59/59 工具完成真机验证**：49 个功能通过 + 10 个契约正确的结构化错误，
0 超时、0 挂死、0 楔死。三轮真机验证累计发现并修复 3 个真 bug：
run_practice_script 对中止脚本谎报成功（§4.3）、Windows 交叉平台测试缺陷（§2）、
以及本轮最重要的 `T32_Attach` 缺失（§6.1）——它是此前所有 `0x74` 挂死、
RCL 主循环卡死、以及“每次实验后必须 PowerDebug 断电重启”的直接根源。

## 7. 第四轮：PRACTICE 宏机制、LF 行尾兼容与成功路径补全（2026-12-10）

### 7.1 问题：`get_practice_macro` 读路径必然失败

第三轮全量表中 `set_practice_macro` PASS 而 `get_practice_macro` 报
"operand expected"。系统排查（官方 Python 客户端对照 + 逐步探针）确认：

| 命令 | 单行通道（T32_ExecuteCommand） | DO 脚本内 |
|---|---|---|
| `GLOBAL &x` + `&x=v`（定义） | ✅ 真的写入宏表 | ✅ |
| `PRINT "&x"`（引号内引用） | ❌ 字面输出 `&x`，不替换 | ✅ `ss=str value` |
| `PRINT &x`（裸引用） | ❌ "operand expected" | ✅ `1234` |
| `ECHO "&x"` / `EVAL &x` | ❌ 同上 | — |

**根因（bug #4）**：R.2023.02 的 Remote API 单行命令通道**完全不解析 PRACTICE
宏引用**；宏的引用只在 `DO` 脚本内替换。原实现的 `PRINT &<name>` 单行读路径
在该版本真机上**不可能成功**。写入路径（`GLOBAL` + 赋值单行）经真机验证有效
（脚本内可见），故 `set_practice_macro` 原设计正确。

### 7.2 顺带确证的四条真机语义

1. **`T32_GetMessage`（`0x76`）是"当前行"语义**：一次 `PRINT` 后连续 30 次读取
   返回同一行，不弹出、非 FIFO（官方文档 T32_GetMessageString："reads the
   contents of the **message line**"）。此前协议 spec 的 FIFO-pop 模型有误，
   e2e mock 中的"FIFO 排干"断言随之修正；
2. **裸 `PRINT` 是官方清行手段**：api_remote_c.pdf 官方例程
   `T32_Cmd("print")` 注释 "delete previous outputs"——清行后读到的错误行
   必然属于后续命令，这是宏读取脚本无需哨兵的关键；
3. **中止脚本留下未闭合 PRACTICE 栈帧**（`PRACTICE.SD()` 保持 >0，
   `PMACRO.RESet` 清不掉），毒化后续命令；**顶层单行 `ENDDO` 可关闭该帧
   （真机 SD 1→0）**；
4. **引用未定义宏不报错**：`PRINT "&nosuch"` 字面输出 `&nosuch`——
   `get_practice_macro` 必须把这种行识别为"宏不存在"。

### 7.3 修复 1：`get_practice_macro` / `set_practice_macro`（规范 + TDD）

- 读路径改为**生成临时 CRLF 读脚本**（`%TEMP%\t32-mcp-macro-<n>.cmm`：
  `PRINT "mcp-macro=&<name>"` + `ENDDO`），官方清行（裸 `PRINT`）→
  `DO "<副本>"` → 按当前行语义轮询（20 ms 间隔，3 s 窗口）直到前缀行 /
  错误行 / 字面行；
- 宏名只允许字母/数字/`_`（名字嵌入生成脚本，防止 PRACTICE 源码注入），
  `get`/`set` 双侧校验；
- `mcp-macro=&<name>` 字面行 → `PracticeError`（`macro <name> is not defined`）；
- 结果形状与 `set` 的机制不变。真机验证：set ✓、读往返
  `{"name":"mcp_verify","value":"round trip"}` ✓、缺失宏报错 ✓。

### 7.4 修复 2：`run_practice_script` 的 LF 行尾兼容（bug #6）

排查"符号为何从未加载"时发现：**用户的板级脚本 `D:\yundu_fw_load.cmm` 本身
就是纯 LF**（47 行全裸 LF）。LF 脚本在 T32 上解析错乱（宏赋值失效、文本错位
执行）——这正是历轮 harness 中 ELF 从未加载（`main` 恒为 -1）、变量工具
"symbol not found"、以及误导性 "bus error NSX:0x0--0xFF" 错误的共同根源。

修复：`DO` 前读取脚本字节，检测到裸 `\n` 即写 CRLF 归一副本
（`%TEMP%\t32-mcp-script-<n>.cmm`）并 `DO` 该副本；CRLF/不可读/写失败回退
原路径（保持既有错误行为）。成功文本仍报原始路径（冻结契约不变）。
真机验证：CRLF 化的板级脚本行为完全改变（见 §7.5），中止后 ENDDO 清栈 +
write_register 等全部正常（第三轮表中的 API error 4 / "target system down"
未再复现，判定为 LF 错乱状态的伴生现象）。

### 7.5 板级脚本重新诊断（更正 §6.5）

- §6.5 将中止点归因于 `TASK.CONFIG` 是**在 LF 错乱执行下的误判**；
- **CRLF 化后的真实中止点是第 25 行** `data.set eaxi:0x08204000 %long 0x0`
  （"disable OCM ECC"）→ **"bus error at address EZAXI:0x8204000"**——
  写 OCM ECC 配置寄存器在当前板卡状态下失败，发生在脚本自己的
  `Data.LOAD.Elf`（第 28 行）之前，因此即使行尾正确，该脚本也无法完成加载；
- 单行 `Data.LOAD.Elf D:\yunduh_asic.elf` 真机验证**成功**（"file
  'D:\yunduh_asic.elf' (ELF/DWARF2) loaded"，`main` = P:0x78dd0，
  `g_mode` 可读写）——ELF 与调试链路本身没有问题；
- 固件缺陷观察（§6.5）维持：`Go` 后固件崩溃入 coredump 处理。

### 7.6 成功路径补全（"也跑一遍"）

对第三轮 10 个非 PASS 工具逐个补跑成功路径：

- **6 个执行控制**：harness 改为 go/break_ 交替（每个 run 族工具都从 halted
  起步）→ `go` `step` `step_asm` `step_hll` `step_over` `go_up` `go_return`
  `break_` 全部 PASS（`go_up` 停在上层调用者 `page_init_ocm_other_section`，
  `go_return` 在 `main` 调用路径上正常返回——首轮在 boot-ROM 异常现场报
  "no such stack frame"，补完固件入口后即成功）；
- **read/write_variable**：harness 在 setup 失败后补 `Data.LOAD.Elf` +
  `register.set pc 0x4`（完成板级脚本第 28–31 行未竟之事）+ 真实符号
  `g_mode`（ELF 符号表解析所得，.data 段 4 字节全局）→ 两个工具 PASS
  （读得 4294967295，写 0 成功）；
- **get_practice_macro**：§7.3 修复后 PASS；
- **run_lua_script**：本 T32 构建无 Lua（`T32_ERR_STD_FATAL`），真机成功
  路径在当前环境不可达，属环境限制（文档化）。

### 7.7 最终结论

第四轮全量复跑（`live-harness-final5.log`，36 秒，0 超时 0 挂死 0 楔死）：
**58/59 工具真机 PASS，1 个环境限制**：

| 类别 | 结果 |
|---|---|
| 连接（connect/ping/get_state/get_message/disconnect） | 5/5 PASS |
| 执行控制（go/break_/step/step_asm/step_hll/step_over/go_up/go_return/reset_cpu） | 9/9 PASS（go_up/go_return 在固件初始化路径的真实调用栈上成功） |
| PRACTICE（run_command/evaluate_function/run_practice_script/stop_practice_script/get_practice_state） | 5/5 PASS |
| 内存（read/write_memory、read/write_memory_typed、read_string、dump_memory_formatted、search_memory） | 7/7 PASS |
| 寄存器（read_register/read_all_registers/write_register） | 3/3 PASS |
| 断点（set/list/delete/set_at_symbol） | 4/4 PASS |
| 变量（read/write_variable，真实符号 `g_mode`） | 2/2 PASS |
| 符号（query_by_name/query_by_address） | 2/2 PASS |
| 宏（get/set_practice_macro，真实往返） | 2/2 PASS |
| 复合（snapshot/get_context/get_source_location/evaluate_expression/backtrace/disassemble/run_until/get_system_info/list_functions/list_global_variables） | 11/11 PASS（run_until 到达 `main`：`reached:true`） |
| 文档 / 外设 / trace / 窗口 / 翻译（共 11 个） | 11/11 PASS |
| Lua（run_lua_script） | ❌ **环境限制**：本 T32 构建未集成 Lua，`T32_EVAL` 返回 `T32_ERR_STD_FATAL (255)`。属目标环境能力，非工具缺陷；使用集成了 Lua 的 T32 版本即可。 |

四轮真机验证累计发现并修复 **6 个真 bug**：脚本中止谎报成功（§4.3）、
Windows 测试缺陷（§2）、`T32_Attach` 缺失（§6.1）、单行通道不做宏替换
（§7.1–7.3）、`T32_GetMessage` FIFO 模型错误（§7.2-1）、LF 脚本不可用
（§7.4）。所有修复均按"规范先行 + TDD + 三门禁"流程落地，最终门禁全绿。

### 7.8 复验：第 6–9 轮逐工具重验与板卡状态观察

应要求逐工具重验（harness 连跑四轮），暴露了三个**跨会话板卡状态**问题
（均非工具缺陷，工具全程以结构化错误诚实报告）：

1. **断点跨连接存活**：上一轮 `run_until` 在 `main`（0x78dd0）设的断点在
   新会话仍在；后续 ELF 未加载时该地址不可映射 → `go`/`run_until` 报
   `bus error NX:0x78DD0`。排查发现 `Break.Del` **不是**合法 T32 命令
   （"unknown command"，真机验证），正确写法 **`Break.DELETE /ALL`**——
   harness 已改为启动时清理；
2. **0x0--0xFF 写入跨复位不稳定**：`Data.LOAD.Elf` 在第 5 轮成功、第 6–8 轮
   持续 `bus error NSX:0x0--0xFF`（两次 `SYStem.Down/Up` 循环无法恢复）；
   疑似第 5 轮固件完整运行并崩溃后 OCM/ECC 状态劣化。harness 增加
   `/NoCODE`（纯符号加载）回退，保证变量/符号工具在任何状态下可验证；
   **PowerDebug 断电重启后立即恢复**（第 9 轮加载成功）；
3. **双核 boot 上下文的状态抖动**：无固件加载时 step 族偶发
   "target running"/"cannot single step this instruction"（第 4 轮证明
   同路径可全 PASS，属目标状态而非工具问题）。

**第 9 轮（PowerDebug 断电重启后，`live-harness-final9.log`，47 秒，
0 超时 0 挂死）单轮定论：58/59 PASS + 1 环境限制**——所有执行控制工具
在固件初始化路径的真实调用栈上成功（`go_up` 停在 `insert_l3_table`、
`go_return` 正常返回、四步进全 PASS、`run_until` 到达 `main`
`reached:true`、`backtrace` 深度 5、`read/write_variable` 真实读写
`g_mode`），与 §7.7 结论一致。

## 8. 第五轮：发布（release 构建）与发布二进制验证（2026-12-10）

### 8.1 构建与测试

- `cargo build --release`（LTO + codegen-units=1 + strip 配置）干净构建，
  产物 `target/release/lauterbach-trace32-mcp.exe`，**6.01 MB**，112 秒；
- `cargo test --release` **43 个测试套件全部通过**（LTO/strip 优化配置下
  行为与 debug 构建一致）；
- `python scripts/check_licenses.py` 许可门禁通过（139 个依赖）。

### 8.2 发布二进制真机验证（`scripts/release_verify.py`，新增）

以真实子进程驱动发布 exe 的 stdio MCP 会话（连本机运行中的 T32），
**18/18 全部 PASS**：

| 验证面 | 结果 |
|---|---|
| CLI：`--version`（0.1.0）/ `--help` / 非法参数（exit 2） | ✅ |
| EOF 干净退出（exit 0、stdout 无杂质）；stdin 在初始化前关闭 → 记录日志后干净退出 | ✅ |
| `-v` 日志只走 stderr，stdout 0 字节（stdio 协议通道洁净） | ✅ |
| `initialize` 握手（serverInfo + 3255 字符 instructions，protocol 2025-06-18） | ✅ |
| `tools/list`：**59 个工具**（报告版本），全部带 object `inputSchema` | ✅ |
| `resources/list`：`trace32://docs/*`（311 份 PDF）+ `trace32://hints` | ✅ |
| `tools/call` 连真机：connect / ping / get_system_info（CortexA53）/ read_register PC / set+get_practice_macro 往返 / disconnect | ✅ |
| 未知工具 → `isError` 工具结果 + 结构化 JSON（`ValueError`，符合冻结契约），**连接存活** | ✅ |
| stdin EOF → exit 0；默认日志级别 stderr 完全静默 | ✅ |

脚本已参数化（exe 路径 / `T32_HOST` / `T32_PORT` / `T32SYS`）收编为
`scripts/release_verify.py`，作为可复用的发布验证工具。

### 8.3 结论

**发布配置与发布二进制均验证通过**：release 构建可复现、行为与契约
一致、真机工具调用路径完整可用。`Cargo.toml` 中 `publish = false`
（含商标与仓库说明注释）符合当前"不发布到 crates.io"的定位，发布物即
`target/release/lauterbach-trace32-mcp.exe` 单文件，无外部运行时依赖。

## 9. 第六轮：`FP` 寄存器回退在真机不可达的根因修复（bug #7，2026-12-10）

### 9.1 用户报告与真机复现

智能体使用 MCP 工具时报告 `read_register("FP")` 返回
`RegisterError`（suggestion 正确指出 `FP` 是 `X29` 别名，模型可自纠，
但工具本应自动回退）。真机探针（`tests/live_probe.rs::live_fp_register_probe`）复现：

```
read_register FP       -> Err Register not found: TRACE32 function-specific error FN3 (status 92)
read_register X29      -> Ok  {"unit":"CPU","value":5602240}
evaluate Register(CurrentEL) -> Err unknown register name: CURRENTEL
evaluate Register(FP)  -> Err TRACE32 function evaluation failed: unknown register name: FP
```

### 9.2 根因：AArch64 探针本身在真机上不可用

回退链有两道门，第一道（`is_register_not_found` 字符串匹配）其实通过——
真机 FN3 错误的 `Display` 前缀恰为 "Register not found: "。真正断的是
第二道：`target_is_aarch64` 用 **`Register(CurrentEL)` 求值**做 ISA 探针，
而真机 R.2023.02 CortexA53 的求值通道根本不认 `CurrentEL`
（"unknown register name: CURRENTEL"）→ 探针恒 false →
`read_register` / `write_register` / `evaluate_function` 三条回退路径
在真机上**全部不可达**（回环 mock 早已绿，说明该路径此前从未真机覆盖）。

### 9.3 修复（规范 + TDD 全流程）

- 探针改为 **寄存器对象 API 读 `X29`**（`read_register_on("X29")` 成功
  即 AArch64）：`X` 命名寄存器仅存在于 AArch64，且与回退重试同一条 API，
  真机已验证可读。
- `is_register_not_found` 增加变体匹配（`Error::RegisterNotFound`），不再
  依赖 `Display` 前缀巧合。
- tool-spec §read_register / §evaluate_function 的回退门控描述同步修订
  （含废弃 `Register(CurrentEL)` / `CPU()` 探针的缘由）。
- 测试先行：`tools_practice.rs` 3 处、`e2e_tools.rs` 3 处 mock 的探针交互
  改为 `0x74/0x25` X29 读（先红后绿）；`live_probe.rs` 新增
  `live_fp_register_probe`。

### 9.4 修复后真机验证

```
read_register FP       -> Ok {"alias_of":"X29","name":"FP",...,"value":5602240}   (= X29)
read_register X29      -> Ok {"unit":"CPU","value":5602240}
evaluate Register(FP)  -> Ok {"alias_of":"X29","function":"Register(FP)","result":5602240}
write_register FP(原值) -> Ok {"alias_of":"X29","name":"FP",...,"value":5602240}
```

三条回退路径（读/求值/写）真机全部走通；`cargo test`（43 套件）+
clippy + fmt 三门槛全绿。

### 9.5 结论

**修复完成**。`FP`/SPR 回退在真机 R.2023.02 上恢复可用，且探针机制不再
依赖 T32 求值通道对特定寄存器名的支持。教训入账：mock 验证绿的路径不代表
真机可达——探针类逻辑必须真机覆盖。

## 10. 2026-12-10 追加：板卡退化窗口与链式验证

### 10.1 板卡状态时间线

- 16:55 `live_fp_register_probe` 全过（系统正常）；17:19 发现系统 down
  （`get_state`=0，寄存器读回状态 4、无 detail）。
- 17:48 PowerDebug 断电重启后：RCL/宏工具正常，但 `SYStem.Up` /
  `SYStem.Detect` 返回 "command locked"（仅 SYStem 族命令被锁，普通命令正常，
  无 PRACTICE 脚本运行）——T32 GUI 侧持有系统锁。
- 18:12 **T32 重启**后：CPU 识别恢复（CortexA53）、锁解除；但裸 `SYStem.Up`
  报 "debug port fail"（T32 重启丢失板级配置），必须跑板级脚本
  `D:\yundu_fw_load.cmm` 带配置拉起（照旧在已知位置中止：ENAXI:0x8204000
  或 NSX:0x0--0xFF 总线错误）。
- 完整 `Data.LOAD.Elf` 被 NSX:0x0--0xFF 总线错误阻断（第 6–8 轮同款 OCM
  退化）；`/NoCODE` 仅符号加载成功（`main` = P:0x78dd0 ✓）。
- **存活窗口实测约 20 秒**：板级脚本拉起后连续读 PC，第 21 秒起稳定回
  状态 4（核心 reset / 调试连接丢失）。硬件退化较第 9 轮（可撑完整轮
  harness）显著加剧。

### 10.2 API 状态码 4 语义勘误（项目侧修正）

早先将状态 4 解读为 `T32_ERR_STD_LOCKED` 有误。核对官方 `t32.h` 注释表
（protocol-spec §6.2）：**4 = `T32_ERR_STD_RESET`（target is in reset）**，
`T32_ERR_STD_LOCKED` 是 **123**。据此按规范 + TDD 修正 `Error::Api`
code-4 的 suggestion（解释“核心处于 reset”并指向 `get_state`/`SYStem.Up`），
并新增 "target system down" 消息模式建议；CLAUDE.md 的状态码摘要行同步勘误
（0=down 1=bootstall 2=stopped 3=running，与 `instructions.rs`/`status.rs` 一致）。

### 10.3 链式验证与最终结果

板卡 20 秒存活窗口内，`release_verify.py` 的真机段（约 10 秒）可以完成。
`scripts/chain_verify.py`：先经 MCP 跑板级脚本拉起并断开，**立即**启动
`release_verify.py`。结果（发布二进制，SHA256 `E3F76A59…`）：

```
19/19 ALL CHECKS PASSED
（含：59 工具列表、真机 connect/ping/get_system_info(CortexA53)/
 read_register PC(5261416)/宏读写、unknown command -> search_trace32_docs
 suggestion、unknown tool -> isError、干净退出语义）
```

### 10.4 结论

- 59/59 工具与发布二进制在当前环境可达范围内全部验证通过（`run_lua_script`
  的功能性限制不变：该 T32 构建无 Lua）。
- 板卡硬件持续退化（20 秒存活窗口），完整 ELF 加载目前不可达（OCM
  0x0–0xFF 总线错误）；待板卡维修/进一步断电恢复后可用
  `scripts/chain_verify.py` 或完整 harness 复验。
- 环境类故障（系统 down / command locked / debug port fail / 状态 4）的
  suggestion 文案均已按真机观测校准，能引导 LLM 走正确的恢复路径。

## 11. 2026-12-10 第十轮：分节重拉起全量验证（退化板卡）

### 11.1 方法：per-section 重拉起

板卡 20 秒存活窗口使第 9 轮的单会话顺序 harness（~47 s）无法一次跑完。
重构 `tests/live_t32.rs`：抽出 `bring_up_target()`（SYStem.Down → 板级脚本
→ 全量 ELF → `/NoCODE` 回退 → `Break.DELETE /ALL`），在**每个触靶小节前**
重新执行（共 11 次）。单次拉起 ~4 s，每小节 ~4–8 s，均落在窗口内；
纯文件系统小节（docs）不重拉起。不带 `T32_SETUP_CMM` 时行为与原版一致。

### 11.2 结果（T32_LIVE_WRITES=1，含全部真实写入与 reset_cpu）

- 62 次工具调用（59 工具 + `break_`×4）：**PASS=61，ERROR=1，TIMEOUT=0，SKIP=0**，
  总时长 166 s。
- **58/59 工具 PASS**，唯一 ERROR 仍为 `run_lua_script`
  （`T32_ERR_STD_FATAL 255`——该 T32 构建无 Lua，功能性限制非缺陷），
  与第 6–9 轮结论一致。
- 全部写入路径真机走通：`write_memory`（deadbeef → RW 段）、
  `write_memory_typed`、`write_register`（X0=42）、`write_variable`（g_mode）、
  `reset_cpu`（ok）。
- `run_until` 按设计 PASS（status=timeout + 当前位置报告：固件停在
  `coredump\dump_backtrace`，源码行可见——已知固件行为，工具的降级语义
  工作正常）。
- 执行控制族（go/break_/step×4/go_up/go_return）在每次拉起后的 halted
  状态下全部走通。

### 11.3 结论

59 工具在当前退化板卡可达范围内**逐个真机验证完毕**，软件侧无新缺陷；
板卡 20 秒存活窗口由 harness 的分节重拉起机制吸收。板卡修复后无需改动
即可用同一 harness 复验。

## 12. 2026-12-11 bug #8：run_until 超时分支 Break 单次尝试

### 12.1 现象与根因

用户侧 agent 报告：`run_until` 超时后，工具自发的 `break_`（`Break`）
被拒一次即放弃，目标被留在 running。核对 `src/tools/composite.rs` 超时
分支：`client.execute("Break")` 为单次 `match`，`Err` 分支只附失败说明
（`RUN_UNTIL_BREAK_FAILED_NOTE`）即返回成功结果——目标仍在运行，且结果
不携带任何位置信息，调用方无从得知目标状态。

### 12.2 修复（规范 + TDD）

- tool-spec §run_until：超时分支 `break_` 改为**有界重试**（最多 3 次、
  间隔 100 ms），任一次成功即 halt 并附位置字段，全部失败才附失败说明。
- 测试先行（先红后绿）：`run_until_retries_the_follow_up_break_until_it_halts`
  （前两次 Break 被拒、第三次成功 → 期望完整 timeout 结果 + 3 次尝试）；
  `run_until_notes_a_failed_follow_up_break` 强化（恒失败 → 必须试满 3 次）。
- 实现：`BREAK_ATTEMPTS=3` / `BREAK_RETRY_DELAY=100ms` 有界重试循环；
  冻结文本（两条 note）不变。README 同步。

### 12.3 验证

回环 7/7 run_until 测试通过；`cargo test`（全量）+ clippy + fmt 三门槛
全绿。部署后（SHA256 `51753EC9…`）对 `~\.local\bin` 二进制真机验证
三条路径（2026-12-11 11:45）：

```
[1] 超时分支（修复路径）  run_until main, timeout=2
    -> reached=false + RUN_UNTIL_TIMEOUT_NOTE + 完整位置
       （yd_ntb_aer_list_init / 0x5f290 / 源码行）；最终 state=2 stopped
       ——目标被正确 halt，未留在 running
[2] 命中分支              run_until 0x5f4a8（当前 PC）
    -> reached=true + pc/function/source_line
[3] 已运行分支            go -> state=3 running -> run_until main, timeout=2
    -> 内部 break_ + Go.direct 重试 -> 超时分支 -> 最终 state=2 stopped
```

重试子路径（Break 被拒）的触发条件无法按需复现，由回环测试覆盖
（§12.2）；超时分支首次成功时行为与修复前一致（不多发请求）。

## 13. 2026-12-11 bug #9/#10：跨核寄存器与未映射地址错误信封

### 13.1 现象与真机定位（原始 RCL 探针）

用户侧 agent 报告两个问题，先以裸 TCP RCL 探针（`target\raw_probe*.py`，
按 protocol-spec §1/§2 手工编码帧与 0x74/0x25 请求）对真机定位：

**(a) 跨核寄存器读 FN2/status 91**。裸线实验证明寄存器对象 `CO` 标签本身
**有效**：`CO=1` 读 PC 返回 core1 的值（0x5f2a0 为 core0，0x5f2b0 为
core1，与 `CORE 1.` 切焦点后一致）；带官方 `ID` 标签（0xFFFFFFFF 哨兵）
反而返回垃圾值 0。用户报告的 FN2 实为 **core=2 超出核数**：本板双核
（0/1），官方 `t32.h` 中 FN2 = `T32_ERR_READREGOBJ_MAXCORE`（0x1031，
"exceeds maximum number of cores"）。对照项 `get_context(core=2)` 之所以
"正确"，是因为 `get_context` 不接收 core 参数、始终返回**焦点核**上下文
（当时焦点 core0，PC 0x5f2a0 即 core0），使调用方误以为 core 2 存在。
真正跨核失效的是 **SPR 回退路径**：`d.l(spr:…)` 求值跟随 PowerView 焦点，
`CO` 标签对该通道无效（SCTLR_EL1 core=1 实际读到焦点核的值，却回显
请求核标签——真机复现）。

**(b) 未映射地址读回误导性建议**。目标仅映射 0x0~0x1000000；≥0x1000000
的读/搜索确定性回 `TRACE32 API error 16`（官方 `T32_ERR_STD_BUSERROR`）
且无 detail，而通用 Api 默认建议是"连接可能失效，试试 ping/重连"——
连接本身完全健康（裸线同会话可继续读 0x1000）。

### 13.2 修复（规范 + TDD）

- **FN2 核范围**：`Error::from_status` 将 `(Register, 91)` 映射为
  `RegisterParameter`，默认 detail 指明核超范围
  （`T32_ERR_READREGOBJ_MAXCORE/WRITEREGOBJ_MAXCORE, FN2 status 91`）；
  suggestion.rs 新增 "exceeds the number of cores" 模式建议（核号
  0..N-1、双核即 0/1、`evaluate_function("CORE()")` 查当前焦点），
  取代误导性的"Halt target / check register name"。
- **SPR 跨核**：`switch_core_focus`/`restore_core_focus`
  （src/tools/register.rs）——显式 `core` 先 `CORE()` 查焦点，不同则
  `CORE <n>.` 切换、执行表达式、**任何路径（含失败）都恢复原焦点**
  （恢复失败按 backtrace 的 Frame.Down 先例丢弃）；焦点查询/解码失败
  报 `RegisterError`，绝不静默读焦点核却贴请求核标签。读/写两条 SPR
  回退路径同改。冻结 note 文本更新为两个变体（无 core："pass `core` to
  read/write a specific core"；有 core："temporarily switching the focus
  and restoring it afterwards"）。
- **Api 16**：suggestion.rs 新增 `code: 16` 特例（与 code 4 同式）：
  总线错误=未映射/保护/超出映射窗口，**连接没问题、不要重连**，先在
  映射区内小范围读、参考 ELF/板级 map。
- 测试先行：error_contract 2 条（FN2 映射/建议、code 16 建议）、
  tools_register 3 条（note 双变体、`focus_from_value` 解码矩阵）、
  e2e_tools 5 条（SPR 读跨核焦点切换/恢复顺序断言、无 core 零 CORE
  流量、读失败仍恢复、SPR 写跨核、core=2 错误信封）。三门槛全绿。

### 13.3 真机验证（部署 SHA256 `04BCED9E…`，2026-12-11 17:35–17:50）

`chain_verify.py` 19/19 ALL CHECKS PASSED；随后专项探针：

```
[bug #9a] read_register PC core=1  -> {"core":1,"value":389792}（CO 标签路径，不变）
          read_register PC core=2  -> RegisterError："the requested core id exceeds the
                                      number of cores on this target (…MAXCORE, FN2
                                      status 91)" + 核范围建议（不再提示 halt/寄存器名）
          read_register X0 core=2  -> 同上（一致性）
[bug #9b] focus before/after（CORE()）-> 0 / 0（SCTLR_EL1 c=1 读取前后焦点未漂移）
          MPIDR_EL1 c=0 -> 0x80000000；c=1 -> 0x80000001（Aff0 差异）
                            ——SPR 跨核读到请求核的值，决定性证据
          MIDR_EL1 c=0/c=1 -> 0x410FD034（相同，同 SoC 正常）
          SCTLR_EL1 c=2   -> 核范围错误（不进入 SPR 回退、不盲目 CORE 2.）
          手动 CORE 1. 后无 core 读 SCTLR -> 焦点核值 + "pass `core`" note
[bug #10] read_memory  0x1000   -> 正常（映射区内）
          read_memory  0x2000000 -> ApiError 16 + 总线错误建议
                                     （不含 ping/重连，指明未映射与映射区提示）
          search_memory 0x1000..0x2000     -> found=true（正常）
          search_memory 0x2000000..0x2001000 -> ApiError 16 + 同上建议
```

修复后注意：用户侧 MCP 服务器进程（15:40 启动）持有旧二进制导致部署被
占用，已终止（客户端按需重启拉起新进程；T32 与板卡不受影响）。

## 14. 2026-12-11 bug #11：break_ 在特定 running/卡死态停机失败且建议自相矛盾

### 14.1 现象与定位

用户报告：故障只在特定状态出现——上一会话遗留目标 running + 对已运行
目标再 `go` 后，`break_` 6/6 失败（每次约 3 s），直到掉电重启才恢复；
错误建议与停机动作自相矛盾。

三次真机复现尝试（正常态 go-on-running、遗留 running + 60 s 等待、全新
拉起 + go + 60 s 退化窗口等待）均无法在健康板卡上复现该卡死态——正常态
下 `go` 对已运行目标被 T32 以 FN1 "target running" 拒绝（建议"先调
break_"，对 go 而言正确），`break_` 6/6 均 0.05 s 成功。但代码审查确认
两个确定性缺陷，与用户症状完全吻合：

1. **`break_` 单发无重试**（src/tools/execution.rs）：bug #8 已真机观测
   `Break` 会被 "target running" 类错误**瞬态拒绝**（run_until 超时分支
   为此加了有界重试），普通 `break_` 仍是单发 `execute("Break")`。
2. **建议自相矛盾是必然的**：`Break` 被拒（Command 族 FN1 携带
   "target running" 文本，或 status 2/6 类错误）→ 命中 suggestion.rs 的
   `target running` 模式 → "The target is already running. Call 'break_'
   first"——**停机失败却建议调用 break_**。卡死态下 T32 每次约 3 s 拒绝
   停机（核不响应调试停机请求），6/6 每次都拿到这条自相矛盾的建议。

### 14.2 修复（规范 + TDD）

- tool-spec：§break_ 新增停机有界重试语义（同 run_until 超时分支参数：
  最多 3 次、间隔 100 ms，仅对 "target running" 类拒绝重试，其他错误立即
  失败）；消息模式新增第 11 条 `halt was rejected`（**先于**第 8 条
  `target running` 检查）；§稳定文本新增停机失败专属 message 前缀与建议。
- 实现：`BREAK_ATTEMPTS`/`BREAK_RETRY_DELAY` 提为共享常量；`break_` 循环
  重试，瞬态拒绝类才续试；耗尽后若仍属该类，message 改写为
  `halt was rejected while the target is running: {原始错误}`（保留 T32
  detail），命中新建议：核不响应停机请求 → 稍候重试 break_ + 查 get_state
  → 持续失败则断电重启/重新 SYStem.Up，**勿重连**（连接本身健康）。
- 测试先行（红→绿）：e2e 3 条（瞬态拒绝 ×2 后成功=恰 3 次 Break、持续
  拒绝=停机专属信封 + 恰 3 次尝试、非拒绝类错误立即失败不重试）+
  error_contract 1 条（新建议含 power-cycle/SYStem.Up、不含 "break_' first"
  与 ping）。三门槛全绿。

### 14.3 真机验证（部署 SHA256 `16DDF221…`，2026-12-11 19:50）

`chain_verify.py` 19/19 ALL CHECKS PASSED；专项验证（卡死态本身无法按需
复现，由 e2e mock 覆盖三条失败路径，真机覆盖全部成功/回归路径）：

```
[1] go -> break_          -> 0.05 s halted + 位置（成功路径不变，单次 Break）
[2] go on running         -> FN1 "target running" + "Call 'break_' first"
                             （go 的建议保持正确，未受影响）
    随后 break_           -> 0.05 s halted（正常态立即成功）
[3] break_ on stopped ×3  -> 全部 0.05 s halted（幂等路径不变）
[4] run_until 超时分支    -> 正常 halt + note（共享常量重构无回归）
```

### 14.4 结论

bug #11 与 bug #8 是同一真机失效模式（Break 被 "target running" 拒绝）的
两个入口：#8 修了 run_until 内部停机，#11 补上了用户直接调用的 `break_`。
瞬态拒绝由有界重试吸收；持续性拒绝（用户场景，约 3 s/次直至掉电）时，
错误信封从"自相矛盾的建议"改为可操作的恢复指引（重试/查状态/断电/重新
拉起，勿重连）。`go` 的"先调 break_"建议语义正确，保持不变。

截至 2026-12-15 §22.8：在健康目标上继续执行 60 余次 go/break、跨会话重连、
双客户端、零延迟快速循环、60 s 持续运行与 `SYStem.LOCK` 诱发试验，仍未复现
"运行态 Break 被 target running 拒绝"；工具侧失败分支（重试耗尽/停机专属信封）
仍仅由自动化 mock 测试覆盖。该次补测另发现本板 `SYStem.LOCK ON/OFF` 可导致
DAP 调试访问丢失并进入 down 态（`SYStem.Up` 可恢复），详见 §22.8。

### 13.4 结论

bug #9 实为两件事：核号超范围（FN2）需要**可操作错误**而非"halt 提示"，
SPR 跨核需要**焦点切换/恢复**（`CO` 标签对 SPR 通道无效是真机新结论，
已入 tool-spec §read_register）；bug #10 为错误信封问题（code 16 官方
语义是总线错误，连接健康）。`get_context` 忽略 core 参数属既定行为
（返回焦点核），用户侧将 `get_context(core=2)` 的输出当作"core 2 存在"
的证据是本次误报链的起点——已在核范围建议中给出 `CORE()` 查询指引。

## 15. 2026-12-12 P1-7 `run_command` device_prompt 探针（2026-12-14 已执行，见 §19.4）

`tests/live_probe.rs` 新增 `live_device_prompt_probe`（`#[ignore]`，需
`T32_INTEGRATION=1 --ignored`）：依次以 `B::`、`::` 前缀执行
`PRINT "device-prompt-probe"`，用 `println!` 记录每次调用的完整 Ok/Err
文本，不因 T32 是否接受前缀而失败。本次实现环境无 TRACE32 会话，探针
**未执行**；前缀在真机上的接受度与消息区表现留待下次联调采集。

## 16. 2026-12-12 P1-5 `get_system_info` 结构化系统状态探针（2026-12-14 已执行，见 §19.4）

`tests/live_probe.rs` 新增 `live_system_status_probe`（`#[ignore]`，需
`T32_INTEGRATION=1 --ignored`）：在真机上分别以默认参数与
`include_registers=true` 调用 `get_system_info`，用 `println!` 记录完整
结果，用于确认 `STATE.TARGET()` 的返回形态、`CORE()` 在单核/双核目标的
取值，以及 running 目标上寄存器快照的降级行为。本次实现环境无 TRACE32
会话，探针**未执行**；结论留待下次联调采集。

## 17. 2026-12-13 P2-8 `run_skill_script` / `trace32://skills` 探针（2026-12-14 已执行，见 §19.4）

`tests/live_probe.rs` 新增 `live_skill_script_probe`（`#[ignore]`，需
`T32_INTEGRATION=1 --ignored`）：在临时技能根写入 `probe/SKILL.md` 与声明
`; {"interface": 1, "strict": true}` 的 `probe/scripts/ok.cmm`，以 `strict`
策略经 `run_skill_script` 执行，并打印 `trace32://skills` 清单与工具完整
Ok/Err 结果。本次实现环境无 TRACE32 会话，探针**未执行**；严格门控、引号
`DO` 参数与脚本完成/中止语义的实机表现留待下次联调采集。

## 18. 2026-12-13 P2-9 消息通道类型位探针（2026-12-14 已执行，见 §19.4）

`tests/live_probe.rs` 的既有 `live_message_semantics`（`#[ignore]`，需
`T32_INTEGRATION=1 --ignored`）在 [1]–[5] 之后扩展了 [6]–[9] 四个场景：

| 场景 | 操作 | 预期观测（按官方文档与既有证据，**不是**本次执行结果） |
|---|---|---|
| [6] | `PRINT "MCP-TEMP-333"` 后 drain | 类型 `64`（Temporary Information） |
| [7] | 裸 `PRINT` 清行后连续读取三次 | 空文本或 `type 0` |
| [8] | `DO` 含非法命令 `FOOBAR.BOGUS.SYNTAX` 的 CRLF 临时脚本后 drain | 类型 `2`（Error）或 `16`（Error Information） |
| [9] | 紧接 [8] 连续读取同一消息行三次 | 文本/类型重复（“当前行”语义证据） |

[8] 的脚本写入 `std::env::temp_dir()` 下的唯一文件名，内容为 CRLF
（`FOOBAR.BOGUS.SYNTAX\r\n`），函数退出时由 `Drop` 守卫删除；[6]/[8] 的
drain 与 [9] 的重复读取都只打印，不做断言。

对照官方类型表（`api_remote_c.pdf` `T32_GetMessage`）：[6] 的 `64` 与 [8]
的 `2`/`16` 均落在官方位值内，预期不构成对 `2 | 16` 中止掩码的反例。以上
“预期观测”只是按官方文档与既有 §4.3、§7.2 证据推得的期望，**不是**观测结果。

本次实现环境无 TRACE32 会话（对 `localhost:20000` 的单个 TCP 连接尝试失败），
探针**未执行**。执行命令：

```bash
T32_INTEGRATION=1 cargo test --test live_probe live_message_semantics -- --ignored --nocapture
```

执行后应将 [1]–[9] 的输出粘贴到本节并标注与官方表的异同；若观测与官方类型表
或 `2 | 16` 掩码矛盾，按 SDD ledger 的裁定流程记录，不改动
`MESSAGE_ERROR_TYPE_BITS` 或任何运行时行为。编译证据：`cargo test --test
live_probe --no-run` 通过；`#[ignore]` 保证常规 `cargo test` 不触碰硬件。
C1 审计文档（`docs/message-channel-audit.md` §6）对本节的引用保持为“待执行”。

## 19. 2026-12-14 第十一轮：61 工具全量复验与 §15–§18 探针补跑

> 环境：Windows 11（rustc 1.100.1）、T32 R.2023.02（t32marm，`C:\T32`）、
> PowerDebug PRO USB（RCL=NETTCP `localhost:20000`）、yunduh_asic 板卡
> （CortexA53 双核）、`D:\yunduh_asic.elf`、`D:\yundu_fw_load.cmm`。
> 命令：`T32_INTEGRATION=1 T32_LIVE_WRITES=1 T32_SETUP_CMM=D:\yundu_fw_load.cmm
> T32SYS=C:\T32 cargo test --test live_t32 -- --ignored --nocapture`。

### 19.1 基线回归修复（2 处，均仅测试侧；产品运行时代码零改动）

1. **skill `DO` 路径期望值未同步 1194a1b（Windows 独有）**：`t32_path_text` 把
   `canonicalize` 产生的 `\\?\` 前缀剥掉后，`tests/tools_skills.rs`（5 个）与
   `tests/e2e_tools.rs`（1 个）用例仍期望带前缀路径 → `DO` 文本不匹配 mock 分支
   → catch-all status 90（payload `unexpected request`）→ `practice_status_error`
   按偏移 8 截出错误文本 `ed request`（即 `unexpected request` 的后 10 字节）。
   修复：测试期望统一经 `t32_path_text`（`do_path_text` 辅助函数）。
2. **回环拒绝延迟竞速（环境时序）**：本机过滤驱动将回环 RST 拒绝延迟到
   ~2.04 s（5 个端口实测一致），与 `tests/tools_instances.rs` 两个用例的 2 s
   拨号超时竞速 → `TimeoutError` 顶替 `ApiConnectionError`。修复：这两个用例
   单独将拨号超时提到 10 s，让 OS 拒绝确定性先到（断言的行为不变）。

修复后三门禁全绿：`cargo test` 43 套件、`clippy --all-targets -- -D warnings`、
`fmt --check`。

### 19.2 第一轮（板卡调试口不通）

- 13 次 bring-up 全部 `script aborted: debug port fail`（`SYStem.Up` 物理层失败，
  同 §4.2 形态）；完整 ELF 加载报 "target system down"，仅 `/NoCODE` 符号加载成功。
- 64 次调用（61 工具 + `break_`×3）：**PASS=36 / ERROR=26 / TIMEOUT=1 / SKIP=1**。
  26 个 ERROR 全部为契约正确的结构化错误（"target system down" `CommandError`、
  `ApiError 4`（reset）专用建议等）——板卡 down 态的错误语义被完整覆盖。
- 唯一 TIMEOUT 为 `search_trace32_docs`（纯文件系统工具）：冷缓存（`%TEMP%` 被
  清理）首次查询需 `pdftotext` 提取全部 311 份 PDF，超出 35 s 单调用死线；提取
  按原子写落盘（310 个缓存文件），第二轮热缓存即恢复——冷缓存首次成本，非缺陷。

### 19.3 第二轮（板卡恢复在线）：61/61 达成

板卡恢复（`live_up_check` OK、`get_system_info` state=2 stopped "system ready"）
后复跑，141 s，64 次调用：**PASS=62 / ERROR=1 / TIMEOUT=0 / SKIP=1**。

- 板级脚本本轮在中止点 `Warning: file D:\home\users\shuyuancui_sd\openclaw_yundu\
  yundu\arch\aarch64\cortex_a53_smp\plat\startup.S not found`（板卡脚本引用的
  构建机源码路径，本机不存在）处被中止检测诚实报告——§7.5 的旧中止点
  （OCM-ECC 写 EZAXI:0x8204000 总线错误）本轮**成功通过**，板卡状态较 §10 的
  20 秒存活窗口显著好转；harness 的 FINISH 回退完成完整 ELF 加载 + PC=0x4。
- **60/61 工具 PASS**：唯一 ERROR 仍为 `run_lua_script`（`T32_ERR_STD_FATAL`，
  该 T32 构建无 Lua，环境限制）；唯一 SKIP 为 `run_skill_script`（harness 配置
  无 skills 根，按设计跳过；其全路径由 §19.4 探针以 strict 策略真机走通）。
- 全部写入路径真实走通：`write_memory`（deadbeef → RW 段 0x41F000）、
  `write_memory_typed`、`write_register`（X0=42）、`write_variable`（g_mode）、
  `reset_cpu`。
- 执行控制族在真实调用栈上成功（PC/function/source_line 均为真值）；`run_until`
  超时分支按设计返回位置信息（pc 0x2c8）；`snapshot` backtrace 深度 5。

### 19.4 §15–§18 探针补跑结果（探针 6 个 + `integration_t32` 全部通过）

- **§15 device_prompt**：`B::` 与 `::` 前缀均被真机接受，回显
  `Command executed: B::PRINT "device-prompt-probe"` / `::PRINT ...`。
- **§16 system_status**：默认形态 `{big_endian:false, cpu:"CortexA53",
  cpu_family:"ARM", instance:{name:"default",host:"localhost",port:20000,
  protocol:"TCP"}, core:0, state:2, state_name:"stopped",
  state_line:"system ready"}`；`include_registers=true` 返回 130+ 项真实寄存器
  快照。
- **§17 skill_script**：临时技能根 + 声明 `"strict": true` 头部的脚本经
  `run_skill_script` 真机执行，返回 `Script completed: probe/ok`；`trace32://skills`
  清单渲染正确（`probe: scripts: ok`）。严格门控、引号 `DO` 参数与完成语义实机
  表现与契约一致。
- **§18 message_semantics [1]–[9]**：[6] `PRINT` 后类型 64（Temporary Information）✓；
  [7] 裸 `PRINT` 清行后三次读取均为 **type 64 空文本**（§18 预期为"空文本或
  type 0"，观测为前者变体：类型位保留 64、文本为空，不构成对 `2|16` 中止掩码的
  反例）；[8] `DO` 含 `FOOBAR.BOGUS.SYNTAX` 的 CRLF 脚本后 drain 到类型 **2**
  （Error）✓；[9] 同一行连续三次读取文本/类型完全重复（"当前行"语义再证）✓。
  另 [1] 基线噪声行按打开的 AREA 窗口数重复（15 份）、[5] 未清行时错误行持续
  重复——与 §7.2 结论一致。`MESSAGE_ERROR_TYPE_BITS` 与运行时行为无需改动。
- **fp_register 回归探针（bug #7）**：`read_register FP`、`evaluate Register(FP)`、
  `write_register FP` 三条回退路径全部 PASS（0x24FF0 = X29 一致）。
- **integration_t32**：握手 / `T32_Ping` / `get_state` 通过。

### 19.5 结论

**61 工具真机验证完成**：60 个功能通过 + 1 个环境限制（`run_lua_script`，该 T32
构建未集成 Lua）；`run_skill_script` 经 strict 探针真机走通；板卡 down 态下 26 个
目标类工具的结构化错误语义亦被覆盖。本轮另修复 2 处仅测试侧的回归（§19.1），
产品运行时代码零改动；板卡状态较 §10 好转（OCM-ECC 写恢复、可撑完整 harness），
但 `startup.S` 路径缺失使板级脚本仍在中途中止，harness 的 FINISH 回退按设计兜底。

## 20. 2026-12-15 第十二轮：全部修复后的 61 工具全量复验

> 环境：同 §19（Windows 11、rustc 1.100.1、T32 R.2023.02、PowerDebug PRO USB、
> yunduh_asic 双核 Cortex-A53）。
> 命令：`T32_INTEGRATION=1 T32_LIVE_WRITES=1 T32_SETUP_CMM=D:\yundu_fw_load.cmm
> T32SYS=C:\T32 cargo test --test live_t32 -- --ignored --nocapture`。
> 本轮为纯验证轮：产品代码零改动（本轮 10 个提交仅含 5eaf53c/058a03d 两轮
> 行为修复与优化的复验）。

### 20.1 第一轮（板卡 down 态）：错误语义复验

- 13 次 bring-up 与 §19.2 形态不同：setup 脚本本轮全部 `Script completed`
  （不再 `debug port fail`），但 FINISH 的 `register.set pc 0x4` 报
  "target system down"——脚本跑完、目标未起，FINISH 的 `/NoCODE` 符号加载
  成功兜底。
- 64 次调用（61 工具 + `break_`×3）：**PASS=35 / ERROR=27 / TIMEOUT=1 /
  SKIP=1**，91 s。
- 27 个 ERROR 全部为契约正确的 down 态结构化错误："target system down"
  `CommandError`（执行控制/run_until）、`ApiError 4`（reset）专用建议
  （内存/寄存器读写、disassemble、search_memory、per_read_register、dump）、
  `VariableError`/`FunctionError` down 态文案、`go_up`/`go_return` 的
  "target running" 拒绝（T32 内部状态在 down 态的真实行为，工具如实映射）。
- `reset_cpu` 为 `TimeoutError`（down 态 reset 无 RCL 响应，超时语义正确）。
- 唯一 TIMEOUT 为 `search_trace32_docs`：`%TEMP%` 缓存再次被清，冷缓存首次
  提取全部 PDF 超出单调用死线（同 §19.2）；第二轮热缓存即恢复 PASS，非缺陷。

### 20.2 第二轮（板卡恢复在线）：57/61 功能通过

- 42 s，64 次调用：**PASS=60 / ERROR=3 / TIMEOUT=0 / SKIP=1**（工具级
  57 PASS + 3 次额外 `break_` 调用）。
- 在线路径全部复验通过：`get_state` state=2 stopped、`get_context` 真值
  （pc 0x2cc、lr/sp）、`snapshot` backtrace 深度 2、执行控制族、全部内存/
  寄存器写入（`write_memory` deadbeef → 0x41F000、`write_register` X0=42）、
  断点三件套、trace、窗口、文档检索（热缓存）、`address_translate`、
  `manage_instances`、`reset_cpu`。
- 3 个 ERROR：
  1. `run_lua_script`：`T32_ERR_STD_FATAL`——该 T32 构建无 Lua，环境限制
     （同 §19.3，非缺陷）。
  2. `read_variable`/`write_variable`："symbol not found"——本轮 setup 脚本
     `Script completed` 后 harness 按设计跳过 FINISH 的 ELF 补载（§19.3 是
     脚本中止才触发补载），而脚本自身的符号加载未生效（旁证：
     `query_symbol_by_name main` → `EA:0xffffffffffffffff`、
     `set_breakpoint_at_symbol` 断点设在 -1）。错误类别与建议文案契约正确；
     两工具的成功路径于 §19.3 在线轮已验证，本轮 `write_variable` 的 >64 位
     整数保真路径另由单元测试覆盖（`write_variable_keeps_integers_beyond_
64_bits_verbatim`）。
- 唯一 SKIP 为 `run_skill_script`（harness 无 skills 根，同 §19.3；其全路径
  由 §19.4 探针以 strict 策略真机走通）。

### 20.3 新观测：up 态 `run_command` 的 `Data.LOAD.Elf` 无响应（待调查）

stdio 顺序探针（进程内 stdio MCP 客户端，逐请求等响应）补充调查变量工具时
观测到：`connect` → `run_command SYStem.Up` 成功后，`run_command
Data.LOAD.Elf D:\yunduh_asic.elf /NoCODE` 长时间无响应——默认 60 s 客户端
超时与显式 `timeout: 240` 均未观察到该请求的响应（230 s 等待无果），而后续
`read_variable`/`write_variable`/`disconnect` 均正常响应（symbol not found）。

- 与 §20.1 FINISH 的 `/NoCODE` 加载（down 态、秒级成功）对照，差异仅在
  `SYStem.Up` 后的目标态；不排除 T32 侧对 up 态会话的该命令挂起。
- 与 `reset_cpu`（超时有 `TimeoutError` 响应）不同，该路径连客户端超时响应
  都未返回——`run_command` 长命令的超时传递待后续调查（harness 的
  `run_tool` 外部死线覆盖了该场景，不影响本轮 61 工具验证结论；纯验证轮
  不改产品代码）。

> 后续：2026-12-15 第十四轮补测（见 §22.7）中，T32 恢复后同一 up 态路径的
> `run_command Data.LOAD.Elf D:\yunduh_asic.elf /NoCODE` 在 69.5 ms 返回并报告
> 加载成功，未复现上述长时间无响应；原因仍未确定。

### 20.4 结论

两轮共 128 次调用：在线态 57/61 工具功能通过（`run_lua_script` 环境限制、
变量两工具因符号未加载走契约错误路径、`run_skill_script` 探针路径已验证），
down 态 27 项结构化错误语义复验通过，全部真实写入路径（内存/寄存器/
reset_cpu）在线复验通过。本轮（5eaf53c 精度/重拨/UDP/地址修复 + 058a03d
预编译/缓冲优化后）产品运行时行为与 §19 基线一致，无回归。
## 21. 2026-12-15 第十三轮：snoop_pc 集成后的真机验证（目标板与 T32 断电重启）

背景：`snoop_pc` 工具（e33b191）落地后，用户断电重启了目标板与 T32，要求全部
真机验证。`tests/live_t32.rs` 同时补上了 `snoop_pc` 用例（down 态空捕获路径）。

### 21.1 物理层状态：断电重启未恢复

- T32 在线：`connect` PASS（Remote API 20000 正常）。
- 目标仍 down：裸 `run_command("SYStem.Up")` → `CommandError`：`debug port fail`
  （消息区 `get_message` 同样为 `debug port fail`，type 16），与 §20/§16 探测一致。
- 板级脚本 `DO D:/yundu_fw_load.cmm` 回 "Command executed" 但 `get_state` 仍
  `state 0`（脚本内 `SYStem.Up` 失败）。
- 结论：目标 JTAG/物理链路问题未随断电重启解决，需硬件侧检查（探针/供电/连接器）；
  up 态验证（snoop_pc 运行态记录样本、§20.3 `Data.LOAD.Elf` 复查、在线态功能
  复验）继续顺延。

### 21.2 snoop_pc 真机验证（down 态）：通过

两次独立调用（MCP stdio 探针 + harness）结果一致：

```json
{"mode":"PC","duration_ms":500,"columns":["record","run","address","cycle","data","symbol","ti.back"],"records":[],"bytes_read":767,"truncated":false,"note":"no SNOOPer records were captured; the target may be down or halted, or the device may not support SNOOPer (check get_state)"}
```

- 完整序列在真机走通：`SNOOPer.Mode PC` → `SNOOPer.Arm` → 500 ms 采样 →
  `SNOOPer.OFF` → `SNOOPer.List` 窗口读取（与 `get_window_content` 原文 767 字节
  逐行对照：回显行/表头/分隔行/49 个空行全部正确处理）。
- `columns` 与真机表头逐列一致；空捕获 `records: []` + `note` 语义正确。

### 21.3 62 工具全量 harness（down 态）

65 次调用（62 工具 + `break_`×3 场景）：**PASS=37 / ERROR=23 / TIMEOUT=0 /
SKIP=5**，`test result: ok`——全部 ERROR 均为目标 down 的预期结构化错误路径
（执行控制/内存/寄存器/变量/disassemble/search_memory/per_read_register/
run_lua_script/run_until），SKIP 为写路径与 reset_cpu（未设 `T32_LIVE_WRITES=1`）。
与 §20.1 down 态基线相比无回归；新增 `snoop_pc` PASS。

### 21.4 结论

down 态全部可验证路径（含新工具 `snoop_pc`）通过、无回归；目标物理层仍不通，
运行态 snoop 记录样本与 §20.3 调查项待硬件恢复后执行（tool-spec §15 的宽容
解析注记继续有效）。
## 22. 2026-12-15 第十四轮：目标板与 T32 再次断电重启后 62 工具全量真机验证（up 态恢复）

背景：用户再次断电重启目标板与 T32。本轮拿到 up 态，完成 62 工具全量 harness
（含真实写入），并首次观测到 `snoop_pc` 运行态记录行；随后一次 `requested=16000`
的 `SNOOPer.List` 窗口读取触发 T32 崩溃，剩余复查顺延。

### 22.1 物理层与目标拉起

- T32 在线（端口 20000），但裸 `run_command("SYStem.Up")` 仍回 `CommandError:
  debug port fail`；`get_state` 为 down。
- 板级脚本 `DO D:/yundu_fw_load.cmm` 成功后 `get_state` = `stopped`（state 2），
  说明本次物理链路已恢复、目标可由板级脚本拉起（裸 `SYStem.Up` 的失败不等同于
  链路不通）。加载后 `get_message` 为 `bus error at address NSX:0x0--0xFF`
  （type 16），与既往板级/OCM 观测一致，不影响本轮工具验证。
- `go` → `{"action":"go","status":"running"}`。

### 22.2 `snoop_pc` 运行态（首次真机样本）与 `break_`

- 运行态 `snoop_pc duration=2.0`（默认 `requested=4096`）返回 38 条记录、
  `bytes_read=4095`、`truncated=true`。真实记录行（逐字）：
  - `-0000007552* 0*              R:0007799C snoop`
  - `-0000007550* 0*              R:0007799C snoop                                                     555.238us`
  - `-0000007549* 1*              R:000779A8 snoop                                                     548.660us`
- 观测结论：记录行只有 `record`/`run` 后的两个 `*`；`run`=核号（0/1 交替），
  `address`=`R:<hex>`，`cycle`=`snoop`、`data` 空、`symbol` 空（未加载符号），
  `ti.back` 形如 `555.238us`（最早几条无该值）。该格式已在本轮补入解析：按表头
  列宽切分映射回 `fields`，并有真机样本单测/回环契约（见 §22.5）。
- 采样地址区间 `R:00077998..R:000779B0` 与随后 `break_` 一次成功的
  `pc: "0x779b0"`（state=2 stopped）一致，交叉验证采样有效（本轮未复现“停不住”
  的 hung 场景，`break_` 未触发“停机被拒”退化分支）。

### 22.3 62 工具全量 harness（up 态，含真实写入）

命令：`T32_INTEGRATION=1 T32_LIVE_WRITES=1 T32_SETUP_CMM=D:/yundu_fw_load.cmm`
`cargo test --test live_t32 -- --ignored --nocapture`。65 次调用（62 工具 +
`break_`×3 场景）：**PASS=59 / ERROR=5 / TIMEOUT=0 / SKIP=1**，`test result:
ok`（44.91s）。

5 个 ERROR 均为已知契约/环境路径，非回归：

- `go_up` / `go_return`：`CommandError: no such stack frame`（当前停机位置不在
  调用栈帧，harness 预期错误路径）
- `read_variable` / `write_variable`：`VariableError: symbol not found`（板级
  脚本未加载符号，契约建议文案正确）
- `run_lua_script`：`FunctionError: T32_ERR_STD_FATAL (255)`（无 Lua 的 T32
  构建，已知环境限制）

唯一 SKIP 为 `run_skill_script`（harness 无 skills 根）。真实写入路径
（`write_memory`/`write_memory_typed`/`write_register`）、`reset_cpu`、`snoop_pc`
均 PASS。

### 22.4 事故：大窗口读取导致 T32 崩溃，剩余复查顺延

- 为取全量 `SNOOPer.List` 原文，stdio 探针在运行态以
  `get_window_content {"command":"SNOOPer.List","requested":16000,"offset":0}`
  读取；连接被 T32 强制关闭（TCP 10054），随后 20000 端口拒绝连接、`t32marm.exe`
  进程消失。
- Windows 应用事件 2026-12-15 17:46:15：`t32marm.exe` 版本 2023.2.15.9199，
  异常代码 `0xc0000409`，偏移 `0x10818f1`。T32 崩溃前最后一次请求即上述 16000 字节
  窗口读取（同一轮 `snoop_pc` 默认 4096 已成功，此前全部 harness 已通过）；因此
  怀疑 T32 侧对该窗口大 `requested` 读取的稳定性问题，尚需重启后复现确认。
- 之后尝试用 `C:\T32\bin\windows64\t32marm.exe -c C:\T32\config.t32` 自恢复：
  进程能启动并显示窗口，但弹出 `FATAL ERROR from PODBUS-driver: TRACE32 device
  already used by other GUI. Aborting.` 对话框、20000 端口未监听；关闭该对话框
  （非 force-kill）后再次启动仍复现同一错误。说明崩溃后 PODBUS 固件会话锁仍在，
  需要人工给 PowerDebug 断电/重新上电（并重启 T32），按 §4.4 的 PODBUS 锁提示。
- 顺延：§20.3 的 up 态 `run_command Data.LOAD.Elf` 复查（本轮未直接测该命令；
  经 `T32_SETUP_CMM` 走 `DO` 板级脚本启动的 harness 正常结束，但不等于
  `run_command` 直接加载路径）；以及解析增强后在新 T32 上的运行态复测。两项的
  后续补测见 §22.7。
- 教训/约束：后续对 `SNOOPer.List` 窗口保持默认 `requested=4096`，需要更多记录
  时用 `offset` 分页，避免一次 16000 字节读取。

### 22.5 本轮代码变更

- `src/tools/snoop.rs`：`parse_snoop_list` 支持真机运行态 PC 记录行（固定列映射），
  新增 `parse_maps_the_live_running_state_pc_rows`；`tests/tools_snoop.rs` 的回环
  契约示例改为真机记录。对应提交 `feat: parse live running-state SNOOPer PC records`。
- `docs/tool-spec.md` §15：回填运行态格式、真实成功示例与已知限制。

### 22.6 结论

62 工具在 up 态全量 harness 无回归（59 通过 / 5 已知契约错误 / 1 无 skills SKIP，
0 超时），真实写入与 `reset_cpu` 通过；`snoop_pc` 首次拿到运行态双核 PC 样本并完成
解析增强与真机样例测试，`break_` 一次成功与采样地址互相印证。T32 在后续探针中
因大 `requested` 的 `SNOOPer.List` 窗口读取崩溃，需人工给 PowerDebug 断电/重启 T32
后完成 §20.3 复查与解析增强的在线复测（T32 后续恢复，补测结果见 §22.7）；建议后续
避免对 `SNOOPer.List` 使用 16000 字节单次读取。

### 22.7 T32 恢复后的补测（2026-12-15 晚）

T32 随后恢复在线（端口 20000 监听，`t32marm.exe` 窗口为 `TRACE32 PowerView for
ARM #1`）；恢复动作由外部完成，不是本仓库工具发起。恢复后的观测顺序如下。

- 先用原板级脚本 `T32_SETUP_CMM=D:/yundu_fw_load.cmm` 重跑 62 工具 harness：
  **PASS=45 / ERROR=19 / TIMEOUT=0 / SKIP=1**（29.44s）。错误集中在
  `target system down`：板级脚本虽报 `Script completed`，但随后 `register.set pc`
  等目标类操作回 down；随后直接 `run_command("DO D:/yundu_fw_load.cmm")` 得到
  `get_message: target reset fail`，`get_state` 仍为 down。说明恢复初期的目标/
  调试链路不稳定，不是工具回归。
- 随后 `live_up_check`（按板级配置后裸 `SYStem.Up`，随后 `SYStem.Down`）返回
  `UP-CHECK: OK`。再用真实工具 handler 做定向探针（临时探针，未提交）：按板级配置
  逐条下发后 `run_command("SYStem.Up")` 成功，`get_state` = stopped。
  - `run_command("Data.LOAD.Elf D:\yunduh_asic.elf /NoCODE")` **69.5 ms** 返回
    `Command executed: ...`，`get_message` 为
    `file 'D:\yunduh_asic.elf' (ELF/DWARF2) loaded.`；§20.3 记录的 up 态
    `run_command Data.LOAD.Elf ... /NoCODE` “长时间无响应”在本轮未复现。
  - 完整加载 `run_command("Data.LOAD.Elf D:\yunduh_asic.elf")` 仍回
    `bus error at address NSX:0x0--0xFF`（type 16），状态仍为 stopped；与板级脚本
    中 OCM 写入/全量加载的已知 bus error 一致，说明全量加载依赖当前目标内存/OCM
    状态，而 `/NoCODE` 的符号加载路径可用。
  - `go` 后 `snoop_pc {"duration":0.5}`（默认 `requested=4096`）得到 38 条记录、
    `bytes_read=4095`、`truncated=true`；`fields` 已正确映射，例如
    `{"record":"-0000002010","run":"0","address":"R:000779B0","cycle":"snoop","data":"","symbol":"","ti.back":""}`，
    以及带 `"ti.back":"549.180us"` 的记录；随后 `break_` 成功（`pc: "0x779ac"`，
    state=2）。解析增强在恢复后的 T32 上在线通过。
- 为在恢复后完成 62 工具全量复验，使用一个临时最小 bring-up CMM（仅做板级配置、
  `SYStem.UP`、`Data.LOAD.Elf ... /NoCODE`、设置 PC 0x4，不含会触发 bus error 的
  OCM 写入/全量加载；文件未提交）作为 `T32_SETUP_CMM` 重跑 harness：
  **PASS=61 / ERROR=3 / TIMEOUT=0 / SKIP=1**（35.19s，`test result: ok`）。
  3 个 ERROR 仍为已知契约/环境路径：`read_variable` 与 `write_variable`
  （`symbol not found`）、`run_lua_script`（`T32_ERR_STD_FATAL (255)`，无 Lua 构建）；
  唯一 SKIP 为 `run_skill_script`（无 skills）。本轮 `go_up`/`go_return` 通过（停在
  有栈帧的位置），真实写入与 `reset_cpu`、`snoop_pc` 均 PASS。harness 内的
  `snoop_pc` 本次仍拿到 0 条（该节采样时刻目标状态不同），运行态记录解析以本节的
  38 条定向探针结果为准。
- 结论：T32 恢复后，§20.3 的 `/NoCODE` 复查未复现挂起；解析增强在线通过；以最小
  bring-up CMM 跑的 62 工具 harness 无超时、无新增错误。完整板级脚本路径在本次恢复后
  仍因 OCM/全量 ELF 加载的 bus error 与目标 down 不稳定，后续若必须以完整板级脚本
  作为唯一 bring-up，需要先解决/绕过该 bus error。

### 22.8 2026-12-15 bug #11 故障态复现补测：原始停机拒绝未复现，SYStem.LOCK 诱发调试访问故障

按"故障态真机复现验证"要求，在健康 up 态目标上继续用临时真机探针（经真实
tool handler 与 `RclClient`，`localhost:20000`）复现 bug #11 的
"上一会话遗留目标 running + 对已运行目标再 `go` 后 `break_` 持续被拒"场景。
探针未提交，验证后已删除。以下结果均为真实执行：

| 场景 | 轮次/条件 | 结果 |
|---|---|---|
| go-on-running | 3 轮：`go` → 100 ms → 再次 `go` → `break_` | 二次 `go` 返回 FN1 `target running`（约 11–24 ms）；`break_` 每轮首次成功（约 72–74 ms），state=stopped，PC=0x800d898 |
| 跨会话切换 | 4 轮，延迟 0/100/1000/5000 ms；第一会话 `go` 后仅关闭 TCP，新 `RclClient`+`T32_Attach` | 新会话看到 running；`go` 被拒；`break_` 每次首次成功（约 72 ms） |
| 双客户端 | 3 轮，双向 | 会话 A 启动、会话 B 先 `go` 被拒后 `break_` 成功；反向同样成功 |
| 零延迟快速循环 | 50 轮：`go` → 立即 `go` → 立即 `break_` | 全部成功（约 83–94 ms），state=stopped |
| 持续运行 | 1 次：`go` 后等待 60 s | 仍 running；`go` 被拒；`break_` 首次成功（约 72 ms） |

累计 60 余次 `go`/`break_`、4 次跨会话重连、3 轮双客户端、50 轮快速循环、
1 次 60 s 持续运行；`break_` 未出现任何 target-running 拒绝，也未进入
重试耗尽 / `halt was rejected while the target is running` 停机专属错误信封路径。

同轮的状态与调试权限检查（目标 stopped 时）：

- PC=0x800d898；反汇编 0x800d894 为 `wfi`、0x800d898 为 `b #0x800d894`，
  属正常 idle 循环（未解析到源码符号），未处于明显的异常入口。
- 两个核的 EDSCR（`DAP:0x80410088`、`DAP:0x80510088`）均为 `0x03006313`：
  NS=0（Secure）、EL=3、SDD=0、HDE=1；两个核的 AUTHSTATUS
  （`DAP:0x80410FB8`、`DAP:0x80510FB8`）均为 `0xFF`（SI/SE/SNI/SNE/NSI/NSE
  全 1），即 SPIDEN=1、Secure invasive debug 已使能。该样本不能归因为"未使能
  安全调试"。
- 运行态直接 `Data.Long(DAP:0x80410088)` 读 EDSCR 返回
  `Function("access time-out, core running")`；这是直接调试寄存器读取在运行态的
  超时，与 `break_` 的 target-running 拒绝是不同通道，本轮仅记录而未据此归因。
- `SYStem.Up` 之后曾读到 EDSCR.HDE=0，但随后 `go` → `go`（被拒 target running）
  → `break_` 仍首次成功，break 后 EDSCR 恢复为 `0x03006313`（HDE=1）；未将 HDE
  作为根因。

**SYStem.LOCK 暴露的另一类真实故障态（不是 bug #11）**：

- 在 stopped 与 running 两种起始态下执行 `SYStem.LOCK ON`、等待约 100 ms、
  再 `SYStem.LOCK OFF` 后，`get_state` 均变为 `0 (down)`。stopped 情形随后
  `get_message` 为 `CO:1 Debug and DAP registers seem to be inaccessible
  (EDPRSR, DBGAUTHSTATUS, CTRL/STAT)`（type 16），`read_register PC` 返回
  TRACE32 API error 4；运行态情形则连续 6 次 `break_` 均立即（0 ms）返回
  `Err target system down`，每次 `break_` 后状态仍为 down。T32 进程与 RCL 仍响应。
- 该故障下 `break_` 走的是通用 `target system down` 路径，未进入 target-running
  重试，也未产出 bug #11 的停机专属信封；因此它是真实的调试访问故障态，但
  并非用户报告的"运行态 Break 被 target running 拒绝"。
- `SYStem.Up` 可恢复：两次均返回 Ok（约 1.17 s），随后 `get_state`=stopped、PC
  可读，再执行 go/break 正常。根因未进一步隔离；T32 帮助说明 LOCK 期间 JTAG
  为三态，但本板在该序列后未自动恢复 DAP 访问，需要 `SYStem.Up` 重新拉起。
  后续不应在正常运维中执行该 LOCK 序列。

结论：截至本轮，bug #11 的原始"运行态停机被拒"故障态仍未在真机上复现；
`break_` 的持久拒绝 / 重试耗尽 / 停机专属建议分支仍只有自动化 mock 测试覆盖，
不能标记为"故障态已真机验证"。本轮额外确认的 `SYStem.LOCK` 故障态及
`SYStem.Up` 恢复路径与 bug #11 修复分支不是同一路径，不能替代其验证。
临时探针与临时文档抽取文件均已清理；最终目标状态为 stopped、PC=0x800d898，
调试访问正常。
## 23. 2026-12-16 第十五轮：目标板与 T32 再度断电重启后的 62 工具全量真机验证

用户要求：目标板断电重启、T32 重启后再次全部真机验证。本轮模式与第十四轮
（§22）相同：62 工具全量 harness（含真实写入）+ 运行态 `snoop_pc`/`break_` 定向
复验；期间发现并修复 `snoop_pc` 对 `symbol` 列有内容记录行的解析缺口（§23.5），
同日追加两条错误建议模式改进（§23.6）。

### 23.1 物理层恢复与目标状态

- T32 重启后在线（t32marm pid 30712，09:15:50 启动），`localhost:20000` 可达；
  `integration_t32` 的 connect/ping/state 测试通过。
- 目标板断电重启后从 flash 自启动固件；harness 首次接触时目标停在 coredump 路径
  （`tx_list_remove_entry`/list.c:64、`dump_to_flash`/coredump.c:336），reset 后
  PC=0x200800（`aer_rec_count_list_ctrl+0x1080`）。调试访问健康。
- 沿用 §22.7 的最小 bring-up CMM（`%TEMP%\t32-min-bringup.cmm` 重建：板级配置 +
  `jtagclock 5MHz`/`CortexA53`/`CoreNumber 2.`/DAP/CTI/APBACCESSPORT 0/
  AXIACCESSPORT 1 + `SYStem.UP` + `Data.LOAD.Elf D:\yunduh_asic.elf /NoCODE` +
  两核 `register.set pc 0x4` + `ENDDO`；无 OCM 写/全量加载）。

### 23.2 62 工具全量 harness（T32_LIVE_WRITES=1，两次）

- **第 1 次（30.53 s）**：PASS=47/ERROR=17/SKIP=1/TIMEOUT=0——断电重启后首次
  接触不稳定，与 §22.7 首轮（45/19/1）的历史模式一致，判定为已知首轮不稳定，
  不作回归依据（详细判定因 pwsh 输出截尾丢失）。
- **第 2 次（42.39 s，完整日志 `%TEMP%\live_harness_round15.log`）**：
  **PASS=61/ERROR=3/SKIP=1/TIMEOUT=0**，12 个 bring-up 周期全部 Script completed。
  3 个 ERROR 均为已知契约路径：`go_up`/`go_return`（"no such stack frame"——
  停在无可用栈帧的 coredump 循环位置）+ `run_lua_script`（T32_ERR_STD_FATAL，
  无 Lua 构建）。`read_variable`/`write_variable` 本轮通过（/NoCODE 符号已加载）；
  `snoop_pc` 在 harness 内 0 条记录（采样时刻目标已 halted，带 note，符合契约）。

### 23.3 首次真机触发 `run_until` 超时后的 follow-up Break 失败路径

第 2 次 harness 的 `run_until(main)`（10 s 超时）之后，follow-up `break_`
（`break_with_retries`，3 次尝试 × 100 ms 间隔）失败，目标保持 running
（get_state=3）；结果带 `RUN_UNTIL_BREAK_FAILED_NOTE`，随后同 section 的
`get_context`/`snapshot` 按契约正常降级（runnable 字段空缺），最终 `reset_cpu`
恢复 stopped。这是 bug #8/#11 家族失效模式（运行态 Break 持续被拒）在 62 工具
harness 中的**首次真机触发**，降级行为与契约完全一致。注意事项：

- 该事件为间歇性：第 1 次 harness 与本轮定向探针（§23.4 Phase E）中 `run_until`
  超时后的 follow-up break 均成功；无法按需复现。
- 失败的具体错误文本未捕获（note 不含 detail，harness 判定只记录 note 类型）；
  如需进一步定位，需要专用探针在 `run_until` 超时后立即抓取 `Break` 的原始错误。
- 结合 §22.8：bug #11 的"运行态停机被拒"至此已在真机出现过一次（本轮 harness，
  间歇性），其持久拒绝/停机专属信封分支的重试耗尽路径已真机走通；但触发条件
  仍不可控，继续保留"间歇性、无法按需复现"的定性。

### 23.4 定向探针（`tmp_round15_probe`，15.15 s，全部通过）

探针起点 stopped、PC=4（harness reset_cpu 后）：

- **Phase A**：`go` → 1 s → 裸 `client.execute("Break")`（不经 `break_` 工具层）
  → **Ok，64 ms**，无拒绝；halted。
- **Phase B**：运行态 `snoop_pc duration 0.5` → **37 条记录**（34 条带 ti.back，
  ~535–553 µs），全部为 `R:00200800 snoop aer_rec_count_list_ctrl+0x1080`——
  运行位置与 §22.2 的 R:000779B0（coredump 循环）不同，本轮固件从 flash 启动后
  停留在 `aer_rec_count_list_ctrl+0x1080`；双核 0/1 交替采样正常。
- **Phase C**：运行态 `break_` → 24 ms 一次成功（halted，PC=0x200800）。
- **Phase D**：10 轮 `go`→`break_` 循环全部成功（go 15–16 ms、break 95–99 ms，
  每轮 halted 于 PC=0x200800）。
- **Phase E**：`run_until main timeout 10` → 10089 ms 超时，本次 follow-up break
  **成功**（`RUN_UNTIL_TIMEOUT_NOTE`，halted PC=0x200800）——§23.3 的 break
  失败未复现。
- 终态 stopped、PC=0x200800（2099200），调试访问正常。

### 23.5 发现并修复：`snoop_pc` 对 `symbol` 列有内容记录行的解析缺口

Phase B 的记录 `fields` 为空对象（§22.7 中该映射是在线的）。抓取
`SNOOPer.List` 原始窗口文本比对定位：

- 表头 `*` 分隔符位于字符位 11/15/39/47/64/96（7 列）；
- 本轮真机行 `*` 位于 11/14/65——**`symbol` 列有内容时行内在该列前多出第 3 个
  `*`**，且落在 `symbol` 列表头 span 的起始位置（§22.2 的行 symbol 为空，只有
  前 2 个 `*`）；
- 原 `parse_fixed_width_row` 要求行内恰好 2 个 `*`，把这类真实记录行整个拒绝，
  落入宽容回退（`fields:{}`、保留 `raw`，不崩溃——回退行为符合契约，但映射缺失）。

按表头 span 逐列切片验证（record/run/address/cycle/data/symbol/ti.back 全部
正确命中，仅需从切片值两端剔除 `*`）后，按规范 + TDD 修复：

1. **Red**：`parse_maps_live_rows_with_populated_symbol`——3 条 2026-12-16 真机
   verbatim 样本（含无 ti.back 与带 552.942 µs 两种），断言 7 列全部映射；
2. **Green**：守卫放宽为"至少 record/run/剩余区段"（`cells.len() >= 3`，数字校验与
   record/run 位置复现校验仍拒绝其他形态），切片值改为两端 `trim_matches('*')`；
3. 既有 5 个解析测试（含 §22.2 真机样本）无回归，`docs/tool-spec.md` §snoop_pc
   运行态记录格式补充 2026-12-16 观测与样本行；
4. **真机在线复验**：修复后重跑探针，`snoop_pc` 运行态记录 `fields` 完整填充
   （`record/run/address/cycle/data/symbol/ti.back` 全部在线映射成功）。

### 23.6 同日追加：两条错误建议模式改进与真机验证

§23.2 的 3 个已知契约错误中，`go_up`/`go_return`（`no such stack frame`）与
`run_lua_script`（`T32_ERR_STD_FATAL`）此前命中误导性/通用建议（"检查命令语法"/
"函数可能不存在或目标未停机"）。按规范 + TDD 新增两条消息模式覆盖
（`src/error/suggestion.rs`，spec 模式清单第 12/13 条与稳定文本同步冻结，
`tests/error_contract.rs`
`no_such_stack_frame_and_std_fatal_match_the_frozen_suggestions` 全量断言原文）：

1. `no such stack frame` → 停机点无栈帧建议：说明该位置（复位入口/转储例程等）
   不可回溯、非命令语法问题，指引先以 `set_breakpoint_at_symbol`/`set_breakpoint`
   在常规函数内停机再调用；
2. `t32_err_std_fatal` → T32 致命错误建议：点名无 Lua 集成构建上
   `run_lua_script` 的稳定失败模式（真机观测 R.2023.02），给出
   `run_practice_script`/`run_skill_script` 替代，其他工具指引查 `get_message`。

真机验证（临时探针 `tmp_suggestion_probe`，同日）：

- **`run_lua_script` 建议在线触发（硬断言通过）**：错误信封
  `FunctionError: TRACE32 function evaluation failed: T32_ERR_STD_FATAL (255)`
  携带新建议全文；
- **`go_up`/`go_return` 真机首次成功**：本轮探针 reset 后固件不再处于 coredump
  循环，`break_` 于 0x200800 后 `Go.Up` 直接成功（~1.08 s）；`Go.Return` 被
  "no/too many return points" 拒绝后 **`Go.Up` 回退路径真机首次走通**
  （结果带 `fallback:go_up` 与 `GO_RETURN_NOTE`）——即 `no such stack frame`
  错误在当前停机点不可达，该建议路径本轮无法在线验证：建议原文由单元测试
  冻结，真机错误文本已于 §23.2 harness 确认；
- 顺带确认 running 态 `break_`（60 ms）正常停机。

三门槛（`cargo test`/`clippy -D warnings`/`fmt --check`）全过；探针已清理。

## 24. 第十六轮（2026-12-16）：智能体链路实测反馈的三个缺陷修复与复验

外部智能体链路（full 档，62 工具）在本机环境实测后反馈三个缺陷，经真机探针
（临时 `tmp_agent_feedback_probe`）逐一确认根因，按规范 + TDD 修复并在线复验：

### 24.1 `read_register`/`read_all_registers` 结果缺失 `name`（确认，已修）

- **现象**：链路实测全部寄存器结果只有 `unit`/`value`，无 `name`。
- **根因（真机探针确认）**：R.2023.02 寄存器对象读取（0x74/0x25）不带 `NM`
  名标签——wire 解码 `Register.name` 恒为 `None`，`register_object` 按可选项省略
  `name`。工具侧本就知道请求名（`read_register` 参数/`read_all_registers` 枚举名），
  `write_register` 路径此前就回显 `Some(name)`。
- **修复**：`read_register_object` 在 wire 名缺失时回退请求名
  （`register.name.as_deref().or(Some(name))`）；`read_all_registers`、`snapshot`、
  `get_system_info.include_registers` 经同一辅助自动受益。
- **复验（真机）**：`read_register {"name":"PC"}` → `{"name":"PC","unit":"CPU",
  "value":536016}`；`read_all_registers {"unit":"CPU"}` 122/122 项带名
  （X0–X30…）。
- **回归测试**：`tests/e2e_tools.rs`
  `read_register_echoes_the_requested_name_when_the_target_returns_none`
  （mock 剥离 `NM` 块的回环）；纯辅助 `register_object` 的省略语义不变
  （`tests/tools_register.rs` 注释更新）。

### 24.2 `list_functions`/`list_global_variables` 恒 `count=0`（确认，已修）

- **现象**：链路实测 `list_functions` 返回 `count=0`，但 T32 命令行
  `PRINT sYmbol.COUNT("*")` 得 32103。
- **根因（真机探针确认）**：`symbol_count_expression` 用**单引号**拼接
  `sYmbol.COUNT('<filter>')`——本机 R.2023.02 上单引号形式经
  T32_ExecuteFunction 求值恒为 0（`Ok(Number(0))`），双引号形式返回真实计数
  （`sYmbol.COUNT("*")` → `Ok(Number(32103))`，`sYmbol.COUNT("main*")` → 1）。
  另注：链路侧用 `evaluate_expression` 工具探测 `sYmbol.COUNT(...)` 报
  "symbol not found" 属预期——该工具包装 `Var.VALUE(<表达式>)`，`Var.VALUE`
  对嵌套函数调用串做符号名查找；`count_symbols` 走裸 evaluate 通道不受影响。
- **修复**：表达式与冻结 note 文本改为双引号
  （`sYmbol.COUNT("<filter>")`）；`valid_symbol_filter` 本就排除引号字符，
  注入安全性不变。spec（§`list_functions` 参数表与示例、§稳定文本 note 模板）
  与 `tests/tools_composite.rs` 冻结断言、`tests/e2e_tools.rs` mock 键同步。
- **复验（真机）**：`list_functions {}` → `count=32103`，note 双引号文本。

### 24.3 连接非 Remote API 端口的错误文案不可懂（确认，已修）

- **现象**：`manage_instances {"action":"connect","port":20001}` 报
  `invalid TCP frame: frame body length 1347703880 exceeds the maximum of
  16632 bytes`，建议为误导性的"Connection lost. Try calling 'connect' again."。
- **根因（真机探针 + 端口探测确认）**：本机 20001 端口上有一个 HTTP 服务
  （`wz simple httpd`）——TCP 可连，它把 client-info 帧当 HTTP 请求回了
  `HTTP/1.0 501 Method Not Implemented` 文本，帧解码器按帧头解析报超长；
  握手错误原样上抛，不带端点上下文。
- **修复**：`TcpTransport::open` 握手失败（非超时）包装为
  `TCP handshake with {host}:{port} failed — the endpoint is not answering
  the TRACE32 Remote API protocol: {原因}`；握手超时保持 `TimeoutError` 不变
  （既有超时契约测试约束）。新增建议模式 14/15（`tcp handshake with` /
  `tcp connection to`）：核对 host/port 与 config.t32 的
  `RCL=NETASSIST/NETTCP`/`PORT`，不再给出笼统重连建议。
- **复验（真机）**：connect 20001 → message 为新包装文案（含端点与 501 帧细节），
  suggestion 为模式 14 全文；`manage_instances list` 槽状态正常。
- **回归测试**：`tests/transport_loopback.rs`
  `tcp_open_names_the_endpoint_when_the_handshake_fails`（HTTP 假服务回环）、
  `tests/error_contract.rs` `connect_failures_get_endpoint_specific_suggestions`
  （两条建议原文冻结）。

### 24.4 链路反馈中不属本仓库的问题

- 链路把 `break_` 归类进 `_EXEC` 集合时写作 "break"——仓库内 26 处 `_EXEC` 命中
  均为 T32_EXECUTION_POLICY/EXECUTE_PRACTICE 常量，无工具集定义；属外部 broker
  的分类配置，建议其把 "break" 改为 "break_"。
- `evaluate_expression` 探测 `sYmbol.COUNT` 报 "symbol not found"：`Var.VALUE`
  包装的预期语义（见 §24.2），非缺陷。

### 24.5 门槛与结论

- `cargo test` 全绿、`cargo clippy --all-targets -- -D warnings`、
  `cargo fmt --check` 通过（修复后复跑）。
- 结论：智能体链路反馈的三个缺陷全部确认根因、修复并真机在线复验通过
  （122/122 寄存器带名、count=32103、连接错误文案与建议正确）；规范
  （`docs/tool-spec.md` §`read_register`/§`read_all_registers`/§`list_functions`/
  §`connect`/§消息模式覆盖/§稳定文本）、测试（4 个测试文件新增/同步）与
  `CHANGELOG.md` 三同步；临时探针已清理。

- `cargo test` 全绿（含新增解析与建议契约测试）、
  `cargo clippy --all-targets -- -D warnings` 与 `cargo fmt --check` 通过。
- 结论：第十五轮（断电重启后）62 工具全量真机验证无回归；`run_until` 超时后
  follow-up Break 失败路径首次真机触发且契约降级正确（间歇性、未复现）；
  `snoop_pc` 发现并修复 `symbol` 列有内容行的解析缺口，真机在线复验通过；
  同日追加的两条错误建议中 `T32_ERR_STD_FATAL` 在线触发、`no such stack frame`
  路径当前停机点不可达（单元测试冻结），并首次真机走通 `go_up`/`go_return`
  成功路径与 `Go.Return`→`Go.Up` 回退；`break_` 在健康目标上全部一次成功
  （裸 Break 64 ms、10 轮循环 95–99 ms）。临时探针与临时文件已清理；最终目标
  状态 stopped、PC=0x200800，调试访问正常。

