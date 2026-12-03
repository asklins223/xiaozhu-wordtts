use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, ensure};
use oxml_layout::{Rect, Transform, walk};
use rdocx_layout::{PositionedElement, SourceNodeId, WordLayoutResult, WordStory};
use roxmltree::Document as XmlDocument;
use sha2::{Digest, Sha256};
use wordtts_protocol::{
    ManuscriptReview, ReviewDocumentBlock, ReviewDocumentPage, ReviewDocumentRender,
    ReviewFigureContent,
};
use zip::{ZipArchive, result::ZipError};

use super::{ExtractedImage, MAX_XML_BYTES};

const WORD_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const CJK: &str = "CJK";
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

pub fn render(
    path: &Path,
    review: &mut ManuscriptReview,
    extracted: &[ExtractedImage],
    drawing_owners: &HashMap<Vec<usize>, u32>,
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
    let layout =
        document.layout_with_fonts_aliases_and_bundled_fallback(&font_refs, &alias_refs)?;
    let images = oxml_pdf::render_all_pages(&layout.layout, 144.0);
    ensure!(
        images.len() == layout.layout.pages.len(),
        "原文页面渲染数量不一致"
    );
    let pages = render_pages(review, &layout, extracted, drawing_owners);
    ensure!(!pages.is_empty(), "原文渲染没有生成页面");
    review.render = Some(ReviewDocumentRender { pages });
    Ok(Some(ReviewPageAsset { pages: images }))
}

fn caller_fonts(path: &Path) -> Result<CallerFonts> {
    select_fonts(declared_fonts(path)?, font_path)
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

fn fallback_cjk() -> Result<&'static [u8]> {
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
) -> Vec<ReviewDocumentPage> {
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
    let diagrams: Vec<_> = review
        .figures
        .iter()
        .filter(|figure| matches!(figure.content, ReviewFigureContent::Diagram { .. }))
        .collect();
    let mut diagram_bounds = BTreeMap::<(usize, u32, u32), Fragment>::new();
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
            for (&page, fragment) in &node.fragments {
                diagram_bounds
                    .entry((page, diagram.source.first, diagram.id))
                    .or_default()
                    .include(fragment.x, fragment.y, fragment.width, fragment.height);
            }
        }
        if path.story != WordStory::Document {
            continue;
        }
        if let Some(&paragraph) = path_to_paragraph.get(path.children.as_slice()) {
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
        .filter(|p| p.source_path.is_empty() && !p.text.is_empty())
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
            let page = fragment.physical_page - 1;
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
    layout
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
        .collect()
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
}
