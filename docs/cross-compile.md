# 交叉编译：自包含 Windows / Linux 二进制（zig 工具链）

> 本配方源自外部开发机实战验证的 `.cargo/config.toml`（该文件为机器级
> 本地配置，**不提交仓库**；本文件是其可复现的文档化版本）。目标：产出
> 除操作系统自身外不依赖任何外部 DLL/so 的单文件 release 二进制，拷贝即用。

## 目标产物

- **Linux 产物**（`x86_64-unknown-linux-musl`）：musl 静态链接，无
  glibc/so 依赖，单文件拷贝即可在任意 x86_64 Linux 上运行。
- **Windows 产物**（`x86_64-pc-windows-gnu`）：`crt-static`，仅依赖
  Windows 系统组件（KERNEL32/ntdll/ws2_32/api-ms-win-\*），不携带
  libgcc_s_seh-1.dll / libwinpthread-1.dll / vcruntime140.dll。

## 前置（一次性）

1. **zig 官方自包含 tarball**（推荐）——`brew` 版 zig 依赖 llvm@22，
   下载易失败：

   ```bash
   curl -L -o /tmp/zig.tar.xz \
     https://ziglang.org/download/0.17.1/zig-aarch64-macos-0.17.1.tar.xz
   tar -xJf /tmp/zig.tar.xz -C ~/tools && mv ~/tools/zig-aarch64-macos-0.17.1 ~/tools/zig-0.17.1
   export PATH="$HOME/tools/zig-0.17.1:$PATH"     # 或 Linux x86_64 换对应 tarball
   ```

2. **rustup 目标**：

   ```bash
   rustup target add x86_64-unknown-linux-musl x86_64-pc-windows-gnu
   ```

3. **mingw-w64**（仅 Windows 产物）：zig 0.15+ 不再随附 mingw 运行库
   import lib，需本机安装：

   ```bash
   brew install mingw-w64
   ```

4. **wrapper 脚本**（见下节）放入 `PATH`，并建立 dlltool 符号链接：
   `cc-rs` 硬编码调用 `x86_64-w64-mingw32-dlltool` 且无视 `DLLTOOL`
   环境变量，只能以同名文件出现在 PATH 上；`zigdlltool` 服务于
   getrandom 等 crate 生成 import lib 的场合。

## Wrapper 脚本

**必须写成可执行脚本而不是 `zig cc ...` 直接传参**：rustc 的
`-C linker=` 不做参数拆词，也不能经 cargo 的 `target.<triple>.linker`
键携带参数（该键只接受字符串）。`zig 0.17` 的 target query 拒绝带
vendor 的 triple，而 `cc-rs` 对 clang 编译器会附加
`--target=x86_64-unknown-linux-musl`——wrapper 过滤该参数并传入无
vendor 形式。wrapper 同时充当 C 编译器与最终链接器。

`~/tools/zig-0.17.1/bin/muslcc`:

```sh
#!/bin/sh
out=""; for a in "$@"; do case "$a" in --target=*) continue;; *) out="$out $a";; esac; done
exec zig cc -target x86_64-linux-musl $out
```

`~/tools/zig-0.17.1/bin/wincc`:

```sh
#!/bin/sh
# -L 指向 mingw-w64 的 API import lib 目录（brew 布局随版本变动：本机
# Apple Silicon 上为 .../toolchain-x86_64/x86_64-w64-mingw32/lib，按本机
# 调整）；zig 对已知系统 DLL 名只按 <name>.dll 查找，import lib 名是
# lib<name>.a，故把 -lmsvcrt/-lsynchronization/-lpthread 改写为
# -l:lib<name>.a 显式形式（pthread 映射到 winpthread 实际实现，
# capstone-sys 链接时即回 "unable to find ... libpthread.a"）
out=""; for a in "$@"; do
  case "$a" in
    --target=*) continue;;
    -lmsvcrt) out="$out -l:libmsvcrt.a";;
    -lsynchronization) out="$out -l:libsynchronization.a";;
    -lpthread) out="$out -l:libwinpthread.a";;
    *) out="$out $a";;
  esac
done
exec zig cc -target x86_64-windows-gnu -L/opt/homebrew/opt/mingw-w64/toolchain-x86_64/x86_64-w64-mingw32/lib $out
```

`~/tools/zig-0.17.1/bin/zigdlltool`（Windows 构建必需）:

```sh
#!/bin/sh
exec zig dlltool "$@"
```

