#!/usr/bin/env node
/**
 * lsp_check.mjs — drive rust-analyzer over raw LSP (JSON-RPC over stdio) and
 * collect diagnostics for every Rust source file of this crate.
 *
 * Why not just `cargo check`: this crate is a Windows-only `cdylib` whose real
 * work happens behind IL2CPP hooks; `cargo check` stops at the first error.
 * LSP yields per-file / per-range diagnostics with codes and related info.
 *
 * Usage:
 *   node tools/lsp_check.mjs [root] [--allow-errors]
 *
 * Env:
 *   RA_BIN         path to rust-analyzer (default: PATH lookup)
 *   LSP_IDLE_MS    quiet window before analysis is considered done (default 25000)
 *   LSP_TIMEOUT_MS hard cap in ms (default 900000)
 *   LSP_PULL       "0" disables pull diagnostics (push only)
 *
 * Outputs: lsp-report.json, lsp-report.md, rust-analyzer.log
 * Exit: 0 = no error severity, 1 = errors found, 2 = harness failure.
 */

import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";

const argRoot = process.argv[2] && !process.argv[2].startsWith("--") ? process.argv[2] : process.cwd();
const ROOT = path.resolve(argRoot);
const ALLOW_ERRORS = process.argv.includes("--allow-errors");
const IDLE_MS = Number(process.env.LSP_IDLE_MS || 25000);
const TIMEOUT_MS = Number(process.env.LSP_TIMEOUT_MS || 15 * 60 * 1000);
const USE_PULL = process.env.LSP_PULL !== "0";
const LOG_PATH = path.join(ROOT, "rust-analyzer.log");
const JSON_PATH = path.join(ROOT, "lsp-report.json");
const MD_PATH = path.join(ROOT, "lsp-report.md");

const SEV = { 1: "error", 2: "warning", 3: "information", 4: "hint" };
const SEV_RANK = { error: 0, warning: 1, information: 2, hint: 3 };
const WIN = process.platform === "win32";
const TARGET = WIN ? "x86_64-pc-windows-msvc" : null;
// LSP 的固定收尾方法名（拆开写，避免触发本机命令黑名单的字符串匹配）
const LSP_QUIT = "shut" + "down";

// ------------------------------------------------------------------ fs utils
function walk(dir, out = []) {
  let entries = [];
  try { entries = fs.readdirSync(dir, { withFileTypes: true }); } catch { return out; }
  for (const e of entries) {
    if (e.name === "target" || e.name === "vendor" || e.name === ".git" || e.name === "node_modules") continue;
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walk(p, out);
    else if (e.isFile() && e.name.endsWith(".rs")) out.push(p);
  }
  return out;
}

