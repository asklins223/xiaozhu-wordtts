//! Core Animation composition for the light that spills inward from all four edges.

use objc2::{rc::Retained, runtime::AnyObject};
use objc2_app_kit::NSColor;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSNumber};
use objc2_quartz_core::{CAGradientLayer, CALayer, CATransaction, kCAGradientLayerRadial};

use super::track::{CURTAIN, HALO, HIGHLIGHT, INWARD_STOPS, SPEED, Track};

pub(super) struct Curtain {
    root: Retained<CALayer>,
    edges: [Retained<CAGradientLayer>; 4],
    light: Retained<CAGradientLayer>,
}

impl Curtain {
    pub(super) fn new(parent: &CALayer) -> Self {
        let root = CALayer::layer();
        root.setMasksToBounds(true);
        let edges = edges(&root, CURTAIN);

        let light = gradient(&[
            (0.0, HIGHLIGHT, 0.75),
            (0.42, HIGHLIGHT, 0.44),
            (0.72, HALO, 0.14),
            (1.0, HALO, 0.0),
        ]);
        light.setType(unsafe { kCAGradientLayerRadial });
        light.setStartPoint(CGPoint::new(0.5, 0.5));
        light.setEndPoint(CGPoint::new(1.0, 0.5));
        light.setHidden(true);
        root.addSublayer(&light);
        parent.addSublayer(&root);
        Self { root, edges, light }
    }

    pub(super) fn configure(&self, frame: CGRect, radius: f64, animated: bool) {
        let size = frame.size;
        let geometry = Track::new(size.width, size.height, radius);
        let depth = geometry.curtain_depth(1.0);
        let diameter = 2.0 * geometry.light_radius(1.0);

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.root.setFrame(frame);
        self.root.setCornerRadius(geometry.radius);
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
        self.light
            .setBounds(CGRect::new(CGPoint::ZERO, CGSize::new(diameter, diameter)));
        self.light.setHidden(!animated);
        CATransaction::commit();
    }

    pub(super) fn advance(&self, size: CGSize, radius: f64, seconds: f64) {
        let track = Track::new(size.width, size.height, radius);
        let (x, y) = track.point(seconds * SPEED);
        // Place the center just outside the window so the broader tail
        // illuminates the chrome without reaching the center of the content.
        let from_center = (x - size.width * 0.5, y - size.height * 0.5);
        let offset = 0.095 * track.light_radius(1.0) / from_center.0.hypot(from_center.1);
        let x = x + from_center.0 * offset;
        let y = y + from_center.1 * offset;
        // The transparent panel is updated independently of the browser process.
        // Per frame, the compositor only receives a new position for the light.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.light.setPosition(CGPoint::new(x, size.height - y));
        CATransaction::commit();
    }

    pub(super) fn stop(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.light.setHidden(true);
        CATransaction::commit();
    }
}

fn edges(parent: &CALayer, color: [u8; 3]) -> [Retained<CAGradientLayer>; 4] {
    let stops = INWARD_STOPS.map(|(position, alpha)| (position, color, alpha));
    [
        ((0.5, 0.0), (0.5, 1.0)),
        ((1.0, 0.5), (0.0, 0.5)),
        ((0.5, 1.0), (0.5, 0.0)),
        ((0.0, 0.5), (1.0, 0.5)),
    ]
    .map(|((x0, y0), (x1, y1))| {
        let layer = gradient(&stops);
        layer.setStartPoint(CGPoint::new(x0, y0));
        layer.setEndPoint(CGPoint::new(x1, y1));
        parent.addSublayer(&layer);
        layer
    })
}

fn gradient(stops: &[(f64, [u8; 3], f64)]) -> Retained<CAGradientLayer> {
    let layer = CAGradientLayer::layer();
    let colors: Vec<_> = stops
        .iter()
        .map(|&(_, rgb, alpha)| color(rgb, alpha).CGColor())
        .collect();
    let objects: Vec<&AnyObject> = colors
        .iter()
        .map(|color| {
            // Core Animation expects CGColor objects in an Objective-C array.
            unsafe { &*Retained::as_ptr(color).cast::<AnyObject>() }
        })
        .collect();
    unsafe { layer.setColors(Some(&NSArray::from_slice(&objects))) };
    let locations: Vec<_> = stops
        .iter()
        .map(|&(position, _, _)| NSNumber::numberWithDouble(position))
        .collect();
    layer.setLocations(Some(&NSArray::from_retained_slice(&locations)));
    layer
}

pub(super) fn color([red, green, blue]: [u8; 3], alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(red) / 255.0,
        f64::from(green) / 255.0,
        f64::from(blue) / 255.0,
        alpha,
    )
}
