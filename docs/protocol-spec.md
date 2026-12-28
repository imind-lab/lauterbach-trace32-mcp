# TRACE32 Remote API (RCL) 线协议规范

本文是面向 Rust MCP 服务器的 clean-room 线协议说明，只依据 Lauterbach 官方材料：

- `~/t32/pdf/api_remote_c.pdf`（API for Remote Control and JTAG Access in C，Release 02.2026）
- `~/t32/pdf/app_remote_control.pdf`（PowerView Remote Control，Release 02.2026）
- `~/t32/pdf/installation.pdf`（TRACE32 Installation Guide）
- `~/t32/demo/api/capi/src/t32.h`
- `~/t32/demo/api/capi/src/hremote.c`
- `~/t32/demo/api/capi/src/t32nettcp.h`、`t32nettcp.c`
- `~/t32/demo/api/capi/src/tcpsimple2.h`、`tcpsimple2.c`
- `~/t32/demo/api/capi/src/hlinknet.c`

约定：

- 未特别说明时，所有多字节整数均为**小端序**（little-endian）。官方 C API 在发送前用 `SETWORDVAR`/`SETLONGVAR`/`SETQUADVAR` 做主机序到线序的转换；在 `T32HOST_BE` 主机上这些宏会反转字节序（`t32.h:1264-1275`）。
- `u8`、`u16`、`u32`、`u64` 分别表示 1、2、4、8 字节无符号整数。
- 本文把官方 PDF 的内容标为“官方文档”，把从官方 C API 源码布局推得的行为标为“官方 C API 行为”。本文没有使用真实硬件或模拟器抓包，因此不出现“模拟器观察”向量。
- “未验证”表示官方材料没有给出足够信息，不能据此实现。

---

## 1. TCP 传输层（NETTCP）

### 1.1 连接与版本握手

TCP 是面向连接的字节流。官方 C API 的 TCP 通道在建立 TCP 连接后，先交换两条固定格式的握手帧，然后才进入 RCL 请求/响应：

1. 客户端发送 `T32_NETTCP_CLIENT_INFO`（类型 `0x0001`），payload 固定 32 字节：
   - offset 0..3：`T32_NETTCP_VERSION`，值为 `0x01000000`，小端写入；
   - offset 4..5：接口类型 `T32_NETTCP_INTFTYPE_RCL = 0x0001`，小端；
   - offset 6..7：保留，写 0；
   - offset 8..11：`T32_NETTCP_RCL_VERSION = 0x01000000`，小端；
   - offset 12..31：未使用，写 0。
2. 服务端返回 `T32_NETTCP_SERVER_INFO`（类型 `0x0002`），payload 至少 12 字节：
   - offset 0..3：服务端 TCP 版本；
   - offset 4..5：接口类型；
   - offset 8..11：服务端 RCL 版本。
3. 客户端校验：
   - TCP 版本 major 必须相同；若客户端 minor > 0，服务端 minor 不得小于客户端 minor；
   - 接口类型必须为 `0x0001`；
   - RCL 版本 major 必须相同；若客户端 RCL minor > 0，服务端 RCL minor 不得小于客户端 minor；
   - payload 长度小于 12 或类型不匹配时，官方 C API 关闭连接并报错。
4. 信息交换成功后，客户端必须立即发送一次 **`T32_Attach`**（`0x71`，`DeviceSpecifier = 1` 即
   `T32_DEV_ICE`），请求体为 Compact 格式 `[02, 0x71, 0x01, id]`，并要求响应状态 `0`。
   - 官方文档（`api_remote_c.pdf` §T32_Attach）明确：默认附加到 `T32_DEV_OS`（`"::"` 基础
     OS 通道）时会 **禁用所有 device-specific 命令**，并"recommended to attach to
     `T32_DEV_ICE` immediately after `T32_Init()`"；官方 Python RCL 1.0.8 的
     `Debugger.connect()` 无条件执行 `T32_Attach(1)`。
   - 真机实测（R.2023.02，`RCL=NETTCP`）：不发送 attach 时，`0x72` 族（基础 OS 命令）
     正常工作，但 **所有 `0x74` 设备族命令（`GetState`/内存/寄存器/断点/符号/trace）永远
     得不到响应**（服务端只发 keepalive），无论目标 up 还是 down。
   - attach 失败（响应状态非 0）视为连接建立失败（`Error::Connection`）。
   - attach 消耗一个请求 id（本实现中为 id `1`）；其响应在 `connect()` 内完成匹配后，
     id 计数器复位为 `0`，使应用层第一个请求仍从 id `1` 开始。RCL 的 id 只是关联令牌，
     官方客户端自身也会在 `255` 处回绕复用，在途唯一即可。

TCP 的 `T32_Init` 只完成上述信息交换；官方 TCP 驱动的 `Sync` 函数直接返回成功，不再发送 UDP 式的 sync 包。

**官方 C API 行为**的客户端握手帧（32 字节 body，类型 `0x0001`）：

```text
20 00 00 00 01 00 00 00   # u32 len=0x20, u32 type=0x0001
00 00 00 01 01 00 00 00   # TCP ver=0x01000000, intf=1, reserved=0
00 00 00 01 00 00 00 00   # RCL ver=0x01000000, 4 个保留 0
00 00 00 00 00 00 00 00
00 00 00 00 00 00 00 00
```

服务端最小 12 字节 body 的示例（类型 `0x0002`，body 12 字节，帧尾 4 字节对齐填充）：

```text
0c 00 00 00 02 00 00 00   # u32 len=12, u32 type=0x0002
00 00 00 01 01 00 00 00   # TCP ver=0x01000000, intf=1, reserved=0
00 00 00 01 00 00 00 00   # RCL ver=0x01000000, 4 字节对齐填充
```

### 1.2 帧头与对齐

每条 TCP 帧由 8 字节头和 payload 组成：

| 偏移 | 类型 | 字段 | 说明 |
|---:|---|---|---|
| 0 | u32 LE | payload length | payload 字节数，不含 8 字节头和 8 字节对齐填充 |
| 4 | u32 LE | message type | `0x0001` client info，`0x0002` server info，`0x0010` RCL request，`0x0011` RCL response，`0x0012` RCL notify |
| 8 | bytes | payload | RCL 消息体；长度由前一字段给出 |

线缆上的总字节数为：

```text
wire_len = align8(8 + payload_len)
align8(n) = (n + 7) & ~7
```

要点：

- **payload length 不包含对齐填充**。接收端必须按 `align8(8 + len)` 跳过填充，下一帧从对齐后的边界开始。
- 官方 C API 发送时只写 length 和 type，不显式清零对齐填充；填充内容未定义，接收端不得解释。
- payload 长度可以为 0，此时 `wire_len = 8`。
- `TCP2_MAX_BLOCK_SZ = 0x4100` 是“payload + 8 字节头”的上限。因此合法 payload 上限为 `0x4100 - 8 = 0x40f8`（16632）字节；此时对齐后总长正好 `0x4100`。
- 官方 C API 的发送检查条件为 `msg_len <= TCP2_MAX_BLOCK_SZ - 8`，接收检查条件为 `msgLen > TCP2_MAX_BLOCK_SZ - 8` 即判错。
- 官方 API 的接收/发送缓冲区各为 `TCP2_BUF_SZ = TCP2_MAX_BLOCK_SZ * 5`；这是实现缓冲，不是协议字段。

**官方 C API 行为**的帧解析顺序（对应 `tcp2_extract_message`）：

1. 缓冲中不足 4 字节：等待更多字节，不能读 length。
2. 读出 `payload_len`。若高位置位（按有符号 `int` 解释为负）或 `payload_len > 0x40f8`：返回协议错误，不能继续解析。
3. 若缓冲不足 `align8(8 + payload_len)`：等待更多字节。
4. 读出 `type`。若 `type < 1`：返回协议错误。
5. 交付 payload 指针和长度；读指针前进 `align8(8 + payload_len)`。
6. 同一缓冲中可能还有下一帧，继续从步骤 1 开始。

### 1.3 截断、超长与粘包

- **截断**：TCP `recv` 返回 0 表示对端关闭；如果此时尚未收满一个对齐帧，官方 C API 返回接收失败，不尝试用剩余字节重新同步。实现应把连接视为不可继续使用，关闭并重连。
- **超长**：length 字段大于 `0x40f8` 时，无法知道下一帧从哪里开始；官方 C API 返回 `-5`。实现应关闭连接，而不是跳过该 length 继续猜。
- **发送侧超长**：客户端要发送的请求编码后超过 `0x40f8` 字节时，属于本地参数错误（`ValueError`），应**在发送前**拒绝且不关闭连接；只有真正的 I/O 失败才使传输不可用。
- **非法 type**：`type < 1` 时官方 C API 返回 `-6`；同样应视为连接级错误。
- **粘包**：一次 `recv` 可能包含多条帧，也可能只包含半条帧；解析器必须基于累积缓冲循环解析，不能假设“一次读 = 一帧”。
- **通知帧**：类型 `0x0012` 是异步通知。官方 TCP 接收路径把通知帧放入队列，继续等待 `0x0011` 响应；通知帧不应与请求/响应序号混淆。
- **未知类型**：官方 TCP 接收路径在握手完成后只接受 `0x0011` 响应和 `0x0012` 通知；其他类型被视为 fatal error。

### 1.4 十六进制向量

以下向量的帧类型和 body 仅用于展示 framing；RCL body 的语义见第 2 节。

**向量 T1：空 body 的 request 帧**（官方 C API 行为；8 字节，无填充）

```text
00 00 00 00 10 00 00 00
```

- `00 00 00 00`：payload length = 0。
- `10 00 00 00`：type = `0x0010`。

**向量 T2：12 字节 body 的 response 帧，带 4 字节对齐填充**（官方 C API 行为）

```text
0c 00 00 00 11 00 00 00   # header: len=12, type=0x0011
00 2a 00 00 00 00 00 00   # body 前 8 字节：status=0, msg_id=0x2a, 6 字节 payload
00 00 00 00               # body 后 4 字节
00 00 00 00               # 对齐填充（8+12=20 -> 24）
```

- body 共 12 字节，`8 + 12 = 20`，对齐到 24，填充 4 字节。
- 填充字节内容未定义；这里写 0 只是示意。

**向量 T3：同一字节流中的两帧**（官方 C API 行为）

```text
04 00 00 00 10 00 00 00   # 帧 A: len=4, type=request
02 73 00 01 00 00 00 00   # body [02 73 00 01] + 4 字节填充；8+4=12 -> 16

03 00 00 00 11 00 00 00   # 帧 B: len=3, type=response
00 01 aa 00 00 00 00 00   # body [00 01 aa] + 5 字节填充；8+3=11 -> 16
```

- 帧 A 的 body 是 PING 请求：`[len=02][cmd=73][sub=00][msg_id=01]`。
- 帧 B 的 body 是响应：`[status=00][msg_id=01][payload=aa]`。
- 解析器先消费偏移 0 的 16 字节，再消费偏移 16 的 16 字节。

