//! Core minimal Win64 IL2CPP hooks (5 total) + Condvar-synchronized `matsuri-worker`.
//!
//! All Win64 IL2CPP hooks explicitly accept & forward the hidden trailing `MethodInfo*` argument
//! so the Microsoft x64 ABI (`rcx, rdx, r8, r9, [rsp+0x28]...`) matches `GameAssembly.dll` 100%.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::frame_builder;
use crate::hachimi_api::{
    interceptor_get_trampoline, interceptor_hook, resolve_il2cpp_symbol, ura_log,
};
use crate::il2cpp::{
    self, find_class, find_class_any, find_class_exact, find_method_entry_exact, get_image,
    get_method_addr_hachimi, read_il2cpp_ref_seq, read_int_at, read_ptr_at,
};
use crate::matsuri_bridge;
use crate::offsets;
use crate::platform::{self, is_valid_user_ptr, json_escape};

// =========================================================================
// Hook registry & status
// =========================================================================

static HOOK_STATUS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);

fn set_hook_status(key: &str, val: &str) {
    let lock = HOOK_STATUS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut m) = lock.lock() {
        m.insert(key.to_string(), val.to_string());
    }
}

pub fn hooks_status_json() -> String {
    let lock = HOOK_STATUS.get_or_init(|| Mutex::new(HashMap::new()));
    let entries: Vec<String> = lock
        .lock()
        .map(|m| {
            let mut items: Vec<_> = m.iter().collect();
            items.sort_by_key(|(k, _)| k.as_str());
            items
                .into_iter()
                .map(|(k, v)| format!(r#""{}":"{}""#, json_escape(k), json_escape(v)))
                .collect()
        })
        .unwrap_or_default();
    format!(
        r#"{{"ok":true,"installed":{},"hooks":{{{}}},"override_hits":{{"weight":{},"advice":{},"fusion":{},"event":{}}}}}"#,
        HOOKS_INSTALLED.load(Ordering::Acquire),
        entries.join(","),
        MT_HITS.load(Ordering::Relaxed),
        ADVICE_OVERRIDE_HITS.load(Ordering::Relaxed),
        FUSION_OVERRIDE_HITS.load(Ordering::Relaxed),
        EVENT_OVERRIDE_HITS.load(Ordering::Relaxed),
    )
}

// =========================================================================
// 15-slot Matsuri weight state + Condvar worker synchronization
// =========================================================================

static MT_STATE: AtomicU32 = AtomicU32::new(0); // 0=idle/skip, 1=ready, 2=error
static MT_HITS: AtomicU64 = AtomicU64::new(0);
static MT_TURN: AtomicI32 = AtomicI32::new(-1);
static MT_EPOCH_ID: AtomicI32 = AtomicI32::new(-1);
static MT_CHOSEN_TAG: AtomicI32 = AtomicI32::new(-1);
static MT_LAST_HIT: AtomicU64 = AtomicU64::new(0);
static MT_ATTEMPTED_TURN: AtomicI32 = AtomicI32::new(-1);
static MT_ATTEMPTED_AT: AtomicU64 = AtomicU64::new(0);
static MT_STALE_SKIPS: AtomicU64 = AtomicU64::new(0);
static MT_SYNC_WAITS: AtomicU64 = AtomicU64::new(0);
static MT_SYNC_HITS: AtomicU64 = AtomicU64::new(0);
static MT_LAST_MS: AtomicU64 = AtomicU64::new(0);
static MT_FESTA_LIVE: AtomicBool = AtomicBool::new(false);
static MT_PEEKED_TURN: AtomicI32 = AtomicI32::new(-1);
static MT_PEEKED_EPOCH: AtomicI32 = AtomicI32::new(-1);

static MT_ERR: OnceLock<Mutex<String>> = OnceLock::new();
static MT_ID_KEY: OnceLock<Mutex<String>> = OnceLock::new();

/// 15 normalized weights: 0..4 Train, 5..9 ActTrain, 10 Rest, 11 FriendOut, 12 Out, 13 Clinic, 14 Race
static MT_W: [AtomicI32; 15] = [
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
];

static MT_WAKE: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();
static MT_DONE: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();
static MT_WORKER_ON: AtomicBool = AtomicBool::new(false);

fn mt_set_err(msg: String) {
    let lock = MT_ERR.get_or_init(|| Mutex::new(String::new()));
    if let Ok(mut g) = lock.lock() {
        *g = msg;
    }
}

fn mt_wake_pair() -> &'static (Mutex<u64>, Condvar) {
    MT_WAKE.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

fn mt_done_pair() -> &'static (Mutex<u64>, Condvar) {
    MT_DONE.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

fn mt_notify_wake() {
    let (mu, cv) = mt_wake_pair();
    if let Ok(mut seq) = mu.lock() {
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }
}

fn mt_notify_done() {
    let (mu, cv) = mt_done_pair();
    if let Ok(mut seq) = mu.lock() {
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }
}

fn mt_slot(tag: i32) -> Option<usize> {
    if (matsuri_bridge::TAG_TRAIN_BASE..matsuri_bridge::TAG_TRAIN_BASE + 5).contains(&tag) {
        Some((tag - matsuri_bridge::TAG_TRAIN_BASE) as usize)
    } else if (matsuri_bridge::TAG_ACTTRAIN_BASE..matsuri_bridge::TAG_ACTTRAIN_BASE + 5)
        .contains(&tag)
    {
        Some(5 + (tag - matsuri_bridge::TAG_ACTTRAIN_BASE) as usize)
    } else if tag == matsuri_bridge::TAG_REST {
        Some(10)
    } else if tag == matsuri_bridge::TAG_FRIEND_OUTING {
        Some(11)
    } else if tag == matsuri_bridge::TAG_NORMAL_OUTING {
        Some(12)
    } else if tag == matsuri_bridge::TAG_CLINIC {
        Some(13)
    } else if tag == matsuri_bridge::TAG_RACE {
        Some(14)
    } else {
        None
    }
}

pub fn start_worker() {
    if MT_WORKER_ON.swap(true, Ordering::AcqRel) {
        return;
    }
    let res = std::thread::Builder::new()
        .name("matsuri-worker".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            std::thread::sleep(Duration::from_secs(3));
            let mut last_wake_seq: u64 = 0;
            loop {
                if il2cpp::is_shutting_down() {
                    break;
                }
                let last = MT_LAST_HIT.load(Ordering::Relaxed);
                let idle = last == 0 || platform::now_ms().saturating_sub(last) > 60_000;
                if idle {
                    let (mu, cv) = mt_wake_pair();
                    if let Ok(guard) = mu.lock() {
                        if *guard == last_wake_seq {
                            let (g2, _) = cv
                                .wait_timeout(guard, Duration::from_millis(500))
                                .unwrap_or_else(|e| e.into_inner());
                            last_wake_seq = *g2;
                        } else {
                            last_wake_seq = *guard;
                        }
                    }
                    continue;
                }
                if il2cpp::is_shutting_down() {
                    break;
                }

                let (cur_turn, cur_epoch) = unsafe { frame_builder::peek_turn_fast() };
                if cur_turn >= 0 {
                    MT_PEEKED_TURN.store(cur_turn, Ordering::Release);
                }
                if cur_epoch > 0 {
                    MT_PEEKED_EPOCH.store(cur_epoch, Ordering::Release);
                }
                let cached_turn = MT_TURN.load(Ordering::Acquire);
                let cached_epoch = MT_EPOCH_ID.load(Ordering::Acquire);
                let state = MT_STATE.load(Ordering::Acquire);
                let need_run = !matsuri_bridge::ready()
                    || (cur_turn >= 0
                        && (state != 1
                            || cur_turn != cached_turn
                            || (cur_epoch > 0 && cur_epoch != cached_epoch)));

                let skip_retry = cur_turn >= 0
                    && cur_turn == MT_ATTEMPTED_TURN.load(Ordering::Acquire)
                    && state != 1
                    && platform::now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Ordering::Acquire))
                        < 1200;

                if need_run && !skip_retry {
                    let r = std::panic::catch_unwind(|| unsafe {
                        mt_recompute(cur_turn, cur_epoch);
                    });
                    if r.is_err() {
                        mt_set_err("worker panic".to_string());
                        MT_STATE.store(2, Ordering::Release);
                        if cur_turn >= 0 {
                            MT_ATTEMPTED_TURN.store(cur_turn, Ordering::Release);
                            MT_ATTEMPTED_AT.store(platform::now_ms(), Ordering::Release);
                        }
                    }
                    mt_notify_done();
                }

                let (mu, cv) = mt_wake_pair();
                if let Ok(guard) = mu.lock() {
                    if *guard == last_wake_seq {
                        let (g2, _) = cv
                            .wait_timeout(guard, Duration::from_millis(200))
                            .unwrap_or_else(|e| e.into_inner());
                        last_wake_seq = *g2;
                    } else {
                        last_wake_seq = *guard;
                    }
                }
            }
        });
    if res.is_err() {
        MT_WORKER_ON.store(false, Ordering::Release);
    }
}

