use std::path::Path;
#[cfg(not(target_os = "macos"))]
use std::sync::Arc;

use anyhow::Result;

pub struct PreparedAudio {
    #[cfg(target_os = "macos")]
    path: std::path::PathBuf,
    #[cfg(not(target_os = "macos"))]
    bytes: Arc<[u8]>,
}

impl PreparedAudio {
    pub fn load(path: &Path) -> Result<Self> {
        #[cfg(target_os = "macos")]
        {
            anyhow::ensure!(path.is_file(), "无法打开音频");
            Ok(Self {
                path: path.to_path_buf(),
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            use anyhow::Context;
            let bytes = std::fs::read(path).context("无法打开音频")?;
            Ok(Self {
                bytes: bytes.into(),
            })
        }
    }
}

#[cfg(target_os = "macos")]
pub struct Player {
    player: objc2::rc::Retained<objc2_avf_audio::AVAudioPlayer>,
    duration: f64,
}

#[cfg(target_os = "macos")]
impl Player {
    pub fn open_prepared(prepared: PreparedAudio) -> Result<Self> {
        Self::open(&prepared.path)
    }

    pub fn open(path: &Path) -> Result<Self> {
        use anyhow::{Context, anyhow, ensure};
        use objc2::AnyThread;
        use objc2_avf_audio::AVAudioPlayer;
        use objc2_foundation::{NSString, NSURL};

        let path = path.to_str().context("音频路径无法读取")?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        // The player is used on the GPUI thread, and the file URL outlives initialization.
        let player =
            unsafe { AVAudioPlayer::initWithContentsOfURL_error(AVAudioPlayer::alloc(), &url) }
                .map_err(|_| anyhow!("无法打开音频"))?;
        ensure!(unsafe { player.prepareToPlay() }, "无法读取音频");
        let duration = unsafe { player.duration() };
        ensure!(duration.is_finite() && duration > 0., "无法读取音频时长");
        Ok(Self { player, duration })
    }

    pub fn play(&self) -> bool {
        unsafe { self.player.play() }
    }

    pub fn pause(&self) {
        unsafe { self.player.pause() }
    }

    pub fn playing(&self) -> bool {
        unsafe { self.player.isPlaying() }
    }

    pub fn position(&self) -> f64 {
        let time = unsafe { self.player.currentTime() };
        if time.is_finite() {
            time.clamp(0., self.duration)
        } else {
            0.
        }
    }

    pub fn seek(&self, seconds: f64) {
        if seconds.is_finite() {
            unsafe { self.player.setCurrentTime(seconds.clamp(0., self.duration)) };
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub struct Player {
    _stream: rodio::OutputStream,
    sink: rodio::Sink,
    bytes: Arc<[u8]>,
    duration: Option<f64>,
}

#[cfg(not(target_os = "macos"))]
impl Player {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_prepared(PreparedAudio::load(path)?)
    }

    pub fn open_prepared(prepared: PreparedAudio) -> Result<Self> {
        use anyhow::{Context, anyhow};
        use rodio::{Decoder, OutputStreamBuilder, Sink, Source};
        use std::io::Cursor;

        let decoder = Decoder::new(Cursor::new(prepared.bytes.clone()))
            .map_err(|error| anyhow!("无法读取音频：{error}"))?;
        let duration = decoder
            .total_duration()
            .map(|duration| duration.as_secs_f64());
        let stream = OutputStreamBuilder::open_default_stream().context("无法打开音频输出设备")?;
        let sink = Sink::connect_new(&stream.mixer());
        sink.append(decoder);
        sink.pause();
        Ok(Self {
            _stream: stream,
            sink,
            bytes: prepared.bytes,
            duration,
        })
    }

    fn reload_if_empty(&self) -> bool {
        if !self.sink.empty() {
            return true;
        }
        let Ok(decoder) = rodio::Decoder::new(std::io::Cursor::new(self.bytes.clone())) else {
            return false;
        };
        // 先暂停再追加解码器，避免播完后拖动进度条时先闪播几毫秒 0:00 的音频。
        self.sink.pause();
        self.sink.append(decoder);
        true
    }

    pub fn play(&self) -> bool {
        if !self.reload_if_empty() {
            return false;
        }
        self.sink.play();
        true
    }
    pub fn pause(&self) {
        self.sink.pause();
    }
    pub fn playing(&self) -> bool {
        !self.sink.is_paused() && !self.sink.empty()
    }
    pub fn position(&self) -> f64 {
        self.sink
            .get_pos()
            .as_secs_f64()
            .min(self.duration.unwrap_or(f64::MAX))
    }
    pub fn seek(&self, seconds: f64) {
        if seconds.is_finite() {
            let was_playing = self.playing();
            if !self.reload_if_empty() {
                return;
            }
            let seconds = seconds.min(self.duration.unwrap_or(f64::MAX)).max(0.);
            let _ = self
                .sink
                .try_seek(std::time::Duration::from_secs_f64(seconds));
            if was_playing {
                self.sink.play();
            }
        }
    }
}
