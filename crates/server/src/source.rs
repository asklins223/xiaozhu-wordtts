mod docx;
mod drawing;
mod exam;
pub(crate) mod render;
mod sheet;
pub(crate) mod speakers;
mod textbook;
pub(crate) use drawing::render_cue_image;
pub(crate) use exam::{paper_template_section, retelling_has_reading_stage};
pub(crate) use textbook::mentions_unit_range;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use calamine::{DataType, Reader, Xlsx, open_workbook};
use quick_xml::{Reader as XmlReader, XmlVersion, events::Event};
use wordtts_protocol::{
    Language, MAX_DOCUMENT_CHARS, MAX_SEGMENT_CHARS, MAX_SEGMENTS, Manuscript, ManuscriptReview,
    ReviewCellRange, ReviewEntry, ReviewGroup, ReviewKind, ReviewMaterial, ReviewParagraph,
    ReviewTableRow, Segment, SegmentKind, SourceFormat, SourceSpan, VocabularyPart,
};
use zip::ZipArchive;

pub use docx::ExtractedImage;

const MAX_XML_BYTES: u64 = 32 * 1024 * 1024;
const MAX_WORKBOOK_COLUMNS: u32 = 256;
const MAX_WORKBOOK_ROWS: u32 = 20_000;

pub fn format(filename: &str) -> Option<SourceFormat> {
    let extension = Path::new(filename).extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("docx") {
        Some(SourceFormat::Docx)
    } else if extension.eq_ignore_ascii_case("xlsx") {
        Some(SourceFormat::Xlsx)
    } else {
        None
    }
}

pub struct ParsedSource {
    pub manuscript: Manuscript,
    pub images: Vec<ExtractedImage>,
    pub pages: Option<render::ReviewPageAsset>,
}

pub fn parse(path: &Path, filename: String, format: SourceFormat) -> Result<ParsedSource> {
    parse_with_progress(path, filename, format, |_| {})
}

pub(super) fn parse_with_progress(
    path: &Path,
    filename: String,
    format: SourceFormat,
    mut report: impl FnMut(wordtts_protocol::DocumentPhase),
) -> Result<ParsedSource> {
    use wordtts_protocol::DocumentPhase;
    report(DocumentPhase::Reading);
    let fallback_title = Path::new(&filename)
        .file_stem()
        .and_then(|title| title.to_str())
        .unwrap_or(&filename);
    let mut segments = Segments::default();
    let mut images = Vec::new();
    let mut pages = None;
    let (title, review) = match format {
        SourceFormat::Docx => {
            let document = docx::read(path)?;
            let first = document.paragraphs.first().filter(|p| !p.text.is_empty());
            let title = first.filter(|p| {
                p.text.chars().count() <= 100
                    && (p.centered
                        || p.heading
                        || p.text.starts_with("课文跟读")
                        || exam::is_paper_title(&p.text))
            });
            let title = title.map_or(fallback_title, |p| p.text.as_str()).to_owned();
            report(DocumentPhase::Analyzing);
            let mut review = exam::parse(&document, &title, &mut segments)
                .and_then(|review| match review {
                    Some(review) => Ok(Some(review)),
                    None => textbook::parse(&document.paragraphs, &title, &mut segments),
                })
                .unwrap_or_else(|err| {
                    eprintln!("文稿结构解析失败，按段落读取 {err:#}");
                    None
                });
            if segments.items.is_empty()
                && review.as_ref().is_some_and(|r| r.kind != ReviewKind::Paper)
            {
                review = None;
            }
            if let Some(review) = &mut review {
                review
                    .paragraphs
                    .extend(document.paragraphs.iter().map(|p| {
                        ReviewParagraph {
                            number: p.number,
                            text: p.text.clone(),
                            heading: p.heading,
                            centered: p.centered,
                            table: p.table,
                            automatic_number: p.automatic_number,
                            source_path: p.source_path.clone().unwrap_or_default(),
                            marked_red: p
                                .marked_red
                                .iter()
                                .map(|range| wordtts_protocol::ReviewTextRange {
                                    start: range.start,
                                    end: range.end,
                                })
                                .collect(),
                        }
                    }));
                if review.figures.is_empty() {
                    review.figures = document.figures;
                }
                images = document.images;
                report(DocumentPhase::Rendering);
                pages = match render::render(path, review, &mut images, &document.drawings) {
                    Ok(pages) => pages,
                    Err(error) => {
                        eprintln!("原文页面渲染失败：{error:#}");
                        None
                    }
                };
            } else {
                segments = Segments::default();
                for p in &document.paragraphs {
                    segments.append_named(
                        &p.text,
                        format!("第 {} 段", p.number),
                        SegmentKind::Text,
                        None,
                    )?;
                }
            }
            (title, review)
        }
        SourceFormat::Xlsx => (fallback_title.to_owned(), read_xlsx(path, &mut segments)?),
    };
    ensure!(
        review
            .as_ref()
            .is_some_and(|review| review.kind == ReviewKind::Paper)
            || segments.items.iter().any(|item| item.included),
        "文档里没有可朗读的内容"
    );
    let mut manuscript = Manuscript {
        filename,
        title,
        format,
        segments: segments.items,
        review,
    };
    if manuscript.review.is_some() {
        speakers::populate(&mut manuscript);
        speakers::correct_textbook_speakers(&mut manuscript);
    }
    Ok(ParsedSource {
        manuscript,
        images,
        pages,
    })
}

