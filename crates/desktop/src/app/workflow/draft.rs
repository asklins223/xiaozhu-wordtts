//! Three-way reconciliation. The server still checks the revision on every write.
//! Dependent identifiers and their display labels must always travel together.
use super::{
    AutomationState, SystemInputConfig as Config, Uuid,
    outbox::{Choice, Queue},
};
use wordtts_protocol::{
    PaperConfig, PaperEntryMode, TextbookClassification, TextbookConfig, TextbookUnitConfig,
};

#[derive(Debug, Default)]
pub(super) struct Differences {
    pub fields: Vec<String>,
    pub changed_again: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Resolution {
    Local,
    Server,
}

struct Merge {
    resolution: Resolution,
    differences: Differences,
}

impl Merge {
    fn pick_local<T: PartialEq>(
        &mut self,
        base: &T,
        local: &T,
        server: &T,
        describe: impl FnOnce() -> String,
    ) -> bool {
        if local == server || local == base {
            return false;
        }
        if server == base {
            return true;
        }
        self.differences.fields.push(describe());
        matches!(self.resolution, Resolution::Local)
    }

    fn field<T: PartialEq + Clone + std::fmt::Display>(
        &mut self,
        label: &str,
        base: &T,
        local: &T,
        server: &T,
    ) -> T {
        let chosen = if self.pick_local(base, local, server, || {
            format!("{label} · 本机「{local}」 / 服务器「{server}」")
        }) {
            local
        } else {
            server
        };
        chosen.clone()
    }

    fn paper(
        &mut self,
        base: &PaperConfig,
        local: &PaperConfig,
        server: &PaperConfig,
    ) -> PaperConfig {
        // Changing grade, province or mode can invalidate a template and its section names.
        let placement = |value: &PaperConfig| {
            let mut copy = value.clone();
            copy.name.clear();
            copy.year = 0;
            copy.answer_time_minutes = 0;
            copy
        };
        let selected = self.pick_local(
            &placement(base),
            &placement(local),
            &placement(server),
            || {
                format!(
                    "试卷分类、地区与模板 · 本机「{}」 / 服务器「{}」",
                    paper_location(local),
                    paper_location(server)
                )
            },
        );
        let mut output = if selected {
            local.clone()
        } else {
            server.clone()
        };
        output.name = self.field("试卷名称", &base.name, &local.name, &server.name);
        output.year = self.field("年份", &base.year, &local.year, &server.year);
        output.answer_time_minutes = self.field(
            "答题时长（分钟）",
            &base.answer_time_minutes,
            &local.answer_time_minutes,
            &server.answer_time_minutes,
        );
        output
    }

    fn textbook(
        &mut self,
        base: &TextbookConfig,
        local: &TextbookConfig,
        server: &TextbookConfig,
    ) -> TextbookConfig {
        let mut out = server.clone();
        if self.pick_local(
            &base.classification,
            &local.classification,
            &server.classification,
            || {
                format!(
                    "教材目录 · 本机「{}」 / 服务器「{}」",
                    catalog(&local.classification),
                    catalog(&server.classification)
                )
            },
        ) {
            out.classification = local.classification.clone();
        }
        for (index, ((b, l), s)) in base
            .units
            .iter()
            .zip(&local.units)
            .zip(&server.units)
            .enumerate()
        {
            let title = format!("第 {} 条", index + 1);
            let line = &mut out.units[index];
            let mut a = l.clone();
            let mut z = b.clone();
            let mut c = s.clone();
            for row in [&mut a, &mut z, &mut c] {
                row.name_en.clear();
                row.name_zh.clear();
            }
            if self.pick_local(&z, &a, &c, || {
                format!(
                    "{title} 位置与形式 · 本机「{}」 / 服务器「{}」",
                    lesson(l),
                    lesson(s)
                )
            }) {
                line.lesson = l.lesson.clone();
                line.form = l.form;
                line.classification = l.classification.clone();
            }
            line.name_zh = self.field(
                &format!("{title} 中文名"),
                &b.name_zh,
                &l.name_zh,
                &s.name_zh,
            );
            line.name_en = self.field(
                &format!("{title} 英文名"),
                &b.name_en,
                &l.name_en,
                &s.name_en,
            );
        }
        out
    }