**向量 T4：一帧被拆成三个 TCP 分片**（官方 C API 行为）

```text
# 分片 1（5 字节）
04 00 00 00 10

# 分片 2（6 字节）
00 00 00 02 73 00

# 分片 3（5 字节）
01 00 00 00 00
```

- 分片 1 后只有 5 字节，不足 8 字节，不能读 type。
- 分片 2 后共 11 字节，已读到 length=4、type=0x0010，但 `align8(8+4)=16`，仍不足一帧，不能交付。
- 分片 3 后共 16 字节，完整帧到齐；payload 为 `02 73 00 01`，随后 4 字节填充。
- 这演示了“length 可读”与“整帧可交付”是两个不同条件。

**超长帧示例**（官方 C API 行为；收到即报错）：

```text
f9 40 00 00 10 00 00 00
```

- length = `0x000040f9` = 16633，大于 `0x40f8`；不读取后续 body，直接报协议错误。

来源：
- `api_remote_c.pdf` p.18（TCP 配置项的 PACKLEN/TIMEOUT/HOSTPORT 说明）
- `app_remote_control.pdf` p.7（TCP/UDP 与默认端口）
- `installation.pdf` p.52（`RCL=NETTCP` 与 `PORT=20000`）
- `t32nettcp.h:25-39`（TCP 版本、接口类型、帧类型常量）
- `t32nettcp.c:183-259`（客户端/服务端信息握手与版本校验）
- `t32nettcp.c:282-302`（TCP 发送时去掉 5 字节内部前缀）
- `t32nettcp.c:548-578`（TCP 接收：3 字节适配前缀 + RCL 响应拷贝）
- `tcpsimple2.h:21-23`（`TCP2_MAX_BLOCK_SZ = 0x4100`、`TCP2_BUF_SZ`）
- `tcpsimple2.c:543-667`（8 字节头、8 字节对齐、length/type 读写、上限检查）
- `tcpsimple2.c:695-787`（增量接收、截断、粘包处理）

---

## 2. RCL 请求/响应封装

### 2.1 紧凑请求

对简单命令，RCL 请求在 TCP payload 中的布局为：

```text
+--------+--------+--------+--------+-------------------+
| len:u8 | cmd:u8 | sub:u8 | msgid  | payload ...       |
+--------+--------+--------+--------+-------------------+
  offset 0  1        2        3        4 ..
```

- `len`：**对大多数简单命令**，从 `cmd` 到 payload 末尾的字节数，即 `2 + len(payload)`；**不包含** `msgid`，也**不包含** `len` 自身。但存在例外：`T32_WriteMemory` 的 `len` 固定为 `10`，只覆盖 `cmd + sub + 8` 字节固定参数，尾部写入数据完全不计入 `len`（见下表）。
- `cmd`、`sub`：命令/子命令，见第 3 节。
- `msgid`：请求标识，1 字节；官方 C API 每发一条请求递增一次，按 u8 回绕。
- `payload`：命令特定字段；多字节字段小端。
- 对“全量计长”的简单命令，未做 16 位填充的总长为 `4 + len(payload)`；实现不能把这公式套到 `T32_WriteMemory` 或长格式/对象子命令上。

官方 C API 的典型紧凑请求：

| 函数 | 字节布局（不含 TCP 头） | `len` 含义 |
|---|---|---|
| `T32_Ping` | `02 73 00 id` | `2` = cmd + sub |
| `T32_APILock(1000)` | `06 74 94 id e8 03 00 00` | `6` = cmd + sub + 4 字节 timeout |
| `T32_ReadMemory(addr, access, n)` | `0a 74 30 id addr:u32 access:u8 00 size:u16` | `10` = cmd + sub + 8 字节固定参数 |
| `T32_WriteMemory(...)` | `0a 74 31 id addr:u32 access:u8 00 size:u16 data...` | `10` = cmd + sub + 8 字节固定参数；尾部 data 完全不计入 `len`，由传输长度给出 |
| `T32_GetState` | `02 74 10 id` | `2` = cmd + sub |
| `T32_GetLastErrorMessage` | `02 74 19 id` | `2` = cmd + sub |

**奇数长度填充**：官方 C API 在调用传输层前，常把“消息总字节数”向上补齐到 16 位（偶数）边界；`len` 字段仍只计算未填充的 `cmd + sub + payload`。例如 `T32_WriteMemory` 的 `Size` 为奇数时，`len` 仍为 `10`，但 `LINE_Transmit` 传入的长度 `12 + align2(Size)` 会包含 1 个数据填充字节。RCL 的 `len` 不把该填充计入，也不把数据本身计入。

### 2.2 长请求与“首字节 0x00”

当紧凑 `len` 无法放入一个字节时，官方 C API 把首字节写成 `0x00`，表示该请求使用长格式。但官方 C API **没有实现一个所有子命令统一的固定 u16 头**。可观察到两类写法：

**类型 A：`0x00` 后仍是 cmd/sub/msgid，payload 起始处带 u16 长度 `L16`。**

```text
+------+------+------+------+--------+-------------------+
| 0x00 | cmd  | sub  | msgid| L16:u16| 其余 payload ...  |
+------+------+------+------+--------+-------------------+
 offset 0 1      2      3      4..5     6 ..
```

- 这种写法出现在 `T32_Cmd`、`T32_ExecuteCommand`、`T32_CmdWin`、`T32_NopEx` 等函数中。
- `L16` 是**未填充消息总长减 2**，也就是从 offset 0 的 `0x00` 起、到未填充消息末尾的字节数再减去 u16 字段自身的 2 字节。
- 等价地：`L16 = 4 + len(其余 payload)`，因为 `cmd + sub + u16` 共 4 字节。
- 官方 C API 示例 `T32_Cmd("...")`：
  - 紧凑格式：`[strlen+3][72][02][id][command text + NUL]`；
  - 长格式：`[00][72][02][id][strlen+5:u16][command text + NUL]`；
  - 其中 `strlen+5 = (strlen+1) + 4`，符合上面的 `L16` 规则。

**类型 B：只有 `0x00` 标记，payload 直接以命令特定字段开始，没有通用 `L16`。**

```text
+------+------+------+------+-----------------------------+
| 0x00 | cmd  | sub  | msgid| 命令特定字段 ...            |
+------+------+------+------+-----------------------------+
 offset 0 1      2      3      4 ..
```

- 官方 `T32_WriteMemoryEx` 使用 `00 74 33 id`，随后直接是 16 位 `ttype`、可选 `segment`、地址、访问类、属性、长度和数据；没有在 offset 4 放通用 `L16`。
- 因此，**不能把“首字节 0x00 + u16”当作所有长请求的固定头**。实现必须按 `cmd/sub` 识别具体子命令：需要 `L16` 的按类型 A 解析，不需要的按类型 B 解析。
- 在类型 B 中，消息边界由 TCP 帧的 payload length 给出；这也说明 transport length 是最终权威。

**对象类子命令的特殊性**：`RAPI_DSCMD_*_OBJ_*`（如 `0x35/0x36/0x37/0x44/0x45/0x46/0x62/0x67/0x68`）在官方 C API 中又使用各自的“块长度/偏移”约定。例如 `T32_QuerySymbolObj` 把请求首字节固定写 `2`，但在 offset 4..5 写整个消息的 `msgsize`；`T32_WriteBreakpointObj` 把首字节写成整条消息总长。它们不遵循简单命令的 `len8` 规则。实现对象子命令时，应以各子命令自己的头字段为准，不能套用 2.1 的公式。

### 2.3 响应

RCL 响应没有长度字段；其边界由 TCP 帧的 payload length 给出：

```text
+----------+--------+-------------------+
| status:u8| msgid  | payload ...       |
+----------+--------+-------------------+
 offset 0    1        2 ..
```

- `status = 0`：成功。
- `status != 0`：错误码，通常等于 `T32_ERR_*` 常量；`90..93`（`FN1..FN4`）是命令特定错误，见第 6 节。
- `msgid`：必须等于对应请求的 `msgid`。官方 C API 在 `LINE_Receive` 中逐条读取，若响应 `msgid` 与当前请求不一致则丢弃并继续等待；这可以滤掉迟到响应或交错响应。
- `status = 0xfe`：keepalive。官方 C API 不把它当作响应，而是重置重试计数并继续等待；它不是正常错误码。
- 官方 C API 的接收缓冲在真正的 RCL 响应前保留 3 字节适配前缀；TCP 适配器显式把 `out[0..2]` 置 0，再把 RCL 响应的 `status/msgid/payload` 从 `out[3]` 开始拷贝。这 3 字节不是 RCL 响应的一部分，解析 RCL 时应跳过。
- 因此，按 RCL 语义实现时，收到 TCP payload 后直接按 `[status][msgid][payload]` 解析即可；不要模仿官方 C API 的内部 `T32_INBUFFER[-1]` 偏移。

### 2.4 keepalive 与请求 ID 匹配

- keepalive 的判定点是响应首字节 `status == 0xfe`。官方 C API 对 keepalive 不做 `msgid` 匹配，直接继续读。
- 正常响应必须匹配 `msgid`；不匹配时丢弃。实现应设置总超时，避免对端持续发送不匹配响应导致无限等待。
- 官方 C API 的 `T32_Errno` 在通信失败时返回 `-1`（接收失败）或 `-2`（发送失败）；这些是客户端错误码，不是目标错误码。

### 2.5 错误消息响应

`RAPI_DSCMD_GETLASTERRMSG = 0x19` 的响应 payload 布局（相对 RCL payload 的 offset 0）：

| offset | 类型 | 含义 |
|---:|---|---|
| 0 | u32 LE | 最近一次错误码 |
| 4 | u32 LE | 内部错误码（Lauterbach 内部使用） |
| 8 | bytes | NUL 结尾的错误文本 |

示例（RCL 响应 body，不含 TCP 头）：

```text
00 2a                          # status=0, msgid=0x2a
01 00 00 00                    # last error = 1
00 00 00 00                    # internal = 0
45 52 52 4f 52 00              # "ERROR\0"
```

### 2.6 关键证据函数

| 官方 C API 函数 | 观察到的请求布局 | 说明 |
|---|---|---|
| `T32_APILock` | `06 74 94 id timeout:u32` | `len=6`，`payload=4` 字节 timeout，验证 `len=2+payload` |
| `T32_ReadMemory` | `0a 74 30 id addr:u32 access:u8 0 size:u16` | 固定 8 字节 payload，`len=10`；响应数据从 RCL payload offset 0 开始 |
| `T32_WriteMemoryEx` | `00 74 33 id ttype:u16 [segment:u32] addr:u32 access:u16 attr:u32 len:u16 data... 00 00` | 首字节 `0x00`，但**没有**通用 `L16`；证明长格式不是单一固定头 |
| `T32_NopEx(0,0)` | `02 70 00 id` | 空 NOP，`len=2` |
| `T32_NopEx(n>0,opt)` | `[n+2] 70 opt id` + n 字节 | 紧凑长 payload；当 `n > 0xfd` 时首字节改为 `0x00`，offset 4..5 写 `n+4:u16` |
| `T32_Ping` | `02 73 00 id` | 最小请求之一 |
| `T32_GetLastErrorMessage` | `02 74 19 id` | 响应布局见 2.5 |

