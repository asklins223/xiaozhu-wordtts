use gpui::Rgba;

use super::Palette;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OrbMood {
    Standby,
    Preparing,
    Synthesizing,
    Entering,
    Paused,
    Stopping,
    Stopped,
    NeedsLogin,
    NeedsReview,
    AwaitingInput,
    Failed,
    AudioReady,
    Completed,
}

impl OrbMood {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Standby => "待机",
            Self::Preparing => "正在检查任务",
            Self::Synthesizing => "正在生成音频",
            Self::Entering => "正在核对或录入平台",
            Self::Paused => "生成已暂停",
            Self::Stopping => "正在停止",
            Self::Stopped => "已停止，可继续",
            Self::NeedsLogin => "等待登录讯飞",
            Self::NeedsReview => "需要检查后继续",
            Self::AwaitingInput => "等待录入",
            Self::Failed => "任务失败，可检查后重试",
            Self::AudioReady => "音频已就绪",
            Self::Completed => "平台录入已确认",
        }
    }

    pub(super) fn accent(self, palette: Palette) -> Option<Rgba> {
        match self {
            Self::Preparing | Self::Synthesizing | Self::Entering => Some(palette.blue),
            Self::Paused | Self::Stopping | Self::NeedsLogin | Self::NeedsReview => {
                Some(palette.warning)
            }
            Self::Failed => Some(palette.error),
            Self::AudioReady | Self::Completed => Some(palette.success),
            Self::Standby | Self::Stopped | Self::AwaitingInput => None,
        }
    }

    pub(super) fn face(self) -> Face {
        let left = Eye::oval(-5.3, 1.0, 5.8, 8.25);
        let right = Eye::oval(4.9, 0.5, 6.35, 9.0);
        let pair = |left, right| Face {
            eyes: [left, right],
            gaze_x: 0.,
            gaze_y: 0.,
            squash: 0.,
        };
        match self {
            Self::Standby => pair(left.shift(0., 0.85), right.shift(0., 0.85)),
            Self::Preparing => pair(
                left.form(5.65, 8.2, 0., -12.),
                right.form(7.7, 9.7, 0., -7.).shift(0., -0.7),
            )
            .look(-1.25, -2.9),
            Self::Synthesizing => {
                pair(left.form(4.6, 9.7, 0., 5.), right.form(4.9, 10.15, 0., 5.)).look(0.25, -0.35)
            }
            Self::Entering => pair(
                left.form(6.2, 5.0, -0.3, -5.),
                right.form(7.1, 5.6, -0.1, -10.),
            )
            .look(2.15, -0.6),
            Self::Paused => pair(
                left.form(6.25, 2.45, 0.3, 0.),
                right.form(6.65, 2.45, 0.25, 0.),
            )
            .look(0., 0.95)
            .squash(0.65),
            Self::Stopping => pair(
                left.form(6.5, 2.1, 0.7, 14.),
                right.form(6.8, 2.1, 0.7, -14.),
            )
            .squash(1.65),
            Self::Stopped => pair(
                left.form(5.35, 4.4, 0.25, 1.),
                right.form(5.85, 5.0, 0.1, -1.),
            )
            .look(-0.45, 2.5)
            .squash(0.65),
            Self::NeedsLogin => {
                pair(left.form(6.8, 8.4, 0., 2.), right.form(7.25, 9.05, 0., -4.)).look(0.5, -3.15)
            }
            Self::NeedsReview => pair(
                left.form(5.1, 4.55, 0., 10.).shift(0., 0.95),
                right.form(7.7, 9.3, 0., -10.).shift(0., -1.7),
            )
            .look(-0.35, 0.),
            Self::AwaitingInput => pair(
                left.form(6.3, 6.45, 0., -6.),
                right.form(5.3, 6.85, 0., -9.),
            )
            .look(2.05, 0.65),
            Self::Failed => pair(
                left.form(6.25, 5.1, -0.25, -9.).shift(0., 0.45),
                right.form(6.55, 4.75, -0.3, 6.),
            )
            .look(-0.8, 2.65)
            .squash(0.95),
            Self::AudioReady => pair(
                left.form(6.85, 8.75, 0., 2.),
                right.form(7.25, 9.25, 0., 2.),
            )
            .look(0., -1.05),
            Self::Completed => pair(
                left.form(6.0, 10.6, 0., 14.).shift(-0.55, -0.25),
                right.form(7.3, 10.1, 0., 14.).shift(0.45, 0.5),
            )
            .look(0.45, -1.85)
            .squash(-0.25),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Face {
    pub(super) eyes: [Eye; 2],
    pub(super) gaze_x: f32,
    pub(super) gaze_y: f32,
    pub(super) squash: f32,
}

impl Face {
    fn look(mut self, x: f32, y: f32) -> Self {
        self.gaze_x = x;
        self.gaze_y = y;
        self
    }

    fn squash(mut self, amount: f32) -> Self {
        self.squash = amount;
        self
    }

    pub(super) fn gesture(mut self, gesture: Gesture) -> Self {
        match gesture {
            Gesture::Rest => self,
            Gesture::Blink => {
                self.eyes = self
                    .eyes
                    .map(|eye| eye.form(eye.width, 1.4, 0.15, eye.angle));
                self.squash(0.38)
            }
            Gesture::Drowsy => {
                let [left, right] = self.eyes;
                self.eyes = [
                    left.form(5.75, 1.6, 0.15, -8.),
                    right.form(6.4, 2.1, 0.3, 0.),
                ];
                self.look(-0.65, 2.05).squash(1.15)
            }
            Gesture::Wake => {
                let [left, right] = self.eyes;
                self.eyes = [
                    left.form(5.1, 9.05, 0., -15.),
                    right.form(8.45, 9.9, 0., -8.),
                ];
                self.look(-2.5, 0.6).squash(-0.75)
            }
            Gesture::GlanceLeft => self.sideways(-1.),
            Gesture::GlanceRight => self.sideways(1.),
            Gesture::Scan => {
                self.eyes = self
                    .eyes
                    .map(|eye| eye.form(eye.width, 4.2, eye.arc, eye.angle));
                self.look(-0.85, 0.6).squash(0.4)
            }
            Gesture::Nod => self.look(self.gaze_x, self.gaze_y + 1.3).squash(0.46),
            Gesture::Downcast { blink } => {
                let [left, right] = self.eyes;
                let (left_height, right_height) = if blink { (1.25, 1.4) } else { (3.2, 3.5) };
                self.eyes = [
                    left.form(6.0, left_height, -0.4, -11.).shift(0., 0.85),
                    right.form(6.35, right_height, -0.3, 8.).shift(0., 0.65),
                ];
                self.look(-2.1, 3.).squash(1.95)
            }
        }
    }

    fn sideways(mut self, direction: f32) -> Self {
        let edge = usize::from(direction > 0.);
        let far = self.eyes[edge];
        let near = self.eyes[1 - edge];
        self.eyes[edge] = far.form(far.width * 0.78, far.height, 0., direction * 12.);
        self.eyes[1 - edge] = near
            .form(near.width * 1.14, near.height * 1.07, 0., direction * 6.)
            .shift(0., -0.6);
        self.look(direction * 2.8, self.gaze_y - 0.8).squash(-0.25)
    }

    pub(super) fn between(self, to: Self, t: f32) -> Self {
        Self {
            eyes: std::array::from_fn(|index| self.eyes[index].between(to.eyes[index], t)),
            gaze_x: lerp(self.gaze_x, to.gaze_x, t),
            gaze_y: lerp(self.gaze_y, to.gaze_y, t),
            squash: lerp(self.squash, to.squash, t),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Eye {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) arc: f32,
    pub(super) angle: f32,
}

impl Eye {
    const fn oval(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
            arc: 0.,
            angle: 0.,
        }
    }

    fn form(self, width: f32, height: f32, arc: f32, angle: f32) -> Self {
        Self {
            width,
            height,
            arc,
            angle,
            ..self
        }
    }

    fn shift(self, x: f32, y: f32) -> Self {
        Self {
            x: self.x + x,
            y: self.y + y,
            ..self
        }
    }

    fn between(self, to: Self, t: f32) -> Self {
        Self {
            x: lerp(self.x, to.x, t),
            y: lerp(self.y, to.y, t),
            width: lerp(self.width, to.width, t),
            height: lerp(self.height, to.height, t),
            arc: lerp(self.arc, to.arc, t),
            angle: lerp(self.angle, to.angle, t),
        }
    }
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

#[derive(Clone, Copy)]
pub(super) enum Gesture {
    Rest,
    Blink,
    Drowsy,
    Wake,
    GlanceLeft,
    GlanceRight,
    Scan,
    Nod,
    Downcast { blink: bool },
}
