use std::collections::BTreeMap;

use wordtts_protocol::{InputUnitState, InputUnitStatus, SystemInputPlan, SystemInputState};

use crate::error::ServiceError;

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
            let same = previous.plan.payload_hash == plan.payload_hash
                || previous
                    .plan
                    .unit_payloads
                    .get(&entry.id)
                    .is_some_and(|hash| plan.unit_payloads.get(&entry.id) == Some(hash));
            if !same && may_have_written(former) {
                if let Some(receipt) = &former.receipt {
                    unit.observed_record_id = Some(receipt.external_record_id.clone());
                }
                unit.external_draft = true;
                unit.status = InputUnitStatus::NeedsReconcile;
                unit.error = Some("录入内容或音频已变更，请核对原平台记录".into());
            }
        }
        result.push(unit);
    }
    if old.values().any(|unit| may_have_written(unit)) {
        return Err(ServiceError::conflict(
            "新计划移除了可能已在平台保存的条目，请保留这些条目后再继续",
        ));
    }
    Ok(result)
}

fn may_have_written(unit: &InputUnitState) -> bool {
    unit.receipt.is_some()
        || unit.observed_record_id.is_some()
        || matches!(
            unit.status,
            InputUnitStatus::Submitted
                | InputUnitStatus::NeedsReconcile
                | InputUnitStatus::Confirmed
        )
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
