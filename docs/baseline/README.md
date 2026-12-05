# 外部契约基线

本目录只保存**归一化后的外部接口事实**，用于独立重写期间的行为冻结与回归比较。

## 基线

- 采集对象：独立重写开始前本项目构建出的二进制
- 采集日期：2026-12-05

## 采集方法

1. `cargo build`
2. 通过 stdio 启动二进制（指向一个不可达的本地端口，避免真实连接影响输出），
   依次发送 MCP `initialize`、`notifications/initialized`、`tools/list`。
3. 把完整的 `tools/list` 响应保存到仓库外。
4. 运行归一化脚本，生成 `contract.json`。

原始响应包含采集时的工具描述，**不提交进仓库**；`contract.json` 只保留结构事实。

## 归一化规则

- 每个工具保留：`name`、参数列表、参数是否必填、去除 `description` 后的完整
  参数 schema（含 `type`、`default`、`enum`、`items` 等）、工具级
  `input_schema_type` 与 `additional_properties`。
- `golden-errors.json` 保存三个无硬件场景的精确响应：未连接时调用工具、
  未连接时 `disconnect`、连接被拒绝的 `connect`。这些是固定文本/错误形状的
  快照。
- 工具顺序按名称排序；参数顺序也按名称排序，便于稳定比较。
- 不保留：工具描述、参数描述、任何说明性文本。

## 用途

- schema 重建与兼容性契约测试以此为参数契约的唯一来源。
- 成功返回 JSON 的形状来自 `docs/tool-spec.md`，不来自本目录。
