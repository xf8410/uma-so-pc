//! Dynamic IL2CPP field offset resolver for PC `GameAssembly.dll`.
//!
//! Resolves every field offset via `il2cpp_class_get_fields` + `il2cpp_field_get_offset`
//! at runtime, falling back to verified 2.33.2 Android offsets only if metadata lookup fails.
//! Immune to `#if UNITY_STANDALONE_WIN` struct shifts and minor game updates.

use std::ffi::c_void;
use std::sync::OnceLock;

use crate::hachimi_api::ura_log;
use crate::il2cpp;
use crate::platform::json_escape;

#[derive(Clone, Debug)]
pub struct ResolvedField {
    pub label: &'static str,
    pub offset: i32,
    pub default_offset: i32,
    pub dynamic: bool,
}

#[derive(Clone, Debug)]
pub struct Offsets {
    // WorkDataManager
    pub wdm_single_mode: i32,

    // WorkSingleModeData
    pub sm_total_turn: i32,
    pub sm_character: i32,
    pub sm_home_info: i32,
    pub sm_race_history: i32,
    pub sm_event_choice_reward_dict: i32,

    // WorkSingleModeCharaData
    pub chara_id: i32,
    pub chara_card_id: i32,
    pub chara_equip_support_cards: i32,
    pub chara_hp: i32,
    pub chara_max_hp: i32,
    pub chara_speed: i32,
    pub chara_stamina: i32,
    pub chara_power: i32,
    pub chara_guts: i32,
    pub chara_wiz: i32,
    pub chara_max_speed: i32,
    pub chara_max_stamina: i32,
    pub chara_max_power: i32,
    pub chara_max_guts: i32,
    pub chara_max_wiz: i32,
    pub chara_scenario_id: i32,
    pub chara_skill_tips: i32,
    pub chara_skill_pt: i32,
    pub chara_training_levels: i32,
    pub chara_evaluation_list: i32,
    pub chara_motivation: i32,
    pub chara_effect_ids: i32,
    pub chara_scenario_festa: i32,

    // WorkSingleModeHomeInfoData
    pub home_command_info_array: i32,

    // SingleModeCommandInfoData
    pub cmd_command_id: i32,
    pub cmd_training_partners: i32,
    pub cmd_tips_partners: i32,

    // SingleModeEquipSupportCard
    pub card_position: i32,
    pub card_support_id: i32,
    pub card_limit_break: i32,

    // SingleModeEvaluation / EvaluationInfo
    pub eval_partner_id: i32,
    pub eval_value: i32,
    pub eval_is_outing: i32,
    pub eval_story_step: i32,
    pub eval_chara_id: i32,

    // TrainingLevelInfo element
    pub tl_command_id: i32,
    pub tl_level: i32,

    // WorkSingleModeCharaData::SkillTips
    pub skill_tips_level: i32,

    // RaceHistoryInfo
    pub rh_turn: i32,

    // WorkSingleModeScenarioFesta & DataSet
    pub festa_dataset: i32,
    pub ds_festa_info: i32,
    pub ds_command_info_arr: i32,
    pub ds_eval_info_arr: i32,
    pub ds_advice_info_arr: i32,
    pub ds_act_info_arr: i32,
    pub ds_checkpoint_arr: i32,

    // ObscuredSingleModeFesta*
    pub fi_camp_remain: i32,
    pub fi_max_act_level: i32,
    pub act_type: i32,
    pub act_gauge: i32,
    pub act_level: i32,
    pub act_need_gauge: i32,
    pub act_advice_id: i32,
    pub act_outing_gain_lv: i32,
    pub adv_id: i32,
    pub adv_fusion_id: i32,
    pub fev_target_id: i32,
    pub fev_chara_id: i32,
    pub fev_act_type: i32,
    pub cp_schedule_id: i32,
    pub cp_result_type: i32,
    pub fcmd_command_id: i32,
    pub fcmd_upper_event: i32,

