# SPEC — lauterbach-trace32-mcp 架构索引

> 版本：2026-12-05
>
> 本文件是**架构索引与测试策略**，不再重复逐工具行为条款。行为契约以
> [`docs/tool-spec.md`](tool-spec.md)（工具层）与
> [`docs/protocol-spec.md`](protocol-spec.md)（线协议层）为准；两者均以
> Lauterbach 官方文档与公开 Remote API 资料为依据。项目采用规范驱动 +
> 测试驱动开发，流程与提交门槛见 `CLAUDE.md`。

## 1. 目的与权威链

用 Rust 实现 Lauterbach TRACE32 调试器的 MCP 服务器，对外提供 62 个工具与
MCP Resources（`trace32://docs`、`trace32://skills[/<name>]`、`trace32://hints`）。行为依据按优先级：

1. `docs/tool-spec.md` —— 工具入参、成功结果 JSON、错误语义、固定文本、降级规则；
2. `docs/protocol-spec.md` —— RCL 线协议字节布局、握手、请求/响应、对象编码；
3. Lauterbach 官方资料（`api_remote_c.pdf`、`app_remote_control.pdf`、`help.t32`、
   官方 C API 源码，仅作行为参考）与真实 TRACE32 联调结果；
4. `docs/message-channel-audit.md` —— 脚本消息通道（`T32_GetMessage`）审计：
   官方类型表、中止位判定与 FIFO 风险逐项结论（从属于第 3 项，以官方文档与
   真机观测为准）。

规范有歧义时，先对照官方资料或真实 T32 行为确认，不得凭猜测实现；无法对齐的
偏差记录在实现注释与 `docs/provenance.md`。

## 2. 范围

- **62 个 MCP 工具**，单一有序声明在 `src/catalog/`（`ToolSpec` 携带声明、策略类别与 handler），由 `src/schema/` 投影为声明形状，实现在 `src/tools/`；
- **MCP Resources**：`trace32://docs/<filename>`、`trace32://skills`、
  `trace32://skills/<name>`、`trace32://hints`（`src/mcp/resources.rs`，
  技能发现与路径校验在 `src/skills.rs`）；
- **MCP 传输**：默认 stdio；`--bind IP:PORT` 时切换为 Streamable HTTP（端点固定
  `/mcp`，可选 Bearer token 与 Origin 白名单）的 MCP 服务进程；TRACE32 侧经
  Remote API（TCP/UDP，默认 `localhost:20000`）通信；
- 唯一 MCP SDK 依赖 `rmcp` 3.12.x；协议层仅用 `tokio` + `std`；HTTP 监听由
  `axum` 0.8 承载。
- `rmcp` 的生产依赖启用 `transport-io` 与 `transport-streamable-http-server`，
  dev-dependencies 额外启用 `client` 与
  `transport-streamable-http-client-reqwest` 供进程内 MCP 资源/HTTP 端到端测试
  使用（dev-only 例外，经 Task 15 ledger 裁定批准）。

## 3. 模块布局

