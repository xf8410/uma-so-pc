//! Matsuri full decision stack bridge (`matsuri-ai` online mode) for Windows PC.
//!
//! Adapted from Android `uma-so/hachimi_ura_plugin/src/matsuri_bridge.rs`:
//! - Uses `platform::paths()` (`<game_dir>\hachimi\uma_so\...`) instead of `/sdcard/...`
//! - PC-friendly default MCTS budget (`search_n=512`, `threads=6`, up to 16 threads)
//! - Hot-reloadable `ai_search.txt` (`enabled`, `observe_only`, `hooks_enabled`, `mode`, `search_n`, etc.)
//! - Runtime GUI / HTTP override toggles without restarting the game

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use matsuri_ai::session::{ensure_data as engine_init_data, OnlineSession, TrainerKind};
use matsuri_ai::OnlineTurnOutput;
use matsuri_core::config::MatsuriConfig;
use matsuri_core::data::MatsuriData;
use matsuri_core::game::Action;

use crate::platform::{self, json_escape};

/// Embedded scenario & model assets (vendored under `vendor/matsuri/data/`).
const SCENARIO_ASSET: &str = include_str!("../vendor/matsuri/data/scenario_matsuri.json");
const MATSURI_CFG: &str = include_str!("../vendor/matsuri/data/matsuri_config.toml");
const DISTILLED_CFG: &str = include_str!("../vendor/matsuri/data/distilled.toml");
const AI_CFG: &str = include_str!("../vendor/matsuri/data/ai_config.toml");

/// Embedded 6 engine tables (patched via `scripts/setup_vendor.py` -> `vendor/gamedata/`).
const EMBEDDED_GAMEDATA: &[(&str, &str)] = &[
    ("constants.json", include_str!("../vendor/gamedata/constants.json")),
    ("umaDB.json", include_str!("../vendor/gamedata/umaDB.json")),
    ("cardDB.json", include_str!("../vendor/gamedata/cardDB.json")),
    ("events.json", include_str!("../vendor/gamedata/events.json")),
    (
        "text_data_dict.json",
        include_str!("../vendor/gamedata/text_data_dict.json"),
    ),
    ("manifest.json", include_str!("../vendor/gamedata/manifest.json")),
];

// PC-friendly MCTS defaults (far more headroom than mobile).
const DEFAULT_SEARCH_N: usize = 8192;
const DEFAULT_GROUP_SIZE: usize = 256;
const DEFAULT_SEARCH_THREADS: usize = 16;
const DEFAULT_WAIT_BUDGET_MS: u64 = 8000;

#[derive(Clone, Copy, Debug)]
pub struct SearchRuntimeCfg {
    pub kind: TrainerKind,
    pub search_n: usize,
    pub group_size: usize,
    pub threads: usize,
    pub wait_ms: u64,
    pub enabled: bool,
    pub observe_only: bool,
    pub hooks_enabled: bool,
    pub advice_search: bool,
    pub event_search: bool,
}

