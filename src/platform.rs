//! Windows-native platform primitives: safe memory reading (`ReadProcessMemory`),
//! path discovery (`<game_dir>\hachimi\uma_so`), rolling file logging, and timestamps.

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

const LOG_MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct PluginPaths {
    pub game_dir: PathBuf,
    pub base_dir: PathBuf,
    pub data_root: PathBuf,
    pub search_cfg: PathBuf,
    pub weight_override: PathBuf,
    pub log_file: PathBuf,
}

static PATHS: OnceLock<PluginPaths> = OnceLock::new();
static LOG_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

pub fn paths() -> &'static PluginPaths {
    PATHS.get_or_init(|| {
        let game_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));

        let preferred_base = game_dir.join("hachimi").join("uma_so");
        let base_dir = if fs::create_dir_all(&preferred_base).is_ok() {
            preferred_base
        } else {
            let fallback = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("hachimi_ura_pc");
            let _ = fs::create_dir_all(&fallback);
            fallback
        };

        let log_dir = base_dir.join("log");
        let _ = fs::create_dir_all(&log_dir);

        let data_root = base_dir.join("matsuri_data");
        let search_cfg = base_dir.join("ai_search.txt");
        let weight_override = base_dir.join("weight_override.txt");
        let log_file = log_dir.join("ura.log");

        // Ensure a default commented ai_search.txt exists on first boot for easy PC tuning.
        if !search_cfg.exists() {
            let default_cfg = "\
# hachimi_ura_pc hot-reload config (checked every 2 seconds)
# enabled=false immediately passes through 100% native omakase without restarting
enabled=true
# observe_only=true keeps hooks in read-only observation mode (Stage 1/2 verification)
observe_only=false
# hooks_enabled=false disables hook installation (Stage 0 probe only; requires restart)
hooks_enabled=true
# Decision mode: search (MCTS) or hand (static distilled policy)
mode=search
# MCTS simulations per turn (PC default 8192; tunable 16..65536; 0=hand)
search_n=8192
# UCB group size (default 256; tunable 8..4096)
group_size=256
# Rayon worker threads (default 16; tunable 1..32; requires restart)
threads=16
# Max main-thread turn-sync wait in ms (default 8000; tunable 100..30000)
wait_ms=8000
# Optional MCTS for advice/event (default false: uses fast heuristic)
advice_search=false
event_search=false
";
            let _ = fs::write(&search_cfg, default_cfg);
        }

        PluginPaths {
            game_dir,
            base_dir,
            data_root,
            search_cfg,
            weight_override,
            log_file,
        }
    })
}

#[inline]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[inline]
pub fn current_tid() -> u32 {
    unsafe { GetCurrentThreadId() }
}

/// Conservative x86_64 Windows canonical user-mode pointer check.
#[inline]
pub fn is_valid_user_ptr<T>(p: *const T) -> bool {
    let addr = p as usize;
    addr >= 0x10000 && addr < 0x0000_7FFF_FFFF_0000
}

/// Kernel-safe memory read via `ReadProcessMemory(GetCurrentProcess(), ...)`.
/// Never raises STATUS_ACCESS_VIOLATION and never conflicts with Unity/IL2CPP SEH/VEH.
#[inline]
pub fn safe_read_bytes(addr: usize, buf: &mut [u8]) -> bool {
    if buf.is_empty() || addr < 0x10000 || addr >= 0x0000_7FFF_FFFF_0000 {
        return false;
    }
    if addr.checked_add(buf.len()).is_none() {
        return false;
    }
    let mut bytes_read: usize = 0;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            addr as *const c_void,
            buf.as_mut_ptr() as *mut c_void,
            buf.len(),
            &mut bytes_read,
        )
    };
    ok != 0 && bytes_read == buf.len()
}

#[inline]
pub fn safe_read_u8(addr: usize) -> Option<u8> {
    let mut b = [0u8; 1];
    if safe_read_bytes(addr, &mut b) {
        Some(b[0])
    } else {
        None
    }
}

#[inline]
pub fn safe_read_i32(addr: usize) -> Option<i32> {
    let mut b = [0u8; 4];
    if safe_read_bytes(addr, &mut b) {
        Some(i32::from_ne_bytes(b))
    } else {
        None
    }
}

#[inline]
pub fn safe_read_u64(addr: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    if safe_read_bytes(addr, &mut b) {
        Some(u64::from_ne_bytes(b))
    } else {
        None
    }
}

#[inline]
pub fn safe_read_usize(addr: usize) -> Option<usize> {
    safe_read_u64(addr).map(|v| v as usize)
}

#[inline]
pub fn safe_read_ptr(addr: usize) -> Option<*mut c_void> {
    safe_read_usize(addr).map(|v| v as *mut c_void)
}

pub fn file_log(level: i32, msg: &str) {
    let lock = LOG_MUTEX.get_or_init(|| Mutex::new(()));
    let Ok(_guard) = lock.lock() else {
        return;
    };
    let path = &paths().log_file;
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= LOG_MAX_BYTES {
            let bak = path.with_extension("log.1");
            let _ = fs::remove_file(&bak);
            let _ = fs::rename(path, &bak);
        }
    }
    let lvl = match level {
        1 => "ERR",
        2 => "WRN",
        3 => "INF",
        4 => "DBG",
        _ => "TRC",
    };
    let ts = now_ms();
    let tid = current_tid();
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[{ts}][{lvl}][T{tid}] {msg}");
    }
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