**十六进制示例**（RCL 层，不含 TCP 帧头）：

```text
# PING 请求（msg_id=0x2a）
02 73 00 2a

# APILock 1000 ms（msg_id=0x2b）
06 74 94 2b e8 03 00 00

# ReadMemory 16 字节，地址 0x1000，D: 访问类（msg_id=0x2c）
0a 74 30 2c 00 10 00 00 00 00 00 10 00

# NopEx：4 字节附加 payload（msg_id=0x2d；4 字节内容仅为示意）
06 70 00 2d aa bb cc dd
```

- `ReadMemory` 的 `len=0x0a` 表示 cmd+sub+8 字节固定参数；总消息为 12 字节，正好偶数，不需要 RCL 层填充。
- `NopEx` 的 `len=0x06` 表示 cmd+sub+4 字节附加 payload；紧凑格式没有长度字段，4 字节从 offset 4 开始。
- 当 `NopEx` 的 `length > 0xfd` 时，首字节变为 `0x00`，offset 4..5 才出现 `length+4` 的 u16，随后是附加 payload；消息总长为 `length+6`（未填充）。该 u16 只在长格式出现，不是通用长度头。

来源：
- `api_remote_c.pdf` p.121（`T32_APILock`）
- `api_remote_c.pdf` p.53（`T32_ReadMemory`）
- `api_remote_c.pdf` p.56（`T32_WriteMemory`）
- `api_remote_c.pdf` p.60（`T32_WriteMemoryObj`）
- `t32.h:92-119`（错误码常量）
- `hremote.c:524-553`（`T32_APILock` 字节布局）
- `hremote.c:599-624`（`T32_NopEx` 紧凑/长格式）
- `hremote.c:669-692`（`T32_Ping`）
- `hremote.c:974-1016`（`T32_WriteMemory` 的 `len=10` 与奇数填充）
- `hremote.c:1086-1146`（`T32_WriteMemoryEx` 的首字节 `0x00` 与无通用 `L16`）
- `hremote.c:1156-1197`（`T32_ReadMemory` 的 `len=10` 与响应偏移）
- `hremote.c:1960-1990`（`T32_Cmd` 紧凑/长格式与 `L16`）
- `hremote.c:2043-2102`（`T32_ExecuteCommand` 长格式）
- `hremote.c:3125-3152`（`GETLASTERRMSG` 响应偏移）
- `hremote.c:8505-8562`（发送 5 字节内部头、响应 3 字节适配前缀、keepalive、msgid 过滤）
- `t32nettcp.c:548-578`（TCP 适配器把 RCL 响应放在 `out+3`）

---

## 3. 命令与子命令 ID

### 3.1 `RAPI_CMD_*` 命令 ID

| 值 | 名称 | 说明 | 本服务器用途 |
|---:|---|---|---|
| `0x70` | `RAPI_CMD_NOP` | NOP | 连通性/空消息测试 |
| `0x71` | `RAPI_CMD_ATTACH` | Attach to Device：附加到指定设备通道。`DeviceSpecifier=1`（`T32_DEV_ICE`）解锁全部 API；默认 `T32_DEV_OS`（`"::"`）**禁用所有 device-specific 命令** | `RclClient::connect` 在传输握手后立即发送（§1.1 步骤 4） |
| `0x72` | `RAPI_CMD_EXECUTE_PRACTICE` | 执行通用 PRACTICE 命令 | `run_command`、`evaluate_function`、`run_practice_script` |
| `0x73` | `RAPI_CMD_PING` | Ping | `ping` |
| `0x74` | `RAPI_CMD_DEVICE_SPECIFIC` | 设备特定命令的容器 | 绝大多数 RCL 操作 |
| `0x75` | `RAPI_CMD_CMDWINDOW` | 带远端窗口句柄的 PRACTICE 命令 | 不需要；官方标记 deprecated |
| `0x76` | `RAPI_CMD_GETMSG` | 取消息行。**当前行语义**（R.2023.02 真机验证：一次 `PRINT` 后连续 30 次读取返回同一行，不弹出；官方文档 T32_GetMessageString："reads the contents of the message line"）；裸 `PRINT` 是官方清行手段 | `get_message` |
| `0x77` | `RAPI_CMD_SELECTPRECMD` | 选择客户端序号的前置命令；官方注明仅 PowerView 内部使用 | 不使用 |
| `0x78` | `RAPI_CMD_EDITNOTIFY` | 编辑通知 | 不需要 |
| `0x79` | `RAPI_CMD_TERMINATE` | 终止 TRACE32 实例 | `disconnect`/退出路径 |
| `0x7A` | `RAPI_CMD_GETMSGSTRING` | 取消息字符串 | 不使用（本服务器仅发送 `0x76`） |
| `0x7E` | `RAPI_CMD_INTERCOMV2` | Intercom V2 | 不需要 |
| `0x7F` | `RAPI_CMD_INTERCOM` | Intercom | 不需要 |

### 3.2 `RAPI_DSCMD_*` 子命令 ID

`RAPI_CMD_DEVICE_SPECIFIC (0x74)` 的第二个字节是子命令。官方枚举值如下。

**状态、信息、求值、错误**

| 值 | 名称 | 说明 | 直接可用 |
|---:|---|---|---|
| `0x10` | `RAPI_DSCMD_GETSTATE` | 取调试器状态 | 是 |
| `0x11` | `RAPI_DSCMD_RESET` | 复位 CPU | 是 |
| `0x12` | `RAPI_DSCMD_STATE_SETNOTIFIER` | 状态通知注册 | 否（本项目不需要） |
| `0x13` | `RAPI_DSCMD_GETCPUINFO` | CPU 信息 | 是 |
| `0x14` | `RAPI_DSCMD_EVAL_GETVALUE` | 求值并取数值 | 是 |
| `0x16` | `RAPI_DSCMD_MEMORY_GETMAP` | 取内存映射（`T32_GetRam`） | 可选 |
| `0x17` | `RAPI_DSCMD_EVAL_GETSTRING` | 求值并取字符串 | 是 |
| `0x18` | `RAPI_DSCMD_EVENT_SETNOTIFIER` | 事件通知注册 | 否 |
| `0x19` | `RAPI_DSCMD_GETLASTERRMSG` | 最近错误消息 | 是 |

**寄存器操作**

| 值 | 名称 | 说明 |
|---:|---|---|
| `0x20` | `RAPI_DSCMD_REGISTER_READ` | 按位掩码读寄存器组（旧接口） |
| `0x21` | `RAPI_DSCMD_REGISTER_WRITE` | 按位掩码写寄存器组（旧接口） |
| `0x22` | `RAPI_DSCMD_REGISTER_PC_READ` | 读程序计数器（`T32_ReadPP`） |
| `0x23` | `RAPI_DSCMD_REGISTER_READBYNAME` | 按名字读寄存器 |
| `0x24` | `RAPI_DSCMD_REGISTER_WRITEBYNAME` | 按名字写寄存器 |
| `0x25` | `RAPI_DSCMD_REGISTER_OBJ_READ` | 寄存器对象读 |
| `0x26` | `RAPI_DSCMD_REGISTER_OBJ_WRITE` | 寄存器对象写 |
| `0x27` | `RAPI_DSCMD_REGISTER_FPU_READ` | FPU 寄存器读（旧接口） |
| `0x28` | `RAPI_DSCMD_REGISTER_FPU_WRITE` | FPU 寄存器写（旧接口） |
| `0x29` | `RAPI_DSCMD_REGISTERSET_OBJ_READ` | 寄存器集合对象读 |
| `0x2a` | `RAPI_DSCMD_REGISTERSET_OBJ_WRITE` | 寄存器集合对象写 |

**内存操作**

| 值 | 名称 | 说明 |
|---:|---|---|
| `0x30` | `RAPI_DSCMD_MEMORY_READ` | 读内存（`T32_ReadMemory`） |
| `0x31` | `RAPI_DSCMD_MEMORY_WRITE` | 写内存（`T32_WriteMemory`） |
| `0x32` | `RAPI_DSCMD_MEMORY_WRITEPIPE` | 流水线写内存 |
| `0x33` | `RAPI_DSCMD_MEMORY_TRANSACTION` | 内存事务列表（`T32_ReadMemoryEx`/`T32_WriteMemoryEx`） |
| `0x34` | `RAPI_DSCMD_MEMORY_ACCESS_SET` | 设置内存访问类（`T32_SetMemoryAccessClass`） |
| `0x35` | `RAPI_DSCMD_MEMORY_OBJ_READ` | 内存对象读 |
| `0x36` | `RAPI_DSCMD_MEMORY_OBJ_WRITE` | 内存对象写 |
| `0x37` | `RAPI_DSCMD_ADDRESS_OBJ_QUERY` | 地址对象查询（MMU 转换、MAU） |
| `0x38` | `RAPI_DSCMD_BUNDLE_OBJ_TRANSFER` | 内存 bundle 传输 |

**断点操作**

| 值 | 名称 | 说明 |
|---:|---|---|
| `0x40` | `RAPI_DSCMD_BREAKPOINT_GET` | 读断点配置（旧接口） |
| `0x41` | `RAPI_DSCMD_BREAKPOINT_SET` | 设置断点（旧接口） |
| `0x42` | `RAPI_DSCMD_BREAKPOINT_CLEAR` | 清除断点（旧接口） |
| `0x43` | `RAPI_DSCMD_BREAKPOINT_MCD` | MCD 断点（未展开） |
| `0x44` | `RAPI_DSCMD_BREAKPOINT_OBJ_READ` | 断点对象读 |
| `0x45` | `RAPI_DSCMD_BREAKPOINT_OBJ_WRITE` | 断点对象写 |
| `0x46` | `RAPI_DSCMD_BREAKPOINT_OBJ_QUERY` | 断点对象计数查询 |

**执行控制**

| 值 | 名称 | 说明 |
|---:|---|---|
| `0x50` | `RAPI_DSCMD_STEP_SINGLE` | 单步（`T32_Step`） |
| `0x51` | `RAPI_DSCMD_GO` | 继续运行（`T32_Go`） |
| `0x52` | `RAPI_DSCMD_BREAK` | 停止运行（`T32_Break`） |
| `0x53` | `RAPI_DSCMD_MODE_SET` | 设置模式（`T32_SetMode`） |
| `0x54` | `RAPI_DSCMD_STEP_MODE` | 带模式单步（`T32_StepMode`） |

**源码、符号、变量**

