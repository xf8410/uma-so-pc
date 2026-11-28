//! Reads live game memory via kernel-safe IL2CPP readers and constructs
//! `thisTurn.json`-compatible online frames for `matsuri-ai`.
//!
//! Full feature parity with Android `ci_patch14..19`:
//! - Real `WorkSingleModeScenarioFestaDataSet` (`acts`, `fusionId`, `persons`, `checkPoints`, `kensan`)
//! - Training facility levels (`TrainingLevelInfoArray`)
//! - Friend bond / `IsOuting` / `StoryStep` (`friend_stage`, `friend_outgoingUsed`)
//! - `raceHistory` (`_raceHistoryInfoList`) & `advice_pending` T2 guard
//! - Live `EventChoiceRewardDict` decoding for `baseGame.story`

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr;

use crate::il2cpp::{
    self, call_getter_ref, find_class, get_image, get_obj_class_name, get_singleton,
    read_inline_obscured_int_array, read_int_at, read_obscured_bool_at, read_obscured_int_at,
    read_ptr_at, seq_item, seq_len, IL2CPP_LIST_COUNT_OFF, IL2CPP_LIST_ITEMS_PTR_OFF,
};
use crate::offsets;
use crate::platform::{hex_encode, is_valid_user_ptr, safe_read_bytes, safe_read_i32, safe_read_ptr};

#[derive(Clone, Debug, Default)]
pub struct RunIdentity {
    pub uma: u32,
    pub cards: Vec<u32>,
    pub epoch_id: i32,
}

/// Fast zero-invoke `(turn_0based, single_mode_chara_id)` probe.
/// Safe to call from `GetBaseWeight` or worker thread (all reads go through `ReadProcessMemory`).
pub unsafe fn peek_turn_fast() -> (i32, i32) {
    if il2cpp::is_shutting_down() {
        return (-1, -1);
    }
    let image = get_image();
    if image.is_null() {
        return (-1, -1);
    }
    let off = offsets::get();
    let wdm_cls = find_class(image, "Gallop", "WorkDataManager");
    if wdm_cls.is_null() {
        return (-1, -1);
    }
    let wdm = get_singleton(wdm_cls);
    if !is_valid_user_ptr(wdm) {
        return (-1, -1);
    }
    let sm = read_ptr_at(wdm, off.wdm_single_mode);
    if !is_valid_user_ptr(sm) || !get_obj_class_name(sm).contains("WorkSingleModeData") {
        return (-1, -1);
    }
    let raw_turn = read_obscured_int_at(sm, off.sm_total_turn);
    if !(1..=200).contains(&raw_turn) {
        return (-1, -1);
    }
    let mut epoch_id = -1;
    let chara = read_ptr_at(sm, off.sm_character);
    if is_valid_user_ptr(chara) && get_obj_class_name(chara).contains("WorkSingleModeCharaData") {
        let cid = read_obscured_int_at(chara, off.chara_id);
        if cid > 0 {
            epoch_id = cid;
        }
    }
    (raw_turn - 1, epoch_id)
}

/// Helper: obtain `(WorkSingleModeData*, WorkSingleModeCharaData*, raw_turn)`.
unsafe fn get_active_sm_chara() -> Result<(*mut c_void, *mut c_void, i32), &'static str> {
    if il2cpp::is_shutting_down() {
        return Err("shutting_down");
    }
    let image = get_image();
    if image.is_null() {
        return Err("image_null");
    }
    let off = offsets::get();
    let wdm_cls = find_class(image, "Gallop", "WorkDataManager");
    if wdm_cls.is_null() {
        return Err("no_wdm_class");
    }
    let wdm = get_singleton(wdm_cls);
    if !is_valid_user_ptr(wdm) {
        return Err("no_wdm_inst");
    }
    let mut sm = read_ptr_at(wdm, off.wdm_single_mode);
    if !is_valid_user_ptr(sm) {
        sm = call_getter_ref(wdm_cls, wdm, "get_SingleMode");
    }
    if !is_valid_user_ptr(sm) {
        return Err("sm_null");
    }
    if !get_obj_class_name(sm).contains("WorkSingleModeData") {
        return Err("sm_class_mismatch");
    }
    let raw_turn = read_obscured_int_at(sm, off.sm_total_turn);
    if !(1..=200).contains(&raw_turn) {
        return Err("not_in_training");
    }
    let sm_cls = find_class(image, "Gallop", "WorkSingleModeData");
    let mut chara = read_ptr_at(sm, off.sm_character);
    if !is_valid_user_ptr(chara) && !sm_cls.is_null() {
        chara = call_getter_ref(sm_cls, sm, "get_Character");
    }
    if !is_valid_user_ptr(chara) {
        return Err("chara_null");
    }
    if !get_obj_class_name(chara).contains("WorkSingleModeCharaData") {
        return Err("chara_class_mismatch");
    }
    Ok((sm, chara, raw_turn))
}

