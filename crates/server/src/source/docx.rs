use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use roxmltree::{Document, Node, ParsingOptions};
use wordtts_protocol::{
    MAX_DOCUMENT_CHARS, ReviewFigure, ReviewFigureContent, ReviewImageFormat, SourceSpan,
};
use zip::ZipArchive;
use zip::result::ZipError;

use super::{MAX_XML_BYTES, is_heading};

const MAX_PARAGRAPHS: usize = 20_000;
const MAX_MEDIA_BYTES: u64 = 12 * 1024 * 1024;
const MAX_TOTAL_MEDIA_BYTES: u64 = 48 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Paragraph {
    pub number: u32,
    pub text: String,
    pub heading: bool,
    pub heading_format: bool,
    pub centered: bool,
    pub table: bool,
    pub automatic_number: bool,
    pub numbering_number: Option<u16>,
    pub marked_red: Vec<Range<usize>>,
    pub source_path: Option<Vec<usize>>,
}

impl Paragraph {
    pub fn span(&self) -> SourceSpan {
        SourceSpan::paragraph(self.number)
    }

    pub fn red_in(&self, start: usize, end: usize) -> bool {
        self.marked_red
            .iter()
            .any(|range| range.start < end && start < range.end)
    }
}

pub struct ExtractedImage {
    pub id: u32,
    pub format: ReviewImageFormat,
    pub bytes: Vec<u8>,
}

pub(super) struct Docx {
    pub paragraphs: Vec<Paragraph>,
    pub figures: Vec<ReviewFigure>,
    pub images: Vec<ExtractedImage>,
    pub drawings: super::drawing::Drawings,
}

