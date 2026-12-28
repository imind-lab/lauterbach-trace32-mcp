# TRACE32 MCP 服务器工具行为规范

本文件定义 62 个 MCP 工具的外部行为契约：入参、成功结果 JSON 形状、错误语义、副作用、依赖条件与复合工具的降级规则。工具名、参数名、参数类型、默认值与枚举值以 `docs/baseline/contract.json` 为冻结基线；结果形状、固定文本与错误类别以本文件为准。

不在本文件范围内：MCP resources（`trace32://docs/<filename>`、`trace32://hints`）、server instructions 的基础文本（§执行策略 的 policy 段与 §server instructions 的 Instances 段除外）、CLI/环境变量、线协议字节格式。这些由独立文档或实现规范覆盖。

文中“T32”指 Lauterbach TRACE32 调试器；“RCL”指 TRACE32 Remote API（`RCL=NETASSIST`）。

## 通用约定

#### 结果信封与 isError

- 成功：`CallToolResult.content` 仅含一个 `text` 内容块，`isError = false`。
- 纯文本结果：`text` 原文输出，不额外加引号。
- JSON 结果：`text` 为紧凑 JSON 序列化（无空格、无换行）。
- 失败：`content` 仅含一个 `text` 内容块，内容为结构化错误 JSON，`isError = true`：

```json
{"error":"<类别名>","message":"<人类可读消息>","suggestion":"<可操作建议>"}
```

`suggestion` 在无建议时省略（当前仅 `NotImplementedError` 且未命中消息模式覆盖时会出现）。错误对象按键序 `error` → `message` → `suggestion`（结构体字段声明序，非字典序）。

#### 结构化结果（structuredContent）

- JSON 对象结果：`content[0].text` 与既有行为逐字节一致（紧凑 JSON），同时
  携带 `structuredContent`，值为同一 JSON 对象；`text` 解析结果与
  `structuredContent` 相等，客户端可任选其一。
- 非对象 JSON 结果（数组/标量/null）不携带 `structuredContent`，仅 text 块。
  `list_breakpoints` 与 `read_all_registers` 返回顶层 JSON 数组，因此保持
  text-only；其余返回 JSON 的工具均返回对象并携带 `structuredContent`。
- 纯文本结果与错误结果不携带 `structuredContent`。

#### JSON 键序与数值表示

- JSON 对象键序**不构成跨工具契约**：实现按字段插入序输出（`serde_json` 的 `preserve_order`）；客户端不得依赖字典序，需要逐字节匹配时以契约测试冻结的文本为准（例如 `tests/e2e_tools.rs` 对 `get_system_info` 的键序断言）。
- JSON 数组保持业务顺序（如寄存器枚举序、调用栈帧序、文档文件名升序）。
- 整数以 JSON integer 表示；浮点以 JSON number 表示；`NaN`/`±Inf` 无法用 JSON 表示，落入 `json!` 时变为 `null`。
- 字符串中的十六进制：
  - 原始字节串（`read_memory.hex`、`write_memory.data_written`、`disassemble.instructions[].hex`）：小写、每字节两位、无分隔。
  - 数值型 hex（`evaluate_expression.hex`、`per_read_register.hex`、`search_memory.address`、`pc` 等）：`0x` + 最小长度小写十六进制。
  - 地址模型（符号地址、断点 Display 中的地址）：访问类前缀（若有）+ `0x` + **至少 8 位**小写十六进制零填充。

#### 连接前置条件

- 除 `connect`、`disconnect`、`manage_instances` 外，所有工具都要求服务器持有活动连接；未连接时统一返回 `RuntimeError`（`isError=true`）。
- `connect` 可在任意时刻调用；`disconnect` 未连接时也成功；`manage_instances` 自行管理连接槽，`list` 在无会话时也成功。
- 文档工具（`list_trace32_docs`、`search_trace32_docs`）与 PER 文件工具虽只做本地文件操作，同样要求活动连接。

#### 实例选择（`instance`）

- 除 `manage_instances` 外，所有工具的 input schema 都声明可选的整数 `instance`：目标实例的 TRACE32 Remote API 端口（`1..=65535`）。未提供时使用启动配置的默认端口（`Config.port`，默认 `20000`）。它是每次调用的选择器，不是服务器全局状态。
- 非法值 → `ValueError`，在发送任何 RCL 请求前返回；消息为
  `Invalid arguments: invalid instance: <值> (expected a port number 1-65535)`。
  非法值包括 `0`、负值、大于 `65535`、非整数数字（如 `1.5`）、字符串
  （如 `"20001"`）、bool 与显式 `null`。省略该键才使用默认端口。
- 非默认实例在首次调用时惰性连接（空槽即拨号）；连接失败返回与 `connect`
  同款结构化错误。默认实例仍由启动后台任务自动连接，**空槽**未连接时
  **不**触发惰性连接，返回
  `RuntimeError`（行为与单实例版本一致）。`connect`/`disconnect`/
  `manage_instances` 自行管理连接，不经过惰性连接路径。默认实例与非默认
  实例的已死亡会话（连接级错误后传输已关闭）都视同空槽：下一次普通调用
  自动重拨，重拨成功替换槽内会话，重拨失败返回与连接失败同款的结构化错误
  且原死会话保留在槽内（与 `manage_instances` 的 `connect` 动作语义一致）。
  默认端口的重拨前先重复执行 `strict` 策略的“确定拒绝”参数/头部门（见
  §`get_system_info` 与 §`run_skill_script`）：被策略拒绝的调用不拨号、不
  发送任何 RCL 请求；空槽默认实例的 `RuntimeError(not connected)` 优先级
  不变。
- `connect` 的 `port` 在未提供 `instance` 时同时作为实例选择器（会话存入该端口
  的连接槽）；两者同时给出且不一致 → `ValueError`
  `Invalid arguments: connect instance and port must match when both are given`。
  `port: 0` 在创建连接槽之前即被拒绝：`ValueError`
  `Invalid arguments: invalid port: 0 (expected a port number 1-65535)`；
  超出 `u16` 或类型不符仍按 §`connect` 参数表回落到配置端口。
- `disconnect` 关闭所选实例的会话；省略 `instance` 时作用于默认实例。
- `get_system_info.instance` 报告本次调用所选实例，见 §`get_system_info`。
- `manage_instances` 不声明 `instance`；分派忽略该参数（不做校验、不创建连接槽），
  它用 `port` 指定被管理实例（见 §`manage_instances`）。

#### 成功/失败判定的特殊工具

- `disconnect`：从不返回错误。
- `get_context`、`get_source_location`、`evaluate_expression`、`get_system_info`、`backtrace`、`list_functions`、`list_global_variables`：除未连接/入参错误外不返回错误，子查询失败降级为 `null` 或空集合；`get_system_info` 例外：`strict` 策略下 `include_registers=true` 返回 `PolicyError`，见 §`get_system_info`。
- `run_until`：超时或在别的断点提前停止**不是**错误；返回 `reached=false` 的成功结果（`status` 分别为 `timeout`/`stopped_elsewhere`）。
- `evaluate_expression`：表达式求值失败**不是**工具错误；成功结果中带 `error` 字段。
- `load_per_file`：文件不存在**不是**工具错误；返回 `loaded=false` 的成功结果。

## 错误类别与映射

#### 错误信封字段

| `error` 类别名 | 来源错误变体 | `message` 模板 | 基础 `suggestion` |
|---|---|---|---|
| `RuntimeError` | 未连接 | 固定文本（见 §稳定文本） | 固定文本 |
| `ApiConnectionError` | 连接/传输失败、文档检索任务失败 | `TRACE32 connection error: {0}` | 固定文本 |
| `CommandError` | PRACTICE 命令失败 | `{0}` | 固定文本 |
| `FunctionError` | PRACTICE 函数求值失败；状态码 2/3/113/255 | `TRACE32 function evaluation failed: {0}` | 固定文本 |
| `MemoryReadAccessError` | 内存读失败；内存读操作的状态码 6 | `TRACE32 memory read failed: {0}` | 固定文本 |
| `MemoryWriteAccessError` | 内存写失败 | `TRACE32 memory write failed: {0}` | 固定文本 |
| `RegisterError` | 寄存器访问失败/未找到/参数错（三种变体统一为该类别） | `TRACE32 register access failed: {0}` / `Register not found: {0}` / `Register parameter error: {0}` | 固定文本 |
| `BreakpointError` | 断点操作失败、断点地址错 | `TRACE32 breakpoint operation failed: {0}` / `Breakpoint address error: {0}` | 固定文本 |
| `SymbolError` | 符号查询失败 | `TRACE32 symbol query failed: {0}` | 固定文本 |
| `VariableError` | 变量访问失败 | `TRACE32 variable access failed: {0}` | 固定文本 |
| `PracticeError` | PRACTICE 宏/CMM 失败 | `TRACE32 PRACTICE error: {0}` | 固定文本 |
| `ApiError` | 通用 API 错误（无专用映射的状态码） | `TRACE32 API error {code}: {msg}` | 固定文本 |
| `TimeoutError` | 阻塞操作超时 | `TRACE32 operation timed out: {0}` | 固定文本 |
| `ValueError` | 工具入参错误 | `Invalid arguments: {0}` | 固定文本 |
| `PolicyError` | 执行策略禁止该工具、strict 策略拒绝 skill 脚本，或 strict 策略按参数名拒绝 `get_system_info.include_registers`（服务端门控，见 §执行策略） | `tool '{name}' is disabled by the '{policy}' execution policy` / `tool 'get_system_info.include_registers' is disabled by the 'strict' execution policy` / `script '<skill>/<script>' is disabled by the 'strict' execution policy: declare "strict": true in its header` | 固定文本 |
| `NotImplementedError` | 未实现协议变体 | `{0}` | 无（省略） |

完整 `message`/`suggestion` 原文见 §稳定文本。

#### T32 状态码映射

客户端把每次 RCL 调用的状态字节转为上述类别。`90`–`93`（FN1–FN4）与 `6`（访问超时）按操作族解析——任何操作都可能超时，类别应指明实际受害的操作；其余状态码优先于操作族：

| 状态码 | 结果 |
|---|---|
| `0` | 成功 |
| `2` | `FunctionError`，默认消息 `target running (T32_ERR_STD_RUNNING)` |
| `3` | `FunctionError`，默认消息 `target not running (T32_ERR_STD_NOTRUNNING)` |
| `6` | 按操作族映射（内存读 → `MemoryReadAccessError`、内存写 → `MemoryWriteAccessError`、寄存器 → `RegisterError` 等），默认消息 `access timeout, target running` |
| `90`–`93` | 按操作族（FN1–FN4）映射，见下表 |
| `113` | `FunctionError`，默认消息 `T32_ERR_STD_FAILED` |
| `255` | `FunctionError`，默认消息 `T32_ERR_STD_FATAL` |
| 其他 | `ApiError`，携带原始 code 与消息 |

操作族与 FN1–FN4 的映射（无匹配时回落到 `ApiError`）：

| 操作族 | FN1(90) | FN2(91) | FN3(92) | FN4(93) |
|---|---|---|---|---|
| Command | `CommandError` | `ApiError` | `ApiError` | `ApiError` |
| Function | `FunctionError` | `ApiError` | `ApiError` | `ApiError` |
| MemoryRead | `MemoryReadAccessError` | `ApiError` | `ApiError` | `ApiError` |
| MemoryWrite | `MemoryWriteAccessError` | `ApiError` | `ApiError` | `ApiError` |
| Register | `RegisterError`（参数） | `RegisterError` | `RegisterError`（未找到） | `RegisterError` |
| BreakpointWrite | `BreakpointError` | `BreakpointError` | `BreakpointError`（地址） | `BreakpointError` |
| BreakpointRead | `BreakpointError` | `BreakpointError` | `BreakpointError` | `ApiError` |
| Symbol | `SymbolError` | `VariableError` | `ApiError` | `ApiError` |
| Variable | `VariableError` | `VariableError` | `ApiError` | `ApiError` |
| Ping / State / Message / GetMessage / 其他 | `ApiError` | `ApiError` | `ApiError` | `ApiError` |

操作族对应关系：`ping`→Ping；`get_state`→State；`get_message`→Message/GetMessage；`db.cmd`→Command；`db.fnc`→Function；内存读→MemoryRead；内存写→MemoryWrite；寄存器→Register；断点设置/删除→BreakpointWrite；断点列举→BreakpointRead；符号查询→Symbol；变量→Variable。`step`/`step_mode`/`cmm` 与 PRACTICE 宏操作的族无法从允许来源确认，见 §待确认项。

#### 消息模式覆盖

在得到基础 `suggestion` 后，按 `message` 的小写文本依次检查；命中则替换建议：

1. 含 `symbol not found` → 符号加载建议（优先级最高）。
2. 含 `bus error at address spr:` → SPR 地址建议。
3. 含 `wrong parameter type` 且含 `address` → PRACTICE 类型类建议。
4. 含 `unknown register name` → SPR 访问类建议。
5. 含 `register not found` → 寄存器窗口/SPR 建议。
6. 含 `unknown command` → 命令拼写建议。
7. 含 `bus error at address` → 内存访问/`/Nocode` 建议。
8. 含 `target not running` 或 `err_std_notrunning` → 目标未运行建议（已停机或系统 down；
    先查状态，down 时用 bring-up 而非调用 `break_`；**先于**下一条 `target running`
    匹配，避免 T32 的 NOTRUNNING 文本被误当成 running）。
9. 含 `target running` 或 `err_std_running` → 先 `break_` 的建议。
10. 含 `no breakpoint exists` → 断点不存在的建议。
11. 含 `still listed` 且含 `breakpoint` → 删除未生效的建议。
12. 含 `halt was rejected` → 停机请求被拒建议（`break_` 专属包装消息；**先于**第 8/9
    条检查——`break_` 失败时绝不能建议"先调 break_"）。
13. 含 `no such stack frame` → 停机点无栈帧建议（`go_up`/`go_return`；真机观测
    2026-12-15/16：停在复位入口/coredump 循环等无栈帧位置时 `Go.Up`/`Go.Return`
    的稳定拒绝文本，通用"检查命令语法"建议具有误导性）。
14. 含 `t32_err_std_fatal` → T32 致命错误建议（状态 255 为通用致命码；无 Lua
    集成的 T32 构建上 `run_lua_script` 的稳定失败模式，真机观测 R.2023.02）。
15. 含 `tcp handshake with` → 端点非 Remote API 建议（真机观测 2026-12-16：探测端口上的
    HTTP 服务接受 TCP 但对 client-info 帧回 501 文本，触发帧长度错误；建议核对 host/port 与
    config.t32 的 `RCL=NETASSIST/NETTCP`/`PORT`，而非笼统重连）。
16. 含 `tcp connection to` → TCP 连接建立失败建议（拒绝/不可达/超时；同样先核对端点与
    TRACE32 配置再重试）。

所有建议原文见 §稳定文本。

## 参数校验约定

服务器不依赖 JSON Schema 做服务端校验；`inputSchema` 仅用于客户端展示。handler 的实际解析规则如下。

#### 缺失与类型

- 参数缺失、`null`、对象、数组在可选参数上等同于“未提供”，使用默认值；在必填参数上返回 `ValueError`：
  - 必填字符串缺失：`Invalid arguments: tool '<tool>' requires a string argument '<key>'`
  - 部分工具有专用消息（如 `read_memory requires integer 'length'`），见 §稳定文本。
- 字符串参数（`Args::s`）接受：
  - JSON string：原样；
  - JSON number：规范十进制文本（`5` → `"5"`，`5.0` → `"5.0"`）；
  - JSON bool：`"true"` / `"false"`；
  - `null`/object/array：视为缺失。
- 整数参数（`Args::i64`/`u64`）接受：
  - 整数值 JSON number（i64/u64 范围内）；
  - 数字字符串，经 `parse_int` 解析；
  - 小数 JSON number（如 `5.0`）、bool、非数字字符串 → 视为缺失（可选参数用默认值，必填参数报 `ValueError`）。
- 数值参数（`Args::f64`）接受 JSON number，或 `trim()` 后能被 Rust `f64` 解析的字符串（含 `"NaN"`、`"inf"`）；十六进制字符串不接受。
- 布尔参数（`Args::b`）只接受 JSON `true`/`false`；其他类型视为缺失（可选参数走默认值）。

#### 整数文本解析（`parse_int`）

- 先去首尾空白。
- 支持可选符号 `+`/`-`，符号可位于进制前缀之前或之后（如 `+0x10`、`0x-1` 均解析为整数）。
- 前缀：`0x`/`0X` 十六进制、`0b` 二进制、`0o` 八进制；无前缀为十进制。
- 不接受下划线分隔（`1_000` 报错）。
- 失败返回 `ValueError`，消息 `not an integer: '<输入>'`。

#### 十六进制字节串（`hex_decode`）

- 忽略任意空白（空格、制表、换行）；十六进制数字大小写均可。
- 去掉空白后字符数必须为偶数，否则 `ValueError`：`hex string must have an even number of digits, got <n>`。
- 非法字符返回 `ValueError`：`invalid hex digit at position <i> in '<原串>'`。
- 不接受 `0x` 前缀。
- 空串/纯空白解码为空字节序列（长度 0）。

#### 地址形式（`Address::from_string`）

- 语法：`[<访问类>:][<machine>:::][<space>::]<数值>`；各段按下面顺序剥离。
- 访问类：自首个 `:` 起、且该 `:` 后不是第二个 `:` 时，`:` 前的文本为访问类
  （可空），原样保留、大小写不转换，如 `D`、`P`、`ND`、`A`；`:0x100` 得到空
  访问类。
- machine：剩余文本中首个 `:::` 前的文本（可空）。
- space：剩余文本中首个 `::` 前的文本（可空）。因此 `D::0x100` 是
  space=`D`，不是访问类 `D`。
- `<数值>` 按 `parse_int` 解析，但必须是非负且不超过 `u64::MAX`；负值与溢出均拒绝。
- 访问类、machine、space 段内含任何空白字符即整体拒绝（冻结解析错误）：
  访问类会原样进入线上地址块，目标无法接受带空白的段（如 `"D :0x1000"`）。
- machine/space 名称可被解析，但线上地址块的 `MI`/`SI` 标签携带数字 ID 而非名称，
  当前编码不表示它们：任何需要编码地址的工具遇到非空 machine 或 space 时返回
  `ValueError`（`address machine/space prefixes are not supported by the Remote API address encoding`），
  不会静默丢弃前缀而作用到默认 machine/space；空前缀（如 `::0x100`）视为默认。
- 裸地址（无任何前缀）允许，如 `0x20000000`、`4096`。
- 常见有效形式：`D:0x1000`、`P:0x8000`、`cpu0:::0x8000`、`D:cpu0:::0x8000`、
  `myspace::0x100`。
- 失败：`D:0x1000:0x0`（剥掉访问类后数值仍含 `:`）、空串、非数字串。
- 失败消息固定：`cannot parse address '<输入>': expected e.g. '0x20000000' or 'D:0x1000'`（`ValueError`）。
- 地址只做语法解析，不做目标地址范围/可访问性检查；但内存读写与按地址符号查询的**线上地址字段为 32 位**：起始地址或“起始 + 长度 - 1”越过 `u32::MAX` 时在任何 RCL 请求发出前返回 `ValueError`（`address 0x… does not fit in the 32-bit Remote API address field`；覆盖 `read_memory`/`read_memory_typed`/`write_memory_typed`/`write_memory`/`per_read_register` 与 `query_symbol_by_address`；`search_memory` 的区间边界另见其条目）。
- 地址回显（`address` 字段）通常是**入参原样字符串**；由地址模型规范化输出的字段（符号地址、断点 Display）使用“访问类前缀 + `0x` + 至少 8 位小写十六进制”，machine/space 不参与 Display。
- 注意：`read_memory`、`read_memory_typed`、`write_memory_typed`、`write_memory`、`per_read_register`、`search_memory`（经 `parse_int`）对访问类的处理各不相同，见各条目。

#### 数值转换细节

- `core`：寄存器工具转换为 `i16`，`set_breakpoint` 转换为 `u32`；负值视为未指定（不发送 `CO` 标签），超出上界（寄存器工具 `i16::MAX`、`set_breakpoint` `u32::MAX`）报 `ValueError`，不做 Rust `as` 截断。
- `size`：`u64`；`0` 合法。
- `length`：`u64` 后转 `usize`。
- `read_memory_typed`/`write_memory_typed` 的类型/字节序在 handler 内再次校验，非法值返回 `ValueError`（即使 schema 已限定）。

## 执行策略

借鉴官方 `t32mcp` 的执行策略安全模型（见 `docs/official-t32mcp-review.md` P0-1）；
CLI `--execution-policy` / 环境变量 `T32_EXECUTION_POLICY`，**默认
`unrestricted`**（向后兼容：既有部署行为不变）。

**策略定义**

| 策略 | 允许的工具 | 用途 |
|---|---|---|
| `unrestricted`（默认） | 全部 62 个工具 | 与未配置策略时完全一致 |
| `readonly` | 仅"读"类工具（见下） | 只读调查会话：禁止写目标/改执行/跑 PRACTICE |
| `strict` | 仅被动白名单（见下） | 最高防护：只给状态与静态信息，不给目标内容读 |