pub unsafe fn read_identity() -> RunIdentity {
    let Ok((_, chara, _)) = get_active_sm_chara() else {
        return RunIdentity::default();
    };
    let off = offsets::get();
    let epoch_id = read_obscured_int_at(chara, off.chara_id);
    let uma_raw = read_obscured_int_at(chara, off.chara_card_id);
    let uma = if uma_raw > 0 { uma_raw as u32 } else { 0 };

    let mut cards_pos: Vec<(i32, u32)> = Vec::new();
    let eq_arr = read_ptr_at(chara, off.chara_equip_support_cards);
    if is_valid_user_ptr(eq_arr) {
        let n = seq_len(eq_arr);
        if n > 0 && n <= 16 {
            for i in 0..n.min(8) {
                let e = seq_item(eq_arr, i);
                if !is_valid_user_ptr(e) {
                    continue;
                }
                let pos = read_obscured_int_at(e, off.card_position);
                let sc = read_obscured_int_at(e, off.card_support_id);
                let lb = read_obscured_int_at(e, off.card_limit_break);
                if (1..=6).contains(&pos) && sc > 0 && (0..=4).contains(&lb) {
                    cards_pos.push((pos, (sc * 10 + lb) as u32));
                }
            }
        }
    }
    cards_pos.sort_by_key(|&(pos, _)| pos);
    let cards: Vec<u32> = cards_pos.into_iter().map(|(_, c)| c).collect();
    RunIdentity {
        uma,
        cards,
        epoch_id,
    }
}

pub unsafe fn deck_json() -> String {
    let id = read_identity();
    let cards_s = id
        .cards
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"ok":{},"uma":{},"epoch":{},"cards":[{}]}}"#,
        id.uma > 0 && id.cards.len() == 6,
        id.uma,
        id.epoch_id,
        cards_s
    )
}

