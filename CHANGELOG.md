# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

### Changed
- `read_trace` 现按官方 `LINE_SBLOCK` 的 4096 字节记录数据（`TRACE_READ_BLOCK`）
  分块发送 `T32_ReadTrace`，取代原先借用的 2048 字节 `MAX_PACKET_SIZE`，大块读取
  的往返次数减半；截断语义（短响应保留已到的完整记录并停止；超长响应被截断）
  不变，`MAX_PACKET_SIZE` 仍为 2048（内存传输）。
- 内部模块化重构（不改变 62 个工具的外部契约与任何可观察行为）：新增 `src/catalog/`
  作为工具元数据的单一有序来源（`ToolSpec` 同时声明名称、描述、参数属性、必填项、
  策略类别与 handler），`schema::all()`、`tools::registry()` 与
  `tools::policy::class_of()` 均由目录派生，旧的分类别 `schema` 声明文件与手工
  分派列表删除；`rcl/op`、`tools/composite`、`tools/register`、`tools/practice`
  按职责拆分为目录模块（公开路径经 `pub use` 保持）；普通工具 handler 统一经
  `ToolContext::connected()`/`ConnectedClient` 获取已连接客户端（锁持有范围与
  错误优先级不变）；新增 `tests/catalog_contract.rs` 固定目录/schema/registry/
  策略一致性。62 个工具的名称、描述、JSON Schema、`tools/list` 顺序、注解、
  结果形状、错误文本、资源与 instructions 均保持不变。
- 清理无用代码：删除未被调用的 `RclClient::evaluate_practice`，精简模块级未使用
  重导出（`rcl::{RemoteMessage, chunk_len, next_id, TargetState, status_error}`、
  `wire::{FRAME_HEADER, PacketError}`、`model::{TraceRecord, decode_trace_records,
  trace_state_name}`），并移除 `tests/e2e_tools.rs` 中已失效的 `#[allow(dead_code)]`。
- 删除无构造点的 `Error::Desync` 变体（消息模板 `TRACE32 messages out of sync,
  connection broken`）及其 `category`/`suggestion`/寄存器降级匹配臂；`ApiError`
  类别与其余固定文本不变，`docs/tool-spec.md` 不再宣传该不可达类别。
- 文档/注释纠偏（无行为变化）：`README.md` 的 `get_state` 表与
  `tests/integration_t32.rs` 的状态注释改用官方 `T32_GetState` 语义标签
  （`0=down`、`1=bootstall`（仅 x86）、`2=stopped`、`3=running`），替换已废弃的
  `stopped/running/halted/background_running` 映射；与已实现的 `state_name`
  及其契约测试保持一致。
- release 工作流：macOS runner 由已退役的 `macos-14` 更换为 `macos-15`；新增
  `workflow_dispatch` 仅构建入口（publish 只在 `v*` tag 上运行），手动运行用
  `Cargo.toml` 的版本打包，不创建 release。
- 内部健壮性加固（无行为变化）：`Request::encode` 的 Compact/Long16 信封长度
  字段改用 `checked_add` 计算，与 `object_length` 的既有约定保持一致；溢出分支
  实际不可达（需 `payload.len()` 接近 `usize::MAX`），所有可达输入的错误值不变
  （边界守卫测试仍固定 `0x100`/`0x10000`）。四处错误值表达式一并改用
  `saturating_add`，使不可达分支与 `map_err` 闭包都不再依赖 `+` 在调试构建下的
  溢出 panic，与其“报告饱和长度”的注释一致。
- 文档纠偏（无行为变化）：`is_integer_literal` 的注释由“一个或多个有效数字”改为
  “零个或多个”，与其对裸 `0x`/`0b`/`0o`（零位数字）同样返回 `true` 的实现一致
  （越界字面量的判定与 `write_variable` 的行为不变）。
- 文档漂移修复（无行为变化）：`docs/tool-spec.md` 的 `snoop_pc` `requested` 参数行
  与 `bytes_read`/`truncated` 结果说明改为按钳制后的发送值表述（`SNOOP_SEND_CAP`
  4096 / `WINDOW_REQUESTED_MAX` 16000），与已实现的发送侧钳制一致；寄存器回退触发
  条件注明 `register not found` 子串扫描仅限寄存器族错误（与 `882fb5f` 的实现收紧
  一致）；`get_window_content` 同款钳制段落补充设备限定前缀（`B::`/`::`）与名称内
  空白的归一化。`docs/spec.md` 与 `README.md` 的 `trace32://docs` 描述改为“名称通过
  读取端校验的文档”（跟随目录内符号链接、名为 `.pdf` 的文件同样服务/公布），与
  `9137b69` 的实现一致。`docs/protocol-spec.md` 的 `0x83` TRACE_READ 小节补充官方
  `hremote.c` 出处（`T32_ReadTrace` 与 `LINE_SBLOCK`）。`src/tools/snoop.rs` 的
  `SNOOP_REQUESTED_MAX` 注释注明发送值另钳制到 `SNOOP_SEND_CAP`。

### Fixed
- `get_window_content` 对 `SNOOPer.List` 窗口的读取现在与 `snoop_pc` 一样被钳制到
  观测安全的 4096 字节（`command` 去空白、去掉设备限定前缀 `B::`/`::` 后大小写
  不敏感比较——设备限定拼写与名称内空白读的是同一窗口，因此所有自然拼写都命中
  同一钳制；其他窗口命令仍按单帧
  上限钳制到 16000），因此真机观测到的大 `SNOOPer.List` 读取崩溃类别（T32 R.2023.02
  异常 `0xc0000409`、POBUS 会话锁，`docs/live-verification-report.md` §22.4）经这条
  通用路径也无法再触发；参数、接受范围（`requested` 为 `1..=65535`）、冻结错误消息、
  结果形状与 `docs/baseline/contract.json` 均不变，`truncated` 按钳制后的发送值计算，
  分页仍用 `offset`。
- `write_variable` 对超出 `i128` 的整数字面量（60 位十进制、40 位十六进制等）现按
  `docs/tool-spec.md` 的“超出 i64/u64 范围的整数字面量按原字符串传递”原样保留，
  不再落入有损的 `f64` 分支被静默改写数字；i64/u64 规范化与畸形/非整数字符串的行为
  不变。数字形状判定同时收紧为“至多一个前导符号”：`1-2` 这类内部带符号的畸形
  文本不再被误判为“超出 i128 的整数字面量”而原样发给 TRACE32 当表达式（该判定
  为模块私有，公开行为经 `normalize_write_value` 不可观察，新增模块内单元测试
  固定两种方向：内部符号判为非整数字面量、真超界字面量与裸 `0x`/`0b`/`0o`
  前缀仍判为整数字面量）。