| 模块 | 职责 | 关键类型/入口 |
|---|---|---|
| `src/main.rs` | CLI 入口：配置解析、stderr 日志、按 `--bind` 启动 stdio 或 Streamable HTTP 服务 | `main`, `log_level` |
| `src/lib.rs` | 库导出，供集成测试访问内部模块 | `config` `wire` `rcl` `model` `error` `util` `catalog` `schema` `tools` `mcp` |
| `src/config.rs` | CLI/环境变量优先级、默认值、超时钳制 | `Cli`, `Config`, `Protocol` |
| `src/skills.rs` | 技能发现、路径包含性校验、脚本解析与清单渲染 | `SkillCatalog`, `Skill`, `valid_name` |
| `src/wire/` | 无状态线协议编解码 | `Reader`/`Writer`, `Frame`/`FrameDecoder`, `Request`/`Response`, `udp` |
| `src/rcl/` | 类型化 RCL 客户端与传输；`rcl/op/` 子模块按操作域拆分 `RclClient`（`mod.rs` 保留客户端结构、核心事务与共享常量/辅助类型，并声明私有子模块 `breakpoint` `lua` `memory` `practice` `register` `session` `symbol` `trace` `translate` `variable` `window`；各操作域的实现是子模块中 `RclClient` 的固有方法，常量/辅助函数由 `mod.rs` 导出） | `Transport`, `RclClient`, `TargetState`, `status_error` |
| `src/model/` | 与目标状态无关的模型与对象编解码 | `Address`, `Register`, `Breakpoint`, `Symbol`, `decode_eval_result`, SPR 表 |
| `src/error/` | 错误层级、类别名、状态码映射、建议生成 | `Error`, `ApiFamily`, `ToolErrorPayload` |
| `src/util/` | 纯函数与本地文件辅助 | `hex_dump`/`parse_int`, `encode_typed`/`decode_typed`, `PdfCache`, `expand_tilde` |
| `src/catalog/` | 62 个工具的单一有序元数据源（17 个类别文件各导出 `specs()`；`ToolSpec` 同时携带名称/描述/参数属性/必填项、策略类别与 handler） | `ToolSpec`, `catalog::all()`, `catalog::class_of()` |
| `src/schema/` | 由 catalog 派生的工具 JSON Schema 构建：注入共享 `instance` 选择器、生成 input schema、按策略类别计算 `ToolAnnotations` | `schema::all()` |
| `src/tools/` | 工具 handler、参数取值、从 catalog 派生的分派注册表、执行策略门控与实例注册表；`composite/`、`register/`、`practice/` 为按职责拆分的目录模块（见下） | `ToolContext`, `ConnectedClient`, `ToolOutput`, `ToolDef`, `registry()`, `InstanceRegistry`, `ClientSlot` |
| `src/tools/composite/` | 复合工具 handler：`context`（上下文/源码/系统信息）、`stack`（栈/反汇编/`run_until`）、`memory`（字符串/格式化 dump/搜索）、`symbols`（函数/全局变量列表）、`snapshot`；`mod.rs` 保留共享常量与重导出 | `get_context`, `backtrace`, `search_memory`, `snapshot` |
| `src/tools/register/` | 寄存器工具：`codec`（寄存器值/对象编解码）、`probe`（单元与 AArch64 探针）、`focus`（核焦点切换/恢复）、`read`、`write`；`mod.rs` 保留常量与重导出 | `read_register`, `read_all_registers`, `write_register`, `RegisterUnit` |
| `src/tools/practice/` | PRACTICE/脚本/宏工具：`commands`、`script`（脚本准备与 CRLF 副本）、`messages`（消息扫描）、`runner`（脚本执行）、`macros`；`mod.rs` 保留常量与重导出 | `run_command`, `evaluate_function`, `run_practice_script`, `get_practice_macro`, `set_practice_macro` |
| `src/mcp/` | `ServerHandler`、资源（docs/skills/hints）、server instructions、Streamable HTTP 传输 | `T32Server`, `serve`, `http::serve_http`, `resources::read`, `instructions` |

依赖方向自下而上：`wire → model/rcl → error/util → catalog/schema/tools → mcp → main`；
其中 `catalog` 与 `tools` 相互引用（目录携带 `PolicyClass` 与各 handler，
`tools::registry()`/`tools::policy::class_of()` 又从目录派生），`all()` 在首次
访问时用 `OnceLock` 组装，不依赖静态初始化顺序。`wire` 与 `model` 不依赖活动
调试会话；`catalog` 只描述工具元数据与分派目标；`schema` 只把目录投影为声明
形状与注解；`tools` 的 handler 通过 `ToolContext`（普通路径经 `connected()`
获取 `ConnectedClient`）访问共享连接与配置。

## 4. 运行架构契约

1. **每实例单连接串行**：`InstanceRegistry` 为每个 Remote API 端口维护一个
   `Arc<Mutex<Option<RclClient>>>` 连接槽；工具分派按可选的 `instance` 参数
   （省略时为配置的默认端口）选择槽并构造 `ToolContext`。处理器自行加锁，
   服务器不在等待 handler 期间持有锁。registry 锁只用于取/建槽与读取配置，
   绝不跨槽锁或 RCL 交换持有。一次调用持槽锁期间串行使用该实例的协议流，
   不同实例可并行。非默认实例在首次调用时惰性连接（槽锁跨连接等待以合并
   并发首次调用）；默认实例仍由启动后台任务连接，**空槽**未连接时返回
   `RuntimeError`、不惰性连接，但连接级错误后关闭的死会话视同空槽，由下一次
   普通调用重拨（见 `docs/tool-spec.md` §实例选择）。
