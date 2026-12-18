use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewKind {
    Paper,
    Textbook,
    Vocabulary,
}

impl ReviewKind {
    pub fn entry_kind(self) -> Option<crate::EntryKind> {
        match self {
            Self::Paper => Some(crate::EntryKind::Paper),
            Self::Textbook => Some(crate::EntryKind::Textbook),
            Self::Vocabulary => None,
        }
    }
}

pub const GROUP_SENTENCE_READING: &str = "句子跟读";
pub const GROUP_DISCOURSE_READING: &str = "语篇跟读";
pub const PROMPT_IMITATION_READING: &str = "模仿朗读";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceSpan {
    pub first: u32,
    pub last: u32,
}

impl SourceSpan {
    pub fn paragraph(number: u32) -> Self {
        Self {
            first: number,
            last: number,
        }
    }

    pub fn contains(self, number: u32) -> bool {
        (self.first..=self.last).contains(&number)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewTextRange {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewParagraph {
    pub number: u32,
    pub text: String,
    #[serde(default)]
    pub heading: bool,
    #[serde(default)]
    pub centered: bool,
    #[serde(default)]
    pub table: bool,
    #[serde(default)]
    pub automatic_number: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_path: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marked_red: Vec<ReviewTextRange>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewTableRow {
    pub sheet: String,
    pub number: u32,
    /// Zero-based index of the first stored cell. Display addresses use Excel coordinates.
    #[serde(default)]
    pub first_column: u32,
    pub cells: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub styles: Vec<(u32, ReviewCellStyle)>,
}

impl ReviewTableRow {
    pub fn text_at(&self, column: u32) -> Option<&str> {
        let offset = column.checked_sub(self.first_column)?;
        self.cells.get(offset as usize).map(String::as_str)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ReviewCellStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wrap: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment: Option<ReviewCellAlignment>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewCellAlignment {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewSheet {
    pub name: String,
    pub row_count: u32,
    pub column_widths: Vec<f32>,
    pub row_height: f32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_rows: Vec<(u32, f32)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_rows: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged: Vec<ReviewCellRange>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct ReviewCellRange {
    pub first_row: u32,
    pub last_row: u32,
    pub first_column: u32,
    pub last_column: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewDocumentBlock {
    pub paragraph: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub figure_id: Option<u32>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewDocumentPage {
    pub width: f32,
    pub height: f32,
    pub blocks: Vec<ReviewDocumentBlock>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewDocumentRender {
    pub pages: Vec<ReviewDocumentPage>,
}

/// 原文段落、分页坐标和工作表单元格按需读取。
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ReviewLayout {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paragraphs: Vec<ReviewParagraph>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<ReviewTableRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render: Option<ReviewDocumentRender>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ManuscriptReview {
    pub kind: ReviewKind,
    pub groups: Vec<ReviewGroup>,
    pub issues: Vec<ReviewIssue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paragraphs: Vec<ReviewParagraph>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<ReviewTableRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheets: Vec<ReviewSheet>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub figures: Vec<ReviewFigure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render: Option<ReviewDocumentRender>,
}

impl ManuscriptReview {
    pub fn new(kind: ReviewKind, groups: Vec<ReviewGroup>) -> Self {
        Self {
            kind,
            groups,
            issues: Vec::new(),
            paragraphs: Vec::new(),
            rows: Vec::new(),
            sheets: Vec::new(),
            figures: Vec::new(),
            render: None,
        }
    }

    pub fn counts(&self) -> ReviewCounts {
        ReviewCounts::from_groups(&self.groups, self.kind)
    }

    pub fn paper_input_issue(&self) -> Option<&ReviewIssue> {
        self.issues
            .iter()
            .find(|issue| issue.kind == ReviewIssueKind::MissingPaperSection)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ReviewGroup {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_section: Option<PaperSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceSpan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ReviewGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<ReviewEntry>,
}

impl ReviewGroup {
    pub fn named(title: impl Into<String>, source: Option<SourceSpan>) -> Self {
        Self {
            title: title.into(),
            source,
            ..Self::default()
        }
    }

    pub fn counts(&self, kind: ReviewKind) -> ReviewCounts {
        ReviewCounts::from_groups(std::slice::from_ref(self), kind)
    }

    pub fn is_imitation(&self) -> bool {
        self.paper_section.map_or_else(
            || self.title == PROMPT_IMITATION_READING,
            |section| section == PaperSection::Imitation,
        )
    }

    pub fn is_information_retelling(&self) -> bool {
        self.title == "信息转述"
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PaperSection {
    Selection,
    Response,
    Imitation,
    Retelling,
    RecordRetelling,
    InfoAcquisition,
    InfoRetellingAsk,
    Other,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ReviewEntry {
    pub id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u16>,
    #[serde(default)]
    pub inferred_number: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceSpan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_row: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub materials: Vec<ReviewMaterial>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ReviewOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_source: Option<SourceSpan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
    #[serde(default, skip_serializing_if = "ReviewScoring::is_empty")]
    pub scoring: ReviewScoring,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<ReviewReading>,
    /// Text-only subsection guidance on the platform, such as the legacy
    /// asking introduction that has no generated audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preparation_seconds: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_seconds: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub figure_ids: Vec<u32>,
}

impl ReviewEntry {
    /// 听后应答题卡将应答语合并为一行，录音原文与参考答案各自独立。
    pub fn response_stem(&self) -> Option<String> {
        let mut stem = String::new();
        for text in self
            .options
            .iter()
            .map(|option| option.text.trim())
            .filter(|text| !text.is_empty())
        {
            if !stem.is_empty() {
                stem.push(' ');
            }
            stem.push('★');
            stem.push_str(text);
        }
        (!stem.is_empty()).then_some(stem)
    }

    pub fn answer_is_option(&self) -> bool {
        let [answer] = self.answers.as_slice() else {
            return false;
        };
        self.options
            .iter()
            .any(|option| option.correct && option.text == *answer)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ReviewScoring {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<ReviewScoringField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrong_answer: Option<ReviewScoringField>,
}

impl ReviewScoring {
    pub fn is_empty(&self) -> bool {
        self.keyword.is_none() && self.wrong_answer.is_none()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewScoringField {
    pub text: String,
    pub source: SourceSpan,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewReading {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    #[serde(default)]
    pub standalone_heading: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewMaterial {
    pub segment_id: u32,
    pub source: Option<SourceSpan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plays: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<VocabularyPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub question_prompt: bool,
}

impl ReviewMaterial {
    pub fn is_prompt_audio(&self) -> bool {
        self.question_prompt || self.role.as_deref() == Some(crate::QUESTION_STEM_ROLE)
    }
}

/// 信息转述及询问的提示音频沿用导出文件名中的分类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetellingCue {
    Directions,
    ReadPoints,
    PlaybackDirections,
    ReadingDirections,
    PrepareRetelling,
    Starter,
    AskingDirections,
    PrepareQuestion,
}

impl RetellingCue {
    pub fn filename_prefix(self) -> &'static str {
        match self {
            Self::Directions => "信息转述题目指导文字",
            Self::ReadPoints => "信息转述阅图提示",
            Self::PlaybackDirections => "信息转述播放指导文字",
            Self::ReadingDirections => "信息转述阅图指导文字",
            Self::PrepareRetelling => "信息转述准备指导文字",
            Self::Starter => "信息转述题干",
            Self::AskingDirections => "询问信息题目指导文字",
            Self::PrepareQuestion => "询问信息准备指导文字",
        }
    }

    pub fn from_filename_prefix(prefix: &str) -> Option<Self> {
        [
            Self::Directions,
            Self::ReadPoints,
            Self::PlaybackDirections,
            Self::ReadingDirections,
            Self::PrepareRetelling,
            Self::Starter,
            Self::AskingDirections,
            Self::PrepareQuestion,
        ]
        .into_iter()
        .find(|cue| cue.filename_prefix() == prefix)
    }

    pub fn from_segment(segment: &crate::Segment) -> Option<Self> {
        let (prefix, _) = segment.filename_stem.as_deref()?.rsplit_once('-')?;
        Self::from_filename_prefix(prefix)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VocabularyPart {
    Word,
    Example,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewOption {
    pub label: String,
    pub text: String,
    #[serde(default)]
    pub correct: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewIssue {
    #[serde(default, skip_serializing_if = "ReviewIssueKind::is_notice")]
    pub kind: ReviewIssueKind,
    pub message: String,
    pub entry_id: Option<u32>,
    pub source: Option<SourceSpan>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewIssueKind {
    #[default]
    Notice,
    MissingPaperSection,
}

impl ReviewIssueKind {
    fn is_notice(&self) -> bool {
        *self == Self::Notice
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewFigure {
    pub id: u32,
    pub source: SourceSpan,
    #[serde(flatten)]
    pub content: ReviewFigureContent,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewFigureContent {
    Image {
        format: ReviewImageFormat,
    },
    Diagram {
        rows: Vec<Vec<String>>,
    },
    Table {
        rows: Vec<Vec<String>>,
    },
    /// 信息转述录入时截取的原文段落。单独的文字要点可在桌面端直接排版。
    ParagraphRange {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        points: Vec<String>,
    },
    Unavailable,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewImageFormat {
    Png,
    Jpeg,
}

impl ReviewImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

#[derive(Debug, Default)]
pub struct ReviewCounts {
    pub entries: usize,
    pub materials: usize,
    pub recordings: usize,
    pub figures: usize,
    pub numbers: BTreeSet<u16>,
    pub words: usize,
    pub examples: usize,
}

impl ReviewCounts {
    pub fn from_groups(groups: &[ReviewGroup], kind: ReviewKind) -> Self {
        let mut counts = Self::default();
        let mut materials = HashSet::new();
        let mut figures = HashSet::new();
        let mut stack: Vec<_> = groups.iter().collect();
        while let Some(group) = stack.pop() {
            stack.extend(&group.groups);
            for entry in &group.entries {
                counts.entries += 1;
                if kind == ReviewKind::Paper {
                    counts.numbers.extend(entry.number);
                }
                for material in &entry.materials {
                    if materials.insert(material.segment_id) {
                        if kind == ReviewKind::Paper && !material.is_prompt_audio() {
                            counts.recordings += 1;
                        }
                        match material.part {
                            Some(VocabularyPart::Word) => counts.words += 1,
                            Some(VocabularyPart::Example) => counts.examples += 1,
                            None => {}
                        }
                    }
                }
                figures.extend(entry.figure_ids.iter().copied());
            }
        }
        counts.materials = materials.len();
        counts.figures = figures.len();
        counts
    }
}