- `disassemble` 现在识别 Cortex-A73 为 AArch64（ARMv8-A 64 位）核
  （`AARCH64_TAGS` 增加 `"a73"`），因此 A73 目标上会产出解码后的 `text`
  字段，而不再静默省略。
- `trace32://docs` 资源清单现在跟随 `pdf/` 目录内的符号链接，并应用与读取端
  （`read`）相同的包含性检查（canonicalize 后必须仍是 `pdf/` 内的文件），因此
  清单通告的正是 `read` 可服务的文档集合：目录内符号链接会被列出，逃出
  `pdf/` 的符号链接不会被列出；普通文件、`pdf/` 目录缺失、非 `.pdf` 扩展名与
  非法名称的行为不变。
- `snoop_pc` 的 `SNOOPer.List` 窗口读取现在无论 `requested` 为何都被钳制到观测安全
  的 4096 字节（接受范围 `1..=16000` 与冻结错误消息不变），因此大 `requested`
  不可能再复现真机观测到的 T32 R.2023.02 大窗口读取崩溃；`truncated` 按钳制后的
  发送值计算，`requested=16000` 时窗口实际只发送 4096（更多记录由调用方用
  `get_window_content` 分页）。
- `snoop_pc` 取消清理的会话身份校验：`DisarmOnDrop` 的分离清理任务现在在
  槽锁下核对 arm 时捕获的会话身份（`RclClient::session_id`，`connect` 时由
  进程内单调计数器赋值），槽内会话已被替换（死会话重拨或显式 connect/
  disconnect）时不再向无关的新会话发送 `SNOOPer.OFF`；身份不匹配静默跳过
  （不报错、不改变成功路径与同会话取消清理的既有行为），`Drop` 保持
  panic-free（无 runtime handle 时 `tracing::warn!` 后返回）。
- `get_practice_macro` 的 3 秒轮询窗口现在真正生效：每次 `T32_GetMessage`
  （`0x76`）等待都以 `tokio::time::timeout` 按剩余窗口限时，单个消息响应被
  延迟（模拟/硬件停顿）时不再阻塞到客户端级超时（默认 60 秒）才报错；超时
  仍返回既有的 `macro read timed out: no 'mcp-macro=...' message line for
  <name>` `PracticeError`（错误文本不变）。成功与
  `macro <name> is not defined` 路径逐字节不变。
- `manage_instances` `list` 对忙槽的保守报告：连接槽锁被其他调用持有（正在
  执行 RCL 交换或正在惰性拨号）时，`connected` 现在报告 `false` 而非 `true`
  ——`list` 不等待槽锁，无法证明该槽内存在活动会话；获得锁的路径不变（槽内
  客户端未关闭才报告 `true`）。结果形状（bool 字段）不变，仅争用时的取值变化。
- 默认实例会话恢复与 autoconnect 重新武装：默认端口槽内会话因连接级错误
  （如超时后传输关闭）死亡时，普通工具调用现在与
  `manage_instances` connect 动作/非默认实例的惰性路径一致，自动重拨替换
  死会话，不再无限期失败直到手动 `connect`；空槽默认实例仍按既有契约直接
  返回 `RuntimeError(not connected)`、不惰性连接，`connect`/`disconnect`/
  `manage_instances` 依旧不经过重拨路径。显式默认端口 `connect` 成功安装
  会话后清除 autoconnect 取消标志（新增
  `InstanceRegistry::rearm_autoconnect`）。今天没有生产调用者会借这个清除重启
  5 秒后台重试：`main` 只在启动时 spawn 一次自动连接任务，该任务成功（或被
  取消）后即退出，因此清除取消标志只对**之后**新 spawn 的自动连接任务
  （如未来的重启逻辑或测试）有效果；断开后真正生效的恢复路径是上述死会话
  重拨。`disconnect` 的取消行为不变。
  默认端口重拨前先重复执行“确定拒绝”的策略参数门（`strict` 下的
  `get_system_info.include_registers`、非 `"strict": true` 技能脚本头部）：
  被策略拒绝的调用不再拨号或发送任何 RCL 请求（与
  `docs/tool-spec.md` “策略拒绝不发送任何 RCL 请求”一致）；空槽默认实例的
  `RuntimeError(not connected)` 优先级不变。
- 默认端口 `manage_instances` connect 现在同样重新武装后台 autoconnect 取消
  标志（与 `connect` 工具一致）：此前的 `manage_instances` disconnect 取消
  不再让后来新 spawn 的 autoconnect 任务保持死亡状态。重新武装仅在槽内会话
  存活时执行（成功路径上恒真，属防御性守卫；模块级锁序注释同步补充取消/
  重新武装对注册表锁的使用）。非默认端口与
  `disconnect` 的取消行为不变。
- `run_until` 仅在 halted PC 等于请求的 `target` 时返回 `reached=true`；因其他
  断点提前停住时返回 `reached=false`、`status="stopped_elsewhere"` 与断点清理
  指引，不再把历史遗留断点的命中误报为到达目标（数字地址按值比较，符号先查
  符号表、再按 PRACTICE 表达式求值，最后以函数末段名兜底）。
- `Error::Api` 代码 140（`T32_ERR_STD_DEBUGPORTFAIL`）改用目标调试口诊断建议
  （目标电源、JTAG/SWD、VTref、复位/安全锁或 `SYStem.CONFIG`），不再误报
  “连接可能过期”；由真机 `read_memory_typed` 返回 140 的日志驱动。
- `search_memory` 扫描期间读失败时，错误文本追加失败块地址、已扫描/总字节与
  保持跨块边界的续扫 `start_address`；原错误类别与 code 不变，明确搜索未完成、
  不得当作已确认未找到。
