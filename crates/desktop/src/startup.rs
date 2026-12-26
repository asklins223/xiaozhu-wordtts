use std::time::{Duration, Instant};

use gpui::{Context, Window};
use wordtts_protocol::{Stage, Voice};

use crate::client::IncompatibleBackend;
use crate::{Client, Desktop};

mod check;
mod view;

use check::StartupCheck;
pub(super) use check::{INSTALLED_VERSION, UpdateNotice, installer_hint};

pub(super) enum UpdateState {
    Checking,
    Checked,
    Downloading,
    Downloaded {
        release: velopack::VelopackAsset,
        error: Option<String>,
    },
    Failed(String),
}

impl UpdateState {
    fn from_download(release: Option<velopack::VelopackAsset>) -> Self {
        match release {
            Some(release) => Self::Downloaded {
                release,
                error: None,
            },
            None => Self::Checked,
        }
    }

    pub(super) fn action_label(&self) -> &'static str {
        match self {
            Self::Downloading => "正在下载…",
            Self::Downloaded { .. } => "重启并安装",
            _ => "下载更新",
        }
    }
}

const LOGO_TRAVEL: Duration = Duration::from_millis(480);
const PAGE_REVEAL: Duration = Duration::from_millis(150);
const UPDATE_WAIT_FOR_WORK: &str = "请等当前文稿任务结束后再安装更新";

pub(crate) struct Startup(LaunchState);

impl Startup {
    pub(crate) fn is_required_update(&self) -> bool {
        matches!(
            self.0,
            LaunchState::Issue {
                issue: LaunchIssue::RequiredUpdate(_),
                ..
            }
        )
    }
}

enum LaunchState {
    Loading(BootProgress),
    Landing {
        progress: BootProgress,
        outcome: Outcome,
        started: Option<Instant>,
    },
    Issue {
        issue: LaunchIssue,
        opened: Instant,
    },
    Ready,
}

enum Outcome {
    Workspace(Box<Session>),
    Issue(LaunchIssue),
}

struct Session {
    client: Client,
    catalog: Vec<Voice>,
}

enum LaunchIssue {
    Resources,
    Key,
    RequiredUpdate(UpdateNotice),
    IncompatibleBackend,
    Backend,
}

impl LaunchIssue {
    fn backend(error: anyhow::Error) -> Self {
        eprintln!("后端连接失败：{error:#}");
        if error.is::<IncompatibleBackend>() {
            Self::IncompatibleBackend
        } else {
            Self::Backend
        }
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Resources,
    Key,
    Release,
    Backend,
    Voices,
    Ready,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Resources => "载入界面资源",
            Self::Key => "检查启动信息",
            Self::Release => "检查版本",
            Self::Backend => "连接后端",
            Self::Voices => "载入讯飞音色",
            Self::Ready => "准备就绪",
        }
    }

    fn fraction(self) -> f32 {
        match self {
            Self::Resources => 0.,
            Self::Key => 0.1,
            Self::Release => 0.25,
            Self::Backend => 0.6,
            Self::Voices => 0.8,
            Self::Ready => 1.,
        }
    }
}

#[derive(Clone, Copy)]
struct BootProgress {
    phase: Phase,
    from: f32,
    changed: Instant,
}

impl BootProgress {
    fn initial() -> Self {
        Self {
            phase: Phase::Resources,
            from: 0.,
            changed: Instant::now(),
        }
    }

    fn value(self, now: Instant, reduced_motion: bool) -> f32 {
        let target = self.phase.fraction();
        if reduced_motion {
            return target;
        }
        let time = elapsed(now, self.changed, PAGE_REVEAL);
        lerp(self.from, target, crate::components::motion::ease_out(time))
    }

    fn set(&mut self, phase: Phase) {
        let now = Instant::now();
        *self = Self {
            phase,
            from: self.value(now, false),
            changed: now,
        };
    }
}

impl Default for Startup {
    fn default() -> Self {
        Self(LaunchState::Loading(BootProgress::initial()))
    }
}

