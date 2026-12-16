# 发布流程（CHANGELOG、平台命名资产与 tag 驱动工作流）

> 本文件是发布操作的流程依据：版本规则、资产命名、五步发布流程、打包脚本
> 用法、工作流失败时的手工回退与 CI 工作流说明。版本号的唯一来源是
> `Cargo.toml` 的 `[package] version`；`CHANGELOG.md` 遵循 Keep a Changelog
> 1.1.0。真实 tag 推送与 GitHub Release 创建是**用户门控**操作，执行者不得
> 自行执行。

## 1. 版本与变更日志

- **格式**：[Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/)。标题
  用英文（`# Changelog`、`## [Unreleased]`、`### Added`/`### Changed`/
  `### Fixed`），条目用中文。
- **`[Unreleased]` 常驻**，并保留空的 `### Added`/`### Changed`/`### Fixed`
  小节作为模板。
- **行为变更的提交必须同步更新 `CHANGELOG.md` 的 `[Unreleased]`**：新增能力写入
  Added，行为调整写入 Changed，缺陷修复写入 Fixed。
- **发布时整理版本节**：把 `[Unreleased]` 下的条目移入新的
  `## [<version>] - <YYYY-MM-DD>` 节，并按 Keep a Changelog 语义归类；发布后
  `[Unreleased]` 恢复为空模板。
- **版本号唯一来源**：`Cargo.toml` 的 `[package] version`，不要在别处重复维护。
  发布时同步更新该值。
- **tag 命名**：tag 必须是 `v<version>`（带前导 `v`）；资产名中的 `<version>`
  不带前导 `v`。`scripts/package_release.py --check-version <tag>` 会校验两者
  一致，不一致时在上传前失败。

## 2. 资产命名（冻结）

`<version>` 不含前导 `v`：

| target triple | runner | 资产名 | 归档内二进制 |
|---|---|---|---|
| `aarch64-apple-darwin` | `macos-15` | `lauterbach-trace32-mcp-v<version>-aarch64-apple-darwin.tar.gz` | `lauterbach-trace32-mcp` |
| `x86_64-unknown-linux-musl` | `ubuntu-latest` | `lauterbach-trace32-mcp-v<version>-x86_64-unknown-linux-musl.tar.gz` | `lauterbach-trace32-mcp` |
| `x86_64-pc-windows-gnu` | `ubuntu-latest` | `lauterbach-trace32-mcp-v<version>-x86_64-pc-windows-gnu.zip` | `lauterbach-trace32-mcp.exe` |

- **归档成员冻结**：归档根目录（无顶层目录）恰好含二进制、`LICENSE`、
  `NOTICE`、`README.md`、`CHANGELOG.md` 五个成员。
- **校验和格式冻结**：`<asset>.sha256` 内容为 `<sha256-hex>  <asset-filename>\n`
  （两个空格、单个结尾换行）。

打包脚本强制这些约束：`--binary` 的 basename 必须等于该 target 期望的二进制名
（Windows 为 `lauterbach-trace32-mcp.exe`），防止打错产物；任何校验失败都在
创建归档之前退出。

## 3. 发布流程（五步）

1. **改版本并整理 CHANGELOG**：更新 `Cargo.toml` 的 `[package] version`；把
   `[Unreleased]` 条目整理进 `## [<version>] - <YYYY-MM-DD>` 节；确认
   `[Unreleased]` 恢复为空模板。
2. **本地门禁全绿**：`cargo test`、`cargo clippy --all-targets -- -D warnings`、
   `cargo fmt --check`、`python3 scripts/package_release.py --self-test`、
   `python3 scripts/check_licenses.py` 全部通过；另用
   `python3 scripts/package_release.py --check-version v<version>` 确认 tag 与
   `Cargo.toml` 一致。
3. **打 tag 并推送**（**必须事先获得用户明确同意**）：

   ```bash
   git tag v<version>
   git push origin v<version>
   ```

   推送 tag 会触发公开的 release 工作流并创建 GitHub Release；未经用户同意
   不得执行。

   > **注意（已存在的 `v0.1.0` tag）：** 仓库中已有一个指向旧提交
   > `87efdb7` 的 `v0.1.0` tag，该提交早于 `release.yml`、`CHANGELOG.md` 与
   > `package_release.py`，因此它推送时不会触发任何工作流，`git tag v0.1.0`
   > 也会因 tag 已存在而失败。发布 0.1.0 前必须经用户明确同意移动该 tag
   > （`git tag -f v0.1.0` + `git push --force origin v0.1.0`，遵循 CLAUDE.md
   > 的历史改写规则），或直接提升版本号发布新的 tag。