pub(super) fn read(path: &Path) -> Result<Docx> {
    let mut zip = ZipArchive::new(File::open(path)?).context("无法读取 DOCX 文件")?;
    let xml =
        read_xml(&mut zip, "word/document.xml", MAX_XML_BYTES)?.context("DOCX 缺少文档正文")?;
    let document = parse_xml(&xml).context("DOCX 正文格式有误")?;
    let styles = read_xml(&mut zip, "word/styles.xml", 4 * 1024 * 1024)?;
    let heading_styles = match &styles {
        Some(xml) => parse_xml(xml)?
            .descendants()
            .filter(|node| word(*node, "style") && attr(*node, "type") == Some("paragraph"))
            .filter(|node| {
                child(*node, "name")
                    .and_then(|name| attr(name, "val"))
                    .is_some_and(is_heading)
            })
            .filter_map(|node| attr(node, "styleId").map(ToOwned::to_owned))
            .collect::<std::collections::HashSet<_>>(),
        None => Default::default(),
    };
    let numbering = read_xml(&mut zip, "word/numbering.xml", 4 * 1024 * 1024)?;
    let numbering = numbering.as_deref().map(parse_numbering).transpose()?;
    let numbering = numbering.unwrap_or_default();
    let mut counters: HashMap<(String, u8), i64> = HashMap::new();
    let relationships = read_xml(&mut zip, "word/_rels/document.xml.rels", 1024 * 1024)?;
    let relationships = relationships.as_deref().map(parse_xml).transpose()?;
    let image_paths: HashMap<_, _> = relationships
        .iter()
        .flat_map(Document::descendants)
        .filter(|node| {
            named(*node, "Relationship") && attr(*node, "TargetMode") != Some("External")
        })
        .filter(|node| attr(*node, "Type").is_some_and(|kind| kind.ends_with("/image")))
        .filter_map(|node| Some((attr(node, "Id")?, attr(node, "Target")?)))
        .collect();

    let mut result = Docx {
        paragraphs: Vec::new(),
        figures: Vec::new(),
        images: Vec::new(),
        drawings: Default::default(),
    };
    let mut bytes_read = 0;
    let mut total_chars = 0;
    let mut tables: BTreeMap<u32, (Node<'_, '_>, SourceSpan)> = BTreeMap::new();
    let mut diagram = Vec::new();
    let mut pending: Option<PendingParagraph<'_, '_>> = None;
    let body = document
        .root_element()
        .children()
        .find(|node| word(*node, "body"))
        .context("DOCX 缺少文档正文")?;
    let paragraphs = body.descendants().filter(|node| {
        word(*node, "p")
            && node
                .ancestors()
                .skip(1)
                .all(|ancestor| !word(ancestor, "p") && visible(ancestor))
    });
    for (index, node) in paragraphs.enumerate() {
        ensure!(index < MAX_PARAGRAPHS, "DOCX 正文段落过多，请拆分文档");
        let number = index as u32 + 1;
        let properties = child(node, "pPr");
        let style = properties
            .and_then(|props| child(props, "pStyle"))
            .and_then(|style| attr(style, "val"));
        let heading = style
            .is_some_and(|style| heading_styles.contains(style) || is_heading(style))
            || properties
                .and_then(|props| child(props, "outlineLvl"))
                .and_then(|level| attr(level, "val"))
                .is_some_and(|value| value.parse::<u8>().is_ok_and(|level| level < 9));
        let centered = properties
            .and_then(|props| child(props, "jc"))
            .and_then(|jc| attr(jc, "val"))
            == Some("center");
        let num_pr = properties.and_then(|props| child(props, "numPr"));
        let automatic_number = num_pr
            .and_then(|props| child(props, "numId"))
            .and_then(|id| attr(id, "val"))
            .is_some_and(|id| id != "0");
        let numbering_number = num_pr.and_then(|props| {
            let num_id = child(props, "numId").and_then(|id| attr(id, "val"))?;
            if num_id == "0" {
                return None;
            }
            let level = child(props, "ilvl")
                .and_then(|node| attr(node, "val"))
                .and_then(|value| value.parse::<u8>().ok())
                .unwrap_or(0);
            numbering_number(&numbering, &mut counters, num_id, level)
        });
        let source_path = paragraph_source_path(node, body);
        let (raw_text, raw_marked) = paragraph_text_raw(node);
        let (text, marked_red) = trim_paragraph(&raw_text, &raw_marked);
        let chars = text.chars().count();
        total_chars += chars;
        ensure!(
            total_chars <= MAX_DOCUMENT_CHARS,
            "DOCX 正文过长，请拆分文档"
        );
        let related_images: Vec<_> = node
            .descendants()
            .filter(|item| belongs_to(*item, node))
            .filter_map(|item| match item.tag_name().name() {
                "blip" => attr(item, "embed").or_else(|| attr(item, "link")),
                "imagedata" => attr(item, "id"),
                _ => None,
            })
            .collect();
        let row = drawing_row(node);
        let has_row = row.is_some();
        if has_row {
            if let Some(path) = source_path.as_ref() {
                result.drawings.owners.insert(path.clone(), number);
            }
            result
                .drawings
                .textboxes
                .extend(super::drawing::paragraph_textboxes(node, number));
        } else if !text.is_empty() || !related_images.is_empty() {
            finish_diagram(&mut result, &mut diagram);
        }
        // 两排文本框之间的空段也可能单独放置了括号或连接线。
        if has_row || !diagram.is_empty() {
            diagram.push(DiagramParagraph {
                node,
                number,
                body_index: match source_path.as_deref() {
                    Some([index]) => Some(*index),
                    _ => None,
                },
                row,
            });
        }
        let table = node
            .ancestors()
            .skip(1)
            .find(|ancestor| word(*ancestor, "tbl"));
        if let Some(table) = table {
            tables
                .entry(table.id().get())
                .and_modify(|(_, span)| span.last = number)
                .or_insert((table, SourceSpan::paragraph(number)));
        }
        let has_images = !related_images.is_empty();
        for relationship in related_images {
            let id = result.figures.len() as u32 + 1;
            let content = match image_paths
                .get(relationship)
                .and_then(|target| media_path(target))
            {
                Some(path) => match read_image(&mut zip, &path, &mut bytes_read, id)? {
                    Some(image) => {
                        let format = image.format;
                        result.images.push(image);
                        ReviewFigureContent::Image { format }
                    }
                    None => ReviewFigureContent::Unavailable,
                },
                None => ReviewFigureContent::Unavailable,
            };
            result.figures.push(ReviewFigure {
                id,
                source: SourceSpan::paragraph(number),
                content,
            });
        }
        let break_suppressed = paragraph_break_suppressed(node);
        let can_merge = !has_images && !has_row;
        if can_merge
            && pending
                .as_ref()
                .is_some_and(|prev| prev.parent == node.parent())
        {
            let prev = pending.as_mut().unwrap();
            let offset = prev.raw_text.len();
            prev.raw_text.push_str(&raw_text);
            prev.raw_marked.extend(
                raw_marked
                    .into_iter()
                    .map(|range| (range.start + offset)..(range.end + offset)),
            );
            prev.paragraph.heading_format = prev.paragraph.heading
                || (prev.paragraph.heading_format
                    && prev.raw_text.trim().chars().count() <= 95
                    && (text.is_empty() || runs_emphasized(node)));
            if !break_suppressed {
                result.paragraphs.push(pending.take().unwrap().finish());
            }
            continue;
        }
        if let Some(prev) = pending.take() {
            result.paragraphs.push(prev.finish());
        }
        if !text.is_empty() || has_images {
            let paragraph = Paragraph {
                number,
                text,
                heading,
                heading_format: heading || (chars <= 95 && runs_emphasized(node)),
                centered,
                table: table.is_some(),
                automatic_number,
                numbering_number,
                marked_red,
                source_path,
            };
            if break_suppressed && can_merge {
                pending = Some(PendingParagraph {
                    parent: node.parent(),
                    paragraph,
                    raw_text,
                    raw_marked,
                });
            } else {
                result.paragraphs.push(paragraph);
            }
        }
    }
    if let Some(prev) = pending.take() {
        result.paragraphs.push(prev.finish());
    }
    finish_diagram(&mut result, &mut diagram);
    for (table, source) in tables.into_values() {
        let rows = table
            .children()
            .filter(|node| word(*node, "tr"))
            .map(|row| -> Vec<String> {
                let cells = row
                    .children()
                    .filter(|node| word(*node, "tc"))
                    .map(|cell| {
                        let text = join_paragraphs(cell.children().filter(|node| word(*node, "p")));
                        let merged = child(cell, "tcPr")
                            .and_then(|properties| child(properties, "gridSpan"))
                            .and_then(|span| attr(span, "val"))
                            .and_then(|value| value.parse::<u32>().ok())
                            .is_some_and(|value| value > 1);
                        (text, merged)
                    })
                    .collect::<Vec<_>>();
                // 合并单元格的表格靠空单元格占位，去掉它们后标题和内容才能对齐显示。
                if cells.iter().any(|(_, merged)| *merged) {
                    cells
                        .into_iter()
                        .filter(|(text, _)| !text.is_empty())
                        .map(|(text, _)| text)
                        .collect()
                } else {
                    cells.into_iter().map(|(text, _)| text).collect()
                }
            })
            .filter(|cells| cells.iter().any(|cell| !cell.is_empty()))
            .collect::<Vec<_>>();
        if !rows.is_empty() {
            result.figures.push(ReviewFigure {
                id: result.figures.len() as u32 + 1,
                source,
                content: ReviewFigureContent::Table { rows },
            });
        }
    }
    Ok(result)
}

