use anyhow::{Context, Result, ensure};
use wordtts_protocol::{Job, ReviewFigure, ReviewFigureContent, ReviewImageFormat};

use crate::store::Store;

pub(super) fn figure_source(
    store: &Store,
    job: &Job,
    figure: &ReviewFigure,
) -> Result<std::path::PathBuf> {
    match &figure.content {
        ReviewFigureContent::Image { format } => {
            Ok(store.review_image_path(job.id, figure.id, *format))
        }
        ReviewFigureContent::Diagram { .. } => {
            let path = store.review_image_path(job.id, figure.id, ReviewImageFormat::Png);
            ensure!(path.is_file(), "思维导图没有完整的矢量截图；已停止截图上传");
            Ok(path)
        }
        ReviewFigureContent::Table { .. } | ReviewFigureContent::ParagraphRange { .. } => {
            rendered_figure(store, job, figure)
        }
        ReviewFigureContent::Unavailable => {
            anyhow::bail!("题目引用的配图无法读取，请先修复原文核对")
        }
    }
}

pub(super) fn rendered_figure(
    store: &Store,
    job: &Job,
    figure: &ReviewFigure,
) -> Result<std::path::PathBuf> {
    let render = store
        .review_layout(job.id)?
        .render
        .context("文稿缺少真实页面渲染")?;
    let pages = render
        .pages
        .iter()
        .enumerate()
        .filter_map(|(index, page)| {
            let blocks = page
                .blocks
                .iter()
                .filter(|block| figure.source.contains(block.paragraph))
                .collect::<Vec<_>>();
            (!blocks.is_empty()).then_some((index, page, blocks))
        })
        .collect::<Vec<_>>();
    ensure!(!pages.is_empty(), "无法定位配图所在原文页");
    let mut pieces = Vec::new();
    for (position, (page_index, page, blocks)) in pages.iter().enumerate() {
        let left = blocks
            .iter()
            .map(|block| block.x)
            .fold(f32::INFINITY, f32::min);
        let top = blocks
            .iter()
            .map(|block| block.y)
            .fold(f32::INFINITY, f32::min);
        let right = blocks
            .iter()
            .map(|block| block.x + block.width)
            .fold(f32::NEG_INFINITY, f32::max);
        let bottom = blocks
            .iter()
            .map(|block| block.y + block.height)
            .fold(f32::NEG_INFINITY, f32::max);
        ensure!(right > left && bottom > top, "原文配图块尺寸无效");
        // 表格跨页时按页裁出各自的部分再纵向拼接，只在整张图外侧留白；
        // 留白不得越过相邻正文块，避免把导图下方的句子截进图片。
        let first = position == 0;
        let last = position + 1 == pages.len();
        let above = page
            .blocks
            .iter()
            .filter(|block| !figure.source.contains(block.paragraph))
            .map(|block| block.y + block.height)
            .filter(|end| *end <= top)
            .fold(f32::NEG_INFINITY, f32::max);
        let below = page
            .blocks
            .iter()
            .filter(|block| !figure.source.contains(block.paragraph))
            .map(|block| block.y)
            .filter(|start| *start >= bottom)
            .fold(f32::INFINITY, f32::min);
        let top_pad = if first {
            if above.is_finite() {
                4_f32.min((top - above).max(0.))
            } else {
                4.
            }
        } else {
            0.
        };
        let bottom_pad = if last {
            if below.is_finite() {
                4_f32.min((below - bottom).max(0.))
            } else {
                4.
            }
        } else {
            0.
        };
        let source = store.review_page_path(job.id, *page_index as u32 + 1);
        let image = image::open(&source)
            .context("无法读取原文页面图片")?
            .into_rgba8();
        let scale_x = image.width() as f32 / page.width;
        let scale_y = image.height() as f32 / page.height;
        let x = ((left - 4.).max(0.) * scale_x).floor() as u32;
        let mut y = ((top - top_pad).max(0.) * scale_y).floor() as u32;
        if first && above.is_finite() && top - 4. < above {
            y = ((top - top_pad).max(0.) * scale_y).ceil() as u32;
        }
        let right = (((right + 4.).min(page.width)) * scale_x).ceil() as u32;
        let mut bottom_px = (((bottom + bottom_pad).min(page.height)) * scale_y).ceil() as u32;
        if last && below.is_finite() && bottom + 4. > below {
            bottom_px = (((bottom + bottom_pad).min(page.height)) * scale_y).floor() as u32;
        }
        ensure!(right > x && bottom_px > y, "原文配图块尺寸无效");
        pieces.push(image::imageops::crop_imm(&image, x, y, right - x, bottom_px - y).to_image());
    }
    let width = pieces.iter().map(|piece| piece.width()).max().unwrap_or(0);
    let height = pieces.iter().map(|piece| piece.height()).sum::<u32>();
    ensure!(width > 0 && height > 0, "原文配图块尺寸无效");
    let mut combined =
        image::RgbaImage::from_pixel(width, height, image::Rgba([255, 255, 255, 255]));
    let mut y = 0;
    for piece in &pieces {
        image::imageops::overlay(&mut combined, piece, 0, i64::from(y));
        y += piece.height();
    }
    let directory = store.job_dir(job.id).join("review/generated");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{}.png", figure.id));
    combined.save(&path).context("无法生成原文配图")?;
    Ok(path)
}
