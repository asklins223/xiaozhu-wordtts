//! Core Animation composition for the light that spills inward from all four edges.

use objc2::{rc::Retained, runtime::AnyObject};
use objc2_app_kit::NSColor;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSNumber, ns_string};
use objc2_quartz_core::{
    CABasicAnimation, CAGradientLayer, CALayer, CAMediaTiming, CAMediaTimingFunction,
    CATransaction, kCAMediaTimingFunctionEaseInEaseOut,
};

use super::style::{
    BORDER, BRIGHT, CURTAIN, DIM, HALF_CYCLE, HALO, INWARD_STOPS, STILL, curtain_depth,
};

pub(super) struct Curtain {
    root: Retained<CALayer>,
    halo: Retained<CALayer>,
    interior: Retained<CALayer>,
    edges: [Retained<CAGradientLayer>; 4],
}

impl Curtain {
    pub(super) fn new(parent: &CALayer) -> Self {
        let root = CALayer::layer();
        root.setOpacity(STILL as f32);
        let halo = CALayer::layer();
        halo.setBorderWidth(1.0);
        halo.setBorderColor(Some(&color(BORDER, 0.43).CGColor()));
        halo.setShadowColor(Some(&color(HALO, 1.0).CGColor()));
        halo.setShadowOpacity(0.45);
        halo.setShadowOffset(CGSize::ZERO);
        halo.setShadowRadius(9.0);
        root.addSublayer(&halo);

        let interior = CALayer::layer();
        interior.setMasksToBounds(true);
        let edges = edges(&interior);
        root.addSublayer(&interior);
        parent.addSublayer(&root);
        Self {
            root,
            halo,
            interior,
            edges,
        }
    }

    pub(super) fn configure(&self, browser: CGRect, panel_size: CGSize, radius: f64) {
        let size = browser.size;
        let radius = radius.min(size.width.min(size.height) * 0.5);
        let depth = curtain_depth(size.width, size.height, 1.0);

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.root.setFrame(CGRect::new(CGPoint::ZERO, panel_size));
        self.halo.setFrame(browser);
        self.halo.setCornerRadius(radius);
        self.interior.setFrame(browser);
        self.interior.setCornerRadius(radius);
        for (layer, frame) in self.edges.iter().zip([
            CGRect::new(CGPoint::ZERO, CGSize::new(size.width, depth)),
            CGRect::new(
                CGPoint::new(size.width - depth, 0.0),
                CGSize::new(depth, size.height),
            ),
            CGRect::new(
                CGPoint::new(0.0, size.height - depth),
                CGSize::new(size.width, depth),
            ),
            CGRect::new(CGPoint::ZERO, CGSize::new(depth, size.height)),
        ]) {
            layer.setFrame(frame);
        }
        CATransaction::commit();
    }

    pub(super) fn set_breathing(&self, animated: bool) {
        let key = ns_string!("opacity");
        self.root.removeAnimationForKey(key);
        if animated {
            let animation = CABasicAnimation::animationWithKeyPath(Some(key));
            let dim = NSNumber::numberWithDouble(DIM);
            let bright = NSNumber::numberWithDouble(BRIGHT);
            // SAFETY: Core Animation expects NSNumber values for layer opacity.
            unsafe {
                animation.setFromValue(Some(&dim));
                animation.setToValue(Some(&bright));
            }
            animation.setDuration(HALF_CYCLE);
            animation.setAutoreverses(true);
            animation.setRepeatCount(f32::INFINITY);
            animation.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(unsafe {
                kCAMediaTimingFunctionEaseInEaseOut
            })));
            self.root.addAnimation_forKey(&animation, Some(key));
        }
    }
}

fn edges(parent: &CALayer) -> [Retained<CAGradientLayer>; 4] {
    let colors = INWARD_STOPS.map(|(_, alpha)| color(CURTAIN, alpha).CGColor());
    let objects = colors.each_ref().map(|color| {
        // SAFETY: Core Animation accepts CGColor objects in an Objective-C array.
        unsafe { &*Retained::as_ptr(color).cast::<AnyObject>() }
    });
    let colors = NSArray::from_slice(&objects);
    let locations = INWARD_STOPS.map(|(position, _)| NSNumber::numberWithDouble(position));
    let locations = NSArray::from_retained_slice(&locations);
    [
        ((0.5, 0.0), (0.5, 1.0)),
        ((1.0, 0.5), (0.0, 0.5)),
        ((0.5, 1.0), (0.5, 0.0)),
        ((0.0, 0.5), (1.0, 0.5)),
    ]
    .map(|((x0, y0), (x1, y1))| {
        let layer = CAGradientLayer::layer();
        // SAFETY: The array contains only CGColor instances.
        unsafe { layer.setColors(Some(&colors)) };
        layer.setLocations(Some(&locations));
        layer.setStartPoint(CGPoint::new(x0, y0));
        layer.setEndPoint(CGPoint::new(x1, y1));
        parent.addSublayer(&layer);
        layer
    })
}

pub(super) fn color([red, green, blue]: [u8; 3], alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(red) / 255.0,
        f64::from(green) / 255.0,
        f64::from(blue) / 255.0,
        alpha,
    )
}