fn runs_emphasized(paragraph: Node<'_, '_>) -> bool {
    let runs = paragraph.children().filter(|run| {
        word(*run, "r")
            && !child(*run, "rPr").is_some_and(|props| prop_enabled(props, "vanish"))
            && run.children().any(|text| {
                word(text, "t") && text.text().is_some_and(|text| !text.trim().is_empty())
            })
    });
    let mut seen = false;
    let mut all_bold = true;
    let mut all_large = true;
    for run in runs {
        seen = true;
        let style = child(run, "rPr");
        all_bold &= style
            .and_then(|style| child(style, "b"))
            .is_some_and(|bold| !matches!(attr(bold, "val"), Some("0" | "false" | "off")));
        all_large &= style
            .and_then(|style| child(style, "sz"))
            .and_then(|size| attr(size, "val"))
            .and_then(|size| size.parse::<u16>().ok())
            .is_some_and(|size| size >= 28);
    }
    seen && (all_bold || all_large)
}

#[derive(Default)]
struct NumberingModel {
    /// (abstractNumId, level) -> start value
    starts: HashMap<(String, u8), i64>,
    /// (abstractNumId, level) -> numFmt
    formats: HashMap<(String, u8), String>,
    /// numId -> (abstractNumId, level overrides)
    definitions: HashMap<String, (String, HashMap<u8, i64>)>,
}