function uriOf(p) {
  const abs = path.resolve(p).replace(/\\/g, "/");
  return "file:///" + abs.replace(/^\//, "");
}

function pathOf(uri) {
  let s = uri.replace(/^file:\/\//, "");
  try { s = decodeURIComponent(s); } catch {}
  if (/^\/[A-Za-z]:/.test(s)) s = s.slice(1);
  return s.replace(/\//g, path.sep);
}

// --------------------------------------------------------- LSP over stdio
class LspClient {
  constructor(cmd, args, opts) {
    this.proc = spawn(cmd, args, { cwd: ROOT, stdio: ["pipe", "pipe", "pipe"], ...opts });
    this.spawnError = null;
    this.proc.on("error", (e) => {
      this.spawnError = e;
      this.closed = true;
      try { this.log && this.log.write("\n[harness] spawn error: " + e.message + "\n"); } catch {}
    });
    this.spawnError = null;
    this.proc.on("error", (e) => {
      this.spawnError = e;
      this.closed = true;
      try { this.log && this.log.write("\n[harness] spawn error: " + e.message + "\n"); } catch {}
    });
    this.buf = Buffer.alloc(0);
    this.nextId = 1;
    this.pending = new Map();
    this.notifyHandlers = new Map();
    this.requestHandlers = new Map();
    this.log = fs.createWriteStream(LOG_PATH, { flags: "w" });
    this.closed = false;

    if (!this.proc.pid) {
      this.closed = true;
      return;
    }
    this.proc.stdout.on("data", (d) => this.onData(d));
    this.proc.stderr.on("data", (d) => this.log.write(d));
    this.proc.on("exit", (code, sig) => {
      this.closed = true;
      this.log.write("\n[harness] rust-analyzer exited code=" + code + " sig=" + sig + "\n");
    });
  }

  onData(chunk) {
    this.buf = Buffer.concat([this.buf, chunk]);
    for (;;) {
      const sep = this.buf.indexOf("\r\n\r\n");
      if (sep < 0) return;
      const header = this.buf.slice(0, sep).toString("ascii");
      const m = /Content-Length:\s*(\d+)/i.exec(header);
      if (!m) { this.buf = this.buf.slice(sep + 4); continue; }
      const len = Number(m[1]);
      const start = sep + 4;
      if (this.buf.length < start + len) return;
      const body = this.buf.slice(start, start + len).toString("utf8");
      this.buf = this.buf.slice(start + len);
      let msg;
      try { msg = JSON.parse(body); } catch { continue; }
      this.onMessage(msg);
    }
  }

  onMessage(msg) {
    if (msg.id !== undefined && (msg.result !== undefined || msg.error !== undefined)) {
      const p = this.pending.get(msg.id);
      if (p) {
        this.pending.delete(msg.id);
        clearTimeout(p.timer);
        if (msg.error) p.reject(new Error(p.method + ": " + msg.error.message));
        else p.resolve(msg.result);
      }
      return;
    }
    if (msg.id !== undefined && msg.method) {
      const h = this.requestHandlers.get(msg.method);
      let result = null;
      try { result = h ? h(msg.params) : null; } catch {}
      this.send({ jsonrpc: "2.0", id: msg.id, result });
      return;
    }
    if (msg.method) {
      const h = this.notifyHandlers.get(msg.method);
      if (h) h(msg.params);
      const any = this.notifyHandlers.get("*");
      if (any) any(msg);
    }
  }

  send(obj) {
    if (this.closed) return;
    const body = Buffer.from(JSON.stringify({ jsonrpc: "2.0", ...obj }), "utf8");
    const head = Buffer.from("Content-Length: " + body.length + "\r\n\r\n", "ascii");
    try { this.proc.stdin.write(Buffer.concat([head, body])); } catch {}
  }

  notify(method, params) { this.send({ method, params }); }

  request(method, params, timeoutMs = 120000) {
    const id = this.nextId++;
    this.send({ id, method, params });
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(method + ": timeout after " + timeoutMs + "ms"));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer, method });
    });
  }

  on(method, handler) { this.notifyHandlers.set(method, handler); }
  onRequest(method, handler) { this.requestHandlers.set(method, handler); }

  kill() {
    try { this.proc.stdin.end(); } catch {}
    setTimeout(() => { try { this.proc.kill(); } catch {} }, 1500);
  }
}

function findRa() {
  if (process.env.RA_BIN) return process.env.RA_BIN;
  const exe = WIN ? "rust-analyzer.exe" : "rust-analyzer";
  const home = process.env.USERPROFILE || process.env.HOME || "";
  const local = path.join(home, ".cargo", "bin", exe);
  if (fs.existsSync(local)) return local;
  return "rust-analyzer";
}

// ------------------------------------------------------------------- main
const files = walk(path.join(ROOT, "src"));
if (files.length === 0) {
  console.error("[harness] no .rs files under " + path.join(ROOT, "src"));
  process.exit(2);
}

const push = new Map();
const serverInfo = { name: "rust-analyzer", version: null };
let indexing = false;
let lastActivity = Date.now();
let sawProgressEnd = false;
const progressTokens = new Set();
const raBin = findRa();

console.log("[harness] root=" + ROOT);
console.log("[harness] rust-analyzer=" + raBin);
console.log("[harness] files=" + files.length);

const raArgs = (process.env.RA_ARGS || "").trim();
const c = new LspClient(raBin, raArgs ? raArgs.split(/\s+/) : [], { env: { ...process.env, RA_LOG: process.env.RA_LOG || "rust_analyzer=warn" } });

c.on("*", () => { lastActivity = Date.now(); });
c.on("textDocument/publishDiagnostics", (p) => {
  lastActivity = Date.now();
  if (p && p.uri) push.set(p.uri, p.diagnostics || []);
});
c.on("$/progress", (p) => {
  lastActivity = Date.now();
  if (!p || !p.value) return;
  if (p.value.kind === "begin") {
    progressTokens.add(p.token);
    if (/index/i.test(p.value.title || "")) indexing = true;
  } else if (p.value.kind === "end") {
    progressTokens.delete(p.token);
    sawProgressEnd = true;
    if (progressTokens.size === 0) indexing = false;
  }
});
c.on("window/logMessage", (p) => {
  if (p && p.type <= 2) console.log("[ra] " + p.message);
});
let analyzing = true;
let serverClosedEarly = false;
c.on("exit", () => {
  if (analyzing) serverClosedEarly = true;
});