impl Desktop {
    pub(crate) fn start_launch(&mut self, cx: &mut Context<Self>) {
        self.startup = Startup::default();
        self.available_update = None;
        self.update_state = UpdateState::Checking;
        self.brand = self.brand.take().or_else(crate::components::brand);
        if self.brand.is_none() {
            self.finish_launch(Outcome::Issue(LaunchIssue::Resources));
            cx.notify();
            return;
        }

        self.launch_phase(Phase::Key);
        Self::request(
            cx,
            || {
                let check = StartupCheck::new();
                check.verify_key()?;
                Ok(check)
            },
            |this, result, cx| match result {
                Ok(check) => this.check_launch_release(check, cx),
                Err(error) => {
                    eprintln!("启动信息校验失败：{error:#}");
                    this.finish_launch(Outcome::Issue(LaunchIssue::Key));
                }
            },
        );
        cx.notify();
    }

    fn check_launch_release(&mut self, check: StartupCheck, cx: &mut Context<Self>) {
        self.launch_phase(Phase::Release);
        Self::request(
            cx,
            move || check.update_offer(),
            |this, result, cx| match result {
                Ok(offer) => {
                    this.update_state = UpdateState::from_download(offer.downloaded);
                    match offer.notice {
                        Some(update) if update.required => {
                            this.finish_launch(Outcome::Issue(LaunchIssue::RequiredUpdate(update)));
                        }
                        update => {
                            this.available_update = update;
                            this.connect_at_launch(cx);
                        }
                    }
                }
                Err(error) => {
                    this.update_state = UpdateState::Failed(error.to_string());
                    this.connect_at_launch(cx);
                }
            },
        );
    }

