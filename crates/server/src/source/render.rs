use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, ensure};
use image::imageops::FilterType;
use oxml_layout::{Rect, Transform, walk};
use rdocx_layout::{PositionedElement, SourceNodeId, WordLayoutResult, WordStory};
use roxmltree::Document as XmlDocument;
use sha2::{Digest, Sha256};
use wordtts_protocol::{
    ManuscriptReview, ReviewDocumentBlock, ReviewDocumentPage, ReviewDocumentRender,
    ReviewFigureContent,
};
use zip::{ZipArchive, result::ZipError};

use super::drawing::{TextAlign, TextBoxLayout};
use super::{ExtractedImage, MAX_XML_BYTES};

const WORD_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const CJK: &str = "CJK";
const EMU_PER_POINT: f32 = 12_700.0;
// Noto Sans CJK SC, Sans2.004. License: assets/fonts/NotoSansCJK-OFL.txt.
const FALLBACK_CJK_XZ: &[u8] = include_bytes!("../../assets/fonts/NotoSansCJKsc-Regular.otf.xz");
type CallerFonts = (
    Vec<(&'static str, Cow<'static, [u8]>)>,
    Vec<(String, &'static str)>,
);

pub struct ReviewPageAsset {
    pub pages: Vec<Vec<u8>>,
}

#[derive(Default)]
struct NodeLayout {
    text: String,
    fragments: BTreeMap<usize, Fragment>,
}

#[derive(Default)]
struct Fragment {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Fragment {
    fn include(&mut self, x: f32, y: f32, width: f32, height: f32) {
        if self.width <= 0.0 || self.height <= 0.0 {
            *self = Self {
                x,
                y,
                width,
                height,
            };
            return;
        }
        let right = self.x + self.width;
        let bottom = self.y + self.height;
        self.x = self.x.min(x);
        self.y = self.y.min(y);
        self.width = right.max(x + width) - self.x;
        self.height = bottom.max(y + height) - self.y;
    }
}

pub(super) fn render(
    path: &Path,
    review: &mut ManuscriptReview,
    extracted: &mut Vec<ExtractedImage>,
    drawings: &super::drawing::Drawings,
) -> Result<Option<ReviewPageAsset>> {
    let document = rdocx::Document::open(path)?;
    let (fonts, aliases) = caller_fonts(path)?;
    let font_refs = fonts
        .iter()
        .map(|(family, bytes)| (*family, bytes.as_ref()))
        .collect::<Vec<_>>();
    let alias_refs = aliases
        .iter()
        .map(|(from, to)| (from.as_str(), *to))
        .collect::<Vec<_>>();
    let mut layout =
        document.layout_with_fonts_aliases_and_bundled_fallback(&font_refs, &alias_refs)?;
    let mut placed = BTreeSet::new();
    for diagram in &drawings.anchored {
        match diagram.place(&mut layout, review) {
            Ok(image) => {
                placed.insert(image.id);
                extracted.push(image);
            }
            Err(error) => eprintln!("浮动导图渲染失败：{error:#}"),
        }
    }
    let mut page_images = oxml_pdf::render_all_pages(&layout.layout, 144.0);
    ensure!(
        page_images.len() == layout.layout.pages.len(),
        "原文页面渲染数量不一致"
    );
    let (mut pages, diagram_images) = render_pages(
        review,
        &layout,
        extracted,
        &drawings.owners,
        &drawings.textboxes,
        &page_images,
        &placed,
    );
    for (id, bytes) in diagram_images {
        // DrawingML extraction retains the complete vector map. A page screenshot crop can
        // miss shape borders or text when Word's layout engine reports incomplete bounds,
        // so only use it when no complete extracted image exists.
        if !extracted.iter().any(|image| image.id == id) {
            extracted.push(ExtractedImage {
                id,
                format: wordtts_protocol::ReviewImageFormat::Png,
                bytes,
            });
        }
    }
    insert_inline_diagrams(review, &mut pages, &mut page_images, extracted, &placed)?;
    ensure!(!pages.is_empty(), "原文渲染没有生成页面");
    review.render = Some(ReviewDocumentRender { pages });
    Ok(Some(ReviewPageAsset { pages: page_images }))
}

fn caller_fonts(path: &Path) -> Result<CallerFonts> {
    select_fonts(declared_fonts(path)?, font_path)
}

fn insert_inline_diagrams(
    review: &ManuscriptReview,
    pages: &mut [ReviewDocumentPage],
    page_images: &mut [Vec<u8>],
    extracted: &[ExtractedImage],
    placed: &BTreeSet<u32>,
) -> Result<()> {
    let mut diagrams = review
        .figures
        .iter()
        .filter(|figure| {
            !placed.contains(&figure.id)
                && matches!(figure.content, ReviewFigureContent::Diagram { .. })
        })
        .collect::<Vec<_>>();
    diagrams.sort_by_key(|figure| figure.source.first);

    for figure in diagrams {
        let Some(image) = extracted.iter().find(|image| image.id == figure.id) else {
            continue;
        };
        let Some((page_index, block)) = pages.iter().enumerate().find_map(|(index, page)| {
            page.blocks
                .iter()
                .find(|block| block.figure_id == Some(figure.id))
                .cloned()
                .map(|block| (index, block))
        }) else {
            continue;
        };
        let Some(page_image) = page_images.get(page_index) else {
            continue;
        };
        let Some(page) = pages.get(page_index) else {
            continue;
        };
        let (updated_page, added_height) =
            match insert_diagram_at_anchor(page_image, page, &block, &image.bytes) {
                Ok(Some(inserted)) => inserted,
                Ok(None) => continue,
                Err(error) => {
                    eprintln!("内联导图渲染失败：{error:#}");
                    continue;
                }
            };
        page_images[page_index] = updated_page;
        let page = &mut pages[page_index];
        page.height += added_height;
        for later in &mut page.blocks {
            if later.figure_id != Some(figure.id) && later.paragraph > figure.source.last {
                later.y += added_height;
            }
        }
    }
    Ok(())
}

fn insert_diagram_at_anchor(
    page_bytes: &[u8],
    page: &ReviewDocumentPage,
    block: &ReviewDocumentBlock,
    image_bytes: &[u8],
) -> Result<Option<(Vec<u8>, f32)>> {
    let original = image::load_from_memory(page_bytes)?.into_rgba8();
    let diagram = image::load_from_memory(image_bytes)?.into_rgba8();
    ensure!(
        page.width > 0.0 && page.height > 0.0,
        "原文配图页面尺寸无效"
    );
    ensure!(
        block.width > 0.0 && block.height > 0.0,
        "原文思维导图定位尺寸无效"
    );
    let scale_x = original.width() as f32 / page.width;
    let scale_y = original.height() as f32 / page.height;
    let top = (block.y * scale_y)
        .round()
        .clamp(0.0, original.height() as f32) as u32;
    let added_height = block.height;
    let insert_height = (added_height * scale_y).round().max(1.0) as u32;
    let output_height = original.height().saturating_add(insert_height);
    let mut output = image::RgbaImage::from_pixel(
        original.width(),
        output_height,
        image::Rgba([255, 255, 255, 255]),
    );
    if top > 0 {
        let upper = image::imageops::crop_imm(&original, 0, 0, original.width(), top).to_image();
        image::imageops::overlay(&mut output, &upper, 0, 0);
    }
    let lower_height = original.height().saturating_sub(top);
    if lower_height > 0 {
        let lower =
            image::imageops::crop_imm(&original, 0, top, original.width(), lower_height).to_image();
        image::imageops::overlay(&mut output, &lower, 0, i64::from(top + insert_height));
    }

    let target_width = (block.width * scale_x).round().max(1.0) as u32;
    let target_height = insert_height;
    let scale = (target_width as f32 / diagram.width() as f32)
        .min(target_height as f32 / diagram.height() as f32);
    let width = (diagram.width() as f32 * scale).round().max(1.0) as u32;
    let height = (diagram.height() as f32 * scale).round().max(1.0) as u32;
    let diagram = image::imageops::resize(
        &diagram,
        width,
        height,
        image::imageops::FilterType::Lanczos3,
    );
    let x = (block.x * scale_x).round().max(0.0) as u32 + target_width.saturating_sub(width) / 2;
    let y = top + insert_height.saturating_sub(height) / 2;
    image::imageops::overlay(&mut output, &diagram, i64::from(x), i64::from(y));

    let mut encoded = Vec::new();
    image::DynamicImage::ImageRgba8(output)
        .write_to(
            &mut std::io::Cursor::new(&mut encoded),
            image::ImageFormat::Png,
        )
        .context("原文思维导图页面编码失败")?;
    Ok(Some((encoded, added_height)))
}

fn select_fonts(
    names: BTreeSet<String>,
    locate: impl Fn(&str) -> Option<PathBuf>,
) -> Result<CallerFonts> {
    let mut selected = BTreeMap::<&str, Vec<String>>::new();
    // Theme defaults and Word files without a font table still need a CJK fallback.
    selected.insert(CJK, Vec::new());
    for name in names {
        if let Some(family) = font_family(&name) {
            let aliases = selected.entry(family).or_default();
            if name != family {
                aliases.push(name);
            }
        }
    }
    let mut fonts = Vec::new();
    let mut aliases = Vec::new();
    for (family, names) in selected {
        let bytes = locate(family).and_then(|path| std::fs::read(path).ok());
        let bytes = if let Some(bytes) = bytes.filter(|bytes| !bytes.is_empty()) {
            Cow::Owned(bytes)
        } else if family == CJK {
            Cow::Borrowed(fallback_cjk()?)
        } else {
            continue;
        };
        fonts.push((family, bytes));
        aliases.extend(names.into_iter().map(|name| (name, family)));
    }
    Ok((fonts, aliases))
}

pub(super) fn fallback_cjk() -> Result<&'static [u8]> {
    static FONT: OnceLock<io::Result<Vec<u8>>> = OnceLock::new();
    FONT.get_or_init(|| {
        let mut font = Vec::new();
        xz2::read::XzDecoder::new(FALLBACK_CJK_XZ)
            .read_to_end(&mut font)
            .map(|_| font)
    })
    .as_deref()
    .map_err(|error| anyhow::anyhow!("无法解压内置中文字体：{error}"))
}

fn declared_fonts(path: &Path) -> Result<BTreeSet<String>> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    let mut names = BTreeSet::new();
    for name in [
        "word/fontTable.xml",
        "word/document.xml",
        "word/styles.xml",
        "word/numbering.xml",
    ] {
        let file = match archive.by_name(name) {
            Ok(file) => file,
            Err(ZipError::FileNotFound) => continue,
            Err(error) => return Err(error.into()),
        };
        let mut xml = String::new();
        file.take(MAX_XML_BYTES + 1).read_to_string(&mut xml)?;
        ensure!(
            xml.len() as u64 <= MAX_XML_BYTES,
            "原文字体定义过大：{name}"
        );
        let document = XmlDocument::parse(&xml)?;
        for node in document
            .descendants()
            .filter(|node| node.tag_name().namespace() == Some(WORD_NS))
        {
            let attributes: &[&str] = match node.tag_name().name() {
                "font" => &["name"],
                "rFonts" => &["ascii", "hAnsi", "eastAsia", "cs"],
                "sym" => &["font"],
                _ => continue,
            };
            names.extend(
                attributes
                    .iter()
                    .filter_map(|attr| node.attribute((WORD_NS, *attr)))
                    .map(str::to_owned),
            );
        }
    }
    Ok(names)
}