unsafe fn mt_recompute(peek_turn: i32, peek_epoch: i32) {
    use Ordering::{Acquire, Release};

    if il2cpp::is_shutting_down() {
        return;
    }
    let identity = frame_builder::read_identity();
    if identity.uma == 0 || identity.cards.len() != 6 {
        MT_STATE.store(2, Release);
        mt_set_err(format!(
            "identity_not_ready(uma={}, cards={:?})",
            identity.uma, identity.cards
        ));
        if peek_turn >= 0 {
            MT_ATTEMPTED_TURN.store(peek_turn, Release);
            MT_ATTEMPTED_AT.store(platform::now_ms(), Release);
        }
        return;
    }

    let key = format!("{}:{:?}", identity.uma, identity.cards);
    let key_lock = MT_ID_KEY.get_or_init(|| Mutex::new(String::new()));
    let need_init = !matsuri_bridge::ready()
        || key_lock
            .lock()
            .map(|g| g.as_str() != key.as_str())
            .unwrap_or(true);
    if need_init {
        match matsuri_bridge::init(identity.uma, &identity.cards, 61444) {
            Ok(()) => {
                if let Ok(mut g) = key_lock.lock() {
                    *g = key;
                }
                ura_log(
                    3,
                    &format!(
                        "matsuri session initialized: uma={} cards={:?}",
                        identity.uma, identity.cards
                    ),
                );
            }
            Err(e) => {
                MT_STATE.store(2, Release);
                mt_set_err(format!(
                    "init(uma={}, cards={:?}): {e}",
                    identity.uma, identity.cards
                ));
                if peek_turn >= 0 {
                    MT_ATTEMPTED_TURN.store(peek_turn, Release);
                    MT_ATTEMPTED_AT.store(platform::now_ms(), Release);
                }
                return;
            }
        }
    }

    let frame = frame_builder::build_matsuri_frame();
    if frame.is_empty() || frame.contains("\"error\"") {
        MT_STATE.store(2, Release);
        mt_set_err(format!(
            "frame: {}",
            frame.chars().take(120).collect::<String>()
        ));
        if peek_turn >= 0 {
            MT_ATTEMPTED_TURN.store(peek_turn, Release);
            MT_ATTEMPTED_AT.store(platform::now_ms(), Release);
        }
        return;
    }

    let has_real_festa = frame.contains("festa_dataset_live");
    MT_FESTA_LIVE.store(has_real_festa, Release);

    if frame.contains("advice_pending") {
        MT_STATE.store(0, Release);
        mt_set_err("skip: advice_pending".to_string());
        return;
    }

    let decision = match matsuri_bridge::decide(&frame) {
        Ok(d) => d,
        Err(e) => {
            MT_STATE.store(2, Release);
            mt_set_err(format!("decide: {e}"));
            if peek_turn >= 0 {
                MT_ATTEMPTED_TURN.store(peek_turn, Release);
                MT_ATTEMPTED_AT.store(platform::now_ms(), Release);
            }
            return;
        }
    };

    MT_LAST_MS.store(decision.elapsed_ms, Release);
    MT_ATTEMPTED_TURN.store(decision.turn, Release);
    MT_ATTEMPTED_AT.store(platform::now_ms(), Release);

    if decision.chosen < 0 || decision.actions.is_empty() {
        if decision.note.contains("重复帧") {
            if MT_STATE.load(Acquire) == 1 && MT_TURN.load(Acquire) == decision.turn {
                if peek_epoch > 0 {
                    MT_EPOCH_ID.store(peek_epoch, Release);
                }
                return;
            }
            return;
        }
        MT_TURN.store(decision.turn, Release);
        if peek_epoch > 0 {
            MT_EPOCH_ID.store(peek_epoch, Release);
        }
        MT_CHOSEN_TAG.store(-1, Release);
        MT_STATE.store(0, Release);
        mt_set_err(format!("skip: {}", decision.note));
        return;
    }

    let has_act_cand = decision
        .actions
        .iter()
        .any(|(tag, _)| matches!(mt_slot(*tag), Some(5..=9)));
    let unified_10slot = has_real_festa || has_act_cand;
    let active_limit: usize = if unified_10slot { 10 } else { 5 };

    let mut min_score = f64::INFINITY;
    let mut max_score = f64::NEG_INFINITY;
    for (tag, s) in decision.actions.iter() {
        if let Some(slot) = mt_slot(*tag) {
            if slot < active_limit && s.is_finite() {
                if *s < min_score {
                    min_score = *s;
                }
                if *s > max_score {
                    max_score = *s;
                }
            }
        }
    }
    let has_train_scores = min_score.is_finite() && max_score.is_finite();
    let span = if has_train_scores {
        max_score - min_score
    } else {
        0.0
    };

    let mut next_w = [-1i32; 15];
    let best_slot = mt_slot(decision.chosen_tag);
    let best_is_train = matches!(best_slot, Some(s) if s < active_limit);
    let best_is_non_train = matches!(best_slot, Some(10..=14));

    if has_train_scores {
        for slot in next_w.iter_mut().take(active_limit) {
            *slot = 0;
        }
        let (lo, hi, mid): (f64, f64, i32) = if best_is_non_train {
            if unified_10slot {
                (1.0, 40.0, 20)
            } else {
                (1.0, 30.0, 15)
            }
        } else if unified_10slot {
            (10.0, 200.0, 100)
        } else {
            (10.0, 70.0, 40)
        };
        let lo_i = lo as i32;
        let hi_i = hi as i32;
        for (tag, score) in decision.actions.iter() {
            if let Some(slot) = mt_slot(*tag) {
                if slot < active_limit {
                    let w = if score.is_finite() && span > 1e-6 {
                        (lo + (hi - lo) * ((*score - min_score) / span)).round() as i32
                    } else {
                        mid
                    };
                    next_w[slot] = w.clamp(lo_i, hi_i);
                }
            }
        }
    }

    if let Some(b) = best_slot {
        if best_is_train {
            next_w[b] = if unified_10slot { 1000 } else { 170 };
        } else if best_is_non_train {
            next_w[b] = 1000;
        }
    }

    for i in 0..MT_W.len() {
        MT_W[i].store(next_w[i], Release);
    }

    MT_TURN.store(decision.turn, Release);
    if peek_epoch > 0 {
        MT_EPOCH_ID.store(peek_epoch, Release);
    }
    MT_CHOSEN_TAG.store(decision.chosen_tag, Release);
    MT_STATE.store(1, Release);
    mt_set_err(String::new());
}

