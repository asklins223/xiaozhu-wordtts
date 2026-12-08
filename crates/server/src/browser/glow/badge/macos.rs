use objc2::rc::Retained;
use objc2_app_kit::NSColor;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;
use objc2_quartz_core::{CALayer, CATextLayer};

use super::{BACKGROUND, BOTTOM, FONT_SIZE, HEIGHT, LABEL, OUTLINE, SIGNAL, TEXT, WIDTH};

pub(in crate::browser::glow) struct Badge {
    body: Retained<CALayer>,
    text: Retained<CATextLayer>,
}

impl Badge {
    pub(in crate::browser::glow) fn new(panel: &CALayer) -> Self {
        let body = CALayer::layer();
        body.setCornerRadius(HEIGHT * 0.5);
        body.setBackgroundColor(Some(&color(BACKGROUND, 0.96).CGColor()));
        body.setBorderColor(Some(&color(OUTLINE, 0.42).CGColor()));
        body.setBorderWidth(1.0);
        body.setShadowOpacity(0.30);
        body.setShadowRadius(11.0);
        body.setShadowOffset(CGSize::new(0.0, -3.0));

        let dot = CALayer::layer();
        dot.setFrame(rect(15.0, (HEIGHT - 7.0) * 0.5, 7.0, 7.0));
        dot.setCornerRadius(3.5);
        dot.setBackgroundColor(Some(&color(SIGNAL, 1.0).CGColor()));
        dot.setShadowColor(Some(&color(SIGNAL, 1.0).CGColor()));
        dot.setShadowOpacity(0.65);
        dot.setShadowOffset(CGSize::ZERO);
        dot.setShadowRadius(4.0);
        body.addSublayer(&dot);

        let text = CATextLayer::layer();
        // SAFETY: CATextLayer accepts NSString as its plain-text content.
        unsafe { text.setString(Some(&NSString::from_str(LABEL))) };
        text.setFontSize(FONT_SIZE);
        text.setForegroundColor(Some(&color(TEXT, 1.0).CGColor()));
        text.setFrame(rect(31.0, 8.0, WIDTH - 44.0, 20.0));
        body.addSublayer(&text);

        panel.addSublayer(&body);
        Self { body, text }
    }

    pub(in crate::browser::glow) fn align(&self, browser: CGRect, scale: f64) -> bool {
        let visible = browser.size.width >= WIDTH + 16.0 && browser.size.height >= HEIGHT + BOTTOM;
        self.body.setFrame(rect(
            browser.origin.x + (browser.size.width - WIDTH) * 0.5,
            browser.origin.y + BOTTOM,
            WIDTH,
            HEIGHT,
        ));
        self.body.setHidden(!visible);
        self.text.setContentsScale(scale);
        visible
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
}

fn color([red, green, blue]: [u8; 3], alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(red) / 255.0,
        f64::from(green) / 255.0,
        f64::from(blue) / 255.0,
        alpha,
    )
}
