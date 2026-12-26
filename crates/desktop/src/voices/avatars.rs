use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, RenderImage};
use uuid::Uuid;
use wordtts_protocol::{Voice, xunfei_common_id};

use crate::Desktop;
use crate::components::image_frame;

type Key = (String, String);
const MAX_REQUESTS: usize = 4;
const MAX_CACHED_PORTRAITS: usize = 64;
const PREFETCH_LIMIT: usize = 24;
const RETRY_AFTER: Duration = Duration::from_secs(20);

enum Portrait {
    Queued,
    Loading,
    Ready(Arc<RenderImage>),
    Failed {
        since: Instant,
        retry_scheduled: bool,
    },
}

#[derive(Default)]
pub(super) struct Avatars {
    images: HashMap<Key, Portrait>,
    lru: VecDeque<Key>,
    queue: VecDeque<(Key, Option<Uuid>)>,
    running: usize,
    generation: u64,
}

impl Avatars {
    fn touch(&mut self, key: &Key) {
        if let Some(index) = self.lru.iter().position(|item| item == key) {
            self.lru.remove(index);
        }
        self.lru.push_back(key.clone());
    }

    fn evict_overflow(&mut self) {
        while self.lru.len() > MAX_CACHED_PORTRAITS {
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if matches!(self.images.get(&oldest), Some(Portrait::Ready(_))) {
                self.images.remove(&oldest);
            }
        }
    }

    fn request(&mut self, key: Key, job: Option<Uuid>, urgent: bool) -> Option<Arc<RenderImage>> {
        if let Some(Portrait::Ready(image)) = self.images.get(&key) {
            let image = image.clone();
            self.touch(&key);
            return Some(image);
        }
        match self.images.get(&key) {
            Some(Portrait::Loading) => return None,
            Some(Portrait::Failed { since, .. }) if since.elapsed() < RETRY_AFTER => return None,
            Some(Portrait::Queued) => {
                if urgent && let Some(index) = self.queue.iter().position(|(item, _)| *item == key)
                {
                    let item = self.queue.remove(index).unwrap();
                    self.queue.push_front(item);
                }
                return None;
            }
            _ => {}
        }
        self.images.insert(key.clone(), Portrait::Queued);
        if urgent {
            self.queue.push_front((key, job));
        } else {
            self.queue.push_back((key, job));
        }
        None
    }

    fn next(&mut self) -> Option<(Key, Option<Uuid>, u64)> {
        if self.running >= MAX_REQUESTS {
            return None;
        }
        let (key, job) = self.queue.pop_front()?;
        self.images.insert(key.clone(), Portrait::Loading);
        self.running += 1;
        Some((key, job, self.generation))
    }

    fn complete(&mut self, key: Key, generation: u64, image: Option<Arc<RenderImage>>) {
        self.running = self.running.saturating_sub(1);
        if generation == self.generation {
            let ready = image.is_some();
            self.images.insert(
                key.clone(),
                image.map_or_else(
                    || Portrait::Failed {
                        since: Instant::now(),
                        retry_scheduled: false,
                    },
                    Portrait::Ready,
                ),
            );
            if ready {
                self.touch(&key);
                self.evict_overflow();
            }
        }
    }

    fn retry_timer(&mut self, key: &Key) -> Option<(Duration, u64, Instant)> {
        let Portrait::Failed {
            since,
            retry_scheduled,
        } = self.images.get_mut(key)?
        else {
            return None;
        };
        if *retry_scheduled {
            return None;
        }
        *retry_scheduled = true;
        Some((
            RETRY_AFTER.saturating_sub(since.elapsed()),
            self.generation,
            *since,
        ))
    }

    fn allow_retry(&mut self, key: &Key, generation: u64, failed_at: Instant) -> bool {
        if generation == self.generation
            && matches!(self.images.get(key), Some(Portrait::Failed { since, .. }) if *since == failed_at)
        {
            self.images.remove(key);
            return true;
        }
        false
    }

    pub(super) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.images.clear();
        self.lru.clear();
        self.queue.clear();
    }

    pub(super) fn cancel_queued(&mut self) {
        for (key, _) in self.queue.drain(..) {
            self.images.remove(&key);
        }
    }
}