impl Default for SearchRuntimeCfg {
    fn default() -> Self {
        let avail = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(DEFAULT_SEARCH_THREADS);
        let threads = avail.saturating_sub(2).clamp(2, DEFAULT_SEARCH_THREADS);
        Self {
            kind: TrainerKind::Search,
            search_n: DEFAULT_SEARCH_N,
            group_size: DEFAULT_GROUP_SIZE,
            threads,
            wait_ms: DEFAULT_WAIT_BUDGET_MS,
            enabled: true,
            observe_only: false,
            hooks_enabled: true,
            advice_search: false,
            event_search: false,
        }
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    if v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("on") {
        Some(true)
    } else if v.eq_ignore_ascii_case("false") || v == "0" || v.eq_ignore_ascii_case("off") {
        Some(false)
    } else {
        None
    }
}

pub fn load_search_runtime_cfg() -> SearchRuntimeCfg {
    let mut cfg = SearchRuntimeCfg::default();
    let Ok(text) = std::fs::read_to_string(&platform::paths().search_cfg) else {
        return cfg;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        match k {
            "enabled" => {
                if let Some(b) = parse_bool(v) {
                    cfg.enabled = b;
                }
            }
            "disabled" => {
                if let Some(b) = parse_bool(v) {
                    cfg.enabled = !b;
                }
            }
            "observe_only" => {
                if let Some(b) = parse_bool(v) {
                    cfg.observe_only = b;
                }
            }
            "hooks_enabled" => {
                if let Some(b) = parse_bool(v) {
                    cfg.hooks_enabled = b;
                }
            }
            "mode" => {
                if v.eq_ignore_ascii_case("hand") || v.eq_ignore_ascii_case("matsuri") {
                    cfg.kind = TrainerKind::Hand;
                } else if v.eq_ignore_ascii_case("search") {
                    cfg.kind = TrainerKind::Search;
                }
            }
            "search_n" => {
                if let Ok(n) = v.parse::<usize>() {
                    if n == 0 {
                        cfg.kind = TrainerKind::Hand;
                        cfg.search_n = 0;
                    } else {
                        cfg.search_n = n.clamp(16, 65536);
                    }
                }
            }
            "group_size" => {
                if let Ok(g) = v.parse::<usize>() {
                    cfg.group_size = g.clamp(8, 4096);
                }
            }
            "threads" => {
                if let Ok(t) = v.parse::<usize>() {
                    cfg.threads = t.clamp(1, 32);
                }
            }
            "wait_ms" => {
                if let Ok(ms) = v.parse::<u64>() {
                    cfg.wait_ms = ms.clamp(100, 30000);
                }
            }
            "advice_search" => {
                if let Some(b) = parse_bool(v) {
                    cfg.advice_search = b;
                }
            }
            "event_search" => {
                if let Some(b) = parse_bool(v) {
                    cfg.event_search = b;
                }
            }
            _ => {}
        }
    }
    if cfg.search_n == 0 {
        cfg.kind = TrainerKind::Hand;
    }
    cfg
}

/// Hot toggles (file polled at most once every 2s, or overridden live via GUI / HTTP).
static AI_ENABLED_CACHE: AtomicBool = AtomicBool::new(true);
static OBSERVE_ONLY_CACHE: AtomicBool = AtomicBool::new(false);
static RUNTIME_OVERRIDE_LOCK: AtomicBool = AtomicBool::new(false);
static CFG_POLL_AT_MS: AtomicU64 = AtomicU64::new(0);

fn refresh_hot_flags() {
    if RUNTIME_OVERRIDE_LOCK.load(Ordering::Relaxed) {
        return;
    }
    let now = platform::now_ms();
    let last = CFG_POLL_AT_MS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < 2000 {
        return;
    }
    CFG_POLL_AT_MS.store(now, Ordering::Relaxed);
    let cfg = load_search_runtime_cfg();
    AI_ENABLED_CACHE.store(cfg.enabled, Ordering::Relaxed);
    OBSERVE_ONLY_CACHE.store(cfg.observe_only, Ordering::Relaxed);
}

pub fn is_enabled() -> bool {
    refresh_hot_flags();
    AI_ENABLED_CACHE.load(Ordering::Relaxed)
}

pub fn is_observe_only() -> bool {
    refresh_hot_flags();
    OBSERVE_ONLY_CACHE.load(Ordering::Relaxed)
}

pub fn hooks_enabled_at_boot() -> bool {
    load_search_runtime_cfg().hooks_enabled
}

pub fn set_enabled_live(val: bool) {
    RUNTIME_OVERRIDE_LOCK.store(true, Ordering::Release);
    AI_ENABLED_CACHE.store(val, Ordering::Release);
}

pub fn set_observe_only_live(val: bool) {
    RUNTIME_OVERRIDE_LOCK.store(true, Ordering::Release);
    OBSERVE_ONLY_CACHE.store(val, Ordering::Release);
}

pub fn reload_config_from_disk() {
    RUNTIME_OVERRIDE_LOCK.store(false, Ordering::Release);
    CFG_POLL_AT_MS.store(0, Ordering::Release);
    refresh_hot_flags();
}

/// Optional manual `weight_override.txt` (format: `150101=500`, reloaded at most every 2s).
static OVERRIDE_CACHE: OnceLock<Mutex<(u64, HashMap<i32, i32>)>> = OnceLock::new();

pub fn weight_override_lookup(arg: i32) -> Option<i32> {
    let lock = OVERRIDE_CACHE.get_or_init(|| Mutex::new((0, HashMap::new())));
    let mut guard = lock.lock().ok()?;
    let now = platform::now_ms();
    if guard.0 == 0 || now.saturating_sub(guard.0) >= 2000 {
        guard.0 = now;
        guard.1.clear();
        if let Ok(text) = std::fs::read_to_string(&platform::paths().weight_override) {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    if let (Ok(id), Ok(w)) = (k.trim().parse::<i32>(), v.trim().parse::<i32>()) {
                        guard.1.insert(id, w);
                    }
                }
            }
        }
    }
    guard.1.get(&arg).copied()
}