    fn config(
        &mut self,
        base: Option<&Config>,
        local: &Config,
        server: Option<&Config>,
    ) -> Option<Config> {
        if server == Some(local) || base == Some(local) {
            return server.cloned();
        }
        if base == server {
            return Some(local.clone());
        }
        match (base, local, server) {
            (Some(Config::Paper(b)), Config::Paper(l), Some(Config::Paper(s))) => {
                Some(Config::Paper(self.paper(b, l, s)))
            }
            (Some(Config::Textbook(b)), Config::Textbook(l), Some(Config::Textbook(s)))
                if same_units(b, l) && same_units(b, s) =>
            {
                Some(Config::Textbook(self.textbook(b, l, s)))
            }
            _ => {
                self.differences
                    .fields
                    .push("缺少共同草稿或课文条目已变化，请选择要保留的整份配置。".into());
                match self.resolution {
                    Resolution::Local => Some(local.clone()),
                    Resolution::Server => server.cloned(),
                }
            }
        }
    }
}

fn same_units(a: &TextbookConfig, b: &TextbookConfig) -> bool {
    a.units
        .iter()
        .map(|u| &u.unit_id)
        .eq(b.units.iter().map(|u| &u.unit_id))
}

fn catalog(c: &TextbookClassification) -> String {
    [&c.version, &c.stage, &c.grade, &c.volume, &c.unit]
        .map(String::as_str)
        .join(" ")
}
fn lesson(row: &TextbookUnitConfig) -> String {
    format!(
        "{} {} {}",
        row.classification.as_ref().map(catalog).unwrap_or_default(),
        row.lesson,
        row.form.label()
    )
}
fn paper_location(c: &PaperConfig) -> String {
    let template = match &c.entry_mode {
        PaperEntryMode::Whole => c.template_name.clone(),
        PaperEntryMode::BySection { templates, names } => templates
            .iter()
            .map(|(id, t)| format!("{} {}", names.get(id).unwrap_or(id), t.label))
            .collect::<Vec<_>>()
            .join("、"),
    };
    format!(
        "{} {} {} {} {} {} {} {}",
        c.category.label(),
        c.province_label,
        c.city_label,
        c.district_labels.join("、"),
        c.stage_label,
        c.grade_label,
        c.paper_type_label.as_deref().unwrap_or_default(),
        template
    )
}

/// Replay only this job's pending input edits in order, preserving speech feedback
/// and the original queue when a human decision is required.
pub(super) fn rebase(
    queue: &mut Queue,
    job_id: Uuid,
    remote: &AutomationState,
    decision: Option<Resolution>,
) -> Result<AutomationState, Differences> {
    let mut merge = Merge {
        resolution: decision.unwrap_or(Resolution::Server),
        differences: Differences::default(),
    };
    let mut updated = remote.clone();
    let mut next = queue.clone();
    next.retain_mut(|(job, choice)| {
        if *job != job_id {
            return true;
        }
        let Choice::Input {
            base,
            request,
            attempts,
        } = choice
        else {
            return true;
        };
        let merged = merge.config(base.as_ref(), &request.config, updated.draft.as_ref());
        let Some(merged) = merged else { return false };
        // Explicitly confirming the suggested category is itself an edit.
        let confirms = request.field == "paper:category"
            && !updated.paper_category_confirmed
            && matches!((&request.config, &merged), (Config::Paper(l), Config::Paper(m)) if l.category == m.category);
        if Some(&merged) == updated.draft.as_ref() && !confirms {
            return false;
        }
        if *attempts >= 2 {
            merge.differences.changed_again = true;
        }
        *base = updated.draft.clone();
        request.config = merged;
        request.id = Uuid::new_v4();
        request.expected_revision = updated.draft_revision;
        *attempts = if decision.is_some() {
            0
        } else {
            attempts.saturating_add(1)
        };
        updated.draft_revision += 1;
        updated.draft = Some(request.config.clone());
        updated.paper_category_confirmed |= request.field == "paper:category";
        true
    });
    if decision.is_none()
        && (merge.differences.changed_again || !merge.differences.fields.is_empty())
    {
        return Err(merge.differences);
    }
    *queue = next;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{AutomationDraftRequest, PaperCategory, TextbookForm};

    fn paper(year: u16, minutes: u16) -> Config {
        Config::Paper(PaperConfig {
            name: "试卷".into(),
            category: PaperCategory::ListeningExam,
            entry_mode: Default::default(),
            province_id: "44".into(),
            province_label: "广东".into(),
            city_id: String::new(),
            city_label: String::new(),
            district_ids: vec![],
            district_labels: vec![],
            stage_id: String::new(),
            stage_label: String::new(),
            grade_id: String::new(),
            grade_label: String::new(),
            year,
            answer_time_minutes: minutes,
            template_id: "abc".into(),
            template_name: "综合".into(),
            paper_type_id: None,
            paper_type_label: None,
        })
    }
    fn edit(base: Config, config: Config) -> Choice {
        Choice::Input {
            base: Some(base),
            attempts: 0,
            request: AutomationDraftRequest {
                expected_revision: 1,
                id: Uuid::new_v4(),
                config,
                field: "paper:year".into(),
                shown_templates: vec![],
            },
        }
    }
    fn state(config: Config) -> AutomationState {
        AutomationState {
            draft_revision: 9,
            draft: Some(config),
            ..Default::default()
        }
    }

    #[test]
    fn replay_keeps_other_jobs_and_rewrites_each_revision_once() {
        let job = Uuid::new_v4();
        let other = Uuid::new_v4();
        let first = edit(paper(2024, 30), paper(2025, 30));
        let key = first.id();
        let mut queue = Queue::from([
            (job, first.clone()),
            (other, first),
            (job, edit(paper(2025, 30), paper(2026, 30))),
        ]);
        let bytes = serde_json::to_vec(&queue).unwrap();
        queue = serde_json::from_slice(&bytes).unwrap();
        let result = rebase(&mut queue, job, &state(paper(2024, 40)), None).unwrap();
        assert_eq!(result.draft_revision, 11);
        assert_eq!(result.draft, Some(paper(2026, 40)));
        assert_eq!(queue[1].1.id(), key);
        for (index, rev, year) in [(0, 9, 2025), (2, 10, 2026)] {
            let Choice::Input { request, base, .. } = &queue[index].1 else {
                panic!()
            };
            assert_ne!(request.id, key);
            assert_eq!(request.expected_revision, rev);
            assert_eq!(*base, Some(paper(year - 1, 40)));
            assert_eq!(request.config, paper(year, 40));
        }
    }

    #[test]
    fn concurrent_changes_keep_independent_fields_for_either_decision() {
        let job = Uuid::new_v4();
        let mut queue = Queue::from([(job, edit(paper(2024, 30), paper(2025, 60)))]);
        let remote = state(paper(2026, 30));
        let key = queue[0].1.id();
        let diff = rebase(&mut queue, job, &remote, None).unwrap_err();
        assert_eq!(diff.fields.len(), 1);
        assert!(diff.fields[0].contains("年份"));
        assert_eq!(queue[0].1.id(), key);
        for (choice, year) in [(Resolution::Local, 2025), (Resolution::Server, 2026)] {
            let result = rebase(&mut queue.clone(), job, &remote, Some(choice)).unwrap();
            assert_eq!(result.draft, Some(paper(year, 60)));
        }
    }

    #[test]
    fn never_auto_pairs_a_new_region_with_a_remote_template() {
        let job = Uuid::new_v4();
        let base = paper(2024, 30);
        let Config::Paper(mut local) = base.clone() else {
            panic!()
        };
        let mut remote = local.clone();
        local.province_id = "33".into();
        local.province_label = "浙江".into();
        remote.template_id = "def".into();
        remote.template_name = "专项".into();
        let mut queue = Queue::from([(job, edit(base, Config::Paper(local)))]);
        let diff = rebase(&mut queue, job, &state(Config::Paper(remote)), None).unwrap_err();
        assert!(diff.fields[0].contains("浙江") && diff.fields[0].contains("专项"));
    }

    #[test]
    fn repeated_updates_stop_retrying_but_acknowledged_edits_disappear() {
        let job = Uuid::new_v4();
        let mut queue = Queue::from([(job, edit(paper(2024, 30), paper(2025, 30)))]);
        for minutes in [31, 32] {
            rebase(&mut queue, job, &state(paper(2024, minutes)), None).unwrap();
        }
        assert!(
            rebase(&mut queue, job, &state(paper(2024, 33)), None)
                .unwrap_err()
                .changed_again
        );
        let result = rebase(&mut queue, job, &state(paper(2025, 33)), None).unwrap();
        assert!(queue.is_empty());
        assert_eq!(result.draft_revision, 9);
    }

    #[test]
    fn keep_explicit_category_confirmation_even_when_values_match() {
        let job = Uuid::new_v4();
        let mut choice = edit(paper(2024, 30), paper(2024, 30));
        let Choice::Input { request, .. } = &mut choice else {
            panic!()
        };
        request.field = "paper:category".into();
        let mut queue = Queue::from([(job, choice)]);
        let result = rebase(&mut queue, job, &state(paper(2024, 40)), None).unwrap();
        assert!(result.paper_category_confirmed);
        assert_eq!(queue.len(), 1);
        assert_eq!(result.draft, Some(paper(2024, 40)));
    }

    #[test]
    fn merge_translations_only_when_the_unit_identity_matches() {
        let book = |id: &str, zh: &str, en: &str| {
            Config::Textbook(TextbookConfig {
                units: vec![TextbookUnitConfig {
                    unit_id: id.into(),
                    name_zh: zh.into(),
                    name_en: en.into(),
                    lesson: "1".into(),
                    form: TextbookForm::Paragraph,
                    classification: None,
                }],
                ..Default::default()
            })
        };
        let job = Uuid::new_v4();
        let mut queue = Queue::from([(job, edit(book("a", "", ""), book("a", "夏天", "")))]);
        assert!(rebase(&mut queue, job, &state(book("b", "", "Summer")), None).is_err());
        let merged = rebase(&mut queue, job, &state(book("a", "", "Summer")), None).unwrap();
        assert_eq!(merged.draft, Some(book("a", "夏天", "Summer")));
    }
}