#[derive(Default)]
struct Segments {
    items: Vec<Segment>,
    chars: usize,
    legacy_filename_counts: HashMap<String, usize>,
    legacy_filenames: HashSet<String>,
}

impl Segments {
    #[cfg(test)]
    fn append(&mut self, text: &str, location: String, kind: SegmentKind) -> Result<Option<u32>> {
        self.append_named(text, location, kind, None)
    }

    fn append_named(
        &mut self,
        text: &str,
        location: String,
        kind: SegmentKind,
        filename_stem: Option<String>,
    ) -> Result<Option<u32>> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let chars = text.chars().count();
        ensure!(chars <= MAX_SEGMENT_CHARS, "{location}的文字过长，请先拆分");
        self.chars += chars;
        ensure!(
            self.items.len() < MAX_SEGMENTS && self.chars <= MAX_DOCUMENT_CHARS,
            "朗读段落过多，请拆成多个文档"
        );
        let id = self.items.len() as u32 + 1;
        self.items.push(Segment {
            id,
            location,
            text: text.to_owned(),
            language: language(text),
            kind,
            included: kind == SegmentKind::Text,
            filename_stem,
            voice_role: None,
            script: Vec::new(),
        });
        Ok(Some(id))
    }

    fn material(
        &mut self,
        text: &str,
        source: SourceSpan,
        stem: String,
        plays: Option<u16>,
    ) -> Result<Option<ReviewMaterial>> {
        let Some(segment_id) =
            self.append_named(text, location(source), SegmentKind::Text, Some(stem))?
        else {
            return Ok(None);
        };
        Ok(Some(ReviewMaterial {
            segment_id,
            source: Some(source),
            plays,
            part: None,
            sheet_column: None,
            role: None,
            question_prompt: false,
        }))
    }

    fn legacy_filename_stem(&mut self, category: &str, requested: Option<&str>) -> String {
        let label = category.strip_suffix("录音稿").unwrap_or(category).trim();
        let mut prefix = label.replace('-', "_");
        prefix = prefix
            .chars()
            .map(|character| {
                if matches!(
                    character,
                    '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                ) {
                    '_'
                } else {
                    character
                }
            })
            .collect();
        if prefix.is_empty() {
            prefix = String::from("audio");
        }
        let sequence = self
            .legacy_filename_counts
            .entry(prefix.clone())
            .or_default();
        *sequence += 1;
        let requested = requested.map(str::trim).filter(|stem| !stem.is_empty());
        let raw = requested
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{prefix}-录音稿{sequence}"));
        let mut stem = raw
            .chars()
            .map(|character| {
                if matches!(
                    character,
                    '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                ) {
                    '_'
                } else {
                    character
                }
            })
            .take(120)
            .collect::<String>();
        stem = stem.trim_matches([' ', '.']).to_owned();
        let base = stem.clone();
        let mut suffix = 2;
        while !self.legacy_filenames.insert(stem.to_lowercase()) {
            stem = format!("{base}_{suffix}");
            suffix += 1;
        }
        stem
    }

    fn legacy_material(
        &mut self,
        text: &str,
        source: SourceSpan,
        category: &str,
        requested: Option<&str>,
        plays: Option<u16>,
    ) -> Result<Option<ReviewMaterial>> {
        if text.trim().is_empty() {
            return Ok(None);
        }
        let stem = self.legacy_filename_stem(category, requested);
        self.material(text, source, stem, plays)
    }
}

fn location(source: SourceSpan) -> String {
    if source.first == source.last {
        format!("第 {} 段", source.first)
    } else {
        format!("第 {}–{} 段", source.first, source.last)
    }
}

