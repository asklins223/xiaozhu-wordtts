use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{Manuscript, PaperSection, ReviewGroup, ReviewKind};

use super::{PaperCategory, PaperChoice, PaperConfig};

#[derive(Eq, Hash, PartialEq)]
enum SectionKey<'a> {
    Known(PaperSection),
    Title(&'a str),
}

fn suite_section_types(suite: &ReviewGroup) -> HashSet<SectionKey<'_>> {
    suite
        .groups
        .iter()
        .filter(|group| group.counts(ReviewKind::Paper).entries > 0)
        .map(|group| match group.paper_section {
            Some(section) if section != PaperSection::Other => SectionKey::Known(section),
            _ => SectionKey::Title(group.title.trim()),
        })
        .collect()
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PaperEntryMode {
    #[default]
    Whole,
    BySection {
        templates: BTreeMap<String, PaperChoice>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        names: BTreeMap<String, String>,
    },
}

impl PaperEntryMode {
    pub fn is_whole(&self) -> bool {
        matches!(self, Self::Whole)
    }
}

#[derive(Clone, Debug)]
pub struct PaperPracticeSection {
    pub id: String,
    pub title: String,
    pub group_path: [usize; 2],
}

impl Manuscript {
    pub fn default_paper_category(&self) -> Option<PaperCategory> {
        let review = self
            .review
            .as_ref()
            .filter(|review| review.kind == ReviewKind::Paper)?;
        let mut has_questions = false;
        let mut mixed_suite = false;
        for suite in &review.groups {
            let types = suite_section_types(suite);
            if !types.is_empty() {
                has_questions = true;
                if types.len() > 1 {
                    mixed_suite = true;
                    break;
                }
            }
        }
        has_questions.then_some(if mixed_suite {
            PaperCategory::ListeningExam
        } else {
            PaperCategory::QuestionPractice
        })
    }

    pub fn paper_practice_sections(&self) -> Vec<PaperPracticeSection> {
        let Some(review) = self
            .review
            .as_ref()
            .filter(|review| review.kind == ReviewKind::Paper)
        else {
            return Vec::new();
        };
        if review.groups.is_empty() {
            return Vec::new();
        }
        // Only composite multi-type exam suites can be split into per-section
        // practices. A single-section or single-type practice document never
        // has a whole-vs-split choice, even if its title mentions "套卷" or "听说测试".
        if review.groups.iter().any(|suite| {
            !suite.entries.is_empty()
                || suite.groups.len() < 2
                || suite_section_types(suite).len() < 2
        }) {
            return Vec::new();
        }
        let mut sections = Vec::new();
        let mut titles = HashSet::new();
        for (suite_index, suite) in review.groups.iter().enumerate() {
            for (index, group) in suite.groups.iter().enumerate() {
                let base = if review.groups.len() == 1 {
                    group.title.clone()
                } else {
                    format!("{} · {}", suite.title, group.title)
                };
                let mut title = base.clone();
                let mut copy = 2;
                while !titles.insert(title.clone()) {
                    title = format!("{base}（{copy}）");
                    copy += 1;
                }
                sections.push(PaperPracticeSection {
                    id: format!("{suite_index}/{index}"),
                    title,
                    group_path: [suite_index, index],
                });
            }
        }
        sections
    }
}

