# uma-so-pc

Personal Windows x86_64 port.

## Build

```powershell
python scripts/setup_vendor.py
cargo build --release
```

## LSP 检验

仓库内置 rust-analyzer LSP 检验装置（`tools/lsp_check.mjs` + `.github/workflows/lsp-check.yml`），
一次跑完整个 `src/` 的诊断并产出 `lsp-report.json` / `lsp-report.md`：

```powershell
python scripts/setup_vendor.py
rustup component add rust-analyzer
node tools/lsp_check.mjs .
```

详见 [docs/lsp.md](docs/lsp.md)。

## Note

Experimental build for personal testing only.