unsafe fn mt_weight_for_arg(arg: i32) -> Option<i32> {
    use Ordering::{Acquire, Relaxed, Release};

    if !matsuri_bridge::is_enabled() {
        return None;
    }
    MT_LAST_HIT.store(platform::now_ms(), Relaxed);

    let tag = matsuri_bridge::omakase_arg_to_tag(arg)?;
    let slot = mt_slot(tag)?;

    let (cur_turn, cur_epoch) = frame_builder::peek_turn_fast();
    if cur_turn >= 0 {
        MT_PEEKED_TURN.store(cur_turn, Release);
        if cur_epoch > 0 {
            MT_PEEKED_EPOCH.store(cur_epoch, Release);
        }
        let mut turn_ok = MT_STATE.load(Acquire) == 1
            && MT_TURN.load(Acquire) == cur_turn
            && (cur_epoch <= 0 || MT_EPOCH_ID.load(Acquire) == cur_epoch);

        if !turn_ok {
            mt_notify_wake();

            let already_attempted = MT_ATTEMPTED_TURN.load(Acquire) == cur_turn
                && platform::now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Acquire)) < 1200;
            if matsuri_bridge::ready() && !already_attempted {
                MT_SYNC_WAITS.fetch_add(1, Relaxed);
                let budget = Duration::from_millis(matsuri_bridge::wait_budget_ms());
                let deadline = Instant::now() + budget;
                let (mu, cv) = mt_done_pair();
                if let Ok(mut guard) = mu.lock() {
                    loop {
                        if MT_TURN.load(Acquire) == cur_turn
                            && MT_STATE.load(Acquire) == 1
                            && (cur_epoch <= 0 || MT_EPOCH_ID.load(Acquire) == cur_epoch)
                        {
                            turn_ok = true;
                            break;
                        }
                        if MT_ATTEMPTED_TURN.load(Acquire) == cur_turn
                            && platform::now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Acquire))
                                < 1200
                        {
                            break;
                        }
                        let now_inst = Instant::now();
                        if now_inst >= deadline {
                            break;
                        }
                        let (g2, _) = cv
                            .wait_timeout(guard, deadline - now_inst)
                            .unwrap_or_else(|e| e.into_inner());
                        guard = g2;
                    }
                }
                if turn_ok {
                    MT_SYNC_HITS.fetch_add(1, Relaxed);
                }
            }

            if !turn_ok {
                MT_STALE_SKIPS.fetch_add(1, Relaxed);
                return None;
            }
        }
    } else if MT_STATE.load(Acquire) != 1 {
        return None;
    }

    let w = MT_W[slot].load(Acquire);
    if w < 0 {
        None
    } else {
        Some(w)
    }
}

pub fn matsuri_state_json() -> String {
    use Ordering::Relaxed;
    let names = [
        "速", "耐", "力", "根", "智", "稽1", "稽2", "稽3", "稽4", "稽5", "休", "友", "外", "保",
        "赛",
    ];
    let mut parts: Vec<String> = Vec::with_capacity(15);
    for i in 0..MT_W.len() {
        parts.push(format!(
            r#"{{"slot":"{}","w":{}}}"#,
            names[i],
            MT_W[i].load(Relaxed)
        ));
    }
    let err = MT_ERR
        .get_or_init(|| Mutex::new(String::new()))
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    format!(
        r#"{{"ok":true,"enabled":{},"observe_only":{},"state":{},"ready":{},"festa_live":{},"turn":{},"cur_turn":{},"epoch":{},"cur_epoch":{},"attempted_turn":{},"chosen_tag":{},"hits":{},"sync_waits":{},"sync_hits":{},"stale_skips":{},"last_ms":{},"weights":[{}],"last_error":"{}"}}"#,
        matsuri_bridge::is_enabled(),
        matsuri_bridge::is_observe_only(),
        MT_STATE.load(Relaxed),
        matsuri_bridge::ready(),
        MT_FESTA_LIVE.load(Relaxed),
        MT_TURN.load(Relaxed),
        MT_PEEKED_TURN.load(Relaxed),
        MT_EPOCH_ID.load(Relaxed),
        MT_PEEKED_EPOCH.load(Relaxed),
        MT_ATTEMPTED_TURN.load(Relaxed),
        MT_CHOSEN_TAG.load(Relaxed),
        MT_HITS.load(Relaxed),
        MT_SYNC_WAITS.load(Relaxed),
        MT_SYNC_HITS.load(Relaxed),
        MT_STALE_SKIPS.load(Relaxed),
        MT_LAST_MS.load(Relaxed),
        parts.join(","),
        json_escape(&err)
    )
}