    pub(crate) fn refresh_update(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.update_state,
            UpdateState::Checking | UpdateState::Downloading | UpdateState::Downloaded { .. }
        ) {
            return;
        }
        self.update_state = UpdateState::Checking;
        Self::request(
            cx,
            || StartupCheck::new().update_offer(),
            |this, result, cx| {
                match result {
                    Ok(offer) => {
                        this.update_state = UpdateState::from_download(offer.downloaded);
                        match offer.notice {
                            Some(update) if update.required => {
                                if this.work_in_progress() {
                                    this.available_update = Some(update);
                                } else {
                                    this.stop_audio();
                                    this.polling_revision = this.polling_revision.wrapping_add(1);
                                    this.clear_workflow();
                                    this.overlay = None;
                                    this.startup.0 = LaunchState::Issue {
                                        issue: LaunchIssue::RequiredUpdate(update),
                                        opened: Instant::now(),
                                    };
                                }
                            }
                            update => this.available_update = update,
                        }
                    }
                    Err(error) => this.update_state = UpdateState::Failed(error.to_string()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(crate) fn advance_update(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update_state, UpdateState::Downloaded { .. }) {
            self.install_downloaded_update(cx);
            return;
        }
        if matches!(
            self.update_state,
            UpdateState::Checking | UpdateState::Downloading
        ) {
            return;
        }
        let offered = match &self.startup.0 {
            LaunchState::Issue {
                issue: LaunchIssue::RequiredUpdate(update),
                ..
            } => Some(update),
            _ => self.available_update.as_ref(),
        };
        let Some(version) = offered
            .filter(|update| update.installable)
            .map(|update| update.version.clone())
        else {
            return;
        };
        self.update_state = UpdateState::Downloading;
        Self::request(
            cx,
            move || StartupCheck::new().download_update(&version),
            |this, result, _| {
                this.update_state = match result {
                    Ok(release) => UpdateState::from_download(Some(release)),
                    Err(error) => UpdateState::Failed(error.to_string()),
                };
            },
        );
        cx.notify();
    }

    fn install_downloaded_update(&mut self, cx: &mut Context<Self>) {
        let busy = self.work_in_progress();
        let UpdateState::Downloaded { release, error } = &mut self.update_state else {
            return;
        };
        if busy {
            *error = Some(UPDATE_WAIT_FOR_WORK.into());
            cx.notify();
            return;
        }
        match StartupCheck::new().schedule_update(release) {
            Ok(()) => {
                self.stop_audio();
                cx.quit();
            }
            Err(error) => {
                self.update_state = UpdateState::Failed(error.to_string());
                cx.notify();
            }
        }
    }

    /// 运行中发现的强制更新先挂起；任务结束后再切到强制更新页。
    pub(crate) fn apply_deferred_required_update(&mut self) {
        if self.work_in_progress()
            || !self
                .available_update
                .as_ref()
                .is_some_and(|update| update.required)
        {
            return;
        }
        if let Some(update) = self.available_update.take() {
            self.stop_audio();
            self.polling_revision = self.polling_revision.wrapping_add(1);
            self.clear_workflow();
            self.overlay = None;
            self.startup.0 = LaunchState::Issue {
                issue: LaunchIssue::RequiredUpdate(update),
                opened: Instant::now(),
            };
        }
    }

    fn work_in_progress(&self) -> bool {
        self.busy.is_some()
            || self.workflow.active()
            || self
                .job
                .as_ref()
                .is_some_and(|job| job.stage == Stage::Generating)
            || self
                .system_input
                .state
                .as_ref()
                .is_some_and(|state| state.status.is_active())
    }

    fn connect_at_launch(&mut self, cx: &mut Context<Self>) {
        self.launch_phase(Phase::Backend);
        Self::request(cx, Client::connect, |this, result, cx| match result {
            Ok(client) => this.load_launch_voices(client, cx),
            Err(error) => this.finish_launch(Outcome::Issue(LaunchIssue::backend(error))),
        });
    }

    fn load_launch_voices(&mut self, client: Client, cx: &mut Context<Self>) {
        self.launch_phase(Phase::Voices);
        Self::request(
            cx,
            move || {
                let catalog = client.voices()?;
                Ok(Session { client, catalog })
            },
            |this, result, _| {
                let outcome = match result {
                    Ok(session) => Outcome::Workspace(Box::new(session)),
                    Err(error) => Outcome::Issue(LaunchIssue::backend(error)),
                };
                this.finish_launch(outcome);
            },
        );
    }

    fn launch_phase(&mut self, phase: Phase) {
        if let LaunchState::Loading(progress) = &mut self.startup.0 {
            progress.set(phase);
        }
    }

    fn finish_launch(&mut self, outcome: Outcome) {
        if matches!(outcome, Outcome::Workspace(_)) {
            self.launch_phase(Phase::Ready);
        }
        if let LaunchState::Loading(progress) = self.startup.0 {
            self.startup.0 = LaunchState::Landing {
                progress,
                outcome,
                started: None,
            };
        }
    }

    pub(crate) fn advance_launch(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let reduced = self.appearance.reduced_motion;
        if let LaunchState::Landing { started, .. } = &mut self.startup.0 {
            let now = Instant::now();
            let duration = if reduced { PAGE_REVEAL } else { LOGO_TRAVEL };
            if elapsed(now, *started.get_or_insert(now), duration) >= 1. {
                if let LaunchState::Landing { outcome, .. } =
                    std::mem::replace(&mut self.startup.0, LaunchState::Ready)
                {
                    match outcome {
                        Outcome::Workspace(session) => self.enter_workspace(*session, cx),
                        Outcome::Issue(issue) => {
                            self.startup.0 = LaunchState::Issue { issue, opened: now }
                        }
                    }
                }
            } else {
                window.request_animation_frame();
            }
        }
        matches!(self.startup.0, LaunchState::Ready)
    }

    fn enter_workspace(&mut self, session: Session, cx: &mut Context<Self>) {
        self.startup.0 = LaunchState::Ready;
        self.client = Some(session.client);
        self.resume_workflow_outbox(cx);
        self.catalog = session.catalog;
        if let Some(path) = self.pending_document.take() {
            self.import(path, cx);
        }
        if self.catalog.is_empty() {
            self.refresh_voice_catalog(cx);
        } else {
            self.prefetch_voice_avatars(false, cx);
        }
        cx.notify();
    }
}

fn elapsed(now: Instant, start: Instant, duration: Duration) -> f32 {
    (now.saturating_duration_since(start).as_secs_f32() / duration.as_secs_f32()).min(1.)
}

pub(crate) fn open_external(url: &str) {
    let spawned = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).spawn()
    } else if cfg!(target_os = "windows") {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
    } else {
        std::process::Command::new("xdg-open").arg(url).spawn()
    };
    if let Err(error) = spawned {
        eprintln!("无法打开下载链接：{error}");
    }
}

fn lerp(from: f32, to: f32, time: f32) -> f32 {
    from + (to - from) * time
}