| 值 | 名称 | 说明 |
|---:|---|---|
| `0x60` | `RAPI_DSCMD_SOURCE_GETFILE` | 按地址取源码文件/行 |
| `0x61` | `RAPI_DSCMD_SOURCE_GETSELECTED` | 取选中源码位置 |
| `0x62` | `RAPI_DSCMD_SYMBOL_GET` | 按名字取符号地址/大小/访问类 |
| `0x63` | `RAPI_DSCMD_TRIGGER_MESSAGE_GET` | 取触发消息 |
| `0x64` | `RAPI_DSCMD_BREAKPOINT_LIST` | 取断点列表 |
| `0x65` | `RAPI_DSCMD_VARIABLE_READVALUE` | 读变量数值（低/高 32 位） |
| `0x66` | `RAPI_DSCMD_VARIABLE_READSTRING` | 读变量为字符串 |
| `0x67` | `RAPI_DSCMD_SYMBOL_GETBYADDRESS` | 按地址取符号名 |
| `0x68` | `RAPI_DSCMD_SYMBOL_QUERYOBJ` | 符号对象查询 |
| `0x69` | `RAPI_DSCMD_VARIABLE_WRITEVALUE` | 写变量数值（低/高 32 位） |

**其他（本项目通常不用）**

| 值 | 名称 |
|---:|---|
| `0x70` | `RAPI_DSCMD_WINDOW_CONTENT` |
| `0x80` | `RAPI_DSCMD_ANALYZER_STATE` |
| `0x81` | `RAPI_DSCMD_ANALYZER_READ` |
| `0x82` | `RAPI_DSCMD_TRACE_STATE` |
| `0x83` | `RAPI_DSCMD_TRACE_READ` |
| `0x92` | `RAPI_DSCMD_DAAPI` |
| `0x93` | `RAPI_DSCMD_DAAPI_HOLD` |
| `0x94` | `RAPI_DSCMD_API_LOCK` |
| `0x95` | `RAPI_DSCMD_API_UNLOCK` |
| `0xA0..0xA6` | `RAPI_DSCMD_FDX_*` |
| `0xB0` | `RAPI_DSCMD_LUA_EXECUTE` |
| `0xC0..0xC4` | flash/GUI 相关 |
| `0xFE` | `RAPI_DSCMD_EXP` |
| `0xFF` | `RAPI_DSCMD_EXTENSION` |

#### 3.2.1 gap-tools 落地的子命令布局

以下布局由 gap-tools 设计落地（设计文档不纳入版本库；依据以本文件与官方 hremote.c 为准），顺序与 `src/rcl/op/` 实现一致。偏移均为 RCL 请求/响应 payload 坐标（即官方 `T32_OUTBUFFER`/`T32_INBUFFER` 减 4，见 §2.3）。

**`0x11` RESET（`reset_cpu`）**

- 请求：空 payload，`RequestFormat::Compact`（长度字节 0）。
- 响应：无 payload；`status == 0` 即成功。

**`0x37` ADDRESS_OBJ_QUERY（`address_translate`，id=0 = MMU translation）**

- 请求：`RequestFormat::CompactLen(2)`；payload `[id:u16=0][msgsize:u16][translation:u16]` + A64 地址块（§5.1）。
- `msgsize` = 整条消息总字节数 = `10 + 地址块长度`（自 `OUTBUFFER[0]` 计起；官方 `streamAddressParams(handle, 0, 10)` 从 offset 10 写入地址块并返回总长，`LINE_Transmit(msgsize)` 发送的正是这个字节数；与 `symbol_by_name` 的 `msgsize` 惯例一致）。
- `translation`：`0x1=TO_PHYSICAL`、`0x2=TO_LOGICAL`、`0x3=TO_LINEAR`。
- 响应：payload 起为 A64 地址块（官方 `extractAddressParams(handle, 4)` 从 `INBUFFER[4]` 读，换算后即 payload offset 0）。
- 错误特例：`status == 0x5A`（FN1，官方映射 `T32_ERR_MMUTRANSLATION_FAIL` 0x10b0）→ 翻译失败；`Error::Api.code` 为 `u8` 放不下 0x10b0，报错用 FN1 状态码 `0x5A` 并附 "MMU translation failed"。

**`0x70` WINDOW_CONTENT（`get_window_content`）**

- 请求：`RequestFormat::Compact`；长度字节 = `15 + strlen(command)`；payload `[requested:u32][offset:u32][print_code:u32][command\0]`。
- `print_code`：`ascii=0x41`、`asciie=0x42`、`asciip=0x43`、`csv=0x44`、`xml=0x45`。
- 响应：payload `[actual:u32][text]`；`text` 为 `actual` 字节（lossy UTF-8）。

**`0x82` TRACE_STATE（`get_trace_state`）**

- 请求：`RequestFormat::CompactLen(4)`；payload `[tracetype:u8][0]`。
- 响应：payload `[state:u8][1..4 未定义][total:u32][record_min:u32][record_max:u32]`（共 16 字节；官方 `T32_GetTraceState` 读 `INBUFFER[4]/[8]/[12]/[16]`，即 payload offset 0/4/8/12；`state` 1 字节，`total`/`min`/`max` 均为 32 位无符号）。
- `state`：`0=switched off`、`1=armed`、`2=triggered`、`3=recording ended`。

**`0x83` TRACE_READ（`read_trace`）**

- 请求：`RequestFormat::CompactLen(14)`；payload `[tracetype:u8][0][start:u32][mask:u32][count:u16]`（共 12 字节；官方 `T32_ReadTrace` 布局，`start` 为 `int32_t` 以 `uint32_t` 补码传输；官方实现见 `hremote.c:2906` 起的 `T32_ReadTrace`）。
- 响应：payload 为裸记录字节流；每条记录字节数 = `popcount(mask) × 4`。大读取按 `4096 / 记录字节数` 条/请求分块（`TRACE_READ_BLOCK`，官方 `LINE_SBLOCK`——`hremote.c:164` 定义 `LINE_SBLOCK 4096`，`hremote.c:2929-2930` 在 `T32_ReadTrace` 内以它钳制单次请求的记录字节数）。响应短于请求块数（trace 缓冲耗尽）时客户端保留已到的完整记录并停止后续分块；超出于请求块数的尾部字节被丢弃。记录内位组布局由 `src/model/tracerecord.rs` 解码（status、external_data、timestamp、phys/logical addr、data、bus/cycle 等）。

**`0xB0` LUA_EXECUTE（`run_lua_script`）**

- 请求：`RequestFormat::Raw`（首字节 0，无通用长度字段）；payload `[filename_len:u16][input_len:u16][output_len:u16][mode:u8][保留:u8][filename][input]`（无 NUL；`mode` 写于 `OUTBUFFER[10]`、文件名起始于 `OUTBUFFER[12]`，`OUTBUFFER[11]` 为保留字节随消息发送，与官方 `T32_ExecuteLua` 逐字节一致）。
- 约束：`filename ≤ 512`、`input < 0x1000`、`output_size 1..=4095`、`12 + filename_len + input_len ≤ 15360`；`filename_len`/`input_len` 超过 `u16` 线上字段范围（65535）在发送前即被拒绝（防止直接使用库 API 时静默截断）。
- 响应：payload 为输出缓冲，截断到 `output_size` 字节；**错误时只读取状态字节**（官方 `T32_Errno = INBUFFER[2]`，从不解析 payload）。

### 3.3 `RAPI_CMD_EXECUTE_PRACTICE` 的子命令

`RAPI_CMD_EXECUTE_PRACTICE (0x72)` 的第二个字节不是 `RAPI_DSCMD_*`，而是 PRACTICE 子操作：

| 值 | 官方用途 | 备注 |
|---:|---|---|
| `0x00` | PRACTICE stop（`T32_Stop`） | 空 payload（由 gap-tools 设计落地：`stop_practice_script`） |
| `0x02` | 执行文本命令（`T32_Cmd`、`T32_CmdWin`） | 命令文本 + NUL |
| `0x03` | 取 PRACTICE 运行状态（`T32_GetPracticeState`） | 响应 1 字节（由 gap-tools 设计落地：`get_practice_state`，非 0 即 running） |
| `0x04` | 执行命令并返回错误文本（`T32_ExecuteCommand`） | 8 字节固定参数 + 文本 |
| `0x05` | 执行函数并返回结果（`T32_ExecuteFunction`） | 8 字节固定参数 + 表达式 |
| `0x06` | 执行函数并返回 double（`T32_ExecuteFunction_Double`） | 8 字节固定参数 + 表达式 |
| `0x07` | 执行函数并返回 u64（`T32_ExecuteFunction_UInt64`） | 8 字节固定参数 + 表达式 |

`0x04/0x05/0x06/0x07` 的固定参数在紧凑格式下从 offset 4 开始：一个 u32 `BufferSize`，随后是 NUL 结尾的文本/表达式。长格式下 `L16` 位于 offset 4..5，固定参数从 offset 6 开始。官方 C API 对 `0x04` 还有响应布局：按 `T32_INBUFFER` 计，`4..7` 未用、`8..11` 为结果长度、`12` 起为错误文本；换算成 RCL payload offset 即 `0..3` 未用、`4..7` 为长度、`8` 起为文本（见 §3.3.1 的同一换算）。

#### 3.3.1 `0x05`（`T32_ExecuteFunction`）的响应布局与结果类型

响应 payload（即 RCL 响应 `[status][id]` 之后的部分）布局：

| payload offset | 类型 | 含义 |
|---:|---|---|
| 0 | `u32` LE | `result_type`：结果类型码，含义见下表 |
| 4 | `u32` LE | `result_size`：结果文本字节数 |
| 8 | 字节串 | 结果文本（长度 `result_size`，不要求 NUL 结尾） |

- 结果文本是 TRACE32 对该表达式求值后的**字符串表示**；类型码只说明如何解读该文本。
  官方原文：“If no error occurred, the buffer holds the result in a string representation.
  The meaning of the result type values is described in the documentation of function `EVAL.TYPE()`.”
- 当响应 `status == FN1 (0x5A)` 时，同一 offset 8 起的区域存放错误文本（长度仍取
  offset 4..7），而不是结果。
- 结果类型码（官方 `EVAL.TYPE()` 表）：

| 值 | 表达式类型 |
|---:|---|
| `0x0001` | Boolean |
| `0x0002` | binary value |
| `0x0004` | Hex value |
| `0x0008` | Decimal value |
| `0x0010` | Float |
| `0x0020` | ASCII value |
| `0x0040` | String |
| `0x0080` | Numeric range |
| `0x0100` | Address |
| `0x0200` | Address range |
| `0x0400` | Time value |
| `0x0800` | Time range |
| `0x4000` | Bit or Hex mask |
| `0x8000` | Empty/No expression parameter |

TRACE32 在出错时也可能返回 `0x0000`；该值不在 `EVAL.TYPE()` 表中，一律按文本处理。

来源：
- `hremote.c:2104-2216`（`_T32_ExecuteFunction_`：`T32_INBUFFER[4]` 为类型、
  `T32_INBUFFER[8]` 为大小、`T32_INBUFFER[12]` 起为文本；FN1 时同区域为错误文本）
