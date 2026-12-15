use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Context, ListAlignment, ListState, ScrollHandle, point, px};
use wordtts_protocol::{
    AudioClip, Job, Manuscript, ManuscriptReview, PaperSection, ReviewDocumentBlock,
    ReviewDocumentRender, ReviewEntry, ReviewFigure, ReviewFigureContent, ReviewGroup, ReviewKind,
    ReviewLayout, ReviewMaterial, ReviewParagraph, ReviewSheet, ReviewTableRow, Segment,
    SourceSpan,
};

use crate::Desktop;

mod assets;
pub(super) use assets::{AssetRequests, FigureAsset};

#[derive(Clone)]
pub struct ReviewModel {
    pub document: ManuscriptReview,
    pub material_questions: HashMap<u32, Vec<u16>>,
    // 每次滚动都会重建文稿视图，入口、所属分组和工作表索引在建模时一次算好。
    entry_positions: HashMap<u32, u32>,
    entry_ids: Vec<u32>,
    sheet_entry_ids: HashMap<String, Vec<u32>>,
    material_entries: HashMap<u32, Vec<u32>>,
    materials: HashMap<u32, ReviewMaterial>,
    paragraph_entries: HashMap<u32, Vec<u32>>,
    paragraph_materials: HashMap<u32, Vec<u32>>,
    paragraph_groups: HashMap<u32, Vec<Vec<usize>>>,
    paragraph_slots: HashMap<u32, usize>,
    word_pages: WordPages,
    figure_entries: HashMap<u32, Vec<u32>>,
    row_entries: HashMap<(String, u32), Vec<u32>>,
    entry_paths: HashMap<u32, Vec<usize>>,
}

#[derive(Clone, Default)]
struct WordPages {
    paragraphs: BTreeMap<u32, (usize, usize)>,
    figures: HashMap<u32, (usize, usize)>,
}