- 全量深度 review 修复（协议/模型/传输/工具安全与一致性）：
  - AArch64 SPR 表：`CPACR_EL1` 的 MRS 编码修正为 `0x30102`，删除不存在的
    `TTBR1_EL3`；`disassemble` 补齐现代 AArch64 实现者标签；`address_translate`
    在翻译结果访问类为空时省略 `access_class`。
  - `Address::encode` 拒绝非空 machine/space 前缀（`ValueError`），不再静默丢弃
    无法编码的地址限定；符号解码先拼接 `NE`/`NM` 与路径的原始字节再统一做 UTF-8
    解码，修复跨字段截断的乱码。
  - PRACTICE 脚本头解析：剥离 UTF-8 BOM，仅解析起始注释块，正文允许非 UTF-8；
    起始注释块内非法 UTF-8 明确拒绝；块结束于首个非注释行。
  - 错误建议新增 `target not running`/`T32_ERR_STD_NOTRUNNING` 模式（先于
    `target running` 匹配），避免把 NOTRUNNING 误判为 running 并建议 `break_`；
    `ExecutionPolicy::parse` 错误保留原始大小写。
  - 寄存器探针（`unit`/AArch64）仅缓存明确结果，瞬态失败（target running/down、
    超时、连接错误）不缓存；`write_register` 在目标未返回 `NM` 名时回退请求名；
    `read_all_registers` 对连接级错误整体传播，不再降级为 `null`/省略。
  - 寄存器探针的瞬态判定不再把每个 `Error::Api` 都当瞬态：FN 族状态 91/92/93
    （核范围/未找到等目标明确回答）视为可缓存的确定结果，仅未映射状态码保持
    瞬态，避免确定分类在会话内反复重新探针。
  - `is_register_not_found` 仅在寄存器族错误（`Register`/`RegisterParameter`）上
    扫描拼写 `"register not found"`，无关错误携带同样文本不再误触发 AArch64 寄存器
    回退；`RegisterNotFound` 仍无条件触发。
  - `write_variable` 拒绝规范化后为字符串且含控制字符的值；`load_per_file`
    在存在性探测前拒绝解析路径中的控制字符（均返回 `ValueError` 且不发请求）。
  - `snoop_pc` 修复无前导 `-` 的无符号记录列错位（按首个 `*` 偏移差对齐），并在
    采样等待被取消或 `SNOOPer.OFF` 失败时由 Drop 守卫异步尽力补发 `SNOOPer.OFF`。
  - `run_practice_script`/`run_skill_script`：LF→CRLF 副本在等待与 fire-and-forget
    模式下均先保留（避免 T32 `DO` 响应早于读取完副本的竞态）——等待模式成功后
    的尽力删除由下方“脚本消息排干与临时副本清理”条目取代；消息排干移除“连续重复
    即收敛”提前结束（会漏掉之后的错误行）；strict 预检在惰性连接前把非法脚本头
    报为 `ValueError`；技能脚本解析复用与发现一致的直接普通文件遍历。
  - 内存读写入口在任何 RCL 请求前校验 32 位地址范围；请求发送 future 在等待响应
    时被取消会标记传输不可用，避免下一调用读到迟到响应；TCP 接收超时关闭连接并
    扩展已识别协议状态码；UDP 重组丢弃 `flags==0` 的前置尾部陈旧分片，避免拼出
    截断尾部。
  - HTTP 安全与配置：token 比较覆盖全部字节（长度差异并入结果）；`--allow-origin`
    改为 URI 解析校验（严格 IPv6 字面量、拒绝 fragment/query/非 http(s)、端口
    越界/空端口等），显式空值能正确触发启动错误；`--skills` 过滤空条目。
  - PDF 缓存拒绝符号链接条目、父目录 `canonicalize` 后生成目录 token、临时文件用
    `create_new`（O_EXCL）防预置符号链接/覆盖；文档工具对以 `..` 开头的相对路径
    先锚定当前目录再归一化。
  - 自动连接与 `disconnect` 竞争：显式断开默认端口会取消正在进行的自动连接；
    自动连接完成时若已取消则丢弃新连接；死连接槽自动重连时替换并断开旧客户端。
- 深度 review 修复（第一批，规范/实现/测试对齐）：
  - `encode_typed`（`write_memory_typed` 的浮点入口）拒绝非有限浮点
    （`ValueError`），不再把 IEEE infinity/NaN 位模式写入目标内存；与读取路径
    （非有限值解码为 `null`）一致。有限 `float` 的 ±3.4028235e38 范围检查不变。
    浮点编码路径（`check_finite` + 范围检查 + 位转换）提取为共享函数
    `encode_f64`；因 serde_json（无 `arbitrary_precision`）无法构造携带
    NaN/无穷大的 `Value::Number`，新增 `#[cfg(test)]` 专用入口
    `encode_f64_typed` 与单元测试，直接以 `f64::INFINITY`/`f64::NEG_INFINITY`/
    `f64::NAN` 驱动同一路径并断言 `ValueError`（仅测试覆盖，公共行为与冻结
    消息不变；移除守卫即失败）。
  - `search_memory` 在 `check_search_span` 之后新增 32 位边界检查
    （`check_search_bounds`）：`start_address`/`end_address` 超过 `u32::MAX` 时
    在任何内存读请求发出前返回 `ValueError`（消息点名 32 位 Remote API 地址
    字段），不再在扫描中途以不透明错误失败；`search_address` 的 u64 回绕解析
    （`-1` → `u64::MAX`）为冻结契约，保持不变。
- `run_practice_script`/`run_skill_script` 的脚本消息排干与临时副本清理：
  `DO` 成功后的 `T32_GetMessage` 排干循环对读取错误改为尽力而为——排干读取
  失败（瞬态传输错误）只终止排干、不再把已完成的脚本误报为失败；已收集到
  错误行时仍按既有语义报 `script aborted: …` 并发送 `ENDDO` 清理，排干上限
  （512）与空行终止不变。成功完成（`DO` 响应与排干均已消费）的等待模式调用
  现在尽力删除其生成的 CRLF 临时副本，不再每次 LF-only 调用都泄漏一个
  `%TEMP%` 文件；删除失败不改变脚本结果，失败/中止的脚本与 fire-and-forget
  （零超时，`DO` 响应未消费）保留副本（调试器可能仍在读取）。冻结文本
  `Script completed: …`/`script aborted: …` 与 62 工具外部契约不变。

## [0.1.1] - 2026-12-16