- `api_remote_c.pdf` p.28（`T32_ExecuteFunction`）
- `ide_func.pdf` p.58（`EVAL.TYPE()` 返回值表）

### 3.4 哪些操作可直接使用，哪些需要 EXP

**结论：本服务器所需的状态、执行、内存、寄存器、断点、变量、符号、源码和消息操作，都有官方直接子命令，不需要 `EXP`。**

| 能力 | 直接路径 |
|---|---|
| 连接/状态 | `0x73` PING、`0x74/0x10` GETSTATE、`0x74/0x13` GETCPUINFO |
| 执行控制 | `0x74/0x50..0x54`、`0x72/0x02`（PRACTICE） |
| 内存 | `0x74/0x30/0x31/0x33/0x35/0x36` |
| 寄存器 | `0x74/0x20..0x2a` |
| 断点 | `0x74/0x40..0x46`、`0x74/0x64` |
| 变量 | `0x74/0x65/0x66/0x69` |
| 符号/源码 | `0x74/0x60/0x61/0x62/0x67/0x68` |
| 消息 | `0x76`、`0x74/0x19` |
| PRACTICE 宏的读写 | 官方 C API 没有专用宏命令；可用 `0x72/0x02` 发送 PRACTICE 文本，但宏语义属于 PRACTICE 命令层，未在 RCL 文档中定义（见第 7 节） |
| `EXP`（`0xFE`） | 官方 C API 只定义常量，没有构造/解析代码；**没有可用的官方 TLV 规范**，本服务器不应使用 |

`T32_APILock` 使用的是 `0x74/0x94`，不是 `EXP`；不要把 `EXP` 与“扩展/锁”混淆。

来源：
- `hremote.c:25-39`（`RAPI_CMD_*` 枚举）
- `hremote.c:41-121`（`RAPI_DSCMD_*` 枚举）
- `hremote.c:705-727`（`T32_Stop` 使用 `0x72/0x00`）
- `hremote.c:1953-2002`（`T32_Cmd` 使用 `0x72/0x02`）
- `hremote.c:2043-2102`（`T32_ExecuteCommand` 使用 `0x72/0x04`）
- `hremote.c:2104-2216`（`0x72/0x05..0x07`）
- `hremote.c:2270-2293`（`0x72/0x03`）
- `hremote.c:524-590`（`0x74/0x94`、`0x74/0x95`）
- `api_remote_c.pdf` p.23（`T32_Nop`、`T32_Ping`）、p.27-30（执行命令/函数）、p.40（PRACTICE 状态）
- `app_remote_control.pdf` p.7（TCP/UDP 端口与协议选择）

---

## 4. UDP NETASSIST 传输

UDP 是官方默认的旧协议；新实现建议优先 TCP。以下内容来自官方 C API 的 NETASSIST 驱动，部分细节官方文档没有完整说明，已标注“未验证”。

### 4.1 连接握手

1. 客户端创建 UDP socket，绑定 `HOSTPORT`（默认 0，表示由系统分配临时端口）。
2. 向 `NODE:PORT`（默认 `localhost:20000`）发送 **Connect Request**，类型 `0x03`，16 字节有效内容，按 `PACKLEN`（默认 1024）发送，其余补 0：

```text
03 01 01 00 20 4e 50 c3 54 52 41 43 45 33 32 00
```

字段：

| 偏移 | 值 | 含义 |
|---:|---|---|
| 0 | `0x03` | `T32_API_CONNECTREQUEST` |
| 1 | `0x01` | 协议版本信息（官方 C API 固定 1） |
| 2..3 | `0x0001` | `TransmitSeq` 初始值 1，小端 |
| 4..5 | 端口 | 客户端发送端口（`TransmitPort`），示例 `0x4e20` = 20000 |
| 6..7 | 端口 | 客户端接收端口（`ReceivePort`），示例 `0xc350` |
| 8..15 | ASCII | `"TRACE32\0"`（`54 52 41 43 45 33 32 00`） |
| 16.. | 0 | 补到 `PACKLEN` |

3. 服务端返回 **Connect Ack**，官方 C API 期望类型 `0x13`（`T32_API_SYNCACKN_BACK`），16 字节，offset 8 起为 `"TRACE32\0"`；offset 2..3 为服务端起始接收序号。客户端把该序号写入 `ReceiveSeq`，并把 `PacketSize` 设为实际收到的长度。
4. 官方 C API 还识别 `0x23`（连接拒绝）和 `0x53`（旧调试单元应答）；源码注释认为这两个值在现代 PowerView 中基本不会出现。**未验证**，不应作为正常路径依赖。连接窗口内的其他杂散数据报（类型不符、magic 不符、截断）被本实现跳过并继续重试（最多 10 次），只有明确拒绝（`0x23`/`0x53`）立即失败；这与 `udp_sync` 对非 ACK 数据报的容忍一致。
5. 连接完成后，官方 C API 执行一次 **Sync**：
   - 发送 `0x02`（`T32_API_SYNCREQUEST`），16 字节，offset 2..3 为 `TransmitSeq`，offset 8 起 `"TRACE32\0"`；
   - 期望 `0x12`（`T32_API_SYNCACKN`），16 字节，校验 magic，读 offset 2..3 为 `ReceiveSeq`；
   - 发送 `0x22`（`T32_API_SYNCBACK`），16 字节。
6. 连接阶段官方 C API 最多尝试 10 次，每次等待约 0.5 秒；Sync 最多 20 次轮询。

### 4.2 数据报与分片格式

UDP 数据报的前 4 字节是传输头：

```text
+--------+--------+----------+-------------------+
| type:u8| flags  | seq:u16  | payload ...       |
+--------+--------+----------+-------------------+
 offset 0   1        2..3      4 ..
```

| type | 名称 | 方向/用途 |
|---:|---|---|
| `0x01` | `T32_API_RECEIVE` | 服务端到客户端的数据 |
| `0x02` | `T32_API_SYNCREQUEST` | Sync 请求 |
| `0x03` | `T32_API_CONNECTREQUEST` | 连接请求 |
| `0x04` | `T32_API_DISCONNECT` | 断开；16 字节，offset 8 起 `"TRACE32\0"` |
| `0x06` | `T32_API_NOTIFICATION` | 异步通知；`payload[1]` 为通知类型 |
| `0x11` | `T32_API_TRANSMIT` | 客户端到服务端的数据 |
| `0x12` | `T32_API_SYNCACKN` | Sync 应答 |
| `0x13` | `T32_API_SYNCACKN_BACK` | 连接应答 |
| `0x22` | `T32_API_SYNCBACK` | Sync 回送 |

- `flags`：发送方向上 bit0 表示“后面还有分片”（1 = more，0 = last）。接收方向上官方代码把整个字节当作“是否继续”（非 0 继续），并把 `flags == 2` 特殊处理为发送 16 字节 handshake `7`。`flags == 2` 的语义官方源码注释也认为现代 PowerView 不会使用，**未验证**。
- `seq`：每个方向独立递增的 u16 分片序号。发送端从 1 开始，每发一个分片加 1；接收端从连接应答给出的序号开始，每接收一个分片加 1。
- 单个 UDP 数据报的 payload 上限为 `PACKLEN - 4`。默认 `PACKLEN = 1024`，因此默认每片最多 1020 字节。
- 官方 C API 的 UDP 发送路径在 RCL 消息前还保留了 5 字节内部前缀（`T32_OUTBUFFER[-5..-1]`，通常为 0），然后才是 RCL 请求。TCP 发送路径会把这段前缀去掉；UDP 路径不会。**这是官方 C API 行为，不是 RCL 本身的字段。**
- 官方 C API 的 UDP 接收路径把 RCL 响应放在驱动输出偏移 +3 处；TCP 适配器显式用 3 个 0 填充该前缀。UDP 驱动本身没有显式写这 3 字节，因此“UDP 线上是否总带 3 字节前缀”**未验证**。本实现的解码点先按剥离前缀的形式解码，失败时再按原始数据报解码；两种形式都成功时，优先采用状态码落在 RCL 已知集合内的候选（剥离形式在并列时优先），使不带前缀的响应也能工作，且未知状态不会抢占可信响应。

### 4.3 分片重组与序号

官方 `LINE_LineReceive` 的重组逻辑：

1. 记录当前期望序号 `s = ReceiveSeq`。
2. 循环接收数据报：
   - 若数据报类型为 `0x06` 通知：复制到通知队列，重新开始接收，不参与当前消息重组。
   - 若类型不是 `0x01`：报错。
   - 读出 offset 2..3 的 `seq`。
   - 若 `seq == LastReceiveSeq` 且存在上一次发送缓冲：认为对端没有收到上一条消息，重新发送 `LastTransmitBuffer`。
   - 若 `seq != ReceiveSeq`：丢弃该数据报，继续等待。
   - 接受该分片后 `ReceiveSeq++`。
3. 读取 `flags`：
   - `flags == 0`：当前消息结束；
   - `flags != 0`：继续接收下一分片；
   - `flags == 2`：额外发送 16 字节 handshake `7`（未验证）。
4. 每个分片的 payload 追加到输出缓冲；累计长度超过 `LINE_MSIZE = 16384 + 256 = 16640` 时失败。
5. 一条完整消息收完后，`LastReceiveSeq` 设为该消息起始序号。

注意：UDP 分片没有独立的 ACK；重传依赖“收到重复序号时重发上一条消息”的机制。RCL 层的 `msgid` 匹配负责丢弃迟到的响应。

本实现的重组器在丢失场景下向前推进（官方驱动会永久卡在缺失序号上）：

- 收到与期望序号不符的分片（间隙）时，丢弃当前部分组装状态；该分片若正被中断消息仍期望的序号（迟到的丢失分片）则直接丢弃，否则视为新消息起点并跳转期望序号继续组装；
- 接收超时同样重置组装状态，使下一次调用从干净状态开始；
- 重组累计长度超过 `LINE_MSIZE`（16640）时不断开连接：丢弃当前部分组装
  （与接收超时相同的清理）并在本次调用的期限内继续等待，超时按
  `TimeoutError` 报告；会话保持可用，后续请求仍可完成；
- 因此一次丢失只损失当前调用（超时），会话在下一完整消息后必然恢复；
- 重组产物若无法解码为响应（被吸收的中断消息尾片），丢弃而不是断开连接。

### 4.4 超时与重传

- `TIMEOUT=` 默认 5 秒；官方 UDP 驱动把它作为 `PollTimeSec`，每次 `recvfrom` 等待该时间。超时后 API 返回 `T32_COM_RECEIVE_FAIL (-1)`。
- 连接阶段使用约 0.5 秒的短等待，最多 10 次；Sync 最多 20 次。
- 发送端不等待每个分片的 ACK；如果接收端发现重复序号，会重发上一条完整消息。该行为是官方 C API 的“消息级”重传，不是 TCP 式逐段重传。
- TCP 的 `TIMEOUT=` 被官方驱动忽略；TCP 接收使用无限等待（`TCP2_POLL_WAIT_INFINITE`），因此应用层必须自己设置总超时。
- 发送阶段超时是连接级失败：被截止时间打断的写入可能已把半个 TCP 帧（或部分 UDP 消息）留在线上，流已不可信。本实现此时关闭传输并回报“connection was reset”，客户端不应把该连接当作健康继续使用。

