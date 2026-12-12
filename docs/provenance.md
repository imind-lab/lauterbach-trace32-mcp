# 来源声明与相似度审计

状态：完成（实现、审计与验收）
最后更新：2026-12-13

## 1. 目标

本文件记录独立实现所依据的来源、排除的材料与相似度审计结果，使“行为冻结、
实现独立”的工程主张可以被复核。它不是法律意见，也不宣称超出证据范围的
洁净室结论。

## 2. 允许来源

| 来源 | 用途 | 访问方式 |
|---|---|---|
| `~/t32/pdf/api_remote_c.pdf` | C API 行为、错误码、传输语义 | 官方资料；可全文检索 |
| `~/t32/pdf/app_remote_control.pdf` | Remote API 配置与能力 | 官方资料 |
| `~/t32/pdf/general_ref_*.pdf` | PRACTICE 命令/函数语义 | 官方资料 |
| `~/t32/demo/api/capi/src/t32.h` | 错误码、状态码 | 行为参考 |
| `~/t32/demo/api/capi/src/{hremote.c,t32nettcp.c,hlinknet.c,tcpsimple2.c,tcpsimple2.h}` | 线协议行为 | 仅行为参考；不复制、不逐行翻译 |
| 本机 `~/t32` 模拟器或真实硬件 | 文档未覆盖的字节级行为 | 观察记录 |
| 项目早期采集并归一化的外部契约事实 | 工具名/参数/返回形状/固定文本 | 归一化后存于 `docs/baseline/` |
| 官方 `t32mcp` 仓库的公开行为（执行策略、脚本头部契约、skills 目录机制） | 仅行为借鉴：策略名/分类语义、头部字段与类型名、技能目录与 strict 脚本声明 | 经 `docs/official-t32mcp-review.md` 归档；未复制代码或注释 |

协议规范见 `docs/protocol-spec.md`，工具行为见 `docs/tool-spec.md`。规范中的
每个协议小节与字节向量均标注来源类别（官方文档 / 官方 C API 行为 / 模拟器
观察）。

## 3. 独立实现与排除来源

- 除通过 Cargo 正常引用的第三方依赖外，本项目未复制或改编任何第三方实现的
  源码、注释、测试或说明文字；代码与文档的表达均为本项目原创（第三方依赖的
  许可证与版权声明除外，见 `THIRD_PARTY_NOTICES.md`）。
- `src/tools/disasm.rs` 的 AArch64 CPU 型号标签表（`AARCH64_TAGS`）按 ARM 公开
  的核心命名事实整理（哪些 Cortex 型号实现 A64 指令集），表达为本项目原创；
  依赖的 capstone 0.14 / capstone-sys 0.18 为 Cargo 正常引用的第三方依赖，
  属第一条已覆盖的类别。
- capstone-sys 0.18.0 内嵌的 Capstone C 引擎源码为 BSD-3-Clause（COSEINC）与
  LLVM/NCSA 双许可（AArch64 反汇编器源自 LLVM），crate 顶层声明 MIT。以源码
  形式经 crates.io 分发时 crate 声明已覆盖；若未来分发编译产物，需在
  `THIRD_PARTY_NOTICES.md` 补充 BSD-3 与 LLVM/NCSA 归属行。
- 相似度审计只与仓库外的两个受限基线比较；基线名称与位置不写入本仓库，
  审计报告亦保存在仓库外。
- 实现者与规范作者不读取受限基线；审计者只读受限基线用于相似度比对。

## 4. 实施方式

- 先冻结外部契约并完成工具/协议规范，再按
  `wire → model/rcl → error/util → schema/tools → mcp` 分层重建。
- 每个任务先写失败测试，再写最小实现；提交前运行
  `cargo test`、`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`。
- 外部契约由 `tests/compat_contract.rs` 固化；依赖真实硬件的路径不进入默认
  测试套件。
- **P2-8 skills 机制的行为依据**：`--skills`/`T32_SKILLS` 可重复的技能根、
  技能目录（`SKILL.md` + `scripts/*.cmm`）、名称白名单与 `strict` 脚本声明这几项
  能力面，来自 `docs/official-t32mcp-review.md` 归档的公开行为；目录布局、
  `trace32://skills[/<name>]` URI 形状、清单与错误固定文本、canonicalize
  包含性校验、`run_skill_script` 的 DO 引号参数与 LF→CRLF 处理均为本项目
  原创设计。实现过程中未读取或复制第三方实现的代码、注释或测试。

## 5. 相似度审计

### 5.1 方法与阈值

- 脚本：`scripts/similarity_audit.py`
- 允许清单：`scripts/audit_allowlist.txt`（只含官方常量、冻结固定文本、
  通用库名）