    // EventChoiceReward chain
    pub ecr_branch_arr: i32,
    pub ecbr_gain_param_arr: i32,
    pub ecgp_display_id: i32,
    pub ecgp_val0: i32,
    pub ecgp_val1: i32,
    pub ecgp_val2: i32,

    // Advice Attach & Fusion UI proxies
    pub attach_proxy_controller: i32,
    pub attach_vc_vm: i32,
    pub attach_vm_entity: i32,
    pub attach_vm_turn: i32,
    pub attach_ent_owned_list: i32,
    pub advice_ent_main_vo: i32,
    pub advice_ent_fusion_vo: i32,
    pub advice_vo_id: i32,

    pub fusion_proxy_vc: i32,
    pub fusion_vc_vm: i32,
    pub fusion_vm_target_list: i32,
    pub fusion_vm_base_list: i32,
    pub fusion_vm_master_list: i32,

    pub details: Vec<ResolvedField>,
}

static OFFSETS: OnceLock<Offsets> = OnceLock::new();

pub unsafe fn get() -> &'static Offsets {
    OFFSETS.get_or_init(|| resolve_all())
}

#[allow(dead_code)]
pub fn peek() -> Option<&'static Offsets> {
    OFFSETS.get()
}

unsafe fn resolve_one(
    cls: *mut c_void,
    label: &'static str,
    names: &[&str],
    default_offset: i32,
    log_vec: &mut Vec<ResolvedField>,
) -> i32 {
    let found = il2cpp::find_field_offset(cls, names);
    let (offset, dynamic) = match found {
        Some(off) => (off, true),
        None => (default_offset, false),
    };
    if dynamic && offset != default_offset {
        ura_log(
            3,
            &format!(
                "offset shifted on PC: {label} android={default_offset} -> pc={offset} (0x{offset:x})"
            ),
        );
    }
    log_vec.push(ResolvedField {
        label,
        offset,
        default_offset,
        dynamic,
    });
    offset
}