### Fixed
- 智能体链路实测反馈的三处修复（2026-12-16）：
  1. `read_register`/`read_all_registers`（及 `snapshot`/`get_system_info` 的
    寄存器快照）结果此前缺失 `name` 字段——R.2023.02 真机寄存器对象读取不带
    `NM` 名标签，解码名为 `None` 时字段被省略；现回退为请求名（枚举名），
    与 `write_register` 的回显语义一致。真机探针：122 个 CPU 寄存器全部缺失
    → 修复后回填。
  2. `list_functions`/`list_global_variables` 恒 `count=0`——`sYmbol.COUNT` 的
    通配符参数此前用单引号（`sYmbol.COUNT('*')`，真机恒计 0），改为双引号
    （`sYmbol.COUNT("*")`，真机返回 32103）；冻结 note 文本同步，过滤字符集
    仍排除引号，注入安全性不变。
  3. 连接非 Remote API 端口的错误文案不可懂——探测端口上的 HTTP 服务接受 TCP
    并回 501 文本，原样暴露为帧长度错误（`invalid TCP frame: frame body length
    …`）；现包装为 `TCP handshake with {host}:{port} failed — the endpoint is
    not answering the TRACE32 Remote API protocol: …`（TCP 建立失败/超时同样带
    端点上下文），并新增建议模式 14/15（核对 host/port 与 config.t32 的
    `RCL=NETASSIST/NETTCP`/`PORT`，而非笼统重连）。握手超时保持 `TimeoutError`。
  规范同步见 `docs/tool-spec.md`（§`read_register`/§`list_functions`/§`connect`/
  §消息模式覆盖/§稳定文本）；断言见 `tests/e2e_tools.rs`、`tests/tools_composite.rs`、
  `tests/transport_loopback.rs`、`tests/error_contract.rs`；真机复验见
  `docs/live-verification-report.md` §24。- 错误建议新增两条消息模式覆盖（真机观测 2026-12-15/16）：`no such stack frame`
  （`go_up`/`go_return` 停在无栈帧位置时 `Go.Up`/`Go.Return` 的稳定拒绝）此前
  命中"检查命令语法"的误导性通用建议，现改为说明停机点不可回溯并指引先在常规
  函数内停机；`T32_ERR_STD_FATAL`（无 Lua 集成构建上 `run_lua_script` 的稳定
  失败模式）现明确指出需带 Lua 的 T32 安装并给出替代脚本工具。原文冻结于
  `docs/tool-spec.md` §稳定文本，断言见 `tests/error_contract.rs`
  `no_such_stack_frame_and_std_fatal_match_the_frozen_suggestions`。真机验证：
  `run_lua_script` 建议在线触发；`no such stack frame` 路径在当前停机点不可达
  （固件 reset 后 `go_up`/`go_return` 首次真机成功，`Go.Return`→`Go.Up` 回退
  首次真机走通），见 `docs/live-verification-report.md` §23.6。
- `snoop_pc` 运行态记录的 `fields` 映射覆盖 `symbol` 列有内容的行（真机观测
  2026-12-16）：此类行在 `symbol` 列前多一个 `*` 分隔符，落在该列表头 span
  起始处；解析按表头列位切分并从映射值两端剔除 `*`，此前这类行只保留 `raw`
  （`fields` 为空对象）。样本与断言见 `src/tools/snoop.rs`
  `parse_maps_live_rows_with_populated_symbol`、
  `docs/live-verification-report.md` §23。

### Added
- 真机验证（2026-12-16 第十五轮，目标板与 T32 再度断电重启）：物理层恢复后
  62 工具全量 harness（含真实写入，最小 bring-up CMM）两轮——首轮 47/17/1
  （断电重启后首次接触不稳定，与 §22.7 模式一致）、干净轮 **61/3/1** 无超时
  无回归（3 个 ERROR 均为已知契约路径）；**`run_until` 超时后 follow-up Break
  失败路径（`RUN_UNTIL_BREAK_FAILED_NOTE`）首次真机触发**——目标保持 running、
  get_context/snapshot 契约降级正确、`reset_cpu` 恢复；间歇性且未复现（定向
  探针与首轮 harness 中同一分支 break 均成功）。定向探针：裸 `Break` 64 ms 无
  拒绝、运行态 `snoop_pc` 37 条双核记录（新位置 `aer_rec_count_list_ctrl+0x1080`）、
  10 轮 go/break 全部成功、`run_until` 超时分支 follow-up break 成功。报告见
  `docs/live-verification-report.md` §23。
- 真机验证（2026-12-15 bug #11 故障态复现补测）：健康目标上 60 余次 `go`/`break_`
  （go-on-running、4 次跨会话重连、双客户端、50 轮零延迟、60 s 持续运行）中
  `break_` 均首次成功，原始"target running 拒绝 Break"仍未复现；确认本板
  `SYStem.LOCK ON/OFF` 会使 DAP 调试访问丢失并进入 down（6 次 `break_` 均立即
  返回 `target system down`），`SYStem.Up` 可恢复；临时探针未提交。报告见
  `docs/live-verification-report.md` §22.8。
- 真机验证（2026-12-15 第十四轮，目标板与 T32 再次断电重启）：up 态恢复后 62 工具
  全量 harness（含真实写入）PASS=59/ERROR=5/SKIP=1、无超时、无回归；`snoop_pc`
  首次拿到运行态双核 PC 样本并补齐解析（`record*run*` 固定列映射），`break_`
  一次成功与采样地址一致。随后以 `requested=16000` 读取 `SNOOPer.List` 触发
  T32 崩溃（`0xc0000409`）。T32 随后恢复，补测：up 态
  `run_command Data.LOAD.Elf ... /NoCODE` 在 69.5 ms 返回成功（§20.3 的挂起未复现）、
  运行态 `snoop_pc` 38 条记录的 `fields` 映射在线通过；以最小 bring-up CMM 重跑
  62 工具 harness 为 PASS=61/ERROR=3/SKIP=1、无超时（完整板级脚本路径因 OCM/全量
  ELF 加载 bus error 仍不稳定）；报告见 `docs/live-verification-report.md` §22（含 §22.7）。
- 真机验证（2026-12-15 第十三轮，`snoop_pc` 集成后；目标板与 T32 断电重启）：
  物理层仍不通（`SYStem.Up` → `debug port fail`，up 态验证顺延）；`snoop_pc`
  down 态真机通过（序列/表头解析/空捕获 note 逐项对照），62 工具 down 态全量
  harness 65 调用无回归，报告见 `docs/live-verification-report.md` §21。