pub fn weight_override_json() -> String {
    let _ = weight_override_lookup(0);
    let lock = OVERRIDE_CACHE.get_or_init(|| Mutex::new((0, HashMap::new())));
    let pairs: Vec<String> = lock
        .lock()
        .map(|g| {
            let mut items: Vec<(i32, i32)> = g.1.iter().map(|(&k, &v)| (k, v)).collect();
            items.sort_by_key(|&(k, _)| k);
            items
                .into_iter()
                .map(|(k, v)| format!(r#""{k}":{v}"#))
                .collect()
        })
        .unwrap_or_default();
    format!(
        r#"{{"ok":true,"path":"{}","entries":{{{}}}}}"#,
        json_escape(&platform::paths().weight_override.to_string_lossy()),
        pairs.join(",")
    )
}

pub fn record_event_override(turn: i32, story_id: i32, choice: usize, tag: &str) {
    if let Ok(mut guard) = cell().lock() {
        if let Some(b) = guard.as_mut() {
            b.event_decided += 1;
            b.event_last = format!(
                "T{} sid={} -> #{} ({})",
                turn,
                story_id,
                choice,
                tag.replace('"', "'")
            );
        }
    }
}

pub fn wait_budget_ms() -> u64 {
    if let Ok(guard) = cell().lock() {
        if let Some(b) = guard.as_ref() {
            return b.rt_cfg.wait_ms;
        }
    }
    DEFAULT_WAIT_BUDGET_MS
}

// ===== Action tags & omakase setting=1501 mapping =====
pub const TAG_TRAIN_BASE: i32 = 1000;
pub const TAG_ACTTRAIN_BASE: i32 = 2000;
pub const TAG_RACE: i32 = 3000;
pub const TAG_REST: i32 = 3001;
pub const TAG_NORMAL_OUTING: i32 = 3002;
pub const TAG_FRIEND_OUTING: i32 = 3003;
pub const TAG_CLINIC: i32 = 3004;
pub const TAG_ADVICE: i32 = 4000;

pub fn action_tag(action: &Action) -> i32 {
    match action {
        Action::Train(i) => TAG_TRAIN_BASE + i32::from(*i),
        Action::ActTrain(i) => TAG_ACTTRAIN_BASE + i32::from(*i),
        Action::Race => TAG_RACE,
        Action::Rest => TAG_REST,
        Action::NormalOuting => TAG_NORMAL_OUTING,
        Action::FriendOuting => TAG_FRIEND_OUTING,
        Action::Clinic => TAG_CLINIC,
        Action::AssignAdvice(_) | Action::ChooseFusion(_) => TAG_ADVICE,
    }
}

pub fn omakase_arg_to_tag(arg: i32) -> Option<i32> {
    match arg {
        150101..=150105 => Some(TAG_TRAIN_BASE + (arg - 150101)),
        150120..=150124 => Some(TAG_ACTTRAIN_BASE + (arg - 150120)),
        150106 => Some(TAG_REST),
        150107 => Some(TAG_FRIEND_OUTING),
        150108 => Some(TAG_NORMAL_OUTING),
        150109 => Some(TAG_CLINIC),
        150110 => Some(TAG_RACE),
        _ => None,
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct TurnDecision {
    pub turn: i32,
    pub epoch: u64,
    pub kind: &'static str,
    pub chosen: i32,
    pub action_desc: String,
    pub candidate_n: usize,
    pub search_backed: bool,
    pub elapsed_ms: u64,
    pub note: String,
    pub scores: Vec<(usize, f64)>,
    pub actions: Vec<(i32, f64)>,
    pub chosen_tag: i32,
}

struct Bridge {
    session: OnlineSession,
    rt_cfg: SearchRuntimeCfg,
    distilled_loaded: bool,
    fusion_year2: Vec<(i32, i32)>,
    fusion_year3: Vec<(i32, i32)>,
    decided: u64,
    skipped: u64,
    failed: u64,
    advice_decided: u64,
    advice_last: String,
    fusion_applied: u64,
    fusion_last: String,
    event_decided: u64,
    event_last: String,
    last_elapsed_ms: u64,
    last_error: String,
    last: Option<TurnDecision>,
}

static BRIDGE: OnceLock<Mutex<Option<Bridge>>> = OnceLock::new();
static DATA_INIT: OnceLock<Mutex<Option<Result<(), String>>>> = OnceLock::new();
static RAYON_INIT: OnceLock<usize> = OnceLock::new();

fn cell() -> &'static Mutex<Option<Bridge>> {
    BRIDGE.get_or_init(|| Mutex::new(None))
}

fn data_init_cell() -> &'static Mutex<Option<Result<(), String>>> {
    DATA_INIT.get_or_init(|| Mutex::new(None))
}

fn ensure_rayon_pool(threads: usize) -> usize {
    *RAYON_INIT.get_or_init(|| {
        let avail = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(6);
        let n = threads.min(avail).clamp(1, 32);
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .stack_size(4 * 1024 * 1024)
            .thread_name(|i| format!("matsuri-rayon-{i}"))
            .build_global();
        n
    })
}

fn ensure_assets() -> Result<(), String> {
    let root = &platform::paths().data_root;
    std::fs::create_dir_all(root).map_err(|e| format!("mkdir {}: {e}", root.display()))?;
    for (name, body) in EMBEDDED_GAMEDATA {
        let path = root.join(name);
        let expected_len = body.len() as u64;
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() == expected_len {
                continue;
            }
        }
        let tmp = root.join(format!("{name}.tmp"));
        std::fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&tmp, &path)
            .map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))?;
    }
    Ok(())
}

