use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use gpui::{Context, RenderImage};
use uuid::Uuid;
use wordtts_protocol::ReviewImageFormat;

use crate::{Desktop, client::Client};

const PAGE_RADIUS: usize = 4;
const MAX_REQUESTS: usize = 4;
const RECENT_FIGURES: usize = 16;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum AssetKey {
    Page(u32),
    Figure(u32),
}

pub(crate) enum FigureAsset {
    Ready(Arc<RenderImage>),
    Missing(Instant),
}

impl FigureAsset {
    fn can_retry(&self) -> bool {
        matches!(self, Self::Missing(at) if at.elapsed() >= Duration::from_secs(2))
    }
}

#[derive(Default)]
pub(crate) struct AssetRequests {
    active: HashMap<(Uuid, AssetKey), Arc<AtomicBool>>,
}

impl AssetRequests {
    pub(crate) fn cancel(&mut self) {
        for cancelled in self.active.values() {
            cancelled.store(true, Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
pub(crate) struct Gallery {
    images: HashMap<u32, FigureAsset>,
    shown: HashSet<u32>,
    recent: VecDeque<u32>,
}

impl Gallery {
    pub(crate) fn get(&self, id: u32) -> Option<&FigureAsset> {
        self.images.get(&id)
    }

    fn touch(&mut self, id: u32) {
        self.shown.insert(id);
        if self.recent.back() != Some(&id) {
            self.recent.retain(|previous| *previous != id);
            self.recent.push_back(id);
            if self.recent.len() > RECENT_FIGURES {
                self.recent.pop_front();
            }
        }
    }

    fn begin_frame(&mut self) {
        self.images
            .retain(|id, _| self.shown.contains(id) || self.recent.contains(id));
        self.shown.clear();
    }
}

fn page_near(page: u32, visible: usize) -> bool {
    (page as usize).saturating_sub(1).abs_diff(visible) <= PAGE_RADIUS
}

impl Desktop {
    pub(crate) fn begin_review_asset_frame(&mut self) {
        self.review.gallery.begin_frame();
        let visible = self.review.visible_page;
        let source_open = self.review.source_open;
        self.review
            .page_images
            .retain(|page, _| page_near(*page, visible));
        for ((_, key), cancelled) in &self.review_assets.active {
            if let AssetKey::Page(page) = key
                && (!source_open || !page_near(*page, visible))
            {
                cancelled.store(true, Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn ensure_review_page(&mut self, index: usize, cx: &mut Context<Self>) {
        let page = index as u32 + 1;
        if !page_near(page, self.review.visible_page)
            || self
                .review
                .page_images
                .get(&page)
                .is_some_and(|asset| !asset.can_retry())
        {
            return;
        }
        self.load_review_asset(
            AssetKey::Page(page),
            move |client, id, cancelled| client.review_page(id, page, cancelled),
            cx,
        );
    }

    pub(crate) fn ensure_review_image(
        &mut self,
        figure: u32,
        format: ReviewImageFormat,
        cx: &mut Context<Self>,
    ) {
        self.review.gallery.touch(figure);
        if self
            .review
            .gallery
            .get(figure)
            .is_some_and(|asset| !asset.can_retry())
        {
            return;
        }
        self.load_review_asset(
            AssetKey::Figure(figure),
            move |client, id, cancelled| client.review_image(id, figure, format, cancelled),
            cx,
        );
    }

    pub(crate) fn ensure_review_figure(&mut self, figure: u32, cx: &mut Context<Self>) {
        self.review.gallery.touch(figure);
        if self
            .review
            .gallery
            .get(figure)
            .is_some_and(|asset| !asset.can_retry())
        {
            return;
        }
        self.load_review_asset(
            AssetKey::Figure(figure),
            move |client, id, cancelled| client.review_figure(id, figure, cancelled),
            cx,
        );
    }

    fn load_review_asset(
        &mut self,
        key: AssetKey,
        load: impl FnOnce(Client, Uuid, &AtomicBool) -> anyhow::Result<Option<image::RgbaImage>>
        + Send
        + 'static,
        cx: &mut Context<Self>,
    ) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let id = job.id;
        if self.review_assets.active.len() >= MAX_REQUESTS
            || self.review_assets.active.contains_key(&(id, key))
        {
            return;
        }
        let revision = self.review_revision;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.review_assets
            .active
            .insert((id, key), cancelled.clone());
        Self::request(
            cx,
            move || {
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                let image = load(client, id, &cancelled)?;
                Ok(image
                    .filter(|_| !cancelled.load(Ordering::Relaxed))
                    .map(crate::components::image_frame))
            },
            move |this, result, _| {
                let cancelled = this.review_assets.active.remove(&(id, key));
                if this.review_revision != revision
                    || cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed))
                {
                    return;
                }
                let cache = match key {
                    AssetKey::Page(page)
                        if this.review.source_open && page_near(page, this.review.visible_page) =>
                    {
                        &mut this.review.page_images
                    }
                    AssetKey::Figure(figure) if this.review.gallery.shown.contains(&figure) => {
                        &mut this.review.gallery.images
                    }
                    _ => return,
                };
                let asset = match result {
                    Ok(Some(image)) => FigureAsset::Ready(image),
                    Ok(None) => return,
                    Err(error) => {
                        eprintln!("读取原文图片失败：{error:#}");
                        FigureAsset::Missing(Instant::now())
                    }
                };
                let number = match key {
                    AssetKey::Page(number) | AssetKey::Figure(number) => number,
                };
                cache.insert(number, asset);
            },
        );
    }
}