- 新工具 `snoop_pc`（Practice 类）：诊断 `break_` 停不住的 CPU hang——按文档化
  工作流驱动 SNOOPer（`SNOOPer.Mode PC` → `SNOOPer.Arm` → `duration` 秒采样 →
  `SNOOPer.OFF`），经 `get_window_content` 同款窗口通道读取并宽容解析
  `SNOOPer.List`（表头列名 + 每条记录的 `fields`/`raw`；运行态 PC 行按真机观测的
  `record*run*` 固定列布局回填 `address`/`cycle`/`ti.back` 等字段，无法识别的
  行保留原文；空捕获时结果带 `note`）；整个序列持实例锁完成。真机样本见
  `docs/live-verification-report.md` §22。
- `break_` 停机失败信封的建议文案增加 `snoop_pc` 诊断路径（采样各核实际执行
  地址以确认 hang），其余不变。
- 真机验证（2026-12-14 第十一轮）：61 工具全量 harness 两轮（板卡 down 态结构化
  错误语义 + 在线态 60/61 功能通过）与 §15–§18 全部待执行探针补跑，报告见
  `docs/live-verification-report.md` §19。
- 真机验证（2026-12-15 第十二轮，全部修复后复验）：两轮 128 次调用——在线态
  57/61 功能通过（变量两工具因板级脚本符号未加载走契约错误路径、`run_lua_script`
  环境限制）、down 态 27 项结构化错误语义、全部真实写入路径复验通过，无回归；
  另记录 up 态 `run_command` 的 `Data.LOAD.Elf` 无响应待调查现象，报告见
  `docs/live-verification-report.md` §20。
- JSON 对象工具结果同时携带 MCP `structuredContent`（`text` 内容逐字节不变，
  非对象结果与错误结果保持 text-only）。
- 工具注解（`ToolAnnotations`）：61 个工具按执行策略分类声明
  `readOnlyHint`/`destructiveHint`/`idempotentHint`/`openWorldHint`。
- HTTP 传输配置（`--bind` / `--token` / `--allow-origin`，环境变量
  `T32_BIND` / `T32_TOKEN` / `T32_ALLOW_ORIGINS`）：非回环绑定强制 token 与
  Origin 白名单；未配置 `--bind` 时保持 stdio。
- MCP Streamable HTTP 传输（`/mcp`）：rmcp 服务 + axum 监听；Bearer 认证中间件
  与始终启用的 Origin 白名单校验；HTTP 会话共享同一实例注册表与按端口的
  TRACE32 连接槽。
- 多实例配置：`--instance PORT`（可重复）/ `T32_INSTANCES`（逗号分隔）声明额外
  TRACE32 实例端口；默认端口自动排除，去重并保留首次出现顺序，0 或非 u16 值
  为配置错误（错误点名来源选项）。
- 实例注册表与按调用实例选择：每个 Remote API 端口维护独立连接槽，分派接受
  可选的 `instance` 端口参数（非法值在请求发出前报 `ValueError`）；非默认实例
  在首次调用时惰性连接，并发首次调用共享同一条会话；`connect` 的 `port` 同时
  作为实例选择器，与 `instance` 同时给出且不一致时报 `ValueError`。
- `manage_instances` 工具（Control 类，不进 strict 白名单）：按 Remote API 端口
  列出实例的 `configured`/`connected` 状态（`list`，升序、不建立连接），或以
  `connect`/`disconnect` 显式管理会话；`port` 仅对 connect/disconnect 有意义；
  未声明的 `instance` 参数被忽略（不校验、不创建连接槽）。
- server instructions：配置了额外实例端口时，在 Skills 段之后、hints 之前追加
  固定 Instances 段（列出额外端口与按调用 `instance`/`manage_instances` 用法）；
  未配置额外端口时默认文本逐字节不变。
- `run_command` 新增可选 `device_prompt` 前缀（如 `B::`、`::`）：仅接受 ASCII
  字母/数字与成对 `::`、最长 10 字节，`{command}` 渲染位置显示实际执行文本
  `{device_prompt}{command}`。

### Changed
- 工具面由 60 增至 61（新增 `manage_instances`）；其余 60 个工具在未传
  `instance` 时的结果形状、错误信封与默认 instructions 文本不变。
- `connect` 的 `port` 在未传 `instance` 时现在同时作为实例选择器；此前
  `connect {port:P}` 之后省略 `instance` 的调用需改为传 `instance:P`（或在
  启动配置中指定端口）。
- 默认传输仍为 stdio；`--bind` 切换为 Streamable HTTP。
- 非回环绑定缺少 token 或 Origin 白名单时合并为单条启动错误，同时点名
  `--token`/`T32_TOKEN` 与 `--allow-origin`/`T32_ALLOW_ORIGINS`。
- HTTP 监听日志改为绑定成功后输出实际地址（`--bind 127.0.0.1:0` 报告真实端口；
  绑定失败时不再先打印监听地址）。
- HTTP 文档澄清：`--allow-origin` 是请求准入 Origin 校验而非 CORS（不发送 CORS
  头、不响应预检，跨源浏览器客户端不可用）；补充反向代理 `Host` 重写、Origin
  语法（必须带 scheme；无端口条目匹配任意端口）与 token 首尾空白修剪说明。
- 新增裸 HTTP 安全响应契约测试：缺失/错误 token 返回 401 +
  `WWW-Authenticate: Bearer`，Host 不在绑定地址白名单时返回 403。
- `disassemble` 丢弃不足 4 字节的短读尾块（与 `count` 的 `len/4` 取整一致），
  `instructions` 不再包含非完整指令的块。
- `list_per_files` 的 `.per` 扩展名匹配改为大小写不敏感（`UPPER.PER` 现在会
  列出，与文档工具的 `pdf` 处理一致）。
- PDF 文本缓存文件名加入目录 token（`<stem>.<目录 token>.<md5>.txt`）：多个
  T32 安装共享一个 `--cache-dir` 时同名 PDF 互不清除对方条目；旧格式条目在
  首次新写入后被清理，此前缓存的文本重新提取一次。
- `get_window_content` 的 `requested` 在校验后由服务端钳制到 16000（RCL 单帧
  可携带的窗口字节上限），`truncated` 按钳制值判定。
- `write_memory` 拒绝解码后超过 16 MiB 的 `data`（与 `read_memory` 对称：更大
  写入会分块为数万次往返并长时间独占实例锁），发送任何请求前报
  `ValueError`。