fn ensure_data() -> Result<(), String> {
    let mut guard = data_init_cell()
        .lock()
        .map_err(|_| "data_init lock poisoned".to_string())?;
    if let Some(Ok(())) = guard.as_ref() {
        return Ok(());
    }
    let root_str = platform::paths().data_root.to_string_lossy().into_owned();
    let res = ensure_assets().and_then(|()| {
        engine_init_data(&root_str)
            .map(|_| ())
            .map_err(|e| format!("Data::init: {e}"))
    });
    *guard = Some(res.clone());
    res
}

fn build_config(
    uma: u32,
    cards: &[u32],
    seed: u64,
    rt_cfg: &SearchRuntimeCfg,
) -> Result<umaai::Config, String> {
    let mut cfg = umaai::Config::parse(AI_CFG, None)
        .map_err(|e| format!("parse ai_config: {e:#}"))?;
    if uma > 0 {
        cfg.sim.uma = uma;
    }
    if !cards.is_empty() {
        cfg.sim.cards = cards.to_vec();
    }
    cfg.sim.seed = seed;
    cfg.sim.runs = 1;
    cfg.search.use_ucb = true;
    cfg.search.search_group_size = rt_cfg.group_size.min(rt_cfg.search_n.max(1)).max(1);
    Ok(cfg)
}