// =========================================================================
// Hook 1: SingleModeAutoPlayWeightRepositoryBase.GetBaseWeight(this, cmdId, mi) -> i32
// =========================================================================

static WB_HITS: AtomicU64 = AtomicU64::new(0);
static WB_ERR: AtomicU64 = AtomicU64::new(0);
static WB_ADDR: AtomicU64 = AtomicU64::new(0);
static WB_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Last 16 calls: `[arg, orig, returned]` triples (48 slots).
static WB_LOG: [AtomicI64; 48] = {
    const INIT: AtomicI64 = AtomicI64::new(-999);
    [INIT; 48]
};

extern "C" fn get_base_weight_hook(
    this: *mut c_void,
    arg0: i32,
    method_info: *const c_void,
) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        use Ordering::Relaxed;
        let n = WB_HITS.fetch_add(1, Relaxed);
        let trampoline = interceptor_get_trampoline(get_base_weight_hook as *const () as usize);
        if trampoline == 0 {
            WB_ERR.fetch_add(1, Relaxed);
            return 0i32;
        }
        type FnType = unsafe extern "C" fn(*mut c_void, i32, *const c_void) -> i32;
        let original: FnType = std::mem::transmute(trampoline);
        let orig = original(this, arg0, method_info);
        let slot = (n as usize % 16) * 3;

        // 1) Manual debug override file (highest priority unless observe_only)
        if !matsuri_bridge::is_observe_only() {
            if let Some(ov) = matsuri_bridge::weight_override_lookup(arg0) {
                WB_LOG[slot].store(arg0 as i64, Relaxed);
                WB_LOG[slot + 1].store(orig as i64, Relaxed);
                WB_LOG[slot + 2].store(ov as i64, Relaxed);
                return ov;
            }
        }

        // 2) Matsuri 15-slot closed-loop takeover
        let ai_w = mt_weight_for_arg(arg0);
        if let Some(v) = ai_w {
            if !matsuri_bridge::is_observe_only() {
                MT_HITS.fetch_add(1, Relaxed);
                WB_LOG[slot].store(arg0 as i64, Relaxed);
                WB_LOG[slot + 1].store(orig as i64, Relaxed);
                WB_LOG[slot + 2].store(v as i64, Relaxed);
                return v;
            }
        }

        WB_LOG[slot].store(arg0 as i64, Relaxed);
        WB_LOG[slot + 1].store(orig as i64, Relaxed);
        WB_LOG[slot + 2].store(orig as i64, Relaxed);
        orig
    }))
    .unwrap_or(0)
}

pub fn weight_calls_json() -> String {
    use Ordering::Relaxed;
    let pairs: Vec<String> = (0..16)
        .map(|i| {
            let a = WB_LOG[i * 3].load(Relaxed);
            let o = WB_LOG[i * 3 + 1].load(Relaxed);
            let r = WB_LOG[i * 3 + 2].load(Relaxed);
            format!(r#"{{"arg":{a},"orig":{o},"ret":{r}}}"#)
        })
        .collect();
    format!(
        r#"{{"ok":true,"installed":{},"addr":"0x{:x}","hits":{},"trampoline_miss":{},"recent":[{}]}}"#,
        WB_INSTALLED.load(Relaxed),
        WB_ADDR.load(Relaxed),
        WB_HITS.load(Relaxed),
        WB_ERR.load(Relaxed),
        pairs.join(",")
    )
}

/// Stage 1 check: compare `MethodInfo+0` vs Hachimi `il2cpp_get_method_addr`.
pub unsafe fn entry_check_json() -> String {
    if il2cpp::is_shutting_down() {
        return r#"{"ok":false,"error":"shutting_down"}"#.to_string();
    }
    let image = get_image();
    if image.is_null() {
        return r#"{"ok":false,"error":"image_null"}"#.to_string();
    }
    let cls = find_class_any(image, "SingleModeAutoPlayWeightRepositoryBase");
    if cls.is_null() {
        return r#"{"ok":false,"error":"class_not_found"}"#.to_string();
    }
    let exact = find_method_entry_exact(cls, "GetBaseWeight", 1)
        .map(|(a, _)| a)
        .unwrap_or(0);
    let via_hachimi = get_method_addr_hachimi(cls, "GetBaseWeight", 1);
    format!(
        r#"{{"ok":true,"class":"SingleModeAutoPlayWeightRepositoryBase","method":"GetBaseWeight","method_info_ptr":"0x{:x}","hachimi_addr":"0x{:x}","match":{},"hooked_addr":"0x{:x}"}}"#,
        exact,
        via_hachimi,
        exact != 0 && exact == via_hachimi,
        WB_ADDR.load(Ordering::Relaxed)
    )
}

// =========================================================================
// Hook 2: StoryManager.SetStory(this, storyId, p2, p3, p4, p5, p6)
// =========================================================================

static EVENT_STORY_ID: AtomicI32 = AtomicI32::new(0);
static STORY_SET_INSTALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn story_set_hook_handler(
    this: *mut c_void,
    story_id: i32,
    p2: usize,
    p3: usize,
    p4: usize,
    p5: usize,
    p6: usize,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        if !this.is_null() && story_id > 0 {
            let prev = EVENT_STORY_ID.swap(story_id, Ordering::AcqRel);
            if prev != story_id {
                ura_log(4, &format!("story_set: story_id={story_id}"));
            }
        }
        let trampoline = interceptor_get_trampoline(story_set_hook_handler as *const () as usize);
        if trampoline == 0 {
            return;
        }
        type FnSetStory =
            unsafe extern "C" fn(*mut c_void, i32, usize, usize, usize, usize, usize);
        let original: FnSetStory = std::mem::transmute(trampoline);
        original(this, story_id, p2, p3, p4, p5, p6);
    }));
}

// =========================================================================
// Hook 3: AttachAdviceAutoPlayProxy.OnClickDecide(proxy, method_info)
// Hook 4: FusionAdviceAutoPlayProxy.AutoFusionAdvice(proxy, method_info)
// Hook 5: StoryViewProxy.TryChoice(proxy, index, method_info) -> bool
// =========================================================================

static VM_ATTACH_DETACH_ALL_ADDR: AtomicUsize = AtomicUsize::new(0);
static VM_ATTACH_DETACH_ALL_MI: AtomicUsize = AtomicUsize::new(0);
static VM_ATTACH_QUICK_ADDR: AtomicUsize = AtomicUsize::new(0);
static VM_ATTACH_QUICK_MI: AtomicUsize = AtomicUsize::new(0);
static VC_ATTACH_UPDATE_VIEW_ADDR: AtomicUsize = AtomicUsize::new(0);
static VC_ATTACH_UPDATE_VIEW_MI: AtomicUsize = AtomicUsize::new(0);

