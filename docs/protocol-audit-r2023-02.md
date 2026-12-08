# R.2023.02 真机协议核查报告

> 日期：2026-12-08　依据：Lauterbach 官方 R.2023.02 归档
> （`api_remote_c.pdf`/`help.t32`/官方 C API 客户端源码 `demo/api/capi/src/hremote.c`、`t32.h`）
>
> 本机 `~/t32` 的 `hremote.c`/`t32.h` 与 R.2023.02 归档 **MD5 完全一致**
> （`9da9ccb6…` / `41723838…`），`api_remote_c.pdf` 同为 "Release 02.2023"，
> 即本机源码即 R.2023.02 权威字节级客户端实现。

## 1. 背景

项目在另一台真机（TRACE32 R.2023.02）上报 RCL 协议不兼容。本次按官方文档与
官方客户端源码逐项核查全部 59 个工具所依赖的协议接口，确认 7 项真实偏差并
按项目 TDD 流程修复（测试先行 → 最小实现 → 全量门禁）。

## 2. 已修复偏差（7 项，全部走 RED→GREEN）

| # | 偏差 | 官方依据 | 修复 |
|---|---|---|---|
| 1 | **trace 子命令 0x84/0x85 不存在**：R.2023.02 官方枚举只有 `TRACE_STATE=0x82`、`TRACE_READ=0x83`（0x83 与 0x92 `DAAPI` 之间四野无命令）；且官方 `T32_ReadTrace` 的请求为 `[tracetype][0][start:u32][mask:u32][count:u16]`（我们此前发 `start:i64`+`mask:u64`）、`T32_GetTraceState` 响应为 `[state:u8][total:u32][min:u32][max:u32]`（共 16 字节，我们此前按 i64 三连读 28 字节） | `hremote.c:97-98`（`RAPI_DSCMD` 枚举，起于 43 行）、`hremote.c:2871-2983`（`T32_GetTraceState`/`T32_ReadTrace`） | 常量改 0x82/0x83；请求 payload 改 u32/u32；响应解析改 u32 三连（16 字节）；`start` 支持 `-2^31..=2^32-1`（官方 `(uint32_t)int32_t` 补码语义，结果回显保留入参） |
| 2 | **`T32_GetState` 状态标签错误**：官方 `0=debug system down`、`1=bootstall（仅 x86）`、`2=execution stopped (Break)`、`3=running (Go)`；我们此前为 `0=stopped/1=running/2=halted/3=background_running`（状态 3"background running"为自定义解释，官方明确无此语义） | `api_remote_c.pdf` p.50（`T32_GetState` 状态值）；`docs/protocol-spec.md` §6.4 原已记载官方表 | `TargetState::as_str`/`state_name` 改官方标签；`is_halted` 更名 `is_stopped`（state 2 = 可安全访问内存/寄存器）；instructions 与 tool-spec 同步 |
| 3 | **`T32_Stop` 状态 1 也是成功**："Returns: 0 or 1 for ok"；我们此前 `status != 0` 全判失败 | `api_remote_c.pdf`（`T32_Stop`） | `stop_practice` 接受 `status ≤ 1` |
| 4 | **`get_practice_macro` 使用不存在的 `PRACTICE.GLOBAL.VALUE`**：官方 GLOBAL 文档 0 命中该命令；官方机制为 `PRINT &<name>`（输出 `<name>=<value>` 到消息区）+ `T32_GetMessage`（0x76）取回并清除最后一条消息 | `help.t32` GLOBAL 主题（`Format: GLOBAL {<macro>}`，无读取子命令）；`hremote.c` `T32_GetMessage`（0x76/0x00，响应 `[type:u32][text]`） | 改为 `execute_practice("PRINT &name")` + `last_message()` + 解析 `<name>=` 前缀；不可解析的行报 `InvalidArgument` |
| 5 | **lua 错误路径渲染 payload 为错误详情**：官方 `T32_ExecuteLua` 失败时只读 `INBUFFER[2]`（errno），从不解析 payload（payload 是脚本输出，非错误文本） | `hremote.c` `T32_ExecuteLua`（错误时 `T32_Errno = INBUFFER[2]`） | `lua_execute` 错误路径用 `Error::from_status(family, status, None)`，不再取 payload 文本 |
| 6 | **`get_window_content` 未做官方钳制**：官方客户端对服务器返回的 count 做 `if (len >= requested) len = requested - 1`（为调用方缓冲留 NUL 位）；我们此前完全信任服务器值 | `hremote.c` `T32_GetWindowContent` | `window_content` 对 `actual >= requested` 钳到 `requested - 1`（`saturating_sub` 防御） |
| 7 | **寄存器名未按官方 15 字节上限**：官方 `T32_MAX_REGNAME = 15`，更长名字 `T32_COM_PARA_FAIL`；我们此前只按 u16 填充长度门控 | `t32.h:576`（`#define T32_MAX_REGNAME 15`）、`hremote.c:3658/4030` | `checked_register_name` 拒绝 >15 字节；顺带实现符号名 >64 字节的官方 `NM` 截断 + `NE` 扩展（`streamSymbolParams` 语义） |