fn parse_numbering(xml: &str) -> Result<NumberingModel> {
    let document = parse_xml(xml).context("DOCX 编号定义格式有误")?;
    let mut model = NumberingModel::default();
    for abstract_num in document
        .descendants()
        .filter(|node| named(*node, "abstractNum"))
    {
        let Some(abstract_id) = abstract_num
            .attributes()
            .find(|attr| attr.name() == "abstractNumId")
            .map(|attr| attr.value().to_owned())
        else {
            continue;
        };
        for level in abstract_num.children().filter(|node| named(*node, "lvl")) {
            let index = level
                .attributes()
                .find(|attr| attr.name() == "ilvl")
                .and_then(|attr| attr.value().parse::<u8>().ok())
                .unwrap_or(0);
            let start = child(level, "start")
                .and_then(|node| attr(node, "val"))
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(1);
            let format = child(level, "numFmt")
                .and_then(|node| attr(node, "val"))
                .unwrap_or("decimal")
                .to_owned();
            model.starts.insert((abstract_id.clone(), index), start);
            model.formats.insert((abstract_id.clone(), index), format);
        }
    }
    for num in document.descendants().filter(|node| named(*node, "num")) {
        let Some(num_id) = num
            .attributes()
            .find(|attr| attr.name() == "numId")
            .map(|attr| attr.value().to_owned())
        else {
            continue;
        };
        let Some(abstract_id) = child(num, "abstractNumId")
            .and_then(|node| attr(node, "val"))
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        let mut overrides = HashMap::new();
        for level in num.children().filter(|node| named(*node, "lvlOverride")) {
            let index = level
                .attributes()
                .find(|attr| attr.name() == "ilvl")
                .and_then(|attr| attr.value().parse::<u8>().ok())
                .unwrap_or(0);
            if let Some(start) = child(level, "startOverride")
                .and_then(|node| attr(node, "val"))
                .and_then(|value| value.parse::<i64>().ok())
            {
                overrides.insert(index, start);
            }
        }
        model.definitions.insert(num_id, (abstract_id, overrides));
    }
    Ok(model)
}

/// 返回本段的自动十进制编号；项目符号/非十进制格式返回 None。
fn numbering_number(
    model: &NumberingModel,
    counters: &mut HashMap<(String, u8), i64>,
    num_id: &str,
    level: u8,
) -> Option<u16> {
    let (abstract_id, overrides) = model.definitions.get(num_id)?;
    let format = model
        .formats
        .get(&(abstract_id.clone(), level))
        .map(String::as_str)
        .unwrap_or("decimal");
    if !matches!(format, "decimal" | "decimalZero") {
        return None;
    }
    let start = overrides
        .get(&level)
        .copied()
        .or_else(|| model.starts.get(&(abstract_id.clone(), level)).copied())
        .unwrap_or(1);
    let key = (num_id.to_owned(), level);
    let entry = counters
        .entry(key)
        .or_insert_with(|| start.saturating_sub(1));
    *entry = entry.saturating_add(1);
    let value = *entry;
    // 进入更高层级后，较低层级通常会重新从起点计数。
    counters.retain(|(id, other), _| !(id == num_id && *other > level));
    u16::try_from(value).ok()
}

fn read_xml(archive: &mut ZipArchive<File>, path: &str, limit: u64) -> Result<Option<String>> {
    let file = match archive.by_name(path) {
        Ok(file) => file,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(file.size() <= limit, "DOCX 内部文档过大");
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= limit, "DOCX 内部文档过大");
    Ok(Some(text))
}

fn parse_xml(xml: &str) -> Result<Document<'_>, roxmltree::Error> {
    Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 400_000,
        },
    )
}

struct PendingParagraph<'a, 'input> {
    parent: Option<Node<'a, 'input>>,
    paragraph: Paragraph,
    raw_text: String,
    raw_marked: Vec<Range<usize>>,
}