2. **启动不阻塞**：`main` 构建服务器后立即 `serve`；`spawn_autoconnect` 在后台
   每 5 秒重试**默认实例**的首次连接，成功后仅在该实例连接槽仍为空时安装；失败
   不退出进程。`connect` 工具可显式连接并替换所选实例的旧会话（新连接成功后
   才替换）。
3. **无连接行为**：除 `connect`/`disconnect`/`manage_instances` 外，任何工具在
   所选实例未连接时返回 `RuntimeError` 结构化错误，不 panic；`disconnect` 无
   连接时也成功，返回 `No active connection.`；`manage_instances` 自行管理槽。
4. **错误契约**：失败调用置 `isError=true`，正文为单个
   `{"error","message","suggestion"}` JSON；`suggestion` 仅在无建议时省略。
   类别名（`RuntimeError`、`ValueError`、`MemoryReadAccessError` 等）是冻结的
   外部契约。
5. **阻塞操作**：`pdftotext` 在 `spawn_blocking` 中执行，单次提取有 120 秒
   deadline；PDF 文本缓存以 MD5 校验并在同目录原子替换。
6. **并发**：每个 MCP 调用由 rmcp 分派到独立 tokio task；共享状态仅经
   `Arc<Mutex<...>>` 访问。
7. **HTTP 传输（`--bind`）**：端点固定 `/mcp`；Bearer 中间件先于 MCP 处理
   （缺失/错误 token 回 401 + `WWW-Authenticate: Bearer`；token 用常量时间比较，
   不进日志/错误消息）；Origin 校验始终启用；非回环绑定要求非空 token + 至少一个
   allow-origin；具体 IP/回环绑定的 Host 白名单为绑定 IP 与回环名，
   `0.0.0.0`/`::` 关闭 Host 校验（由 token + Origin 承担防护）。rmcp 服务工厂
   返回 `T32Server` 克隆，故所有 HTTP 会话共享同一实例注册表（每端口一个连接槽），
   每实例单连接串行语义不变；项目不实现 TLS
   （网络部署置于 TLS 反向代理之后）。

## 5. 工具与资源的分层

- **catalog/元数据层**：每个类别模块（`src/catalog/<category>.rs`）导出
  `specs() -> Vec<ToolSpec>`，`catalog::all()` 按分派顺序（connection → execution →
  … → translate）一次性拼接 62 项，`catalog::class_of(name)` 按名返回策略类别
  （未知名称防御性回退 `Read`）。`ToolSpec` 是工具名称、描述、参数属性、必填项、
  策略类别与 handler 的唯一声明处。
- **schema/声明层**：`schema::all()` 遍历 `catalog::all()` 投影为 `rmcp` 工具：
  除 `manage_instances` 外统一注入 `instance` 选择器、生成 input schema，并按
  `spec.policy` 计算 `ToolAnnotations`（Read 只读/幂等，其余保守 destructive，
  `openWorldHint=false`）。工具名、参数名、类型、默认值、枚举与必填项由
  `docs/baseline/contract.json` 冻结，并由契约测试对照。
- **tools/实现层**：每个 handler 是 `fn(ToolContext, Value) -> ToolFuture`；
  `registry()` 从 `catalog::all()` 派生（同序，首次查找时组装），
  `tools::policy::class_of()` 委托 `catalog::class_of()`，策略门控语义不变。
  普通 handler 经 `ToolContext::connected()` 获取 `ConnectedClient` guard（内部
  封装槽锁与 `NotConnected` 检查，持锁范围与错误优先级与显式写法一致）；需要
  特殊锁顺序或提前释放锁的路径自行加锁。参数经 `Args` 做冻结的类型化取值，
  不依赖 JSON Schema 校验。
- **模块拆分**：四个原单文件按职责拆为目录模块并通过 `mod.rs` 重导出保持公开
  路径：`src/rcl/op/`（核心事务与各操作域）、`src/tools/composite/`
  （`context`/`stack`/`memory`/`symbols`/`snapshot`）、`src/tools/register/`
  （`codec`/`probe`/`focus`/`read`/`write`）、`src/tools/practice/`
  （`commands`/`script`/`messages`/`runner`/`macros`）。
- **mcp/服务层**：`T32Server` 只负责按名查找 handler、解析按调用的 `instance`
  选择器（非默认实例首次调用时惰性连接）、构造 `ToolContext`、把
  `ToolOutput::{Text,Json}` 转成 MCP 内容块，并把错误包装成统一 JSON。