static VM_FUSION_RESET_ADDR: AtomicUsize = AtomicUsize::new(0);
static VM_FUSION_RESET_MI: AtomicUsize = AtomicUsize::new(0);
static VM_FUSION_UPDATE_ADDR: AtomicUsize = AtomicUsize::new(0);
static VM_FUSION_UPDATE_MI: AtomicUsize = AtomicUsize::new(0);
static VC_FUSION_UPDATE_VIEW_ADDR: AtomicUsize = AtomicUsize::new(0);
static VC_FUSION_UPDATE_VIEW_MI: AtomicUsize = AtomicUsize::new(0);

static PROXY_GET_CHOICE_NUM_ADDR: AtomicUsize = AtomicUsize::new(0);
static PROXY_GET_CHOICE_NUM_MI: AtomicUsize = AtomicUsize::new(0);

static ADVICE_OVERRIDE_HITS: AtomicU64 = AtomicU64::new(0);
static ADVICE_LAST_EPOCH: AtomicI32 = AtomicI32::new(-1);
static ADVICE_LAST_WINDOW: AtomicI32 = AtomicI32::new(-1);
static FUSION_OVERRIDE_HITS: AtomicU64 = AtomicU64::new(0);
static EVENT_OVERRIDE_HITS: AtomicU64 = AtomicU64::new(0);

fn snap_to_advice_window(turn: i32) -> i32 {
    const WINDOWS: [i32; 6] = [2, 11, 23, 35, 47, 59];
    let mut best = WINDOWS[0];
    let mut best_diff = (turn - best).abs();
    for &w in &WINDOWS[1..] {
        let d = (turn - w).abs();
        if d < best_diff {
            best = w;
            best_diff = d;
        }
    }
    best
}

extern "C" fn festa_attach_advice_hook_handler(proxy: *mut c_void, method_info: *const c_void) {
    let trampoline =
        interceptor_get_trampoline(festa_attach_advice_hook_handler as *const () as usize);
    if trampoline == 0 {
        ura_log(1, "festa_attach_advice: trampoline not found");
        return;
    }
    type FnOnClickDecide = unsafe extern "C" fn(*mut c_void, *const c_void);
    let original: FnOnClickDecide = unsafe { std::mem::transmute(trampoline) };

    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        if !matsuri_bridge::is_enabled()
            || matsuri_bridge::is_observe_only()
            || !is_valid_user_ptr(proxy)
            || !matsuri_bridge::ready()
        {
            return;
        }
        let detach_addr = VM_ATTACH_DETACH_ALL_ADDR.load(Ordering::Acquire);
        let quick_addr = VM_ATTACH_QUICK_ADDR.load(Ordering::Acquire);
        let update_view_addr = VC_ATTACH_UPDATE_VIEW_ADDR.load(Ordering::Acquire);
        if detach_addr == 0 || quick_addr == 0 || update_view_addr == 0 {
            return;
        }

        let off = offsets::get();
        let controller = read_ptr_at(proxy, off.attach_proxy_controller);
        if !is_valid_user_ptr(controller) {
            return;
        }
        let vm = read_ptr_at(controller, off.attach_vc_vm);
        if !is_valid_user_ptr(vm) {
            return;
        }
        let (cur_turn, cur_epoch) = frame_builder::peek_turn_fast();
        let vm_turn = read_int_at(vm, off.attach_vm_turn);
        let base_turn = if cur_turn >= 0 {
            cur_turn
        } else if vm_turn > 0 {
            vm_turn - 1
        } else {
            2
        };
        let snapped = snap_to_advice_window(base_turn);
        if cur_epoch > 0
            && ADVICE_LAST_EPOCH.load(Ordering::Acquire) == cur_epoch
            && ADVICE_LAST_WINDOW.load(Ordering::Acquire) == snapped
        {
            return;
        }

        let attach_ent = read_ptr_at(vm, off.attach_vm_entity);
        if !is_valid_user_ptr(attach_ent) {
            return;
        }
        let owned_list = read_ptr_at(attach_ent, off.attach_ent_owned_list);
        let entities = read_il2cpp_ref_seq(owned_list, 16);
        if entities.len() < 5 {
            return;
        }
        let mut owned: Vec<(*mut c_void, i32, i32)> = Vec::new();
        for ent in entities {
            let main_vo = read_ptr_at(ent, off.advice_ent_main_vo);
            let main_id = if is_valid_user_ptr(main_vo) {
                read_int_at(main_vo, off.advice_vo_id)
            } else {
                0
            };
            let fusion_vo = read_ptr_at(ent, off.advice_ent_fusion_vo);
            let fusion_id = if is_valid_user_ptr(fusion_vo) {
                read_int_at(fusion_vo, off.advice_vo_id)
            } else {
                0
            };
            if main_id > 0 || fusion_id > 0 {
                owned.push((ent, main_id, fusion_id));
            }
        }
        if owned.len() < 5 {
            return;
        }

        let frame = frame_builder::build_matsuri_frame_ex("special", 51, Some(snapped), None, None);
        if frame.is_empty() || frame.contains("\"error\"") {
            return;
        }

        let t0 = Instant::now();
        let want_ids = match matsuri_bridge::decide_advice(&frame) {
            Ok(ids) => ids,
            Err(e) => {
                ura_log(3, &format!("festa_attach_advice: T{snapped} fallback native ({e})"));
                return;
            }
        };
        let adv_ms = t0.elapsed().as_millis();

        let mut matched: [*mut c_void; 5] = [std::ptr::null_mut(); 5];
        let mut used = vec![false; owned.len()];
        for (slot, &want) in want_ids.iter().enumerate() {
            let mut found = None;
            for (i, &(ent, main_id, fusion_id)) in owned.iter().enumerate() {
                if used[i] {
                    continue;
                }
                let eff_id = if fusion_id > 0 { fusion_id } else { main_id };
                if eff_id == want || main_id == want {
                    found = Some((i, ent));
                    break;
                }
            }
            if let Some((i, ent)) = found {
                used[i] = true;
                matched[slot] = ent;
            } else {
                ura_log(
                    2,
                    &format!("festa_attach_advice: T{snapped} unmatched want_id={want}, keeping native"),
                );
                return;
            }
        }

        type FnVoid0 = unsafe extern "C" fn(*mut c_void, *const c_void);
        type FnQuick = unsafe extern "C" fn(*mut c_void, i32, *mut c_void, *const c_void);
        let detach_fn: FnVoid0 = std::mem::transmute(detach_addr);
        let quick_fn: FnQuick = std::mem::transmute(quick_addr);
        let update_view_fn: FnVoid0 = std::mem::transmute(update_view_addr);

        detach_fn(vm, VM_ATTACH_DETACH_ALL_MI.load(Ordering::Acquire) as *const c_void);
        let q_mi = VM_ATTACH_QUICK_MI.load(Ordering::Acquire) as *const c_void;
        for (slot, &ent) in matched.iter().enumerate() {
            quick_fn(vm, (slot + 1) as i32, ent, q_mi);
        }
        update_view_fn(
            controller,
            VC_ATTACH_UPDATE_VIEW_MI.load(Ordering::Acquire) as *const c_void,
        );
        if cur_epoch > 0 {
            ADVICE_LAST_EPOCH.store(cur_epoch, Ordering::Release);
            ADVICE_LAST_WINDOW.store(snapped, Ordering::Release);
        }
        let hits = ADVICE_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed) + 1;
        ura_log(
            3,
            &format!("festa_attach_advice OVERRIDE #{hits}: T{snapped} want={want_ids:?} ({adv_ms}ms)"),
        );
    }));

    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        original(proxy, method_info);
    }));
}