**工具分类**（分类数据随工具声明位于 `src/catalog/`，由 `tools::policy::class_of` 委托查询；其余工具默认 Read 类）：

| 类 | 判别标准 | 成员 |
|---|---|---|
| `Control` | 改变目标执行或管理实例注册表 | `go` `break_` `step` `step_asm` `step_hll` `step_over` `go_up` `go_return` `reset_cpu` `run_until` `manage_instances` |
| `Write` | 写目标/调试器状态 | `write_memory` `write_memory_typed` `write_register` `write_variable` `set_breakpoint` `delete_breakpoint` `set_breakpoint_at_symbol` `set_practice_macro` `load_per_file` |
| `Practice` | 执行任意 PRACTICE/代码 | `run_command` `run_practice_script` `stop_practice_script` `evaluate_function` `evaluate_expression` `run_lua_script` `run_skill_script` `get_window_content` `snoop_pc` |
| `Read` | 其余全部 | `connect` `disconnect` `ping` `get_state` `get_message` 及全部只读工具 |

**strict 白名单**（冻结；除 `run_skill_script`（Practice，自带 strict
头部门控）外均为 Read 类）：

`connect` `disconnect` `ping` `get_state` `get_message` `get_system_info`
`get_trace_state` `read_trace` `get_practice_state`
`list_trace32_docs` `search_trace32_docs` `address_translate`
`list_per_files` `per_read_register` `run_skill_script`

**行为**

- `tools/list` 仅返回当前策略允许的工具；
- 直接调用不允许的工具 → 服务端返回结构化错误信封，`error` 类别
  `PolicyError`（`isError`），message 与 suggestion 见 §稳定文本；策略在
  运行期不可变更，须重启服务；
- schema 契约（`docs/baseline/contract.json`）冻结**全量** 62 工具，与
  策略无关（策略是运行时过滤，不改变声明面）；
- server instructions 按固定顺序拼接：BASE → policy 段（仅非默认策略）→
  Skills 段（配置了 skill 根时）→ Instances 段（配置了额外实例端口时）→
  hints，段间一个空行；默认 `unrestricted` 且无 skills/额外实例时不追加
  任何段，基线文本逐字节稳定（冻结文本见下）；
- 策略只影响工具可用性，不影响资源（`trace32://docs` / `trace32://hints`）；
- `strict` 与 skills 机制（P2-8）合并使用：`strict` 策略下
  `run_skill_script` 只运行头部声明 `"strict": true` 的 skill 脚本，
  其余 skill 脚本返回 `PolicyError` 且不发送任何 RCL 请求（见
  §`run_skill_script`）；
- `strict` 下 `get_system_info.include_registers` 被参数级拒绝（JSON
  `true` → `PolicyError`，且不发送任何 RCL 请求）。

#### 工具注解（ToolAnnotations）

`tools/list` 为全部 62 个工具声明 MCP `ToolAnnotations`（提示性元数据，不改变
行为），由 `src/tools/policy.rs::class_of` 的执行策略分类派生。四个提示位恒定
全部输出，`title` 不设置：

| 类别 | readOnlyHint | destructiveHint | idempotentHint | openWorldHint |
|---|---|---|---|---|
| `Read`（含 `connect`/`disconnect`） | `true` | `false` | `true` | `false` |
| `Control` / `Write` / `Practice` | `false` | `true` | `false` | `false` |

`readOnlyHint` 描述对调试目标的读写；`connect`/`disconnect` 只管理会话，按
`Read` 类注解。`destructiveHint` 对非只读类保守取 `true`，`idempotentHint`
仅对只读类取 `true`；`openWorldHint` 恒为 `false`（工具只与配置的 TRACE32
实例集合交互：同一主机、按 Remote API 端口选择）。策略过滤只影响 `tools/list`
的成员集合，不改变注解。

### server instructions 的策略段（冻结）

`readonly` 策略追加的文本（逐字节冻结；实现常量 `READONLY_POLICY` 与
`tests/mcp_contract.rs` 中的独立副本逐字节一致）：

```text
Execution policy
- This server runs with the 'readonly' execution policy: tools/list returns
  only read-only tools. Control, write, and PRACTICE tools are unavailable,
  and calling one fails with a PolicyError result. Do not attempt `go`,
  stepping, resets, memory or register writes, breakpoint changes, or
  PRACTICE/script execution.
- Inspect the target with the read-only tools that remain available, such as
  `get_state`, `get_system_info`, `get_context`, `read_memory`, `backtrace`,
  and `disassemble`. If a task needs to change the target, explain that the
  server must be restarted with a less restrictive --execution-policy.
- The policy is fixed at server startup (--execution-policy /
  T32_EXECUTION_POLICY).
```

`strict` 策略追加的文本（逐字节冻结；工具清单须与 `STRICT_WHITELIST`
一致，`tests/mcp_contract.rs` 逐 token 交叉校验）：

```text
Execution policy
- This server runs with the 'strict' execution policy: tools/list returns
  only the passive whitelist, and calling any other tool fails with a
  PolicyError result. The available tools are connect, disconnect, ping,
  get_state, get_message, get_system_info, get_trace_state, read_trace,
  get_practice_state, list_trace32_docs, search_trace32_docs,
  address_translate, list_per_files, per_read_register, and
  run_skill_script.
- `get_system_info` rejects `include_registers` under this policy: there is no
  register snapshot tool.
- `run_skill_script` only runs skill scripts whose header declares
  `"strict": true`; any other skill script call fails with a PolicyError.
- The policy is fixed at server startup (--execution-policy /
  T32_EXECUTION_POLICY).
```

### server instructions 的 Instances 段（冻结）

配置了额外实例端口（`--instance` / `T32_INSTANCES`，即 `Config.instances` 非空）时，
在 policy/Skills 段之后、hints 之前追加本段；未配置额外端口时不追加，默认文本
逐字节不变（`tests/mcp_contract.rs` 以独立副本冻结）。`<comma-separated list>`
由 `Config.instances` 按配置顺序以 `", "` 连接渲染，默认端口不重复列出。以下示例
对应额外端口 `20001, 20002`：

```text
Instances
- This server knows several TRACE32 instances on the same host, addressed by
  their Remote API port. Pass the optional integer `instance` argument to any
  tool except `manage_instances` to target one; omitting it uses the configured
  default port. `manage_instances` addresses an instance with its `port`
  argument instead.
- Configured extra ports: 20001, 20002.
- Non-default instances connect on first use. Use `manage_instances` with
  action "list" for connection state, "connect" or "disconnect" with a port
  to manage a session explicitly.
```

## 结果字段总表

| 字段 | 类型 | 出现位置与含义 |
|---|---|---|
| `action` | string | 执行控制工具：`go`、`break`、`step`、`step_asm`、`step_hll`、`step_over`、`go_up`、`go_return` |
| `address` | string | 回显入参地址、规范化地址（至少 8 位 hex）、或搜索结果地址（最小 hex）；各工具语义见条目 |
| `alias_of` | string | AArch64 `FP` 回退：`"X29"` |
| `ascii` | string | `read_memory`：不可打印字节显示为 `.`；可打印范围 `0x20..=0x7e` |
| `big_endian` | bool/null | `get_system_info`：`SYSTEM.BIGENDIAN()` 原始结果 |
| `breakpoint` | string | 断点 Display 文本（格式见 §稳定文本） |
| `client_note` | string | `query_symbol_by_address`：name 为空时的说明 |
| `columns` | array of string | `snoop_pc`：`SNOOPer.List` 表头列名（宽容解析，见 §`snoop_pc`） |
| `configured` | bool | `manage_instances`：该端口是否为启动时配置的实例端口 |
| `connected` | bool | `manage_instances`：该实例当前是否有活动会话（`connect`/`disconnect` 的结果亦为此字段） |
| `context` | object/null | `snapshot`：`get_context` 结果 |
| `core` | integer/null | `get_system_info`：`CORE()` 的 PowerView 核焦点（非数字/负值为 `null`） |
| `count` | integer | `disassemble`：实际返回的 4 字节指令块数；`list_functions`/`list_global_variables`：`sYmbol.COUNT` 结果 |
| `cpu` | string/null | `get_system_info`：`CPU()` 结果文本；`disassemble`：`CPU()` 的 JSON 文本表示 |
| `cpu_family` | string/null | `get_system_info`：`CPUFAMILY()` 原始结果 |
| `data_written` | string | `write_memory`：入参十六进制串原样 |
| `default_port` | integer | `manage_instances`：启动配置的默认 Remote API 端口 |
| `depth` | integer | `backtrace`：返回帧数 |
| `docs` | array | `list_trace32_docs`：文档对象数组 |
| `dump` | string | `dump_memory_formatted`：hexdump 文本 |
| `duration_ms` | integer | `snoop_pc`：实际采样窗口毫秒数 |
| `enabled` | bool | `set_breakpoint_at_symbol`：恒为 `true` |
| `error` | string | `evaluate_expression`：求值失败原因（成功结果内字段） |
| `fallback` | string | `go_return` 退化时：`"go_up"` |
| `fields` | object | `snoop_pc`：记录行按表头列解析的单元格（无法按已知布局解析时为空对象） |
| `files` | array | `list_per_files`：PER 文件对象数组 |
| `filter` | string | `list_functions`/`list_global_variables`：实际过滤串 |
| `found` | bool | `search_memory`：是否找到 |
| `frame` | integer | `backtrace`：0 起始帧号 |
| `mode` | string | `snoop_pc`：恒 `"PC"` |
| `frames` | array | `backtrace`：帧对象数组 |
| `function` | string/null 或原始 JSON | 当前函数名；`evaluate_function` 中输入表达式回显 |
| `hex` | string/null | 原始字节小写 hex 或 `0x…` 数值 hex |
| `impl` | string | 断点实现枚举：`AUTO`/`SOFT`/`ONCHIP`/`HARD`/`MARK` |
| `instance` | object | `get_system_info`：所选实例 `{name, host, port, protocol}`；`port` 为本次调用选中的 Remote API 端口，`name` 为 `default`（配置端口）或 `instance-<port>` |
| `instances` | array | `manage_instances`：实例对象数组 `{port, configured, connected}`，按 `port` 升序 |
| `instructions` | array | `disassemble`：`{address,hex,text?}` 数组；`text` 仅当 cpu 判定为 AArch64 且解码成功时出现 |
| `items` | array | `list_functions`/`list_global_variables`：恒为 `[]` |
| `length` | integer | 实际字节数/字符字节数 |
| `loaded` | bool | `load_per_file`：是否加载 |
| `lr` | string/null | `get_context`：`Register(LR)` 的 `0x…` 最小 hex |
| `name` | string/null | 符号名、变量名、宏名、寄存器名、PER/文档文件名 |
| `note` | string | 各工具的固定说明（原文见 §稳定文本） |
| `path` | string/null | 符号路径 |
| `pattern` | string | `search_memory`：入参 pattern 原样 |
| `pc` | string/null | 当前 PC 的 `0x…` 最小 hex |
| `pc_fallback` | bool | `disassemble`：PC 读取失败并用 `0x0` 时为 `true` |
| `query` | string | `search_trace32_docs`：入参 query 原样 |
| `raw` | string | `snoop_pc`：采样记录整行原文（始终保留） |
| `reached` | bool | `run_until`：是否在超时前停在请求的 `target` 地址（仅 halted 不够；见 §`run_until`） |
| `records` | array | `snoop_pc`：采样记录数组（`fields` + `raw`） |
| `registers` | array/null | `snapshot`/`get_system_info`：`include_registers=true` 时存在 |
| `result` | 任意 JSON | `evaluate_function`：函数求值结果 |
| `search_range` | string | `search_memory`：`"<start>--<end>"` 原样拼接 |
| `size` | integer/null | 符号大小（字节） |
| `size_kb` | integer | 文档/PER 文件大小，`字节数 / 1024` 取整 |
| `snippets` | array of string | `search_trace32_docs`：命中摘录，仅在有摘录时出现 |
| `source_file` | string/null | 源码文件名 |
| `source_line` | integer/null | 源码行号 |
| `sp` | string/null | `get_context`：`Register(SP)` 的 `0x…` 最小 hex |
| `spr` | string | AArch64 SPR 回退：`0x` + 5 位大写十六进制 |
| `start_address` | string | `disassemble`：起始地址回显 |
| `state` | integer/null | `get_context`/`get_system_info`：目标状态码：0 down、1 bootstall、2 stopped、3 running，其他为 `state_<n>` |
| `state_line` | string/null | `get_system_info`：`STATE.TARGET()` 的 PRACTICE 求值结果（原样） |
| `state_name` | string/null | `get_context`/`get_system_info`：状态名，见 §稳定文本 |
| `status` | string | `running`/`halted`/`completed`/`written`/`timeout`/`stopped_elsewhere` |
| `string` | string | `read_string`：解码后的 C 字符串 |
| `symbol` | string | `set_breakpoint_at_symbol`：入参原样 |
| `target` | string | `run_until`：入参原样 |
| `total` | integer | 文档/PER 列表或搜索结果数量 |
| `truncated` | bool | `backtrace`：`depth > 0 且 帧数 >= depth` |
| `type` | string 或整数 | 断点类型/内存类型回显；`get_message` 消息类型码 |
| `txt_path` | string | 文档文本缓存文件路径；仅当扫描时缓存已存在（名为 `<stem>.<目录 token>.<pdf MD5>.txt`） |
| `unit` | string | 寄存器单元：`CPU`/`FPU`/`VPU`/`SPR` |
| `value` | 任意 JSON | 变量/宏/寄存器/内存标量/PER 寄存器值 |
| `warning` | string | `disassemble`：PC 读取失败说明 |
| `width` | integer | SPR 回退：`bytes * 8` |

## 稳定文本

以下字符串按字节冻结；`{...}` 为运行时插值，其余字符（含空格、标点、破折号、反引号）不得改动。

#### 纯文本成功结果

| 工具 | 文本 |
|---|---|
| `connect` | `Connected to TRACE32 debugger.` |
| `disconnect`（存在连接） | `Disconnected from TRACE32 debugger.` |
| `disconnect`（无连接） | `No active connection.` |
| `ping` | `Ping successful — debugger is reachable.` |
| `run_command` | `Command executed: {command}` |
| `run_practice_script` | `Script completed: {script_path}` |
| `run_skill_script` | `Script completed: {skill_name}/{script_name}` |
| `delete_breakpoint` | `Breakpoint at {address_text} deleted.` |

`run_command` 提供 `device_prompt` 时，`{command}` 位置上渲染的是
`{device_prompt}{command}`（实际执行文本）。

#### 状态与动作枚举

| 名称 | 取值 |
|---|---|
| `state_name`（0–3） | `down`、`bootstall`、`stopped`、`running` |
| `state_name`（其他 n） | `state_<n>` |
| `action` | `go`、`break`、`step`、`step_asm`、`step_hll`、`step_over`、`go_up`、`go_return` |
| `status` | `running`、`halted`、`completed`、`written`、`timeout` |
| `fallback` | `go_up` |

#### 结果内固定说明文本（`note` / `client_note` / `warning` / `error`）

`get_message`（仅当消息文本小写包含 `breakpoint configuration invalid`）：

```text
Breakpoint configuration invalid: the breakpoint cannot be armed at this address on this core (outside the hardware breakpoint range or an invalid configuration). Do not retry different breakpoint implementations — confirm the target state/PC and that the ELF load addresses match the running firmware first.
```

`go_return` 退化：

```text
Go.Return was rejected by TRACE32 (no/too many return points in this function); fell back to Go.Up (leave the current function and return to its caller).
```

`read_register` 的 `FP` 别名回退：

```text
{name} is the AArch64 alias of {real} ({human}) — the same physical register; the T32 register window only lists {real}.
```

其中 `{real}`=`X29`，`{human}`=`frame pointer`，`{name}` 为用户请求名。

`read_register` 的 SPR 回退（未显式指定 `core` / 显式指定 `core` 两个变体）：

```text
AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); read via the SPR access class: {expression} (SPR address = MRS encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR read follows PowerView's current core focus; pass `core` to read a specific core.
AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); read via the SPR access class: {expression} (SPR address = MRS encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR read follows PowerView's core focus, so the explicit `core` is honored by temporarily switching the focus and restoring it afterwards.
```

`write_register` 的 SPR 回退（两个变体，措辞同上）：

```text
AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); written via the SPR access class: {expression} (SPR address = MRS encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR write follows PowerView's current core focus; pass `core` to write a specific core.
AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); written via the SPR access class: {expression} (SPR address = MRS encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR write follows PowerView's core focus, so the explicit `core` is honored by temporarily switching the focus and restoring it afterwards.
```

`read_register` 的 CurrentEL 不可读消息：

```text
{canonical} is not exposed by this TRACE32/per through either the register window or the SPR access class (architecture MRS encoding {encoding}). Read ESR_EL1 / FAR_EL1 / ELR_EL1 / SPSR_EL1, or the CPSR.M field, to determine the exception level.
```

其中 `{canonical}`=`CurrentEL`，`{encoding}`=`S3_0_C4_C2_2 = 0x30422`。

`read_register` 回退失败消息：

```text
register '{name}' not found; alias read '{real}' also failed: {inner}
register '{name}' not found; SPR fallback '{expression}' also failed: {inner}
```

`evaluate_function` 的 `FP` 别名回退：

```text
{name} is the AArch64 alias of {real} ({human}); read as '{expression}'.
```

`evaluate_function` 的 SPR 回退：

```text
Register({name}) is not in the T32 register window (CPU/FPU/VPU only); read via the SPR access class '{expression}' (MRS encoding).
```

`delete_breakpoint` 的两条错误消息：

```text
No breakpoint exists at {address_text}; nothing to delete (T32 would report a fake success here). Use list_breakpoints to see the real breakpoints.
TRACE32 reported success but the breakpoint at {address_text} is still listed; deletion did not take effect.
```

`query_symbol_by_address` 的 `client_note`（name 缺失/为 null/trim 后为空时）：

```text
An empty name means the address is not at a symbol's start address (TRACE32 only names exact symbol starts), not that the lookup failed. Use get_context or query_symbol_by_name to identify the containing function.
```

`disassemble`：

```text
Raw instruction bytes. TRACE32 PRACTICE does not expose a disassembly text function. AArch64 targets are decoded by the server: each instruction gains a text field with the mnemonic; other architectures must be decoded by the caller from the cpu field.
```

PC 回退警告（仅当地址省略且 `Register(PC)` 读取失败）：

```text
Could not read PC register; address defaulted to 0x0. Halt the target before disassembling.
```

`run_until` 超时且成功 halt：

```text
run_until timed out; the target was halted and the current pc/function is shown above. If pc is not near the target address, execution did not reach it (often stuck in a wait/poll loop): analyze the current location instead of blindly retrying or resetting the target.
```

`run_until` 超时且 `break_` 失败：

```text
run_until timed out and the follow-up break_ failed, so the target may still be running. Check get_state and call break_ before reading registers/memory.
```

`set_breakpoint_at_symbol` 的地址字面量说明：

```text
The 'symbol' argument is an address literal; it was used directly as the breakpoint address.
```

`list_functions` / `list_global_variables`：

```text
TRACE32 PRACTICE provides no indexed symbol iteration, so `items` is always empty. `count` = sYmbol.COUNT("{filter}") counts ALL symbol types matching the filter (functions, variables and labels alike), not the number of {kind}. Use query_symbol_by_name to look up individual symbols.
```

其中 `{kind}` 分别为 `functions` 与 `global variables`。

`load_per_file` 文件不存在（作为成功结果的 `error` 字段）：

```text
File not found: {resolved_path}
```

#### 参数/解析错误消息

```text
tool '{tool}' requires a string argument '{key}'
read_memory requires integer 'length'
write_memory_typed requires 'value'
write_register requires 'value'
write_variable requires 'value'
cannot parse address '{input}': expected e.g. '0x20000000' or 'D:0x1000'
not an integer: '{input}'
hex string must have an even number of digits, got {n}
invalid hex digit at position {i} in '{input}'
unsupported data type '{type}'
invalid byteorder '{value}' (expected 'little' or 'big')
value {value} is not an integer
expected an integer
expected a float
value {number} out of range for '{}' ({minimum}..={maximum})
value out of range for 'float' (±3.4028235e38)
count too large
unsupported protocol '{other}' (expected TCP or UDP)
invalid breakpoint type '{value}' (expected PROGRAM, READ, WRITE or RW)
invalid breakpoint implementation '{value}' (expected AUTO, SOFT, ONCHIP, HARD or MARK)
invalid register unit '{value}' (expected CPU, FPU or VPU)
cannot resolve symbol '{symbol}': symbol not found
symbol '{symbol}' resolved without an address
unknown tool: '{name}'
document search task failed: {error}
```

#### 错误 `message` 原文