- `read_trace` 的 `mask=0`（未选中任何记录字段位）在发送请求前报 `ValueError`。
- 寄存器单元探针（`FPU(name)`/`VPU(name)`）与 AArch64 X29 ISA 探针按会话
  缓存（目标属性在会话内不变，重拨后重新探测）：重复 `read_all_registers`/
  `snapshot` 调用不再为每个寄存器重发两个 evaluate 探针。
- `enumerate_register_names` 的重复名检测改用 `HashSet`（原为线性扫描，长枚举
  O(n²)）。
- 传输层内部优化：请求只编码一次（此前 TCP 路径为测量尺寸与实际发送各编码
  一次）；UDP 接收缓冲按连接复用（原每次响应等待分配一次）；TCP 接收缓冲
  按连接分配复用（原每次读取 8 KiB 栈缓冲）；TCP 多地址拨号
  把剩余期限均分给未试地址（首个被过滤、延迟而非拒绝的地址不再耗尽全部
  拨号预算）。
- 脚本头 `pattern` 参数声明的锚定正则在解析头部时编译一次并随声明携带
  （`ArgumentKind::Pattern`），此前每次参数校验都重新编译。

### Fixed
- 测试期望值同步 1194a1b 引入的 `t32_path_text`：`tests/tools_skills.rs`（5 个）与
  `tests/e2e_tools.rs`（1 个）的 skill `DO` 路径期望此前仍带 Windows `\\?\`
  前缀，导致 6 个用例在 Windows 上失败（mock 落入 catch-all 后错误文本被
  `practice_status_error` 按偏移 8 截断为 `ed request`）。
- `tests/tools_instances.rs` 两个依赖回环“立即拒绝”的用例改为 10 s 拨号超时：
  本机过滤驱动将回环 RST 拒绝延迟至 ~2 s，与默认 2 s 超时竞速出 `TimeoutError`。
- `Cli` 的 `Debug` 输出与 `Config` 一致，将 Bearer token 显示为 `<redacted>`，
  避免 `{:?}` 调试输出泄漏凭据。
- `connect` 的 `port: 0` 现在返回 `ValueError`
  （`invalid port: 0 (expected a port number 1-65535)`），且在创建连接槽之前
  拒绝，不再为端口 0 留下幻影实例；超出 `u16` 或类型不符仍回落到配置端口。
- `manage_instances` 的 `list` 改用非阻塞方式探测连接槽：正被某次调用持有的
  槽按 `connected: true` 报告，列表不再因忙碌实例而阻塞。
- Instances 段 instructions 明确 `instance` 选择器适用于除 `manage_instances`
  外的所有工具（后者用 `port` 寻址），与工具 schema 一致。
- `get_window_content` 改归 Practice 类：`command` 是任意 PRACTICE 命令，
  `readonly`/`strict` 现在拒绝该工具；同时移出 strict 白名单（strict 现为 15
  项），instructions 与 `docs/tool-spec.md` 同步。
- `read_variable`/`write_variable` 的 `name` 与 `list_functions`/
  `list_global_variables` 的 `filter` 改为字符集白名单（标识符/作用域/索引/
  通配符形式），括号、引号、运算符与空白在发出任何 RCL 请求前报 `ValueError`，
  防止只读类工具借表达式注入执行 PRACTICE。
- `run_practice_script`/`run_skill_script` 的脚本读取、头部校验、strict 门控与
  LF→CRLF 副本生成全部移到 `spawn_blocking` 且不再持有实例锁；CRLF 副本改用
  含 pid/编号/纳秒的唯一文件名与 `create_new`（O_EXCL）创建，等待模式在 `DO`
  完成后删除，fire-and-forget 模式保留唯一副本。
- `delete_breakpoint` 按预列表删除该地址上所有类型的断点（PROGRAM/READ/WRITE/RW
  可共存），删除后仅当本次目标类型仍存在时报错。
- `run_until` 初始 `Go.direct` 被 "target running" 拒绝后的 `Break` 也改用有界
  重试（3 次、间隔 100 ms），与超时分支一致。
- 脚本头 `pattern` 在解析期同时校验裸形式与 `\A(?:…)\z` 锚定形式：verbose
  模式下以 `# 注释` 结尾的正则在锚定后无法编译，现在解析期即报错而不是在调用
  期失败（也不会 panic）。
- strict 参数/脚本头门控（`get_system_info.include_registers`、
  `run_skill_script` 的 `"strict": true`）在创建实例槽与惰性连接之前预检，
  被策略拒绝的调用不再拨号非默认实例。
- `backtrace` 恢复每个成功上行的帧（单个 `Frame.Down` 失败不中止其余恢复）。
- `list_trace32_docs`/`search_trace32_docs` 对 `T32SYS` 中的 `..` 组件做词法
  归一化（不解析符号链接、不改变报告的 `pdf_path` 形态），文档检索不再因路径
  校验而静默为空。
- 文档资源名允许 `..` 子串（如 `v1..2.pdf`）：名称是单一目录项，逃逸由
  canonicalize + `starts_with` 包含性校验兜底，列表不再广告无法读取的文件。
- `--port 0` / `T32_PORT=0` 在启动期报配置错误（端口 0 是哨兵值，不是 Remote
  API 端点），与其他端口选择器一致。
- `scripts/release_verify.py` 的工具数期望由 60 更新为 61。
- `get_source_location` 的 `address` 在拼入 `sYmbol.FUNCTION(...)` 前经字符集
  校验（ASCII 字母/数字与 `_ . : * ? - + < > $ \ / [ ]`）；`readonly` 下该
  Read 类工具不再能被注入任意 PRACTICE 表达式，非法值在发出请求前报
  `ValueError`。
- `break_` 的有界重试只针对 "target running" 类瞬态拒绝；超时等其他错误立即
  失败，不再为每次重试各等一个客户端超时。
- LF→CRLF 临时副本路径在 `DO` 命令中加引号（Windows `%TEMP%` 含空格时可用）；
  `run_practice_script`/`run_skill_script` 因 DO 路径含引号或控制字符而拒绝时
  删除已创建的临时副本。
- 脚本头解析接受前后散文（如 `[README]`、`{name}` 占位符）与完整 JSON 对象
  之后的说明文字；对象形（`{` 后为 `"` 或 `}`）但 JSON 非法的头部仍按规则 3
  报错。
- `get_window_content.bytes_read` 报告 T32 实际返回的字节数（经
  `requested - 1` 钳制）；非 UTF-8 字节经有损解码后不再因文本变长而误报
  截断或偏移。