pub fn init(uma: u32, cards: &[u32], seed: u64) -> Result<(), String> {
    ensure_data()?;
    let mut rt_cfg = load_search_runtime_cfg();
    let active_threads = ensure_rayon_pool(rt_cfg.threads);
    rt_cfg.threads = active_threads;

    let data =
        MatsuriData::parse(SCENARIO_ASSET).map_err(|e| format!("MatsuriData::parse: {e}"))?;
    let mut mat_cfg = MatsuriConfig::parse(MATSURI_CFG, None)
        .map_err(|e| format!("MatsuriConfig::parse: {e}"))?;

    let distilled_loaded = match toml::from_str(DISTILLED_CFG) {
        Ok(policy) => {
            mat_cfg.distilled = Some(policy);
            true
        }
        Err(_) => false,
    };

    mat_cfg.search.search_n = rt_cfg.search_n;
    mat_cfg.search.threads = active_threads;
    mat_cfg.search.train = matches!(rt_cfg.kind, TrainerKind::Search);
    mat_cfg.search.advice = rt_cfg.advice_search && matches!(rt_cfg.kind, TrainerKind::Search);
    mat_cfg.search.event = rt_cfg.event_search && matches!(rt_cfg.kind, TrainerKind::Search);

    let resolved_cfg = matsuri_core::deck_comp(cards)
        .map(|comp| mat_cfg.for_deck(comp))
        .unwrap_or_else(|_| mat_cfg.clone());
    let fusion_year2: Vec<(i32, i32)> = resolved_cfg
        .deck
        .fusion
        .year2
        .iter()
        .map(|p| (p.base, p.target))
        .collect();
    let fusion_year3: Vec<(i32, i32)> = resolved_cfg
        .deck
        .fusion
        .year3
        .iter()
        .map(|p| (p.base, p.target))
        .collect();

    let cfg = build_config(uma, cards, seed, &rt_cfg)?;
    let session =
        OnlineSession::new(&cfg, std::sync::Arc::new(data), mat_cfg, rt_cfg.kind, false)
            .map_err(|e| format!("OnlineSession::new: {e}"))?;
    let mut guard = cell().lock().map_err(|_| "bridge lock poisoned".to_string())?;
    *guard = Some(Bridge {
        session,
        rt_cfg,
        distilled_loaded,
        fusion_year2,
        fusion_year3,
        decided: 0,
        skipped: 0,
        failed: 0,
        advice_decided: 0,
        advice_last: String::new(),
        fusion_applied: 0,
        fusion_last: String::new(),
        event_decided: 0,
        event_last: String::new(),
        last_elapsed_ms: 0,
        last_error: String::new(),
        last: None,
    });
    Ok(())
}

pub fn fusion_pairs(is_year3: bool) -> Vec<(i32, i32)> {
    if let Ok(guard) = cell().lock() {
        if let Some(b) = guard.as_ref() {
            let v = if is_year3 {
                &b.fusion_year3
            } else {
                &b.fusion_year2
            };
            if !v.is_empty() {
                return v.clone();
            }
        }
    }
    if is_year3 {
        vec![(501, 801), (301, 901), (401, 1001)]
    } else {
        vec![(101, 601), (201, 701)]
    }
}

pub fn record_fusion(summary: String) {
    if let Ok(mut guard) = cell().lock() {
        if let Some(b) = guard.as_mut() {
            b.fusion_applied += 1;
            b.fusion_last = summary;
        }
    }
}