impl PendingParagraph<'_, '_> {
    fn finish(mut self) -> Paragraph {
        let (text, marked_red) = trim_paragraph(&self.raw_text, &self.raw_marked);
        self.paragraph.text = text;
        self.paragraph.marked_red = marked_red;
        self.paragraph
    }
}

fn prop_enabled(props: Node<'_, '_>, name: &str) -> bool {
    child(props, name).is_some_and(|node| !matches!(attr(node, "val"), Some("0" | "false" | "off")))
}

/// 修订模式下删除段落标记（`pPr/rPr/del`）或样式分隔符（`specVanish`/`vanish`）
/// 在 Word/WPS 中不产生可见换行，需要与下一同级段落合并。
fn paragraph_break_suppressed(paragraph: Node<'_, '_>) -> bool {
    child(paragraph, "pPr")
        .and_then(|props| child(props, "rPr"))
        .is_some_and(|rpr| {
            child(rpr, "del").is_some()
                || child(rpr, "moveFrom").is_some()
                || prop_enabled(rpr, "specVanish")
                || prop_enabled(rpr, "vanish")
        })
}

fn join_paragraphs<'a, 'input: 'a>(paragraphs: impl Iterator<Item = Node<'a, 'input>>) -> String {
    let mut lines = Vec::new();
    let mut current = String::new();
    for paragraph in paragraphs {
        let (raw, _) = paragraph_text_raw(paragraph);
        current.push_str(&raw);
        if !paragraph_break_suppressed(paragraph) {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_owned());
            }
            current.clear();
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        lines.push(trimmed.to_owned());
    }
    lines.join("\n")
}

fn paragraph_text_raw(paragraph: Node<'_, '_>) -> (String, Vec<Range<usize>>) {
    let mut text = String::new();
    let mut marked = Vec::new();
    for run in paragraph
        .descendants()
        .filter(|node| word(*node, "r") && belongs_to(*node, paragraph))
    {
        let props = child(run, "rPr");
        if props.is_some_and(|props| prop_enabled(props, "vanish")) {
            continue;
        }
        let red = props
            .and_then(|props| child(props, "color"))
            .and_then(|color| attr(color, "val"))
            .is_some_and(is_red);
        let start = text.len();
        for item in run.children() {
            if word(item, "t") {
                text.extend(item.text().unwrap_or("").chars().filter(|character| {
                    !matches!(
                        character,
                        '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{2060}'
                    )
                }));
            } else if word(item, "br") || word(item, "cr") {
                text.push('\n');
            } else if word(item, "tab") {
                text.push(' ');
            }
        }
        if red && start < text.len() {
            marked.push(start..text.len());
        }
    }
    (text, marked)
}

fn trim_paragraph(text: &str, marked: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let leading = text.len() - text.trim_start().len();
    let end = text.trim_end().len();
    let marked = marked
        .iter()
        .filter(|range| range.end > leading && range.start < end)
        .map(|range| range.start.saturating_sub(leading)..(range.end.min(end) - leading))
        .collect();
    (text.trim().to_owned(), marked)
}

fn is_red(value: &str) -> bool {
    // 旧版 text_utils.is_red_color：红≥180 且绿/蓝≤110，避免橙/粉被当正确选项。
    value.len() == 6
        && u32::from_str_radix(value, 16).is_ok_and(|rgb| {
            let (red, green, blue) = (rgb >> 16, (rgb >> 8) & 255, rgb & 255);
            red >= 180 && green <= 110 && blue <= 110 && red >= green + 70 && red >= blue + 70
        })
}