- UDP 响应解码在同一请求 id 的剥离/原始候选之间优先选择状态码可识别的
  响应，未知状态不再抢占可信响应。
- `trace32://docs` 列表只公布资源读取器接受的文档名（含 `:`/`\` 等不可读
  名称不再广告）。
- 带 `unit` 过滤的 `read_all_registers` 省略读取失败的寄存器项，结果不再混入
  裸 `null`；未过滤时保留 `null` 槽位以显示部分枚举。
- `list_trace32_docs`/`search_trace32_docs` 的列表按缓存文件名形状定位，不再
  逐个哈希 PDF；PDF 校验和在进程内按路径+长度+修改时间记忆，重复检索不再
  整读未变化的 PDF。
- `disassemble` 在 capstone 解码前释放实例连接锁，解码不再阻塞同实例的其他
  调用。
- `docs/tool-spec.md` 与实现对齐：状态码 6/90–93 按操作族映射、PRACTICE 结果
  `0x0002`/`0x0004` 的 u64 回退、JSON 键序不是跨工具契约、`get_context`
  示例按键插入序排列。
- AArch64 SPR 表三处编码修正：`CNTV_CTL_EL0` 0x33E31（原误作 CNTP_CVAL 的
  0x33E22）、`CNTV_TVAL_EL0` 0x33E30、`CPACR_EL1` 0x30112（原误作 ACTLR 的
  0x30102）；`docs/tool-spec.md` 同步，SPR 表测试改为按 MRS 编码全量推导。
- `manage_instances` 的 `list` 不再把已断开的会话报为 `connected: true`
  （传输层新增 closed 探测）。
- `delete_breakpoint` 在预列表失败时的降级路径改为按地址逐类删除全部四种
  断点类型（PROGRAM/READ/WRITE/ReadWrite），不再假成功。
- HTTP 监听失败与 stdio 传输初始化失败改为输出到 stderr 后退出，致命启动
  错误不再被静默吞掉。
- `backtrace` 的 `depth=0` 不再误报 `truncated: true`。
- UDP 原始响应状态码 4（RESET）/16（BUSERROR）纳入可识别集合，不再被当作
  未知状态丢弃。
- 脚本头参数的键与值（`type`/`pattern`/`enum` 任一校验方式）拒绝 PRACTICE
  元字符 `&`/`;`/`"` 与控制字符；`set_practice_macro` 的 `value` 拒绝控制
  字符（宏定义为单行 PRACTICE 命令）。
- `read_register` 的 `probe_unit` 探针对非标识符（含非 ASCII 字母/数字/`_`）
  的 `name` 直接回退，不再把调用方文本拼进 PRACTICE 探针命令。
- `per_read_register` 对短读（返回字节少于寄存器宽度）报 `MemoryRead` 错误，
  不再按前缀字节截断解释。
- `get_window_content` 的超长窗口命令报 `ValueError`（RCL 长度字节是 u8，
  超过 240 字节的命令此前会回绕成短命令）。
- 环境变量值统一做首尾空白修剪（`T32_PORT`/`T32_PROTOCOL`/`T32_TIMEOUT` 此前
  不修剪，带空白的值会解析失败）；CLI 显式传入的空白 `--token` 触发"需要
  --bind"的启动错误而非静默走 stdio；`--allow-origin` 条目必须为
  `http(s)://host[:port]` 形，无 scheme 的条目在启动期报配置错误（rmcp 会
  静默丢弃它们，使白名单形同虚设）。
- `load_per_file` 的文件存在性探测移出实例连接锁并放入 `spawn_blocking`
  （冷目录不再阻塞同实例的其他工具调用）。
- `search_memory` 拒绝解码后超过 1 MiB 的 `pattern`；`pattern` 长于整个区间
  时直接返回未找到，不发出任何内存读请求。
- `run_practice_script` 的消息区排干在同一（类型, 文本）行连续 4 次相同后
  提前收敛（当前行语义下的稳定信号），不再空转剩余读数上限。
- PDF 提取后的 TOCTOU 复查绕过校验和缓存：复查命中缓存会返回提取前的
  校验和，使保护静默通过。
- `trace32://hints`、`trace32://skills`（目录与单项）与 `trace32://docs/<name>`
  的资源读取把文件系统操作（提示文件、技能清单与 SKILL.md、文档
  canonicalize）移入 `spawn_blocking`，不再阻塞异步 worker。
- `list_trace32_docs`/`search_trace32_docs` 只列出资源读取器可读的文档名
  （含冒号等非法名字的文件不再被工具面广告而资源面拒绝）；工具面与资源面
  共享同一名字谓词。
- `search_trace32_docs` 在查询有匹配文档但全部提取失败且零命中时输出
  tracing 警告（结果形状不变）。
- `expand_tilde` 接受 Windows 式 `~\` 前缀（与 `~/` 一致展开）。
- `manage_instances` 的 `connect` 动作对已关闭的会话重新拨号：槽内会话因
  连接级错误关闭后（`list` 已报 `connected: false`），此前直接复用死会话并对
  首个请求返回连接错误，现在重拨；拨号失败保留原槽内容。
- 脚本头参数**名**（键）含 PRACTICE 元字符 `&`/`;`/`"` 或控制字符时在解析期
  拒绝（此前只校验值；恶意键仍会进入 DO 命令行的 `name=value` 渲染）。
- 脚本头解析剥离前导 UTF-8 BOM：PowerShell `Set-Content -Encoding UTF8` 写出的
  脚本此前头部被静默丢弃（strict 声明失效、`script_args` 被无视）。
- `trace_read` 分块响应短于请求条数（trace 缓冲耗尽）时保留已到达的完整记录
  并停止后续分块（此前按原始偏移继续读，缺失记录使后续记录错位解码）；响应
  超出请求条数的尾部字节被丢弃。
- `lua_execute` 在发送前校验 `filename`/`input` 长度不超过 u16 线上字段
  （65535 字节），直接使用库 API 时不再静默截断。
- `--allow-origin` 的 authority 形状校验收紧：非数字端口（`host:abc`）、越界
  端口（`host:99999`）、空端口（`host:`）、端口 0、`host:443:*` 与 userinfo
  （`user@host`）在启动期报配置错误——rmcp（http::Uri）此前会静默丢弃这类
  条目或把非数字端口当作未指定端口（匹配任意端口，比预期更宽松）；
  `host:*`（任意端口）与带方括号的 IPv6 字面量（可带端口）保持合法。