pub fn decide_advice(frame_json: &str) -> Result<[i32; 5], String> {
    use matsuri_ai::TurnKind;
    let mut guard = cell().lock().map_err(|_| "bridge lock poisoned".to_string())?;
    let bridge = guard
        .as_mut()
        .ok_or_else(|| "bridge_not_initialized".to_string())?;
    let out = bridge
        .session
        .handle_frame(frame_json)
        .map_err(|e| format!("handle_frame(advice): {e:#}"))?;
    if !matches!(out.kind, TurnKind::Decision) {
        return Err(format!(
            "advice_skipped: {}",
            out.skip_reason.unwrap_or_default()
        ));
    }
    let idx = out
        .record
        .as_ref()
        .map(|r| r.action_index)
        .ok_or_else(|| "advice_no_record".to_string())?;
    let action = out
        .actions
        .get(idx)
        .ok_or_else(|| format!("advice_index_oob:{idx}/{}", out.actions.len()))?;
    let Action::AssignAdvice(assign) = action else {
        return Err(format!("advice_unexpected_action:{:?}", action));
    };
    let ids = out.game.effective_advice_ids(assign);
    if ids.iter().any(|&x| x <= 0) {
        return Err(format!("advice_zero_id:{:?}", ids));
    }
    bridge.advice_decided += 1;
    bridge.advice_last = format!("T{}:{:?}", out.turn, ids);
    Ok(ids)
}

pub fn decide_event(frame_json: &str) -> Result<Option<usize>, String> {
    use matsuri_ai::TurnKind;
    let mut guard = cell().lock().map_err(|_| "bridge lock poisoned".to_string())?;
    let bridge = guard
        .as_mut()
        .ok_or_else(|| "bridge_not_initialized".to_string())?;
    let out = bridge
        .session
        .handle_frame(frame_json)
        .map_err(|e| format!("handle_frame(event): {e:#}"))?;
    if !matches!(out.kind, TurnKind::Decision) {
        return Ok(None);
    }
    let Some(rec) = out.record.as_ref() else {
        return Ok(None);
    };
    let choice = rec.action_index;
    bridge.event_decided += 1;
    bridge.event_last = format!(
        "T{} sid={} -> #{} ({})",
        out.turn,
        out.story_id.unwrap_or(0),
        choice,
        rec.action_desc.replace('"', "'")
    );
    Ok(Some(choice))
}

pub fn ready() -> bool {
    cell().lock().map(|g| g.is_some()).unwrap_or(false)
}

pub fn summary_for_gui() -> (bool, usize, u64, u64, i32, String) {
    if let Ok(guard) = cell().lock() {
        if let Some(b) = guard.as_ref() {
            let (turn, desc) = match &b.last {
                Some(d) => (d.turn, d.action_desc.clone()),
                None => (-1, String::new()),
            };
            return (true, b.rt_cfg.search_n, b.decided, b.failed, turn, desc);
        }
    }
    (false, load_search_runtime_cfg().search_n, 0, 0, -1, String::new())
}

fn kind_str(out: &OnlineTurnOutput) -> &'static str {
    use matsuri_ai::TurnKind;
    match out.kind {
        TurnKind::Decision => "decision",
        TurnKind::Skipped => "skip",
    }
}

pub fn decide(frame_json: &str) -> Result<TurnDecision, String> {
    let mut guard = cell().lock().map_err(|_| "bridge lock poisoned".to_string())?;
    let bridge = guard
        .as_mut()
        .ok_or_else(|| "bridge_not_initialized".to_string())?;
    let t0 = Instant::now();
    let out = match bridge.session.handle_frame(frame_json) {
        Ok(out) => out,
        Err(e) => {
            bridge.failed += 1;
            let detail = format!("{e:#}");
            bridge.last_error = detail.clone();
            return Err(format!("handle_frame: {detail}"));
        }
    };
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let (chosen, action_desc) = match out.record.as_ref() {
        Some(r) => (r.action_index as i32, r.action_desc.clone()),
        None => (-1, String::new()),
    };

    let mut actions: Vec<(i32, f64)> = Vec::with_capacity(out.actions.len());
    for (idx, action) in out.actions.iter().enumerate() {
        let score = out
            .candidate_scores
            .iter()
            .find(|(i, _)| *i == idx)
            .map(|(_, s)| *s)
            .unwrap_or(f64::NAN);
        actions.push((action_tag(action), score));
    }
    let chosen_tag = if chosen >= 0 {
        actions.get(chosen as usize).map(|(t, _)| *t).unwrap_or(-1)
    } else {
        -1
    };

    let decision = TurnDecision {
        turn: out.turn,
        epoch: out.epoch,
        kind: kind_str(&out),
        chosen,
        action_desc,
        candidate_n: out.actions.len(),
        search_backed: out.search_backed,
        elapsed_ms,
        note: out
            .skip_reason
            .clone()
            .or_else(|| out.notes.first().cloned())
            .unwrap_or_default(),
        scores: out.candidate_scores.clone(),
        actions,
        chosen_tag,
    };
    if decision.chosen >= 0 {
        bridge.decided += 1;
        bridge.last_elapsed_ms = elapsed_ms;
    } else {
        bridge.skipped += 1;
    }
    bridge.last = Some(decision.clone());
    Ok(decision)
}