extern "C" fn festa_fusion_advice_hook_handler(proxy: *mut c_void, method_info: *const c_void) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let trampoline =
            interceptor_get_trampoline(festa_fusion_advice_hook_handler as *const () as usize);
        if trampoline == 0 {
            ura_log(1, "festa_fusion_advice: trampoline not found");
            return;
        }
        type FnAutoFusion = unsafe extern "C" fn(*mut c_void, *const c_void);
        let original: FnAutoFusion = std::mem::transmute(trampoline);
        original(proxy, method_info);

        if !matsuri_bridge::is_enabled()
            || matsuri_bridge::is_observe_only()
            || !is_valid_user_ptr(proxy)
        {
            return;
        }
        let reset_addr = VM_FUSION_RESET_ADDR.load(Ordering::Acquire);
        let update_addr = VM_FUSION_UPDATE_ADDR.load(Ordering::Acquire);
        let update_view_addr = VC_FUSION_UPDATE_VIEW_ADDR.load(Ordering::Acquire);
        if reset_addr == 0 || update_addr == 0 || update_view_addr == 0 {
            return;
        }

        let off = offsets::get();
        let controller = read_ptr_at(proxy, off.fusion_proxy_vc);
        if !is_valid_user_ptr(controller) {
            return;
        }
        let vm = read_ptr_at(controller, off.fusion_vc_vm);
        if !is_valid_user_ptr(vm) {
            return;
        }

        let mut base_map: HashMap<i32, *mut c_void> = HashMap::new();
        let mut target_map: HashMap<i32, *mut c_void> = HashMap::new();

        let base_list = read_ptr_at(vm, off.fusion_vm_base_list);
        for ent in read_il2cpp_ref_seq(base_list, 16) {
            let vo = read_ptr_at(ent, off.advice_ent_main_vo);
            if is_valid_user_ptr(vo) {
                let id = read_int_at(vo, off.advice_vo_id);
                if (101..=599).contains(&id) {
                    base_map.insert(id, vo);
                }
            }
        }

        let target_list = read_ptr_at(vm, off.fusion_vm_target_list);
        for ent in read_il2cpp_ref_seq(target_list, 16) {
            for vo_off in [off.advice_ent_fusion_vo, off.advice_ent_main_vo] {
                let vo = read_ptr_at(ent, vo_off);
                if is_valid_user_ptr(vo) {
                    let id = read_int_at(vo, off.advice_vo_id);
                    if (601..=1099).contains(&id) {
                        target_map.insert(id, vo);
                    }
                }
            }
        }

        if target_map.is_empty() {
            let master_list = read_ptr_at(vm, off.fusion_vm_master_list);
            for vo in read_il2cpp_ref_seq(master_list, 32) {
                let id = read_int_at(vo, off.advice_vo_id);
                if (101..=599).contains(&id) {
                    base_map.entry(id).or_insert(vo);
                }
            }
        }

        if base_map.is_empty() || target_map.is_empty() {
            return;
        }

        let is_year3 = target_map.contains_key(&801)
            || target_map.contains_key(&901)
            || target_map.contains_key(&1001);
        let desired = matsuri_bridge::fusion_pairs(is_year3);

        let mut used_base: HashSet<i32> = HashSet::new();
        let mut plan: Vec<(i32, i32, *mut c_void, *mut c_void)> = Vec::new();
        for (want_base, want_target) in desired {
            let Some(&target_vo) = target_map.get(&want_target) else {
                continue;
            };
            let chosen_base = if base_map.contains_key(&want_base) && !used_base.contains(&want_base)
            {
                Some(want_base)
            } else {
                base_map
                    .keys()
                    .copied()
                    .filter(|b| !used_base.contains(b))
                    .min()
            };
            let Some(actual_base) = chosen_base else {
                return;
            };
            let Some(&base_vo) = base_map.get(&actual_base) else {
                return;
            };
            used_base.insert(actual_base);
            plan.push((actual_base, want_target, base_vo, target_vo));
        }

        if plan.len() != target_map.len() || plan.is_empty() {
            return;
        }

        type FnVoid0 = unsafe extern "C" fn(*mut c_void, *const c_void);
        type FnUpdateFusion =
            unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const c_void);
        let reset_fn: FnVoid0 = std::mem::transmute(reset_addr);
        let update_fn: FnUpdateFusion = std::mem::transmute(update_addr);
        let update_view_fn: FnVoid0 = std::mem::transmute(update_view_addr);

        reset_fn(vm, VM_FUSION_RESET_MI.load(Ordering::Acquire) as *const c_void);
        let u_mi = VM_FUSION_UPDATE_MI.load(Ordering::Acquire) as *const c_void;
        for &(_, _, base_vo, target_vo) in &plan {
            update_fn(vm, base_vo, target_vo, u_mi);
        }
        update_view_fn(
            controller,
            VC_FUSION_UPDATE_VIEW_MI.load(Ordering::Acquire) as *const c_void,
        );

        let desc = plan
            .iter()
            .map(|(b, t, _, _)| format!("{b}->{t}"))
            .collect::<Vec<_>>()
            .join(",");
        matsuri_bridge::record_fusion(desc.clone());
        let hits = FUSION_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed) + 1;
        ura_log(3, &format!("festa_fusion_advice OVERRIDE #{hits}: {desc}"));
    }));
}