## 3. 逐字节一致（verified）

以下协议路径经官方源码对照**完全一致**，无需改动：

- **响应帧布局**：`t32NetTcpReceive` 权威证实——帧数据 = `[errno/status][id][data...]`，
  我们的 `Response::decode`（`status=data[0]`、`id=data[1]`、`payload=data[2..]`）
  精确对齐；此前所有"数据从 `INBUFFER[4]` 读"的官方代码 = 我们 `payload[0]`。
- **请求信封**：Compact / CompactLen / Long16 / Raw 与官方 `LINE_Transmit` +
  5 字节空头剥离后线上布局一致。
- **内存 0x30/0x31**：`[len=10][cmd][opt][id][addr:u32][access:u8][0][size:u16]`
  （官方 `T32_ReadMemory` 长度字节同为 10、数据从 `INBUFFER[4]` 起）。
- **执行/求值 0x72/0x04、0x72/0x05**：请求 `BufferSize:u32=2048 + text + NUL`
  （Compact/Long16 分界一致）；响应 `[type:u32][size:u32][text@8]`（官方
  `T32_ExecuteCommand`/`_T32_ExecuteFunction_` 与我们的 `function_result` 同布局；
  错误文本仅对这两个子命令有效，见偏差 5 的家族区分）。
- **寄存器对象流 0x25/0x26**：`NM/ID/CO/"LA" 值标签 + XX`、宽度 R32..R512 与
  `streamRegisterParams`/`extractRegisterParams` 一致（含 "LA" 值分支与 XX 容错）。
- **断点对象流 0x45**：`[0x6868][len][AD……XX]` 与 `streamBreakpointParams` 一致；
  **TY/IM 常量**与 `t32.h` 完全一致（`PROGRAM=0x01/READ=0x02/WRITE=0x04/RW=0x06`；
  `AUTO=0/SOFT=1/ONCHIP=2/HARD=4/MARK=8`）；`hh` 长度字段已修正为含 XX 的全长
  （官方 `index - startindex` 在 XX 之后计算）。
- **断点列表 0x64**：`u16 count` + 13 字节记录与官方完全一致。
- **符号对象流 0x68/0x67**：`0x68` 请求 = `CompactLen(2)` + `[msgsize:u16]` +
  `NM(+NE)` + `XX`（`msgsize = block+6` 与 `T32_QuerySymbolObj` 一致）；响应标签
  `AD/NM/NE/SZ/PR/PT/XX` 全支持（官方注释确认旧版可能不发 XX，我们容忍缺失）；
  `0x67` 与 `T32_GetSymbolFromAddress` 一致。
- **地址翻译 0x37**：`CompactLen(2)` + `[id=0][msgsize][translation]` + A64 地址块。
- **窗口 0x70**：请求长度字节 = `15 + strlen(command)`、`[requested][offset][print_code]`
  + 命令文本，与 `T32_GetWindowContent` 逐字节一致（钳制见偏差 6）。