unsafe fn resolve_all() -> Offsets {
    let img = il2cpp::get_image();
    let mut details = Vec::with_capacity(80);

    let cls = |name: &str| il2cpp::find_class_any(img, name);

    let c_wdm = cls("WorkDataManager");
    let c_sm = cls("WorkSingleModeData");
    let c_chara = cls("WorkSingleModeCharaData");
    let c_home = cls("WorkSingleModeHomeInfoData");
    let c_cmd = cls("SingleModeCommandInfoData");
    let mut c_card = il2cpp::find_nested_class(c_chara, "EquipSupportCard");
    if c_card.is_null() {
        c_card = cls("EquipSupportCard");
    }
    let mut c_eval = il2cpp::find_nested_class(c_chara, "Evaluation");
    if c_eval.is_null() {
        c_eval = cls("Evaluation");
    }
    let mut c_skill_tips = il2cpp::find_nested_class(c_chara, "SkillTips");
    if c_skill_tips.is_null() {
        c_skill_tips = cls("SkillTips");
    }
    let c_tl = cls("SingleModeTrainingLevelInfo");
    let c_rh = cls("RaceHistoryInfo");
    let c_festa = cls("WorkSingleModeScenarioFesta");
    let c_ds = cls("WorkSingleModeScenarioFestaDataSet");
    let c_fi = cls("ObscuredSingleModeFestaInfo");
    let c_act = cls("ObscuredSingleModeFestaActInfo");
    let c_adv = cls("ObscuredSingleModeFestaAdviceInfo");
    let c_fev = cls("ObscuredSingleModeFestaEvaluationInfo");
    let c_cp = cls("ObscuredSingleModeFestaCheckPointResult");
    let c_fcmd = cls("ObscuredSingleModeFestaCommandInfo");
    let c_ecr = cls("EventChoiceReward");
    let c_ecbr = cls("EventChoiceBranchReward");
    let c_ecgp = cls("EventChoiceRewardGainParam");
    let c_ap = cls("AttachAdviceAutoPlayProxy");
    let c_avc = cls("SingleModeScenarioFestaAttachAdviceViewController");
    let c_avm = cls("SingleModeScenarioFestaAttachAdviceViewModel");
    let c_ae = cls("AttachAdviceEntity");
    let c_ade = cls("AdviceEntity");
    let c_avo = cls("AdviceVO");
    let c_fp = cls("FusionAdviceAutoPlayProxy");
    let c_fvc = cls("SingleModeScenarioFestaFusionAdviceViewController");
    let c_fvm = cls("SingleModeScenarioFestaFusionAdviceViewModel");

    let o = Offsets {
        wdm_single_mode: resolve_one(c_wdm, "WorkDataManager.SingleMode", &["SingleMode", "_singleMode"], 96, &mut details),

        sm_total_turn: resolve_one(c_sm, "WorkSingleModeData._totalTurnNum", &["_totalTurnNum", "TotalTurnNum"], 68, &mut details),
        sm_character: resolve_one(c_sm, "WorkSingleModeData.Character", &["Character", "_character"], 88, &mut details),
        sm_home_info: resolve_one(c_sm, "WorkSingleModeData.HomeInfoData", &["HomeInfoData", "_homeInfoData"], 112, &mut details),
        sm_race_history: resolve_one(c_sm, "WorkSingleModeData._raceHistoryInfoList", &["_raceHistoryInfoList", "RaceHistoryInfoList"], 208, &mut details),
        sm_event_choice_reward_dict: resolve_one(c_sm, "WorkSingleModeData.EventChoiceRewardDict", &["EventChoiceRewardDict", "_eventChoiceRewardDict"], 440, &mut details),

        chara_id: resolve_one(c_chara, "CharaData._id", &["_id", "Id"], 16, &mut details),
        chara_card_id: resolve_one(c_chara, "CharaData._cardId", &["_cardId", "CardId"], 36, &mut details),
        chara_equip_support_cards: resolve_one(c_chara, "CharaData.EquipSupportCardArray", &["EquipSupportCardArray", "_equipSupportCardArray"], 160, &mut details),
        chara_hp: resolve_one(c_chara, "CharaData._hp", &["_hp", "Hp"], 208, &mut details),
        chara_max_hp: resolve_one(c_chara, "CharaData._maxHp", &["_maxHp", "MaxHp"], 228, &mut details),
        chara_speed: resolve_one(c_chara, "CharaData._speed", &["_speed", "Speed"], 248, &mut details),
        chara_stamina: resolve_one(c_chara, "CharaData._stamina", &["_stamina", "Stamina"], 268, &mut details),
        chara_power: resolve_one(c_chara, "CharaData._power", &["_power", "Power"], 288, &mut details),
        chara_guts: resolve_one(c_chara, "CharaData._guts", &["_guts", "Guts"], 308, &mut details),
        chara_wiz: resolve_one(c_chara, "CharaData._wiz", &["_wiz", "Wiz"], 328, &mut details),
        chara_max_speed: resolve_one(c_chara, "CharaData.MaxSpeed", &["MaxSpeed", "_maxSpeed"], 348, &mut details),
        chara_max_stamina: resolve_one(c_chara, "CharaData.MaxStamina", &["MaxStamina", "_maxStamina"], 368, &mut details),
        chara_max_power: resolve_one(c_chara, "CharaData.MaxPower", &["MaxPower", "_maxPower"], 388, &mut details),
        chara_max_guts: resolve_one(c_chara, "CharaData.MaxGuts", &["MaxGuts", "_maxGuts"], 408, &mut details),
        chara_max_wiz: resolve_one(c_chara, "CharaData.MaxWiz", &["MaxWiz", "_maxWiz"], 428, &mut details),
        chara_scenario_id: resolve_one(c_chara, "CharaData._scenarioId", &["_scenarioId", "ScenarioId"], 568, &mut details),
        chara_skill_tips: resolve_one(c_chara, "CharaData._skillTipsList", &["_skillTipsList", "SkillTipsList"], 696, &mut details),
        chara_skill_pt: resolve_one(c_chara, "CharaData.SkillPoint", &["SkillPoint", "_skillPoint"], 704, &mut details),
        chara_training_levels: resolve_one(c_chara, "CharaData.TrainingLevelInfoArray", &["TrainingLevelInfoArray", "_trainingLevelInfoArray"], 736, &mut details),
        chara_evaluation_list: resolve_one(c_chara, "CharaData._evaluationList", &["_evaluationList", "EvaluationList"], 1016, &mut details),
        chara_motivation: resolve_one(c_chara, "CharaData._motivation", &["_motivation", "Motivation"], 1056, &mut details),
        chara_effect_ids: resolve_one(c_chara, "CharaData._charaEffectIdArray", &["_charaEffectIdArray", "CharaEffectIdArray"], 1080, &mut details),
        chara_scenario_festa: resolve_one(c_chara, "CharaData.ScenarioFesta", &["ScenarioFesta", "_scenarioFesta"], 1232, &mut details),

        home_command_info_array: resolve_one(c_home, "HomeInfoData.CommandInfoArray", &["CommandInfoArray", "_commandInfoArray"], 16, &mut details),

        cmd_command_id: resolve_one(c_cmd, "CommandInfoData.CommandId", &["CommandId", "_commandId"], 36, &mut details),
        cmd_training_partners: resolve_one(c_cmd, "CommandInfoData.TrainingPartnerArray", &["TrainingPartnerArray", "_trainingPartnerArray"], 80, &mut details),
        cmd_tips_partners: resolve_one(c_cmd, "CommandInfoData.TipsEventPartnerArray", &["TipsEventPartnerArray", "_tipsEventPartnerArray"], 88, &mut details),

        card_position: resolve_one(c_card, "EquipSupportCard.position", &["Position", "position", "_position"], 16, &mut details),
        card_support_id: resolve_one(c_card, "EquipSupportCard.supportCardId", &["SupportCardId", "supportCardId", "_supportCardId"], 36, &mut details),
        card_limit_break: resolve_one(c_card, "EquipSupportCard.limitBreakCount", &["LimitBreakCount", "limitBreakCount", "_limitBreakCount"], 56, &mut details),

        eval_partner_id: resolve_one(c_eval, "Evaluation.TargetId", &["_targetId", "TargetId", "PartnerId", "TrainingPartnerId"], 16, &mut details),
        eval_value: resolve_one(c_eval, "Evaluation.Evaluation", &["_value", "Value", "Evaluation", "_evaluation"], 36, &mut details),
        eval_is_outing: resolve_one(c_eval, "Evaluation.IsOuting", &["_isOuting", "IsOuting"], 56, &mut details),
        eval_story_step: resolve_one(c_eval, "Evaluation.StoryStep", &["_storyStep", "StoryStep"], 68, &mut details),
        eval_chara_id: resolve_one(c_eval, "Evaluation.CharaId", &["_guestCharaId", "GuestCharaId", "CharaId", "_charaId"], 112, &mut details),

        tl_command_id: resolve_one(c_tl, "TrainingLevelInfo.CommandId", &["command_id", "CommandId", "commandId"], 16, &mut details),
        tl_level: resolve_one(c_tl, "TrainingLevelInfo.Level", &["level", "Level"], 20, &mut details),

        skill_tips_level: resolve_one(c_skill_tips, "SkillTips.Level", &["Level", "level", "_level"], 56, &mut details),

        rh_turn: resolve_one(c_rh, "RaceHistoryInfo._turn", &["_turn", "Turn"], 16, &mut details),

        festa_dataset: resolve_one(c_festa, "ScenarioFesta.DataSet", &["DataSet", "_dataSet"], 16, &mut details),
        ds_festa_info: resolve_one(c_ds, "FestaDataSet.FestaInfo", &["FestaInfo", "_festaInfo"], 16, &mut details),
        ds_command_info_arr: resolve_one(c_ds, "FestaDataSet.CommandInfoArray", &["CommandInfoArray"], 24, &mut details),
        ds_eval_info_arr: resolve_one(c_ds, "FestaDataSet.EvaluationInfoArray", &["EvaluationInfoArray"], 32, &mut details),
        ds_advice_info_arr: resolve_one(c_ds, "FestaDataSet.AdviceInfoArray", &["AdviceInfoArray"], 40, &mut details),
        ds_act_info_arr: resolve_one(c_ds, "FestaDataSet.ActInfoArray", &["ActInfoArray"], 48, &mut details),
        ds_checkpoint_arr: resolve_one(c_ds, "FestaDataSet.CheckPointResultArray", &["CheckPointResultArray"], 56, &mut details),

        fi_camp_remain: resolve_one(c_fi, "FestaInfo.SummerCampRemainTurnNum", &["SummerCampRemainTurnNum"], 16, &mut details),
        fi_max_act_level: resolve_one(c_fi, "FestaInfo.MaxActLevel", &["MaxActLevel"], 36, &mut details),

        act_type: resolve_one(c_act, "FestaActInfo.ActType", &["ActType"], 16, &mut details),
        act_gauge: resolve_one(c_act, "FestaActInfo.ActGauge", &["ActGauge"], 36, &mut details),
        act_level: resolve_one(c_act, "FestaActInfo.Level", &["Level"], 56, &mut details),
        act_need_gauge: resolve_one(c_act, "FestaActInfo.NeedActGauge", &["NeedActGauge"], 76, &mut details),
        act_advice_id: resolve_one(c_act, "FestaActInfo.AdviceId", &["AdviceId"], 116, &mut details),
        act_outing_gain_lv: resolve_one(c_act, "FestaActInfo.FriendOutingGainActLevel", &["FriendOutingGainActLevel"], 136, &mut details),

        adv_id: resolve_one(c_adv, "FestaAdviceInfo.AdviceId", &["AdviceId"], 16, &mut details),
        adv_fusion_id: resolve_one(c_adv, "FestaAdviceInfo.FusionAdviceId", &["FusionAdviceId"], 36, &mut details),

        fev_target_id: resolve_one(c_fev, "FestaEvalInfo.TargetId", &["TargetId"], 16, &mut details),
        fev_chara_id: resolve_one(c_fev, "FestaEvalInfo.CharaId", &["CharaId"], 36, &mut details),
        fev_act_type: resolve_one(c_fev, "FestaEvalInfo.ActType", &["ActType"], 56, &mut details),

        cp_schedule_id: resolve_one(c_cp, "FestaCheckPoint.ScheduleId", &["ScheduleId"], 16, &mut details),
        cp_result_type: resolve_one(c_cp, "FestaCheckPoint.ResultType", &["ResultType"], 36, &mut details),

        fcmd_command_id: resolve_one(c_fcmd, "FestaCommandInfo.CommandId", &["CommandId"], 36, &mut details),
        fcmd_upper_event: resolve_one(c_fcmd, "FestaCommandInfo.IsUpperTrainingEventOccurred", &["IsUpperTrainingEventOccurred"], 72, &mut details),

        ecr_branch_arr: resolve_one(c_ecr, "EventChoiceReward._branchRewardArray", &["_branchRewardArray", "BranchRewardArray"], 16, &mut details),
        ecbr_gain_param_arr: resolve_one(c_ecbr, "EventChoiceBranchReward._gainParamArray", &["_gainParamArray", "GainParamArray"], 16, &mut details),
        ecgp_display_id: resolve_one(c_ecgp, "EventChoiceRewardGainParam._displayId", &["_displayId", "DisplayId"], 16, &mut details),
        ecgp_val0: resolve_one(c_ecgp, "EventChoiceRewardGainParam._effectValue0", &["_effectValue0", "EffectValue0"], 36, &mut details),
        ecgp_val1: resolve_one(c_ecgp, "EventChoiceRewardGainParam._effectValue1", &["_effectValue1", "EffectValue1"], 56, &mut details),
        ecgp_val2: resolve_one(c_ecgp, "EventChoiceRewardGainParam._effectValue2", &["_effectValue2", "EffectValue2"], 76, &mut details),

        attach_proxy_controller: resolve_one(c_ap, "AttachProxy._controller", &["_controller", "_viewController"], 16, &mut details),
        attach_vc_vm: resolve_one(c_avc, "AttachVC._viewModel", &["_viewModel", "ViewModel"], 96, &mut details),
        attach_vm_entity: resolve_one(c_avm, "AttachVM.AttachAdviceEntity", &["AttachAdviceEntity", "_attachAdviceEntity"], 48, &mut details),
        attach_vm_turn: resolve_one(c_avm, "AttachVM.Turn", &["_currentTurn", "Turn", "_turn", "CurrentTurn"], 88, &mut details),
        attach_ent_owned_list: resolve_one(c_ae, "AttachAdviceEntity.OwnedAdviceEntityList", &["OwnedAdviceEntityList"], 16, &mut details),
        advice_ent_main_vo: resolve_one(c_ade, "AdviceEntity.MainAdviceVO", &["MainAdviceVO"], 16, &mut details),
        advice_ent_fusion_vo: resolve_one(c_ade, "AdviceEntity.FusionAdviceVO", &["FusionAdviceVO"], 24, &mut details),
        advice_vo_id: resolve_one(c_avo, "AdviceVO.AdviceId", &["AdviceId"], 16, &mut details),

        fusion_proxy_vc: resolve_one(c_fp, "FusionProxy._viewController", &["_viewController", "_controller"], 16, &mut details),
        fusion_vc_vm: resolve_one(c_fvc, "FusionVC._viewModel", &["_viewModel", "ViewModel"], 48, &mut details),
        fusion_vm_target_list: resolve_one(c_fvm, "FusionVM.FusionTargetAdviceEntityList", &["FusionTargetAdviceEntityList"], 32, &mut details),
        fusion_vm_base_list: resolve_one(c_fvm, "FusionVM.FusionBaseAdviceEntityList", &["FusionBaseAdviceEntityList"], 40, &mut details),
        fusion_vm_master_list: resolve_one(c_fvm, "FusionVM.MasterAdviceVoList", &["MasterAdviceVoList"], 48, &mut details),

        details,
    };

    let dyn_cnt = o.details.iter().filter(|d| d.dynamic).count();
    let shifted_cnt = o
        .details
        .iter()
        .filter(|d| d.dynamic && d.offset != d.default_offset)
        .count();
    ura_log(
        3,
        &format!(
            "offsets resolved: {}/{} dynamic from IL2CPP ({} shifted vs Android 2.33.2)",
            dyn_cnt,
            o.details.len(),
            shifted_cnt
        ),
    );
    o
}

pub unsafe fn offsets_json() -> String {
    let o = get();
    let dyn_cnt = o.details.iter().filter(|d| d.dynamic).count();
    let shifted_cnt = o
        .details
        .iter()
        .filter(|d| d.dynamic && d.offset != d.default_offset)
        .count();
    let items: Vec<String> = o
        .details
        .iter()
        .map(|d| {
            format!(
                r#"{{"field":"{}","offset":{},"default":{},"dynamic":{},"shifted":{}}}"#,
                json_escape(d.label),
                d.offset,
                d.default_offset,
                d.dynamic,
                d.dynamic && d.offset != d.default_offset
            )
        })
        .collect();
    format!(
        r#"{{"ok":true,"total":{},"dynamic":{},"shifted":{},"fields":[{}]}}"#,
        o.details.len(),
        dyn_cnt,
        shifted_cnt,
        items.join(",")
    )
}