fn drawing_row(paragraph: Node<'_, '_>) -> Option<Vec<String>> {
    // 旧版暴露全部 txbxContent（含内联文本框与无形状文本框），不只是浮动形状。
    let mut boxes = Vec::new();
    for container in paragraph.descendants().filter(|node| {
        (named(*node, "anchor") || named(*node, "inline")) && belongs_to(*node, paragraph)
    }) {
        let position = if named(container, "anchor") {
            child(container, "positionH")
                .and_then(|node| child(node, "posOffset"))
                .and_then(|node| node.text()?.parse::<i64>().ok())
                .unwrap_or(0)
        } else {
            0
        };
        for textbox in container.descendants().filter(|node| {
            named(*node, "txbxContent") && !node.ancestors().any(|node| named(node, "Fallback"))
        }) {
            let text = join_paragraphs(textbox.descendants().filter(|node| word(*node, "p")));
            if !text.is_empty() {
                boxes.push((position, text));
            }
        }
    }
    boxes.sort_by_key(|(position, _)| *position);
    (!boxes.is_empty()).then(|| boxes.into_iter().map(|(_, text)| text).collect())
}

fn paragraph_source_path(node: Node<'_, '_>, body: Node<'_, '_>) -> Option<Vec<usize>> {
    let mut path = Vec::new();
    let mut current = node;
    while current != body {
        let parent = current.parent()?;
        let index = source_child_index(parent, current)?;
        path.push(index);
        current = parent;
    }
    path.reverse();
    Some(path)
}

fn media_path(target: &str) -> Option<PathBuf> {
    // 关系目标相对于 word/document.xml，媒体实际存放在 word/media/ 下。
    let target = target.strip_prefix('/').unwrap_or(target);
    let path = if target.starts_with("word/") {
        target.to_owned()
    } else {
        format!("word/{target}")
    };
    let path = Path::new(&path);
    (!path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }))
    .then(|| path.to_path_buf())
}

fn read_image(
    archive: &mut ZipArchive<File>,
    path: &Path,
    bytes_read: &mut u64,
    id: u32,
) -> Result<Option<ExtractedImage>> {
    let name = path.to_string_lossy();
    let mut entry = match archive.by_name(&name) {
        Ok(entry) => entry,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error).context("读取配图失败"),
    };
    if entry.size() > MAX_MEDIA_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    (&mut entry)
        .take(MAX_MEDIA_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MEDIA_BYTES
        || bytes_read.saturating_add(bytes.len() as u64) > MAX_TOTAL_MEDIA_BYTES
    {
        return Ok(None);
    }
    let format = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        ReviewImageFormat::Png
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        ReviewImageFormat::Jpeg
    } else {
        return Ok(None);
    };
    *bytes_read += bytes.len() as u64;
    Ok(Some(ExtractedImage { id, format, bytes }))
}

pub(super) struct DiagramParagraph<'a, 'input> {
    pub node: Node<'a, 'input>,
    pub body_index: Option<usize>,
    number: u32,
    row: Option<Vec<String>>,
}

fn finish_diagram(docx: &mut Docx, paragraphs: &mut Vec<DiagramParagraph<'_, '_>>) {
    let mut parts = std::mem::take(paragraphs);
    let Some(end) = parts.iter().rposition(|part| part.row.is_some()) else {
        return;
    };
    parts.truncate(end + 1);
    let source = SourceSpan {
        first: parts[0].number,
        last: parts[end].number,
    };
    let id = docx.figures.len() as u32 + 1;
    let anchored = super::drawing::AnchoredDiagram::read(id, &parts);
    let (rows, text_nodes): (Vec<_>, Vec<_>) = parts
        .into_iter()
        .filter_map(|part| Some((part.row?, part.node)))
        .unzip();
    docx.figures.push(ReviewFigure {
        id,
        source,
        content: ReviewFigureContent::Diagram { rows },
    });
    if let Some(diagram) = anchored {
        docx.drawings.anchored.push(diagram);
        return;
    }
    let images = text_nodes
        .into_iter()
        .map(|node| super::drawing::render_paragraph(node).ok().flatten())
        .collect::<Option<Vec<_>>>();
    if let Some(bytes) = images.and_then(|images| super::drawing::combine_vertical(&images)) {
        docx.images.push(ExtractedImage {
            id,
            format: ReviewImageFormat::Png,
            bytes,
        });
    }
}

fn source_child_index(parent: Node<'_, '_>, child: Node<'_, '_>) -> Option<usize> {
    let relevant = |node: Node<'_, '_>| match parent.tag_name().name() {
        "body" => matches!(node.tag_name().name(), "p" | "tbl" | "sdt"),
        "tbl" => node.tag_name().name() == "tr",
        "tr" => node.tag_name().name() == "tc",
        "tc" | "sdt" => matches!(node.tag_name().name(), "p" | "tbl" | "sdt"),
        _ => false,
    };
    parent
        .children()
        .filter(|node| node.is_element() && relevant(*node))
        .position(|node| node.id() == child.id())
}