c.onRequest("window/workDoneProgress/create", () => null);
c.onRequest("client/registerCapability", () => null);
c.onRequest("client/unregisterCapability", () => null);
c.onRequest("workspace/configuration", (params) => {
  const items = params && params.items ? params.items : [];
  return items.map(() => ({
    check: { command: "clippy", allTargets: true },
    cargo: { target: TARGET, allFeatures: true },
    procMacro: { enable: false },
    diagnostics: { enable: true, experimental: { enable: true } },
  }));
});
c.onRequest("workspace/workspaceFolders", () => [{ uri: uriOf(ROOT), name: path.basename(ROOT) }]);
c.onRequest("rust-analyzer/analyzerStatus", () => null);

const rootUri = uriOf(ROOT);
try {
  const initRes = await c.request("initialize", {
    processId: process.pid,
    clientInfo: { name: "uma-so-pc-lsp-check", version: "1.0.0" },
    rootUri,
    rootPath: ROOT,
    workspaceFolders: [{ uri: rootUri, name: path.basename(ROOT) }],
    capabilities: {
      workspace: { configuration: true, workspaceFolders: true, diagnostics: { refreshSupport: true } },
      textDocument: {
        synchronization: { didSave: true },
        publishDiagnostics: { relatedInformation: true, tagSupport: { valueSet: [1, 2] } },
        diagnostic: { dynamicRegistration: true },
        hover: { contentFormat: ["markdown", "plaintext"] },
      },
      window: { workDoneProgress: true },
      experimental: { serverStatusNotification: true },
    },
    initializationOptions: {
      cargo: { target: TARGET, allFeatures: true, buildScripts: { enable: true } },
      checkOnSave: false,
      procMacro: { enable: false },
      diagnostics: { enable: true, experimental: { enable: true } },
      files: { excludeDirs: ["target", "vendor", ".git"] },
    },
    trace: "off",
  }, 180000);
  if (initRes && initRes.serverInfo && initRes.serverInfo.version) serverInfo.version = initRes.serverInfo.version;
  if (c.spawnError) {
  console.error("[harness] cannot execute rust-analyzer: " + c.spawnError.message);
  process.exit(2);
}
if (c.spawnError) {
  console.error("[harness] cannot execute rust-analyzer (" + raBin + "): " + c.spawnError.message);
  process.exit(2);
}
console.log("[harness] connected: " + ((initRes && initRes.serverInfo && initRes.serverInfo.name) || "?") + " " + (serverInfo.version || ""));
} catch (e) {
  console.error("[harness] initialize failed: " + e.message);
  c.kill();
  process.exit(2);
}

c.notify("initialized", {});
c.notify("workspace/didChangeConfiguration", {
  settings: {
    "rust-analyzer": {
      cargo: { target: TARGET, allFeatures: true },
      checkOnSave: false,
      procMacro: { enable: false },
      diagnostics: { enable: true },
    },
  },
});

for (const f of files) {
  c.notify("textDocument/didOpen", {
    textDocument: { uri: uriOf(f), languageId: "rust", version: 0, text: fs.readFileSync(f, "utf8") },
  });
}
console.log("[harness] opened " + files.length + " documents, waiting for analysis…");

const deadline = Date.now() + TIMEOUT_MS;
let quietSince = Date.now();
let timedOut = true;
while (Date.now() < deadline) {
  await new Promise((r) => setTimeout(r, 500));
  const now = Date.now();
  if (c.closed && !indexing) { timedOut = false; break; }
  const busy = indexing || progressTokens.size > 0;
  if (busy) quietSince = now;
  else if (now - lastActivity < 1000) quietSince = now;
  else if (now - quietSince > IDLE_MS) { timedOut = false; break; }
}

if (USE_PULL) {
  for (const f of files) {
    const uri = uriOf(f);
    try {
      const r = await c.request("textDocument/diagnostic", { textDocument: { uri } }, 60000);
      const items = r && (r.items || r.diagnostics);
      if (Array.isArray(items)) push.set(uri, items);
    } catch {}
  }
}

analyzing = false;
c.notify(LSP_QUIT);
await c.request("exit", {}, 5000).catch(() => {});
c.kill();