- `write_variable` 对超出 i64/u64 范围的整数字符串不再经 f64 中转
  （`"18446744073709551617"` 此前被静默改写为 `1.8446744073709552e19` 再
  发送），改为按原字符串发送并回显。
- 非默认实例的惰性连接路径把已死亡的会话（连接级错误后传输关闭）视同
  空槽自动重拨：此前须显式 `connect` 或 `manage_instances` 的 connect 动作
  才能恢复，死会话会一直报连接级错误；重拨失败保留原槽。
- UDP 重组累计超过 16640 字节（`LINE_MSIZE`）上限不再判定会话死亡：丢弃
  当前部分重组（与接收超时相同的清理）并在本次调用期限内继续等待（超时
  报 `TimeoutError`），会话保持可用，后续请求仍可完成。
- 地址解析拒绝访问类/machine/space 段内含空白的输入（冻结解析错误）：
  `"D :0x1000"` 此前解析成功并把带空白的访问类原样写进线上地址块，
  目标无法接受。

## [0.1.0] - 2026-12-13

### Added
- 60 个 MCP 工具（17 个类别）：连接与状态（`connect`、`disconnect`、`ping`、
  `get_state`、`get_message`）、执行控制（`go`、`break_`、`step`、`step_asm`、
  `step_hll`、`step_over`、`go_up`、`go_return`、`reset_cpu`）、PRACTICE 命令与
  脚本（`run_command`、`evaluate_function`、`run_practice_script`、
  `stop_practice_script`、`get_practice_state`）、skills 脚本
  （`run_skill_script`）、内存、寄存器、断点、变量、符号、PRACTICE 宏、复合工具、
  TRACE32 文档检索、外设描述文件、trace 分析、窗口内容、Lua 与地址翻译。
- stdio MCP 服务器；TRACE32 Remote API（RCL，`RCL=NETASSIST`、默认端口 20000）
  线协议由 Rust 自行实现（TCP/UDP），无额外语言运行时依赖。
- 执行策略 `--execution-policy`：`unrestricted`（全量 60 工具）、`readonly`
  （仅读类）与 `strict`（被动白名单）；策略同时过滤 `tools/list` 并在分派时门控。
- skills 目录机制（`--skills`/`T32_SKILLS`）：`trace32://skills`、
  `trace32://skills/<name>` 资源与 `run_skill_script` 工具；`strict` 策略下脚本头
  必须声明 `"strict": true`。
- MCP 资源：`trace32://docs/<filename>`（`pdftotext` 文本提取 + MD5 校验的磁盘
  缓存）、`trace32://skills`、`trace32://skills/<name>` 与 `trace32://hints`
  （文件内容或目录下的 `AGENTS.md`）。
- PRACTICE 脚本头部声明式参数校验（接口版本、参数声明与 `DO` 参数行渲染）。
- `get_system_info` 结构化系统状态（`instance`、`core`、`state`、`state_name`、
  `state_line`，可选 `include_registers` 全寄存器快照）。
- 统一的结构化错误信封 `{error, message, suggestion}`（`isError` 标记），按错误
  类别与 TRACE32 消息模式生成可操作建议。
- 配置项：`--host`/`--port`/`--protocol`/`--timeout`、`--t32-dir`/`T32SYS`、
  `--hints`、`--skills`、`--cache-dir` 与 `-v`/`-vv` 日志（CLI 优先于环境变量，
  环境变量优先于默认值）。

### Changed
- 跨核寄存器语义（真机验证，双核 Cortex-A53）：窗口寄存器经寄存器对象按核读写；
  SPR 访问类表达式跟随 PowerView 焦点，显式 `core` 会临时切换焦点并在任何路径
  （含失败）恢复；`get_context` 始终读取焦点核并忽略 `core` 参数。
- `break_` 停机有界重试：`Break` 被 "target running" 类瞬态拒绝时重试至多 3 次、
  间隔 100 ms，其他错误立即失败（参数与 `run_until` 超时分支的后续停机共用）。
- `run_until` 超时分支的后续 `break_` 改为有界重试，并随超时结果返回当前位置
  （PC/函数/源码行）；若三次 `Break` 重试均被拒绝，目标可能仍在 running，
  结果会携带失败说明（`note`），提示先查状态再 `break_`。
- `run_practice_script` 检测裸 LF 并执行 `%TEMP%` 中的 CRLF 归一化副本
  （R.2023.02 对 LF-only 脚本解析错乱，真机验证）；中止脚本报
  `script aborted: …` 并发 `ENDDO` 清理残留 PRACTICE 栈帧。
- `get_practice_macro` 改为经生成的 CRLF 读脚本读取宏值（单行命令通道不替换宏
  引用，真机验证）；未定义宏报 `macro <name> is not defined`，不再返回空值。
- `get_message` 按 TRACE32 消息区的"当前行"语义读取（同一行重复返回，非 FIFO
  pop；真机验证），裸 `PRINT` 清行是官方语义的配套机制。

### Fixed
- 连接缺少 `T32_Attach` 导致全部 `0x74` 设备命令（状态/内存/寄存器/断点/符号等）
  以 keepalive 永久挂起、卡死 RCL 主循环的问题：`connect` 现在在传输握手后发送
  `T32_Attach(T32_DEV_ICE)`（真机根因修复）。
- `run_practice_script` 不再把中途中止的脚本报告为 "Script completed"：哨兵行
  之后类型含错误位的消息合并为 `PracticeError`。
- AArch64 `FP`/SPR 回退探针不再依赖 `Register(CurrentEL)`，改用寄存器对象读取
  `X29`，使真机上的读/写/求值回退路径可达。
- 未映射地址的 API code 16（`T32_ERR_STD_BUSERROR`）使用专用建议：总线错误，
  连接健康、勿重连，先在映射区内读（与 code 4 的 RESET 建议同为专用特例）。
- 核号超范围（寄存器 FN2/status 91，`T32_ERR_READREGOBJ_MAXCORE`）映射为专用
  错误与核范围建议，不再提示停机或检查寄存器名。
- 停机持续被拒时错误信封改写为 `halt was rejected while the target is running: …`，
  建议指向重试/查状态/断电重启或重新 `SYStem.Up`，不再出现"先调 break_"的
  自相矛盾建议。