```bash
ln -sf zigdlltool ~/tools/zig-0.17.1/bin/x86_64-w64-mingw32-dlltool
# （cc-rs 硬编码调用 x86_64-w64-mingw32-dlltool 且无视 DLLTOOL 环境
#   变量，只能以同名文件出现在 PATH 上；zigdlltool 服务于 getrandom
#   等 crate 生成 import lib 的场合）
```

> 注：`/opt/homebrew/opt/mingw-w64/toolchain-x86_64/x86_64-w64-mingw32/lib`
> 为 macOS Apple Silicon 上 Homebrew mingw-w64 的 import lib 目录示例
> （API import lib：libmsvcrt.a / libsynchronization.a / libwinpthread.a
> 等，共约 900+ 个 `.a`），目录布局随 Homebrew 与 mingw-w64 版本变动，
> 按本机实际位置调整；用
> `ls <mingw>/x86_64-w64-mingw32/lib | grep -E "msvcrt|synchronization"` 核对。

## 本机配置（.cargo/config.toml，不提交仓库）

```toml
[target.x86_64-unknown-linux-musl]
rustflags = [
  "-C", "target-feature=+crt-static",
  # rustc 的 musl self-contained 组件 (rcrt1.o 等) 与 zig 注入的 crt1.o
  # 重复定义 _start —— 全部关闭 self-contained（稳定选项），crt/libc/
  # unwind 均由 zig 作为完整 musl 工具链提供。
  "-C", "link-self-contained=no",
  "-C", "linker=muslcc",
]

[target.x86_64-pc-windows-gnu]
rustflags = [
  "-C", "target-feature=+crt-static",
  "-C", "linker=wincc",
]
```

## 构建

Linux 产物（musl 静态链接，无 glibc/so 依赖）：

```bash
export PATH="$HOME/tools/zig-0.17.1/bin:$HOME/tools/zig-0.17.1:$PATH"
CC_x86_64_unknown_linux_musl=muslcc AR_x86_64_unknown_linux_musl="zig ar" \
  cargo build --release --target x86_64-unknown-linux-musl
# 产物: target/x86_64-unknown-linux-musl/release/lauterbach-trace32-mcp
```

Windows 产物（crt-static，仅依赖 Windows 系统组件）：

```bash
export PATH="$HOME/tools/zig-0.17.1/bin:$HOME/tools/zig-0.17.1:$PATH"
CC_x86_64_pc_windows_gnu=wincc AR_x86_64_pc_windows_gnu="zig ar" \
  cargo build --release --target x86_64-pc-windows-gnu
# 产物: target/x86_64-pc-windows-gnu/release/lauterbach-trace32-mcp.exe
```

## 产物验证

Linux：

```bash
file <二进制>          # 应显示 "statically linked"
readelf -d <二进制>     # NEEDED 段为空
```

Windows：

```bash
objdump -p <exe>        # DLL Name 应只有 KERNEL32/ntdll/ws2_32/
                        # api-ms-win-*（Windows 系统组件）
```

## 机制说明（为什么这样设计）

- **wrapper 过滤 `--target`**：`zig 0.17` 的 target query 拒绝带 vendor
  的 triple（`cc-rs` 对 clang 编译器会附加
  `--target=x86_64-unknown-linux-musl`），wrapper 丢弃该参数并传入无
  vendor 形式（`-target x86_64-linux-musl`）。
- **`-C linker=` 不做参数拆词**：rustc 不能接受 `"zig cc ..."` 形式的
  linker，cargo 的 `target.<triple>.linker` 键也只接受裸字符串——因此
  linker 必须指向 wrapper 脚本。
- **`link-self-contained=no`**：rustc 的 musl self-contained 组件
  （rcrt1.o 等）与 zig 注入的 crt1.o 会重复定义 `_start`；全部关闭后
  crt/libc/unwind 均由 zig 作为完整 musl 工具链提供。
- **`crt-static`**：musl 目标默认即静态，此处显式声明以固定行为；
  windows-gnu 目标静态链接 libgcc/libwinpthread，产物不再依赖
  libgcc_s_seh-1.dll / libwinpthread-1.dll。
- **`-l:lib<name>.a` 显式 import lib**：zig 对已知系统 DLL 名只按
  `<name>.dll` 查找，import lib 名是 `lib<name>.a`；故 wincc 把
  `-lmsvcrt` / `-lsynchronization` 改写为显式形式，
  `-lpthread` 映射到 `libwinpthread.a`（capstone-sys 的真实链接需求）。
- **`x86_64-w64-mingw32-dlltool` 同名符号链接**：cc-rs 硬编码该命令名
  且无视 `DLLTOOL` 环境变量，只能以同名文件出现在 PATH 上。