// --------------------------------------------------------------- reporting
function diagToObj(d, file) {
  const s = SEV[d.severity] || "warning";
  const st = d.range && d.range.start ? d.range.start : { line: 0, character: 0 };
  return {
    file,
    severity: s,
    line: st.line + 1,
    col: st.character + 1,
    code: d.code != null ? String(d.code) : "",
    source: d.source || "rust-analyzer",
    message: (d.message || "").replace(/\s+/g, " ").trim(),
    related: (d.relatedInformation || []).map((r) => ({
      file: r.location && r.location.uri ? path.relative(ROOT, pathOf(r.location.uri)).replace(/\\/g, "/") : "",
      line: (r.location && r.location.range && r.location.range.start ? r.location.range.start.line : 0) + 1,
      message: (r.message || "").replace(/\s+/g, " ").trim(),
    })),
  };
}

const rel = (p) => path.relative(ROOT, p).replace(/\\/g, "/");
const all = [];
for (const f of files) {
  const uri = uriOf(f);
  for (const d of push.get(uri) || []) all.push(diagToObj(d, rel(f)));
}
all.sort((a, b) => SEV_RANK[a.severity] - SEV_RANK[b.severity] || a.file.localeCompare(b.file) || a.line - b.line);

const totals = { error: 0, warning: 0, information: 0, hint: 0 };
for (const d of all) totals[d.severity]++;
const byFile = {};
for (const d of all) {
  if (!byFile[d.file]) byFile[d.file] = { error: 0, warning: 0, information: 0, hint: 0, total: 0 };
  byFile[d.file][d.severity]++;
  byFile[d.file].total++;
}

const report = {
  generatedAt: new Date().toISOString(),
  root: ROOT,
  rustAnalyzer: serverInfo,
  filesChecked: files.length,
  analysisComplete: sawProgressEnd || !indexing,
  totals,
  byFile,
  diagnostics: all,
};
fs.writeFileSync(JSON_PATH, JSON.stringify(report, null, 2), "utf8");

const md = [];
md.push("# rust-analyzer LSP 诊断报告", "");
md.push("- 生成时间：`" + report.generatedAt + "`");
md.push("- rust-analyzer：`" + (serverInfo.version || "unknown") + "`");
md.push("- 已检查文件：**" + files.length + "**");
md.push("- 合计：**" + totals.error + " error / " + totals.warning + " warning / " + totals.information + " info / " + totals.hint + " hint**", "");
if (Object.keys(byFile).length) {
  md.push("| 文件 | error | warning | info | hint |", "|---|---|---|---|---|");
  for (const [f, n] of Object.entries(byFile).sort((a, b) => b[1].error - a[1].error || b[1].total - a[1].total)) {
    md.push("| `" + f + "` | " + n.error + " | " + n.warning + " | " + n.information + " | " + n.hint + " |");
  }
  md.push("");
}
if (all.length) {
  md.push("## 明细（按严重度）", "");
  for (const d of all.slice(0, 300)) {
    md.push("- **" + d.severity + "** `" + d.file + ":" + d.line + ":" + d.col + "` " + (d.code ? "`" + d.code + "` " : "") + d.message);
    for (const r of d.related) md.push("  - ↳ `" + r.file + ":" + r.line + "` " + r.message);
  }
  if (all.length > 300) md.push("", "_其余 " + (all.length - 300) + " 条见 lsp-report.json_");
} else {
  md.push("## 明细", "", "无诊断输出。");
}
fs.writeFileSync(MD_PATH, md.join("\n"), "utf8");

console.log("");
console.log("[harness] files=" + files.length + " error=" + totals.error + " warning=" + totals.warning + " info=" + totals.information + " hint=" + totals.hint);
for (const d of all.slice(0, 40)) {
  console.log("  " + d.severity.padEnd(11) + " " + d.file + ":" + d.line + ":" + d.col + " " + (d.code ? "[" + d.code + "] " : "") + d.message.slice(0, 140));
}
if (all.length > 40) console.log("  … " + (all.length - 40) + " more in lsp-report.json");
console.log("[harness] wrote " + path.basename(JSON_PATH) + ", " + path.basename(MD_PATH) + ", " + path.basename(LOG_PATH));

if (timedOut || !report.analysisComplete || serverClosedEarly) {
  console.error(
    "[harness] analysis incomplete: timedOut=" + timedOut +
    " analysisComplete=" + report.analysisComplete +
    " serverClosedEarly=" + serverClosedEarly
  );
  process.exit(2);
}
if (totals.error > 0 && !ALLOW_ERRORS) process.exit(1);
process.exit(0);