/// Stage 0 diagnostic: dump raw bytes & decoded ObscuredInt values of EquipSupportCardArray.
pub unsafe fn deck_raw_json() -> String {
    let (_, chara, raw_turn) = match get_active_sm_chara() {
        Ok(v) => v,
        Err(e) => return format!(r#"{{"ok":false,"error":"{e}"}}"#),
    };
    let off = offsets::get();
    let uma = read_obscured_int_at(chara, off.chara_card_id);
    let sid = read_obscured_int_at(chara, off.chara_scenario_id);
    let eq_arr = read_ptr_at(chara, off.chara_equip_support_cards);
    if !is_valid_user_ptr(eq_arr) {
        return format!(
            r#"{{"ok":false,"error":"equip_arr_null","uma":{uma},"scenario":{sid},"raw_turn":{raw_turn}}}"#
        );
    }
    let n = seq_len(eq_arr).min(8);
    let mut rows = Vec::new();
    for i in 0..n {
        let e = seq_item(eq_arr, i);
        if !is_valid_user_ptr(e) {
            rows.push(format!(r#"{{"i":{i},"ptr":"0x0"}}"#));
            continue;
        }
        let mut raw = [0u8; 80];
        let _ = safe_read_bytes(e as usize, &mut raw);
        let pos = read_obscured_int_at(e, off.card_position);
        let sc = read_obscured_int_at(e, off.card_support_id);
        let lb = read_obscured_int_at(e, off.card_limit_break);
        rows.push(format!(
            r#"{{"i":{i},"ptr":"0x{:x}","class":"{}","pos":{pos},"card_id":{sc},"lb":{lb},"hex80":"{}"}}"#,
            e as usize,
            get_obj_class_name(e),
            hex_encode(&raw)
        ));
    }
    format!(
        r#"{{"ok":true,"uma":{uma},"scenario":{sid},"raw_turn":{raw_turn},"len":{n},"items":[{}]}}"#,
        rows.join(",")
    )
}

/// Convert game-memory displayed stat / limit (`ReviseOver1200`) to the unhalved
/// coordinate expected by upstream `umaai-matsuri` (`fiveStatus` / `fiveStatusLimit`):
/// `x > 1200 ? 2 * x - 1200 : x`.
#[inline]
fn unhalve_over_1200(x: i32) -> i32 {
    if x > 1200 {
        x.saturating_mul(2).saturating_sub(1200)
    } else {
        x
    }
}

pub unsafe fn build_matsuri_frame() -> String {
    build_matsuri_frame_ex("command", 1, None, None, None)
}

pub unsafe fn build_matsuri_frame_ex(
    source_override: &str,
    playing_state_override: i32,
    turn_override: Option<i32>,
    story_id_override: Option<i32>,
    story_json_override: Option<&str>,
) -> String {
    let (sm, chara, raw_turn) = match get_active_sm_chara() {
        Ok(v) => v,
        Err(e) => return format!(r#"{{"error":"{e}"}}"#),
    };
    let image = get_image();
    let off = offsets::get();
    let sm_cls = find_class(image, "Gallop", "WorkSingleModeData");
    let chara_cls = find_class(image, "Gallop", "WorkSingleModeCharaData");

    // ---- baseGame core stats ----
    let sm_chara_id = read_obscured_int_at(chara, off.chara_id);
    let sid = read_obscured_int_at(chara, off.chara_scenario_id);
    let uma_id = read_obscured_int_at(chara, off.chara_card_id);
    let vital = read_obscured_int_at(chara, off.chara_hp);
    let max_vital = read_obscured_int_at(chara, off.chara_max_hp);
    let f = [
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_speed)),
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_stamina)),
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_power)),
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_guts)),
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_wiz)),
    ];
    let lim = [
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_max_speed)),
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_max_stamina)),
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_max_power)),
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_max_guts)),
        unhalve_over_1200(read_obscured_int_at(chara, off.chara_max_wiz)),
    ];
    let skill_pt = read_obscured_int_at(chara, off.chara_skill_pt);
    let motivation = read_obscured_int_at(chara, off.chara_motivation);
    let turn = turn_override.unwrap_or(raw_turn - 1);

    let eff_arr = read_ptr_at(chara, off.chara_effect_ids);
    let eff_ids: Vec<i32> = if is_valid_user_ptr(eff_arr) {
        read_inline_obscured_int_array(eff_arr)
    } else {
        Vec::new()
    };
    let eff_json = eff_ids
        .iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let is_ill_real = eff_ids.iter().any(|&x| (1..=6).contains(&x));
    let is_qiezhe = eff_ids.contains(&7);
    let is_aijiao = eff_ids.contains(&8);
    let is_xiao_qie = eff_ids.contains(&40);
    let is_refresh_mind = eff_ids.contains(&32);
    let positive_thinking_count = eff_ids
        .iter()
        .filter(|&&x| matches!(x, 25 | 41 | 42))
        .count() as i32;
    let lucky_count = eff_ids.iter().filter(|&&x| x == 26).count() as i32;
    let failure_rate_bias: i32 = if eff_ids.contains(&6) {
        2
    } else if eff_ids.contains(&11) {
        -5
    } else if eff_ids.contains(&10) {
        -2
    } else {
        0
    };
    let assist_support_left = if eff_ids.contains(&47) { 1 } else { 0 };
    let fatigue_recovery = eff_ids.contains(&45);

    // ---- Total skill hint levels (_skillTipsList) ----
    let mut total_hints: i32 = 0;
    let tips_list = read_ptr_at(chara, off.chara_skill_tips);
    if is_valid_user_ptr(tips_list) {
        let tips_cnt = read_int_at(tips_list, IL2CPP_LIST_COUNT_OFF);
        let tips_items = read_ptr_at(tips_list, IL2CPP_LIST_ITEMS_PTR_OFF);
        if tips_cnt > 0 && tips_cnt < 512 && is_valid_user_ptr(tips_items) {
            for i in 0..(tips_cnt as usize) {
                let item = seq_item(tips_items, i);
                if !is_valid_user_ptr(item) {
                    continue;
                }
                let lv = read_obscured_int_at(item, off.skill_tips_level);
                if (1..=5).contains(&lv) {
                    total_hints += lv;
                }
            }
        }
    }

    // ---- ScenarioFesta -> DataSet ----
    let mut dataset_obj: *mut c_void = ptr::null_mut();
    if sid == 15 {
        let mut festa_obj = read_ptr_at(chara, off.chara_scenario_festa);
        let mut festa_ok = is_valid_user_ptr(festa_obj)
            && get_obj_class_name(festa_obj).contains("WorkSingleModeScenarioFesta");
        if !festa_ok && !chara_cls.is_null() {
            festa_obj = call_getter_ref(chara_cls, chara, "get_ScenarioFesta");
            festa_ok = is_valid_user_ptr(festa_obj)
                && get_obj_class_name(festa_obj).contains("WorkSingleModeScenarioFesta");
        }
        if festa_ok {
            let ds = read_ptr_at(festa_obj, off.festa_dataset);
            if is_valid_user_ptr(ds)
                && get_obj_class_name(ds).contains("WorkSingleModeScenarioFestaDataSet")
            {
                dataset_obj = ds;
            }
        }
    }

    // ---- 6 Support Cards ----
    let mut frame_cards: Vec<(i32, u32)> = Vec::new();
    let eq_arr = read_ptr_at(chara, off.chara_equip_support_cards);
    if is_valid_user_ptr(eq_arr) {
        let eq_n = seq_len(eq_arr);
        if eq_n > 0 && eq_n <= 16 {
            for i in 0..eq_n.min(8) {
                let e = seq_item(eq_arr, i);
                if !is_valid_user_ptr(e) {
                    continue;
                }
                let pos = read_obscured_int_at(e, off.card_position);
                let sc = read_obscured_int_at(e, off.card_support_id);
                let lb = read_obscured_int_at(e, off.card_limit_break);
                if (1..=6).contains(&pos) && sc > 0 && (0..=4).contains(&lb) {
                    frame_cards.push((pos, (sc * 10 + lb) as u32));
                }
            }
        }
    }
    frame_cards.sort_by_key(|&(pos, _)| pos);

    // ---- Identify deck friend card targetIds (charaId >= 9000) from FestaDataSet if live ----
    let mut festa_friend_pids: HashSet<i32> = HashSet::new();
    if is_valid_user_ptr(dataset_obj) {
        let fev_arr = read_ptr_at(dataset_obj, off.ds_eval_info_arr);
        if is_valid_user_ptr(fev_arr) {
            let fev_n = seq_len(fev_arr);
            if fev_n > 0 && fev_n <= 64 {
                for i in 0..fev_n {
                    let e = seq_item(fev_arr, i);
                    if !is_valid_user_ptr(e) {
                        continue;
                    }
                    let tid = read_obscured_int_at(e, off.fev_target_id);
                    let cid = read_obscured_int_at(e, off.fev_chara_id);
                    if (1..=6).contains(&tid) && cid >= 9000 {
                        festa_friend_pids.insert(tid);
                    }
                }
            }
        }
    }

    // ---- _evaluationList: bonds + friend stage/outings ----
    let mut bond_map: HashMap<i32, i32> = HashMap::new();
    let mut friend_stage: i32 = 0;
    let mut friend_outgoing_used: i32 = 0;
    let eval_list = read_ptr_at(chara, off.chara_evaluation_list);
    if is_valid_user_ptr(eval_list) {
        let eval_cnt = read_int_at(eval_list, IL2CPP_LIST_COUNT_OFF);
        let eval_items = read_ptr_at(eval_list, IL2CPP_LIST_ITEMS_PTR_OFF);
        if eval_cnt > 0 && eval_cnt < 500 && is_valid_user_ptr(eval_items) {
            for i in 0..(eval_cnt as usize) {
                let item = seq_item(eval_items, i);
                if !is_valid_user_ptr(item) {
                    continue;
                }
                let pid = read_obscured_int_at(item, off.eval_partner_id);
                let bond = read_obscured_int_at(item, off.eval_value);
                if pid > 0 && pid < 100_000 && (0..=100).contains(&bond) {
                    bond_map.insert(pid, bond);
                }
                if (1..=6).contains(&pid) {
                    let ev_cid = read_obscured_int_at(item, off.eval_chara_id);
                    let is_out = read_obscured_bool_at(item, off.eval_is_outing);
                    if ev_cid >= 9000 || is_out || festa_friend_pids.contains(&pid) {
                        let step = read_obscured_int_at(item, off.eval_story_step);
                        if (0..=10).contains(&step) {
                            friend_outgoing_used = step.clamp(0, 5);
                        }
                        friend_stage = if is_out {
                            2
                        } else if friend_outgoing_used >= 5 {
                            3
                        } else if bond > 30 {
                            1
                        } else {
                            0
                        };
                    }
                }
            }
        }
    }
    let yayoi_bond = *bond_map.get(&102).unwrap_or(&0);
    let reporter_bond = *bond_map.get(&103).unwrap_or(&0);

    // ---- HomeInfoData -> CommandInfoArray -> 5x5 personDistribution + tips ----
    let mut dist: [Vec<i32>; 5] = [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut tips_set: HashSet<i32> = HashSet::new();
    let mut home_info = read_ptr_at(sm, off.sm_home_info);
    if !is_valid_user_ptr(home_info) && !sm_cls.is_null() {
        home_info = call_getter_ref(sm_cls, sm, "get_HomeInfoData");
    }
    if is_valid_user_ptr(home_info) {
        let cmd_arr = read_ptr_at(home_info, off.home_command_info_array);
        if is_valid_user_ptr(cmd_arr) {
            let cmd_len = seq_len(cmd_arr);
            if cmd_len > 0 && cmd_len < 64 {
                for i in 0..cmd_len {
                    let ep = seq_item(cmd_arr, i);
                    if !is_valid_user_ptr(ep) {
                        continue;
                    }
                    let cid = read_obscured_int_at(ep, off.cmd_command_id);
                    let t_idx: Option<usize> = match cid {
                        101 | 601 | 1101 | 2101 | 5101 => Some(0),
                        105 | 602 | 1102 | 2102 | 5102 => Some(1),
                        102 | 603 | 1103 | 2103 | 5103 => Some(2),
                        103 | 604 | 1104 | 2104 | 5104 => Some(3),
                        106 | 605 | 1105 | 2105 | 5105 => Some(4),
                        _ => None,
                    };
                    let Some(idx) = t_idx else { continue };
                    let tips_arr = read_ptr_at(ep, off.cmd_tips_partners);
                    if is_valid_user_ptr(tips_arr) {
                        for tid in read_inline_obscured_int_array(tips_arr) {
                            if tid > 0 {
                                tips_set.insert(tid);
                            }
                        }
                    }
                    let tp_arr = read_ptr_at(ep, off.cmd_training_partners);
                    if is_valid_user_ptr(tp_arr) {
                        for pid in read_inline_obscured_int_array(tp_arr) {
                            let mapped = if (1..=6).contains(&pid) {
                                pid - 1
                            } else if pid == 102 {
                                6
                            } else if pid == 103 {
                                7
                            } else if pid >= 1000 {
                                pid
                            } else {
                                continue;
                            };
                            if !dist[idx].contains(&mapped) && dist[idx].len() < 5 {
                                dist[idx].push(mapped);
                            }
                        }
                    }
                }
            }
        }
    }

    let card_id_json = frame_cards
        .iter()
        .map(|(_, c)| c.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let persons_json = frame_cards
        .iter()
        .map(|&(pos, _)| {
            let bond = *bond_map.get(&pos).unwrap_or(&0);
            let is_hint = tips_set.contains(&pos);
            format!(
                r#"{{"personType":0,"charaId":0,"friendship":{},"isHint":{}}}"#,
                bond, is_hint
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let dist_json = dist
        .iter()
        .map(|row| {
            let mut padded = [-1i32; 5];
            for (j, &v) in row.iter().take(5).enumerate() {
                padded[j] = v;
            }
            format!(
                "[{},{},{},{},{}]",
                padded[0], padded[1], padded[2], padded[3], padded[4]
            )
        })
        .collect::<Vec<_>>()
        .join(",");

    // ---- Training facility levels ----
    let mut train_lv = [1i32; 5];
    let mut got_train_lv = false;
    let mut tl_arr = read_ptr_at(chara, off.chara_training_levels);
    if !is_valid_user_ptr(tl_arr) && !chara_cls.is_null() {
        tl_arr = call_getter_ref(chara_cls, chara, "get_TrainingLevelInfoArray");
    }
    if is_valid_user_ptr(tl_arr) {
        let tl_len = seq_len(tl_arr);
        if tl_len > 0 && tl_len < 64 {
            for i in 0..tl_len {
                let ep = seq_item(tl_arr, i);
                if !is_valid_user_ptr(ep) {
                    continue;
                }
                let cid = read_int_at(ep, off.tl_command_id);
                let lv = read_int_at(ep, off.tl_level);
                if !(1..=5).contains(&lv) {
                    continue;
                }
                let idx = match cid {
                    101 | 601 => Some(0),
                    105 | 602 => Some(1),
                    102 | 603 => Some(2),
                    103 | 604 => Some(3),
                    106 | 605 => Some(4),
                    _ => None,
                };
                if let Some(k) = idx {
                    train_lv[k] = lv;
                    got_train_lv = true;
                }
            }
        }
    }
    let tl_count = [
        (train_lv[0] - 1).clamp(0, 4) * 4,
        (train_lv[1] - 1).clamp(0, 4) * 4,
        (train_lv[2] - 1).clamp(0, 4) * 4,
        (train_lv[3] - 1).clamp(0, 4) * 4,
        (train_lv[4] - 1).clamp(0, 4) * 4,
    ];
    let tl_total_json = if got_train_lv {
        format!(
            "[{},{},{},{},{}]",
            train_lv[0], train_lv[1], train_lv[2], train_lv[3], train_lv[4]
        )
    } else {
        "null".to_string()
    };

    // ---- Race History (_raceHistoryInfoList) ----
    let mut race_history: Vec<i32> = Vec::new();
    let rh_list = read_ptr_at(sm, off.sm_race_history);
    if is_valid_user_ptr(rh_list) {
        let rh_cnt = read_int_at(rh_list, IL2CPP_LIST_COUNT_OFF);
        let rh_items = read_ptr_at(rh_list, IL2CPP_LIST_ITEMS_PTR_OFF);
        if rh_cnt > 0 && rh_cnt < 128 && is_valid_user_ptr(rh_items) {
            for i in 0..(rh_cnt as usize) {
                let item = seq_item(rh_items, i);
                if !is_valid_user_ptr(item) {
                    continue;
                }
                let raw_rh_turn = read_obscured_int_at(item, off.rh_turn);
                if (1..=78).contains(&raw_rh_turn) {
                    let t0 = raw_rh_turn - 1;
                    if !race_history.contains(&t0) {
                        race_history.push(t0);
                    }
                }
            }
        }
    }
    race_history.sort_unstable();
    let race_history_json = race_history
        .iter()
        .map(|t| t.to_string())
        .collect::<Vec<_>>()
        .join(",");

    let epoch_field = if sm_chara_id > 0 {
        format!(r#","single_mode_chara_id":{}"#, sm_chara_id)
    } else {
        String::new()
    };

    // ---- Real WorkSingleModeScenarioFestaDataSet ----
    let mut camp_remain: i32 = 0;
    let mut max_act_level: i32 = 10;
    let mut acts: Vec<String> = Vec::new();
    let mut acts_advice_nonzero: usize = 0;
    let mut festa_persons: Vec<String> = Vec::new();
    let mut check_points: Vec<String> = Vec::new();
    let mut kensan = [false; 5];
    let has_dataset = is_valid_user_ptr(dataset_obj);

    if has_dataset {
        let fi = read_ptr_at(dataset_obj, off.ds_festa_info);
        if is_valid_user_ptr(fi) {
            let cr = read_obscured_int_at(fi, off.fi_camp_remain);
            let mal = read_obscured_int_at(fi, off.fi_max_act_level);
            if (0..=10).contains(&cr) {
                camp_remain = cr;
            }
            if (1..=20).contains(&mal) {
                max_act_level = mal;
            }
        }

        let mut fusion_map: HashMap<i32, i32> = HashMap::new();
        let adv_arr = read_ptr_at(dataset_obj, off.ds_advice_info_arr);
        if is_valid_user_ptr(adv_arr) {
            let adv_n = seq_len(adv_arr);
            if adv_n > 0 && adv_n <= 32 {
                for i in 0..adv_n {
                    let e = seq_item(adv_arr, i);
                    if !is_valid_user_ptr(e) {
                        continue;
                    }
                    let aid = read_obscured_int_at(e, off.adv_id);
                    let fid = read_obscured_int_at(e, off.adv_fusion_id);
                    if aid > 0 && fid >= 0 {
                        fusion_map.insert(aid, fid);
                    }
                }
            }
        }

        let acts_arr = read_ptr_at(dataset_obj, off.ds_act_info_arr);
        if is_valid_user_ptr(acts_arr) {
            let acts_n = seq_len(acts_arr);
            if acts_n > 0 && acts_n <= 16 {
                for i in 0..acts_n.min(8) {
                    let e = seq_item(acts_arr, i);
                    if !is_valid_user_ptr(e) {
                        continue;
                    }
                    let act_type = read_obscured_int_at(e, off.act_type);
                    if !(1..=5).contains(&act_type) {
                        continue;
                    }
                    let gauge = read_obscured_int_at(e, off.act_gauge).clamp(0, 20);
                    let level = read_obscured_int_at(e, off.act_level).clamp(0, 20);
                    let need_gauge = read_obscured_int_at(e, off.act_need_gauge).clamp(1, 20);
                    let advice_id = read_obscured_int_at(e, off.act_advice_id);
                    if advice_id > 0 {
                        acts_advice_nonzero += 1;
                    }
                    let fusion_id = *fusion_map.get(&advice_id).unwrap_or(&0);
                    let outing_gain = read_obscured_int_at(e, off.act_outing_gain_lv).clamp(0, 5);
                    acts.push(format!(
                        r#"{{"actType":{},"gauge":{},"level":{},"needGauge":{},"adviceId":{},"fusionId":{},"outingGainLevel":{}}}"#,
                        act_type, gauge, level, need_gauge, advice_id, fusion_id, outing_gain
                    ));
                }
            }
        }

        let eval_arr = read_ptr_at(dataset_obj, off.ds_eval_info_arr);
        if is_valid_user_ptr(eval_arr) {
            let ev_n = seq_len(eval_arr);
            if ev_n > 0 && ev_n <= 64 {
                for i in 0..ev_n {
                    let e = seq_item(eval_arr, i);
                    if !is_valid_user_ptr(e) {
                        continue;
                    }
                    let tid = read_obscured_int_at(e, off.fev_target_id);
                    let cid = read_obscured_int_at(e, off.fev_chara_id);
                    let act_t = read_obscured_int_at(e, off.fev_act_type);
                    if !(1..=5).contains(&act_t) {
                        continue;
                    }
                    let origin = if (1..=6).contains(&tid) {
                        if cid >= 9000 {
                            continue;
                        }
                        "card"
                    } else if tid >= 1000 {
                        "guest"
                    } else {
                        continue;
                    };
                    festa_persons.push(format!(
                        r#"{{"targetId":{},"actType":{},"origin":"{}"}}"#,
                        tid, act_t, origin
                    ));
                }
            }
        }

        let cp_arr = read_ptr_at(dataset_obj, off.ds_checkpoint_arr);
        if is_valid_user_ptr(cp_arr) {
            let cp_n = seq_len(cp_arr);
            if cp_n > 0 && cp_n <= 16 {
                for i in 0..cp_n.min(8) {
                    let e = seq_item(cp_arr, i);
                    if !is_valid_user_ptr(e) {
                        continue;
                    }
                    let sched = read_obscured_int_at(e, off.cp_schedule_id);
                    let rtype = read_obscured_int_at(e, off.cp_result_type);
                    if (1..=3).contains(&sched) && (0..=3).contains(&rtype) {
                        check_points.push(format!(
                            r#"{{"scheduleId":{},"resultType":{}}}"#,
                            sched, rtype
                        ));
                    }
                }
            }
        }

        let cmds_arr = read_ptr_at(dataset_obj, off.ds_command_info_arr);
        if is_valid_user_ptr(cmds_arr) {
            let cmd_n = seq_len(cmds_arr);
            if cmd_n > 0 && cmd_n <= 32 {
                for i in 0..cmd_n.min(16) {
                    let e = seq_item(cmds_arr, i);
                    if !is_valid_user_ptr(e) {
                        continue;
                    }
                    let cid = read_obscured_int_at(e, off.fcmd_command_id);
                    let idx: Option<usize> = match cid {
                        101 | 601 | 5101 => Some(0),
                        105 | 602 | 5102 => Some(1),
                        102 | 603 | 5103 => Some(2),
                        103 | 604 | 5104 => Some(3),
                        106 | 605 | 5105 => Some(4),
                        _ => None,
                    };
                    if let Some(k) = idx {
                        if read_obscured_bool_at(e, off.fcmd_upper_event) {
                            kensan[k] = true;
                        }
                    }
                }
            }
        }
    }

    let advice_pending = has_dataset && !acts.is_empty() && turn >= 2 && acts_advice_nonzero == 0;
    let notes_json = if advice_pending {
        r#"["festa_dataset_live","advice_pending"]"#
    } else if has_dataset && !acts.is_empty() {
        r#"["festa_dataset_live"]"#
    } else {
        r#"["dataset_missing"]"#
    };

    let story_id_field = match story_id_override {
        Some(st_id) if st_id > 0 => format!(r#","storyId":{}"#, st_id),
        _ => String::new(),
    };
    let story_obj_field = match story_json_override {
        Some(sj) if !sj.is_empty() => format!(r#","story":{}"#, sj),
        _ => String::new(),
    };

    format!(
        r#"{{"festa":{{"acts":[{}],"maxActLevel":{},"campRemain":{},"assistSupportLeft":{},"fatigueRecovery":{},"trainLevelTotal":{},"kensan":[{},{},{},{},{}],"persons":[{}],"checkPoints":[{}]}},"baseGame":{{"scenarioId":{},"umaId":{},"turn":{},"vital":{},"maxVital":{},"motivation":{},"fiveStatus":[{},{},{},{},{}],"fiveStatusLimit":[{},{},{},{},{}],"skillPt":{},"skillScore":0,"totalHints":{},"trainLevelCount":[{},{},{},{},{}],"ptScoreRate":1.0,"failureRateBias":{},"isIll":{},"isQieZhe":{},"isXiaoQie":{},"isAiJiao":{},"PositiveThinkingCount":{},"isRefreshMind":{},"LuckyCount":{},"zhongMaBlueCount":[0,0,0,0,0],"isRacing":false,"cardId":[{}],"persons":[{}],"personDistribution":[{}],"lockedTrainingId":-1,"friendship_noncard_yayoi":{},"friendship_noncard_reporter":{},"friend_stage":{},"friend_outgoingUsed":{},"playing_state":{},"source":"{}","isAfterTraining":false,"raceHistory":[{}]{}{}{},"charaEffects":[{}],"training":{{}}}},"notes":{}}}"#,
        acts.join(","),
        max_act_level,
        camp_remain,
        assist_support_left,
        if fatigue_recovery { "true" } else { "false" },
        tl_total_json,
        kensan[0],
        kensan[1],
        kensan[2],
        kensan[3],
        kensan[4],
        festa_persons.join(","),
        check_points.join(","),
        sid,
        uma_id,
        turn,
        vital,
        max_vital,
        motivation,
        f[0],
        f[1],
        f[2],
        f[3],
        f[4],
        lim[0],
        lim[1],
        lim[2],
        lim[3],
        lim[4],
        skill_pt,
        total_hints,
        tl_count[0],
        tl_count[1],
        tl_count[2],
        tl_count[3],
        tl_count[4],
        failure_rate_bias,
        if is_ill_real { "true" } else { "false" },
        if is_qiezhe { "true" } else { "false" },
        if is_xiao_qie { "true" } else { "false" },
        if is_aijiao { "true" } else { "false" },
        positive_thinking_count,
        if is_refresh_mind { "true" } else { "false" },
        lucky_count,
        card_id_json,
        persons_json,
        dist_json,
        yayoi_bond,
        reporter_bond,
        friend_stage,
        friend_outgoing_used,
        playing_state_override,
        source_override,
        race_history_json,
        epoch_field,
        story_id_field,
        story_obj_field,
        eff_json,
        notes_json
    )
}

/// Decode `EventChoiceBranchReward` into 10-slot `StoryEffectValue`:
/// `[spd, sta, pow, guts, wiz, pt, hint_lv, vital, bond, mot]`.
unsafe fn decode_choice_branch_values(
    branch_obj: *const c_void,
    cur_stats: [i32; 5],
    is_ill: bool,
) -> Option<[i32; 10]> {
    if !is_valid_user_ptr(branch_obj) {
        return None;
    }
    let off = offsets::get();
    let gain_arr = read_ptr_at(branch_obj, off.ecbr_gain_param_arr);
    if !is_valid_user_ptr(gain_arr) {
        return None;
    }
    let n = seq_len(gain_arr);
    if n == 0 || n > 32 {
        return None;
    }
    let mut v = [0i32; 10];
    let mut recognized = false;
    for i in 0..n {
        let gp = seq_item(gain_arr, i);
        if !is_valid_user_ptr(gp) {
            continue;
        }
        let disp_id = read_obscured_int_at(gp, off.ecgp_display_id);
        let e0 = read_obscured_int_at(gp, off.ecgp_val0);
        let e1 = read_obscured_int_at(gp, off.ecgp_val1);
        let e2 = read_obscured_int_at(gp, off.ecgp_val2);
        if disp_id <= 0 || disp_id > 200 {
            continue;
        }
        recognized = true;
        match disp_id {
            1 | 2 => {
                let sign = if disp_id == 1 { 1 } else { -1 };
                let delta = sign * e1;
                match e0 {
                    1..=5 => v[(e0 - 1) as usize] += delta,
                    10 => v[7] += delta,
                    11 => v[7] += delta * 2,
                    20 => v[9] += delta,
                    30 => v[5] += delta,
                    51..=55 => v[(e0 - 51) as usize] += delta / 2,
                    _ => {}
                }
            }
            4 | 5 => v[8] += e1,
            35 | 36 => v[8] -= e1,
            27 => v[8] += e1.max(1) * e2,
            28 => v[8] += e0.max(1) * e1,
            29 => v[8] += e1,
            30 => v[8] += e0,
            6 | 58 => v[6] += e1.max(1),
            7 => v[6] += 5,
            8 => v[6] += 2,
            9 | 37 => match e0 {
                1..=6 => v[5] -= 90,
                10 => v[5] += 220,
                7 | 8 | 9 => v[5] += 80,
                _ => {}
            },
            10 | 15 | 16 => {
                if is_ill {
                    v[5] += 80;
                }
            }
            11 => v[5] += 120,
            13 => {
                for s in 0..5 {
                    v[s] += e0;
                }
            }
            14 | 34 => {
                let sign = if disp_id == 14 { 1 } else { -1 };
                let per = (sign * e0.clamp(1, 5) * e1) / 5;
                for s in 0..5 {
                    v[s] += per;
                }
            }
            19 | 20 => {
                let sign = if disp_id == 19 { 1 } else { -1 };
                let per = (sign * e0) / 5;
                for s in 0..5 {
                    v[s] += per;
                }
            }
            55 => v[5] -= e0,
            56 => {
                let mut best_i = 0usize;
                for s in 1..5 {
                    if cur_stats[s] > cur_stats[best_i] {
                        best_i = s;
                    }
                }
                v[best_i] += e0;
            }
            57 => {
                let mut min_i = 0usize;
                for s in 1..5 {
                    if cur_stats[s] < cur_stats[min_i] {
                        min_i = s;
                    }
                }
                v[min_i] += e0;
            }
            61 => v[5] += 110,
            63 => v[5] += 40,
            _ => {}
        }
    }
    if recognized {
        Some(v)
    } else {
        None
    }
}

/// Build `baseGame.story` JSON from `WorkSingleModeData.EventChoiceRewardDict`.
pub unsafe fn build_live_story_json(
    story_id: i32,
    choice_num: i32,
    gain_ids: &[i32],
) -> Option<String> {
    if story_id <= 0 || !(2..=6).contains(&choice_num) {
        return None;
    }
    let (sm, chara, _) = get_active_sm_chara().ok()?;
    let off = offsets::get();
    let cur_stats = [
        read_obscured_int_at(chara, off.chara_speed),
        read_obscured_int_at(chara, off.chara_stamina),
        read_obscured_int_at(chara, off.chara_power),
        read_obscured_int_at(chara, off.chara_guts),
        read_obscured_int_at(chara, off.chara_wiz),
    ];
    let eff_arr = read_ptr_at(chara, off.chara_effect_ids);
    let is_ill = is_valid_user_ptr(eff_arr)
        && read_inline_obscured_int_array(eff_arr)
            .iter()
            .any(|&x| (1..=6).contains(&x));

    let dict = read_ptr_at(sm, off.sm_event_choice_reward_dict);
    if !is_valid_user_ptr(dict) {
        return None;
    }
    let count = read_int_at(dict, 0x20);
    let entries = read_ptr_at(dict, 0x18);
    if count <= 0 || count > 32 || !is_valid_user_ptr(entries) {
        return None;
    }
    // Dictionary<ObscuredInt, EventChoiceReward> Entry stride = 0x28:
    // +0x00 hashCode(i32), +0x04 next(i32), +0x08 ObscuredInt(20B), +0x20 val(ptr)
    let mut reward_map: HashMap<i32, *mut c_void> = HashMap::new();
    let arr_len = seq_len(entries).min(64);
    let base = entries as usize;
    for i in 0..arr_len {
        let e_addr = base + 0x20 + i * 0x28;
        let Some(hash_code) = safe_read_i32(e_addr) else {
            continue;
        };
        if hash_code < 0 {
            continue;
        }
        let key_val = read_obscured_int_at(e_addr as *const c_void, 0x08);
        let Some(val_ptr) = safe_read_ptr(e_addr + 0x20) else {
            continue;
        };
        if !is_valid_user_ptr(val_ptr) {
            continue;
        }
        if !get_obj_class_name(val_ptr).contains("EventChoiceReward") {
            continue;
        }
        reward_map.insert(key_val, val_ptr);
    }
    if reward_map.len() < (choice_num as usize) {
        return None;
    }

    let use_one_based = (1..=choice_num).all(|k| reward_map.contains_key(&k));
    let use_zero_based = !use_one_based && (0..choice_num).all(|k| reward_map.contains_key(&k));
    let use_gain_id = !use_one_based
        && !use_zero_based
        && gain_ids.len() >= (choice_num as usize)
        && (0..(choice_num as usize)).all(|i| reward_map.contains_key(&gain_ids[i]));
    if !use_one_based && !use_zero_based && !use_gain_id {
        return None;
    }

    let mut choice_groups: Vec<String> = Vec::with_capacity(choice_num as usize);
    for idx in 0..(choice_num as usize) {
        let key = if use_one_based {
            (idx + 1) as i32
        } else if use_zero_based {
            idx as i32
        } else {
            gain_ids[idx]
        };
        let &rew_obj = reward_map.get(&key)?;
        let br_arr = read_ptr_at(rew_obj, off.ecr_branch_arr);
        if !is_valid_user_ptr(br_arr) {
            return None;
        }
        let br_len = seq_len(br_arr);
        if br_len == 0 || br_len > 8 {
            return None;
        }
        let ok_vals = decode_choice_branch_values(seq_item(br_arr, 0), cur_stats, is_ill)?;
        let ok_json = format!(
            r#"{{"Values":[{},{},{},{},{},{},{},{},{},{}]}}"#,
            ok_vals[0],
            ok_vals[1],
            ok_vals[2],
            ok_vals[3],
            ok_vals[4],
            ok_vals[5],
            ok_vals[6],
            ok_vals[7],
            ok_vals[8],
            ok_vals[9]
        );
        let fail_part = if br_len >= 2 {
            if let Some(ng_vals) =
                decode_choice_branch_values(seq_item(br_arr, 1), cur_stats, is_ill)
            {
                format!(
                    r#","FailedEffectValue":{{"Values":[{},{},{},{},{},{},{},{},{},{}]}}"#,
                    ng_vals[0],
                    ng_vals[1],
                    ng_vals[2],
                    ng_vals[3],
                    ng_vals[4],
                    ng_vals[5],
                    ng_vals[6],
                    ng_vals[7],
                    ng_vals[8],
                    ng_vals[9]
                )
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        choice_groups.push(format!(
            r#"[{{"Option":"{}","SuccessEffectValue":{}{}}}]"#,
            idx + 1,
            ok_json,
            fail_part
        ));
    }

    let _ = il2cpp::IL2CPP_PTR_SIZE;
    Some(format!(
        r#"{{"Id":{},"Choices":[{}]}}"#,
        story_id,
        choice_groups.join(",")
    ))
}
