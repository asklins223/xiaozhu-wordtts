use std::collections::{BTreeMap, HashMap};

use wordtts_protocol::{
    EntryKind, InputUnitState, InputUnitStatus, Job, SystemInputPlan, SystemInputState,
};

use crate::error::ServiceError;

pub(in crate::system_input) fn align_paper_hashes(
    job: &Job,
    plan: &SystemInputPlan,
    previous: &mut SystemInputState,
) -> anyhow::Result<()> {
    let audio: HashMap<_, _> = job
        .audio
        .iter()
        .map(|clip| (clip.segment_id, (clip.sha256.as_deref(), clip.bytes)))
        .collect();
    for unit in &plan.units {
        let Some(stored) = previous.plan.unit_payloads.get_mut(&unit.id) else {
            continue;
        };
        let canonical = &plan.unit_payloads[&unit.id];
        if stored == canonical {
            continue;
        }
        let Some(target) = plan.paper_target(unit) else {
            continue;
        };
        // Earlier workspace builds could hash the target in struct field order.
        // Accept that hash only if the current target and audio reproduce it exactly.
        let clips: Vec<_> = unit.segment_ids.iter().map(|id| audio.get(id)).collect();
        let ordered = serde_json::to_vec(&(EntryKind::Paper, unit, target, clips))?;
        if *stored == super::hash_bytes(&ordered) {
            stored.clone_from(canonical);
        }
    }
    Ok(())
}

pub(in crate::system_input) fn units(
    plan: &SystemInputPlan,
    previous: Option<&SystemInputState>,
) -> Result<Vec<InputUnitState>, ServiceError> {
    let mut old = previous
        .into_iter()
        .flat_map(|state| &state.units)
        .map(|unit| (unit.unit.id.as_str(), unit))
        .collect::<BTreeMap<_, _>>();
    let mut result = Vec::new();
    for entry in &plan.units {
        let former = old.remove(entry.id.as_str());
        let mut unit = former.cloned().unwrap_or_else(|| InputUnitState {
            unit: entry.clone(),
            status: InputUnitStatus::Pending,
            attempts: 0,
            error: None,
            observed_record_id: None,
            receipt: None,
            external_draft: false,
        });
        unit.unit = entry.clone();
        if let (Some(former), Some(previous)) = (former, previous) {
            if !same_payload(plan, previous, &entry.id) {
                if former.may_have_platform_record() {
                    if let Some(receipt) = &former.receipt {
                        unit.observed_record_id = Some(receipt.external_record_id.clone());
                    }
                    unit.external_draft = true;
                    unit.status = InputUnitStatus::NeedsReconcile;
                    unit.error = Some("录入内容或音频已变更，请核对原平台记录".into());
                } else if unit.status.can_attempt() {
                    unit.status = InputUnitStatus::Pending;
                    unit.attempts = 0;
                    unit.error = None;
                }
            }
        }
        result.push(unit);
    }
    if old.values().any(|unit| unit.may_have_platform_record()) {
        return Err(ServiceError::conflict(
            "新计划移除了可能已在平台保存的条目，请保留这些条目后再继续",
        ));
    }
    Ok(result)
}

pub(in crate::system_input) fn check_paper_revision(
    plan: &SystemInputPlan,
    previous: &SystemInputState,
) -> Result<(), ServiceError> {
    if let Some(unit) = previous.units.iter().find(|unit| {
        unit.may_have_platform_record() && !same_payload(plan, previous, &unit.unit.id)
    }) {
        let name = previous
            .plan
            .searchable_name(&unit.unit)
            .unwrap_or_else(|| unit.unit.title.as_str().into());
        return Err(ServiceError::conflict(format!(
            "「{name}」可能已保存到乐学，只能修改尚未提交的条目"
        )));
    }
    Ok(())
}

fn same_payload(plan: &SystemInputPlan, previous: &SystemInputState, unit_id: &str) -> bool {
    previous.plan.payload_hash == plan.payload_hash
        || previous
            .plan
            .unit_payloads
            .get(unit_id)
            .is_some_and(|hash| plan.unit_payloads.get(unit_id) == Some(hash))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{
        EntryKind, EntryReceipt, EntryUnit, InputRunStatus, SystemInputConfig, TextbookConfig,
    };

    #[test]
    fn keeps_receipts_for_unchanged_units_and_rechecks_the_changed_unit() {
        let entry = |id: &str| EntryUnit {
            id: id.into(),
            title: id.into(),
            group_path: Vec::new(),
            question_id: None,
            segment_ids: Vec::new(),
        };
        let mut plan = SystemInputPlan {
            kind: EntryKind::Textbook,
            config: SystemInputConfig::Textbook(TextbookConfig::default()),
            units: vec![entry("A"), entry("B")],
            audio_revision: 1,
            payload_hash: "original".into(),
            unit_payloads: BTreeMap::from([
                ("A".into(), "first".into()),
                ("B".into(), "second".into()),
            ]),
        };
        let mut confirmed = units(&plan, None).unwrap();
        for (index, unit) in confirmed.iter_mut().enumerate() {
            unit.status = InputUnitStatus::Confirmed;
            unit.receipt = Some(EntryReceipt {
                external_record_id: format!("record-{index}"),
                canonical_key: unit.unit.id.clone(),
                evidence_hash: unit.unit.id.clone(),
                verified_at: 1,
                manual: false,
            });
        }
        let previous = SystemInputState {
            version: 1,
            run_id: uuid::Uuid::new_v4(),
            status: InputRunStatus::Succeeded,
            plan: plan.clone(),
            units: confirmed,
        };
        plan.audio_revision = 2;
        plan.payload_hash = "updated".into();
        plan.unit_payloads.insert("B".into(), "new audio".into());
        let revised = units(&plan, Some(&previous)).unwrap();
        assert_eq!(revised[0].status, InputUnitStatus::Confirmed);
        assert_eq!(
            revised[0].receipt.as_ref().unwrap().external_record_id,
            "record-0"
        );
        assert_eq!(revised[1].status, InputUnitStatus::NeedsReconcile);
        assert_eq!(revised[1].observed_record_id.as_deref(), Some("record-1"));
        assert!(revised[1].external_draft);
        plan.units.pop();
        assert!(units(&plan, Some(&previous)).is_err());
    }
}
