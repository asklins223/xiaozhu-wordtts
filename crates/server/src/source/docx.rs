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
    pub drawing_owners: HashMap<Vec<usize>, u32>,
    pub drawing_textboxes: Vec<super::drawing::TextBoxLayout>,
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
        drawing_owners: HashMap::new(),
        drawing_textboxes: Vec::new(),
    };
    let mut bytes_read = 0;
    let mut total_chars = 0;
    let mut tables: BTreeMap<u32, (Node<'_, '_>, SourceSpan)> = BTreeMap::new();
    let mut diagram = Vec::new();
    let mut diagram_images = Vec::new();
    let mut diagram_image_complete = true;
    let mut diagram_span = None::<SourceSpan>;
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
        let (text, marked_red) = paragraph_text(node);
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
        let shapes = drawing_row(node);
        if let Some(shapes) = shapes {
            if let Some(path) = source_path.as_ref() {
                result.drawing_owners.insert(path.clone(), number);
            }
            result
                .drawing_textboxes
                .extend(super::drawing::paragraph_textboxes(node, number));
            if diagram_span.is_none() {
                diagram_span = Some(SourceSpan::paragraph(number));
            }
            diagram_span.as_mut().unwrap().last = number;
            if !shapes.is_empty() {
                diagram.push(shapes);
                match super::drawing::render_paragraph(node) {
                    Ok(Some(image)) => diagram_images.push(image),
                    Ok(None) => diagram_image_complete = false,
                    Err(_) => {
                        diagram_image_complete = false;
                    }
                }
            }
        } else if !text.is_empty() || !related_images.is_empty() {
            finish_diagram(
                &mut result,
                &mut diagram_span,
                &mut diagram,
                &mut diagram_images,
                &mut diagram_image_complete,
            );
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
        if !text.is_empty() || has_images {
            result.paragraphs.push(Paragraph {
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
            });
        }
    }
    finish_diagram(
        &mut result,
        &mut diagram_span,
        &mut diagram,
        &mut diagram_images,
        &mut diagram_image_complete,
    );
    for (table, source) in tables.into_values() {
        let rows = table
            .children()
            .filter(|node| word(*node, "tr"))
            .map(|row| {
                row.children()
                    .filter(|node| word(*node, "tc"))
                    .map(|cell| {
                        cell.children()
                            .filter(|node| word(*node, "p"))
                            .map(|paragraph| paragraph_text(paragraph).0)
                            .filter(|text| !text.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .collect::<Vec<_>>()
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
    let value = *counters.entry(key.clone()).or_insert(start - 1) + 1;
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

fn paragraph_text(paragraph: Node<'_, '_>) -> (String, Vec<Range<usize>>) {
    let mut text = String::new();
    let mut marked = Vec::new();
    for run in paragraph
        .descendants()
        .filter(|node| word(*node, "r") && belongs_to(*node, paragraph))
    {
        let red = child(run, "rPr")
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
    let leading = text.len() - text.trim_start().len();
    let end = text.trim_end().len();
    marked.retain(|range| range.end > leading && range.start < end);
    for range in &mut marked {
        range.start = range.start.saturating_sub(leading);
        range.end = range.end.min(end) - leading;
    }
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
            let text = textbox
                .descendants()
                .filter(|node| word(*node, "p"))
                .map(|node| paragraph_text(node).0)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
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

fn finish_diagram(
    docx: &mut Docx,
    span: &mut Option<SourceSpan>,
    rows: &mut Vec<Vec<String>>,
    images: &mut Vec<Vec<u8>>,
    image_complete: &mut bool,
) {
    if rows.is_empty() {
        *span = None;
        images.clear();
        *image_complete = true;
        return;
    }
    let Some(source) = span.take() else {
        rows.clear();
        images.clear();
        *image_complete = true;
        return;
    };
    let id = docx.figures.len() as u32 + 1;
    let rows = std::mem::take(rows);
    docx.figures.push(ReviewFigure {
        id,
        source,
        content: ReviewFigureContent::Diagram { rows },
    });
    if *image_complete
        && !images.is_empty()
        && let Some(bytes) = super::drawing::combine_vertical(images)
    {
        docx.images.push(ExtractedImage {
            id,
            format: ReviewImageFormat::Png,
            bytes,
        });
    }
    images.clear();
    *image_complete = true;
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