impl WordPages {
    fn new(render: Option<&ReviewDocumentRender>) -> Self {
        let mut index = Self::default();
        if let Some(render) = render {
            for (page, layout) in render.pages.iter().enumerate() {
                for (slot, block) in layout.blocks.iter().enumerate() {
                    if let Some(figure) = block.figure_id {
                        index.figures.entry(figure).or_insert((page, slot));
                    } else {
                        index
                            .paragraphs
                            .entry(block.paragraph)
                            .or_insert((page, slot));
                    }
                }
            }
        }
        index
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SourceBlockId {
    Paragraph(usize),
    Figure(usize),
    Row(usize),
}

#[derive(Clone, Copy)]
pub enum SourceBlock<'a> {
    Paragraph(&'a ReviewParagraph),
    Figure(&'a ReviewFigure),
    Row(&'a ReviewTableRow),
}

impl SourceBlock<'_> {
    pub fn number(self) -> Option<u32> {
        match self {
            Self::Paragraph(paragraph) => Some(paragraph.number),
            Self::Figure(figure) => Some(figure.source.first),
            Self::Row(row) => Some(row.number),
        }
    }

    pub fn overlaps(self, span: SourceSpan) -> bool {
        match self {
            Self::Paragraph(paragraph) => span.contains(paragraph.number),
            Self::Figure(figure) => {
                span.first <= figure.source.last && figure.source.first <= span.last
            }
            Self::Row(_) => false,
        }
    }
}

impl ReviewModel {
    pub fn has_source_layout(&self) -> bool {
        self.document
            .render
            .as_ref()
            .is_some_and(|render| !render.pages.is_empty())
            || self.document.kind == ReviewKind::Vocabulary && !self.document.sheets.is_empty()
    }

    pub fn group(&self, path: &[usize]) -> Option<&ReviewGroup> {
        let mut groups = &self.document.groups;
        let mut group = None;
        for index in path {
            let next = groups.get(*index)?;
            group = Some(next);
            groups = &next.groups;
        }
        group
    }

    pub fn entry(&self, id: u32) -> Option<&ReviewEntry> {
        let path = self.entry_paths.get(&id)?;
        let position = *self.entry_positions.get(&id)? as usize;
        self.group(path)?.entries.get(position)
    }

    pub fn response_stem(&self, entry: &ReviewEntry) -> Option<String> {
        if entry.options.is_empty() {
            return None;
        }
        let path = self.entry_paths.get(&entry.id)?;
        let section = (1..=path.len())
            .rev()
            .find_map(|depth| self.group(&path[..depth])?.paper_section)?;
        match section {
            PaperSection::Response => entry.response_stem(),
            _ => None,
        }
    }

    pub fn entry_ids(&self) -> &[u32] {
        &self.entry_ids
    }

    pub fn sheet_entry_ids(&self, sheet: &str) -> &[u32] {
        self.sheet_entry_ids
            .get(sheet)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn related_entries(&self, paragraph: u32) -> Vec<u32> {
        let materials = self.paragraph_materials(paragraph);
        if materials.is_empty() {
            return self.paragraph_entries(paragraph).to_vec();
        }
        let mut ids = Vec::new();
        for id in materials.iter().flat_map(|id| self.material_entries(*id)) {
            push_unique(&mut ids, *id);
        }
        ids
    }

    pub fn material(&self, id: u32) -> Option<&ReviewMaterial> {
        self.materials.get(&id)
    }

    pub fn paragraph_entries(&self, number: u32) -> &[u32] {
        self.paragraph_entries
            .get(&number)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn paragraph(&self, number: u32) -> Option<&ReviewParagraph> {
        let slot = *self.paragraph_slots.get(&number)?;
        self.document.paragraphs.get(slot)
    }

    pub fn paragraph_materials(&self, number: u32) -> &[u32] {
        self.paragraph_materials
            .get(&number)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn paragraph_groups(&self, number: u32) -> &[Vec<usize>] {
        self.paragraph_groups
            .get(&number)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn figure_entries(&self, figure: u32) -> &[u32] {
        self.figure_entries
            .get(&figure)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub(super) fn word_block_entries(&self, block: &ReviewDocumentBlock) -> Vec<u32> {
        block.figure_id.map_or_else(
            || self.related_entries(block.paragraph),
            |id| self.figure_entries(id).to_vec(),
        )
    }

    pub(super) fn has_figure_citation(&self, figure: u32) -> bool {
        self.word_pages.figures.contains_key(&figure)
    }

    pub(super) fn first_word_citation(
        &self,
        span: Option<SourceSpan>,
        figure: Option<u32>,
    ) -> Option<(usize, &ReviewDocumentBlock)> {
        let &(page, slot) = if let Some(figure) = figure {
            self.word_pages.figures.get(&figure)?
        } else {
            let span = span.filter(|span| span.first <= span.last)?;
            self.word_pages
                .paragraphs
                .range(span.first..=span.last)
                .map(|(_, location)| location)
                .min()?
        };
        let block = self
            .document
            .render
            .as_ref()?
            .pages
            .get(page)?
            .blocks
            .get(slot)?;
        Some((page, block))
    }

    pub fn material_entries(&self, material: u32) -> &[u32] {
        self.material_entries
            .get(&material)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn row_entries(&self, sheet: &str, number: u32) -> &[u32] {
        self.row_entries
            .get(&(sheet.to_owned(), number))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn first_visible_sheet_entry(&self, sheet: &str) -> Option<(u32, u32)> {
        let hidden_rows = self
            .document
            .sheets
            .iter()
            .find(|layout| layout.name == sheet)
            .map_or(&[][..], |layout| layout.hidden_rows.as_slice());
        self.row_entries
            .iter()
            .filter(|((name, row), _)| name == sheet && hidden_rows.binary_search(row).is_err())
            .filter_map(|((_, row), ids)| ids.first().map(|id| (*row, *id)))
            .min_by_key(|(row, _)| *row)
    }

    pub fn source_scope(&self, path: &[usize]) -> Option<SourceSpan> {
        match self.document.kind {
            ReviewKind::Paper if self.document.groups.len() > 1 => path
                .first()
                .and_then(|index| self.document.groups.get(*index))
                .and_then(|group| group.source),
            ReviewKind::Textbook => path
                .first()
                .and_then(|index| self.document.groups.get(*index))
                .and_then(|group| group.source),
            _ => None,
        }
    }

    pub fn source_sheet(&self, path: &[usize]) -> Option<&str> {
        (self.document.kind == ReviewKind::Vocabulary)
            .then(|| path.first())
            .flatten()
            .and_then(|index| self.document.groups.get(*index))
            .map(|group| group.title.as_str())
    }

    pub fn source_block_ids(&self, path: &[usize]) -> Vec<SourceBlockId> {
        let scope = self.source_scope(path);
        if self.document.kind == ReviewKind::Vocabulary {
            let sheet = self.source_sheet(path);
            return self
                .document
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| sheet.is_none_or(|sheet| row.sheet == sheet))
                .map(|(index, _)| SourceBlockId::Row(index))
                .collect();
        }

        let mut table_paragraphs = HashSet::new();
        let mut events: BTreeMap<u32, (Option<usize>, Vec<usize>)> = BTreeMap::new();
        for figure in &self.document.figures {
            if matches!(figure.content, ReviewFigureContent::Table { .. }) {
                for number in figure.source.first..=figure.source.last {
                    table_paragraphs.insert(number);
                }
            }
        }
        for (index, paragraph) in self.document.paragraphs.iter().enumerate() {
            if paragraph.table || scope.is_some_and(|span| !span.contains(paragraph.number)) {
                continue;
            }
            events.entry(paragraph.number).or_default().0 = Some(index);
        }
        for (index, figure) in self.document.figures.iter().enumerate() {
            if scope.is_some_and(|span| {
                span.first > figure.source.last || figure.source.first > span.last
            }) {
                continue;
            }
            events.entry(figure.source.first).or_default().1.push(index);
        }
        let mut blocks = Vec::new();
        for (number, (paragraph, figures)) in events {
            if table_paragraphs.contains(&number) {
                blocks.extend(figures.into_iter().map(SourceBlockId::Figure));
            } else {
                blocks.extend(paragraph.map(SourceBlockId::Paragraph));
                blocks.extend(figures.into_iter().map(SourceBlockId::Figure));
            }
        }
        blocks
    }

    pub fn source_block(&self, id: SourceBlockId) -> Option<SourceBlock<'_>> {
        match id {
            SourceBlockId::Paragraph(index) => self
                .document
                .paragraphs
                .get(index)
                .map(SourceBlock::Paragraph),
            SourceBlockId::Figure(index) => {
                self.document.figures.get(index).map(SourceBlock::Figure)
            }
            SourceBlockId::Row(index) => self.document.rows.get(index).map(SourceBlock::Row),
        }
    }
}

pub struct ReviewState {
    pub model: Option<Arc<ReviewModel>>,
    pub(super) role_count: usize,
    pub path: Vec<usize>,
    pub collapsed: HashSet<Vec<usize>>,
    pub entry: Option<u32>,
    pub source_open: bool,
    pub source: Option<SourceSpan>,
    pub source_figure: Option<u32>,
    pub source_sheet: Option<(String, u32)>,
    pub sheet_column: Option<u32>,
    pub answers_open: bool,
    pub materials_open: bool,
    pub issues_open: bool,
    pub audio_open: bool,
    pub entry_open: bool,
    pub audio_numbers: HashMap<u32, usize>,
    pub detail_scroll: ScrollHandle,
    pub reading_list: ListState,
    pub reading_list_path: Option<Vec<usize>>,
    pub audio_list: ListState,
    pub(super) audio_tracks: Rc<Vec<(u32, u64)>>,
    pub page_list: ListState,
    page_count: usize,
    pub page_images: HashMap<u32, FigureAsset>,
    pub result_scroll: ScrollHandle,
    pub reveal_result: bool,
    pending_page: Option<ReviewPageScroll>,
    pub visible_page: usize,
    pub word_zoom: usize,
    pub sheet_horizontal: ScrollHandle,
    pub sheet_list: ListState,
    pub(crate) sheet_list_key: Option<(String, usize)>,
    pub(crate) sheet_cache: Option<Rc<SheetCache>>,
    pub(crate) reveal_sheet_row: bool,
    pub source_list: ListState,
    pub(crate) source_list_key: Option<(Vec<usize>, usize)>,
    pub(crate) source_summary: Option<(Vec<usize>, usize, (usize, usize, usize))>,
    source_blocks: Option<(Vec<usize>, Rc<Vec<SourceBlockId>>)>,
    pub(crate) pending_source_reveal: Option<usize>,
    pub(super) gallery: assets::Gallery,
    pub(crate) segment_slots: HashMap<u32, usize>,
    pub(crate) audio_slots: HashMap<u32, usize>,
    layout: LayoutLoad,
}

#[derive(Clone, Copy, Default)]
enum LayoutLoad {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

/// 工作表视图每帧都要用的布局派生数据；只在切换工作表或重新导入时重建。
pub struct SheetCache {
    pub name: String,
    pub layout: ReviewSheet,
    pub rows: HashMap<u32, usize>,
    pub visible_rows: Rc<Vec<u32>>,
    pub total_width: f32,
}

pub(super) enum ReviewPageScroll {
    Top(usize),
    Citation {
        page: usize,
        block: ReviewDocumentBlock,
    },
}

impl Default for ReviewState {
    fn default() -> Self {
        Self {
            model: None,
            role_count: 0,
            path: Vec::new(),
            collapsed: HashSet::new(),
            entry: None,
            source_open: false,
            source: None,
            source_figure: None,
            source_sheet: None,
            sheet_column: None,
            answers_open: false,
            materials_open: true,
            issues_open: false,
            audio_open: false,
            entry_open: false,
            audio_numbers: HashMap::new(),
            detail_scroll: ScrollHandle::default(),
            reading_list: ListState::new(0, ListAlignment::Top, px(160.)),
            reading_list_path: None,
            audio_list: ListState::new(0, ListAlignment::Top, px(160.)),
            audio_tracks: Rc::default(),
            page_list: ListState::new(0, ListAlignment::Top, px(600.)),
            page_count: 0,
            page_images: HashMap::new(),
            result_scroll: ScrollHandle::default(),
            reveal_result: false,
            pending_page: None,
            visible_page: 0,
            word_zoom: 0,
            sheet_horizontal: ScrollHandle::default(),
            sheet_list: ListState::new(0, ListAlignment::Top, px(130.)),
            sheet_list_key: None,
            sheet_cache: None,
            reveal_sheet_row: false,
            source_list: ListState::new(0, ListAlignment::Top, px(200.)),
            source_list_key: None,
            source_summary: None,
            source_blocks: None,
            pending_source_reveal: None,
            gallery: assets::Gallery::default(),
            segment_slots: HashMap::new(),
            audio_slots: HashMap::new(),
            layout: LayoutLoad::Idle,
        }
    }
}

impl ReviewState {
    pub fn new(manuscript: &Manuscript) -> Self {
        let mut state = Self {
            role_count: manuscript
                .segments
                .iter()
                .flat_map(Segment::utterances)
                .map(|line| line.speaker.unwrap_or(line.slot.label()))
                .collect::<HashSet<_>>()
                .len(),
            model: manuscript
                .review
                .as_ref()
                .map(ReviewModel::new)
                .map(Arc::new),
            segment_slots: manuscript
                .segments
                .iter()
                .enumerate()
                .map(|(index, segment)| (segment.id, index))
                .collect(),
            ..Self::default()
        };
        state.select_group(vec![0]);
        state
    }

    pub(super) fn take_pending_page(&mut self) -> Option<ReviewPageScroll> {
        self.pending_page.take()
    }

    pub(super) fn reveal_word_block(&mut self, page: usize, block: ReviewDocumentBlock) {
        self.pending_page = Some(ReviewPageScroll::Citation { page, block });
        self.visible_page = page;
    }

    fn set_layout(&mut self, layout: ReviewLayout) {
        let Some(model) = self.model.as_mut() else {
            return;
        };
        let model = Arc::make_mut(model);
        model.paragraph_slots = paragraph_slots(&layout.paragraphs);
        model.word_pages = WordPages::new(layout.render.as_ref());
        model.document.paragraphs = layout.paragraphs;
        model.document.rows = layout.rows;
        model.document.render = layout.render;
        self.layout = LayoutLoad::Ready;
        self.sheet_cache = None;
        self.sheet_list_key = None;
        self.source_list_key = None;
        self.source_summary = None;
        self.source_blocks = None;
        self.pending_source_reveal = None;
        self.reading_list_path = None;
    }

    pub(super) fn layout_status(&self) -> Option<&'static str> {
        match self.layout {
            LayoutLoad::Loading => Some("正在读取原文"),
            LayoutLoad::Failed => Some("原文读取失败"),
            _ => None,
        }
    }

    pub(super) fn layout_failed(&self) -> bool {
        matches!(self.layout, LayoutLoad::Failed)
    }

    pub fn sync_audio(&mut self, job: &Job) {
        self.audio_numbers = job
            .manuscript
            .segments
            .iter()
            .filter(|segment| segment.included)
            .enumerate()
            .map(|(index, segment)| (segment.id, index + 1))
            .collect();
        let audio = &job.audio;
        self.audio_slots = audio
            .iter()
            .enumerate()
            .map(|(index, clip)| (clip.segment_id, index))
            .collect();
        let tracks = Rc::make_mut(&mut self.audio_tracks);
        tracks.clear();
        tracks.extend(audio.iter().map(|clip| (clip.segment_id, clip.duration_ms)));
        tracks.sort_unstable();
    }

    pub(super) fn source_blocks(
        &mut self,
        model: &ReviewModel,
        path: &[usize],
    ) -> Rc<Vec<SourceBlockId>> {
        if let Some((cached, blocks)) = &self.source_blocks
            && cached.as_slice() == path
        {
            return blocks.clone();
        }
        let blocks = Rc::new(model.source_block_ids(path));
        self.source_blocks = Some((path.to_vec(), blocks.clone()));
        blocks
    }

    pub fn reset_detail(&mut self) {
        self.source_open = false;
        self.source = None;
        self.source_figure = None;
        self.source_sheet = None;
        self.sheet_column = None;
        self.pending_page = None;
        self.pending_source_reveal = None;
        self.answers_open = false;
        self.materials_open = true;
        self.source_list_key = None;
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        self.result_scroll.set_offset(point(px(0.), px(0.)));
        self.reveal_result = false;
    }

    pub fn cites_word_block(&self, paragraph: u32, figure: Option<u32>) -> bool {
        match self.source_figure {
            Some(selected) => figure == Some(selected),
            None => figure.is_none() && self.source.is_some_and(|span| span.contains(paragraph)),
        }
    }

    pub fn select_group(&mut self, mut path: Vec<usize>) {
        let Some(group) = self.model.as_ref().and_then(|model| model.group(&path)) else {
            return;
        };
        if !group.groups.is_empty() && self.path.starts_with(&path) {
            if self.collapsed.contains(&path) {
                self.collapsed.remove(&path);
            } else {
                self.collapsed.insert(path);
            }
            return;
        }
        for length in 1..=path.len() {
            self.collapsed.remove(&path[..length]);
        }
        let entry = first_entry(group, &mut path).map(|entry| entry.id);
        self.path = path;
        self.entry = entry;
        self.reset_detail();
    }
}

impl ReviewModel {
    fn new(review: &ManuscriptReview) -> Self {
        let mut material_questions = HashMap::new();
        let mut material_entries = HashMap::new();
        let mut materials = HashMap::new();
        let mut paragraph_entries = HashMap::new();
        let mut paragraph_materials = HashMap::new();
        let mut paragraph_groups = HashMap::new();
        let mut figure_entries = HashMap::new();
        let mut row_entries = HashMap::new();
        let mut entry_paths = HashMap::new();
        let mut entry_positions = HashMap::new();
        index_groups(
            &review.groups,
            &[],
            review.kind,
            None,
            &mut Index {
                material_questions: &mut material_questions,
                material_entries: &mut material_entries,
                materials: &mut materials,
                paragraph_entries: &mut paragraph_entries,
                paragraph_materials: &mut paragraph_materials,
                paragraph_groups: &mut paragraph_groups,
                figure_entries: &mut figure_entries,
                row_entries: &mut row_entries,
                entry_paths: &mut entry_paths,
                entry_positions: &mut entry_positions,
            },
        );
        let mut entry_ids = entry_paths.keys().copied().collect::<Vec<_>>();
        entry_ids.sort_unstable();
        let mut sheet_entry_ids: HashMap<String, Vec<u32>> = HashMap::new();
        for ((sheet, _), ids) in &row_entries {
            sheet_entry_ids
                .entry(sheet.clone())
                .or_default()
                .extend(ids.iter().copied());
        }
        for ids in sheet_entry_ids.values_mut() {
            ids.sort_unstable();
            ids.dedup();
        }
        let paragraph_slots = paragraph_slots(&review.paragraphs);
        Self {
            document: review.clone(),
            material_questions,
            entry_positions,
            entry_ids,
            sheet_entry_ids,
            material_entries,
            materials,
            paragraph_entries,
            paragraph_materials,
            paragraph_groups,
            paragraph_slots,
            word_pages: WordPages::new(review.render.as_ref()),
            figure_entries,
            row_entries,
            entry_paths,
        }
    }
}

fn paragraph_slots(paragraphs: &[ReviewParagraph]) -> HashMap<u32, usize> {
    paragraphs
        .iter()
        .enumerate()
        .map(|(index, paragraph)| (paragraph.number, index))
        .collect()
}

struct Index<'a> {
    material_questions: &'a mut HashMap<u32, Vec<u16>>,
    material_entries: &'a mut HashMap<u32, Vec<u32>>,
    materials: &'a mut HashMap<u32, ReviewMaterial>,
    paragraph_entries: &'a mut HashMap<u32, Vec<u32>>,
    paragraph_materials: &'a mut HashMap<u32, Vec<u32>>,
    paragraph_groups: &'a mut HashMap<u32, Vec<Vec<usize>>>,
    figure_entries: &'a mut HashMap<u32, Vec<u32>>,
    row_entries: &'a mut HashMap<(String, u32), Vec<u32>>,
    entry_paths: &'a mut HashMap<u32, Vec<usize>>,
    entry_positions: &'a mut HashMap<u32, u32>,
}

fn index_groups<'a>(
    groups: &'a [ReviewGroup],
    path: &[usize],
    kind: ReviewKind,
    root_sheet: Option<&'a str>,
    index: &mut Index<'_>,
) {
    for (offset, group) in groups.iter().enumerate() {
        let mut group_path = path.to_vec();
        group_path.push(offset);
        if let Some(span) = group.source {
            for number in span.first..=span.last {
                push_unique(
                    index.paragraph_groups.entry(number).or_default(),
                    group_path.clone(),
                );
            }
        }
        let sheet = if kind == ReviewKind::Vocabulary {
            Some(if path.is_empty() {
                group.title.as_str()
            } else {
                root_sheet.unwrap_or(group.title.as_str())
            })
        } else {
            None
        };
        for (position, entry) in group.entries.iter().enumerate() {
            index.entry_paths.insert(entry.id, group_path.clone());
            index.entry_positions.insert(entry.id, position as u32);
            if let Some(number) = entry.number {
                for material in &entry.materials {
                    push_unique(
                        index
                            .material_questions
                            .entry(material.segment_id)
                            .or_default(),
                        number,
                    );
                }
            }
            if let (Some(sheet), Some(row)) = (sheet, entry.sheet_row) {
                push_unique(
                    index
                        .row_entries
                        .entry((sheet.to_owned(), row))
                        .or_default(),
                    entry.id,
                );
            }
            for figure in &entry.figure_ids {
                push_unique(index.figure_entries.entry(*figure).or_default(), entry.id);
            }
            for span in [
                entry.source,
                entry.answer_source,
                entry.scoring.keyword.as_ref().map(|field| field.source),
                entry
                    .scoring
                    .wrong_answer
                    .as_ref()
                    .map(|field| field.source),
            ]
            .into_iter()
            .flatten()
            {
                for number in span.first..=span.last {
                    push_unique(index.paragraph_entries.entry(number).or_default(), entry.id);
                }
            }
            for material in &entry.materials {
                index
                    .materials
                    .entry(material.segment_id)
                    .or_insert_with(|| material.clone());
                push_unique(
                    index
                        .material_entries
                        .entry(material.segment_id)
                        .or_default(),
                    entry.id,
                );
                if let Some(span) = material.source {
                    for number in span.first..=span.last {
                        push_unique(
                            index.paragraph_materials.entry(number).or_default(),
                            material.segment_id,
                        );
                    }
                }
            }
        }
        index_groups(&group.groups, &group_path, kind, sheet, index);
    }
}

fn push_unique<T: PartialEq>(values: &mut Vec<T>, value: T) {
    if !values.contains(&value) {
        values.push(value);
    }
}

/// 朗读段落按标识索引，避免每行都线性扫描整份文稿。
pub(crate) fn segment_at<'a>(
    job: &'a Job,
    slots: &HashMap<u32, usize>,
    id: u32,
) -> Option<&'a Segment> {
    job.manuscript.segments.get(*slots.get(&id)?)
}

pub(crate) fn clip_at<'a>(
    job: &'a Job,
    slots: &HashMap<u32, usize>,
    id: u32,
) -> Option<&'a AudioClip> {
    job.audio.get(*slots.get(&id)?)
}

fn first_entry<'a>(group: &'a ReviewGroup, path: &mut Vec<usize>) -> Option<&'a ReviewEntry> {
    if let Some(entry) = group.entries.first() {
        return Some(entry);
    }
    for (index, child) in group.groups.iter().enumerate() {
        path.push(index);
        if let Some(entry) = first_entry(child, path) {
            return Some(entry);
        }
        path.pop();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{ReviewEntry, ReviewGroup, ReviewMaterial, ReviewOption, ReviewSheet};

    #[test]
    fn only_response_cards_inherit_starred_stems_from_their_section() {
        let group = |id, section| ReviewGroup {
            paper_section: Some(section),
            groups: vec![ReviewGroup {
                entries: vec![ReviewEntry {
                    id,
                    options: vec![
                        ReviewOption {
                            label: "A".into(),
                            text: "Yes, I do.".into(),
                            correct: true,
                        },
                        ReviewOption {
                            label: "B".into(),
                            text: "No, I'm not.".into(),
                            correct: false,
                        },
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let review = ManuscriptReview::new(
            ReviewKind::Paper,
            vec![ReviewGroup {
                groups: vec![
                    group(1, PaperSection::Selection),
                    group(2, PaperSection::Response),
                ],
                ..Default::default()
            }],
        );
        let model = ReviewModel::new(&review);
        assert_eq!(model.response_stem(model.entry(1).unwrap()), None);
        assert_eq!(
            model.response_stem(model.entry(2).unwrap()).as_deref(),
            Some("★Yes, I do. ★No, I'm not.")
        );
    }

    #[test]
    fn finds_the_first_visible_result_in_the_requested_sheet() {
        let entry = |id, row| ReviewEntry {
            id,
            sheet_row: Some(row),
            ..Default::default()
        };
        let mut review = ManuscriptReview::new(
            ReviewKind::Vocabulary,
            vec![
                ReviewGroup {
                    title: "Words".into(),
                    entries: vec![entry(1, 6), entry(2, 2), entry(3, 4)],
                    ..Default::default()
                },
                ReviewGroup {
                    title: "More".into(),
                    entries: vec![entry(4, 2)],
                    ..Default::default()
                },
            ],
        );
        review.sheets.push(ReviewSheet {
            name: "Words".into(),
            row_count: 6,
            column_widths: vec![100.],
            row_height: 20.,
            custom_rows: vec![],
            hidden_rows: vec![2],
            merged: vec![],
        });
        let model = ReviewModel::new(&review);
        assert_eq!(model.first_visible_sheet_entry("Words"), Some((4, 3)));
        assert_eq!(model.first_visible_sheet_entry("More"), Some((2, 4)));
        assert_eq!(model.first_visible_sheet_entry("Empty"), None);
    }

    #[test]
    fn indexes_shared_material_and_figure_back_to_each_question() {
        let material = ReviewMaterial {
            segment_id: 7,
            source: Some(SourceSpan { first: 5, last: 6 }),
            plays: Some(1),
            part: None,
            sheet_column: None,
            role: None,
            question_prompt: false,
        };
        let review = ManuscriptReview::new(
            ReviewKind::Paper,
            vec![ReviewGroup {
                title: "听后选择".into(),
                source: Some(SourceSpan { first: 1, last: 8 }),
                entries: vec![
                    ReviewEntry {
                        id: 1,
                        number: Some(1),
                        source: Some(SourceSpan::paragraph(1)),
                        materials: vec![material.clone()],
                        figure_ids: vec![3],
                        ..Default::default()
                    },
                    ReviewEntry {
                        id: 2,
                        number: Some(2),
                        source: Some(SourceSpan::paragraph(2)),
                        materials: vec![material],
                        options: vec![ReviewOption {
                            label: "A".into(),
                            text: "answer".into(),
                            correct: true,
                        }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
        );
        let model = ReviewModel::new(&review);
        assert_eq!(model.paragraph_materials(5), [7]);
        assert_eq!(model.paragraph_entries(1), [1]);
        assert_eq!(model.material_entries(7), [1, 2]);
        assert_eq!(model.figure_entries(3), [1]);
        assert_eq!(model.entry(2).unwrap().number, Some(2));
    }

    #[test]
    fn entry_lookup_uses_the_indexed_group_and_position() {
        let entry = |id| ReviewEntry {
            id,
            sheet_row: Some(id),
            ..Default::default()
        };
        let review = ManuscriptReview::new(
            ReviewKind::Vocabulary,
            vec![
                ReviewGroup {
                    title: "Words".into(),
                    entries: vec![entry(3), entry(1), entry(2)],
                    groups: vec![ReviewGroup {
                        title: "More".into(),
                        entries: vec![entry(9)],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ReviewGroup {
                    title: "Other".into(),
                    entries: vec![entry(7)],
                    ..Default::default()
                },
            ],
        );
        let model = ReviewModel::new(&review);
        for id in [1, 2, 3, 7, 9] {
            assert_eq!(model.entry(id).map(|entry| entry.id), Some(id));
        }
        assert!(model.entry(4).is_none());
        assert_eq!(model.entry_ids(), [1, 2, 3, 7, 9]);
        assert_eq!(model.sheet_entry_ids("Words"), [1, 2, 3, 9]);
        assert_eq!(model.sheet_entry_ids("Other"), [7]);
        assert!(model.sheet_entry_ids("Missing").is_empty());
    }
}

impl Desktop {
    pub fn review_group(&mut self, path: Vec<usize>, cx: &mut Context<Self>) {
        self.review.select_group(path);
        self.sync_review_material(cx);
    }

    pub fn review_entry(&mut self, id: u32, cx: &mut Context<Self>) {
        self.review.reset_detail();
        self.select_review_entry(id, cx);
    }

    pub fn review_entry_from_source(&mut self, id: u32, cx: &mut Context<Self>) {
        self.select_review_entry(id, cx);
        if let Some(model) = self.review.model.clone()
            && let Some(entry) = model.entry(id)
        {
            if let Some((sheet, row)) = model.source_sheet(&self.review.path).zip(entry.sheet_row) {
                self.show_review_rows(sheet.to_owned(), row, cx);
            } else if let Some(span) = entry
                .source
                .or_else(|| entry.materials.iter().find_map(|item| item.source))
            {
                self.show_review_source(Some(span), cx);
            } else if model.document.kind != ReviewKind::Vocabulary {
                self.show_review_source(None, cx);
            }
        }
    }

    pub fn choose_cited_paragraph(
        &mut self,
        paragraph: u32,
        figure: Option<u32>,
        entry: Option<u32>,
        page: usize,
        cx: &mut Context<Self>,
    ) {
        self.review.source = Some(SourceSpan::paragraph(paragraph));
        self.review.source_figure = figure;
        self.review.visible_page = page;
        self.set_cited_entry(entry, cx);
    }

    pub fn choose_cited_row(
        &mut self,
        sheet: String,
        row: u32,
        column: Option<u32>,
        entry: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.review.source_sheet = Some((sheet, row));
        self.review.sheet_column = column;
        self.set_cited_entry(entry, cx);
    }

    pub fn set_cited_entry(&mut self, entry: Option<u32>, cx: &mut Context<Self>) {
        if let Some(id) = entry {
            self.select_review_entry(id, cx);
        } else {
            self.review.entry = None;
            self.stop_audio();
            self.selected = None;
        }
        self.review.result_scroll.set_offset(point(px(0.), px(0.)));
        self.review.reveal_result = true;
        cx.notify();
    }

    pub fn reveal_sheet_cell(
        &mut self,
        sheet: String,
        row: u32,
        column: u32,
        cx: &mut Context<Self>,
    ) {
        self.show_review_rows(sheet, row, cx);
        self.review.sheet_column = Some(column);
    }

    pub fn go_to_review_page(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(model) = self.review.model.clone() else {
            return;
        };
        let Some(page) = model
            .document
            .render
            .as_ref()
            .and_then(|render| render.pages.get(index))
        else {
            return;
        };
        if !page.blocks.iter().any(|block| {
            self.review
                .cites_word_block(block.paragraph, block.figure_id)
        }) {
            let first = page.blocks.iter().find_map(|block| {
                model
                    .word_block_entries(block)
                    .first()
                    .map(|id| (block.paragraph, block.figure_id, *id))
            });
            if let Some((paragraph, figure, entry)) = first {
                self.choose_cited_paragraph(paragraph, figure, Some(entry), index, cx);
            } else {
                self.review.source = None;
                self.review.source_figure = None;
                self.set_cited_entry(None, cx);
            }
        }
        self.review.visible_page = index;
        self.review.pending_page = Some(ReviewPageScroll::Top(index));
        cx.notify();
    }

    fn select_review_entry(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(model) = self.review.model.as_ref()
            && let Some(path) = model.entry_paths.get(&id).cloned()
        {
            self.review.path = path;
            self.review.entry = Some(id);
            self.sync_review_material(cx);
        }
    }

    pub fn sync_review_material(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.review.model.as_ref() else {
            return;
        };
        let entry = model.group(&self.review.path).and_then(|group| {
            group
                .entries
                .iter()
                .find(|entry| Some(entry.id) == self.review.entry)
        });
        let next = entry.and_then(|entry| {
            let material = entry
                .materials
                .iter()
                .find(|item| Some(item.segment_id) == self.selected);
            material
                .or_else(|| {
                    entry
                        .materials
                        .iter()
                        .find(|item| self.review.audio_slots.contains_key(&item.segment_id))
                })
                .or_else(|| entry.materials.first())
                .map(|item| item.segment_id)
        });
        if self.selected != next {
            self.stop_audio();
            self.selected = next;
        }
        cx.notify();
    }

    pub fn show_review_source(&mut self, span: Option<SourceSpan>, cx: &mut Context<Self>) {
        self.show_word_citation(span, None, cx);
    }

    pub fn show_review_figure(&mut self, span: SourceSpan, figure: u32, cx: &mut Context<Self>) {
        self.show_word_citation(Some(span), Some(figure), cx);
    }

    fn show_word_citation(
        &mut self,
        span: Option<SourceSpan>,
        figure: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.review.entry_open = false;
        self.review.audio_open = false;
        self.review.source_open = true;
        self.review.source = span;
        self.review.source_figure = figure;
        self.review.source_sheet = None;
        self.review.sheet_column = None;
        self.review.pending_page = None;
        self.review.result_scroll.set_offset(point(px(0.), px(0.)));
        self.review.reveal_result = true;
        self.ensure_review_layout(cx);
        self.scroll_review_source(cx);
        cx.notify();
    }

    pub fn show_review_rows(&mut self, sheet: String, row: u32, cx: &mut Context<Self>) {
        self.review.entry_open = false;
        self.review.audio_open = false;
        self.review.source_open = true;
        self.review.source = None;
        self.review.source_figure = None;
        self.review.source_sheet = Some((sheet, row));
        self.review.sheet_column = None;
        self.review.reveal_sheet_row = true;
        self.review.result_scroll.set_offset(point(px(0.), px(0.)));
        self.review.reveal_result = true;
        self.ensure_review_layout(cx);
        self.scroll_review_source(cx);
        cx.notify();
    }

    pub(super) fn show_review_sheet(&mut self, sheet: String, cx: &mut Context<Self>) {
        let selection = self
            .review
            .model
            .as_ref()
            .and_then(|model| model.first_visible_sheet_entry(&sheet));
        self.show_review_rows(sheet, selection.map_or(0, |(row, _)| row), cx);
        self.set_cited_entry(selection.map(|(_, entry)| entry), cx);
    }

    pub fn open_review_source(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.review.model.clone() else {
            return;
        };
        let entry = self.review.entry.and_then(|id| model.entry(id));
        if model.document.kind == ReviewKind::Vocabulary
            && let Some(sheet) = model
                .source_sheet(&self.review.path)
                .or_else(|| {
                    model
                        .document
                        .sheets
                        .first()
                        .map(|sheet| sheet.name.as_str())
                })
                .or_else(|| model.document.rows.first().map(|row| row.sheet.as_str()))
        {
            let sheet = sheet.to_owned();
            if let Some(row) = entry.and_then(|entry| entry.sheet_row) {
                self.show_review_rows(sheet, row, cx);
            } else {
                self.show_review_sheet(sheet, cx);
            }
            return;
        }
        let span = entry
            .and_then(|entry| entry.source)
            .or_else(|| {
                model
                    .group(&self.review.path)
                    .and_then(|group| group.source)
            })
            .or_else(|| model.source_scope(&self.review.path));
        self.show_review_source(span, cx);
    }

    pub fn open_audio_review(&mut self, cx: &mut Context<Self>) {
        self.review.entry_open = false;
        let Some(job) = &self.job else {
            return;
        };
        let next = self
            .selected
            .filter(|id| self.review.audio_slots.contains_key(id))
            .or_else(|| job.audio.first().map(|clip| clip.segment_id));
        self.review.reset_detail();
        self.review.audio_open = true;
        if self.selected != next {
            self.stop_audio();
            self.selected = next;
        }
        cx.notify();
    }

    fn scroll_review_source(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.review.model.clone() else {
            return;
        };
        if let Some(render) = &model.document.render
            && !render.pages.is_empty()
        {
            if let Some((page, block)) =
                model.first_word_citation(self.review.source, self.review.source_figure)
            {
                self.review.reveal_word_block(page, block.clone());
            }
            return;
        }
        if model.document.kind == ReviewKind::Vocabulary {
            return;
        }
        let index = model
            .source_block_ids(&self.review.path)
            .iter()
            .position(|id| {
                model.source_block(*id).is_some_and(|block| match block {
                    SourceBlock::Row(row) => {
                        self.review
                            .source_sheet
                            .as_ref()
                            .is_some_and(|(sheet, number)| {
                                sheet == &row.sheet && *number == row.number
                            })
                    }
                    _ => self.review.source.is_some_and(|span| block.overlaps(span)),
                })
            });
        // 列表可能还没按新路径重建；等下一帧渲染时再定位。
        if let Some(index) = index {
            self.review.pending_source_reveal = Some(index);
        } else {
            self.review.source_list.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        }
        cx.notify();
    }

    pub(super) fn sync_review_page_list(&mut self, model: &ReviewModel) {
        let count = model
            .document
            .render
            .as_ref()
            .map_or(0, |render| render.pages.len());
        if self.review.page_count != count {
            self.review.page_count = count;
            self.review.page_list.reset(count);
        }
    }

    pub(super) fn ensure_review_layout(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(job), Some(model)) = (
            self.client.clone(),
            self.job.as_ref(),
            self.review.model.as_ref(),
        ) else {
            return;
        };
        if matches!(self.review.layout, LayoutLoad::Loading | LayoutLoad::Ready)
            || model.document.render.is_some()
            || !model.document.paragraphs.is_empty()
            || !model.document.rows.is_empty()
        {
            return;
        }
        let id = job.id;
        let revision = self.review_revision;
        self.review.layout = LayoutLoad::Loading;
        Self::request(
            cx,
            move || client.review_layout(id),
            move |this, result, cx| {
                if this.review_revision != revision {
                    return;
                }
                match result {
                    Ok(layout) => {
                        this.review.set_layout(layout);
                        if this.review.source_open {
                            this.scroll_review_source(cx);
                        }
                    }
                    Err(error) => {
                        this.review.layout = LayoutLoad::Failed;
                        eprintln!("读取原文版式失败：{error:#}");
                    }
                }
            },
        );
    }
}

#[cfg(test)]
mod collapse_tests {
    use super::*;

    #[test]
    fn clicking_an_open_ancestor_collapses_without_losing_selection() {
        let review = ManuscriptReview::new(
            ReviewKind::Textbook,
            vec![ReviewGroup {
                title: "Understanding Idea".into(),
                groups: vec![ReviewGroup {
                    title: "句子跟读".into(),
                    entries: vec![ReviewEntry {
                        id: 1,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        );
        let manuscript = Manuscript {
            filename: "text.docx".into(),
            title: "text".into(),
            format: wordtts_protocol::SourceFormat::Docx,
            segments: Vec::new(),
            review: Some(review),
        };
        let mut state = ReviewState::new(&manuscript);
        assert_eq!(state.path, [0, 0]);
        state.select_group(vec![0]);
        assert!(state.collapsed.contains(&vec![0]));
        assert_eq!(state.path, [0, 0]);
        state.select_group(vec![0]);
        assert!(!state.collapsed.contains(&vec![0]));
        assert_eq!(state.path, [0, 0]);
    }
}
