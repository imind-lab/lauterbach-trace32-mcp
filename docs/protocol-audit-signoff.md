# 接收文档（Sign-Off）— R.2023.02 协议核查修复

> 日期：2026-12-08　任务：核查并修复与真实 TRACE32 R.2023.02 的 RCL 协议不兼容
> 技术细节见 `docs/protocol-audit-r2023-02.md`；本文件为签署摘要。

## 1. 任务范围

另一台真机（TRACE32 R.2023.02）报告 RCL 协议不兼容。以本机 R.2023.02 官方
文档与官方客户端源码（`hremote.c`/`t32.h`/`t32nettcp.c`，MD5 与归档一致）
为字节级依据，核查全部 59 个工具所依赖的协议接口并修复发现的所有偏差。

## 2. 交付物

| 类别 | 内容 |
|---|---|
| 代码修复 | 7 项偏差（见 §3），涉及 `rcl/op.rs`、`rcl/status.rs`、`model/{breakpoint,symbol,tracerecord}.rs`、`tools/{trace,connection,practice,window,lua}.rs`、`mcp/instructions.rs`、`schema/{connection,trace}.rs` 等 |
| 测试 | 每个修复先落失败测试（RED→GREEN）；新增/改写覆盖 trace、macro、stop、window 钳制、lua 错误、寄存器/符号名上限 |
| 文档 | `docs/protocol-audit-r2023-02.md`（本任务技术报告）；`protocol-spec.md`/`tool-spec.md` 同步修订 |
| 门禁 | `cargo test`（42 套件）全绿；`cargo clippy --all-targets -- -D warnings` 0 错误；`cargo fmt --check` 通过 |

## 3. 修复摘要（7 项）

1. **trace 读写**：子命令 0x84/0x85 → 官方 0x82/0x83；请求 `[tracetype][0][start:u32][mask:u32][count:u16]`（12 字节 payload）；响应 16 字节 u32 布局；`start` 补码语义。*最可能的不兼容来源。*
2. **状态标签**：`0=down / 1=bootstall(x86) / 2=stopped (Break) / 3=running (Go)`（原自定义 0..3 映射废除）。
3. **T32_Stop**：接受 `status ≤ 1`（pdf："Returns: 0 or 1 for ok"）。
4. **get_practice_macro**：弃用不存在的读取命令，改 `PRINT &<name>` + `T32_GetMessage`（0x76）机制。
5. **lua 错误**：只读状态字节，不把脚本输出 payload 当错误详情。
6. **窗口内容**：服务器 count `≥ requested` 时钳到 `requested-1`（官方客户端同款钳制）。
7. **寄存器名**：上限 15 字节（官方 `T32_MAX_REGNAME`）；附符号名 >64 字节的 `NM` 截断 + `NE` 扩展。

## 4. 真机验收清单（R.2023.02）

在目标真机执行 `T32_INTEGRATION=1 cargo test --test integration_t32 -- --ignored --nocapture`，
重点逐项确认：

| # | 检查项 | 通过标准 |
|---|---|---|
| 1 | `get_trace_state` / `read_trace` | 返回真实 trace 状态与记录；start_record 负数按补码解释正确 |
| 2 | `get_practice_macro` | `PRINT &<name>` 输出格式为 `<name>=<value>`（无空格）；失败时消息可被 `T32_GetMessage` 清走 |
| 3 | `stop_practice_script` | 停止后返回 ≤1 成功；不误报错误 |
| 4 | `get_window_content` | 长输出被钳到 `requested-1`，返回文本无截断乱码 |
| 5 | `get_state` | 状态值与官方表一致（stopped/running/down） |
| 6 | 寄存器读/写、断点、符号、内存 | 与修复前行为一致（回归） |

## 5. 遗留风险（真机验证后才能关闭）

- **PRINT 宏输出格式**（`<name>=<value>` 为本项目假设，解析点 `tools/practice.rs::macro_value`）。
- **T32_Stop 措辞差异**：pdf "0 or 1 for ok" vs `hremote.c` 头注释 "0 or Number of Error"（已按 pdf 实现）。
- **错误响应 payload 文本语义**：0x72/0x04/0x05 与 lua 外，其余命令错误时官方客户端只看 errno；我们保留 payload 文本作为 detail，若真机乱码需按命令族收窄。

## 6. 签署

| 角色 | 姓名/日期 | 结论 |
|---|---|---|
| 实现方 | daniel / 2026-12-08 | 修复完成，门禁全绿 |
| 验收方（真机） | ____ / ____ | 待执行 §4 清单 |

签署条件：§4 清单 6 项全部通过；§5 遗留风险逐项关闭或另立 ticket。