```text
Not connected to a TRACE32 debugger. Call the 'connect' tool first.
TRACE32 connection error: {detail}
{detail}
TRACE32 function evaluation failed: {detail}
TRACE32 memory read failed: {detail}
TRACE32 memory write failed: {detail}
TRACE32 register access failed: {detail}
Register not found: {detail}
Register parameter error: {detail}
Register parameter error: the requested core id exceeds the number of cores on this target (T32_ERR_READREGOBJ_MAXCORE/WRITEREGOBJ_MAXCORE, FN2 status 91)
TRACE32 breakpoint operation failed: {detail}
Breakpoint address error: {detail}
TRACE32 symbol query failed: {detail}
TRACE32 variable access failed: {detail}
TRACE32 PRACTICE error: {detail}
TRACE32 API error {code}: {detail}
TRACE32 operation timed out: {detail}
Invalid arguments: {detail}
target running (T32_ERR_STD_RUNNING)
target not running (T32_ERR_STD_NOTRUNNING)
access timeout, target running
T32_ERR_STD_FAILED
T32_ERR_STD_FATAL
```

#### 错误 `suggestion` 原文

基础建议：

```text
Call the 'connect' tool first.
Connection lost. Try calling 'connect' again.
Check command syntax. Use 'run_command' help for examples.
Function may not exist or target not halted. Halt with 'break_' first.
Cannot read memory. Halt target with 'break_' and check address/access class.
Cannot write memory. Region may be read-only or protected.
Register access failed. Halt target with 'break_' and check register name.
Breakpoint operation failed. Check address and breakpoint type.
Symbol not found. Ensure debug symbols are loaded.
Variable access failed. Ensure debug symbols are loaded and target is halted.
Check script path and PRACTICE syntax.
Connection state may be stale. Try calling 'ping' or reconnecting.
The operation did not finish in time; check whether the target is halted.
Check the tool's input schema and retry.
```

`Error::Api` 代码特例（`code: 4`）：

```text
The target is in reset (T32_ERR_STD_RESET, code 4) — the debug connection to the core is not usable. Check get_state; bring the system up with run_command("SYStem.Up") or your board bring-up script and retry.
```

`Error::Api` 代码特例（`code: 16`）：

```text
The target answered with a bus error (T32_ERR_STD_BUSERROR, code 16): the address is likely unmapped, protected, or outside the memory this target maps. The connection is fine — do not reconnect. Read a small range inside a mapped region first (check the ELF or board map for valid ranges) and keep reads and searches within it.
```

`Error::Api` 代码特例（`code: 140`）：

```text
T32_ERR_STD_DEBUGPORTFAIL (code 140): TRACE32 could not access the target's debug port. This is a target-side hardware/debug-link failure (target power, JTAG/SWD cable, VTref, reset/security lock) or a wrong SYStem.CONFIG (COREDEBUG/CTI base), not a stale host connection. Do not loop target_setup or SYStem.Up, and do not ping/reconnect to fix it: verify the link and configuration, then report the failure. If you just attached without reset, do not fall back to a cold reset/UP without user approval.
```

（官方 `t32.h`：4 = `T32_ERR_STD_RESET`，123 才是 `T32_ERR_STD_LOCKED`，140 = `T32_ERR_STD_DEBUGPORTFAIL`；16 = `T32_ERR_STD_BUSERROR`。真机验证：R.2023.02 上系统 down 时寄存器对象读取即回状态 4、无 detail；对目标未映射的地址（如超出映射窗口）读内存/搜索内存回状态 16、无 detail，此时连接本身健康——两种情况都只有代码可驱动建议，其余 API 代码保持上面的通用默认。2026-12-17 日志里 `read_memory_typed(0x30040000)` 在真机回 140 无 detail；旧代码落入上面的 “Connection state may be stale” 默认，错误地把健康的宿主机连接当成问题，因此补上 140 的目标调试口诊断。）

消息模式覆盖建议：

```text
Symbol not found. Load debug symbols first with run_command("Data.LOAD.ELF <path/to/file.elf> /nocode").
```

```text
The SPR address is not defined in the loaded per file or is inaccessible in the current debug state. This is not a halt problem: retrying after 'break_' gives the same bus error. Do not guess other SPR addresses; read ESR_EL1 / FAR_EL1 / ELR_EL1 or consult the per file.
```

```text
PRACTICE arguments are type-classed: a bare 0x... literal is INTEGER and ADDRESS-class parameters reject it. Use P:0x... (program space) or D:0x... (data space), or a symbol name; ADDRESS() is not a PRACTICE function. To look up the symbol at an address use the query_symbol_by_address tool.
```

```text
TRACE32's register window only exposes CPU/FPU/VPU registers. On AArch64 targets, system registers (ESR_EL1, SCTLR_EL1, ...) use the SPR access class: evaluate_function("d.l(spr:0x...)") for 32-bit or "d.q(spr:0x...)" for 64-bit; SPR address = MRS encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2. FP is the alias of X29.
```

```text
TRACE32's register window only exposes CPU/FPU/VPU registers. On AArch64 targets, system registers are read through the SPR access class (read_register falls back automatically for known names; otherwise use evaluate_function("d.l/d.q(spr:0x...)")). FP is the alias of X29. Use read_all_registers to see the names this core exposes.
```

```text
The 'core' argument is out of range: core ids run from 0 to the number of cores minus 1 (a dual-core target exposes cores 0 and 1). Check the target's core count in your board configuration; evaluate_function("CORE()") returns the core currently in focus.
```

```text
TRACE32 does not recognize this command name — this is not a syntax/parameter error. Check the exact command spelling with the search_trace32_docs tool (or the TRACE32 documentation); the command may not exist in this T32 version. Window commands such as List.Asm / Data.View only refresh PowerView and do not return data.
```

```text
The target rejected this memory access (unmapped/read-only/protected region or wrong access class), not a command syntax error. Verify the address and access class (D:/P:) and whether the target is halted. If the command was Data.load.elf, it writes PT_LOAD segments to target memory — add /Nocode to load symbols only.
```

```text
The target is not running (T32_ERR_STD_NOTRUNNING) — it is already stopped or the system is down. Check get_state; if the system is down, bring it up with run_command("SYStem.Up") or your board bring-up script instead of calling 'break_'.
```

```text
The target is already running. Call 'break_' first (run_until now stops a running target automatically).
```

```text
The halt point is not inside a call stack frame TRACE32 can unwind (e.g., the reset entry or an idle/dump routine after a crash), so Go.Up / Go.Return cannot find the caller — this is not a command syntax problem. Halt at a location with a valid frame first (set_breakpoint_at_symbol or set_breakpoint on a regular function, then go) and call go_up/go_return from there.
```

```text
T32 answered with a fatal error (T32_ERR_STD_FATAL). On a TRACE32 build without Lua integrated this is how run_lua_script always fails (live-observed on R.2023.02); script through run_practice_script or run_skill_script instead. If the error came from another tool, check the TRACE32 message log with get_message before retrying.
```

连接失败专属建议（模式 15/16；真机观测 2026-12-16）——端点可连但非 Remote API（如
HTTP 服务）与 TCP 建立失败（拒绝/不可达/超时）：

```text
The port accepted the TCP connection but did not answer the TRACE32 Remote API handshake — host/port probably do not point at a TRACE32 Remote API endpoint. Check the endpoint and the TRACE32 config (RCL=NETASSIST/NETTCP and PORT in config.t32), then call 'connect' again with the corrected host/port.
```

```text
The TCP connection to the endpoint could not be established. Check that the host and port are correct and reachable — the port must be a TRACE32 Remote API endpoint (RCL=NETASSIST/NETTCP and PORT in config.t32) — then call 'connect' again.
```

break_ 停机失败专属 message 前缀与建议（bug #11；前缀用于建议模式 12 的匹配）：

```text
halt was rejected while the target is running: {原始错误文本}
```

```text
The Break command was rejected even though the target reports running — the core is likely not responding to the debug halt request (observed live after a session left the target running on a degraded debug link). Retry break_ after a few seconds and check get_state; run the snoop_pc tool to sample where the cores are actually executing (SNOOPer in PC mode) and confirm the hang; if halts keep failing, power-cycle the board or re-run your bring-up script (SYStem.Up) — the debug connection itself is fine and does not need reconnecting.
```

```text
The target system is down (SYStem.Mode Down, get_state state 0). Bring it up with run_command("SYStem.Up") or your board bring-up script, then verify with get_state; memory/register tools need the system up.
```

```text
The breakpoint was not present before the delete; nothing was deleted. Use list_breakpoints to see the real breakpoints and delete by a listed address.
```

```text
The breakpoint is still present after the delete command. Retry delete_breakpoint, or use run_command("Break.Delete <address>").
```

执行策略（`PolicyError`；服务端门控；按工具名的拒绝与 `get_system_info.include_registers` 参数级拒绝）：

```text
tool '{name}' is disabled by the '{policy}' execution policy
```

其 suggestion：

```text
The server runs with the '{policy}' execution policy. This tool is not in the policy's allowed set; start the server with --execution-policy unrestricted (or another policy that includes it) to enable it.
```

strict 策略拒绝 skill 脚本（`PolicyError`）的 message：

```text
script '<skill>/<script>' is disabled by the 'strict' execution policy: declare "strict": true in its header
```

其 suggestion：

```text
The 'strict' execution policy only runs skill scripts whose header declares "strict": true. Start the server with --execution-policy unrestricted or add the declaration to the script header.
```

脚本头部校验（`script_args` 提供时）错误消息（均为 `ValueError`，`Invalid arguments: ` 前缀后接）：

```text
script header is not valid JSON: {e}
script header interface {i} exceeds the supported interface v1; upgrade the server or remove script_args
script header interface {i} is not supported; expected 1 (SCRIPT_INTERFACE_VERSION)
unknown script header key: {key}
script header argument {name} must declare exactly one of type, pattern, or enum
script header argument {name} declares an unknown type {type}
script header argument {name} declares a pattern that is not a string
script header argument {name} declares an enum that is not a string array
unknown script argument: {name}
missing required script argument: {name}
script argument {name} does not match its declared pattern
script argument {name} is not one of the declared enum values
script argument {name} has type {type} but the value is not a string
script argument key or value contains whitespace: pass arguments without spaces or use set_practice_macro instead
```

`script_args` 传参行（校验通过后追加到 `DO` 命令的 `key=value` 行）与脚本头部示例见 `run_practice_script` 参数说明。

#### 固定格式

断点 Display（`set_breakpoint`、`list_breakpoints`、`set_breakpoint_at_symbol` 的 `breakpoint` 字段）：

```text
address: {address}, size: {size|None}, type_: {PROGRAM|READ|WRITE|RW|None}, impl: {AUTO|SOFT|ONCHIP|HARD|MARK|None}, action: NONE, core: {core|None}, enabled: {True|False}
```

- 逗号后一个空格；`enabled` 使用 Rust 布尔拼写 `True`/`False`；`action` 在实测取值 0–4 时均渲染为 `NONE`（其他取值见 §待确认项）。

hexdump（`dump_memory_formatted.dump`）：

```text
{addr:08x}  {hex:<48}  |{ascii}|
```

- 每行 16 字节；地址至少 8 位小写十六进制；hex 字节以单空格分隔并左对齐到 48 字符；行间以 `\n` 连接；空数据输出空字符串。

AArch64 SPR 表达式：`d.l(spr:0x{05X})`（4 字节）或 `d.q(spr:0x{05X})`（8 字节）。

地址模型输出：`[<access>:]0x` + 至少 8 位小写十六进制。

## AArch64 SPR 表

`read_register` 在寄存器窗口报 `Register not found`、且名字命中下表时，自动改用 SPR 访问类读取。查找大小写不敏感、忽略首尾空白。SPR 地址为 MRS 编码：

```text
op0<<16 | op1<<12 | CRn<<8 | CRm<<4 | op2
```

32 位寄存器用 `d.l(spr:0x…)`，64 位用 `d.q(spr:0x…)`。

| 名称 | SPR 地址 | 字节 | 宽度 | 访问表达式 |
|---|---|---|---|---|
| `ESR_EL1` | 0x30520 | 4 | 32 | `d.l(spr:0x30520)` |
| `FAR_EL1` | 0x30600 | 8 | 64 | `d.q(spr:0x30600)` |
| `SCTLR_EL1` | 0x30100 | 4 | 32 | `d.l(spr:0x30100)` |
| `AFSR0_EL1` | 0x30510 | 8 | 64 | `d.q(spr:0x30510)` |
| `AFSR1_EL1` | 0x30511 | 8 | 64 | `d.q(spr:0x30511)` |
| `VBAR_EL1` | 0x30C00 | 8 | 64 | `d.q(spr:0x30C00)` |
| `TTBR0_EL1` | 0x30200 | 8 | 64 | `d.q(spr:0x30200)` |
| `TTBR1_EL1` | 0x30201 | 8 | 64 | `d.q(spr:0x30201)` |
| `TCR_EL1` | 0x30202 | 8 | 64 | `d.q(spr:0x30202)` |
| `MAIR_EL1` | 0x30A20 | 8 | 64 | `d.q(spr:0x30A20)` |
| `PAR_EL1` | 0x30740 | 8 | 64 | `d.q(spr:0x30740)` |
| `CONTEXTIDR_EL1` | 0x30D01 | 8 | 64 | `d.q(spr:0x30D01)` |
| `MIDR_EL1` | 0x30000 | 4 | 32 | `d.l(spr:0x30000)` |
| `MPIDR_EL1` | 0x30005 | 8 | 64 | `d.q(spr:0x30005)` |
| `CPACR_EL1` | 0x30102 | 4 | 32 | `d.l(spr:0x30102)` |
| `CNTKCTL_EL1` | 0x30E10 | 4 | 32 | `d.l(spr:0x30E10)` |
| `ESR_EL2` | 0x34520 | 4 | 32 | `d.l(spr:0x34520)` |
| `FAR_EL2` | 0x34600 | 8 | 64 | `d.q(spr:0x34600)` |
| `SCTLR_EL2` | 0x34100 | 4 | 32 | `d.l(spr:0x34100)` |
| `VBAR_EL2` | 0x34C00 | 8 | 64 | `d.q(spr:0x34C00)` |
| `TTBR0_EL2` | 0x34200 | 8 | 64 | `d.q(spr:0x34200)` |
| `TTBR1_EL2` | 0x34201 | 8 | 64 | `d.q(spr:0x34201)` |
| `TCR_EL2` | 0x34202 | 8 | 64 | `d.q(spr:0x34202)` |
| `MAIR_EL2` | 0x34A20 | 8 | 64 | `d.q(spr:0x34A20)` |
| `ESR_EL3` | 0x36520 | 4 | 32 | `d.l(spr:0x36520)` |
| `FAR_EL3` | 0x36600 | 8 | 64 | `d.q(spr:0x36600)` |
| `SCTLR_EL3` | 0x36100 | 4 | 32 | `d.l(spr:0x36100)` |
| `VBAR_EL3` | 0x36C00 | 8 | 64 | `d.q(spr:0x36C00)` |
| `TTBR0_EL3` | 0x36200 | 8 | 64 | `d.q(spr:0x36200)` |
| `TCR_EL3` | 0x36202 | 8 | 64 | `d.q(spr:0x36202)` |
| `MAIR_EL3` | 0x36A20 | 8 | 64 | `d.q(spr:0x36A20)` |
| `CNTPCT_EL0` | 0x33E01 | 8 | 64 | `d.q(spr:0x33E01)` |
| `CNTVCT_EL0` | 0x33E02 | 8 | 64 | `d.q(spr:0x33E02)` |
| `CNTFRQ_EL0` | 0x33E00 | 8 | 64 | `d.q(spr:0x33E00)` |
| `CNTP_CTL_EL0` | 0x33E21 | 4 | 32 | `d.l(spr:0x33E21)` |
| `CNTV_CTL_EL0` | 0x33E31 | 4 | 32 | `d.l(spr:0x33E31)` |
| `CNTP_TVAL_EL0` | 0x33E20 | 4 | 32 | `d.l(spr:0x33E20)` |
| `CNTV_TVAL_EL0` | 0x33E30 | 4 | 32 | `d.l(spr:0x33E30)` |

别名规则：`FP`（大小写不敏感、忽略首尾空白）是 `X29` 的 ABI 别名，指同一物理寄存器；`FP` 不作为 SPR 查询，回退时按真名 `X29` 读取，并附加 `alias_of: "X29"` 与说明文本。`X29` 本身不是别名。

不可读名单：`CurrentEL`（架构 MRS 编码 `S3_0_C4_C2_2 = 0x30422`）在寄存器窗口与 SPR 访问类均不可读，`read_register` 返回带结论的 `RegisterError`（见 §稳定文本）。除表内名称与 `FP`/`CurrentEL` 外，其他未知名字保留原始错误，不猜测 SPR 地址。

## 1. 连接

### `connect`

**用途**：建立到所选 TRACE32 实例的 Remote API 连接，并在成功时以新连接替换该实例的已有连接。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `node` | string | 否 | `"localhost"` | 任意主机名/IP；缺失或类型不符时回落到服务器 CLI 配置的 host |
| `port` | integer | 否 | `20000` | 任意整数；`0` → `ValueError`；不在 `u16` 范围或类型不符时回落到服务器 CLI 配置的 port；未提供 `instance` 时同时作为实例选择器 |
| `protocol` | string | 否 | `"TCP"` | `TCP`、`UDP`（大小写不敏感）；非法值回落到服务器 CLI 配置的 protocol |
| `timeout` | number | 否 | `60.0` | 任意数值；实际取值收窄到 `[0.1, 3600]` 秒，`NaN` 回落到服务器 CLI 配置的 timeout |
| `instance` | integer | 否 | 配置的默认端口 | 本次调用选择的实例端口（`1..=65535`），见 §实例选择 |

`port` 在未提供 `instance` 时选择会话所属实例：与默认端口不同则存入该端口的连接槽。`instance` 与 `port` 同时给出且不一致 → `ValueError`（消息见 §实例选择）；一致时正常连接。

**成功结果**

纯文本：`Connected to TRACE32 debugger.`

**错误**

以下失败均置 `isError=true`：

- 连接/传输失败 → `ApiConnectionError`。TCP 建立失败（拒绝/不可达/超时）：message 为 `TCP connection to {host}:{port} failed: {原因}` 或 `TCP connection to {host}:{port} timed out`；端口可连但说的不是 Remote API（真机观测 2026-12-16：探测端口上的 HTTP 服务对 client-info 帧回 501 文本，触发帧长度错误）：message 为 `TCP handshake with {host}:{port} failed — the endpoint is not answering the TRACE32 Remote API protocol: {原因}`。两者均有专属建议（§消息模式覆盖 15/16），不再给出笼统的"重连"建议
- 连接超时 → `TimeoutError`（TCP 握手超时保持超时类别——端点可能只是响应慢）
- RCL 握手返回非零状态 → `ApiError`（状态 2/3/113/255 按映射表为 `FunctionError`）
- `instance` 非法或与 `port` 冲突 → `ValueError`（见 §实例选择）
- `node`/`port`/`protocol`/`timeout` 自身不会产生错误：非法/缺失值一律回落默认。

**副作用**：打开 TCP 或 UDP 连接；成功后关闭并替换所选实例的旧连接。失败时保留该实例原连接不变。

**依赖**：TRACE32 已启动并启用 `RCL=NETASSIST`，端口可达。

**降级**：无。

### `disconnect`

**用途**：关闭所选实例的 TRACE32 连接并释放资源；无连接时也安全返回。

**参数**

无工具专属参数；接受通用 `instance` 选择器（见 §实例选择），省略时作用于默认实例。

**成功结果**

- 存在连接：纯文本 `Disconnected from TRACE32 debugger.`
- 无连接：纯文本 `No active connection.`

两种分支均为成功（`isError=false`）。

**错误**

- `instance` 非法 → `ValueError`（见 §实例选择）。
- 其余无工具级错误（传输层异常不属于本工具返回值）。

**副作用**：丢弃并关闭所选实例的连接槽。

**依赖**：无。

**降级**：无。

### `manage_instances`

**用途**：按 Remote API 端口列出、连接或断开 TRACE32 实例（多实例/AMP 设置）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `action` | string | 是 | — | `list`、`connect`、`disconnect` |
| `port` | integer | 否 | 配置的默认端口 | `1..=65535`；仅 `connect`/`disconnect` 使用，`list` 忽略该参数 |

`port` 仅对 `connect`/`disconnect` 有意义；`list` 完全忽略它（即使给出非法值也不报错）。

**成功结果**

`list`：

```json
{"default_port":20000,"instances":[{"port":20000,"configured":true,"connected":true},{"port":20001,"configured":true,"connected":false}]}
```

- `default_port`（integer）：启动配置的默认端口。
- `instances`（array）：已知实例按 `port` 升序（默认端口 + `--instance` 端口 + 任意调用创建过槽的端口）。
  - `port`（integer）：Remote API 端口。
  - `configured`（boolean）：是否为启动时配置的端口（默认端口或 `--instance`）。
  - `connected`（boolean）：该实例当前是否有活动会话；`list` 不建立连接。忙或正在拨号的槽（锁被其他调用持有）按 `connected: false` 报告——`list` 不等待槽锁，也无法证明其中存在活动会话。

`connect`：

```json
{"port":20001,"connected":true}
```