pub fn status_json() -> String {
    let guard = match cell().lock() {
        Ok(g) => g,
        Err(_) => return r#"{"ok":false,"error":"lock_poisoned"}"#.to_string(),
    };
    let data_root_s = platform::paths().data_root.to_string_lossy().into_owned();
    let data_init = data_init_cell()
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .map(|r| match r {
            Ok(()) => "ok".to_string(),
            Err(e) => e.replace('"', "'"),
        })
        .unwrap_or_else(|| "not_attempted".to_string());
    match guard.as_ref() {
        None => format!(
            r#"{{"ok":false,"ready":false,"enabled":{},"observe_only":{},"data_root":"{}","data_init":"{}"}}"#,
            is_enabled(),
            is_observe_only(),
            json_escape(&data_root_s),
            json_escape(&data_init)
        ),
        Some(b) => {
            let (turn, chosen, kind, note, desc, tag) = match &b.last {
                Some(d) => (
                    d.turn,
                    d.chosen,
                    d.kind,
                    d.note.clone(),
                    d.action_desc.clone(),
                    d.chosen_tag,
                ),
                None => (-1, -1, "none", String::new(), String::new(), -1),
            };
            let acts = b
                .last
                .as_ref()
                .map(|d| {
                    d.actions
                        .iter()
                        .map(|(t, s)| {
                            if s.is_nan() {
                                format!(r#"{{"tag":{t},"score":null}}"#)
                            } else {
                                format!(r#"{{"tag":{t},"score":{s:.2}}}"#)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            let trainer_kind = match b.rt_cfg.kind {
                TrainerKind::Hand => "hand",
                TrainerKind::Search => "search",
            };
            format!(
                r#"{{"ok":true,"ready":true,"enabled":{},"observe_only":{},"data_root":"{}","data_init":"{}","trainer":"{}","search_n":{},"group_size":{},"threads":{},"wait_ms":{},"advice_search":{},"event_search":{},"distilled":{},"last_elapsed_ms":{},"decided":{},"skipped":{},"failed":{},"advice_decided":{},"advice_last":"{}","fusion_applied":{},"fusion_last":"{}","event_decided":{},"event_last":"{}","last_turn":{},"last_chosen":{},"last_tag":{},"last_kind":"{}","last_desc":"{}","last_note":"{}","search_backed":{},"candidate_n":{},"actions":[{}],"last_error":"{}"}}"#,
                is_enabled(),
                is_observe_only(),
                json_escape(&data_root_s),
                json_escape(&data_init),
                trainer_kind,
                b.rt_cfg.search_n,
                b.rt_cfg.group_size,
                b.rt_cfg.threads,
                b.rt_cfg.wait_ms,
                b.rt_cfg.advice_search,
                b.rt_cfg.event_search,
                b.distilled_loaded,
                b.last_elapsed_ms,
                b.decided,
                b.skipped,
                b.failed,
                b.advice_decided,
                json_escape(&b.advice_last),
                b.fusion_applied,
                json_escape(&b.fusion_last),
                b.event_decided,
                json_escape(&b.event_last),
                turn,
                chosen,
                tag,
                kind,
                json_escape(&desc),
                json_escape(&note),
                b.last.as_ref().map(|d| d.search_backed).unwrap_or(false),
                b.last.as_ref().map(|d| d.candidate_n).unwrap_or(0),
                acts,
                json_escape(&b.last_error),
            )
        }
    }
}