fn belongs_to(node: Node<'_, '_>, paragraph: Node<'_, '_>) -> bool {
    for ancestor in node.ancestors() {
        if ancestor == paragraph {
            return true;
        }
        if word(ancestor, "p") || !visible(ancestor) {
            return false;
        }
    }
    false
}

fn visible(node: Node<'_, '_>) -> bool {
    !named(node, "Fallback") && !word(node, "del") && !word(node, "moveFrom")
}

fn word(node: Node<'_, '_>, name: &str) -> bool {
    named(node, name)
        && node.tag_name().namespace().is_some_and(|namespace| {
            namespace.ends_with("/wordprocessingml/2006/main")
                || namespace.ends_with("/wordprocessingml/main")
        })
}

fn named(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|node| named(*node, name))
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name() == name)
        .map(|attribute| attribute.value())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn write_docx_with_numbering(
        document_xml: &str,
        numbering_xml: Option<&str>,
    ) -> Result<tempfile::NamedTempFile> {
        let file = tempfile::NamedTempFile::new()?;
        let mut zip = zip::ZipWriter::new(file.reopen()?);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("word/document.xml", options)?;
        zip.write_all(document_xml.as_bytes())?;
        if let Some(numbering_xml) = numbering_xml {
            zip.start_file("word/numbering.xml", options)?;
            zip.write_all(numbering_xml.as_bytes())?;
        }
        zip.finish()?;
        Ok(file)
    }

    fn write_docx(document_xml: &str) -> Result<tempfile::NamedTempFile> {
        write_docx_with_numbering(document_xml, None)
    }

    #[test]
    fn numbering_increments_consecutively_and_resets_lower_levels() -> Result<()> {
        let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
    </w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0">
      <w:start w:val="-9223372036854775808"/>
      <w:numFmt w:val="decimal"/>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="1">
    <w:abstractNumId w:val="0"/>
  </w:num>
  <w:num w:numId="2">
    <w:abstractNumId w:val="1"/>
  </w:num>
</w:numbering>"#;
        let document_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>First</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Second</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Third</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Sub one</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Sub two</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Fourth</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Sub reset</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr>
      <w:r><w:t>Extreme start</w:t></w:r>
    </w:p>
  </w:body>
</w:document>"#;
        let file = write_docx_with_numbering(document_xml, Some(numbering_xml))?;
        let docx = read(file.path())?;
        let numbers: Vec<_> = docx.paragraphs.iter().map(|p| p.numbering_number).collect();
        assert_eq!(
            numbers,
            [
                Some(1),
                Some(2),
                Some(3),
                Some(1),
                Some(2),
                Some(4),
                Some(1),
                None,
            ]
        );
        Ok(())
    }

    #[test]
    fn merges_paragraphs_with_deleted_or_vanished_breaks_and_skips_hidden_runs() -> Result<()> {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>听力原文：</w:t></w:r></w:p>
    <w:p>
      <w:pPr><w:rPr><w:del w:id="1" w:author="editor" w:date="2026-12-18T00:00:00Z"/></w:rPr></w:pPr>
      <w:r><w:t>(M)</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:rPr><w:vanish/></w:rPr><w:t>(W)</w:t></w:r>
      <w:r><w:t>Hello, my name is Leo.</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:rPr><w:specVanish/></w:rPr></w:pPr>
      <w:r><w:t>Part A </w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>Part B</w:t></w:r>
    </w:p>
  </w:body>
</w:document>"#;
        let file = write_docx(xml)?;
        let docx = read(file.path())?;
        let texts: Vec<_> = docx.paragraphs.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(
            texts,
            ["听力原文：", "(M)Hello, my name is Leo.", "Part A Part B"]
        );
        assert!(docx.paragraphs[2].red_in(7, 13));
        assert!(!docx.paragraphs[2].red_in(0, 7));
        Ok(())
    }
}