已有**活动**会话时复用，不重复连接；槽内会话已因连接级错误关闭（`list` 报告 `connected:false`）时重新拨号，拨号失败保留原槽并返回连接错误。

`disconnect`：

```json
{"port":20001,"connected":false}
```

无会话时也成功。

**错误**

- `action` 缺失、`null`、对象或数组 → `ValueError`（`Invalid arguments: tool 'manage_instances' requires a string argument 'action'`）；数字/布尔按字符串参数强制转换（`5` → `"5"`、`true` → `"true"`），随后落入未知 action 错误
- `action` 不在枚举内 → `ValueError`：`Invalid arguments: unknown action '<值>' (expected one of: list, connect, disconnect)`
- `connect`/`disconnect` 的 `port` 显式给出但不是 `1..=65535` 整数 → `ValueError`：`Invalid arguments: invalid port: <值> (expected a port number 1-65535)`
- `connect` 连接失败 → 与 `connect` 相同的连接错误（`ApiConnectionError`/`TimeoutError`/`ApiError` 等）

**副作用**：`connect` 建立会话；`disconnect` 关闭会话；`list` 无副作用。

**依赖**：无活动连接要求（该工具管理连接本身）。

**降级**：无。

### `ping`

**用途**：向 TRACE32 发送连通性探测，确认连接仍可用。

**参数**

无参数。

**成功结果**

纯文本：`Ping successful — debugger is reachable.`

**错误**

- 未连接 → `RuntimeError`
- T32 侧非零状态：按 §错误类别与映射；Ping 族常见为 `ApiError`，状态 2/3/113/255 为 `FunctionError`
- 连接丢失/超时 → `ApiConnectionError` / `TimeoutError`

**副作用**：无（只发探测请求）。

**依赖**：活动连接。

**降级**：无。

### `get_state`

**用途**：读取目标当前调试状态码及状态名。

**参数**

无参数。

**成功结果**

```json
{"state":2,"state_name":"stopped"}
```

- `state`（integer）：0 down、1 bootstall、2 stopped、3 running；其他值原样返回。
- `state_name`（string）：上表名称；其他值为 `state_<n>`。

**错误**

- 未连接 → `RuntimeError`
- T32 侧：按 §错误类别与映射；State 族的状态 90–93 为 `ApiError`，2/3/113/255 为 `FunctionError`，6 为 `MemoryReadAccessError`
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：无。

**依赖**：活动连接；目标状态可查询。

**降级**：无。

### `get_message`

**用途**：读取 TRACE32 消息行最近一次输出及其消息类型码。

**语义**（R.2023.02 真机验证）：`T32_GetMessage`（`0x76`）为**当前行**语义——同一行会被重复读出直到被清除（一次 `PRINT` 后连续 30 次读取返回同一行），**不是** FIFO 弹出；官方清行手段是发送一条裸 `PRINT`（api_remote_c.pdf 官方例程注释 "delete previous outputs"）。

**参数**

无参数。

**成功结果**

```json
{"text":"Breakpoint configuration invalid","type":1}
```

- `text`（string）：消息行文本。文本受 Remote API 消息行容量限制（官方 `T32_GetMessage` 把消息文本截断到 **255 字符**，见 `docs/message-channel-audit.md` §2）；本服务器不做本地截断，也**不返回截断标志**——超长消息只返回已截断的文本。
- `type`（integer）：T32 消息类型码（原始 u16）：官方取值 `0` OK、`1` General Information、`2` Error、`8` Status Information、`16` Error Information、`32` Temporary Display、`64` Temporary Information，位可组合；未知位原样返回（见 `docs/message-channel-audit.md`）。
- `note`（string，可选）：当 `text` 小写包含 `breakpoint configuration invalid` 时出现，原文见 §稳定文本。

**错误**

- 未连接 → `RuntimeError`
- T32 侧：按 §错误类别与映射（Message/GetMessage 族均为 `ApiError`/`FunctionError` 等状态映射）

**副作用**：无。

**依赖**：活动连接。

**降级**：无。

## 2. 执行控制

### `go`

**用途**：启动或恢复目标程序执行。

**参数**

无参数。

**成功结果**

```json
{"action":"go","status":"running"}
```

**错误**

- 未连接 → `RuntimeError`
- T32 拒绝（族推断 Command）：FN1 → `CommandError`；状态 2（target running）→ `FunctionError`；其他按 §错误类别与映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：目标从 stopped 进入 running。

**依赖**：活动连接；目标已加载可运行程序。

**降级**：无。

### `break_`

**用途**：暂停目标执行，并返回暂停位置（PC 与符号信息）。

**参数**

无参数。

**成功结果**

```json
{"action":"break","function":"main","pc":"0x5f180","source_file":"main.c","source_line":42,"status":"halted"}
```

- `action`（string）：`break`；`status`（string）：`halted`。
- `pc`（string|null）：`Register(PC)` 的 `0x…` 最小 hex；读取失败为 `null`。
- `function`/`source_file`/`source_line`：基于 PC 的符号解析结果，任一失败为 `null`。

**错误**

- 未连接 → `RuntimeError`
- T32 拒绝（族推断 Command）：按 §错误类别与映射（FN1 → `CommandError` 等）
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**停机有界重试**（bug #11，与 `run_until` 超时分支同参）：`Break` 被"target
running"类拒绝（瞬态拒绝，bug #8 真机观测）时**有界重试**——最多 3 次、间隔
100 ms，任一次成功即停止；其他错误（含超时/传输错误）**立即**失败，不重试。

**停机失败专属信封**：重试耗尽且错误仍属"target running"类时，不透传原始
错误（其建议"先调 break_"与停机动作自相矛盾），改为：

- `CommandError`，message = `halt was rejected while the target is running: {原始错误文本}`（真机场景：上一会话遗留 running + 退化调试链路下，T32 每次约
  3 s 拒绝停机，直至断电重启才恢复）
- suggestion = §稳定文本的停机请求被拒建议（重试/查 get_state/用 `snoop_pc` 采样
  实际执行地址确认 hang/断电重启/重新 SYStem.Up，勿重连——连接本身健康）

**副作用**：目标停止执行。上下文读取失败不影响成功返回。

### `step`

**用途**：按当前调试上下文执行一步（HLL 或 ASM）。

**参数**

无参数。

**成功结果**

```json
{"action":"step","function":"main","pc":"0x5f180","source_file":"main.c","source_line":42,"status":"completed"}
```

字段同 `break_`，`action` 为 `step`、`status` 为 `completed`；PC/符号字段可降级为 `null`。

**错误**

- 未连接 → `RuntimeError`
- T32 侧：按 §错误类别与映射；该操作的操作族待确认（见 §待确认项）
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：目标执行一条指令/一行源码。

**依赖**：活动连接；目标 halted；源码级步进需要调试符号。

**降级**：PC/符号子查询失败时为 `null`，工具仍成功。

### `step_asm`

**用途**：执行一条汇编指令步进。

**参数**

无参数。

**成功结果**

同 `step`，`action` 为 `step_asm`，`status` 为 `completed`。

**错误**

同 `step`（操作族待确认）。

**副作用**：目标执行一条汇编指令。

**依赖**：活动连接；目标 halted。

**降级**：同 `step`。

### `step_hll`

**用途**：执行一行高级语言源码步进。

**参数**

无参数。

**成功结果**

同 `step`，`action` 为 `step_hll`，`status` 为 `completed`。

**错误**

同 `step`（操作族待确认）。

**副作用**：目标执行一行源码。

**依赖**：活动连接；目标 halted；调试符号。

**降级**：同 `step`。

### `step_over`

**用途**：单步跨过当前函数调用（`Step.Over`）。

**参数**

无参数。

**成功结果**

同 `step`，`action` 为 `step_over`，`status` 为 `completed`。

**错误**

- 未连接 → `RuntimeError`
- T32 拒绝（族 Command）→ `CommandError`（FN1）；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：向 T32 发送 `Step.Over`，目标跨过当前调用。

**依赖**：活动连接；目标 halted；调试符号。

**降级**：PC/符号字段可为 `null`。

### `go_up`

**用途**：运行至当前函数返回（`Go.Up`）。

**参数**

无参数。

**成功结果**

```json
{"action":"go_up","function":"caller","pc":"0x5f200","source_file":"main.c","source_line":50,"status":"completed"}
```

**错误**

- 未连接 → `RuntimeError`
- T32 拒绝（族 Command）→ `CommandError`（FN1）；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：发送 `Go.Up`；目标运行并停在调用者处。

**依赖**：活动连接；目标 halted；调试符号。

**降级**：PC/符号字段可为 `null`。

### `go_return`

**用途**：立即从当前函数返回（`Go.Return`）；T32 无法确定返回点时自动退化为 `Go.Up`。

**参数**

无参数。

**成功结果**

普通：

```json
{"action":"go_return","function":"caller","pc":"0x5f200","source_file":"main.c","source_line":50,"status":"completed"}
```

退化：

```json
{"action":"go_return","fallback":"go_up","function":"caller","note":"Go.Return was rejected by TRACE32 (no/too many return points in this function); fell back to Go.Up (leave the current function and return to its caller).","pc":"0x5f200","source_file":"main.c","source_line":50,"status":"completed"}
```

- 退化条件：`Go.Return` 错误消息小写包含 `no return points`、`too many return points` 或 `not in function`。
- 其他错误原样返回，不退化；`Go.Up` 也失败时返回该错误。

**错误**

- 未连接 → `RuntimeError`
- T32 拒绝（族 Command）→ `CommandError`（FN1）；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：发送 `Go.Return`；退化时额外发送 `Go.Up`。

**依赖**：活动连接；目标 halted；调试符号。

**降级**：仅在上述三类返回点错误上退化为 `Go.Up`，并在结果中加入 `fallback`/`note`。

### `reset_cpu`

**用途**：复位目标 CPU 并重新建立仿真（`SYStem.UP` + `Register.RESet`），同时恢复对崩溃目标的控制。属于目标控制工具。

**参数**

无参数。

**成功结果**

```json
{"ok": true}
```

**错误**

- 未连接 → `RuntimeError`
- T32 拒绝（族 State）→ `ApiError`；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：执行 `0x74/0x11` RESET，复位 CPU；正在运行的程序被终止，寄存器/内存回到复位状态。

**依赖**：活动连接。

**降级**：无。

## 3. PRACTICE

### `run_command`

**用途**：执行任意 TRACE32 PRACTICE 命令字符串。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `command` | string | 是 | — | 任意 PRACTICE 命令文本 |
| `device_prompt` | string | 否 | — | 设备提示前缀，例如 `B::`（调试器）或 `::`（T32 OS 层）；非空，仅 ASCII 字母/数字与成对的 `::`，最长 10 字节 |

**成功结果**

纯文本：`Command executed: {executed}`。未提供 `device_prompt` 时
`{executed}` 等于入参 `command`；提供时为 `{device_prompt}{command}`
（无分隔空格），即实际发送给 TRACE32 的文本。

**错误**

- 未连接 → `RuntimeError`
- `command` 缺失/类型不符 → `ValueError`
- `device_prompt` 为空、含白名单外字符或超过 10 字节 → `ValueError`
  （`Invalid arguments: device_prompt may contain only ASCII letters, digits, and '::' pairs (max 10 characters)`），
  且不会发出任何线上请求
- 命令文本过大（编码后超过 Remote API 单帧上限 `0x40f8`，约 16 KB）→ `ValueError`，连接保持可用
- T32 命令失败（族 Command）：FN1 → `CommandError`；状态 2/3/113/255 → `FunctionError`；其他按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：执行任意 PRACTICE 命令，可能改变目标、断点、窗口或文件系统状态。

**依赖**：活动连接。

**降级**：无。

### `evaluate_function`

**用途**：求值一个 PRACTICE 函数表达式并返回结果；对 `Register(NAME)` 提供 AArch64 别名/SPR 回退。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `function` | string | 是 | — | 任意 PRACTICE 函数表达式 |

**成功结果**

普通：

```json
{"function":"Register(PC)","result":389504}
```

`result` 为函数返回值的 JSON 解码结果：bool、整数、浮点、字符串、`null`（空结果）或 `[a,b]`（时间区间）。解码由 RCL 响应中的结果类型码与结果文本共同决定（线协议见 `docs/protocol-spec.md` §3.3.1），冻结规则：

| 类型码 | 结果文本处理 | JSON |
|---:|---|---|
| `0x0001` | 去空白后为 `TRUE()` / `FALSE()` | bool；其他文本 → 去空白后的字符串 |
| `0x0002` | 可带 `0b` 前缀，按二进制解析为 i64（再试 u64） | 整数；解析失败 → 原始文本字符串 |
| `0x0004` | 可带 `0x` 前缀，按十六进制解析为 i64（再试 u64） | 整数；解析失败 → 原始文本字符串 |
| `0x0008` | 去掉末尾 `.`，按十进制解析为 i64（再试 u64） | 整数；解析失败 → 原始文本字符串 |
| `0x0010` | 去空白后按 f64 解析 | 有限值 → 浮点；NaN/inf → `null`；`SNAN`/`-SNAN`/`NAN`/`NaN` → `null`；其他失败 → 去空白后的字符串 |
| `0x0400` | 去掉最后一个字符（时间单位，按 UTF-8 字符边界），按 f64 解析 | 浮点；解析失败 → 原始文本字符串 |
| `0x0800` | 先把 `--` 替换为 `..`，按 `..` 分段；每段去掉最后一个字符后按 f64 解析 | 只保留解析成功的数值，组成数组（可能为空数组） |
| `0x8000` | 忽略文本 | `null` |
| 其他（含 `0x0000`、`0x0020`、`0x0040`、`0x0080`、`0x0100`、`0x0200`、`0x4000`） | 原样文本 | 字符串 |

AArch64 `FP` 别名回退：

```json
{"alias_of":"X29","function":"Register(FP)","note":"FP is the AArch64 alias of X29 (frame pointer); read as 'Register(X29)'.","result":389504}
```

AArch64 SPR 回退：

```json
{"function":"Register(ESR_EL1)","note":"Register(ESR_EL1) is not in the T32 register window (CPU/FPU/VPU only); read via the SPR access class 'd.l(spr:0x30520)' (MRS encoding).","result":0,"spr":"0x30520"}
```

- 回退仅当错误消息小写包含 `unknown register name`，且表达式形如 `Register(NAME)`（忽略大小写与空格）时触发；随后经与 `read_register` 相同的 AArch64 探针（寄存器对象 API 读 `X29` 成功；真机验证 `Register(CurrentEL)` 求值探针在 R.2023.02 上不可用）确认目标，非 AArch64 目标返回原始错误。
- 别名/SPR 读取也失败时返回**原始**错误。

**错误**

- 未连接 → `RuntimeError`
- `function` 缺失/类型不符 → `ValueError`
- 表达式文本过大（编码后超过 Remote API 单帧上限 `0x40f8`，约 16 KB）→ `ValueError`，连接保持可用
- 函数求值失败（族 Function）：FN1 → `FunctionError`；状态 2/3/113/255 → `FunctionError`；6 → `MemoryReadAccessError`；其他按映射

**副作用**：执行 PRACTICE 函数；若函数有副作用（如 `Register.Set`）则生效。

**依赖**：活动连接；目标 halted（多数函数要求）。

**降级**：仅对 `Register(NAME)` 的未知寄存器错误做别名/SPR 回退；失败保留原错误。

### `run_practice_script`

**用途**：阻塞执行一个 TRACE32 PRACTICE CMM 脚本文件。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `script_path` | string | 是 | — | CMM 路径，可含脚本参数 |
| `script_args` | object | 否 | 无 | 脚本入参（键值均为 string）；**仅在提供时**触发脚本头部声明式校验与传参（见下文）；缺失则该调用与既有行为完全一致 |
| `timeout` | number/string | 否 | `300`（秒） | 任意数值；JSON 数字或数字字符串（trimmed）生效；**其余值（缺失/非数字）→ 默认 300 秒上限**（`run_practice_script` 持有共享连接，无界默认会让永不结束的脚本阻塞全部工具与 `stop_practice_script` 中止路径）；≤0/NaN → 0 超时（fire-and-forget：命令仍会发送，但不等待完成）；显式超大值 → 最长可表示时长（此时连接占用同样具有界） |

**成功结果**

纯文本：`Script completed: {script_path}`。

到达条件（`timeout` > 0 的等待模式）：`DO` 命令的 RCL 响应成功 **且** 消息区中本脚本执行窗口内没有错误类型的消息行。

**脚本中止检测（等待模式）**：T32 对 `DO` 的 RCL 响应在脚本中止时**仍为成功**——执行期错误只写入消息区（`api_remote_c.pdf` `T32_Cmd`："Errors caused while executing the command are not reported … use the call `T32_GetMessage()` and check the message type"）。因此等待模式在 `DO` 前先 `PRINT` 一条本次调用唯一的哨兵行（`mcp-script-sentinel-<n>`，进程内递增计数器），`DO` 返回后有界地读取 `T32_GetMessage`（`0x76`，上限 `SCRIPT_MESSAGE_DRAIN_CAP = 512` 次读，读到空行即止；单条消息读取失败（瞬态传输错误）只终止排干、按已读到的行判定，不把已成功的 `DO` 误报为失败）：

- 哨兵行之前读到的行属于更早的活动，全部忽略（防止陈旧错误行误报）；
- 哨兵行之后、消息类型位掩码含错误位（`2` = Error、`16` = Error Information，二者按位检测；来源 `api_remote_c.pdf` `T32_GetMessage`——官方七项类型位可组合，故组合位 `18`（`2|16`）、`26`（`2|8|16`）等同样命中，`8`/`32`/`64` 与不含错误位的未知位不算中止；见 `docs/message-channel-audit.md`）的非空行视为脚本错误，按首次出现顺序去重合并；
- 检测到错误行 → `PracticeError`，消息为 `script aborted: <错误行；错误行…>`（行文本去除首尾空白）；报告错误前发送一条顶层 `ENDDO`（见下方"中止清栈"）；
- 读数达到上限仍未见到哨兵行 → 无法归因，按成功返回（文档化限制）；
- 消息区同一行会被 T32 重复返回多次（每个打开的 AREA 窗口一份），去重依赖文本比较而非读数。最坏情况：一条稳定的非空消息行使排干读满 `SCRIPT_MESSAGE_DRAIN_CAP = 512` 次 `T32_GetMessage` 才结束，期间本调用一直持有该实例的连接槽（排干在 `DO` 响应之后、结果返回之前执行）。

**LF 行尾兼容**：T32（R.2023.02 真机验证）对 **LF-only** 脚本文件解析错乱（例如 `GLOBAL &g1=4711` 报 "illegal macro name"，宏赋值失效、脚本文本错位执行——实测一块来自 Linux 环境的 LF 板级脚本因此从未加载 ELF）。工具在 `DO` 前读取脚本文件字节：检测到裸 `\n`（前一字节非 `\r`）时，把全部行尾归一为 CRLF 写入唯一的临时副本（`%TEMP%/t32-mcp-script-<pid>-<n>-<nonce>-<attempt>.cmm`，以 `create_new`/O_EXCL 创建——绝不跟随或覆盖已存在的文件/符号链接）并 `DO` 该副本（副本路径以双引号包裹：Windows `%TEMP%` 可能含空格，未加引号会被 T32 截断；调用方原始路径仍按原样发送）；否则直接 `DO` 原路径。副本的清理分模式：**等待模式**成功完成（`DO` 响应与消息排干均已消费）后**尽力删除**副本（删除失败不改变脚本结果；删除只发生在 `DO` 响应与排干消费之后——T32 的 `DO` 响应可能早于脚本读完副本，提前删除会与调试器竞态）；`DO`/排干返回错误的等待调用与 **fire-and-forget** 模式（零超时，不等完成）均**保留**副本（调试器可能仍在读取，且无完成点可归因）。副本唯一命名，`create_new` 不覆盖既有文件。文件不可打开（缺失/权限）或副本写入失败 → 回退 `DO` 原路径（由 T32 报告其自身错误，保持既有行为）。真实存在的**非常规文件**（FIFO、目录、设备）与超过 `MAX_SCRIPT_BYTES = 16 MiB` 的文件在读取前即拒绝（`ValueError`，不会阻塞 worker）。成功文本仍报**原始** `script_path`。成功文本在两种模式下相同；哨兵行与消息排干**仅等待模式**执行（fire-and-forget 在 `DO` 响应被消费前即返回，没有可归因的完成点，故不发送哨兵、不排干消息）；CRLF 副本清理仅等待模式成功时发生（见上）。

文件读取在 `spawn_blocking` 中、且在持有实例连接锁之前完成；头部校验与 CRLF 副本同样不占用连接锁。

**脚本头部声明式校验（`script_args` 提供时）**：借鉴官方 t32mcp 的 PRACTICE 脚本头部契约（见 `docs/official-t32mcp-review.md` P0-2）。工具首先读取 `script_path` 引用的本地文件（**server 与脚本同机部署时**；读取失败 → 校验与传参整体跳过，行为与未提供 `script_args` 一致）：

