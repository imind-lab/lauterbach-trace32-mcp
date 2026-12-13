# 官方 t32mcp 仓库评审（2026-12-12）

> 来源：https://gitlab.com/lauterbach/t32mcp（官方仓库；本机网络无法直连
> GitLab，经 GitHub 镜像 `lauterbach-mirror/t32mcp` 分析，镜像止于
> 2026-12-07）。评审对象版本 v0.3.1（2026-10-27）。行为依据用途：借鉴
> 设计/功能点，不复制代码（洁净室纪律，见 CLAUDE.md 第 8 条与
> `docs/provenance.md`）。

## 1. 定位与路线

官方路线：**极工具面 + Agent Skills + 执行策略**。仅 4 个工具，把能力
下沉到 PRACTICE 脚本（`.cmm`）层，脚本即"工具"：

| 工具 | 作用 |
|---|---|
| `trace32_manage_instances` | 动态管理 PowerView 实例（AMP，`--port` 可重复） |
| `trace32_get_status` | 结构化查询：实例 → 核（`CORE()`）→ CPU/状态行/寄存器 |
| `trace32_run_script` | 运行 `*.cmm`，带声明式参数校验（JSON header） |
| `trace32_run_command` | 单条 PRACTICE 命令（仅 unrestricted 策略） |

配套内置技能 `lauterbach-trace32-debug-basic`（25 个脚本）与
`lauterbach-trace32-skill-creator`（脚本/skill 创作规范，含写 eval 的
约定）。订阅用户另可经 t32chat 安装更大技能集。

## 2. 关键设计（与本项目对比）

| 维度 | 官方 t32mcp | 本项目 |
|---|---|---|
| T32 访问 | FFI 绑定官方 `t32api64`（每平台预编译库） | 洁净室自实现 RCL 线协议（`src/wire/`、`src/rcl/`） |
| MCP 协议 | 自研 ~45K 行（typify 生成，双规范 2025-03-26 / 2025-11-25），弃 rmcp | `rmcp` 3.12 |
| 传输 | stdio + HTTP（Bearer token + CORS + `--bind`） | stdio + Streamable HTTP（`--bind`，Bearer token + Origin 准入，非 CORS） |
| 实例 | 多实例/AMP（懒连接，按 port 寻址，`trace32_manage_instances`） | 按 port 的实例注册表（逐调用 `instance` 选择、`manage_instances`、非默认实例惰性连接） |
| 安全 | 执行策略（unrestricted/scripts/strict）裁剪工具集 | 三层执行策略（unrestricted/readonly/strict）+ `tools/list` 过滤与 dispatch 门控 |
| 脚本输出 | AREA A000 管道（命名管道/FIFO，O_NONBLOCK、drain ≤64 MiB、退出 detach） | `T32_GetMessage`(0x76) 当前行语义（真机验证） |
| 脚本入参 | 头部 JSON 声明（type/pattern/enum/optional）+ 未知参数拒绝 | 仅宏名注入防护 |
| 指令 | 按策略三套 server instructions | 基础文本 + 按策略变体 + Skills/Instances 段 + hints 追加 |
| 测试 | TRACE32 模拟器进 CI（Docker 镜像 + nextest + pytest） | 回环契约测试；真机 `#[ignore]` |
| 发布 | CHANGELOG 驱动、五平台 release 管线、脚本接口版本号 | tag/release 手动 |

其它实现要点：

- 构建期用 `typify`/`schemars`/`rustfmt-wrapper` 从 Rust 类型生成 MCP
  JSON Schema（`build.rs`）——我们则手写 schema + 冻结契约测试。
- `device_prompt` 参数（`"B::"` 调试器/模拟器 vs `"::"` TRACE32 OS 层），
  字母数字 + `::` 白名单（≤10 字符）防注入。
- `get_status` 输出 schema（MCP 2025-11-25 规范的 output_schema 结构化
  结果）；工具同时返回 text 与结构化 JSON。
- 实例懒连接；`CORE.Select`/`CORE()` 选择核；`STATE.TARGET()` 状态行。
- HTTP 传输安全模型：`--bind`（默认 127.0.0.1）、非回环绑定强制
  `--token` + `--allow-origin`、带 `Origin` 头的请求默认 403。
- 脚本 header 版本化：`SCRIPT_INTERFACE_VERSION=1`，不匹配拒绝/警告。
- 已弃 rmcp 改用自研协议层，但支持两个 MCP 规范版本（说明 2025-11-25
  规范已成型，值得关注）。

## 3. 可借鉴 / 可增强点（分级）

### P0 — 安全与防注入