- **Lua 0xB0**：请求逐字节一致（`OUTBUFFER[10]=mode`、`[11]=保留、文件名从 `[12]`，
  无 NUL；`12 + fname + input`；错误只读状态字节，见偏差 5）。
- **控制命令**：`reset_cpu`=`0x74/0x11`、`stop_practice`=`0x72/0x00`、
  `get_practice_state`=`0x72/0x03` 与官方一致；`go`/`break_`/`step` 走 PRACTICE
  命令路径（`execute("Go")` 等），与官方专用子命令 `GO=0x51`/`BREAK=0x52`/
  `STEP_SINGLE=0x50` 等价。
- **消息 0x76**：请求 `Compact(2)`；响应 `[type:u32][text@4]` 与 `T32_GetMessage` 一致。

## 4. 未决项（需真机验证）

以下行为在 R.2023.02 未有文档直接证据，已按最合理的官方语义实现并标注：

- **`PRINT &<name>` 的输出格式**：按 PRACTICE 惯例 `<name>=<value>` 解析；若真机
  格式不同（如 `<name> = <value>` 带空格、或带前缀），解析器需适配（解析点在
  `tools/practice.rs::macro_value`）。
- **`GETMSG` 返回文本是否带消息代码前缀**：官方 `T32_GetMessage` 的 text 与
  type 分离，我们按纯文本处理。
- **错误响应 payload 的文本语义**：除 0x72/0x04/0x05（结构化，官方明确）与 lua
  （官方明确不看）外，其余命令错误时官方客户端只读 errno；我们保留 payload
  文本提取作为 detail（对 LLM 有信息量），若真机发现乱码需按家族收窄。
- **`T32_Stop` 的成功语义存在两处官方措辞差异**：`api_remote_c.pdf` 明言
  "Returns: 0 or 1 for ok"，而 `hremote.c:653` 头注释写 "Return: int 0 or
  Number of Error"。本次按 pdf 语义接受 `status ≤ 1`；若真机 `stop_practice`
  返回 >1，需回头复核该裁决。
- **`trace_state_name` 的 0..3 名称**（switched off/armed/triggered/recording
  ended）为分析器状态惯例，非官方逐字文本。

## 5. 文档与注释修订

- `docs/protocol-spec.md`：§3.2 删除不存在的 `0x84/0x85`（`TRACE_STATE_64`/
  `TRACE_READ_64`）；§3.2.1 的 0x82/0x83 段按官方布局改写（u32、16 字节、
  start 补码语义）；0xB0 段纠正"无保留字节"（官方 `OUTBUFFER[11]` 保留字节
  随消息发送）并注明错误只读状态字节。
- `docs/tool-spec.md`：trace 两工具改 0x82/0x83 与 u32 字段；`get_state` 状态表
  改官方标签；`get_practice_macro` 改为 PRINT+GETMSG 机制并冻结新错误消息。
- `src/rcl/op.rs` 头部注释：`BufferSize` 从"eight-byte"纠正为 `u32`（4 字节）；
  移除 `T32_GetTraceState64`/`ReadTrace64` 命名。

## 6. 验证

- 修复均按项目规范 TDD：测试先行（RED）→ 最小实现（GREEN）→ 全量门禁。
- `cargo test`：42 个测试套件全绿；`cargo clippy --all-targets -- -D warnings`、
  `cargo fmt --check` 通过。
- 涉及测试：`tools_trace`、`rcl_loopback`、`e2e_tools`、`model_objects`、
  `model_tracerecord`、`tools_window`、`tools_lua`、`tools_control`、
  `tools_practice`、`tools_connection`、`tools_composite`、`mcp_contract`、
  `rcl_op`、`tools_breakpoint`、`tools_register`、`tools_symbol_variable`。
- 真机联调（`T32_INTEGRATION=1 cargo test --test integration_t32 -- --ignored`）
  仍建议在目标真机 R.2023.02 环境执行一次，重点覆盖 §4 未决项。