4. **工作流校验 tag 并构建**：`release.yml` 只由 `v*` tag 触发；publish job 在
   上传前运行 `--check-version "$GITHUB_REF_NAME"`，三个平台的 build job 并行
   产出归档与 `.sha256`（见第 6 节）。
5. **创建 release**：publish job 用
   `python3 scripts/package_release.py --version <version> --notes` 渲染的版本节
   作为 notes，执行
   `gh release create "$GITHUB_REF_NAME" --title "$GITHUB_REF_NAME" --notes-file release-notes.md dist/*`，
   上传全部归档与校验和文件。

## 4. 打包脚本用法

`scripts/package_release.py` 仅使用 Python 标准库，不联网、不读取环境 secret。
四种模式：

```bash
# 1) 打包一个 target：产出归档与同名 .sha256（--out 默认 dist）
#    这里使用 Apple Silicon 上的原生构建路径；显式 --target 构建的产物在
#    target/<triple>/release/ 下（见第 5 节）。
python3 scripts/package_release.py --version 0.1.0 \
  --target aarch64-apple-darwin \
  --binary target/aarch64-apple-darwin/release/lauterbach-trace32-mcp --out dist

# 2) 打印 CHANGELOG 中该版本的版本节（不含 `## [<version>]` 标题行；供 release notes 用）
python3 scripts/package_release.py --version 0.1.0 --notes

# 3) 校验 tag 与 Cargo.toml 版本一致（tag 必须为 v<version>）
python3 scripts/package_release.py --check-version v0.1.0