impl Desktop {
    /// Start early, then fill the rest of the list when the picker is opened.
    pub(crate) fn prefetch_voice_avatars(&mut self, all: bool, cx: &mut Context<Self>) {
        let speakers = self.speakers();
        let selected = [
            wordtts_protocol::VoiceSlot::EnglishFemale,
            wordtts_protocol::VoiceSlot::EnglishMale,
        ]
        .into_iter()
        .map(super::VoiceTarget::Slot)
        .chain((0..speakers.len()).map(super::VoiceTarget::Speaker))
        .filter_map(|target| self.voice_for_target(target, &speakers))
        .filter_map(|voice| {
            voice
                .avatar_url
                .as_ref()
                .map(|url| (voice.id.clone(), url.clone()))
        })
        .collect::<Vec<_>>();
        for key in selected {
            self.voice_ui.avatars.request(key, None, true);
        }
        // 启动时只取当前音色需要的头像；打开音色面板时只预取首屏附近，其余滚动时按需加载。
        if all {
            let keys = self
                .catalog
                .iter()
                .filter(|voice| xunfei_common_id(&voice.id).is_some())
                .filter_map(|voice| {
                    voice
                        .avatar_url
                        .as_ref()
                        .map(|url| (voice.id.clone(), url.clone()))
                })
                .take(PREFETCH_LIMIT)
                .collect::<Vec<_>>();
            for key in keys {
                self.voice_ui.avatars.request(key, None, false);
            }
        }
        self.start_avatar_requests(cx);
    }

    pub(super) fn voice_avatar_image(
        &mut self,
        voice: &Voice,
        job: Option<Uuid>,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let url = voice
            .avatar_url
            .as_ref()
            .or_else(|| {
                self.catalog
                    .iter()
                    .find(|candidate| candidate.id == voice.id)
                    .and_then(|candidate| candidate.avatar_url.as_ref())
            })?
            .clone();
        let key = (voice.id.clone(), url);
        let image = self.voice_ui.avatars.request(key.clone(), job, true);
        if let Some((delay, generation, failed_at)) = self.voice_ui.avatars.retry_timer(&key) {
            let executor = cx.background_executor().clone();
            cx.spawn(async move |this, cx| {
                executor.timer(delay).await;
                let _ = this.update(cx, |this, cx| {
                    if this
                        .voice_ui
                        .avatars
                        .allow_retry(&key, generation, failed_at)
                    {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.start_avatar_requests(cx);
        image
    }

    fn start_avatar_requests(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        while let Some((key, job, generation)) = self.voice_ui.avatars.next() {
            let client = client.clone();
            let (id, url) = key.clone();
            Self::request(
                cx,
                move || client.voice_avatar(&id, &url, job),
                move |this, result, cx| {
                    this.voice_ui
                        .avatars
                        .complete(key, generation, result.ok().map(image_frame));
                    this.start_avatar_requests(cx);
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: &str) -> Key {
        (id.to_string(), format!("url-{id}"))
    }

    #[test]
    fn visible_portraits_jump_ahead_of_prefetch_and_parallelism_is_bounded() {
        let mut cache = Avatars::default();
        for id in ["1", "2", "3", "4", "5", "6"] {
            cache.request(key(id), None, false);
        }
        for _ in 0..MAX_REQUESTS {
            assert!(cache.next().is_some());
        }
        assert!(cache.next().is_none());
        cache.request(key("6"), None, true);
        cache.complete(key("1"), 0, None);
        assert_eq!(cache.next().unwrap().0, key("6"));
    }

    #[test]
    fn stale_requests_do_not_repopulate_a_cleared_cache() {
        let mut cache = Avatars::default();
        cache.request(key("1"), None, false);
        let (_, _, generation) = cache.next().unwrap();
        cache.clear();
        cache.request(key("1"), None, true);
        cache.complete(key("1"), generation, None);
        assert!(matches!(
            cache.images.get(&key("1")),
            Some(Portrait::Queued)
        ));
        assert_eq!(cache.running, 0);
        assert!(cache.next().is_some());
    }

    #[test]
    fn closing_picker_stops_pending_prefetch_without_discarding_running_work() {
        let mut cache = Avatars::default();
        cache.request(key("running"), None, false);
        cache.request(key("queued"), None, false);
        cache.next();
        cache.cancel_queued();
        assert!(matches!(
            cache.images.get(&key("running")),
            Some(Portrait::Loading)
        ));
        assert!(!cache.images.contains_key(&key("queued")));
        assert!(cache.next().is_none());
    }

    #[test]
    fn a_failed_visible_portrait_schedules_only_one_retry_and_clear_invalidates_it() {
        let mut cache = Avatars::default();
        let key = key("offline");
        cache.request(key.clone(), None, true);
        let (_, _, generation) = cache.next().unwrap();
        cache.complete(key.clone(), generation, None);
        let (_, generation, failed_at) = cache.retry_timer(&key).unwrap();
        assert!(cache.retry_timer(&key).is_none());
        cache.clear();
        assert!(!cache.allow_retry(&key, generation, failed_at));
    }
}