1. 解析文件**起始注释块**（`;` 或 `//` 前缀行，含空行）中的首个完整 JSON 对象——脚本头部。解析前剥离 UTF-8 BOM；仅起始注释块必须为 UTF-8，注释块结束后的脚本正文可为任意字节（非 UTF-8 正文不导致失败），而起始注释块内的非法 UTF-8 按格式错误拒绝。注释放文本中的方括号（`see [README]`）与非 JSON 的 `{name}` 占位符视为散文，不构成头部；完整对象之后的同块文本（补充说明行）忽略；形如 JSON 对象（`{` 后接可选空白与 `"` 或 `}`）却无法解析为对象 → 规则 3 的错误。头部声明：
   - `interface`（可选）：脚本接口版本；`> 1`（`SCRIPT_INTERFACE_VERSION`）→ 拒绝；`0` 或其他 ≠ 1 → 拒绝；
   - `strict`（可选，布尔）：由 `run_skill_script` 在 `strict` 执行策略下强制（脚本须声明 `"strict": true`，否则拒绝且不发送 RCL 请求），`run_practice_script` 只解析不强制；
   - `arguments`（可选，对象）：每个参数名 → `{type|pattern|enum}`（**三选一**，多填或未知键 → 拒绝）+ `optional`（布尔，默认 false）；
   - **未知键 → 拒绝**。
2. 头部不存在 → 不校验、不传参（与官方非 strict 的警告语义对齐为"跳过"，成功文本不变）。
3. 头部存在但 JSON 非法 → `ValueError`（消息固定文本见 §稳定文本）。
4. 校验（无论 `strict` 策略与否——防注入）：
   - 头部未声明 `arguments` → 只接受空对象；
   - 未知参数 → 拒绝；必填缺失 → 拒绝；
   - 值类型：预定义类型按下表正则全匹配：

   | 类型 | 正则 |
   |---|---|
   | `address` | `^[A-Za-z0-9_:.+\-\[\]]+$` |
   | `symbol` | `^[A-Za-z0-9_]+$` |
   | `wildcard` | `^[A-Za-z0-9_:.*?\[\]]+$` |
   | `string` | `^[^"&\x00-\x1f]+$` |
   | `number` | `^[0-9]+\.?$`（PRACTICE 十进制数带尾点） |

   - `pattern` → 全匹配（正则锚定 `\A(?:…)\z`）；**解析期即校验裸形式与锚定形式**，二者任一编译失败 → `ValueError`（例如 `(?x)…# 注释` 的裸形式合法，但闭括号会被注释吞掉，必须在此拒绝而不是调用期 panic）；`enum` → 值必须在列表中；
   - **键与值均不得含空白字符**（传参行按空格分词的硬边界；含空白 → 拒绝，建议改用 `set_practice_macro`）。
   - **键与值（无论 `type`/`pattern`/`enum` 哪种校验方式）均不得含 PRACTICE 元字符 `&`、`;`、`"` 或控制字符**（拼接进 `DO` 参数行/宏定义的注入硬边界 → 拒绝）；**含元字符的键在脚本头解析期即拒绝**（消息含 `must not contain '&', ';', quotes, or control characters`），值在调用期校验。
5. 校验通过 → 传参：`DO` 命令追加一行 `key=value key=value ...`（键值按声明顺序）；脚本侧以 `ENTRY %LINE` 接收整行（与官方一致）。传参行语义（`DO` 参数行 + `ENTRY %LINE`）列入真机复核待办。

**中止清栈**：真机验证（R.2023.02）中止的脚本会留下未闭合的 PRACTICE 栈帧（`PRACTICE.SD()` 保持 >0，且 `PMACRO.RESet` 无法清除），污染后续所有命令（错误行洪流、宏表不可清）；**顶层单行 `ENDDO` 可关闭该残留帧（SD 1→0）**。因此等待模式检测到脚本中止后，先尽力发送 `ENDDO`（结果忽略）再返回错误。

`timeout` ≤ 0（fire-and-forget）不等待完成，**无法**做完成性错误检查；命令发送成功即返回（成功文本保持冻结契约不变，实际完成状态未知）。

**错误**

- 未连接 → `RuntimeError`
- `script_path` 缺失/类型不符 → `ValueError`
- `script_path` 指向真实存在但非普通文件 → `ValueError`：`Invalid arguments: script path is not a regular file: <path>`
- `script_path` 超过 16 MiB → `ValueError`：`Invalid arguments: script file is too large: <path> (limit 16777216 bytes)`
- 命令文本过大（编码后超过 Remote API 单帧上限 `0x40f8`，约 16 KB）→ `ValueError`，连接保持可用
- T32 侧：`DO` 命令本身的 RCL 错误（状态码 90..=93 等）按操作族映射（通常 `PracticeError` 或 `CommandError`，超时为 `TimeoutError`；见 §待确认项）；**脚本中止（RCL 成功但消息区出现错误类型行）→ `PracticeError`（`script aborted: …`）**
- 传输失败 → `ApiConnectionError`

**副作用**：在 T32 侧执行脚本，可能产生任意目标/文件/环境副作用；LF-only 脚本的 CRLF 副本在等待模式成功完成（`DO` 响应与消息排干均已消费）后尽力删除（删除失败不改变结果），`DO`/排干出错的等待调用与 fire-and-forget 模式保留（唯一命名，不覆盖既有文件；见上文"LF 行尾兼容"）。

**依赖**：活动连接；脚本路径对 T32 宿主机可见。

**降级**：无。

### `run_skill_script`

**用途**：从已配置的 skills 根目录运行一个 PRACTICE CMM 脚本。skill 是
一个名字合法（`[A-Za-z0-9_-]+`）且含 `SKILL.md` 的目录，脚本位于其
`scripts/*.cmm`。`strict` 执行策略下只运行头部声明 `"strict": true` 的
skill 脚本（见下方"strict 门控"）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `skill_name` | string | 是 | — | skill 名：非空，仅 ASCII 字母、数字、`_`、`-` |
| `script_name` | string | 是 | — | 脚本名（不含 `.cmm` 扩展名）：非空，仅 ASCII 字母、数字、`_`、`-` |
| `script_args` | object | 否 | 无 | 与 `run_practice_script` 相同：**仅在提供时**触发脚本头部声明式校验与传参 |
| `timeout` | number/string | 否 | `300`（秒） | 与 `run_practice_script` 相同的转换规则（含默认上限、≤0 fire-and-forget、超大值有界） |

**成功结果**

纯文本：`Script completed: {skill_name}/{script_name}`。

到达条件与中止检测与 `run_practice_script` 完全一致：等待模式（`timeout`
> 0）要求 `DO` 的 RCL 响应成功且本脚本执行窗口内消息区无错误类型行；
哨兵/排干/`ENDDO` 清栈、LF→CRLF 副本与 `script_args` 传参语义均复用
同一个共享执行器。