### 4.5 包长与缓冲上限

| 常量/配置 | 值 | 说明 |
|---|---:|---|
| `PACKLEN` 默认 | 1024 | UDP 每包最大数据长度；官方文档要求不大于 1024，并与 PowerView 设置一致 |
| `T32_PCKLEN_MAX` | 1472 | `t32.h` 中的包缓冲常量；官方未给出更多语义 |
| `PCKLEN_MAX` | `0x4000` | `hlinknet.c` 中本地 UDP 包缓冲上限 |
| `LINE_MSIZE` | `16384 + 256` = 16640 | 单条重组消息上限 |
| UDP 传输头 | 4 字节 | 不计入 RCL 长度 |
| `T32_PCKLEN_MAX` 通知缓冲 | 1472 | 通知包复制缓冲 |

### 4.6 请求 ID 匹配

UDP 的 RCL 层与 TCP 相同：

- 请求 `msgid` 每请求递增，u8 回绕。
- 响应 `msgid` 必须匹配当前请求；不匹配则丢弃。
- `status == 0xfe` 的 keepalive 不参与 `msgid` 匹配，继续等待。
- UDP 的传输层序号（u16）和 RCL 的 `msgid`（u8）是两套独立编号，不能混用。

### 4.7 十六进制向量

**UDP Connect Request**（官方 C API 行为；发送时补到 `PACKLEN`）：

```text
03 01 01 00 20 4e 50 c3 54 52 41 43 45 33 32 00
```

- `03`：connect request；
- `01`：协议版本；
- `01 00`：seq=1；
- `20 4e`：transmit port 20000；
- `50 c3`：receive port 50000（示例）；
- `54 52 41 43 45 33 32 00`：`"TRACE32\0"`；
- 其后补 0 到 1024 字节。

**UDP Transmit 分片**（官方 C API 行为；包含 5 字节内部前缀）：

```text
11 00 01 00 00 00 00 00 00 02 73 00 01
```

- `11`：`T32_API_TRANSMIT`；
- `00`：没有后续分片；
- `01 00`：seq=1；
- `00 00 00 00 00`：UDP 路径保留的 5 字节内部前缀；
- `02 73 00 01`：RCL PING 请求。

**UDP 接收方向**：官方 C API 用 `[status][msgid][payload]` 解析，但在驱动输出前有 3 字节适配前缀；该前缀在 UDP 线上的确切来源**未验证**，因此本文不给出“完整 UDP 响应数据报”的断言性向量。

### 4.8 未验证点

- UDP 响应是否在 RCL 前固定带 3 字节 0 前缀；官方源码只体现了接收偏移，没有显式填充。
- `0x23`/`0x53` 旧连接应答的完整语义。
- `flags == 2` 时发送 handshake `7` 的用途；官方源码注释认为 PowerView 不会发送。
- `T32_PCKLEN_MAX = 1472` 与 `PACKLEN` 默认 1024 的关系；官方文档没有把 1472 定义为可配置上限。
- UDP 分片重传是否对所有丢失场景都足够；官方只实现了“重复序号触发重发上一条消息”。本实现另加了发送侧的重组前向推进（§4.3）：丢失一个数据报只损失当前调用，会话在下一完整消息后恢复。

来源：
- `api_remote_c.pdf` p.18（`PACKLEN`、`TIMEOUT`、`HOSTPORT` 配置）
- `app_remote_control.pdf` p.7（默认 UDP、默认端口 20000、推荐新客户端用 TCP）
- `installation.pdf` p.51（`RCL=NETASSIST`、`PORT`、`PACKLEN`）
- `t32.h:305-313`（UDP 包类型常量）
- `t32.h:1154`（`LINE_MSIZE`）
- `hlinknet.c:79`（`PCKLEN_MAX 0x4000`）
- `hlinknet.c:143-148`（默认 `PACKLEN=1024`、`TIMEOUT=5`）
- `hlinknet.c:554-604`（UDP 发送分片、flags/seq、包长）
- `hlinknet.c:666-772`（UDP 接收、通知排队、序号校验、重组、重复序号重发）
- `hlinknet.c:824-884`（Sync 请求/应答/回送）
- `hlinknet.c:897-957`（Connect Request、Connect Ack、PacketSize 更新）
- `hlinknet.c:366-395`（Disconnect 包）
- `hremote.c:8505-8562`（RCL msgid/keepalive 过滤）

---

## 5. 对象编码

### 5.1 地址块（Address Block）

地址块用于内存对象、断点对象、符号对象等。官方 C API 的基本布局：

```text
+----------+------------------------+---------------------------+
| type:u16 | address:u32 或 u64     | 可选 tag-value 列表 ...   |
+----------+------------------------+---------------------------+
 offset 0    2                        6 或 10
```

- `type`：`T32_ADDRTYPE_A32 = 2`，`T32_ADDRTYPE_A64 = 3`（`T32_ADDRTYPE_NONE=0`、`COMMON=1`）。地址对象编码只接受 2 或 3。
- A32：`type=2`，后跟 4 字节地址，小端。
- A64：`type=3`，后跟 8 字节地址，小端。
- 所有 tag 都是 2 字节 ASCII，后跟固定长度或带长度字段的值；列表以 `"XX"`（`58 58`）结束。
- 所有 tag/value 保持 16 位对齐。

可选 tag：

| tag（字节） | u16 值 | 值布局 | 含义 |
|---|---:|---|---|
| `41 43` (`"AC"`) | `0x4341` | u16 length + 字符串 + 填充 | 访问类字符串，例如 `"D:"`；length **包含 NUL**，若为奇数则加 1 填充到偶数 |
| `57 49` (`"WI"`) | `0x4957` | u16 width | 访问宽度 |
| `43 4f` (`"CO"`) | `0x4F43` | u16 core | 核心 ID |
| `53 49` (`"SI"`) | `0x4953` | u32 space id | 地址空间 ID |
| `41 54` (`"AT"`) | 官方常量 `0x4A41` | u32 attributes | 地址属性；常量按小端写出得到 `41 4A`（`"AJ"`），与注释 `"AT"` 不一致，见 §7 第 14 项 |
| `4d 55` (`"MU"`) | `0x554D` | u16 sizeofmau | 最小可寻址单元 |
| `4d 49` (`"MI"`) | `0x494D` | 官方 C API 写 u16（低 16 位），占用 4 字节槽位 | machine ID；高 16 位未被官方写函数初始化，**实现时应按 0 处理并标记未验证** |
| `58 58` (`"XX"`) | `0x5858` | 无 | 结束标记 |

**A32 示例**：地址 `0x1000`，访问类 `"D:"`，无其他 tag：

```text
02 00                    # type = A32
00 10 00 00              # address = 0x00001000, LE
41 43 04 00              # "AC", length = 4（"D:" + NUL = 3，补 1 字节）
44 3a 00 00              # "D:" + NUL + 1 字节填充
58 58                    # "XX"
```

**A64 示例**：地址 `0x0000000020002000`，访问类 `"D:"`，machine ID 0：

```text
03 00                    # type = A64
00 20 00 20 00 00 00 00  # address, LE
41 43 04 00              # "AC" + length 4
44 3a 00 00              # "D:" + NUL + padding
4d 49 00 00              # "MI" + u16 0（4 字节槽位）
58 58                    # "XX"
```

说明：`"AC"` 的长度字段包含结尾 NUL；`strlen("D:")+1 = 3`，奇数补到 4。若访问类字符串长度本身为偶数，则长度字段为 `strlen+1` 再补到偶数，因此始终是偶数。

官方提取函数读完 AC 后会去掉访问类末尾的一个 `:`（`hremote.c:5063-5065`），因此线上 `"D"` 与 `"D:"` 两种写法都表示访问类 `D`。本服务器编码规范化后的访问类（不含冒号，如 `"D"` → 长度 2），解码时两种写法都接受并去掉末尾冒号。

### 5.2 寄存器值编码

寄存器对象请求由“寄存器参数块”和可选“值块”组成。

参数块：

```text
+----------+---------------------------+---------------------------+----------+----------+
| type:u16 | "ID" + u32 register id    | "NM" + u16 len + name ... | 可选 "CO"| "XX"     |
+----------+---------------------------+---------------------------+----------+----------+
```

- `type`：`T32_REGTYPE_R32=2`、`R64=3`、`R128=4`、`R256=5`、`R512=6`；`NONE=0`、`COMMON=1`。
- `44 49`：官方 C API 序列化出的寄存器 ID tag 字节（源码注释写作 `"ID"`，但按小端写出的实际字节为 `44 49`，即 ASCII `"DI"`；注释与字节不一致，未验证，见第 7 节）。
- `4e 4d`（`"NM"`）：u16 tag + u16 length + 名称；length 包含 NUL，并补齐到偶数。
- `"CO"`（`43 4f`）：可选 u16 core。真机结论（R.2023.02，Cortex-A53 双核，2026-12-11）：
  - 窗口寄存器读写（0x25/0x26）**尊重** `CO`——不带 ID 标签、`NM`+`CO` 的请求即可按核读写（`CO=1` 读 PC 返回 core1 的值）；若按官方 `streamRegisterParams` 全量带 `ID` 标签（无效 ID 哨兵 0xFFFFFFFF），反而返回垃圾值 0，故按名读**不要**携带 `ID` 标签。
  - `CO` 超出目标核数（如双核传 2）时所有宽度一致回 **FN2/status 91**（`T32_ERR_READREGOBJ_MAXCORE`/`WRITEREGOBJ_MAXCORE`）。
  - `CO` 对 **SPR 访问类表达式无效**：`d.l/d.q(spr:…)` 走 0x72/0x05 求值通道，始终跟随 PowerView 当前核焦点；跨核 SPR 访问须先 `CORE()` 查焦点、`CORE <n>.` 切换、事后恢复（`src/tools/register/focus.rs` 的 `switch_core_focus`/`restore_core_focus`）。
- `"XX"`（`58 58`）结束。

值块（仅写对象或读对象响应时）：

| 类型 | 宽度 | 线格式 |
|---|---:|---|
| `R32` | 32 bit | 1 个 u32 LE，4 字节 |
| `R64` | 64 bit | 1 个 u64 LE，8 字节 |
| `R128` | 128 bit | 2 个 u64 LE，共 16 字节 |
| `R256` | 256 bit | 4 个 u64 LE，共 32 字节 |
| `R512` | 512 bit | 8 个 u64 LE，共 64 字节 |

读响应中值通常以 tag `4c 41`（u16 常量 `0x414c`，按小端写出）出现；源码未给该 tag 起 ASCII 名，只注释为 value。老版本可能不发送 `"XX"` 结束标记，官方解析器对此做了兼容。