impl PaperConfig {
    pub fn unit_name(&self, id: &str, section: &str, multiple: bool) -> Cow<'_, str> {
        if let PaperEntryMode::BySection { names, .. } = &self.entry_mode
            && let Some(name) = names.get(id)
        {
            return Cow::Borrowed(name.trim());
        }
        if !self.entry_mode.is_whole() || multiple {
            Cow::Owned(self.default_section_name(section))
        } else {
            Cow::Borrowed(&self.name)
        }
    }

    pub fn default_section_name(&self, section: &str) -> String {
        if self.name.trim().is_empty() {
            section.to_owned()
        } else {
            format!("{} · {section}", self.name)
        }
    }

    pub fn validate_practice_names(
        &self,
        sections: &[PaperPracticeSection],
    ) -> Result<(), (usize, String)> {
        let PaperEntryMode::BySection { names, .. } = &self.entry_mode else {
            return Ok(());
        };
        let mut used = HashSet::new();
        for (index, section) in sections.iter().enumerate() {
            let name = names.get(&section.id).map_or_else(
                || Cow::Owned(self.default_section_name(&section.title)),
                |name| Cow::Borrowed(name.as_str()),
            );
            if let Err(message) = Self::validate_name_value(&name) {
                return Err((
                    index,
                    format!("「{}」的专项名称无效。{message}", section.title),
                ));
            }
            if !used.insert(name.trim().to_owned()) {
                return Err((
                    index,
                    format!("「{}」的专项名称已被本卷另一项使用", section.title),
                ));
            }
        }
        Ok(())
    }

    pub fn unit_target(&self, id: &str, title: &str, multiple: bool) -> Option<Self> {
        let mut target = self.clone();
        target.name = self.unit_name(id, title, multiple).into_owned();
        if let PaperEntryMode::BySection { templates, .. } = &self.entry_mode {
            let choice = templates.get(id)?;
            target.entry_mode = PaperEntryMode::Whole;
            target.template_id.clone_from(&choice.id);
            target.template_name.clone_from(&choice.label);
        }
        Some(target)
    }

    pub fn validate_entry_mode(&self) -> Result<(), &'static str> {
        if self.entry_mode.is_whole() {
            return Ok(());
        }
        if self.category != PaperCategory::QuestionPractice {
            return Err("分开录入的分类应为题型专项");
        }
        if !self.template_id.is_empty() || !self.template_name.is_empty() {
            return Err("分开录入需要为每道大题选择专项模板");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ManuscriptReview, ReviewEntry, SourceFormat};

    fn major(title: &str, section: PaperSection) -> ReviewGroup {
        ReviewGroup {
            title: title.into(),
            paper_section: Some(section),
            entries: vec![ReviewEntry::default()],
            ..ReviewGroup::default()
        }
    }

    fn paper(title: &str, filename: &str, suites: Vec<ReviewGroup>) -> Manuscript {
        Manuscript {
            filename: filename.into(),
            title: title.into(),
            format: SourceFormat::Docx,
            review: Some(ManuscriptReview::new(ReviewKind::Paper, suites)),
            segments: Vec::new(),
        }
    }

    #[test]
    fn single_section_practice_never_splits_even_when_title_mentions_suite() {
        for (title, filename) in [
            (
                "江门外研八上 U6 听说套卷 2",
                "江门外研八上U6听说套卷2-信息转述及询问.docx",
            ),
            (
                "江门九上U5（套卷）信息转述题改写",
                "江门九上U5（套卷）信息转述题改写.docx",
            ),
            ("七上 U1 听说测试题", "七上U1听说测试题-信息转述及询问.docx"),
        ] {
            let suite = ReviewGroup {
                title: title.into(),
                groups: vec![major("信息转述及询问", PaperSection::InfoRetellingAsk)],
                ..ReviewGroup::default()
            };
            let manuscript = paper(title, filename, vec![suite]);
            assert!(
                manuscript.paper_practice_sections().is_empty(),
                "single-section practice must not expose whole/split modes: {title}"
            );
            assert_eq!(
                manuscript.default_paper_category(),
                Some(PaperCategory::QuestionPractice),
                "{title}"
            );
        }
    }

    #[test]
    fn repeated_same_type_sections_stay_practice_while_mixed_suites_split() {
        let same_type = paper(
            "U6 听说套卷",
            "U6听说套卷-信息获取.docx",
            vec![ReviewGroup {
                title: "U6 听说套卷".into(),
                groups: vec![
                    major("信息获取", PaperSection::InfoAcquisition),
                    major("信息获取", PaperSection::InfoAcquisition),
                ],
                ..ReviewGroup::default()
            }],
        );
        assert!(same_type.paper_practice_sections().is_empty());
        assert_eq!(
            same_type.default_paper_category(),
            Some(PaperCategory::QuestionPractice)
        );

        let mixed = paper(
            "佛山外研八上U6（综合）",
            "佛山外研八上U6（综合）.docx",
            vec![ReviewGroup {
                title: "佛山外研八上U6（综合）".into(),
                groups: vec![
                    major("模仿朗读", PaperSection::Imitation),
                    major("信息获取", PaperSection::InfoAcquisition),
                    major("信息转述及询问", PaperSection::InfoRetellingAsk),
                ],
                ..ReviewGroup::default()
            }],
        );
        assert_eq!(mixed.paper_practice_sections().len(), 3);
        assert_eq!(
            mixed.default_paper_category(),
            Some(PaperCategory::ListeningExam)
        );
    }
}