- **资源层**：`trace32://docs/<filename>` 只服务 `<t32_dir>/pdf` 下名称通过
  读取端校验（非空、不含 `/`/`\`/`:`、以 `.pdf` 结尾）且读取时可服务的文档，
  名称校验 + canonicalize 防止目录逃逸；资源列表用同一名称谓词公布读取端会接受
  的文档（跟随目录内符号链接并要求 canonicalize 后仍在 `pdf/` 内，因此清单与
  读取端一致：目录内符号链接会被列出，逃出 `pdf/` 的不会；名为 `.pdf` 的文件
  两侧都服务/公布）；`trace32://skills` 与
  `trace32://skills/<name>` 每次调用都从 `config.skills` 重新发现技能（名称白名单 +
  canonicalize 防止目录/符号链接逃逸），分别返回清单与 `SKILL.md` 原文；
  `trace32://hints` 的文件/目录语义见 `src/mcp/resources.rs`（目录读取 `AGENTS.md`）。
  资源面不受执行策略影响。

## 6. 测试策略

纯逻辑一律函数级契约测试，硬件路径不进入默认套件：

| 层次 | 测试文件 |
|---|---|
| 线协议 | `tests/wire_cursor.rs`、`tests/wire_frame.rs`、`tests/wire_packet.rs` |
| 传输 | `tests/transport_loopback.rs`（真实 TCP/UDP 回环套接字） |
| RCL 客户端 | `tests/rcl_op.rs`、`tests/rcl_loopback.rs` |
| 模型 | `tests/model_address.rs`、`tests/model_objects.rs`、`tests/model_register.rs`、`tests/model_practice.rs` |
| 工具函数 | `tests/util_hex.rs`、`tests/util_typed.rs`、`tests/util_pdf.rs` |
| 技能 | `tests/skills.rs`（发现/包含性/清单）、`tests/tools_skills.rs`（`run_skill_script` 回环与严格门控） |
| 错误 | `tests/error_contract.rs` |
| 冻结契约 | `tests/catalog_contract.rs`、`tests/schema_contract.rs`、`tests/compat_contract.rs` |
| MCP 表面 | `tests/mcp_contract.rs`、`tests/resources_contract.rs` |
| HTTP 传输 | `tests/mcp_http.rs`（Bearer 解析与 rmcp Origin/Host 配置映射）、`tests/http_transport.rs`（真实 rmcp 客户端：token/Origin/进程级 `--bind`、多 MCP 会话共享实例注册表、进程级 `--instance`） |
| 工具 handler | `tests/tools_*.rs`（纯辅助 + 回环/空连接路径） |
| 多实例 | `tests/tools_instances.rs`（注册表/按调用选择/惰性连接/失败重连保留会话/`manage_instances` 回环与固定形状）、`tests/e2e_tools.rs`（`manage_instances` 生命周期全栈） |
| 进程冒烟 | `tests/smoke.rs`、`tests/smoke_stdio.rs` |
| 真机联调 | `tests/integration_t32.rs`（连接冒烟）、`tests/live_t32.rs`（62 工具全量 harness）、`tests/live_probe.rs`（硬件行为探针）——均 `#[ignore]`，需 `T32_INTEGRATION=1`；结果记录于 `docs/live-verification-report.md`（脚本消息通道审计见 `docs/message-channel-audit.md`，其探针记录位为该报告 §18，待执行） |

约束：

- 不引入 trait/mock 抽象；回环测试用真实环回套接字完成 RCL 握手并脚本化响应。
- 依赖真实硬件的路径（硬件握手、`run_until` 轮询、真实寄存器/内存访问）不写
  自动化测试，需在真实 TRACE32 环境单独联调；`integration_t32` / `live_t32` /
  `live_probe` 为可选入口（`live_t32` 另有 `T32_LIVE_WRITES`、`T32_SETUP_CMM`）。
- 审计口径（协议常量、官方错误码、冻结契约文本除外）见
  `docs/provenance.md`。

## 7. Definition of Done

1. `cargo test` 全绿（含新增测试先红后绿的证据链）；
2. `cargo clippy --all-targets -- -D warnings` 通过；
3. `cargo fmt --check` 通过；
4. 外部契约（工具名/参数/返回形状/固定文本）不回归；
5. 相似度审计无未允许匹配；
6. 所有偏差与来源记录在 `docs/provenance.md`。