extern "C" fn story_try_choice_hook_handler(
    proxy: *mut c_void,
    index: i32,
    method_info: *const c_void,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let trampoline =
            interceptor_get_trampoline(story_try_choice_hook_handler as *const () as usize);
        if trampoline == 0 {
            ura_log(1, "story_try_choice: trampoline not found");
            return false;
        }
        type FnTryChoice = unsafe extern "C" fn(*mut c_void, i32, *const c_void) -> bool;
        let original: FnTryChoice = std::mem::transmute(trampoline);

        let mut final_idx = index;
        if matsuri_bridge::is_enabled()
            && !matsuri_bridge::is_observe_only()
            && is_valid_user_ptr(proxy)
        {
            let story_id = EVENT_STORY_ID.load(Ordering::Acquire);
            let choice_num = {
                let get_num_addr = PROXY_GET_CHOICE_NUM_ADDR.load(Ordering::Acquire);
                if get_num_addr != 0 {
                    type FnGetNum = unsafe extern "C" fn(*mut c_void, *const c_void) -> i32;
                    let f: FnGetNum = std::mem::transmute(get_num_addr);
                    f(
                        proxy,
                        PROXY_GET_CHOICE_NUM_MI.load(Ordering::Acquire) as *const c_void,
                    )
                } else {
                    0
                }
            };
            if story_id > 0 && choice_num > 1 {
                // 骏大祭第3年10月6选1金技能事件（本番前のひと時）：固定选最下（吾妻）
                if story_id == 400015024 {
                    final_idx = choice_num - 1;
                    let (cur_turn, _) = frame_builder::peek_turn_fast();
                    matsuri_bridge::record_event_override(
                        cur_turn,
                        story_id,
                        final_idx as usize,
                        "fixed:azuma",
                    );
                    let hits = EVENT_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed) + 1;
                    ura_log(
                        3,
                        &format!(
                            "story_try_choice FIXED #{hits}: sid={story_id} orig={index} -> azuma={final_idx} (n={choice_num})"
                        ),
                    );
                } else if matsuri_bridge::ready() {
                    let story_json = frame_builder::build_live_story_json(story_id, choice_num, &[]);
                    let has_live_story = story_json.is_some();
                    let fr = frame_builder::build_matsuri_frame_ex(
                        "event",
                        1,
                        None,
                        Some(story_id),
                        story_json.as_deref(),
                    );
                    if !fr.is_empty() && !fr.contains("\"error\"") {
                        if let Ok(Some(chosen)) = matsuri_bridge::decide_event(&fr) {
                            let c = chosen as i32;
                            if c >= 0 && c < choice_num {
                                final_idx = c;
                                let hits = EVENT_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed) + 1;
                                ura_log(
                                    3,
                                    &format!(
                                        "story_try_choice OVERRIDE #{hits}: sid={story_id} live_reward={has_live_story} orig={index} -> ai={final_idx} (n={choice_num})"
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
        original(proxy, final_idx, method_info)
    }))
    .unwrap_or(false)
}

// =========================================================================
// Clean-exit hook: il2cpp_shutdown()
// =========================================================================

static SHUTDOWN_INSTALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn il2cpp_shutdown_hook() {
    il2cpp::mark_shutting_down();
    mt_notify_wake();
    // Wait briefly for any scoped background Il2CppAttachGuard to detach cleanly.
    let deadline = Instant::now() + Duration::from_millis(300);
    while il2cpp::attached_guard_count() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    ura_log(3, "il2cpp_shutdown: plugin threads detached, continuing clean exit");
    let trampoline = interceptor_get_trampoline(il2cpp_shutdown_hook as *const () as usize);
    if trampoline != 0 {
        unsafe {
            type FnShutdown = unsafe extern "C" fn();
            let original: FnShutdown = std::mem::transmute(trampoline);
            original();
        }
    }
}

// =========================================================================
// Unified idempotent hook installation (5 core hooks + clean shutdown)
// =========================================================================

pub unsafe fn install_core_hooks() -> bool {
    if HOOKS_INSTALLED.load(Ordering::Acquire) {
        return true;
    }
    if il2cpp::is_shutting_down() {
        return false;
    }
    let image = get_image();
    if image.is_null() {
        set_hook_status("boot", "waiting:umamusume_image_null");
        return false;
    }
    // Warm up dynamic PC field offsets now that umamusume.dll image is loaded.
    let _ = offsets::get();

    // 0) il2cpp_shutdown clean-exit hook
    if !SHUTDOWN_INSTALLED.load(Ordering::Acquire) {
        let sd_addr = resolve_il2cpp_symbol("il2cpp_shutdown") as usize;
        if sd_addr != 0 && interceptor_hook(sd_addr, il2cpp_shutdown_hook as *const () as usize) {
            SHUTDOWN_INSTALLED.store(true, Ordering::Release);
            set_hook_status("runtime.il2cpp_shutdown", &format!("hooked@0x{sd_addr:x}"));
        }
    }

    // 1) GetBaseWeight
    if !WB_INSTALLED.load(Ordering::Acquire) {
        let cls = find_class_any(image, "SingleModeAutoPlayWeightRepositoryBase");
        if !cls.is_null() {
            if let Some((addr, _)) = find_method_entry_exact(cls, "GetBaseWeight", 1) {
                WB_ADDR.store(addr as u64, Ordering::Release);
                if interceptor_hook(addr, get_base_weight_hook as *const () as usize) {
                    WB_INSTALLED.store(true, Ordering::Release);
                    set_hook_status("omakase.get_base_weight", &format!("hooked@0x{addr:x}"));
                    ura_log(3, &format!("hooked GetBaseWeight @ 0x{addr:x}"));
                } else {
                    set_hook_status("omakase.get_base_weight", "failed:interceptor_hook");
                }
            } else {
                set_hook_status("omakase.get_base_weight", "failed:method_not_found");
            }
        } else {
            set_hook_status("omakase.get_base_weight", "failed:class_not_found");
        }
    }

    // 2) StoryManager.SetStory(storyId, ...)
    if !STORY_SET_INSTALLED.load(Ordering::Acquire) {
        let cls = find_class(image, "Gallop", "StoryManager");
        if !cls.is_null() {
            let resolved = find_method_entry_exact(cls, "SetStory", 4)
                .or_else(|| find_method_entry_exact(cls, "SetStory", -1));
            if let Some((addr, _)) = resolved {
                if interceptor_hook(addr, story_set_hook_handler as *const () as usize) {
                    STORY_SET_INSTALLED.store(true, Ordering::Release);
                    set_hook_status("event.story_set", &format!("hooked@0x{addr:x}"));
                    ura_log(3, &format!("hooked StoryManager.SetStory @ 0x{addr:x}"));
                } else {
                    set_hook_status("event.story_set", "failed:interceptor_hook");
                }
            } else {
                set_hook_status("event.story_set", "failed:method_not_found");
            }
        } else {
            set_hook_status("event.story_set", "failed:class_not_found");
        }
    }

    // 3) AttachAdviceAutoPlayProxy.OnClickDecide
    let attach_vm = find_class(image, "Gallop", "SingleModeScenarioFestaAttachAdviceViewModel");
    let attach_vc = find_class(
        image,
        "Gallop",
        "SingleModeScenarioFestaAttachAdviceViewController",
    );
    if !attach_vm.is_null() {
        if let Some((a, mi)) = find_method_entry_exact(attach_vm, "DetachAllAdvice", 0) {
            VM_ATTACH_DETACH_ALL_ADDR.store(a, Ordering::Release);
            VM_ATTACH_DETACH_ALL_MI.store(mi as usize, Ordering::Release);
        }
        if let Some((a, mi)) = find_method_entry_exact(attach_vm, "UpdateAttachAdviceQuick", 2) {
            VM_ATTACH_QUICK_ADDR.store(a, Ordering::Release);
            VM_ATTACH_QUICK_MI.store(mi as usize, Ordering::Release);
        }
    }
    if !attach_vc.is_null() {
        if let Some((a, mi)) = find_method_entry_exact(attach_vc, "UpdateAttachAdviceView", 0) {
            VC_ATTACH_UPDATE_VIEW_ADDR.store(a, Ordering::Release);
            VC_ATTACH_UPDATE_VIEW_MI.store(mi as usize, Ordering::Release);
        }
    }
    let attach_proxy = find_class_exact(image, "AttachAdviceAutoPlayProxy");
    if !attach_proxy.is_null() {
        if let Some((addr, _)) = find_method_entry_exact(attach_proxy, "OnClickDecide", 0) {
            if interceptor_hook(addr, festa_attach_advice_hook_handler as *const () as usize) {
                set_hook_status(
                    "festa.attach_advice",
                    &format!(
                        "hooked@0x{addr:x} (d=0x{:x} q=0x{:x} v=0x{:x})",
                        VM_ATTACH_DETACH_ALL_ADDR.load(Ordering::Relaxed),
                        VM_ATTACH_QUICK_ADDR.load(Ordering::Relaxed),
                        VC_ATTACH_UPDATE_VIEW_ADDR.load(Ordering::Relaxed),
                    ),
                );
            } else {
                set_hook_status("festa.attach_advice", "failed:interceptor_hook");
            }
        } else {
            set_hook_status("festa.attach_advice", "failed:method_not_found");
        }
    } else {
        set_hook_status("festa.attach_advice", "failed:class_not_found");
    }

    // 4) FusionAdviceAutoPlayProxy.AutoFusionAdvice
    let fusion_vm = find_class(image, "Gallop", "SingleModeScenarioFestaFusionAdviceViewModel");
    let fusion_vc = find_class(
        image,
        "Gallop",
        "SingleModeScenarioFestaFusionAdviceViewController",
    );
    if !fusion_vm.is_null() {
        if let Some((a, mi)) =
            find_method_entry_exact(fusion_vm, "ResetAllFusionTargetAdviceVoList", 0)
        {
            VM_FUSION_RESET_ADDR.store(a, Ordering::Release);
            VM_FUSION_RESET_MI.store(mi as usize, Ordering::Release);
        }
        if let Some((a, mi)) =
            find_method_entry_exact(fusion_vm, "UpdateFusionTargetAdviceVoList", 2)
        {
            VM_FUSION_UPDATE_ADDR.store(a, Ordering::Release);
            VM_FUSION_UPDATE_MI.store(mi as usize, Ordering::Release);
        }
    }
    if !fusion_vc.is_null() {
        if let Some((a, mi)) =
            find_method_entry_exact(fusion_vc, "UpdateOnChangeFusionAdvice", 0)
        {
            VC_FUSION_UPDATE_VIEW_ADDR.store(a, Ordering::Release);
            VC_FUSION_UPDATE_VIEW_MI.store(mi as usize, Ordering::Release);
        }
    }
    let fusion_proxy = find_class_exact(image, "FusionAdviceAutoPlayProxy");
    if !fusion_proxy.is_null() {
        if let Some((addr, _)) = find_method_entry_exact(fusion_proxy, "AutoFusionAdvice", 0) {
            if interceptor_hook(addr, festa_fusion_advice_hook_handler as *const () as usize) {
                set_hook_status(
                    "festa.fusion_advice",
                    &format!(
                        "hooked@0x{addr:x} (r=0x{:x} u=0x{:x} v=0x{:x})",
                        VM_FUSION_RESET_ADDR.load(Ordering::Relaxed),
                        VM_FUSION_UPDATE_ADDR.load(Ordering::Relaxed),
                        VC_FUSION_UPDATE_VIEW_ADDR.load(Ordering::Relaxed),
                    ),
                );
            } else {
                set_hook_status("festa.fusion_advice", "failed:interceptor_hook");
            }
        } else {
            set_hook_status("festa.fusion_advice", "failed:method_not_found");
        }
    } else {
        set_hook_status("festa.fusion_advice", "failed:class_not_found");
    }

    // 5) StoryViewProxy.TryChoice(index) -> bool
    let story_proxy = find_class_exact(image, "StoryViewProxy");
    if !story_proxy.is_null() {
        if let Some((a, mi)) = find_method_entry_exact(story_proxy, "GetChoiceButtonNum", 0) {
            PROXY_GET_CHOICE_NUM_ADDR.store(a, Ordering::Release);
            PROXY_GET_CHOICE_NUM_MI.store(mi as usize, Ordering::Release);
        }
        if let Some((addr, _)) = find_method_entry_exact(story_proxy, "TryChoice", 1) {
            if interceptor_hook(addr, story_try_choice_hook_handler as *const () as usize) {
                set_hook_status(
                    "event.try_choice",
                    &format!(
                        "hooked@0x{addr:x} (num=0x{:x})",
                        PROXY_GET_CHOICE_NUM_ADDR.load(Ordering::Relaxed)
                    ),
                );
            } else {
                set_hook_status("event.try_choice", "failed:interceptor_hook");
            }
        } else {
            set_hook_status("event.try_choice", "failed:method_not_found");
        }
    } else {
        set_hook_status("event.try_choice", "failed:class_not_found");
    }

    let ok = WB_INSTALLED.load(Ordering::Acquire);
    if ok {
        HOOKS_INSTALLED.store(true, Ordering::Release);
        set_hook_status("boot", "ready");
        start_worker();
    }
    let _ = il2cpp::IL2CPP_ARRAY_LEN_OFF;
    ok
}
