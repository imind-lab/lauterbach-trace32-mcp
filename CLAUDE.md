# CLAUDE.md — lauterbach-trace32-mcp (Rust)

> 项目日期：2026-12-05（以系统日期文件 `determine-date` 为准）

## 项目概述

用 **Rust** 实现 Lauterbach TRACE32 调试器的 **MCP (Model Context Protocol) 服务器**，
提供 62 个工具与 4 类 MCP 资源（docs/skills 目录/skills 单项/hints）的完整调试能力。

- 唯一的 MCP SDK 依赖：**[modelcontextprotocol/rust-sdk](https://github.com/modelcontextprotocol/rust-sdk)**（crate 名 `rmcp`，当前使用 3.12.x）
- TRACE32 侧通过 **Remote API**（`RCL=NETASSIST`，默认 TCP 20000 端口）通信；线协议按 Lauterbach 官方 Remote API 文档在 `src/wire/`、`src/rcl/` 中自行实现

**来源与许可：** 本项目为独立实现，行为依据为 Lauterbach 官方文档与公开
Remote API 资料，未复制第三方实现代码；来源声明见 `NOTICE`，洁净室流程与
相似度审计记录见 `docs/provenance.md`。许可证为 Apache-2.0。

## 功能清单（62 个工具，18 类）

| 类别 | 工具 |
|---|---|
| 连接/实例 | `connect` `disconnect` `ping` `get_state` `get_message` `manage_instances`（按端口 list/connect/disconnect，多实例/AMP） |
| 执行控制 | 运行/中断：`go` `break_`；步进：`step` `step_asm` `step_hll` `step_over`；返回：`go_up` `go_return`；复位：`reset_cpu` |
| PRACTICE | `run_command` `evaluate_function` `run_practice_script` `stop_practice_script` `get_practice_state` |
| Skill 脚本 | `run_skill_script`（从 `--skills` 根运行 `scripts/*.cmm`；`strict` 策略下要求脚本头声明 `"strict": true`） |
| 内存 | `read_memory` `read_memory_typed` `write_memory_typed` |
| 寄存器 | `read_register` `read_all_registers` `write_register` |
| 断点 | `set_breakpoint` `list_breakpoints` `delete_breakpoint` |
| 变量 | `read_variable` `write_variable` |
| 符号 | `query_symbol_by_name` `query_symbol_by_address` |
| PRACTICE 宏 | `get_practice_macro` `set_practice_macro` |
| 复合工具 | 上下文/源码：`snapshot` `get_context` `get_source_location` `evaluate_expression`；栈/代码：`backtrace` `disassemble` `set_breakpoint_at_symbol` `run_until`；符号/检索：`list_functions` `list_global_variables` `search_memory`；内存/系统：`read_string` `dump_memory_formatted` `write_memory` `get_system_info` |
| TRACE32 文档 | `list_trace32_docs` `search_trace32_docs` |
| 外设文件 | `list_per_files` `load_per_file` `per_read_register` |
| trace 分析 | `get_trace_state` `read_trace` |
| 窗口 | `get_window_content` |
| SNOOPer 诊断 | `snoop_pc`（PC 采样 + `SNOOPer.List` 解析，诊断 break_ 停不住的 CPU hang） |
| Lua | `run_lua_script` |
| 地址翻译 | `address_translate` |

**MCP 资源：**
- `trace32://docs/<filename>` — T32 安装目录 `pdf/` 下的官方 PDF 文档（`pdftotext` 文本提取 + MD5 校验的磁盘缓存）
- `trace32://skills` — 已配置 skills 根的技能清单（名称 + 可用脚本；每次读取重新发现）
- `trace32://skills/<name>` — 单个技能的 `SKILL.md` 原文
- `trace32://hints` — 用户提供的调试提示；`--hints` 指向文件时读取文件内容，指向目录时读取该目录下的 `AGENTS.md`

`resources/list` 顺序固定：docs →（配置了 skills 根时）`trace32://skills` → 各 skill（按名字升序）→ hints（最后）；未配置 skills 根时列表与无 skills 版本逐字节一致。

**其他关键行为：**
- 服务器启动时**不**阻塞等待连接（默认实例后台每 5 秒自动尝试连接，失败不退出）；`connect` 工具可随时手动连接
- **多实例/AMP**：`--instance`/`T32_INSTANCES` 声明额外 Remote API 端口（`Config.instances`，默认端口自动排除并去重）；除 `manage_instances` 外每个工具接受可选整数 `instance`（端口 `1..=65535`，省略用默认端口）作为**每次调用**的实例选择器，非法值在发送 RCL 前返回 `ValueError`（`invalid instance: <值> (expected a port number 1-65535)`）；非默认实例首次调用时惰性连接（连接失败回 connect 同款错误），并发首次调用共享一条会话，死会话（连接级错误后关闭）视同空槽、下次调用自动重拨（重拨失败保留原槽）；默认实例空槽仍回 `RuntimeError(not connected)`，不惰性连接，但已关闭的默认会话同样在下次普通调用时重拨；`connect` 的 `port` 在无 `instance` 时兼作选择器，两者冲突 → `ValueError`；`disconnect` 作用于所选实例；`manage_instances` 归 Control 类、不进 strict 白名单，`port` 仅对 connect/disconnect 有意义（`list` 忽略）；`get_system_info.instance.name` 为 `default`（默认端口）或 `instance-<port>`
- **HTTP 传输安全模型**（`--bind`，端点固定 `/mcp`）：默认仍为 stdio；非回环绑定强制非空 token + 至少一个 allow-origin（缺失时合并为单条启动错误，同时点名两个选项与环境变量），`--token`/`--allow-origin` 无 `--bind` 也在启动期报错；token 常量时间比较、每个请求先经 Bearer 中间件（缺失/错误回 401 + `WWW-Authenticate: Bearer`）且不进日志/错误消息；Origin 校验**始终启用**（带 Origin 且不在白名单即拒绝，回环亦然；无 Origin 的 CLI 客户端放行）；allow-origin 只是请求准入校验而非 CORS（不发送 CORS 头、不响应预检，跨源浏览器客户端不可用，仅同源/代理托管页面可用）；具体 IP/回环绑定的 Host 白名单为绑定 IP + `localhost`/`127.0.0.1`/`::1`，`0.0.0.0`/`::` 关闭 Host 校验（公网主机名与部署相关，由 token + Origin 承担防护）；HTTP 会话共享同一实例注册表（每端口一个 RCL 连接槽）；不实现 TLS，公网部署置于 TLS 反向代理之后（保留公网 Host 的代理需改写上游 Host，否则 403）
- 每个工具的错误响应为**结构化 JSON**：`{error, message, suggestion}`，并通过 `isError` 标记返回
- Server instructions 指导 LLM：目标状态码（官方 `T32_GetState` 语义：0=down 1=bootstall 2=stopped 3=running）、地址访问类（`D:`/`P:` 前缀）、复合工具优先等；配置了 skills 根时在 policy 段之后、hints 之前追加固定 Skills 段（指向 `trace32://skills` 与 `run_skill_script`）；配置了额外实例端口时在 Skills 段之后、hints 之前追加固定 Instances 段（列出额外端口、按调用 `instance` 选择与 `manage_instances`）；未配置额外端口时默认文本逐字节不变
- **skills 机制**：`--skills`/`T32_SKILLS` 配置技能根，`T32Server::new` 对每项做 `~/` 展开；资源与 `run_skill_script` 每次调用都用 `config.skills` 现构造 `SkillCatalog`，运营中途增删立即可见；技能名/脚本名仅限 `[A-Za-z0-9_-]`，目录与脚本经 canonicalize 保证不逃逸出根（`SKILL.md` 符号链接逃逸按不存在处理）；资源错误固定为 `no skills are configured` / `Unknown resource URI: <uri>` / `skill '<name>' is not configured` / `skill '<name>' is not readable: <error>`
- 复合工具内部"优雅降级"：部分子操作失败时返回 `null`/空集合而非整调用失败
- **PRACTICE 宏读取经生成脚本**：R.2023.02 单行命令通道不替换宏引用（真机验证），`get_practice_macro` 用临时 CRLF 读脚本轮询消息行；宏名仅限字母/数字/`_`（注入防护）
- **`run_practice_script` 自动 LF→CRLF**：T32 对 LF-only 脚本解析错乱（真机验证），工具检测裸 `\n` 后执行 `%TEMP%` 的 CRLF 副本；中止脚本报 `script aborted: …` 并发 `ENDDO` 清理残留 PRACTICE 栈帧
- **`T32_GetMessage`（0x76）为当前行语义**（非 FIFO pop；真机验证），裸 `PRINT` 为官方清行手段
- **跨核寄存器语义**（真机验证，双核 Cortex-A53）：窗口寄存器经 `CO` 标签按核读写（带 `ID` 标签反而回垃圾值 0，按名读不得携带）；SPR 访问类表达式 `d.l/d.q(spr:…)` 跟随 PowerView 焦点、`CO` 无效，显式 `core` 由 `switch_core_focus`/`restore_core_focus` 用 `CORE()`/`CORE <n>.` 切换并恢复；核号超范围回 FN2/status 91（`T32_ERR_READREGOBJ_MAXCORE`）→ 核范围建议；`get_context` 始终读焦点核（忽略 `core`）
- **API 状态码 16 = `T32_ERR_STD_BUSERROR`**（真机验证）：读未映射地址回 code 16 空 detail 且连接健康，建议文案指明"勿重连、在映射区内读"，与 code 4（RESET）同为专用建议特例
- **`break_` 有界重试 + 停机专属信封**（bug #11）：`Break` 被 "target running" 类拒绝（bug #8 真机观测的瞬态拒绝）时重试至多 3 次、间隔 100 ms（与 run_until 超时分支共用常量）；其他错误立即失败。持续拒绝（退化链路上核不响应停机）时 message 改写为 `halt was rejected while the target is running: …`，建议为重试/查 get_state/用 `snoop_pc` 采样实际执行地址（SNOOPer PC 模式确认 hang）/断电重启/SYStem.Up——绝不命中"先调 break_"模式
- `get_system_info` 为**结构化系统状态**：`instance`/`core`/`state`/`state_name`/`state_line`，可选 `include_registers` 全寄存器快照；`instance` 报告所选端口，`name` 为 `default`/`instance-<port>`；`snapshot.system_info` 仍为三字段子集
- 工具注解：`tools/list` 按执行策略分类（`policy::class_of`）为全部工具声明
  `ToolAnnotations`——Read 类只读/幂等，Control/Write/Practice 类保守标记
  destructive；`openWorldHint` 恒为 false
- 真机验证方法与结论（2026-12-15 第十四轮：目标恢复 up 态，62 工具全量 harness（含真实写入）59 PASS/5 已知契约错误/1 SKIP 无回归；`snoop_pc` 首次拿到运行态双核 PC 样本并补上解析，`break_` 一次成功；随后 16000 字节 `SNOOPer.List` 读取触发 T32 崩溃（PODBUS 会话锁，需给 PowerDebug 断电）；T32 恢复后补测：up 态 `run_command Data.LOAD.Elf ... /NoCODE` 69.5 ms 成功（§20.3 挂起未复现）、运行态 `snoop_pc` 38 条记录 `fields` 映射在线通过，最小 bring-up CMM 下 62 工具 harness 为 61 PASS/3 已知契约错误/1 SKIP 无超时（完整板级脚本因 OCM/全量加载 bus error 仍不稳定）；2026-12-15 第十三轮：`snoop_pc` down 态真机通过，62 工具 down 态 harness 无回归；目标物理层仍不通，up 态复验顺延；2026-12-14 复验：61 个工具中 60 个真机通过，`run_lua_script` 受无 Lua 的 T32 构建限制；`run_skill_script` 经 strict 探针真机走通；板卡 down 态下目标类工具的结构化错误语义亦已覆盖）见 `docs/live-verification-report.md`
- 工具结果：JSON 对象结果在 text 块之外同时携带 MCP `structuredContent`
  （两者同源，text 逐字节不变；非对象 JSON、纯文本与错误结果不带）

## 技术栈与依赖

- Rust **edition 2024**（本机工具链 rustc 1.100.1，`rust-version = "1.100"`）
- `rmcp` 3.12（官方 MCP Rust SDK，stdio（默认）或 Streamable HTTP（`--bind`）transport）；生产依赖启用 `transport-io` 与 `transport-streamable-http-server`，dev-dependencies 额外启用 `client` 与 `transport-streamable-http-client-reqwest`，供集成测试经 duplex 管道/HTTP 驱动进程内真实 MCP 客户端（compat/e2e/mcp/resources/http_transport 等契约测试；Task 15 ledger 裁定批准的 dev-only 例外）
- `axum` 0.8（Streamable HTTP 监听；`http1` + `tokio`，不启用默认特性）
- `tokio`（async runtime，`rt-multi-thread` `macros` `io-util` `net` `time` `sync`）
- `serde` / `serde_json`（工具 schema 与结果序列化）
- `clap`（命令行 CLI，derive 模式）
- `thiserror`（错误类型）
- `tracing` / `tracing-subscriber`（结构化日志，`-v`/`-vv` 控制级别）
- `md-5`（PDF 文本缓存的 MD5 校验）
- `regex`（脚本头部 `pattern` 参数声明的编译与锚定校验）
- `base64`（`run_lua_script` 的 input/output 信封编解码）
- `capstone`（AArch64 指令解码，`disassemble` 的 `text` 字段；`arch_arm64` + `full` features）

## 目录结构

```
src/
  main.rs          # CLI 入口：解析参数/环境变量，初始化 stderr 日志，按 `--bind` 启动 stdio 或 Streamable HTTP MCP 服务
  lib.rs           # 模块导出（集成测试经 lib target 访问内部模块）
  config.rs        # 服务器配置（CLI + 环境变量，见下表）
  skills.rs        # 技能发现（SKILL.md/scripts）、路径包含性校验与清单渲染
  wire/            # Remote API 线协议编解码（无状态，除字节流缓冲外）
    cursor.rs      #   越界检查的 Reader/Writer（小端）
    frame.rs       #   TCP 帧头 [u32 len][u32 type] + 8 字节对齐 + 流式解码
    packet.rs      #   RCL 请求信封（Compact/CompactLen/Long16/Raw）与响应布局
    udp.rs         #   NETASSIST 握手、分片编号、重组
  rcl/             # 类型化 RCL 客户端与传输层
    transport.rs   #   TCP/UDP 套接字、握手、单请求/响应与超时
    op/            #   RclClient 按操作域拆分（mod.rs 保留核心事务、常量与公开重导出）
      mod.rs       #   RclClient 字段、请求-响应事务、超时/取消保护、next_id/chunk_len 等
      memory.rs    #   内存读写
      practice.rs  #   PRACTICE 执行/求值/停止/状态
      register.rs  #   寄存器读写
      breakpoint.rs # 断点设置/列表/删除
      symbol.rs    #   符号查询
      variable.rs  #   变量读写
      trace.rs     #   trace 状态与读取
      window.rs    #   窗口内容
      lua.rs       #   Lua 执行
      translate.rs #   地址翻译
      session.rs   #   ping / target_state / reset_cpu / message 等会话与消息操作
    status.rs      #   TargetState 与状态码→类型化错误映射
  model/           # 与目标状态无关的模型与编解码
    address.rs     #   地址语法 [access:][machine:::][space::]value 与 A32/A64 块
    register.rs    #   寄存器对象与按名读取参数块
    breakpoint.rs  #   断点对象、类型/实现枚举与固定显示文本
    symbol.rs      #   符号查询请求/响应
    variable.rs    #   变量与 PRACTICE 宏对象编解码
    practice.rs    #   T32_ExecuteFunction 结果类型码解码
    tracerecord.rs #   trace 记录位组解码（mask → 命名字段）
    aarch64.rs     #   SPR 表 / FP→X29 别名 / Register(NAME) 解析
    script_header.rs # PRACTICE 脚本头部解析、声明式参数校验与 DO 参数行渲染
  error/
    mod.rs         #   Error 层级、错误类别名、Remote API 状态码映射
    suggestion.rs  #   按消息模式与错误类别生成可操作建议
  util/
    hex.rs         #   hex dump、hex 编解码、ASCII 渲染、parse_int
    typed.rs       #   类型化内存读写（宽度、字节序、范围检查）
    pdf.rs         #   pdftotext 提取 + MD5 校验 + 原子写缓存
  catalog/         # 62 个工具的单一有序元数据源（ToolSpec 同时给出声明、策略类别与 handler）
    mod.rs         #   ToolSpec / all() / class_of()
                   #   17 个类别文件，各导出 specs() -> Vec<ToolSpec>：
    connection.rs
    execution.rs
    memory.rs
    register.rs
    breakpoint.rs
    variable.rs
    symbol.rs
    practice.rs
    skills.rs
    control.rs
    manage.rs
    composite.rs
    trace.rs
    window.rs
    snoop.rs
    lua.rs
    translate.rs
  schema/          # 由 catalog 派生的工具 JSON Schema 构建（instance 选择器、input schema、策略注解）
    mod.rs         #   all() / input_schema / with_instance_selector / annotations
  tools/           # 工具 handler、参数取值、从 catalog 派生的分派注册表与实例注册表
    args.rs        #   Args 类型化取值
    mod.rs         #   ToolContext / ConnectedClient / connected() / ToolOutput / registry()
    instance.rs    #   每端口 ClientSlot / InstanceRegistry（注册表、惰性连接）
    manage.rs      #   manage_instances（按端口 list/connect/disconnect）
    policy.rs      #   执行策略分类与门控（unrestricted/readonly/strict；class_of 委托 catalog）
    composite/     #   复合工具按领域拆分（mod.rs 保留共享常量与重导出）
      mod.rs
      context.rs   #     get_context / get_source_location / evaluate_expression / get_system_info
      stack.rs     #     backtrace / disassemble / run_until
      memory.rs    #     read_string / dump_memory_formatted / search_memory
      symbols.rs   #     list_functions / list_global_variables
      snapshot.rs  #     snapshot
    register/      #   寄存器工具按职责拆分（mod.rs 保留常量与重导出）
      mod.rs
      codec.rs     #     寄存器值与对象编解码
      probe.rs     #     单元与 AArch64 探针（含瞬态错误判定与缓存）
      focus.rs     #     核焦点读取/切换/恢复
      read.rs      #     read_register / read_all_registers 与回退
      write.rs     #     write_register
    practice/      #   PRACTICE/脚本/宏工具按职责拆分（mod.rs 保留常量与重导出）
      mod.rs
      commands.rs  #     run_command / evaluate_function
      script.rs    #     脚本读取/准备、CRLF 副本与超时
      messages.rs  #     消息类型位与脚本中止扫描
      runner.rs    #     run_practice_script 与共享脚本运行器（含 LF→CRLF、中止清理）
      macros.rs    #     get_practice_macro / set_practice_macro
    skills.rs      #   run_skill_script（技能解析 + strict 头部门控）
    control.rs     #   reset_cpu / stop_practice_script / get_practice_state
    trace.rs       #   get_trace_state / read_trace
    window.rs      #   get_window_content
    snoop.rs       #   snoop_pc（SNOOPer PC 采样诊断 CPU hang）
    lua.rs         #   run_lua_script
    translate.rs   #   address_translate
  mcp/
    server.rs      #   ServerHandler：工具分派、实例注册表/连接槽、错误包装
    http.rs        #   Streamable HTTP 传输：rmcp 服务 + axum 监听、Bearer 中间件、Origin/Host 校验
    resources.rs   #   trace32://docs、trace32://skills[/<name>] 与 trace32://hints
    instructions.rs #   server instructions 基础文本 + policy/Skills/Instances 段 + hints 追加
tests/
  cli.rs                    # CLI 默认值/覆盖/非法值
  wire_cursor.rs            # 字节游标边界
  wire_frame.rs             # TCP 帧编解码与流式缓冲
  wire_packet.rs            # RCL 请求/响应信封字节向量
  transport_loopback.rs     # TCP/UDP 传输回环握手与超时
  rcl_op.rs                 # 请求 id、分块、状态码映射等纯逻辑
  rcl_loopback.rs           # RclClient 各操作的脚本化回环测试
  model_address.rs          # 地址解析/序列化往返
  model_tracerecord.rs      # trace 记录位组解码
  model_objects.rs          # 断点/符号/变量/宏对象字节向量
  model_practice.rs         # evaluate_function 结果类型码
  model_register.rs         # 寄存器对象编解码与 AArch64 回退
  model_script_header.rs    # 脚本头部解析/校验/渲染契约（接口版本与参数声明）
  skills.rs                 # 技能发现/脚本包含性/清单渲染契约
  util_hex.rs               # hex/ASCII/dump/parse_int/expand_tilde
  util_typed.rs             # 类型化内存读写
  util_pdf.rs               # PDF 缓存（注入假 pdftotext）
  error_contract.rs         # 错误 JSON 形状、类别名、状态映射、建议
  schema_contract.rs        # 62 个工具声明对照冻结契约
  catalog_contract.rs       # 工具目录单一来源契约（62 唯一工具，顺序与 schema/registry/policy 一致）
  compat_contract.rs        # 外部契约回归网（工具名/参数/资源/固定文本）
  mcp_contract.rs           # MCP 初始化握手、tools/list、分派错误、instructions
  resources_contract.rs     # docs/skills/hints 资源（真实进程内 MCP 客户端）
  mcp_http.rs               # HTTP 传输纯函数（Bearer 解析、rmcp Origin/Host 配置映射）
  http_transport.rs         # HTTP 端到端（真实 rmcp 客户端：token/Origin/进程级 --bind、多会话共享实例注册表、--instance）
  tools_instances.rs        # 多实例：注册表/按调用选择/惰性连接/失败重连保留会话/manage_instances（回环）
  tools_connection.rs       # 连接/执行工具与 Args/registry
  tools_disasm.rs           # AArch64 解码辅助纯函数（is_aarch64_cpu/decode_block）
  tools_memory.rs           # 内存工具纯结果构造与类型化辅助
  tools_register.rs         # 寄存器工具纯辅助
  tools_breakpoint.rs       # 断点工具纯辅助 + set_breakpoint_at_symbol 回环
  tools_symbol_variable.rs  # 变量/符号工具 + registry/未连接契约
  tools_practice.rs         # PRACTICE/宏工具（回环 + 固定文本）
  tools_skills.rs           # run_skill_script（回环 + 严格门控/参数校验固定文本）
  tools_composite.rs        # 复合工具纯辅助与优雅降级（回环）
  tools_trace.rs            # trace 工具（回环 + 冻结形状）
  tools_control.rs          # 目标控制工具（回环 + 未连接契约）
  tools_window.rs           # get_window_content（回环 + 布局）
  tools_snoop.rs            # snoop_pc（回环：SNOOPer 命令序列 + 宽容解析 + 契约）
  tools_lua.rs              # run_lua_script（回环 + 约束）
  tools_translate.rs        # address_translate（回环 + 三方向）
  tools_policy.rs           # 执行策略分类表/严格白名单/门控纯函数契约
  tools_docs.rs             # 文档工具（回环，验证不发 RCL 请求）
  tools_peripheral.rs       # PER 工具（回环，验证列表不发 RCL 请求）
  e2e_tools.rs              # 62 工具全栈端到端（进程内 rmcp + 回环 mock T32；含 manage_instances 生命周期）
  smoke.rs                  # 二进制帮助/EOF 干净退出/日志走 stderr
  smoke_stdio.rs            # 真实 stdio MCP 握手 + tools/resources 列表
  integration_t32.rs        # #[ignore] 真机/模拟器联调（需 T32_INTEGRATION=1）
  live_probe.rs             # #[ignore] 硬件行为探针：宏机制/符号加载/断点清理/skill 脚本等（需 T32_INTEGRATION=1）
  live_t32.rs               # #[ignore] 62 工具全量真机 harness（T32_LIVE_WRITES=1 开启真实写入；T32_SETUP_CMM=<board.cmm> 先跑板级脚本）
```

## 配置（CLI / 环境变量）

| CLI | 环境变量 | 默认 | 说明 |
|---|---|---|---|
| `--host`/`-H` | `T32_HOST` | `localhost` | TRACE32 主机 |
| `--port`/`-p` | `T32_PORT` | `20000` | Remote API 端口 |
| `--instance` | `T32_INSTANCES` | 无 | 额外实例 Remote API 端口（可重复；环境变量为逗号分隔；与默认端口合并去重，0 或非 u16 为配置错误） |
| `--protocol` | `T32_PROTOCOL` | `TCP` | `TCP` 或 `UDP` |
| `--timeout` | `T32_TIMEOUT` | `60.0` | 连接超时（秒，最小 0.1） |
| `--execution-policy` | `T32_EXECUTION_POLICY` | `unrestricted` | `unrestricted`（全量 62 工具）/ `readonly`（仅读类）/ `strict`（被动白名单）；tools/list 过滤 + dispatch 门控，拒绝返回 `PolicyError`（见 §执行策略） |
| `--t32-dir` | `T32SYS` | `~/t32` | TRACE32 安装目录（含 `pdf/`、`*.per`） |
| `--hints` | `T32_HINTS` | 无 | 提示文件或目录（目录读取其中的 `AGENTS.md`） |
| `--skills` | `T32_SKILLS` | 无 | 技能根目录（可重复；`T32_SKILLS` 为平台路径列表；每项在服务器构造时展开 `~/`） |
| `--cache-dir` | `T32_CACHE_DIR` | `~/.cache/lauterbach-trace32-mcp` | PDF 文本缓存目录 |
| `--bind` | `T32_BIND` | 无 | `IP:PORT`；设置后以 MCP Streamable HTTP 在 `/mcp` 提供服务，未设置走 stdio |
| `--token` | `T32_TOKEN` | 无 | HTTP 每个请求要求的 Bearer token（首尾空白修剪，修剪后为空视为未配置；但 CLI 显式传入的空白 token 仍算"已提供"，会触发"需要 --bind"的启动错误而非静默走 stdio）；非回环绑定必填；不进日志/错误消息 |
| `--allow-origin` | `T32_ALLOW_ORIGINS` | 无 | HTTP Origin 准入校验放行的 Origin（非 CORS；可重复；环境变量为逗号分隔）；每条必须为 `http(s)://host[:port]` 形（无 scheme、非数字/越界端口、userinfo 条目启动期报配置错误——rmcp 会静默丢弃或把它们当作任意端口匹配；`host:*` 与 IPv6 字面量合法）；非回环绑定至少一个 |
| `-v` | — | off | 日志详细度（可重复 `-vv`） |

命令行优先于环境变量，环境变量优先于默认值；环境变量值统一做首尾空白修剪（空白即视为未设置）；`~/`（及 Windows 式 `~\\`）在服务器构造时展开。
`--token`/`--allow-origin` 仅适用于 HTTP 传输：未配置 `--bind` 时在启动期报错。

## 常用命令

```bash
cargo build                     # 构建（release 用 --release）
cargo run -- -v                 # 直接以 stdio MCP 服务器运行（连 localhost:20000）
cargo test                      # 单元 + 集成测试（协议/模型/工具契约/CLI/冒烟，无需真实硬件）
cargo clippy --all-targets -- -D warnings  # 静态检查（提交前必须通过）
cargo fmt --check               # 格式检查
python3 scripts/check_licenses.py  # 依赖许可证门禁（无需 cargo-deny）
python3 scripts/package_release.py --self-test  # 发布打包脚本自测（命名表/归档成员/校验和/notes 提取）

# 依赖变更后重新生成第三方声明
python3 scripts/generate_third_party_notices.py

# 可选：真机/模拟器联调（默认 #[ignore]，常规 cargo test 不触碰硬件）
T32_INTEGRATION=1 cargo test --test integration_t32 -- --ignored --nocapture

# 可选：62 工具全量真机 harness（需运行中的 T32；真实写入与板级脚本可选）
T32_INTEGRATION=1 T32_LIVE_WRITES=1 T32_SETUP_CMM=D:/board.cmm \
  cargo test --test live_t32 -- --ignored --nocapture

# 可选：发布二进制端到端验证（MCP 握手/工具列表/真机调用/退出语义）
cargo build --release && python3 scripts/release_verify.py

# 可选：交叉编译自包含 Linux(musl)/Windows(gnu) 二进制（zig 工具链；
# 前置、wrapper 脚本与机制说明见 docs/cross-compile.md；.cargo/config.toml 为本机配置，不提交仓库）
CC_x86_64_unknown_linux_musl=muslcc AR_x86_64_unknown_linux_musl="zig ar" \
  cargo build --release --target x86_64-unknown-linux-musl
CC_x86_64_pc_windows_gnu=wincc AR_x86_64_pc_windows_gnu="zig ar" \
  cargo build --release --target x86_64-pc-windows-gnu
```

注册到 Claude Code（示例）：

```bash
claude mcp add --transport stdio lauterbach-trace32 \
  --env T32_HOST=localhost --env T32_PORT=20000 --env T32SYS=~/t32 \
  -- cargo run --manifest-path /path/to/lauterbach-trace32-mcp/Cargo.toml
```

## 开发流程（强制：规范驱动 + 测试驱动）

本项目**必须**采用规范驱动编程（Spec-Driven Development）与测试驱动开发（TDD）：

1. **规范先行（Spec）**：动手写实现前，先明确行为规范——
   - 工具行为以 `docs/tool-spec.md` 为准，线协议以 `docs/protocol-spec.md` 为准，
     `docs/spec.md` 是架构索引与测试策略；三者与 Lauterbach 官方文档、真实
     TRACE32 行为共同构成依据；
   - 新工具/新功能先落设计：JSON Schema、结果形状、错误映射、与行为规范的行文对照，写入实现处注释或本文件后，再开始编码；
   - 规范有歧义处，先对照 TRACE32 Remote API 文档与真实 T32 行为确认，不得凭猜测实现。
2. **测试先行（Red）**：先写失败测试。协议编解码、hex/地址解析、dump 格式化、错误映射、字节序处理等纯逻辑**必须有**单元测试；先用 `cargo test` 确认测试失败（红）。
3. **最小实现（Green）**：写最小实现使测试通过，不引入未要求的特性（绿）。
4. **重构（Refactor）**：在测试保护下消除重复、整理结构、补注释。
5. **提交门槛**：任何行为变更必须伴随测试变更，并同步更新 `CHANGELOG.md` 的
   `[Unreleased]`（Added/Changed/Fixed 按 Keep a Changelog 语义归类）；`cargo test`
   全绿 + `cargo clippy --all-targets -- -D warnings` + `cargo fmt --check`
   三者通过才算任务完成。

> 例外：依赖真实 TRACE32 硬件的行为（连接握手、`run_until` 轮询等）不纳入自动化测试，需在真实 TRACE32 环境单独联调（与 `docs/spec.md` 的测试策略一致）；协议/模型/格式化等纯逻辑由函数级契约测试覆盖，项目未使用 trait/mock 抽象。

## Git 提交规范（强制）

1. **提交身份固定**：author 与 committer 一律为 `daniel <ant8090@gmail.com>`（本机 git 全局配置已固定；不要用 `--author`/`--committer` 覆盖）。
2. **禁止 `Co-Authored-By` trailer**：任何提交信息不得包含 `Co-Authored-By: Claude Code <noreply@anthropic.com>`（或其他 AI 署名）。GitHub Contributors 统计以提交历史中的 author/co-author 为准，混入后 Contributors 会残留 AI 身份且无法从网页清除，只能重写历史。若外部会话/工具添加了此类 trailer，需要按第 4 条重写历史并 force-push 清除。
3. **提交信息规范**：一行主题，使用 `feat:`/`fix:`/`docs:`/`test:`/`build:`/`refactor:` 前缀；有需要时正文换行说明动机；**不附加任何署名 trailer**。
4. **历史清理**：改写共享分支历史与 force-push 必须事先获得用户明确同意。清理 `Co-Authored-By` trailer 的标准流程：
   `git filter-branch -f --msg-filter 'sed "/^Co-Authored-By: Claude Code <noreply@anthropic.com>$/d"' -- main`
   随后 `git push --force-with-lease origin main`，并清理本地残留：
   `git update-ref -d refs/original/refs/heads/main`、`git reflog expire --expire=now --all`、`git gc --prune=now`。
   完成后验证：`git log --format='%an <%ae> | %an <%ae>'` 全部为 `daniel <ant8090@gmail.com>`，且远程历史中无 trailer 残留。

## Rust 开发规范（本项目遵循）

1. **类型化建模**：目标状态、断点类型/实现、内存类型、字节序等一律用 Rust `enum` + 显式 `FromStr`/`Display`，不做字符串散养
2. **错误处理**：`thiserror` 定义层级化错误；`Error` 携带稳定的错误类别名，错误响应统一为 `{error, message, suggestion}` JSON，越界/缺参等用 `Error::InvalidArgument` 返回 `isError`
3. **异步并发**：`tokio`；每个工具调用在独立 task 中执行；对阻塞型操作（`pdftotext`）用 `spawn_blocking`；共享连接按实例端口放在 `InstanceRegistry` 的连接槽（`Arc<Mutex<Option<RclClient>>>`）中做互斥（每个实例单连接天然串行），registry 锁只用于取/建槽且不跨 RCL 等待
4. **工具定义与分派解耦**：新工具在 `src/catalog/<category>.rs` 添加一个 `ToolSpec`（名称/描述/参数属性/必填项、策略类别与 handler），并在 `src/tools/` 实现 handler；`src/schema/` 的工具声明、`tools::registry()` 与 `tools::policy::class_of()` 均由 `src/catalog/` 派生，不再手工维护平行清单
5. **优雅降级**：复合工具（`get_context`/`snapshot`/`backtrace` 等）子操作失败只置该字段为 null，不失败整个调用
6. **测试**：协议编解码、hex/address 解析、dump 格式化等纯逻辑必须有单元测试；依赖真实硬件的路径（握手、轮询）不纳入自动化测试，需真实环境联调；项目未使用 trait/mock 抽象
7. **无第三方魔法**：协议层仅用 `tokio` + `std`，不依赖未维护的 T32 crate
8. **洁净室与来源**：不得从任何第三方实现复制代码/注释；行为依据只取官方文档、`docs/tool-spec.md`、`docs/protocol-spec.md` 与真实观测；来源与审计记录维护在 `docs/provenance.md`

## 行为依据

- 工具行为契约：`docs/tool-spec.md`（入参、结果形状、错误语义、固定文本）
- 线协议契约：`docs/protocol-spec.md`（帧、请求信封、对象布局、状态码）
- 架构索引与测试策略：`docs/spec.md`
- 多实例行为：`docs/tool-spec.md` §实例选择与 §`manage_instances`（按调用端口、惰性连接、connect port/instance 对齐、结果形状）
- 外部资料：Lauterbach 官方 `api_remote_c.pdf`、`app_remote_control.pdf`、`help.t32`、官方 C API 源码（仅行为参考）
- TRACE32 端需启用：`RCL=NETASSIST`、`PACKLEN=1024`、`PORT=20000`（config.t32）