- 代码：剥离 Rust 注释后按标识符/标点分词，20-token 滑动窗口。
- 散文：ASCII 单词 + 中文二元组，8-token 滑动窗口；跳过 fenced code。
- 同时报告每个匹配的最长连续 token 串。
- 范围：`src/`、`tests/`、`docs/`、`README.md`、`CLAUDE.md`。
- 通过标准：无未列入允许清单的匹配；人工抽查最长的原始匹配，确认均为协议
  常量、官方错误码、固定文本或通用惯用法。

### 5.2 结果

两个受限基线的正式审计均为 **0 条未允许匹配，退出码 0**；报告保存在仓库外。
2026-12-05 许可合规改动（商标声明、SPDX 头、第三方声明）后复跑同一命令，
两个基线仍为 0 条未允许匹配。

允许清单只抑制左侧首个 shingle 命中，因此审计者另以空允许清单重跑同一
命令，枚举被允许清单覆盖的原始重叠。最终树上高于阈值的原始匹配共 **8 条**，
逐条分类如下：

| # | 类型 | 最长 run | 候选位置 | 内容摘要 | 分类 |
|---|---|---|---|---|---|
| 1 | code | 44 | `src/schema/memory.rs` | dtype 枚举 `int8`…`double` | 冻结契约文本（参数枚举） |
| 2 | code | 27 | `src/schema/breakpoint.rs` | 断点 impl 枚举 `auto/soft/onchip/hard/mark` | 冻结契约文本（参数枚举） |
| 3 | code | 27 | `src/schema/composite.rs` | 同上（复合工具复用该 schema） | 冻结契约文本（参数枚举） |
| 4 | code | 23 | `src/schema/breakpoint.rs` | 断点 type 枚举 `program/read/write/rw` | 冻结契约文本（参数枚举） |
| 5 | code | 23 | `src/schema/composite.rs` | 同上（复合工具复用该 schema） | 冻结契约文本（参数枚举） |
| 6 | prose | 16 | `README.md` | dtype 名单与 byteorder 取值 | 冻结契约文本（参数枚举） |
| 7 | prose | 10 | `docs/tool-spec.md` | dtype 名单 | 冻结契约文本（参数枚举） |
| 8 | prose | 8 | `docs/tool-spec.md` | 固定地址示例 `0x20000000` / `D:0x1000` | 冻结契约文本（固定示例） |

结论：8 条全部是工具名、参数枚举、dtype 名称或固定示例等冻结外部契约，
没有实现逻辑、注释、函数组织或说明散文的重叠。

允许清单中的条目均属冻结外部契约数据：dtype 名称、寄存器 unit 名称、断点
impl/type 枚举值、固定地址示例与执行控制工具名清单。其中寄存器 unit 条目
（`CPU`/`FPU`/`VPU`）属于预防性添加：它没有被本轮空允许清单报告的原始
重叠命中，保留原因是这些名字本身是冻结参数枚举。没有为普通函数、注释或
散文新增条目，也没有用允许清单掩盖代码重叠。

## 6. 已知局限

- 同一维护者接触过本项目早期的内部实现，严格法律意义上的洁净室无法由本
  流程完全保证。
- 协议常量、官方错误码、标签名与冻结固定文本必然相同；这些已登记为允许项。
- 行为冻结意味着工具名、参数、JSON 字段名与部分输出文本相同；这些属于
  兼容性约束，不是实现表达。
- 若最终审计发现实质性重叠，应回到对应模块重写；无法消除时保留相应的
  来源声明，不虚假宣称独立。

## 7. 访问记录

| 角色 | 读取内容 | 备注 |
|---|---|---|
| 规范作者 | 官方资料、项目早期外部契约基线 | 未读取受限基线 |
| 实现者 | 新规范与官方资料 | 未读取受限基线 |
| 审计者 | 两个受限基线（仅审计） | 只运行相似度比对并人工复核最长匹配，未复制或改写任何代码 |

## 8. 审计执行

- 两条审计命令均以 `--self .` 与 `--other <受限基线>` 运行；基线位置与
  报告保存在仓库外，不写入本仓库。
- 正式结果：两个受限基线均为 0 条未允许匹配（退出码 0）；空允许清单复跑
  结果见 §5.2。

## 9. 联调执行记录

| 日期 | 测试 | 环境 | 结果 |
|---|---|---|---|
| 2026-12-05 | `T32_INTEGRATION=1 cargo test --test integration_t32 -- --ignored --nocapture` | 实现环境无 TRACE32 模拟器/硬件，`~/t32` 无带 `RCL=NETASSIST PORT=20000` 的运行实例 | 未执行（`tests/integration_t32.rs` 为 `#[ignore]` 且需 `T32_INTEGRATION=1`，常规 `cargo test` 不会触碰硬件） |

`tests/compat_contract.rs` 与 `tests/smoke_stdio.rs` 不依赖真实硬件：前者用
回环 TCP 对端完成 RCL 握手以验证 `connect`/`disconnect` 固定文本，后者以
关闭端口启动二进制并完成 MCP stdio 握手、`tools/list`、`resources/list`。