**执行**：校验 skill/脚本名 → 在配置根中发现 skill（同名取首个有效定义）
→ 按名字解析脚本并做规范化包含性检查（见 `src/skills.rs`；与技能发现共用
`scripts/` 直接普通文件遍历：仅直接子项、`*.cmm` 扩展名大小写不敏感、
最终 `canonicalize` 必须仍位于 skill 根内）→
读取脚本并准备 LF 副本 → `DO "<脚本路径>"`。脚本路径始终作为
**一个带双引号的参数**发送（根目录含空格也安全）；路径含 `"`/ASCII 控制
字符/非 UTF-8 时拒绝（`ValueError`）而不发送请求。Windows 扩展长度前缀
（`\\?\`、`\\?\UNC\`）在拼出 `DO` 参数前归一化为普通路径形式
（`C:\…`、`\\server\share\…`）。发现、规范化与脚本读取在
`spawn_blocking` 中、且在取得实例连接锁之前完成（慢速/NFS 根目录不会
阻塞运行时或同实例的其他工具）。

**strict 门控**：服务器以 `strict` 执行策略运行时，本工具在白名单内，
但执行前会读取解析后的脚本文件并解析头部：

- 头部不存在、`"strict"` 不是 `true`，或文件不可读 → `PolicyError`，
  且**不发送任何 RCL 请求**（连哨兵 `PRINT` 也不发送）；
- 头部非法（JSON 解析/接口版本/未知键等）→ `ValueError`（沿用脚本头部
  parse 消息），同样不发送任何请求；
- `"strict": true` → 继续执行。

门控在分派层预检（非默认实例在惰性连接之前、默认实例在死会话重拨之前均
重复该门）：被拒绝的调用不会建立会话（连接握手与 `T32_Attach` 也不会发送）；
空槽默认实例不拨号，仍按未连接优先级处理。

非 `strict` 策略（`unrestricted`）不做该门控；`readonly` 策略在分派层
即拒绝本工具（Practice 类）。

**错误**

- 未连接 → `RuntimeError`（先于一切参数校验）
- `skill_name`/`script_name` 缺失/类型不符 → `ValueError`
- 未配置任何 skills 根 → `ValueError`：`no skills are configured (pass --skills <dir> or set T32_SKILLS)`
- skill 名非法 → `ValueError`：`skill name must contain only letters, digits, '_' and '-': "<value>"`
- script 名非法 → `ValueError`：`script name must contain only letters, digits, '_' and '-': "<value>"`
- 未知 skill → `ValueError`：`unknown skill '<name>' (configured skills: <a, b>)`（无发现时为 `(configured skills: none)`）
- 未知脚本 → `ValueError`：`skill '<skill>' has no script '<script>' (available: <a, b>)`
- 路径不可表示 → `ValueError`：`skill script path contains an unsupported character`
- 解析后的脚本是真实存在但非普通文件 → `ValueError`：`Invalid arguments: script path is not a regular file: <path>`
- 解析后的脚本超过 16 MiB → `ValueError`：`Invalid arguments: script file is too large: <path> (limit 16777216 bytes)`
- strict 拒绝 → `PolicyError`：`script '<skill>/<script>' is disabled by the 'strict' execution policy: declare "strict": true in its header`
- 执行期：与 `run_practice_script` 相同（`PracticeError`（含 `script aborted: …`）/`TimeoutError`/`ApiConnectionError` 等）

**副作用**：在 T32 侧执行脚本，可能产生任意目标/文件/环境副作用；LF-only 脚本的 CRLF 副本在等待模式成功完成（`DO` 响应与消息排干均已消费）后尽力删除（删除失败不改变结果），`DO`/排干出错的等待调用与 fire-and-forget 模式保留（唯一命名，不覆盖既有文件；见上文"LF 行尾兼容"）。

**依赖**：活动连接；`--skills`/`T32_SKILLS` 配置了至少一个 skills 根；
脚本路径对 T32 宿主机可见。

**降级**：无。

### `stop_practice_script`

**用途**：停止正在运行的 PRACTICE 状态机，例如打断一个长时间执行的 `run_practice_script`。目标保持中断时的状态，脚本不可恢复。

**参数**

无参数。

**成功结果**

```json
{"ok": true}
```

**错误**

- 未连接 → `RuntimeError`
- T32 拒绝（族 State）→ `ApiError`；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：发送 `0x72/0x00` PRACTICE stop，中止当前脚本/命令的执行。

**依赖**：活动连接。注意：无法打断由本服务器线程同步占用的进行中 `run_practice_script`（共享连接槽互斥、默认无超时）；其他客户端发起的脚本可被打断。

**降级**：无。

### `get_practice_state`

**用途**：报告 PRACTICE 状态机当前是否正在执行脚本或命令（`T32_GetPracticeState`）。

**参数**

无参数。

**成功结果**

```json
{"running": true}
```

- `running`（bool）：非 0 即真。

**错误**

- 未连接 → `RuntimeError`
- T32 拒绝（族 State）→ `ApiError`（空响应亦同）；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：无（只读查询）。

**依赖**：活动连接。

**降级**：无。

## 4. 内存

### `read_memory`

**用途**：从目标内存读取原始字节，并同时返回十六进制串与 ASCII 文本。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验；可带 `D:`/`P:` 访问类 |
| `length` | integer | 是 | — | 字节数；非整数/负数/类型不符 → `ValueError`；上限 16777216（16 MiB），超过 → `ValueError`（避免拆成数万次往返） |

**成功结果**

```json
{"address":"0x20000000","ascii":"....","hex":"deadbeef","length":4}
```

- `address`（string）：入参原样回显。
- `length`（integer）：实际返回字节数（可能小于请求值）。
- `hex`（string）：小写十六进制，每字节两位，无分隔。
- `ascii`（string）：可打印字节（`0x20..=0x7e`）原样，其余为 `.`。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败或 `length` 缺失/非法 → `ValueError`
- 内存读失败（族 MemoryRead）→ `MemoryReadAccessError`；状态 2/3 → `FunctionError`；其他按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：无（只读）。

**依赖**：活动连接；目标 halted 时读取最可靠。

**降级**：无。

### `read_memory_typed`

**用途**：按指定标量类型与字节序从目标内存读取一个值。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验 |
| `byteorder` | string | 否 | `"little"` | `little`、`big` |
| `type` | string | 是 | — | `int8`、`uint8`、`int16`、`uint16`、`int32`、`uint32`、`int64`、`uint64`、`float`、`double` |

**成功结果**

```json
{"address":"0x20000000","type":"uint32","value":3735928559}
```

- `address`：入参原样；`type`：入参原样。
- `value`（number|null）：按类型/字节序解码的值。若 T32 返回字节不足，右侧补 0 后解码；非有限浮点结果为 `null`（JSON 无法表示）。

**错误**

- 未连接 → `RuntimeError`
- `address`/`type`/`byteorder` 非法 → `ValueError`（`unsupported data type ...` / `invalid byteorder ...`）
- 内存读失败（族 MemoryRead）→ `MemoryReadAccessError`；其他状态按映射

**副作用**：无。

**依赖**：活动连接；目标 halted。

**降级**：无。

### `write_memory_typed`

**用途**：按指定标量类型与字节序向目标内存写入一个值。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验 |
| `byteorder` | string | 否 | `"little"` | `little`、`big` |
| `type` | string | 是 | — | `int8`、`uint8`、`int16`、`uint16`、`int32`、`uint32`、`int64`、`uint64`、`float`、`double` |
| `value` | 无 JSON type 约束 | 是 | — | 整数类型：整数值 JSON number（整数值浮点可用，`3.9`/`"5"` 拒绝），且须在对应 dtype 范围内；`float`/`double`：JSON number |

**成功结果**

```json
{"address":"0x20000000","status":"written","type":"uint32","value":3735928559}
```

- `value`（任意 JSON）：入参**原样回显**（不规范化）。
- `status`：固定 `written`。

**错误**

- 未连接 → `RuntimeError`
- `value` 缺失 → `ValueError`（`write_memory_typed requires 'value'`）
- 类型/字节序非法、整数越界或非整数、`float` 超范围、`float`/`double` 为非有限值（NaN/无穷）→ `ValueError`
- 内存写失败（族 MemoryWrite）→ `MemoryWriteAccessError`；其他状态按映射

**副作用**：按类型宽度修改目标内存；只写指定字节数，不做读改写。

**依赖**：活动连接；目标 halted；目标内存可写。

**降级**：无。

## 5. 寄存器

### `read_register`

**用途**：按名称读取一个 CPU/FPU/VPU 寄存器；对 AArch64 提供 `FP`→`X29` 与系统寄存器 SPR 回退。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `name` | string | 是 | — | 寄存器名，如 `PC`、`SP`、`R0` |
| `core` | integer | 否 | — | 目标核号；`0..=32767`，负值视为未指定，超出报 `ValueError`。核号超出目标实际核数（如双核目标传 2）时 T32 回 **FN2/status 91**（官方 `T32_ERR_READREGOBJ_MAXCORE`，0x1031），映射为 `RegisterError` 并附核范围建议 |

**成功结果**

普通（字段中 `None` 的项省略）：

```json
{"core":0,"name":"PC","unit":"CPU","value":389504}
```

- `core`（integer，可选）：核号；缺失则省略。
- `fvalue`（number，可选）或 `value`（integer，可选）：浮点或整型寄存器值；另一项省略。
- `name`（string）、`unit`（string）：寄存器名与单元。`name` 始终回显：优先使用目标返回的 `NM` 名，目标未返回时（R.2023.02 真机寄存器对象读取不带 `NM` 标签，2026-12-16 智能体链路实测）回退为请求名；`unit` 经 CPU/FPU/VPU 探针判定，始终存在。

`FP` 别名回退（在普通结果上追加）：

```json
{"alias_of":"X29","core":0,"name":"FP","note":"FP is the AArch64 alias of X29 (frame pointer) — the same physical register; the T32 register window only lists X29.","unit":"CPU","value":389504}
```

SPR 回退：

```json
{"core":0,"name":"ESR_EL1","note":"AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); read via the SPR access class: d.l(spr:0x30520) (SPR address = MRS encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR read follows PowerView's core focus, so the explicit `core` is honored by temporarily switching the focus and restoring it afterwards.","spr":"0x30520","unit":"SPR","value":0,"width":32}
```

- 跨核语义（R.2023.02 真机验证修订）：SPR 访问类表达式（`d.l/d.q(spr:…)`）**跟随 PowerView 当前核焦点**，寄存器对象的 `CO` 标签对该通道无效（真机实测）；显式 `core` 现通过 `CORE()` 查询焦点 → `CORE <n>.` 切换 → 执行表达式 → 恢复原焦点实现。未显式指定 `core` 时行为不变（读焦点核）。焦点查询/切换失败时报 `RegisterError`（不静默读错核）。

- 回退触发条件（R.2023.02 真机验证修订）：寄存器对象读取失败且错误为 `RegisterNotFound`（错误类别，或**寄存器族**错误〔`Register`/`RegisterParameter`〕的消息小写含 `register not found`——子串扫描仅限寄存器族，无关错误即使携带该文本也不得触发回退；真机上 T32 对未知寄存器名回 **状态 92 "function-specific error FN3"**，映射为该类别），随后经 **AArch64 探针**（寄存器对象 API 读 `X29` 成功——`X` 命名寄存器仅存在于 AArch64，且与回退重试同一条 API）确认目标为 AArch64；非 AArch64 目标直接返回原始错误，不发送 `Register(X29)`/`d.l(spr:…)` 等 AArch64-only 表达式。早先用 `Register(CurrentEL)` 求值或 `CPU()` 名单做探针：`CPU()` 名单漏主流核，而 `Register(CurrentEL)` 在真机 R.2023.02 Cortex-A53 上被求值通道拒绝（"unknown register name: CURRENTEL"），导致回退在真机上不可达——已废弃。
- `CurrentEL` 走不可读分支，返回 `RegisterError`。
- 探针缓存：`unit` 探针与 AArch64 探针（读 `X29`）只在明确结果（成功，或明确不支持/未找到等非瞬态错误）时缓存；瞬态失败不缓存，下次调用重新探测。瞬态判定覆盖：目标 running/down 类拒绝、超时、连接错误，以及**未映射**的 `Api` 状态码；FN 族状态 91/92/93（核号超范围/未找到等目标对本寄存器表达式的明确回答）视为可缓存的确定结果，**不**归入瞬态。

**错误**

- 未连接 → `RuntimeError`
- `name` 缺失/类型不符、`core` 越界（> 32767）→ `ValueError`
- 寄存器失败（族 Register）：状态 90/93 → `RegisterError`；91 → `RegisterError`（FN2 核号超范围，见参数表与 §错误 `suggestion` 原文）；92 → `RegisterError`（未找到），并可能进入 AArch64 回退
- 回退失败 → `RegisterError`（见 §稳定文本）
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：无。

**依赖**：活动连接；目标 halted；AArch64 系统寄存器依赖目标 `per` 定义。

**降级**：寄存器未找到时尝试 `FP` 别名与已知 SPR；仍失败则返回 `RegisterError` 或原始错误。

### `read_all_registers`

**用途**：枚举读取寄存器列表，可按核与单元过滤。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `core` | integer | 否 | — | 目标核号；`0..=32767`，负值视为未指定，超出报 `ValueError` |
| `unit` | string | 否 | — | `CPU`、`FPU`、`VPU`（大小写不敏感） |

**成功结果**

JSON 数组，每项为 `read_register` 的寄存器对象（`core`/`value` 等字段可选；`name` 始终回显枚举名）：

```json
[{"core":0,"name":"PC","unit":"CPU","value":389504},{"fvalue":1.5,"name":"F0","unit":"FPU"}]
```

未指定 `unit` 时，单个寄存器读取失败的元素为 `null`（保留槽位，使部分枚举可与完整枚举区分）；指定 `unit` 时，读取失败的寄存器单元未知，无法证明属于所请求单元，因此**省略**而不放入 `null`——过滤结果只含寄存器对象。但连接级错误（`Connection`/`Timeout`/`NotConnected`）不按单寄存器降级，而是终止并传播整个调用。

**错误**

- 未连接 → `RuntimeError`
- `unit` 非法 → `ValueError`（`invalid register unit ...`）；`core` 越界（> 32767）→ `ValueError`
- 寄存器枚举失败（族 Register）→ `RegisterError`；其他状态按映射
- 枚举或读取寄存器时遇到连接级错误（`ApiConnectionError`/`TimeoutError`/`RuntimeError` 未连接）→ 原样传播整个调用，不降级为空值

**副作用**：无。

**依赖**：活动连接；目标 halted。

**降级**：单个寄存器读取失败时，未过滤结果中该元素为 `null`；指定 `unit` 时该元素省略（见 §成功结果）。连接级错误不降级，整体传播。

### `write_register`

**用途**：按名称向 CPU/FPU/VPU 寄存器写入数值。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `name` | string | 是 | — | 寄存器名 |
| `value` | 无 JSON type 约束 | 是 | — | 整数（CPU/VPU）或浮点（FPU）；原样传给客户端 |
| `core` | integer | 否 | — | 目标核号；`0..=32767`，负值视为未指定，超出报 `ValueError`。核号超出目标实际核数时报 FN2/status 91（官方 `T32_ERR_WRITEREGOBJ_MAXCORE`，0x1041），映射同 `read_register` |

**成功结果**

寄存器对象，形状同 `read_register` 普通结果（字段可省略）：

```json
{"core":0,"name":"PC","unit":"CPU","value":389504}
```

- `name` 回显优先使用目标返回的 `NM` 名，目标未返回时回退为请求名（与 `read_register` 一致）。

**错误**

- 未连接 → `RuntimeError`
- `name` 缺失、`value` 缺失、`core` 越界（> 32767）→ `ValueError`
- 寄存器写失败（族 Register）→ `RegisterError`；其他状态按映射

**副作用**：修改目标寄存器；可能影响程序执行（如写 PC）。

**依赖**：活动连接；目标 halted。

**降级**：寄存器未找到时尝试 `FP` 别名与已知 SPR（AArch64 回退，与 `read_register` 相同）；SPR 写在显式 `core` 下同样经焦点切换/恢复执行。

## 6. 断点

### `set_breakpoint`

**用途**：在目标地址设置一个类型化断点。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验 |
| `core` | integer | 否 | — | 目标核号；`0..=4294967295`，负值视为未指定，超出报 `ValueError` |
| `enabled` | boolean | 否 | `true` | 仅 JSON bool 生效；其他类型按 `true` |
| `impl` | string | 否 | `"AUTO"` | `AUTO`、`SOFT`、`ONCHIP`、`HARD`、`MARK`（大小写不敏感） |
| `size` | integer | 否 | — | 断点大小（字节） |
| `type` | string | 否 | `"PROGRAM"` | `PROGRAM`、`READ`、`WRITE`、`RW`（大小写不敏感） |

**成功结果**

```json
{"address":"0x08000100","breakpoint":"address: 0x08000100, size: None, type_: PROGRAM, impl: AUTO, action: NONE, core: None, enabled: True","function":"main","impl":"AUTO","source_file":"main.c","source_line":42,"type":"PROGRAM"}
```

- `address`（string）：入参原样。
- `breakpoint`（string）：断点 Display 文本，格式见 §稳定文本。
- `type`/`impl`（string）：入参原样，缺失时为默认值。
- `function`/`source_file`/`source_line`：对地址数值规范化后拼成 `D:0x<hex>` 做符号解析（入参是否带访问类不影响）；失败为 `null`。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败、`type`/`impl` 非法、`core` 越界（> 4294967295）→ `ValueError`
- 断点设置失败（族 BreakpointWrite）→ `BreakpointError`（含地址错误）
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：通过类型化断点 API 创建断点（非 `Break.Set` 文本命令）。

**依赖**：活动连接；符号加载仅影响 `function`/`source_*` 是否有值。

**降级**：符号解析失败时三个符号字段为 `null`，断点仍成功。

### `list_breakpoints`

**用途**：列出当前所有断点，并尽力附加每个断点的符号位置。

**参数**

无参数。

**成功结果**

JSON 数组；每项：

```json
[{"breakpoint":"address: 0x0005f180, size: 1, type_: PROGRAM, impl: AUTO, action: NONE, core: None, enabled: True","function":"main","source_file":"main.c","source_line":42}]
```

- 每项恒有 `breakpoint`（Display 文本）。
- 仅当断点带地址时，追加 `function`/`source_file`/`source_line`（失败为 `null`）；无地址时仅 `breakpoint`。

**错误**

- 未连接 → `RuntimeError`
- 断点枚举失败（族 BreakpointRead）→ `BreakpointError`；其他状态按映射

**副作用**：无。

**依赖**：活动连接。

**降级**：每个断点的符号解析失败只影响该字段（`null`）。

### `delete_breakpoint`

**用途**：删除指定地址的断点，并验证删除确实生效。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验 |

**成功结果**

纯文本：`Breakpoint at {address_text} deleted.`（`{address_text}` 为入参原样）。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败 → `ValueError`
- 删除前列举成功且不存在数值相等的断点 → `BreakpointError`（消息见 §稳定文本；建议被模式覆盖）
- 删除后回读仍存在 → `BreakpointError`（消息见 §稳定文本）
- 删除命令失败（族 BreakpointWrite）→ `BreakpointError`
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：删除匹配地址的断点。删除前会列举一次断点；列举失败时跳过存在性校验（降级），仍执行删除；删除后仅在“删除前存在”且回读成功时校验消失。

**依赖**：活动连接；列举能力（仅用于验真，失败不阻断删除）。

**降级**：`list_breakpoints` 失败时不报错、不阻断删除（无法验证时按原行为删除）。

## 7. 变量

### `read_variable`

**用途**：按源码级名称读取一个标量程序变量。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `name` | string | 是 | — | 源码变量名，可含模块路径；仅允许 ASCII 字母、数字与 `_` `.` `:` `\` `[` `]`（括号、引号、运算符、空白 → `ValueError`，防止经由 `Var.VALUE(<name>)` 执行目标函数） |

**成功结果**

```json
{"name":"myVar","value":42}
```

`value` 为解码结果：bool、整数、浮点、字符串、`null`（空）或 `[a,b]`（时间区间）。

**错误**

- 未连接 → `RuntimeError`
- `name` 缺失/类型不符 → `ValueError`
- `name` 含不允许字符 → `ValueError`：`Invalid arguments: invalid variable name: "<name>" (allowed: ASCII letters, digits, and '_ . : \ [ ]' characters)`
- 变量读取失败（族 Variable）→ `VariableError`；其他状态按映射

**副作用**：无。

**依赖**：活动连接；调试符号已加载；目标 halted。

**降级**：无。

### `write_variable`

**用途**：按源码级名称向一个标量程序变量写值。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `name` | string | 是 | — | 源码变量名；字符集合与 `read_variable` 相同 |
| `value` | 无 JSON type 约束 | 是 | — | 整数或浮点；字符串会尝试解析为整数/浮点，失败则按原字符串传递（超出 i64/u64 范围的整数字面量按原字符串传递，不做有损 f64 中转） |

**成功结果**

```json
{"name":"myVar","value":42}
```

`value` 为**规范化后**的值：JSON number 原样；字符串先 `parse_int`（i64/u64），
超出 64 位范围的整数字面量保留原字符串（f64 中转会静默改写数字位），
非整数字符串再解析 f64，仍失败保留原字符串；其他 JSON 类型原样。

**错误**

- 未连接 → `RuntimeError`
- `name` 缺失、`value` 缺失 → `ValueError`
- `name` 含不允许字符 → `ValueError`（消息同 `read_variable`）
- 规范化后为字符串且含控制字符（`char::is_control`）→ `ValueError`：`write_variable string value must not contain control characters`（不发送请求）
- 变量写失败（族 Variable）→ `VariableError`；其他状态按映射

**副作用**：修改目标程序变量值。

**依赖**：活动连接；调试符号已加载；目标 halted。

**降级**：无。

## 8. 符号

### `query_symbol_by_name`

**用途**：按名称查询调试符号（函数、变量、标签）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `name` | string | 是 | — | 符号名，可含模块路径 |

**成功结果**

```json
{"address":"0x0005f180","name":"main","path":"main.c","size":64}
```

- `address`（string|null）：地址模型输出（至少 8 位 hex）；无地址为 `null`。
- `name`（string|null）、`path`（string|null）、`size`（integer|null）。

**错误**

- 未连接 → `RuntimeError`
- `name` 缺失/类型不符 → `ValueError`
- 符号查询失败（族 Symbol）：FN1 → `SymbolError`；FN2（状态 91）→ `VariableError`（映射表既有行为）；其他按映射

**副作用**：无。

**依赖**：活动连接；调试符号已加载。

**降级**：无。

### `query_symbol_by_address`

**用途**：查询给定目标地址处的调试符号。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验 |

**成功结果**

```json
{"address":"0x0005f184","name":"main","path":"main.c","size":64}
```

当 `name` 缺失、为 `null` 或 trim 后为空时，追加：

```json
{"address":"0x0005f184","client_note":"An empty name means the address is not at a symbol's start address (TRACE32 only names exact symbol starts), not that the lookup failed. Use get_context or query_symbol_by_name to identify the containing function.","name":"","path":null,"size":null}
```

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败 → `ValueError`
- 符号查询失败（族 Symbol）→ 同 `query_symbol_by_name` 的映射
- 空 name 不是错误。

**副作用**：无。

**依赖**：活动连接；调试符号已加载。

**降级**：无（空 name 通过 `client_note` 说明）。

## 9. PRACTICE 宏

### `get_practice_macro`

**用途**：读取一个全局 PRACTICE 宏的当前值。

**机制**（R.2023.02 真机验证修订）：Remote API 的**单行命令通道不解析 PRACTICE 宏引用**——`PRINT &<name>` 报 "operand expected"，`PRINT "&<name>"` 字面输出；宏引用只在 `DO` 脚本内替换。而写入路径的单行 `GLOBAL &<name>` + `&<name>="<value>"` 确实生效（脚本内可见）。因此：

- **写**（`set_practice_macro`）：单行 `GLOBAL &<name>`（已存在时报错，忽略）+ `&<name>="<value>"`（引号加倍转义），机制不变。
- **读**（本工具）：生成临时脚本 `%TEMP%\t32-mcp-macro-<n>.cmm`（**CRLF 行尾**——T32 对 LF-only 脚本报 "illegal macro name" 类错误）：

  ```text
  PRINT "mcp-macro=&<name>"
  ENDDO
  ```

  先读一次消息行丢弃当前行，`DO` 该脚本，然后轮询 `T32_GetMessage`（`0x76`，**当前行语义**：返回消息区最新一行，不清空）直到出现 `mcp-macro=` 前缀行（上限约 3 秒；该窗口对**每次消息等待**单独限时——单个 `T32_GetMessage` 响应被延迟时按剩余窗口计时，不落到客户端级超时）。`value` 为前缀后的文本（trimmed）。字符串宏原样替换；数值宏会带 PRACTICE 格式装饰（如 `0x` 前缀）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `name` | string | 是 | — | 宏名（不带前导 `&`）；仅允许字母/数字/`_`（名字要嵌入生成脚本，拒绝其余字符以防注入），否则 `ValueError` |

**成功结果**

```json
{"name":"myMacro","value":"hello"}
```

- `name`（string）：客户端返回的宏名。
- `value`（string）：`mcp-macro=` 消息行前缀之后的文本（trimmed）。

**错误**

- 未连接 → `RuntimeError`
- `name` 缺失/类型不符 → `ValueError`
- `name` 含非法字符 → `ValueError`（`macro name must contain only letters, digits, and '_'`）
- 读取脚本执行失败（消息区出现错误行，类型位 `2|16`）→ `PracticeError`
- **宏不存在**：PRACTICE 对未定义宏的引用**不报错**——`&<name>` 字面留在行中（真机验证）。工具识别 `mcp-macro=&<name>` 的字面行 → `PracticeError`（`macro <name> is not defined`）
- 轮询窗口内未见 `mcp-macro=` 行 → `PracticeError`（`macro read timed out`）
- 临时脚本写入失败 → `PracticeError`

**副作用**：向消息区写入一条 `PRINT` 输出；在 `%TEMP%` 写入并尽力删除一个小脚本文件。

**依赖**：活动连接；对 `%TEMP%` 的写权限。

**降级**：无。

### `set_practice_macro`

**用途**：设置一个全局 PRACTICE 宏的值。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `name` | string | 是 | — | 宏名（不带前导 `&`） |
| `value` | string | 是 | — | 宏值；PRACTICE 中始终按字符串处理；数字/bool 会转为字符串；含控制字符（U+0000..=U+001F/U+007F）→ `ValueError`（定义为单行 PRACTICE 命令） |

**成功结果**

```json
{"name":"myMacro","value":"hello"}
```

两字段均为入参（经字符串化后）原样回显。

**错误**

- 未连接 → `RuntimeError`
- `name`/`value` 缺失或类型不符 → `ValueError`
- 宏设置失败 → 通常为 `PracticeError`（操作族待确认）；其他状态按映射

**副作用**：修改 PRACTICE 全局宏，可能影响后续脚本/命令。

**依赖**：活动连接。

**降级**：无。

## 10. 复合工具

### `get_context`

**用途**：一次性返回目标上下文：状态、PC/SP/LR、当前函数与源码位置、CPU 名称。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `core` | integer | 否 | — | 接受但**被忽略**（handler 不使用） |

**成功结果**

```json
{"cpu":"Cortex-A53","lr":"0x5f100","sp":"0x8000","state":2,"state_name":"stopped","pc":"0x5f180","function":"main","source_file":"main.c","source_line":42}
```

- `state`/`state_name`：同 `get_state`；失败为 `null`。
- `pc`/`sp`/`lr`：`Register(...)` 的 `0x…` 最小 hex；失败为 `null`。
- `function`/`source_file`/`source_line`：基于 PC 的符号解析；PC 不可用或解析失败为 `null`。
- `cpu`：`CPU()` 原始结果；失败为 `null`。

**错误**

- 仅未连接 → `RuntimeError`。所有子查询失败均降级为 `null`。

**副作用**：无（只读查询）。

**依赖**：活动连接；符号加载仅影响函数/源码字段。

**降级**：每个字段独立降级为 `null`；工具始终成功（除未连接）。

### `get_source_location`

**用途**：查询地址对应的源码文件与行号；省略地址时使用当前 PC。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 否 | 当前 PC | 地址文本；可解析的地址归一化为 `D:0x…`（避免访问类形式双重加前缀），符号名经字符集校验（ASCII 字母、数字与 `_` `.` `:` `*` `?` `-` `+` `<` `>` `$` `\` `/` `[` `]`）后拼入 `D:` 前缀；括号、引号、逗号、空白与赋值/运算符 → `ValueError`（防止经由 `sYmbol.FUNCTION(...)` 执行 PRACTICE 表达式） |

**成功结果**

```json
{"address":"0x5f180","function":"main","source_file":"main.c","source_line":42}
```

- `address`：入参原样；省略时为 `Register(PC)` 的最小 hex；PC 也读取失败时为 `"0x0"`。
- 其余字段为符号解析结果，失败为 `null`。

**错误**

- 仅未连接 → `RuntimeError`。
- `address` 含不允许字符 → `ValueError`：
  `Invalid arguments: invalid source address: "<address>" (allowed: ASCII letters, digits, and '_ . : * ? - + < > $ \ / [ ]' characters)`，在发送任何 RCL 请求前返回。
- 语法合法但目标侧无法解析的地址只导致符号字段为 `null`。

**副作用**：无。

**依赖**：活动连接；调试符号已加载（否则符号字段为 `null`）。

**降级**：所有符号字段独立降级为 `null`。

### `evaluate_expression`

**用途**：求值 C/C++ 表达式，返回值和类型，可按需给出十六进制表示。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `expression` | string | 是 | — | C/C++ 表达式 |
| `format` | string | 否 | `"decimal"` | `decimal`、`hex`、`string`；其他值按 decimal 处理 |

**成功结果**

```json
{"expression":"myVar","type":"int","value":42}
```

- `expression`（string）：入参原样。
- `value`：求值结果（bool/整数/浮点/字符串/null/区间数组）；求值失败时为 `null`。
- `type`：`Var.TYPEOF(expr)` 结果；失败为 `null`。
- `hex`（string|null）：仅 `format=="hex"` 时出现；可转整数时为 `0x…`，否则 `null`。
- `error`（string）：仅 `value` 求值失败时出现，内容为该次求值的错误文本。
- 求值函数：`format=="string"` 时使用 `Var.STRing(expr)`；`decimal`/`hex` 及其他值使用 `Var.VALUE(expr)`；`type` 恒用 `Var.TYPEOF(expr)`。

**错误**

- 未连接 → `RuntimeError`
- `expression` 缺失/类型不符 → `ValueError`
- 求值失败**不**置 `isError`；以成功结果中的 `value:null` + `error` 表达。

**副作用**：无（除非表达式本身有副作用）。

**依赖**：活动连接；符号加载/目标 halted 影响求值成功与否。

**降级**：`value`/`type` 独立降级为 `null`；`error` 保留失败原因。

### `get_system_info`

**用途**：返回结构化系统状态：目标 CPU 名称/家族/字节序、所选实例、
PowerView 核焦点、目标状态与状态行，以及可选的寄存器快照。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `include_registers` | boolean | 否 | `false` | 仅 JSON bool 生效；其他类型按 `false`；`strict` 策略下 JSON `true` 返回 `PolicyError`，不读取任何寄存器 |

**成功结果**

默认实例（省略 `instance`，或 `instance` 等于配置端口）：

```json
{"big_endian":false,"cpu":"Cortex-A53","cpu_family":"ARM","instance":{"name":"default","host":"localhost","port":20000,"protocol":"TCP"},"core":0,"state":2,"state_name":"stopped","state_line":"stopped at main"}
```

非默认实例（例如调用参数 `"instance": 20001`，该端口由 `--instance` 配置或由调用动态创建）：

```json
{"big_endian":false,"cpu":"Cortex-A53","cpu_family":"ARM","instance":{"name":"instance-20001","host":"localhost","port":20001,"protocol":"TCP"},"core":0,"state":2,"state_name":"stopped","state_line":"stopped at main"}
```

`include_registers=true` 时额外出现：

```json
{"registers":[]}
```

- `big_endian`/`cpu`/`cpu_family`：`SYSTEM.BIGENDIAN()`、`CPU()`、
  `CPUFAMILY()` 的原始结果。
- `instance`：本次调用所选实例的连接目标（`port` 为选中的 Remote API
  端口，`host`/`protocol` 来自 `Config`）；`name` 在选中配置端口时为
  `"default"`，其他端口为 `"instance-<port>"`。两个示例仅因调用是否传
  `"instance": 20001` 而不同。
- `core`：`CORE()` 的 PowerView 核焦点；非数字/负值 → `null`。
- `state`/`state_name`：`T32_GetState` 的状态码与状态名（同 `get_state`）。
- `state_line`：`STATE.TARGET()` 的 PRACTICE 求值结果（原样）。
- `registers`：`read_all_registers(None,None)` 的数组；未请求时该键不存在。
- 查询顺序固定：`CPU()`、`CPUFAMILY()`、`SYSTEM.BIGENDIAN()`、`CORE()`、
  `T32_GetState`、`STATE.TARGET()`，最后（可选）寄存器枚举。

**错误**

- 未连接 → `RuntimeError`。
- `strict` + `include_registers=true` → `PolicyError`，message
  `tool 'get_system_info.include_registers' is disabled by the 'strict' execution policy`，
  且不发送任何 RCL 请求。非默认实例在分派层、惰性连接之前预检该门控（被拒绝
  的调用不建立会话）；默认实例的空槽不拨号，仍先回 `RuntimeError`，死会话
  重拨前同样先重复该门控（被拒绝的调用不拨号、不发送任何 RCL 请求）。

**副作用**：无（`include_registers=true` 时读取全部寄存器）。

**依赖**：活动连接；`core`/`state_line` 依赖目标与 PowerView 会话状态。

**降级**：每个字段独立降级为 `null`；`registers` 整段失败为 `null`。

### `read_string`

**用途**：从目标内存读取以 NUL 结尾的 C 字符串。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验 |
| `max_length` | integer | 否 | `256` | 最大字符数（Unicode 标量数）；非整数用默认值 |

**成功结果**

```json
{"address":"0x20000000","length":5,"string":"hello"}
```

- `address`：地址模型输出（访问类前缀 + 至少 8 位 hex）。
- `string`（string）：`Data.STRing(D:<addr>)` 结果；非字符串结果取其 JSON 文本。
- `length`（integer）：截断后字符串的**字节数**（`String::len`，非字符数）。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败 → `ValueError`
- 字符串读取失败（族 Function）→ `FunctionError`；其他状态按映射

**副作用**：无。

**依赖**：活动连接；目标 halted；地址可读。

**降级**：无。

### `dump_memory_formatted`

**用途**：以 hexdump（地址 + 十六进制 + ASCII）形式输出目标内存。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 起始地址 |
| `length` | integer | 否 | `256` | 字节数；非整数用默认值 |

**成功结果**

```json
{"address":"0x20000000","dump":"20000000  de ad be ef                                       |....|","length":4}
```

- `address`：入参原样。
- `length`：实际读取字节数。
- `dump`：每行 16 字节，格式见 §稳定文本；起始显示地址 = 地址语法解析后的数值（如 `D:0x1000` 显示 `00001000`），使访问类形式标注真实地址而不是回落到 0。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败 → `ValueError`
- 内存读失败（族 MemoryRead）→ `MemoryReadAccessError`；其他状态按映射

**副作用**：无。

**依赖**：活动连接；目标 halted。

**降级**：无。

### `write_memory`

**用途**：把十六进制字节串写入目标内存。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验 |
| `data` | string | 是 | — | 十六进制串，允许空白，大小写均可，长度为偶数；不接受 `0x` 前缀；解码后总长上限 16777216（16 MiB），与 `read_memory` 对称 |

**成功结果**

```json
{"address":"0x20000000","data_written":"DEADBEEF","length":4}
```

- `address`：入参原样；`data_written`：入参原样；`length`：解码后字节数。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败、`data` 缺失或 hex 非法 → `ValueError`
- `data` 解码后超过 16777216 字节 → `ValueError`（`Invalid arguments: write_memory 'data' above 16777216 bytes is not supported`）
- 内存写失败（族 MemoryWrite）→ `MemoryWriteAccessError`；其他状态按映射

**副作用**：修改目标内存。空 `data` 解码为 0 字节（此时 T32 的行为见 §待确认项）。

**依赖**：活动连接；目标 halted；目标内存可写。

**降级**：无。

### `backtrace`

**用途**：沿调用栈向上回溯，返回每帧地址与符号信息，并恢复原始栈帧。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `depth` | integer | 否 | `20` | 最大帧数；非整数/负数用默认值；`0..=1024`，超出报 `ValueError` |

**成功结果**

```json
{"depth":2,"frames":[{"address":"0x5f180","frame":0,"function":"main","source_file":"main.c","source_line":42},{"address":"0x5f200","frame":1,"function":"caller","source_file":"main.c","source_line":50}],"truncated":false}
```

- `frames`（array）：每帧 `frame`（0 起）、`address`（最小 hex）、`function`/`source_file`/`source_line`（可 `null`）。
- `depth`（integer）：实际帧数。
- `truncated`（bool）：`depth > 0` 且 `帧数 >= 入参 depth`（`depth=0` 时为 `false`）。

**错误**

- 仅未连接 → `RuntimeError`。PC 读取失败或 `Frame.Up` 失败时提前结束，仍成功。

**副作用**：发送 `Frame.Up` 逐帧上移，最后为每个成功的 `Frame.Up` 各发送一次 `Frame.Down` 恢复；单次 `Frame.Down` 失败不会停止其余恢复尝试（避免把剩余帧留在上移状态，影响同一连接上的后续工具）。

**依赖**：活动连接；目标 halted；帧指针/调试符号影响可回溯帧数。

**降级**：读取失败时返回已收集的帧（可能为空），不报错。

### `disassemble`

**用途**：读取指定地址的原始指令字节；AArch64 目标由服务端解码出反汇编助记文本。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 否 | 当前 PC | 起始地址；原样使用 |
| `count` | integer | 否 | `10` | 指令条数；每条约 4 字节；非整数用默认值 |

**成功结果**

```json
{"count":2,"cpu":"\"Cortex-A53\"","instructions":[{"address":"0x5f180","hex":"1f2003d5","text":"nop"},{"address":"0x5f184","hex":"c0035fd6","text":"ret"}],"note":"Raw instruction bytes. TRACE32 PRACTICE does not expose a disassembly text function. AArch64 targets are decoded by the server: each instruction gains a text field with the mnemonic; other architectures must be decoded by the caller from the cpu field.","start_address":"0x5f180"}
```

- `start_address`：入参地址原样；省略时为 PC 最小 hex。
- `cpu`（string|null）：`CPU()` 结果的 **JSON 文本**；字符串结果会带首尾双引号（如 `"\"Cortex-A53\""`）；失败为 `null`。
- `instructions`：按 4 字节切块；`address` 为 `0x` + 最小 hex，`hex` 为该块小写字节串（末块不足 4 字节的短读块被丢弃，与 `count` 的 `len/4` 取整一致）；`text`（可选）为服务端解码的 A64 助记文本，仅当 cpu 判定为 AArch64 且解码成功时出现。
- `count`：`实际字节数 / 4` 向下取整。
- `note`：固定文本。
- `pc_fallback`（bool）/`warning`（string）：仅当地址省略且 PC 读取失败时出现；此时 `start_address="0x0"`。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败、`count` 溢出（`count*4` 超出 `usize`）→ `ValueError`
- 内存读失败（族 MemoryRead）→ `MemoryReadAccessError`；其他状态按映射

**副作用**：无。

**依赖**：活动连接；目标 halted；可读内存。

**降级**：PC 读取失败时回退到 `0x0` 并附加 `pc_fallback`/`warning`，仍尝试读取。

### `set_breakpoint_at_symbol`

**用途**：按函数/标签名（或地址字面量）设置断点；先解析地址，再走类型化断点 API。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `impl` | string | 否 | `"AUTO"` | `AUTO`、`SOFT`、`ONCHIP`、`HARD`、`MARK`（大小写不敏感） |
| `symbol` | string | 是 | — | 符号名或地址字面量 |
| `type` | string | 否 | `"PROGRAM"` | `PROGRAM`、`READ`、`WRITE`、`RW` |

**成功结果**

```json
{"address":"0x0005f180","breakpoint":"address: 0x0005f180, size: None, type_: PROGRAM, impl: AUTO, action: NONE, core: None, enabled: True","enabled":true,"impl":"AUTO","symbol":"main","type":"PROGRAM"}
```

- 若 `symbol` 本身可解析为地址（含 `0x…`、十进制、`D:`/`P:` 形式），直接使用并追加：
  `note`（原文见 §稳定文本）。

**错误**

- 未连接 → `RuntimeError`
- `symbol` 缺失、`type`/`impl` 非法 → `ValueError`
- 符号无法解析 → `SymbolError`（`cannot resolve symbol ...`，可能命中“符号未找到”建议覆盖）
- 符号无地址 → `SymbolError`（`symbol '...' resolved without an address`）
- 断点设置失败 → `BreakpointError`

**副作用**：类型化创建断点（`enabled=true`、无 size/core）。

**依赖**：活动连接；非地址字面量需要调试符号。

**降级**：无（解析失败即报错，不设置错误地址）。

### `run_until`

**用途**：运行到目标地址/符号（临时断点语义），阻塞至命中或超时。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `target` | string | 是 | — | 目标地址或符号名；原样拼入 `Go.direct` |
| `timeout` | number | 否 | `10.0` | 秒；≤0/NaN → 零轮询；极大值 → 最长可表示时长 |

**成功结果**

命中：

```json
{"function":"main","pc":"0x5f180","reached":true,"source_file":"main.c","source_line":42,"target":"main"}
```

超时且成功 halt：

```json
{"function":"main","note":"run_until timed out; the target was halted and the current pc/function is shown above. If pc is not near the target address, execution did not reach it (often stuck in a wait/poll loop): analyze the current location instead of blindly retrying or resetting the target.","pc":"0x5f180","reached":false,"source_file":"main.c","source_line":42,"status":"timeout","target":"main"}
```

超时且 `break_` 失败：

```json
{"note":"run_until timed out and the follow-up break_ failed, so the target may still be running. Check get_state and call break_ before reading registers/memory.","reached":false,"status":"timeout","target":"main"}
```

另有断点提前停住（已 halted，但 PC 不是请求的 target）：

```json
{"function":"main","note":"run_until stopped before reaching the target: the halted pc is a different address. Another breakpoint (often a stale one from an earlier run) likely stopped execution first. The target is halted: call list_breakpoints to find the unrelated breakpoint, delete it, then retry run_until. Do not treat this stop as having reached the target.","pc":"0x5f180","reached":false,"source_file":"main.c","source_line":42,"status":"stopped_elsewhere","target":"0xb1c6c"}
```

- `reached=true` 的条件：轮询 `get_state` 观测到状态码 2（halted）**且** halted PC 等于请求的 target。数字地址按值比较；符号名先查符号表，偏移/表达式用 PRACTICE 求值；只有符号查询不可用时才以 `function` 的末段名兜底。
- 若只看到状态 2 但 PC 不同（典型是历史遗留断点抢先命中，真实日志：target `0xb1c6c` 却停在 `main` 的 `0x78dd0`），返回 `reached=false`、`status="stopped_elsewhere"` 和上面的 note：目标确实已 halted，但**不是**到达了 target，也不是 timeout。按 note 调 `list_breakpoints` 找到并删除无关断点后重试 `run_until`；不要再把矛盾的 `reached=true` 当成成功。
- 零超时时不轮询，直接进入超时分支（即使目标已 halted）。
- 超时分支总会尝试 `break_`，**仅对 `target running` 类瞬态拒绝有界重试**：
  最多 3 次、间隔 100 ms（单次 `Break` 被拒不应把目标留在 running）；任一次
  成功即 halt 并附 PC/符号字段，全部失败才只附失败说明。其他错误（超时、传输
  失败、其他原因的拒绝）立即停止，不再重试——否则会把实例锁多占用数个客户端
  超时。

**错误**

- 未连接 → `RuntimeError`
- 启动运行失败（`Go.direct`/`Go`/`break_`）→ 按操作族映射（通常 `CommandError`/`FunctionError`/`ApiError`）
- 目标已在运行时：先 `break_` 再重试 `Go.direct`（内部处理，不报错）
- 超时不是错误。

**副作用**：先发送 `Go.direct <target>`；非“目标运行中”的失败再退化发送 `Go`；若目标已在运行，先 `break_` 再重试 `Go.direct`。超时后发送 `break_` 使目标停止。临时断点由 T32 `Go.direct` 语义管理。

**依赖**：活动连接；目标可运行；符号名需已加载；真实硬件行为需联调。

**降级**：超时返回部分现场；`break_` 失败时如实说明目标可能仍在运行。

### `snapshot`

**用途**：一次调用捕获上下文、调用栈、断点与系统信息，可选包含全部寄存器。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `include_registers` | boolean | 否 | `false` | 仅 JSON bool 生效；其他类型按 `false` |

**成功结果**

```json
{"backtrace":{"depth":1,"frames":[{"address":"0x5f180","frame":0,"function":"main","source_file":"main.c","source_line":42}],"truncated":false},"breakpoints":[],"context":{"cpu":"Cortex-A53","function":"main","lr":"0x5f100","pc":"0x5f180","source_file":"main.c","source_line":42,"sp":"0x8000","state":2,"state_name":"stopped"},"system_info":{"big_endian":false,"cpu":"Cortex-A53","cpu_family":"ARM"}}
```

`include_registers=true` 时额外出现：

```json
{"registers":[{"core":0,"name":"PC","unit":"CPU","value":389504}]}
```

- `context`：`get_context` 结果。
- `backtrace`：固定 `depth=20` 的 `backtrace` 结果；失败为 `null`。
- `breakpoints`：`list_breakpoints` 结果，失败为 `null`。
- `system_info`：`get_system_info` 的三个 CPU 字段
  （`big_endian`/`cpu`/`cpu_family`）子集，失败为 `null`；结构化状态
  字段不进入 `snapshot`。
- `registers`：`read_all_registers(None,None)`，失败为 `null`；`include_registers=false` 时该键不存在。

**错误**

- 仅未连接 → `RuntimeError`。

**副作用**：同各子工具（只读；`backtrace` 会执行 `Frame.Up/Down`）。

**依赖**：活动连接；符号/目标状态影响子字段内容。

**降级**：每个顶层字段独立降级为 `null`；工具始终成功（除未连接）。

### `list_functions`

**用途**：按通配符统计匹配的符号数量；不提供逐项枚举。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `filter` | string | 否 | —（handler 使用 `"*"`） | 通配符过滤串，经 `sYmbol.COUNT("<filter>")` 传入（真机 R.2023.02 实测：通配符参数必须双引号——单引号形式 `sYmbol.COUNT('*')` 恒计数 0，双引号 `sYmbol.COUNT("*")` 返回真实符号数；过滤字符集已排除引号，注入安全性不变）；仅允许 ASCII 字母、数字与 `_` `.` `:` `*` `?` `-` `<` `>` `$` `\` `/`（引号、括号、运算符、空白 → `ValueError`，防止经由引号参数执行 PRACTICE） |
| `limit` | integer | 否 | `100` | 接受但**被忽略** |

**成功结果**

```json
{"count":12,"filter":"main*","items":[],"note":"TRACE32 PRACTICE provides no indexed symbol iteration, so `items` is always empty. `count` = sYmbol.COUNT(\"main*\") counts ALL symbol types matching the filter (functions, variables and labels alike), not the number of functions. Use query_symbol_by_name to look up individual symbols."}
```

- `count`：`sYmbol.COUNT(filter)` 的整数结果；失败或非整数为 0。
- `items`：恒为 `[]`。
- `note`：固定模板，`{kind}`=`functions`。

**错误**

- 仅未连接 → `RuntimeError`；`filter` 含不允许字符 → `ValueError`
  （`invalid symbol filter: "<filter>" (allowed: ASCII letters, digits, and
  '_ . : * ? - < > $ \ /' characters)`，在发送任何 RCL 请求前返回）；
  COUNT 失败降级为 `count=0`。

**副作用**：无。

**依赖**：活动连接；调试符号已加载（否则 count 可能为 0）。

**降级**：COUNT 失败时 `count=0`，工具仍成功。

### `list_global_variables`

**用途**：按通配符统计匹配的符号数量；不提供逐项枚举。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `filter` | string | 否 | —（handler 使用 `"*"`） | 通配符过滤串；字符集与 `list_functions` 相同 |
| `limit` | integer | 否 | `100` | 接受但**被忽略** |

**成功结果**

```json
{"count":12,"filter":"g_*","items":[],"note":"TRACE32 PRACTICE provides no indexed symbol iteration, so `items` is always empty. `count` = sYmbol.COUNT(\"g_*\") counts ALL symbol types matching the filter (functions, variables and labels alike), not the number of global variables. Use query_symbol_by_name to look up individual symbols."}
```

`note` 中 `{kind}`=`global variables`。

**错误**

- 仅未连接 → `RuntimeError`；`filter` 非法 → `ValueError`（同
  `list_functions` 的固定文案）；COUNT 失败降级为 `count=0`。

**副作用**：无。

**依赖**：活动连接；调试符号已加载。

**降级**：同 `list_functions`。

### `search_memory`

**用途**：在地址区间内分块扫描十六进制字节模式，返回首个命中地址。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `end_address` | string | 是 | — | 区间结束地址；先按地址语法解析（访问类 `D:`/`P:` 取其数值），否则 `parse_int` 解析，失败按 0，负值按 `u64` 回绕 |
| `pattern` | string | 是 | — | 十六进制字节串（规则同 §参数校验）；解码后上限 1 MiB |
| `start_address` | string | 是 | — | 区间起始地址；先按地址语法解析（访问类 `D:`/`P:` 取其数值），否则 `parse_int` 解析，失败按 0，负值按 `u64` 回绕 |

**限制**：区间跨度（`end - start`）超过 16 MiB 时返回 `ValueError`，防止一次调用独占共享连接。`start_address`/`end_address` 任一超过 `u32::MAX`（Remote API 内存读请求的地址字段为 32 位）时同样返回 `ValueError`，且在任何内存读请求发出前拒绝（消息点名 32 位地址字段上限）；`search_address` 的 u64 回绕解析（`-1` → `u64::MAX`）保持不变，被拒绝的是工具调用本身。

**成功结果**

```json
{"address":"0x20000100","found":true,"pattern":"DEADBEEF","search_range":"0x20000000--0x20001000"}
```

- `found`（bool）；`address`（string|null，最小 hex）；`pattern`（入参原样）；`search_range`（`"<start>--<end>"` 原样拼接）。
- 若 `end <= start`、模式为空、或模式长于整个区间（不可能容纳）：`found=false`、`address=null`，其余字段照常（后两者不发出任何内存读请求）。

**错误**

- 未连接 → `RuntimeError`
- `pattern` hex 非法或解码后超过 1 MiB → `ValueError`（上限消息冻结：`search_memory 'pattern' must decode to at most 1048576 bytes`）
- `start_address`/`end_address` 超过 `u32::MAX` → `ValueError`（消息点名 32 位 Remote API 地址字段与上限，并在任何内存读请求发出前返回）
- 扫描期间内存读失败 → 保留原错误类别（整个调用仍返回错误而不是假的 `found=false`）；`ApiError` 的 `detail`（以及 `MemoryReadAccessError` / `TimeoutError` / `ApiConnectionError` 的 `message`）会追加进度文本：失败块地址、从 `start` 起已经扫描多少字节/总共多少字节、原区间、明确 "The search is incomplete; do not treat it as a confirmed not-found."，并给出保持跨块边界的 `start_address` 续扫地址（`failed_at - (pattern_bytes - 1)`，不小于原 start）与相同 `end_address`。例如 `search_memory could not read the chunk starting at 0x1800: scanned 2048 of 3072 bytes from 0x1000 to 0x1c00 before the error. ... retry with start_address 0x17ff ...`。
- 该进度文本不改变 `ApiError` 的 code：例如 code 16 仍用上一节的 bus-error 建议，避免把地址不可读误判成连接过期。此前日志中 23–53 秒的 search 在 16 MiB 区间中失败只回 `TRACE32 API error 16: `，已扫描的部分和断点位置全部丢失，只能从头重扫。

**副作用**：无（只读）。

**依赖**：活动连接；目标 halted；区间可读。

**降级**：读取失败即整调用失败，但错误会说明已扫描前缀与续扫点；不会假装 not-found。

### `address_translate`

**用途**：把地址在物理（physical）、逻辑（logical）、线性（linear）空间之间换算，用于带 MMU 的目标（`0x74/0x37` ADDRESS_OBJ_QUERY，id=0 = MMU translation）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `address` | string | 是 | — | 地址形式见 §参数校验 |
| `translation` | string | 是 | — | `physical` / `logical` / `linear` |

**成功结果**

```json
{"input":"0x00100000","translation":"physical","output":{"address":"0x08004000","access_class":"D"}}
```

- `input`：入参地址的规范化显示（访问类前缀 + `0x` + 至少 8 位小写 hex）。
- `translation`：入参原样。
- `output.address`：翻译后地址的规范化显示（同上）。
- `output.access_class`：翻译结果带非空访问类时输出（`D`/`P`）；无访问类或空访问类时省略该键。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败 → `ValueError`
- `translation` 非法 → `ValueError`
- T32 翻译失败（FN1，官方 `T32_ERR_MMUTRANSLATION_FAIL`）→ `ApiError`（`message` 含 "MMU translation failed"）；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：无（只读查询）。

**依赖**：活动连接；目标带 MMU（无 MMU 时翻译失败 → `ApiError`）。

**降级**：无。

## 11. TRACE32 文档

### `list_trace32_docs`

**用途**：列出 `<T32SYS>/pdf` 下的官方 PDF 文档及类别。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `category` | string | 否 | — | 类别前缀过滤（大小写不敏感） |

**成功结果**

```json
{"docs":[{"category":"debugger","name":"debugger_user_manual.pdf","pdf_path":"/opt/t32/pdf/debugger_user_manual.pdf","size_kb":1234}],"total":1}
```

- 文档对象字段：`category`（string）、`name`（string）、`pdf_path`（string）、`size_kb`（integer，字节/1024 向下取整）。
- `txt_path`（string，可选）：扫描时磁盘上已存在该 PDF 的文本缓存文件时出现，值为缓存 txt 路径。缓存文件名为 `<stem>.<目录 token>.<pdf 内容 MD5>.txt`（目录 token 为 PDF 所在目录 `canonicalize` 后路径 MD5 的前 8 个十六进制字符，父目录无法规范化时退回原路径——各 T32 安装的同名 PDF 共享一个缓存目录时互不清除对方条目，同一安装经符号链接或路径别名访问时映射到同一 token；与 `src/util/pdf.rs` 的内容寻址一致，不同版本同一文档缓存于不同文件；缓存目录中的符号链接条目既不列出也不读取）。
- 路径归一化：`<T32SYS>/pdf` 先做词法归一（`.` 去除、`..` 弹出、根之上丢弃）；以 `..` 开头的相对路径先锚定当前工作目录再归一化。
- 列表按文件名升序（字节序）；无 `_` 的文件名类别为 `other`，否则为第一个 `_` 前的前缀（保留原大小写）。
- 过滤规则：`category` 小写后与文件名类别小写后的前缀匹配。

**错误**

- 仅未连接 → `RuntimeError`。目录不存在/无 PDF 时返回空列表。

**副作用**：只读文件系统（可能查询缓存目录是否存在）。

**依赖**：活动连接；`<T32SYS>/pdf` 目录。

**降级**：无。

### `search_trace32_docs`

**用途**：在 PDF 提取文本中做大小写不敏感的子串检索，返回命中文档与摘录。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `query` | string | 是 | — | 检索关键词；空串也可（命中所有可提取文本的文档） |

**成功结果**

```json
{"query":"debugger","results":[{"category":"debugger","name":"debugger_user_manual.pdf","pdf_path":"/opt/t32/pdf/debugger_user_manual.pdf","size_kb":1234,"snippets":["...debugger..."]}],"total":1}
```

- `results`：命中文档的 Doc 对象（字段同 `list_trace32_docs`，含可选 `txt_path`），并在有摘录时追加 `snippets`（string 数组）。
- 每个文档最多 5 条摘录；摘录为匹配位置附近的文本窗口，换行以 ` | ` 连接（精确窗口/去重规则见 §待确认项）。
- 结果顺序与文档扫描顺序一致（文件名升序）。

**错误**

- 未连接 → `RuntimeError`
- `query` 缺失/类型不符 → `ValueError`
- 文档检索任务 panic/join 失败 → `ApiConnectionError`（`document search task failed: ...`）
- pdftotext 不可用或提取失败的文档不会出现在结果中，不报错。

**副作用**：调用 `pdftotext` 读取 PDF；在缓存目录写入/复用文本缓存（阻塞操作在独立线程执行）。

**依赖**：活动连接；`<T32SYS>/pdf`；`pdftotext` 可执行文件；缓存目录可写（可选）。

**降级**：单个文档提取失败时跳过该文档，其余结果照常。

## 12. 外设（PER）

### `list_per_files`

**用途**：递归列出 `<T32SYS>` 下的 PER 外设描述文件。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `filter` | string | 否 | — | 文件名子串过滤（大小写不敏感） |

**成功结果**

```json
{"files":[{"name":"sample.per","path":"/opt/t32/demo/per/sample.per","size_kb":12,"title":""}],"total":1}
```

- `name`（string）、`path`（string）、`size_kb`（integer）、`title`（string）。
- 按文件名升序；扫描递归包含子目录；扩展名 `per` 大小写不敏感（与文档工具的 `pdf` 处理一致）；`title` 实测为空字符串（来源见 §待确认项）。

**错误**

- 仅未连接 → `RuntimeError`。目录不存在时返回空列表。

**副作用**：只读文件系统。

**依赖**：活动连接；`<T32SYS>` 目录。

**降级**：无。

### `load_per_file`

**用途**：把一个 PER 文件加载进 TRACE32。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `file_path` | string | 是 | — | PER 文件路径；支持 `~` 展开；相对路径相对 `<T32SYS>` |

**成功结果**

加载成功：

```json
{"file":"/opt/t32/demo/per/sample.per","loaded":true}
```

文件不存在（**成功结果**，非错误）：

```json
{"error":"File not found: /opt/t32/demo/per/missing.per","loaded":false}
```

- 路径解析：`~` 展开；绝对路径原样；相对路径与展开后的 `<T32SYS>` 拼接。不做 canonicalize。
- 存在性检查使用 `is_file()`。
- 解析后的路径含控制字符时在任何存在性探测或 RCL 请求之前拒绝。

**错误**

- 未连接 → `RuntimeError`
- `file_path` 缺失/类型不符 → `ValueError`
- 解析后路径含控制字符 → `ValueError`：`load_per_file path must not contain control characters`（不发请求）
- `PER.Program <resolved>` 执行失败（族 Command）→ `CommandError`；其他状态按映射

**副作用**：向 T32 发送 `PER.Program <resolved-path>`，加载外设描述。

**依赖**：活动连接；文件存在且可读；T32 支持 `PER.Program`。

**降级**：文件不存在时返回 `loaded=false` 的成功结果，不执行 T32 命令。

### `per_read_register`

**用途**：读取外设寄存器地址处的原始值（按选择宽度合成整数）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `access_width` | string | 否 | `"long"` | `byte`（1 字节）、`word`（2 字节）、`long`（4 字节）；其他拼写报 `ValueError` |
| `address` | string | 是 | — | 寄存器地址，地址形式见 §参数校验 |

**成功结果**

```json
{"access_width":"long","address":"0x40021000","hex":"0x12345678","value":305419896}
```

- `address`：入参原样；`access_width`：入参原样。
- `value`（integer）：按**小端**把读到的字节累加为整数（最多 8 字节）。
- `hex`：`0x` + 最小长度小写 hex。
- 实现不做 PER 位域/字段解码，只返回原始数值。

**错误**

- 未连接 → `RuntimeError`
- `address` 解析失败、`access_width` 非法（非 `byte`/`word`/`long`）→ `ValueError`
- 内存读失败（族 MemoryRead）→ `MemoryReadAccessError`；其他状态按映射

**副作用**：无（只读内存）。

**依赖**：活动连接；目标 halted 时最可靠；PER 文件是否加载只影响 T32 的地址映射语义，不改变本工具的内存读取路径。

**降级**：无。

## 13. trace 分析

### `get_trace_state`

**用途**：查询指定 trace 类型的记录状态：开关状态、缓冲大小、最小/最大记录号（`0x74/0x82` TRACE_STATE）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `tracetype` | integer | 否 | `0` | `0..=255`（T32 trace 类型码） |

**成功结果**

```json
{"tracetype":0,"state":1,"state_name":"armed","size":65536,"record_min":10,"record_max":99}
```

- `state`（integer）：TRACE32 状态码；`state_name` 对应 `switched off`（0）/ `armed`（1）/ `triggered`（2）/ `recording ended`（3）。
- `size` / `record_min` / `record_max`（integer）：缓冲大小（记录数）与最小/最大记录号（32 位无符号，含义见 `T32_GetTraceState`）。

**错误**

- 未连接 → `RuntimeError`
- `tracetype` 越界 → `ValueError`（冻结消息 `tracetype must be between 0 and 255`）
- T32 拒绝（族 State）→ `ApiError`（响应不足 16 字节亦同）；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：无（只读查询）。

**依赖**：活动连接；trace 硬件/PowerView 已配置。

**降级**：无。

### `read_trace`

**用途**：读取 trace 记录流以供分析（`0x74/0x83` TRACE_READ）。一次调用按 `mask` 选中的记录字段从 `start_record` 起读取 `count` 条记录。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `tracetype` | integer | 否 | `0` | `0..=255` |
| `start_record` | integer | 否 | `0` | 起始记录号：`-2^31..=2^32-1`（可负 = 按官方 C API 的 `int32_t` 语义从尾部寻址；线上按 `u32` 补码传输） |
| `count` | integer | 否 | `16` | `1..=65535` |
| `mask` | integer | 否 | `0xFFFF` | 记录字段掩码（位 0..31），每选中一位 = 4 字节（`popcount(mask) * 4` 条记录字节）；位 32+ 被拒绝；`0`（未选中任何字段位）亦被拒绝 |

**成功结果**

```json
{"tracetype":0,"start_record":0,"count":2,"records":[{"status":1,"timestamp":1234,"data":[0,1,2,3]},{"status":2,"timestamp":1235,"data":[4,5,6,7]}]}
```

- `records`：每条含 `status`（恒在）；选中位组对应的字段有值才带，无则省略：`external_data`、`timestamp`（u64）、`phys_addr` / `logical_addr`（渲染为 `0x` + 16 位小写 hex）、`phys_access` / `logical_access`、`data`（字节数组）、`bus_mask`、`cycle_type`（`data`/`program`/`first_cycle`/`breakpoint`/`write` 布尔）、`bus_width`、`port_data`。
- 请求按 `4096 / 记录字节数` 分块发送；截断的尾部记录被丢弃。分块响应短于请求数（trace 缓冲耗尽）时保留已到的完整记录并提前停止；超长于请求数的响应字节被丢弃。

**错误**

- 未连接 → `RuntimeError`
- `tracetype` 越界 → `ValueError`（冻结消息 `tracetype must be between 0 and 255`）
- `count` 越界 → `ValueError`（冻结消息 `read_trace requires 'count' between 1 and 65535`）
- `mask` 含位 32+ → `ValueError`（冻结消息 `read_trace 'mask' must fit the 32 record field bits`）
- `mask` 为 0 → `ValueError`（冻结消息 `read_trace 'mask' must select at least one record field bit`，请求前拒绝）
- T32 拒绝（族 State）→ `ApiError`；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：推进硬件 trace 读指针（读取即消费）。

**依赖**：活动连接；trace 已配置。

**降级**：分块读中途失败时，整调用失败（保持读指针一致）。

## 14. 窗口

### `get_window_content`

**用途**：打开（或前置）PRACTICE `command` 命名的窗口，并从 `offset` 起读取最多 `requested` 字节的窗口文本（`0x74/0x70` WINDOW_CONTENT）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `command` | string | 是 | — | PRACTICE 窗口命令（如 `List`）；≤ 240 字节。`SNOOPer.List` 见下方“`get_window_content` 同款钳制”：发送值另钳制到 `4096` |
| `requested` | integer | 否 | `4096` | 读取字节上限 `1..=65535`（服务端再钳制到 16000——RCL 单帧可携带的窗口字节上限；`SNOOPer.List` 另钳制到 4096；截断判定依据钳制值） |
| `offset` | integer | 否 | `0` | 起始偏移，负数按 0；`0..=4294967295` |
| `print_code` | string | 否 | `"ascii"` | `ascii` / `asciie` / `asciip` / `csv` / `xml` |

**成功结果**

```json
{"command":"List","offset":0,"print_code":"ascii","text":"...","bytes_read":4096,"truncated":true}
```

- `text`：窗口文本（lossy UTF-8，截止到 T32 报告的 actual 字节数）。
- `bytes_read`：T32 报告的实际字节数（经发送值 `min(requested, 16000) - 1` 上限钳制；`SNOOPer.List` 命令的发送值另钳制到 `4096`）。即使非 UTF-8 字节在 lossy 解码后使 `text` 的 UTF-8 长度变长，也报该原始字节数，供 `offset + bytes_read` 分页。
- `truncated`：`bytes_read > 0 && bytes_read >= 发送值 - 1` 时 true（发送值为上述钳制后的实际发送字节数；空窗口恒为 false），提示调用方用 `offset` 分页。

**错误**

- 未连接 → `RuntimeError`
- `command` 缺失/超长 → `ValueError`（冻结消息 `get_window_content requires 'command' no longer than 240 bytes`）
- `requested` 越界 → `ValueError`（冻结消息 `get_window_content requires 'requested' between 1 and 65535`）
- `offset` 越界 → `ValueError`（冻结消息 `get_window_content 'offset' must be between 0 and 4294967295`）
- `print_code` 非法 → `ValueError`（冻结消息 `get_window_content 'print_code' must be one of ascii, asciie, asciip, csv, xml`）
- T32 拒绝（族 State）→ `ApiError`；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：打开/前置窗口（影响 GUI 焦点）；`command` 是任意 PRACTICE 命令，
因此本工具归 `Practice` 类：`readonly`/`strict` 策略下不可用（两者都承诺不执行
PRACTICE 代码），仅 `unrestricted` 可用。

**依赖**：活动连接。

**降级**：无。

## 15. SNOOPer 诊断

### `snoop_pc`

**用途**：诊断 break_ 停不住的 CPU hang（真机故障场景：目标报告 running，但 Break
请求被持续拒绝）。按 Lauterbach 文档化工作流驱动 SNOOPer：`SNOOPer.Mode PC` →
`SNOOPer.Arm` → 采样窗口 → `SNOOPer.OFF`，然后经与 `get_window_content` 相同的窗口
通道读取 `SNOOPer.List`，把采样记录解析成结构化结果——多核场景下能看到每个核
实际执行的指令地址，不需要停机请求成功。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `duration` | number | 否 | `2.0` | 采样窗口秒数，`0.1..=60`（`SNOOPer.Arm` 与 `SNOOPer.OFF` 之间的等待） |
| `requested` | integer | 否 | `4096` | 从 `SNOOPer.List` 窗口读取的字节数 `1..=16000`；发送值另钳制到 `4096`（`SNOOP_SEND_CAP`，见下方“发送侧钳制”）；截断时用 `get_window_content` 分页 |

**成功结果**

```json
{"mode":"PC","duration_ms":2000,"columns":["record","run","address","cycle","data","symbol","ti.back"],"records":[{"fields":{"record":"-0000007552","run":"0","address":"R:0007799C","cycle":"snoop","data":"","symbol":"","ti.back":""},"raw":"-0000007552* 0*              R:0007799C snoop"},{"fields":{"record":"-0000007550","run":"0","address":"R:0007799C","cycle":"snoop","data":"","symbol":"","ti.back":"555.238us"},"raw":"-0000007550* 0*              R:0007799C snoop                                                     555.238us"}],"bytes_read":4095,"truncated":true}
```

- `mode`：恒 `"PC"`（程序计数器采样）。
- `duration_ms`：实际采样窗口毫秒数（`duration × 1000` 取整）。
- `columns`：表头列名（按 `*` 分列 trim；真机观测为
  `record/run/address/cycle/data/symbol/ti.back`；首行命令回显与 `-`/`*` 分隔行不进列）。
- `records`：每条采样记录 `fields`（列名 → 单元格字符串）+ `raw`（整行原文）。
- `truncated` / `bytes_read`：与 `get_window_content` 同义。
- `note`：仅在 `records` 为空时出现，提示目标可能 down/未运行或不支持 SNOOPer
  （先查 `get_state`）。

**运行态记录格式（真机观测，2026-12-15，T32 R.2023.02）**：记录行如
`-0000007552* 0*              R:0007799C snoop ... 555.238us`——`record`
与 `run` 之后带 `*` 分隔符，其余列按表头列位对齐；`run` 为核编号（0/1，SMP
双核），`address` 为 `R:<hex>`（PC 采样值），PC 模式下 `cycle` 恒为 `snoop`、
`data` 为空；未加载符号时 `symbol` 为空；`ti.back` 形如 `555.238us`（最早的
若干条记录可能没有该值）。解析按表头列宽切分并把各列映射回 `fields`（最后一列
`ti.back` 取到行尾，以容纳比表头更宽的时间文本）；列数与表头一致的行仍按 `*`
分列。**真机补充观测（2026-12-16）**：`symbol` 列有内容时，行内会在该列前多出
一个 `*` 分隔符（落在该列表头 span 的起始位置），切分后从映射值两端剔除 `*`；
此类行同样按表头列位映射，样本行如
`-0000002000* 0*              R:00200800 snoop                    *aer_rec_count_list_ctrl+0x1080`。
**无符号记录对齐（真机补充观测）**：record 不含前导 `-` 时整行比表头窄一列，
解析以表头与记录行各自首个 `*` 的列偏移差平移所有列边界，再按同一固定列宽
映射，因此无符号行同样正确落入各列（断言见 `src/tools/snoop.rs`
`parse_aligns_unsigned_records_to_the_header_columns`）。

**宽容解析**：不符合上述两种布局的行只保留 `raw`（`fields` 为空对象），原始行
始终不丢；表头行缺失时不产出记录（结果带 `note`）。真机样本与断言见
`src/tools/snoop.rs` 的 `parse_maps_the_live_running_state_pc_rows` 与
`parse_maps_live_rows_with_populated_symbol`、报告
docs/live-verification-report.md §22/§23。

**已知 T32 稳定性观测（2026-12-15）**：T32 R.2023.02 在本机对 `SNOOPer.List`
窗口以 `requested=16000` 读取（经 `get_window_content` 探针）时出现 `t32marm.exe`
崩溃（Windows 应用事件异常代码 `0xc0000409`），随后 Remote API 端口关闭；默认
`requested=4096` 的运行态采样正常。因此该窗口一律用 `offset` 分页取更多记录，
不要靠加大单次读取；两个读取入口的发送侧钳制见下两段。

**发送侧钳制（2026-12-28）**：`requested` 的接受范围保持 `1..=16000` 不变（冻结
错误消息不变），但窗口读取实际发送的值被钳制到观测安全的 `4096`（内部常量
`SNOOP_SEND_CAP`），因此经 `snoop_pc` 的大 `requested` 不可能再复现上述 T32 崩溃。
`truncated` 按钳制后的发送值计算。

**`get_window_content` 同款钳制（2026-12-28）**：§22.4 的崩溃请求正是通用的
`get_window_content` 读取 `SNOOPer.List`，因此该钳制同样覆盖这条路径：`command`
去空白、去掉 TRACE32 自身回显所用的设备限定前缀（`B::`/`::`，可叠加）并忽略
大小写后等于 `SNOOPer.List` 时，窗口读取实际发送的值同样钳制到 `4096`——设备
限定拼写与名称内空白读的是同一个窗口，因此所有自然拼写都命中同一钳制；其他
窗口命令仍按单帧上限钳制到 `16000`（`WINDOW_REQUESTED_MAX`）。
`get_window_content` 的参数、接受范围（`requested` 为 `1..=65535`）、冻结错误消息
与结果形状均不变，只有发送值变化；`truncated` 按钳制后的发送值计算，分页仍用
`offset`（见上一段的稳定性约束）。

**错误**

- 未连接 → `RuntimeError`
- `duration` 越界 → `ValueError`（冻结消息 `snoop_pc requires 'duration' between 0.1 and 60 seconds`）
- `requested` 越界 → `ValueError`（冻结消息 `snoop_pc requires 'requested' between 1 and 16000 bytes`）
- `SNOOPer.Mode`/`Arm`/`OFF` 任一被 T32 拒绝 → `CommandError`（透传命令族错误文本）
- 窗口读取失败 → 同 `get_window_content` 的状态映射；传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：改变调试器侧 SNOOPer 状态（Arm → OFF），不停机、不写目标内存；三命令经
`run_command` 同款 PRACTICE 通道执行、`SNOOPer.List` 经窗口命令开窗，因此本工具归
`Practice` 类：`readonly`/`strict` 策略下不可用，仅 `unrestricted` 可用。整个序列
（含采样等待）持实例锁完成，并发调用不会把其他 PRACTICE 命令交错进采样窗口。
若在 `SNOOPer.Arm` 之后采样等待或后续步骤被取消（future drop），或 `SNOOPer.OFF`
失败，`DisarmOnDrop` 守卫以 detached task 重新取得实例锁并在同一连接上尽力补发
`SNOOPer.OFF`（失败忽略），避免 SNOOPer 残留 Armed 状态；清理不阻塞取消返回。

**依赖**：活动连接；SNOOPer 能力视设备（不支持时 Arm/OFF 回 `CommandError`）。

**降级**：无（宽容解析兜底为 `raw`，捕获为空时用 `note` 说明，均不失败整个调用）。

## 16. Lua

### `run_lua_script`

**用途**：在 TRACE32 内执行 Lua 脚本，并把脚本的输出缓冲取回（`0x74/0xB0` LUA_EXECUTE）。

**参数**

| 参数 | 类型 | 必填 | 默认 | 允许值 / 说明 |
|---|---|---|---|---|
| `script_path` | string | 是 | — | Lua 脚本路径（T32 侧可见）；≤ 512 字节 |
| `mode` | integer | 否 | `1` | 执行模式位组合：bit0=执行（1）、bit1=强制替换已存在脚本（2）、bit2=加载到目标（4）；`0..=255` |
| `input` | string | 否 | — | base64 编码的输入数据；解码后 ≤ 4095 字节；总预算 `12 + script_path 字节数 + input 解码字节数 ≤ 15360` |
| `output_size` | integer | 否 | `2048` | 输出缓冲上限 `1..=4095` |

**成功结果**

```json
{"script_path":"demo.lua","output":"b3V0IQ==","output_size":2048}
```

- `output`：T32 返回的脚本输出，base64 编码（任意二进制安全）。

**错误**

- 未连接 → `RuntimeError`
- `script_path` 缺失/超长 → `ValueError`（冻结消息 `run_lua_script requires 'script_path' no longer than 512 bytes`）
- `input` 非 base64 / 解码超长 → `ValueError`（冻结消息 `run_lua_script 'input' must be valid base64` / `run_lua_script 'input' decodes to more than 4095 bytes`）
- `mode` 越界 → `ValueError`（冻结消息 `run_lua_script 'mode' must be between 0 and 255`）
- `output_size` 越界 → `ValueError`（冻结消息 `run_lua_script requires 'output_size' between 1 and 4095`）
- 总预算超限 → `ValueError`（冻结消息 `run_lua_script request exceeds the 15360-byte total budget`）
- T32 拒绝（族 State）→ `ApiError`；其他状态按映射
- 传输失败 → `ApiConnectionError` / `TimeoutError`

**副作用**：在 T32 内执行任意 Lua 脚本。

**依赖**：活动连接；脚本对 T32 侧可见。

**降级**：无。

## 待确认项

以下行为无法在本轮允许读取的范围内完全确认；实现时应以真实 TRACE32 行为或评审结论补齐，不得凭猜测固化：

1. `step`、`step_asm`、`step_hll` 的 T32 操作族（决定 FN1–FN4 映射的具体错误类别）；`run_practice_script`、`get_practice_macro`、`set_practice_macro` 的操作族同理。
2. 断点 Display 中 `action` 段在取值 0–4 以外的渲染（实测 0–4 均为 `NONE`）。
3. `PerFile.title` 的来源与提取规则（实测恒为空字符串）。
4. `search_trace32_docs` 摘录窗口的精确字符边界、去重规则与“每文档最多 5 条”的实现细节（实测最多 5 条、换行以 ` | ` 连接）。
5. `write_memory` 传入空 `data` 时对 T32 发起 0 字节写入的结果。
6. `get_practice_macro` 返回 `name` 的规范化规则（是否去除前导 `&`、是否保留大小写）。
7. PDF 扩展名匹配是否大小写敏感（当前仅验证 `.pdf` 小写）。