**R32 参数块示例**：ID=7，名称 `"PC"`：

```text
02 00                    # type = R32
44 49 07 00 00 00        # 寄存器 ID tag（源码注释称 "ID"）+ u32 7
4e 4d 04 00              # "NM" + length 4（"PC"+NUL=3，补 1）
50 43 00 00              # "PC" + NUL + padding
58 58                    # "XX"
```

**R64 值示例**：值 `0x1122334455667788`：

```text
88 77 66 55 44 33 22 11
```

**R128 值示例**：两个 u64，低 64 位在前：

```text
88 77 66 55 44 33 22 11   # 第 0 个 u64
00 00 00 00 00 00 00 00   # 第 1 个 u64
```

### 5.3 断点对象

官方 `T32_WriteBreakpointObj` 的请求：

```text
[msgsize:u8][74][45][msgid][set:u8][00]
  breakpoint block ...
```

断点块：

```text
68 68 <length:u16>       # "hh"：整块长度（含结尾 "XX"，相对块起始）
41 44 <address block>    # "AD"：断点地址
53 5a <size:u64>         # "SZ"：范围大小
54 59 <types:u32>        # "TY"：断点类型
49 4d <impl:u32>         # "IM"：实现方式
43 41 <action:u32>       # "CA"：动作
45 4e <enable:u16>       # "EN"：1=enable，0=disable
[43 4f <core:u32>]       # 可选 "CO"
58 58                    # "XX"
```

类型/实现常量（`t32.h`）：

| 常量 | 值 | 含义 |
|---|---:|---|
| `T32_BP_TYPE_PROGRAM` | `0x01` | 程序/执行断点 |
| `T32_BP_TYPE_READ` | `0x02` | 读访问断点 |
| `T32_BP_TYPE_WRITE` | `0x04` | 写访问断点 |
| `T32_BP_TYPE_RW` | `0x06` | 读写访问断点 |
| `T32_BP_IMPL_AUTO` | `0x00` | 自动 |
| `T32_BP_IMPL_SOFT` | `0x01` | 软件断点 |
| `T32_BP_IMPL_ONCHIP` | `0x02` | 片上断点 |
| `T32_BP_IMPL_HARD` | `0x04` | 硬件断点 |
| `T32_BP_IMPL_MARK` | `0x08` | 标记 |

**断点对象示例**：A32 地址 `0x1000`，size=4，type=PROGRAM，impl=SOFT，action=STOP，enabled：

```text
34 74 45 07 01 00        # msgsize=0x34(52), cmd=0x74, sub=0x45, id=7, set=1
68 68 2e 00              # "hh"：整块长度 0x2e（46，含结尾 "XX"）
41 44                    # "AD"
02 00 00 10 00 00        # A32 地址 0x1000
53 5a                    # "SZ"
04 00 00 00 00 00 00 00  # size = 4
54 59                    # "TY"
01 00 00 00              # type = PROGRAM
49 4d                    # "IM"
01 00 00 00              # impl = SOFT
43 41                    # "CA"
01 00 00 00              # action = STOP
45 4e                    # "EN"
01 00                    # enable = 1
58 58                    # "XX"
```

- 总消息 52 字节；首字节 `0x34` 是官方 C API 写入的整条消息长度，不是 2.1 的 `2+payload`。这再次说明对象子命令有独立长度约定。
- `"hh"` 的值是**整块长度**（从块起始、含结尾 `"XX"` 标记），与官方 `streamBreakpointParams`
  写完 `XX` 后计算的 `index - startindex` 一致（上例 46 = 52 − 6 前缀）；解析器可用它跳过
  未知 tag 直接定位 `"XX"`。
- **真机验证待办**：与真实 TRACE32（R.2023.02）联调 `set_breakpoint` 时，核对
  `T32_WriteBreakpointObj` 对 `"hh"` 字段的接受范围（本文档按官方 C 源码语义描述；官方
  Remote API 文档的示例未给出该字段的对照值）。

### 5.4 符号查询/响应

**按名字查询（`T32_QuerySymbolObj`，子命令 `0x68`）**：

```text
[02][74][68][msgid][msgsize:u16][symbol block...]
```

- 首字节官方固定写 `2`；
- offset 4..5 写 `msgsize`，即从消息 offset 0 起的整条消息字节数；
- 符号块从 offset 6 开始。

符号块 tag：

| tag | 含义 | 布局 |
|---|---|---|
| `41 44` (`"AD"`) | 地址 | 后跟地址块 |
| `4e 4d` (`"NM"`) | 符号名 | u16 length + 字符串；length 包含 NUL，补齐偶数 |
| `4e 45` (`"NE"`) | 名称扩展 | u16 length + 字符串 |
| `53 5a` (`"SZ"`) | 符号大小 | u64 |
| `50 52` (`"PR"`) | 路径替换 | u16 length + 字符串（旧版 `"PT"` 保留） |
| `58 58` (`"XX"`) | 结束 | 无 |

**查询 "main" 的请求示例**：

```text
02 74 68 2a 12 00        # [0]=2, cmd=74, sub=68, id=2a, msgsize=0x12(18)
4e 4d 06 00              # "NM", length 6（"main"+NUL=5，补 1）
6d 61 69 6e 00 00        # "main" + NUL + padding
58 58                    # "XX"
```

- 这里总消息 18 字节，但首字节是 `2`，不是 18；这就是对象子命令的特殊性。
- 响应 payload 的 tag 顺序通常为 `"AD"`、`"NM"`、`"SZ"`、可选 `"NE"`/`"PR"`、`"XX"`；老版本可能省略 `"XX"`。
- 响应示例（schematic，非完整消息）：

```text
41 44 02 00 00 10 00 00          # "AD" + A32 地址 0x1000
4e 4d 06 00 6d 61 69 6e 00 00    # "NM" + length 6 + "main\0\0"
53 5a 04 00 00 00 00 00 00 00    # "SZ" + u64 4
58 58                            # "XX"
```

**按地址取符号名（`0x67`）**：请求固定 8 字节 payload：`address:u32`、`StringLength:u32`；响应 payload 从 offset 0 起是 NUL 结尾的符号名。

### 5.5 变量读写

**读数值（`0x65`）**：

```text
[len][74][65][msgid][variable name NUL]
```

- `len = strlen(name) + 3`（cmd + sub + name + NUL）。
- 响应 payload offset 0..3：低 32 位；offset 4..7：高 32 位。
- 官方 C API 把 `FN1` 映射为 `0x1080`（分配失败），`FN2` 映射为 `0x1081`（符号访问失败）。

示例：读变量 `"counter"`（7 字符，`len=0x0a`）：

```text
0a 74 65 2a 63 6f 75 6e 74 65 72 00
```

**读字符串（`0x66`）**：

```text
[len][74][66][msgid][variable name NUL]
```

响应 payload 从 offset 0 起是 NUL 结尾字符串；`len` 规则同上。

**写数值（`0x69`）**：

```text
[len][74][69][msgid][lower:u32][upper:u32][variable name NUL]
```

- `len = strlen(name) + 3 + 8`，即 `strlen(name)+11`。
- 变量名在 8 字节数值之后。
- 官方 C API 对 `FN1`/`FN2` 的映射与读数值相同。

示例：写 `"counter"`，lower=2，upper=1（`len=0x12`）：

```text
12 74 69 2a 02 00 00 00 01 00 00 00 63 6f 75 6e 74 65 72 00
```

### 5.6 PRACTICE 宏

官方 C API 没有 `T32_GetPracticeMacro` / `T32_SetPracticeMacro` 一类专用函数。可用的 RCL 路径是：

- `RAPI_CMD_EXECUTE_PRACTICE (0x72)` 的 `0x02` 子命令：发送 PRACTICE 文本命令；
- 或 `0x04`：执行命令并返回错误文本；
- 或 `0x05/0x06/0x07`：执行表达式并返回结果。

**PRACTICE 文本命令 "GO" 的请求示例**：

```text
05 72 02 2a 47 4f 00 00
```

- `05` = cmd + sub + `"GO\0"` 的长度（2 + 3 = 5）；
- `47 4f 00` = `"GO\0"`；
- 最后 1 字节是 RCL 层偶数填充，不计入 `len`。

宏的命名、存取和作用域属于 PRACTICE 命令语义，不是 RCL 文档定义的线格式。若本服务器要实现 `get_practice_macro` / `set_practice_macro`，应把它们建模为 PRACTICE 文本命令，并按真实 TRACE32 行为验证；不能从官方 C API 推导出专用宏 TLV。

### 5.7 EXP TLV（`EM`、`EC`、`PL`）

官方材料中可确认的只有：

- `hremote.c:119` 定义 `RAPI_DSCMD_EXP = 0xFE`；
- 官方 C API 没有构造或解析 `RAPI_DSCMD_EXP` 的函数；
- `api_remote_c.pdf` 全文没有出现 `EM`/`EC`/`PL` 的 TLV 定义；
- 在允许使用的官方 C API 源文件中检索不到这三个标签的字节常量或长度规则。

因此，**本规范不能给出 `EM`/`EC`/`PL` 的可靠字节布局或十六进制示例**。把这三个名字按“标签 + 长度 + 值”猜测出来会违反 clean-room 原则。若后续必须支持 EXP，需要取得 Lauterbach 单独的官方 EXP 规范；在此之前，应把 `0xFE` 视为保留/不支持。

来源：
- `t32.h:475-503`（地址类型、地址属性、MAU 常量）
- `t32.h:575-595`（寄存器类型）
- `t32.h:731-788`（断点对象字段、类型/实现/动作常量）
- `t32.h:315-324`（旧断点配置位）
- `hremote.c:4962-5035`（地址块序列化：type、A32/A64、AC/WI/CO/SI/AT/MU/MI/XX）
- `hremote.c:5037-5111`（地址块解析）
- `hremote.c:5482-5612`（寄存器参数/值序列化与解析）
- `hremote.c:5880-5957`（符号查询块序列化）
- `hremote.c:5960-6065`（符号响应解析）
- `hremote.c:6116-6171`（断点块序列化）
- `hremote.c:6174-6233`（断点块解析）
- `hremote.c:2609-2749`（变量读写）
- `hremote.c:2502-2545`（按名取符号）
- `hremote.c:2799-2830`（按地址取符号）
- `hremote.c:1960-1990`（PRACTICE 文本命令）
- `api_remote_c.pdf` p.78（`T32_WriteBreakpointObj`）、p.87（`T32_GetSymbol`）、p.90（`T32_QuerySymbolObj`）、p.95-97（变量函数）

---

## 6. 状态码与错误码

### 6.1 响应 status 的含义

RCL 响应的首字节是 `status`：

- `0`：成功。
- `1..255`：错误码；通常对应 `T32_ERR_*` 常量。
- `0xfe`：keepalive，不是错误；继续等待真正的响应。
- `90..93`：`FN1..FN4`，命令特定错误，由具体子命令解释。

### 6.2 官方错误码表（`t32.h`）

