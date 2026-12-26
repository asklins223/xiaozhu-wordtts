use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use image::{ImageFormat, RgbaImage};
use sha2::{Digest, Sha256};

/// Store small decoded portraits, not just the provider's sometimes very large originals.
pub(super) struct AvatarCache {
    directory: PathBuf,
    generation: AtomicU64,
    write_lock: Mutex<()>,
}

impl AvatarCache {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            directory: root.join("desktop-cache").join("voice-avatars"),
            generation: AtomicU64::new(0),
            write_lock: Mutex::new(()),
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn path(&self, id: &str, url: &str) -> PathBuf {
        let mut hash = Sha256::new();
        hash.update(id.as_bytes());
        hash.update([0]);
        hash.update(url.as_bytes());
        let name = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        self.directory.join(format!("{name}.png"))
    }

    pub(super) fn load(&self, id: &str, url: &str) -> Option<RgbaImage> {
        let path = self.path(id, url);
        let load = || {
            let file = std::fs::File::open(&path).ok()?;
            if file.metadata().ok()?.len() > 512 * 1024 {
                return None;
            }
            let mut reader =
                image::ImageReader::with_format(BufReader::new(file), ImageFormat::Png);
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(144);
            limits.max_image_height = Some(144);
            limits.max_alloc = Some(1024 * 1024);
            reader.limits(limits);
            Some(reader.decode().ok()?.into_rgba8())
        };
        let image = load();
        if image.is_some() {
            super::touch_modified(&path);
        } else {
            let _ = std::fs::remove_file(path);
        }
        image
    }

    pub(super) fn save(&self, id: &str, url: &str, image: &RgbaImage, generation: u64) {
        let Ok(_guard) = self.write_lock.lock() else {
            return;
        };
        if self.generation() != generation {
            return;
        }
        let save = || -> Result<()> {
            std::fs::create_dir_all(&self.directory)?;
            let mut file = tempfile::NamedTempFile::new_in(&self.directory)?;
            image::DynamicImage::ImageRgba8(image.clone())
                .write_to(file.as_file_mut(), ImageFormat::Png)?;
            let target = self.path(id, url);
            file.persist(&target)?;
            super::prune_flat_cache(&self.directory, &target, 64 * 1024 * 1024);
            Ok(())
        };
        // A full or read-only cache must never prevent a portrait from being shown.
        let _ = save();
    }

    pub(super) fn clear(&self) -> Result<()> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("音色缓存暂不可用"))?;
        self.generation.fetch_add(1, Ordering::SeqCst);
        if self.directory.exists() {
            std::fs::remove_dir_all(&self.directory)
                .with_context(|| format!("清理音色头像缓存失败：{}", self.directory.display()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnails_survive_restart_follow_url_changes_and_recover_from_corruption() {
        let root = tempfile::tempdir().unwrap();
        let cache = AvatarCache::new(root.path());
        let image = RgbaImage::from_pixel(3, 2, image::Rgba([12, 34, 56, 255]));
        cache.save("voice", "https://old", &image, cache.generation());
        let reopened = AvatarCache::new(root.path());
        assert_eq!(reopened.load("voice", "https://old"), Some(image));
        assert!(reopened.load("voice", "https://new").is_none());
        std::fs::write(reopened.path("voice", "https://old"), b"broken").unwrap();
        assert!(reopened.load("voice", "https://old").is_none());
        assert!(!reopened.path("voice", "https://old").exists());
    }

    #[test]
    fn clearing_blocks_an_older_download_from_repopulating_the_cache() {
        let root = tempfile::tempdir().unwrap();
        let cache = AvatarCache::new(root.path());
        let image = RgbaImage::new(1, 1);
        let old = cache.generation();
        cache.clear().unwrap();
        cache.save("voice", "url", &image, old);
        assert!(cache.load("voice", "url").is_none());
        cache.save("voice", "url", &image, cache.generation());
        assert!(cache.load("voice", "url").is_some());
    }
}