pub(crate) fn language(text: &str) -> Language {
    let han = text
        .chars()
        .filter(|c| matches!(c, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}'))
        .count();
    let letters = text.chars().filter(char::is_ascii_alphabetic).count();
    if han > 0 && han * 3 >= letters {
        Language::Chinese
    } else {
        Language::English
    }
}

fn is_heading(label: &str) -> bool {
    let label = label.trim().to_ascii_lowercase();
    label == "title"
        || label.starts_with("heading")
        || label == "标题"
        || label.starts_with("标题 ")
}

fn read_xlsx(path: &Path, segments: &mut Segments) -> Result<Option<ManuscriptReview>> {
    check_xlsx_size(path)?;
    let mut workbook: Xlsx<_> = open_workbook(path).context("无法读取 XLSX 文件")?;
    let mut layouts = sheet::read_layouts(path).context("无法读取工作表原始布局")?;
    let mut recognized = false;
    let mut groups = Vec::new();
    let mut rows = Vec::new();
    let mut sheets = Vec::new();
    let mut id = 0;
    let mut word_sequence = 0;
    let mut sentence_sequence = 0;
    for name in workbook.sheet_names().to_vec() {
        let range = workbook.worksheet_range(&name).context("无法读取工作表")?;
        let styles = workbook.worksheet_style(&name)?;
        let (first_row, first_column) = range.start().unwrap_or((0, 0));
        let mut layout = layouts
            .remove(&name)
            .unwrap_or_else(|| sheet::default_layout(&name));
        layout.merged = workbook
            .merge_cells_by_sheet_name(&name)?
            .into_iter()
            .filter(|range| range.end.0 < MAX_WORKBOOK_ROWS && range.end.1 < MAX_WORKBOOK_COLUMNS)
            .map(|range| ReviewCellRange {
                first_row: range.start.0 + 1,
                last_row: range.end.0 + 1,
                first_column: range.start.1,
                last_column: range.end.1,
            })
            .collect();
        let (last_row, last_column) = range.end().unwrap_or((0, 0));
        let columns = layout
            .merged
            .iter()
            .map(|range| range.last_column)
            .max()
            .unwrap_or(0)
            .max(last_column);
        layout.column_widths.resize(columns as usize + 1, 64.);
        layout.row_count = layout.row_count.max(last_row + 1).max(
            layout
                .merged
                .iter()
                .map(|range| range.last_row)
                .max()
                .unwrap_or(0),
        );
        let header = range
            .rows()
            .take(1)
            .enumerate()
            .find_map(|(offset, row)| vocabulary_columns(row).map(|columns| (offset, columns)));
        recognized |= header.is_some();
        let mut group = ReviewGroup::named(&name, None);
        for (offset, cells) in range.rows().enumerate() {
            let row_number = first_row + offset as u32 + 1;
            let Some(((first, _), (last, _))) = cells
                .iter()
                .enumerate()
                .find(|(_, cell)| !cell.is_empty())
                .zip(cells.iter().enumerate().rfind(|(_, cell)| !cell.is_empty()))
            else {
                continue;
            };
            let row_styles = cells
                .iter()
                .enumerate()
                .filter_map(|(column, _)| {
                    let index = first_column + column as u32;
                    let style = sheet::cell_style(styles.get((row_number - 1, index))?);
                    (style != Default::default()).then_some((index, style))
                })
                .collect();
            rows.push(ReviewTableRow {
                sheet: name.clone(),
                number: row_number,
                first_column: first_column + first as u32,
                cells: cells[first..=last]
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                styles: row_styles,
            });
            let Some((_, (word, example))) = header.filter(|(header, _)| offset > *header) else {
                continue;
            };
            let text = |column: Option<usize>| {
                column
                    .and_then(|column| cells.get(column)?.get_string())
                    .unwrap_or("")
                    .trim()
            };
            let mut materials = Vec::new();
            for (label, column, part) in [
                ("单词", word, VocabularyPart::Word),
                ("例句", example, VocabularyPart::Example),
            ] {
                let source = format!("{name} · 第 {row_number} 行 · {label}");
                let content = text(column);
                let filename_stem = if content.is_empty() {
                    None
                } else if part == VocabularyPart::Word {
                    word_sequence += 1;
                    Some(format!("单词{word_sequence}"))
                } else {
                    sentence_sequence += 1;
                    Some(format!("句子{sentence_sequence}"))
                };
                if let Some(segment_id) =
                    segments.append_named(content, source, SegmentKind::Text, filename_stem)?
                {
                    materials.push(ReviewMaterial {
                        segment_id,
                        source: None,
                        plays: None,
                        part: Some(part),
                        sheet_column: column.map(|column| first_column + column as u32),
                        role: None,
                        question_prompt: false,
                    });
                }
            }
            if !materials.is_empty() {
                id += 1;
                group.entries.push(ReviewEntry {
                    id,
                    prompt: text(word).to_owned(),
                    sheet_row: Some(row_number),
                    materials,
                    ..Default::default()
                });
            }
        }
        if !group.entries.is_empty() {
            groups.push(group);
        }
        sheets.push(layout);
    }
    if !recognized {
        *segments = Segments::default();
        for name in workbook.sheet_names().to_vec() {
            let range = workbook.worksheet_range(&name).context("无法读取工作表")?;
            let (r, c) = range.start().unwrap_or_default();
            for (y, x, cell) in range.used_cells() {
                segments.append_named(
                    &cell.to_string(),
                    format!(
                        "{name} · 第 {} 行第 {} 列",
                        r as usize + y + 1,
                        c as usize + x + 1
                    ),
                    SegmentKind::Text,
                    None,
                )?;
            }
        }
        return Ok(None);
    }
    let mut review = ManuscriptReview::new(ReviewKind::Vocabulary, groups);
    review.rows = rows;
    review.sheets = sheets;
    Ok(Some(review))
}

fn vocabulary_columns(row: &[calamine::Data]) -> Option<(Option<usize>, Option<usize>)> {
    let headers = row
        .iter()
        .enumerate()
        .filter_map(|(index, cell)| Some((index, cell.get_string()?.trim())))
        .collect::<Vec<_>>();
    let find = |keywords: &[&str]| -> Option<usize> {
        for keyword in keywords {
            if let Some((index, _)) = headers.iter().find(|(_, header)| header == keyword) {
                return Some(*index);
            }
        }
        for keyword in keywords {
            if let Some((index, _)) = headers
                .iter()
                .find(|(_, header)| header.contains(keyword) && !header.contains("释义"))
            {
                return Some(*index);
            }
        }
        None
    };
    let word = find(&["单词名称", "单词"]);
    let example = find(&["例句"]);
    // 旧版要求「单词名称」和「例句」同时存在才算词汇表，单列工作表不参与。
    (word.is_some() && example.is_some()).then_some((word, example))
}

fn check_xlsx_size(path: &Path) -> Result<()> {
    check_xlsx_size_with_limit(path, MAX_XML_BYTES)
}

fn check_xlsx_size_with_limit(path: &Path, max_xml_bytes: u64) -> Result<()> {
    let mut zip = ZipArchive::new(File::open(path)?).context("文件格式有误")?;
    ensure!(zip.len() <= 2_048, "工作簿包含过多内容");
    let mut xml_bytes = 0_u64;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let name = entry.name()?.to_owned();
        let lower = name.to_ascii_lowercase();
        let is_rels = lower.ends_with(".rels");
        if !lower.ends_with(".xml") && !is_rels {
            continue;
        }
        let remaining = max_xml_bytes.saturating_sub(xml_bytes);
        // calamine 按 workbook.xml.rels 的原样路径读取工作表，因此大小写与目录都不能作为放行依据。
        let is_sheet = !is_rels
            && lower.starts_with("xl/")
            && ![
                "sharedstrings",
                "styles",
                "theme",
                "drawing",
                "chart",
                "workbook.xml",
            ]
            .iter()
            .any(|skip| lower.contains(skip));
        let read = if is_sheet {
            check_sheet_bounds(&mut entry, remaining)?
        } else {
            std::io::copy(
                &mut (&mut entry).take(remaining.saturating_add(1)),
                &mut std::io::sink(),
            )?
        };
        xml_bytes = xml_bytes.saturating_add(read);
        ensure!(xml_bytes <= max_xml_bytes, "表格正文过大，请拆分工作簿");
    }
    Ok(())
}