以下名称和含义直接来自 `t32.h` 注释。

| 码 | 宏名 | 官方含义 |
|---:|---|---|
| 1 | `T32_ERR_STD_GENERIC` | generic error (do not check for this error code) |
| 2 | `T32_ERR_STD_RUNNING` | target running |
| 3 | `T32_ERR_STD_NOTRUNNING` | target not running |
| 4 | `T32_ERR_STD_RESET` | target is in reset |
| 6 | `T32_ERR_STD_ACCESSTIMEOUT` | access timeout, target running |
| 10 | `T32_ERR_STD_INVALID` | not implemented |
| 14 | `T32_ERR_STD_REGUNDEF` | registerset undefined |
| 15 | `T32_ERR_STD_VERIFY` | verify error |
| 16 | `T32_ERR_STD_BUSERROR` | bus error |
| 22 | `T32_ERR_STD_NOMEM` | no memory mapped |
| 48 | `T32_ERR_STD_RESETDETECTED` | target reset detected |
| 49 | `T32_ERR_STD_FDXBUFFER` | FDX buffer error |
| 57 | `T32_ERR_STD_RTCKTIMEOUT` | no RTCK detected |
| 60 | `T32_ERR_STD_INVALIDLICENSE` | no valid license detected |
| 64 | `T32_ERR_STD_CORENOTACTIVE` | core has no clock/power/reset in SMP |
| 67 | `T32_ERR_STD_USERSIGNAL` | user signal |
| 83 | `T32_ERR_STD_NORAPI` | tried to connect to emu |
| 113 | `T32_ERR_STD_FAILED` | 官方未注释 |
| 123 | `T32_ERR_STD_LOCKED` | access locked |
| 128 | `T32_ERR_STD_POWERFAIL` | power fail |
| 140 | `T32_ERR_STD_DEBUGPORTFAIL` | debug port fail |
| 144 | `T32_ERR_STD_DEBUGPORTTIMEOUT` | debug port timeout |
| 147 | `T32_ERR_STD_NODEVICE` | no debug device |
| 161 | `T32_ERR_STD_RESETFAIL` | target reset fail |
| 162 | `T32_ERR_STD_EMUTIMEOUT` | emulator communication timeout |
| 164 | `T32_ERR_STD_NORTCK` | no RTCK on emulator |
| 254 | `T32_ERR_STD_ATTACH` | `T32_Attach()` is missing |
| 255 | `T32_ERR_STD_FATAL` | 官方未注释 |

客户端侧错误码（不是目标错误码）：

| 码 | 宏名 | 含义 |
|---:|---|---|
| 0 | `T32_OK` | 成功 |
| -1 | `T32_ERR_COM_RECEIVE_FAIL` | receiving API response failed |
| -2 | `T32_ERR_COM_TRANSMIT_FAIL` | sending API message failed |
| -3 | `T32_ERR_COM_PARA_FAIL` | function parameter error |
| -4 | `T32_ERR_COM_SEQ_FAIL` | message sequence failed |
| -5 | `T32_ERR_NOTIFY_MAX_EVENT` | max. notify events exceeded |
| -6 | `T32_ERR_MALLOC_FAIL` | `malloc()` failed |

### 6.3 `FN1..FN4 = 90..93`

官方 C API 定义：

| 码 | 宏名 | 含义 |
|---:|---|---|
| 90 | `T32_ERR_FN1` | function specific error 1 |
| 91 | `T32_ERR_FN2` | function specific error 2 |
| 92 | `T32_ERR_FN3` | function specific error 3 |
| 93 | `T32_ERR_FN4` | function specific error 4 |

具体映射由子命令决定。例如：

| 子命令 | FN1 | FN2 | FN3 | FN4 |
|---|---|---|---|---|
| `VARIABLE_READVALUE (0x65)` | `0x1080` 分配失败 | `0x1081` 符号访问失败 | — | — |
| `VARIABLE_WRITEVALUE (0x69)` | `0x1080` | `0x1081` | — | — |
| `REGISTER_OBJ_READ (0x25)` | `0x1030` 参数错误 | `0x1031` 超过最大 core 数 | `0x1032` 寄存器未找到 | — |
| `REGISTER_OBJ_WRITE (0x26)` | `0x1040` 参数错误 | `0x1041` 超过最大 core 数 | `0x1042` 寄存器未找到 | `0x1043` 写寄存器失败 |
| `BREAKPOINT_OBJ_WRITE (0x45)` | `0x1050` 设置断点失败 | `0x10a1` 写断点失败 | `0x10a2` 地址错误 | `0x10a3` 动作错误 |
| `MEMORY_OBJ_READ (0x35)` | `0x1060` 参数错误 | — | — | — |
| `EXECUTE_PRACTICE/0x04` | `0x10c0` 命令失败 | — | — | — |
| `EXECUTE_PRACTICE/0x05..07` | `0x10c1` 函数失败 | — | — | — |

实现时不要把 `90..93` 直接暴露为最终错误；应按 `cmd/sub` 映射为稳定的功能错误（若有官方映射），否则保留原码并附上子命令上下文。

### 6.4 目标状态（`T32_GetState`）

官方文档对 `T32_GetState` 的 `pstate` 定义：

| 值 | 含义 |
|---:|---|
| 0 | Debug system is down |
| 1 | 仅 Intel x86/x64 调试器：target is in bootstall（官方示例中打印为 “halted”） |
| 2 | Target execution is stopped (Break) |
| 3 | Target execution is running (Go) |

注意：官方 C API 源码注释把它简写为 “0 System down / 1 System halted / 2 Emulation stopped / 3 Emulation running”，与 PDF 的措辞略有差异；以 PDF 的逐值定义为准。不要把状态 3 解释为“background running”之类的自定义含义。

来源：
- `t32.h:83-119`（标准错误码、客户端错误码）
- `t32.h:121-149`（功能错误码）
- `hremote.c:123-127`（`T32_ERR_FN1..FN4`）
- `hremote.c:2638-2647`（读变量 FN 映射）
- `hremote.c:2683-2693`（写变量 FN 映射）
- `hremote.c:5646-5658`（寄存器对象读 FN 映射）
- `hremote.c:5705-5716`（寄存器对象写 FN 映射）
- `hremote.c:6356-6373`（断点对象写 FN 映射）
- `hremote.c:5263-5266`（内存对象读 FN1 映射）
- `hremote.c:2089-2096`（`T32_ExecuteCommand` FN1 映射）
- `hremote.c:2152-2173`（执行函数 FN 映射）
- `api_remote_c.pdf` p.18（错误码说明）、p.50（`T32_GetState` 状态值）

---

## 7. 开放问题 / 未验证项

以下内容没有被允许使用的官方材料完全确认，实现时应单独联调，不能从本文推断：

1. **长请求的统一性**：官方 C API 的 `0x00` 长格式并不总是带 offset 4..5 的 `L16`。`T32_WriteMemoryEx` 等子命令没有通用 `L16`；对象子命令又使用自己的长度/偏移。若实现只按“`00` + 固定 u16”解析，会在这些子命令上失败。
2. **对象子命令的 byte0 语义**：`T32_QuerySymbolObj` 把 byte0 固定为 `2`，`T32_WriteBreakpointObj` 把 byte0 写成整条消息长度；两者与简单命令的 `len8` 都不一致。官方没有给出统一的“对象消息头”规范。对象操作的实现应针对每个子命令做真实环境验证。
3. **UDP 的 5 字节发送前缀 / 3 字节接收前缀**：官方 C API 的 UDP 发送路径保留 5 字节内部前缀，TCP 路径去掉；接收路径又把 RCL 响应放在 +3 偏移。UDP 线上究竟如何对齐这 5/3 字节，官方源码和 PDF 没有完整说明。**未验证**。
4. **UDP `flags == 2` 与 handshake `7`**：官方源码注释认为 PowerView 不会发送 `flags == 2`，该分支的用途未验证。
5. **UDP `0x23`/`0x53` 应答**：旧调试单元/连接拒绝路径，现代 TRACE32 的语义未验证。
6. **`PACKLEN`、`T32_PCKLEN_MAX`、`PCKLEN_MAX` 的关系**：官方文档只明确 `PACKLEN` 默认 1024 且应不大于 1024；1472 和 0x4000 是源码常量，用途/上限关系未在文档中说明。
7. **TCB 对齐填充内容**：官方发送路径不显式清零填充字节；接收端必须忽略。不要依赖填充为 0。
8. **machine ID（`"MI"`）宽度**：官方序列化只写 u16 到 4 字节槽位，解析却按 4 字节读取；高 16 位的行为未验证。
9. **`EXP` 的 `EM`/`EC`/`PL` TLV**：官方 C API 只定义 `RAPI_DSCMD_EXP = 0xFE`，没有布局；官方 PDF 中未检索到这三个标签。本文不给出猜测性布局。需要单独的官方 EXP 规范。
10. **PRACTICE 宏的专用语义**：官方 C API 没有宏专用命令；只能走 PRACTICE 文本命令。宏的命名、生命周期和转义规则需要在真实 TRACE32 中验证。
11. **寄存器对象的 tag 字节与源码注释不一致**：寄存器 ID 常量 `0x4944` 按小端写出为 `44 49`（ASCII `"DI"`），源码注释却写作 `"ID"`；value tag 常量 `0x414c` 写出为 `4c 41`（ASCII `"LA"`），源码只注释为 value。官方 PDF 未定义这些 tag，究竟以字节还是注释为准**未验证**。
12. **TCP 版本兼容细节**：官方只检查 major 相等、server minor >= client minor、接口类型为 1；对更高 minor 的新增字段没有说明。实现应容忍 server info payload 大于 12 字节，并忽略未知尾部。
13. **通知帧格式**：TCP 的 `0x0012` 和 UDP 的 `0x06` 通知体只确认了“第二个字节是通知类型”；完整布局未在允许材料中展开，本项目若不实现通知可忽略。
14. **`AT`（attributes）tag 的字节**：官方 `streamAddressParams` 使用常量 `0x4A41` 并注释为 `"AT"`，但按小端写出是 `41 4A`（ASCII `"AJ"`），不是 `"AT"` 注释对应的 `0x5441`。官方源码内部不一致，线上实际字节**未验证**。解码器应同时接受 `41 54` 与 `41 4A`（均按 u32 跳过）；编码本服务器不生成该 tag。

来源：
- `api_remote_c.pdf` p.18（配置项）
- `hremote.c:1960-1990`、`hremote.c:1086-1146`、`hremote.c:6073-6096`、`hremote.c:6329-6350`（长格式与对象子命令差异）
- `hlinknet.c:554-604`、`hlinknet.c:666-772`（UDP 前缀/分片/重复序号）
- `t32nettcp.c:282-302`（TCP 去掉 5 字节前缀）
- `hremote.c:8505-8562`（3 字节接收前缀）
- `hremote.c:119`（`RAPI_DSCMD_EXP = 0xFE`）
- `t32nettcp.c:183-259`（TCP 版本校验）