fn font_family(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "times new roman" => Some("Times New Roman"),
        "arial" => Some("Arial"),
        "courier new" => Some("Courier New"),
        "tahoma" => Some("Tahoma"),
        "wingdings" => Some("Wingdings"),
        "wingdings 2" => Some("Wingdings 2"),
        "wingdings 3" => Some("Wingdings 3"),
        "webdings" => Some("Webdings"),
        "symbol" => Some("Symbol"),
        "segoe ui symbol" | "apple symbols" => Some("Unicode Symbols"),
        _ if is_cjk_family(name, &lower) => Some(CJK),
        _ => None,
    }
}

// 样例文档实际用到的中文、日文中文字体名统一收敛到一个系统 CJK 兜底：
// 缺字回退只覆盖子集内字符，中文整段方框都来自没加载中文字体。
fn is_cjk_family(name: &str, lower: &str) -> bool {
    [
        "宋体",
        "黑体",
        "楷体",
        "等线",
        "汉仪",
        "仿宋",
        "苹方",
        "明朝",
        "ゴシック",
        "微软雅黑",
    ]
    .iter()
    .any(|marker| name.contains(marker))
        || [
            "simsun",
            "simhei",
            "kaiti",
            "fangsong",
            "noto sans cjk",
            "noto serif cjk",
            "yahei",
            "pingfang",
            "stheiti",
            "arial unicode",
            "hiragino",
            "yu gothic",
            "ms gothic",
            "ｍｓ ゴシック",
            "dengxian",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
}

#[cfg(target_os = "macos")]
fn font_path(family: &str) -> Option<PathBuf> {
    let candidates: &[&str] = match family {
        "Times New Roman" => &["/System/Library/Fonts/Supplemental/Times New Roman.ttf"],
        "Arial" => &["/System/Library/Fonts/Supplemental/Arial.ttf"],
        "Courier New" => &["/System/Library/Fonts/Supplemental/Courier New.ttf"],
        "Tahoma" => &["/System/Library/Fonts/Supplemental/Tahoma.ttf"],
        "Wingdings" => &["/System/Library/Fonts/Supplemental/Wingdings.ttf"],
        "Wingdings 2" => &["/System/Library/Fonts/Supplemental/Wingdings 2.ttf"],
        "Wingdings 3" => &["/System/Library/Fonts/Supplemental/Wingdings 3.ttf"],
        "Webdings" => &["/System/Library/Fonts/Supplemental/Webdings.ttf"],
        "Symbol" => &["/System/Library/Fonts/Symbol.ttf"],
        "Unicode Symbols" => &["/System/Library/Fonts/Apple Symbols.ttf"],
        CJK => &[
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/System/Library/Fonts/Supplemental/Songti.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Medium.ttc",
        ],
        _ => return None,
    };
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

#[cfg(target_os = "windows")]
fn font_path(family: &str) -> Option<PathBuf> {
    let root =
        std::env::var_os("WINDIR").map_or_else(|| PathBuf::from("C:/Windows"), PathBuf::from);
    let files: &[&str] = match family {
        "Times New Roman" => &["times.ttf"],
        "Arial" => &["arial.ttf"],
        "Courier New" => &["cour.ttf"],
        "Tahoma" => &["tahoma.ttf"],
        "Wingdings" => &["wingding.ttf"],
        "Wingdings 2" => &["WINGDNG2.TTF"],
        "Wingdings 3" => &["WINGDNG3.TTF"],
        "Webdings" => &["webdings.ttf"],
        "Symbol" => &["symbol.ttf"],
        "Unicode Symbols" => &["seguisym.ttf"],
        CJK => &["simsun.ttc", "msyh.ttc", "simhei.ttf", "arialuni.ttf"],
        _ => return None,
    };
    files
        .iter()
        .map(|file| root.join("Fonts").join(file))
        .find(|path| path.is_file())
}

#[cfg(target_os = "linux")]
fn font_path(family: &str) -> Option<PathBuf> {
    let candidates: &[&str] = match family {
        "Times New Roman" => &[
            "/usr/share/fonts/truetype/msttcorefonts/Times_New_Roman.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSerif-Regular.ttf",
        ],
        "Arial" => &[
            "/usr/share/fonts/truetype/msttcorefonts/Arial.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
        ],
        "Courier New" => &[
            "/usr/share/fonts/truetype/msttcorefonts/Courier_New.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationMono-Regular.ttf",
        ],
        CJK => &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        ],
        "Unicode Symbols" => &["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"],
        _ => return None,
    };
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

fn render_pages(
    review: &ManuscriptReview,
    layout: &WordLayoutResult,
    extracted: &[ExtractedImage],
    drawing_owners: &HashMap<Vec<usize>, u32>,
    drawing_textboxes: &[TextBoxLayout],
    page_images: &[Vec<u8>],
    placed: &BTreeSet<u32>,
) -> (Vec<ReviewDocumentPage>, HashMap<u32, Vec<u8>>) {
    let mut nodes: BTreeMap<SourceNodeId, NodeLayout> = BTreeMap::new();
    let mut drawn_images: HashMap<Vec<u8>, Vec<(usize, Rect)>> = HashMap::new();
    for (page, frame) in layout.layout.pages.iter().enumerate() {
        walk(&frame.elements, &mut |element, transform| match element {
            PositionedElement::Text(run) => collect_run(page, run, *transform, &mut nodes),
            PositionedElement::MultilingualText(run) => {
                collect_run(page, &run.legacy_projection(), *transform, &mut nodes);
            }
            PositionedElement::Image { rect, data, .. } if !extracted.is_empty() => {
                drawn_images
                    .entry(Sha256::digest(data).to_vec())
                    .or_default()
                    .push((page, transform.transform_rect_bbox(*rect)));
            }
            _ => {}
        });
    }
    let mut blocks = vec![Vec::new(); layout.layout.pages.len()];
    let path_to_paragraph: HashMap<_, _> = review
        .paragraphs
        .iter()
        .filter(|paragraph| !paragraph.source_path.is_empty())
        .map(|paragraph| (paragraph.source_path.as_slice(), paragraph.number))
        .collect();
    let mut unmatched = HashMap::<String, Option<&NodeLayout>>::new();
    let mut mapped_paragraphs = BTreeSet::new();
    let diagrams: Vec<_> = review
        .figures
        .iter()
        .filter(|figure| {
            !placed.contains(&figure.id)
                && matches!(figure.content, ReviewFigureContent::Diagram { .. })
        })
        .collect();
    let separated_diagrams = diagrams
        .iter()
        .filter(|diagram| {
            drawing_owners
                .values()
                .filter(|number| diagram.source.contains(**number))
                .count()
                > 1
        })
        .map(|diagram| diagram.id)
        .collect::<BTreeSet<_>>();
    let mut diagram_bounds = BTreeMap::<(usize, u32, u32), Fragment>::new();
    let mut diagram_boxes = BTreeMap::<(usize, u32), Vec<Fragment>>::new();
    let mut text_fragments = BTreeMap::<(usize, u32, u32, usize), Fragment>::new();
    for (id, node) in &nodes {
        let Some(path) = layout.source_node(*id) else {
            continue;
        };
        if let WordStory::TextBox {
            part_name,
            owner_children,
        } = &path.story
            && part_name.trim_start_matches('/') == "word/document.xml"
            && let Some(&owner) = (1..owner_children.len())
                .rev()
                .find_map(|len| drawing_owners.get(&owner_children[..len]))
            && let Some(diagram) = diagrams
                .iter()
                .find(|diagram| diagram.source.contains(owner))
        {
            if !separated_diagrams.contains(&diagram.id) {
                for (&page, fragment) in &node.fragments {
                    diagram_bounds
                        .entry((page, diagram.source.first, diagram.id))
                        .or_default()
                        .include(fragment.x, fragment.y, fragment.width, fragment.height);
                }
                continue;
            }
            let textbox = drawing_textboxes.iter().enumerate().find(|(_, textbox)| {
                textbox.owner == owner && text_matches(&textbox.text, &node.text)
            });
            for (&page, fragment) in &node.fragments {
                if let Some((textbox_index, _)) = textbox {
                    text_fragments
                        .entry((page, diagram.id, owner, textbox_index))
                        .or_default()
                        .include(fragment.x, fragment.y, fragment.width, fragment.height);
                } else {
                    let rect = padded_text_rect(fragment);
                    diagram_bounds
                        .entry((page, diagram.source.first, diagram.id))
                        .or_default()
                        .include(rect.x, rect.y, rect.width, rect.height);
                    diagram_boxes
                        .entry((page, diagram.id))
                        .or_default()
                        .push(rect);
                }
            }
        }
        if path.story != WordStory::Document {
            continue;
        }
        if let Some(&paragraph) = path_to_paragraph.get(path.children.as_slice()) {
            mapped_paragraphs.insert(paragraph);
            for (&page, fragment) in &node.fragments {
                push_block(
                    &mut blocks[page],
                    &layout.layout.pages[page],
                    fragment,
                    paragraph,
                    None,
                );
            }
        } else if !node.text.is_empty() {
            // A paragraph outside the supported Word path shapes can still be cited if its
            // exact text uniquely identifies one rendered block.
            unmatched
                .entry(normalize(&node.text))
                .and_modify(|candidate| *candidate = None)
                .or_insert(Some(node));
        }
    }
    let mut candidates = HashMap::<String, Option<u32>>::new();
    for paragraph in review
        .paragraphs
        .iter()
        .filter(|p| !mapped_paragraphs.contains(&p.number) && !p.text.is_empty())
    {
        candidates
            .entry(normalize(&paragraph.text))
            .and_modify(|candidate| *candidate = None)
            .or_insert(Some(paragraph.number));
    }
    for (text, number) in candidates {
        if let (Some(number), Some(Some(node))) = (number, unmatched.get(&text)) {
            for (&page, fragment) in &node.fragments {
                push_block(
                    &mut blocks[page],
                    &layout.layout.pages[page],
                    fragment,
                    number,
                    None,
                );
            }
        }
    }
    for ((page, id, _owner, textbox_index), fragment) in text_fragments {
        let Some(textbox) = drawing_textboxes.get(textbox_index) else {
            continue;
        };
        let rect = textbox_rect(textbox, &fragment);
        if let Some(diagram) = diagrams.iter().find(|diagram| diagram.id == id) {
            diagram_bounds
                .entry((page, diagram.source.first, id))
                .or_default()
                .include(rect.x, rect.y, rect.width, rect.height);
        }
        diagram_boxes.entry((page, id)).or_default().push(rect);
    }
    for diagram in &diagrams {
        if diagram_bounds.keys().any(|(_, _, id)| *id == diagram.id) {
            continue;
        }
        let Some(anchor) = drawing_owners
            .iter()
            .find(|(_, owner)| diagram.source.contains(**owner))
            .and_then(|(path, _)| path.first())
        else {
            continue;
        };
        let Some(owner) = drawing_owners
            .values()
            .find(|owner| diagram.source.contains(**owner))
        else {
            continue;
        };
        let Some(textbox) = drawing_textboxes
            .iter()
            .find(|textbox| textbox.owner == *owner)
        else {
            continue;
        };
        let width = textbox.width / EMU_PER_POINT;
        let height = textbox.height / EMU_PER_POINT;
        if width <= 0.0 || height <= 0.0 || !width.is_finite() || !height.is_finite() {
            continue;
        }
        for fragment in layout.body_layout_fragments(*anchor).unwrap_or_default() {
            let Some(page) = fragment.physical_page.checked_sub(1) else {
                continue;
            };
            if page >= blocks.len() {
                continue;
            }
            diagram_bounds.insert(
                (page, diagram.source.first, diagram.id),
                Fragment {
                    x: fragment.x as f32,
                    y: fragment.y as f32,
                    width,
                    height,
                },
            );
        }
    }
    let mut original_images = HashMap::<Vec<u8>, Vec<(u32, u32)>>::new();
    for image in extracted {
        if let Some(figure) = review.figures.iter().find(|figure| figure.id == image.id) {
            original_images
                .entry(Sha256::digest(&image.bytes).to_vec())
                .or_default()
                .push((figure.source.first, figure.id));
        }
    }
    for (digest, mut original) in original_images {
        let Some(mut drawn) = drawn_images
            .remove(&digest)
            .filter(|drawn| drawn.len() == original.len())
        else {
            continue;
        };
        original.sort_unstable();
        drawn.sort_by(|(page, rect), (other_page, other_rect)| {
            page.cmp(other_page)
                .then_with(|| rect.y.total_cmp(&other_rect.y))
                .then_with(|| rect.x.total_cmp(&other_rect.x))
        });
        for ((number, figure), (page, rect)) in original.into_iter().zip(drawn) {
            let fragment = Fragment {
                x: rect.x as f32,
                y: rect.y as f32,
                width: rect.width as f32,
                height: rect.height as f32,
            };
            push_block(
                &mut blocks[page],
                &layout.layout.pages[page],
                &fragment,
                number,
                Some(figure),
            );
        }
    }
    let diagram_images = render_separated_diagram_images(
        layout,
        page_images,
        &diagrams,
        drawing_owners,
        &diagram_boxes,
        &diagram_bounds,
    );
    for ((page, paragraph, id), fragment) in diagram_bounds {
        push_block(
            &mut blocks[page],
            &layout.layout.pages[page],
            &fragment,
            paragraph,
            Some(id),
        );
    }
    for table in review
        .figures
        .iter()
        .filter(|figure| matches!(figure.content, ReviewFigureContent::Table { .. }))
    {
        let start = review
            .paragraphs
            .partition_point(|paragraph| paragraph.number < table.source.first);
        let Some(body_index) = review.paragraphs[start..]
            .iter()
            .take_while(|paragraph| paragraph.number <= table.source.last)
            .find_map(|paragraph| match paragraph.source_path.as_slice() {
                [body, _, _, _] if paragraph.table => Some(*body),
                _ => None,
            })
        else {
            continue;
        };
        for fragment in layout.body_layout_fragments(body_index).unwrap_or_default() {
            let Some(page) = fragment.physical_page.checked_sub(1) else {
                continue;
            };
            if page >= blocks.len() {
                continue;
            }
            let bounds = Fragment {
                x: fragment.x as f32,
                y: fragment.y as f32,
                width: fragment.width as f32,
                height: fragment.height as f32,
            };
            push_block(
                &mut blocks[page],
                &layout.layout.pages[page],
                &bounds,
                table.source.first,
                Some(table.id),
            );
        }
    }
    let pages = layout
        .layout
        .pages
        .iter()
        .enumerate()
        .map(|(index, page)| {
            blocks[index].sort_by_key(|block| (block.paragraph, block.figure_id.is_none()));
            ReviewDocumentPage {
                width: page.width as f32,
                height: page.height as f32,
                blocks: std::mem::take(&mut blocks[index]),
            }
        })
        .collect();
    (pages, diagram_images)
}

fn render_separated_diagram_images(
    layout: &WordLayoutResult,
    page_images: &[Vec<u8>],
    diagrams: &[&wordtts_protocol::ReviewFigure],
    drawing_owners: &HashMap<Vec<usize>, u32>,
    diagram_boxes: &BTreeMap<(usize, u32), Vec<Fragment>>,
    bounds: &BTreeMap<(usize, u32, u32), Fragment>,
) -> HashMap<u32, Vec<u8>> {
    const OUTPUT_WIDTH: u32 = 1800;
    const MAX_OUTPUT_HEIGHT: u32 = 1600;
    const PADDING_POINTS: f32 = 10.0;

    let mut output = HashMap::new();
    for diagram in diagrams {
        let anchor_count = drawing_owners
            .values()
            .filter(|number| diagram.source.contains(**number))
            .count();
        if anchor_count <= 1 {
            continue;
        }
        let fragments = bounds
            .iter()
            .filter(|((_, _, id), _)| *id == diagram.id)
            .collect::<Vec<_>>();
        if fragments.len() != 1 {
            // A map spread across pages cannot be safely reduced to one image.
            continue;
        }
        let ((page_index, _, _), fragment) = fragments[0];
        let (Some(page), Some(bytes)) = (
            layout.layout.pages.get(*page_index),
            page_images.get(*page_index),
        ) else {
            continue;
        };
        let Ok(image) = image::load_from_memory(bytes).map(|image| image.into_rgba8()) else {
            continue;
        };
        let page_width = page.width as f32;
        let page_height = page.height as f32;
        if page_width <= 0.0 || page_height <= 0.0 {
            continue;
        }
        let scale_x = image.width() as f32 / page_width;
        let scale_y = image.height() as f32 / page_height;
        let left = (fragment.x - PADDING_POINTS).max(0.0);
        let top = (fragment.y - PADDING_POINTS).max(0.0);
        let right = (fragment.x + fragment.width + PADDING_POINTS).min(page_width);
        let bottom = (fragment.y + fragment.height + PADDING_POINTS).min(page_height);
        if right <= left || bottom <= top {
            continue;
        }
        let x = (left * scale_x).floor().max(0.0) as u32;
        let y = (top * scale_y).floor().max(0.0) as u32;
        let right = (right * scale_x).ceil().min(image.width() as f32) as u32;
        let bottom = (bottom * scale_y).ceil().min(image.height() as f32) as u32;
        let width = right.saturating_sub(x);
        let height = bottom.saturating_sub(y);
        if width == 0 || height == 0 {
            continue;
        }
        let mut crop = image::imageops::crop_imm(&image, x, y, width, height).to_image();
        let boxes = diagram_boxes
            .get(&(*page_index, diagram.id))
            .map(|boxes| unique_rectangles(boxes))
            .unwrap_or_default();
        draw_map_connectors(&mut crop, &boxes, left, top, scale_x, scale_y);
        for rect in &boxes {
            let rect_x = ((rect.x - left) * scale_x).round() as i32;
            let rect_y = ((rect.y - top) * scale_y).round() as i32;
            let rect_width = (rect.width * scale_x).round().max(1.0) as u32;
            let rect_height = (rect.height * scale_y).round().max(1.0) as u32;
            draw_rectangle_outline(&mut crop, rect_x, rect_y, rect_width, rect_height);
        }
        let scale =
            (OUTPUT_WIDTH as f32 / width as f32).min(MAX_OUTPUT_HEIGHT as f32 / height as f32);
        let output_width = (width as f32 * scale).round().max(1.0) as u32;
        let output_height = (height as f32 * scale).round().max(1.0) as u32;
        let resized =
            image::imageops::resize(&crop, output_width, output_height, FilterType::Lanczos3);
        let mut canvas = image::RgbaImage::from_pixel(
            output_width,
            output_height,
            image::Rgba([255, 255, 255, 255]),
        );
        image::imageops::overlay(&mut canvas, &resized, 0, 0);
        if let Ok(png) = canvas_to_png(canvas) {
            output.insert(diagram.id, png);
        }
    }
    output
}

fn text_matches(source: &str, rendered: &str) -> bool {
    let source = normalize(source);
    let rendered = normalize(rendered);
    source == rendered
        || (rendered.chars().count() >= 8 && source.contains(&rendered))
        || (source.chars().count() >= 8 && rendered.contains(&source))
}

fn textbox_rect(textbox: &TextBoxLayout, fragment: &Fragment) -> Fragment {
    const EMU_PER_POINT: f32 = 12_700.0;
    let width = textbox.width / EMU_PER_POINT;
    let height = textbox.height / EMU_PER_POINT;
    let left_inset = textbox.left_inset / EMU_PER_POINT;
    let top_inset = textbox.top_inset / EMU_PER_POINT;
    let x = match textbox.align {
        TextAlign::Start => fragment.x - left_inset,
        TextAlign::Center => fragment.x + fragment.width / 2.0 - width / 2.0,
        TextAlign::End => fragment.x + fragment.width - width + left_inset,
    };
    let y = if textbox.vertical_center {
        fragment.y + fragment.height / 2.0 - height / 2.0
    } else {
        fragment.y - top_inset
    };
    Fragment {
        x,
        y,
        width,
        height,
    }
}

fn padded_text_rect(fragment: &Fragment) -> Fragment {
    const PADDING: f32 = 4.0;
    Fragment {
        x: fragment.x - PADDING,
        y: fragment.y - PADDING,
        width: fragment.width + PADDING * 2.0,
        height: fragment.height + PADDING * 2.0,
    }
}

fn unique_rectangles(rectangles: &[Fragment]) -> Vec<Fragment> {
    let mut output = Vec::<Fragment>::new();
    for rect in rectangles {
        if output.iter().any(|existing| {
            (existing.x - rect.x).abs() < 0.2
                && (existing.y - rect.y).abs() < 0.2
                && (existing.width - rect.width).abs() < 0.2
                && (existing.height - rect.height).abs() < 0.2
        }) {
            continue;
        }
        output.push(Fragment {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        });
    }
    output
}

fn draw_map_connectors(
    image: &mut image::RgbaImage,
    rectangles: &[Fragment],
    crop_left: f32,
    crop_top: f32,
    scale_x: f32,
    scale_y: f32,
) {
    let root = rectangles
        .iter()
        .min_by(|left, right| left.width.total_cmp(&right.width));
    let Some(root) = root else { return };
    let rows = rectangles
        .iter()
        .filter(|rect| rect.width > root.width * 1.5)
        .collect::<Vec<_>>();
    if rows.len() < 2 {
        return;
    }
    let row_left = rows.iter().map(|rect| rect.x).fold(f32::INFINITY, f32::min);
    let root_right = root.x + root.width;
    if row_left <= root_right {
        return;
    }
    let mut centers = rows
        .iter()
        .map(|rect| (rect.y + rect.height / 2.0, rect.x))
        .collect::<Vec<_>>();
    centers.sort_by(|left, right| left.0.total_cmp(&right.0));
    let bracket = root_right + (row_left - root_right) * 0.55;
    let map = |x: f32, y: f32| {
        (
            ((x - crop_left) * scale_x).round() as i32,
            ((y - crop_top) * scale_y).round() as i32,
        )
    };
    let root_center = root.y + root.height / 2.0;
    let (x1, y1) = map(root_right, root_center);
    let (x2, y2) = map(bracket, root_center);
    draw_line(image, x1, y1, x2, y2);
    let (x1, y1) = map(bracket, centers[0].0);
    let (x2, y2) = map(bracket, centers[centers.len() - 1].0);
    draw_line(image, x1, y1, x2, y2);
    for (center, x) in centers {
        let (x1, y1) = map(bracket, center);
        let (x2, y2) = map(x, center);
        draw_line(image, x1, y1, x2, y2);
    }
}

fn draw_rectangle_outline(image: &mut image::RgbaImage, x: i32, y: i32, width: u32, height: u32) {
    let right = x + width as i32 - 1;
    let bottom = y + height as i32 - 1;
    for offset in 0..2 {
        let offset = offset as i32;
        draw_line(image, x + offset, y + offset, right - offset, y + offset);
        draw_line(
            image,
            x + offset,
            bottom - offset,
            right - offset,
            bottom - offset,
        );
        draw_line(image, x + offset, y + offset, x + offset, bottom - offset);
        draw_line(
            image,
            right - offset,
            y + offset,
            right - offset,
            bottom - offset,
        );
    }
}

fn draw_line(image: &mut image::RgbaImage, x0: i32, y0: i32, x1: i32, y1: i32) {
    let color = image::Rgba([25, 25, 25, 255]);
    let dx = (x1 - x0).abs();
    let dy = (y1 - y0).abs();
    let steps = dx.max(dy).max(1);
    for step in 0..=steps {
        let ratio = step as f32 / steps as f32;
        let x = (x0 as f32 + (x1 - x0) as f32 * ratio).round() as i32;
        let y = (y0 as f32 + (y1 - y0) as f32 * ratio).round() as i32;
        for offset_y in -1..=1 {
            for offset_x in -1..=1 {
                let px = x + offset_x;
                let py = y + offset_y;
                if px >= 0 && py >= 0 && px < image.width() as i32 && py < image.height() as i32 {
                    image.put_pixel(px as u32, py as u32, color);
                }
            }
        }
    }
}

fn canvas_to_png(canvas: image::RgbaImage) -> Result<Vec<u8>> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(canvas).write_to(&mut bytes, image::ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

fn push_block(
    blocks: &mut Vec<ReviewDocumentBlock>,
    page: &rdocx_layout::PageFrame,
    fragment: &Fragment,
    paragraph: u32,
    figure_id: Option<u32>,
) {
    let x = (fragment.x - 2.).max(0.);
    let y = (fragment.y - 1.).max(0.);
    let limit_x = (fragment.x + fragment.width + 2.).min(page.width as f32);
    let limit_y = (fragment.y + fragment.height + 1.).min(page.height as f32);
    if limit_x > x && limit_y > y {
        blocks.push(ReviewDocumentBlock {
            paragraph,
            figure_id,
            x,
            y,
            width: limit_x - x,
            height: limit_y - y,
        });
    }
}

fn collect_run(
    page: usize,
    run: &rdocx_layout::GlyphRun,
    transform: Transform,
    nodes: &mut BTreeMap<SourceNodeId, NodeLayout>,
) {
    let Some(source) = run.source else { return };
    let rect = transform.transform_rect_bbox(Rect {
        x: run.origin.x,
        y: run.origin.y - run.font_size,
        width: run.advances.iter().sum(),
        height: run.font_size * 1.2,
    });
    let node = nodes.entry(source.node).or_default();
    node.text.push_str(&run.text);
    node.fragments.entry(page).or_default().include(
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    );
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn maps_declared_chinese_fonts_to_one_bounded_fallback() {
        for name in [
            "宋体",
            "SimSun",
            "黑体",
            "SimHei",
            "微软雅黑",
            "Microsoft YaHei",
            "楷体",
            "等线",
            "宋体-简",
            "苹方-简",
            "汉仪书宋二KW",
            "Arial Unicode MS",
            "Yu Gothic",
            "ＭＳ 明朝",
        ] {
            assert_eq!(font_family(name), Some("CJK"), "{name}");
        }
        assert_eq!(font_family("Times New Roman"), Some("Times New Roman"));
        assert_eq!(font_family("Unknown Font"), None);
    }

    #[test]
    fn renders_mixed_chinese_and_symbols_without_any_system_font() -> Result<()> {
        let (fonts, _) = select_fonts(BTreeSet::new(), |_| None)?;
        let font_refs = fonts
            .iter()
            .map(|(name, data)| (*name, data.as_ref()))
            .collect::<Vec<_>>();
        let mut document = rdocx::Document::new();
        let text = "English 中文跟读：钟铮，6:30 pm — ‘✓’ · ① ㎡。";
        document.add_paragraph(text);
        let layout = document.layout_with_fonts_aliases_and_bundled_fallback(&font_refs, &[])?;
        let mut drawn = String::new();
        for page in &layout.layout.pages {
            walk(&page.elements, &mut |element, _| {
                let (text, ids) = match element {
                    PositionedElement::Text(run) => (&run.text, &run.glyph_ids),
                    PositionedElement::MultilingualText(run) => (&run.logical_text, &run.glyph_ids),
                    _ => return,
                };
                assert!(ids.iter().all(|&id| id != 0), "缺字：{text}");
                drawn.push_str(text);
            });
        }
        assert_eq!(drawn, text);
        let pages = oxml_pdf::render_all_pages(&layout.layout, 144.0);
        assert_eq!(pages.len(), 1);
        assert!(pages[0].starts_with(b"\x89PNG"));
        Ok(())
    }

    #[test]
    fn declared_chinese_fonts_load_with_or_without_system_fonts() -> Result<()> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/documents/课文跟读-G7-1.docx");
        let (fonts, aliases) = caller_fonts(&path)?;
        assert!(
            fonts
                .iter()
                .any(|(family, bytes)| *family == CJK && !bytes.is_empty()),
        );
        assert!(
            aliases
                .iter()
                .any(|(from, to)| from == "宋体" && *to == CJK)
        );
        Ok(())
    }

    #[test]
    fn reads_only_the_documents_declared_font_names() -> Result<()> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/documents/课文跟读-G7-1.docx");
        let names = declared_fonts(&path)?;
        assert!(names.iter().any(|name| name == "Times New Roman"));
        assert!(names.iter().any(|name| name == "宋体"));
        assert!(names.iter().any(|name| name == "微软雅黑"));
        Ok(())
    }

    #[test]
    fn maps_table_text_when_bookmark_markers_shift_source_paths() -> Result<()> {
        let filename = "七上Starter Unit 1 听说测试题（2026新题型）.docx";
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/documents")
            .join(filename);
        let parsed = super::super::parse(
            &path,
            filename.to_owned(),
            wordtts_protocol::SourceFormat::Docx,
        )?;
        let review = parsed.manuscript.review.context("试卷未生成核对数据")?;
        let table = review
            .figures
            .iter()
            .find(|figure| {
                figure.source.first == 125
                    && matches!(figure.content, ReviewFigureContent::Table { .. })
            })
            .context("未找到 Peter 信息记录表")?;
        let render = review.render.as_ref().context("缺少页面布局")?;
        let blocks = render
            .pages
            .iter()
            .flat_map(|page| &page.blocks)
            .filter(|block| table.source.contains(block.paragraph))
            .collect::<Vec<_>>();
        let paragraphs = blocks
            .iter()
            .map(|block| block.paragraph)
            .collect::<BTreeSet<_>>();
        assert_eq!(paragraphs, (125..=132).collect());
        let top = blocks
            .iter()
            .map(|block| block.y)
            .fold(f32::INFINITY, f32::min);
        let bottom = blocks
            .iter()
            .map(|block| block.y + block.height)
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(bottom - top >= 140., "表格裁图高度不足：{}pt", bottom - top);
        Ok(())
    }

    #[test]
    fn insert_diagram_at_anchor_handles_bottom_edge_without_bailing() -> Result<()> {
        let page_image = canvas_to_png(image::RgbaImage::from_pixel(
            200,
            100,
            image::Rgba([255, 255, 255, 255]),
        ))?;
        let diagram_image = canvas_to_png(image::RgbaImage::from_pixel(
            100,
            40,
            image::Rgba([0, 0, 0, 255]),
        ))?;
        let page = ReviewDocumentPage {
            width: 200.0,
            height: 100.0,
            blocks: Vec::new(),
        };
        let block = ReviewDocumentBlock {
            paragraph: 1,
            figure_id: Some(1),
            x: 10.0,
            y: 100.0,
            width: 100.0,
            height: 40.0,
        };
        let (updated, added) =
            insert_diagram_at_anchor(&page_image, &page, &block, &diagram_image)?
                .context("底部导图应成功插入")?;
        assert_eq!(added, 40.0);
        let decoded = image::load_from_memory(&updated)?;
        assert_eq!(decoded.width(), 200);
        assert_eq!(decoded.height(), 140);
        Ok(())
    }
}
