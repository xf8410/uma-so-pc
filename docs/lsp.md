# LSP 静态检验（rust-analyzer）

仓库内置了一套"用 LSP 检验这份代码"的装置，而不是只依赖 `cargo build`：

- `tools/lsp_check.mjs` — 零依赖的 Node LSP 客户端（JSON-RPC over stdio）。它真的会：
  1. `initialize` / `initialized` 握手（声明 pull + push 诊断能力、workspace 配置能力）；
  2. 对 `src/**/*.rs` 逐个 `textDocument/didOpen`；
  3. 收 `textDocument/publishDiagnostics` 推送；
  4. 分析静止后逐个 `textDocument/diagnostic` 拉取（pull 优先，权威）；
  5. 跟踪 `$/progress` 索引进度，静止窗口 + 硬超时双保险；
  6. 输出 `lsp-report.json`、`lsp-report.md`、`rust-analyzer.log`，按严重度排序。
- `.github/workflows/lsp-check.yml` — CI 里跑同一套装置，报告写进 Job Summary 并作为 artifact 上传。
- `.vscode/settings.json` — 让本地编辑器的 rust-analyzer 与 CI 对齐（Windows target、clippy、关 proc-macro）。

## 为什么用 LSP 而不是 `cargo check`

`hachimi_ura_pc` 是 Windows-only `cdylib`，逻辑藏在 IL2CPP hook 后面：

- `cargo check` 遇到第一个类型错误就停，改一处跑一轮，反馈环很长；
- LSP 一次性给出整份代码的诊断（含错误码、related information、跨文件位置）；
- `cargo check` 在 `#[cfg(windows)]` 分支未满足时会静默跳过，LSP 则按 `cargo.target` 配置解析；
- 半成品模块（正在改的 `hooks.rs`）也能出诊断，不必等整棵树编译通过。

## 本地用法

```powershell
# 1) 先把 vendored 依赖拉下来（LSP 需要 workspace 能解析 path 依赖）
python scripts/setup_vendor.py

# 2) 需要 rust-analyzer（rustup 组件即可）
rustup component add rust-analyzer

# 3) 跑检验
node tools/lsp_check.mjs .
```

可选环境变量：

| 变量 | 默认 | 说明 |
|---|---|---|
| `RA_BIN` | PATH 查找 | rust-analyzer 可执行文件路径 |
| `RA_ARGS` | 空 | 追加参数（如 `--stdio`），也可用来驱动自定义 server |
| `LSP_IDLE_MS` | 25000 | 判定"分析已静止"的静默窗口 |
| `LSP_TIMEOUT_MS` | 900000 | 硬超时 |
| `LSP_PULL` | 开 | 设为 `0` 只收 push 诊断 |

退出码：`0` 无 error 级诊断；`1` 存在 error；`2` 装置自身失败（spawn 失败、`initialize` 超时等）。
需要"只记录不拦 CI"时加 `--allow-errors`。

## 已知边界

- `proc-macro` 关闭：这个 crate 不依赖派生宏，关掉能显著缩短索引时间。
- `vendor/` 被 LSP 排除，改动上游 `matsuri-core` 不会在这里产生诊断——那是另一个仓库的责任。
- 报告里的行号来自 `didOpen` 的内存快照，与磁盘一致；改了文件要重跑。