# 4) 无网络自测：命名表、五项归档成员、校验和格式、notes 提取与版本校验
python3 scripts/package_release.py --self-test
```

`--version` 拒绝前导 `v`；`--target` 必须属于第 2 节的三个 triple；
`--binary` 必须是已存在的文件且 basename 与 target 期望的二进制名一致。
`--notes` 与 `--check-version` 分别从仓库根的 `CHANGELOG.md` 与 `Cargo.toml`
读取。

## 5. 手工回退（工作流失败时）

工作流不可用或构建失败时，按 `docs/cross-compile.md` 在本机构建，再逐 target
打包并手动上传。推送 tag 仍是用户门控操作，手工回退同样只在用户同意后执行。

1. **本机构建**（前置、wrapper 脚本与机制说明见 `docs/cross-compile.md`）：

   ```bash
   # macOS（在 Apple Silicon 上原生产出）
   cargo build --release --target aarch64-apple-darwin

   # Linux musl 静态链接
   export PATH="$HOME/tools/zig-0.17.1/bin:$HOME/tools/zig-0.17.1:$PATH"
   CC_x86_64_unknown_linux_musl=muslcc AR_x86_64_unknown_linux_musl="zig ar" \
     cargo build --release --target x86_64-unknown-linux-musl

   # Windows gnu（crt-static）
   CC_x86_64_pc_windows_gnu=wincc AR_x86_64_pc_windows_gnu="zig ar" \
     cargo build --release --target x86_64-pc-windows-gnu
   ```

2. **逐 target 打包**（三个 target 各运行一次，产物写入 `dist/`）：

   ```bash
   python3 scripts/package_release.py --version <v> --target <triple> \
     --binary <构建产物路径> --out dist
   ```

   产物路径分别为
   `target/aarch64-apple-darwin/release/lauterbach-trace32-mcp`、
   `target/x86_64-unknown-linux-musl/release/lauterbach-trace32-mcp` 与
   `target/x86_64-pc-windows-gnu/release/lauterbach-trace32-mcp.exe`。

3. **手动上传**：在 GitHub 网页创建 release 并上传 `dist/*`（归档与 `.sha256`
   一并上传），或本地执行：

   ```bash
   python3 scripts/package_release.py --version <v> --notes > release-notes.md
   gh release create v<version> --title v<version> \
     --notes-file release-notes.md dist/*
   ```

   校验和可在 `dist/` 内复核：`(cd dist && shasum -a 256 -c ./*.sha256)`。

4. **重跑前的恢复**：若上一次尝试已部分创建了 release（例如上传中断），
   `gh release create` 在 release 已存在时会失败（工作流也不带 `--clobber`）。
   重跑前先上传/覆盖资产：

   ```bash
   gh release upload v<version> dist/* --clobber
   ```

   或先 `gh release delete v<version>` 删除该 release，再重新执行第 3 步。
   若 `v0.1.0` 这样的旧 tag 已存在，另见第 3 节的 tag 说明。

## 6. CI 工作流说明（`.github/workflows/release.yml`）

- **触发**：发布由 `v*` tag push 触发（`on.push.tags: ["v*"]`）；另提供
  `workflow_dispatch` 手动入口，只执行三平台构建与打包（publish job 以
  `if: github.ref_type == 'tag'` 门控），用于不发布版本的流水线验证；分支/
  手动运行不会创建 release。
- **权限**：顶层 `permissions: contents: read`；build job 不声明权限、继承
  顶层只读权限；只有 publish job 单独声明 `contents: write`。token 仅以
  `GH_TOKEN: ${{ github.token }}` 注入 publish 的 `gh release create` 步骤，
  命令行不引用、日志不回显 token。
- **build 矩阵**（`fail-fast: false`，各 target 独立执行）：

  | target | runner | 额外工具链包 |
  |---|---|---|
  | `aarch64-apple-darwin` | `macos-15` | — |
  | `x86_64-unknown-linux-musl` | `ubuntu-latest` | `musl-tools` |
  | `x86_64-pc-windows-gnu` | `ubuntu-latest` | `gcc-mingw-w64-x86-64` |

  每个 job 用 `dtolnay/rust-toolchain@1.100.0` 安装目标 triple；「Install
  cross toolchains」步骤以 `if: matrix.packages`（真值判断；未定义该键的
  matrix 项视为 null，macOS 上不会执行 apt）安装上表的额外工具链包。构建统一
  执行 `cargo build --release --locked --target <triple>`（musl 用
  `musl-gcc`，Windows 用 `x86_64-w64-mingw32-gcc`/`x86_64-w64-mingw32-ar`）。
  仓库跟踪的 `.cargo/config.toml` 为**本机**交叉编译把两个 triple 的 linker
  指向 zig wrapper（`muslcc`/`wincc`），这些 wrapper 在 GitHub runner 上并不
  存在；因此两个 Ubuntu 构建步骤设置
  `RUSTFLAGS: "-C target-feature=+crt-static"`，用这个环境变量覆盖
  `target.<triple>.rustflags`（Cargo 中 `RUSTFLAGS` 取代 config 的 per-target
  rustflags；单目标的 `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` 只与 config 合并、
  不能覆盖 linker 选择，故不采用）。这样 CI 用 runner 的系统工具链链接并保留
  crt-static，而本机交叉编译不受影响，仍走 zig wrapper。
  随后做二进制冒烟（非 Windows 运行 `--version`，Windows 用 `file` 校验
  PE32），再由 `scripts/package_release.py` 打包：tag 运行取
  `${GITHUB_REF_NAME#v}`，`workflow_dispatch` 运行取 `Cargo.toml` 的
  `[package] version`；产出归档与 `.sha256` 到 `dist/`，经 `upload-artifact` 以
  `release-<target>` 名称上传（`if-no-files-found: error`，缺产物即失败）。
- **publish job**（`needs: build`，仅 tag 运行，`ubuntu-latest`）：先 `checkout` 仓库（打包
  脚本从仓库根读取 `Cargo.toml` 与 `CHANGELOG.md`），用
  `download-artifact` 的 `pattern: release-*` + `merge-multiple: true` 把三个
  artifact 合并下载到 `dist/`；然后按顺序：
  1. `--check-version "$GITHUB_REF_NAME"` 校验 tag 与 `Cargo.toml` 一致
     （不一致则在任何上传之前失败）；
  2. `--version "${GITHUB_REF_NAME#v}" --notes` 渲染版本节到
     `release-notes.md`；
  3. `gh release create "$GITHUB_REF_NAME" --title "$GITHUB_REF_NAME"
     --notes-file release-notes.md dist/*` 上传全部归档与 `.sha256`。
- **失败处理**：任一 build job 失败则 publish job 不运行，不会产生不完整的
  release；publish 在创建 release 前就校验版本，失败时也不会留下空 release。
  此时按第 5 节的手工回退流程处理。
