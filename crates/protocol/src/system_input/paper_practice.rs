use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{Manuscript, ReviewKind};

use super::{PaperCategory, PaperChoice, PaperConfig};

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
    pub fn paper_practice_sections(&self) -> Vec<PaperPracticeSection> {
        let Some(review) = self
            .review
            .as_ref()
            .filter(|review| review.kind == ReviewKind::Paper)
        else {
            return Vec::new();
        };
        let named_suite = [&self.title, &self.filename]
            .into_iter()
            .chain(review.groups.iter().map(|suite| &suite.title))
            .any(|title| {
                !title.contains("专项")
                    && ["套卷", "听说考试", "听说试卷", "听说测试"]
                        .iter()
                        .any(|marker| title.contains(marker))
            });
        if !named_suite && review.groups.iter().all(|suite| suite.groups.len() < 2) {
            return Vec::new();
        }
        // The paper parser places major headings under each suite and keeps
        // subsections within their major heading.
        if review
            .groups
            .iter()
            .any(|suite| !suite.entries.is_empty() || suite.groups.is_empty())
        {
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