fn parse_cell_reference(reference: &str) -> Result<(u32, u32)> {
    let reference = reference.replace('$', "");
    let column = reference.bytes().take_while(u8::is_ascii_uppercase);
    let col = column.fold(0_u32, |sum, ch| {
        sum.saturating_mul(26)
            .saturating_add(u32::from(ch - b'A' + 1))
    });
    let row = reference
        .trim_start_matches(|c: char| c.is_ascii_uppercase())
        .parse::<u32>()
        .ok();
    match row {
        Some(row) if col <= MAX_WORKBOOK_COLUMNS && row <= MAX_WORKBOOK_ROWS => Ok((col, row)),
        _ => bail!("工作表范围过大，请删除空白区域或拆分工作簿"),
    }
}

fn check_sheet_bounds(sheet: impl Read, max_bytes: u64) -> Result<u64> {
    let limit = max_bytes.saturating_add(1);
    let mut reader = XmlReader::from_reader(BufReader::new(sheet.take(limit)));
    let mut buffer = Vec::new();
    let mut current_row = 0_u32;
    let mut current_col = 0_u32;
    loop {
        let event = match reader.read_event_into(&mut buffer) {
            Ok(event) => event,
            Err(error) => {
                let remaining = reader.into_inner().into_inner().limit();
                ensure!(remaining > 0, "表格正文过大，请拆分工作簿");
                return Err(error.into());
            }
        };
        match event {
            Event::Start(element) | Event::Empty(element) => match element.local_name().as_ref() {
                "row" => {
                    let mut explicit_row = None;
                    for attribute in element.attributes() {
                        let attribute = attribute?;
                        if attribute.key.as_ref() == "r" {
                            let value = attribute.normalized_value(XmlVersion::Implicit1_0)?;
                            let (col, row) = parse_cell_reference(&value)?;
                            ensure!(col == 0, "工作表范围过大，请删除空白区域或拆分工作簿");
                            explicit_row = Some(row);
                        }
                    }
                    current_row = explicit_row.unwrap_or_else(|| current_row.saturating_add(1));
                    ensure!(
                        current_row <= MAX_WORKBOOK_ROWS,
                        "工作表范围过大，请删除空白区域或拆分工作簿"
                    );
                    current_col = 0;
                }
                "c" => {
                    let mut explicit_col = None;
                    for attribute in element.attributes() {
                        let attribute = attribute?;
                        if attribute.key.as_ref() == "r" {
                            let value = attribute.normalized_value(XmlVersion::Implicit1_0)?;
                            let (col, _row) = parse_cell_reference(&value)?;
                            explicit_col = Some(col);
                        }
                    }
                    current_col = explicit_col.unwrap_or_else(|| current_col.saturating_add(1));
                    ensure!(
                        current_col <= MAX_WORKBOOK_COLUMNS && current_row <= MAX_WORKBOOK_ROWS,
                        "工作表范围过大，请删除空白区域或拆分工作簿"
                    );
                }
                "dimension" => {
                    for attribute in element.attributes() {
                        let attribute = attribute?;
                        if matches!(attribute.key.as_ref(), "r" | "ref") {
                            let value = attribute.normalized_value(XmlVersion::Implicit1_0)?;
                            for reference in value.split(':') {
                                parse_cell_reference(reference)?;
                            }
                        }
                    }
                }
                _ => {}
            },
            Event::DocType(_) => bail!("表格含不支持的 XML 声明"),
            Event::Eof => {
                let remaining = reader.into_inner().into_inner().limit();
                let bytes_read = limit.saturating_sub(remaining);
                ensure!(bytes_read <= max_bytes, "表格正文过大，请拆分工作簿");
                return Ok(bytes_read);
            }
            _ => {}
        }
        buffer.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn check_sheet_bounds_rejects_implicit_row_and_column_overflow() {
        let mut many_cols = String::from("<worksheet><sheetData><row>");
        for _ in 0..=MAX_WORKBOOK_COLUMNS {
            many_cols.push_str("<c/>");
        }
        many_cols.push_str("</row></sheetData></worksheet>");
        assert!(check_sheet_bounds(many_cols.as_bytes(), MAX_XML_BYTES).is_err());

        let mut many_rows = String::from("<worksheet><sheetData>");
        for _ in 0..=MAX_WORKBOOK_ROWS {
            many_rows.push_str("<row/>");
        }
        many_rows.push_str("</sheetData></worksheet>");
        assert!(check_sheet_bounds(many_rows.as_bytes(), MAX_XML_BYTES).is_err());

        let valid = "<worksheet><sheetData><row><c/><c/></row><row><c r=\"IV2\"/></row></sheetData></worksheet>";
        assert!(check_sheet_bounds(valid.as_bytes(), MAX_XML_BYTES).is_ok());
    }

    #[test]
    fn check_xlsx_size_enforces_actual_decompressed_byte_limit() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let mut zip = zip::ZipWriter::new(file.reopen()?);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("xl/worksheets/sheet1.xml", options)?;
        let sheet = format!(
            "<worksheet><sheetData><row><c><v>{}</v></c></row></sheetData></worksheet>",
            "a".repeat(2048)
        );
        zip.write_all(sheet.as_bytes())?;
        zip.finish()?;

        assert!(check_xlsx_size_with_limit(file.path(), 512).is_err());
        assert!(check_xlsx_size_with_limit(file.path(), 4096).is_ok());
        Ok(())
    }
}