1. **执行策略（Execution Policy）**：`--execution-policy` 按策略裁剪
   工具。本项目 59 工具中写/控制/PRACTICE 类无门控。→ 落地为
   `unrestricted`（默认，全量）/ `readonly`（仅信息类）/ `strict`（被动
   白名单），registry 按策略过滤 + dispatch 门控 + 结构化
   PolicyDenied 错误。
2. **脚本参数声明式校验**：`.cmm` 头部 JSON（`interface`/`strict`/
   `arguments{type|pattern|enum|optional}`），未知参数/类型不符直接拒绝
   （防注入命令行）。→ `run_practice_script` 增加 header 解析与校验；
   5 种预定义类型（address/symbol/wildcard/string/number，`number`
   含 PRACTICE 小数点的正则 `^[0-9]+\.?$`）。
3. **脚本接口版本号**：`SCRIPT_INTERFACE_VERSION` 常量 + header
   `interface` 声明，不匹配拒绝/警告。

### P1 — 部署形态与能力增强

4. HTTP 传输 + Bearer token + CORS 起源白名单（评估 `rmcp` 是否提供
   HTTP transport，否则自衬一层）。
5. 结构化系统状态复合工具（实例→核→CPU/状态行/寄存器快照），对齐
   `trace32_get_status` 的信息面。
6. 多实例/AMP：连接槽演进为按 port 懒连接 + 实例管理工具。
7. `device_prompt` 参数（`run_command` 增加受限校验：仅字母数字+`::`）。

### P2 — 工程化与生态

8. Skills 目录机制（`--skills` 可重复；`skill_name`/`script_name`
   白名单 `[A-Za-z0-9_-]` 防路径逃逸；strict 只运行声明 `"strict": true`
   的脚本）——与 `trace32://hints` 机制互补。
9. 脚本输出管道加固细节：macOS `O_NONBLOCK` 平台常量（`0o4000` 是
   `O_EXCL`！）、drain 上限 64 MiB、退出 detach（否则 PowerView 持续写
   死 FIFO，下一个 `PRINT` 报 "critical error accessing file pipe"）、
   错误/警告恒入 AREA A000 与选中窗口无关→对照审计我们的消息通道。
10. `CHANGELOG.md`（Keep a Changelog）+ 平台命名 release 资产。
11. 按策略分变体的 server instructions。

### P3 — 长期

12. TRACE32 模拟器 CI（依赖模拟器许可，记入测试策略备忘）。
13. REUSE 许可标注（与 NOTICE/provenance 体系可择优融合）。

## 4. 明确不采纳

- **自研 45K 行 MCP 协议**：保留 `rmcp`（顺带检验其对 2025-11-25 规范
  的支持度）。
- **绑定官方 `t32api64`**：与洁净室线协议路线冲突，引入每平台预编译库
  分发负担；可借鉴的仅是官方库暴露的行为语义（`STATE.TARGET()`、
  `CORE.Select`——与我们的 `CORE <n>.` 真机表现一致）。
- **4 工具极简路线**：不砍工具；取"skills 化"思路作补充而非替代。

## 5. 落地状态

- [x] 2026-12-12 评审存档（本文档）
- [x] P0-1 执行策略（`--execution-policy`）
- [x] P0-2 `run_practice_script` 脚本头部参数校验
- [x] P0-3 脚本接口版本号（随 P0-2 一并落地）
- [x] P1-4 Streamable HTTP 传输（`--bind`/Bearer token/Origin 白名单；stdio 默认不变）
- [x] P1-7 run_command device_prompt 受限校验
- [x] P1-5 结构化系统状态（`get_system_info` 增量字段 + `include_registers`）
- [x] P1-6 多实例/AMP（按 port 的实例注册表、逐调用 instance 选择、manage_instances、非默认实例惰性连接）
- [x] P2-8 Skills 目录机制（`--skills` 可重复、`run_skill_script`、
      `trace32://skills` 资源、strict 脚本声明门控）
- [x] P2-9 脚本输出管道加固细节对照审计（`docs/message-channel-audit.md`、
      `is_error_typed` 收敛）；探针未执行（无真机）
- [x] P2-10 CHANGELOG 与平台命名发布资产（打包脚本 self-test 进 CI；
      真实 tag 发布待用户同意）
- [x] P2-11 按策略分变体的 server instructions（readonly/strict 冻结文本 + strict `include_registers` 参数门控）
- [ ] P3 待排期（见上）

> 合规：参考其公开实现仅作行为依据；后续实现按 CLAUDE.md 规范先行 +
> TDD，来源记入 `docs/provenance.md`；不复制代码/注释。