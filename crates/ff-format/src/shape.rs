//! Vector shapes rasterised to RGBA: a rectangle with rounded corners, an ellipse,
//! a line and a polygon, each with an optional fill and an optional stroke (#1906).
//!
//! Coordinates are canvas pixels, `(0, 0)` the top-left corner. [`ShapeSpec::rasterize`]
//! draws the shape once, antialiased, into a transparent frame the size of the canvas.
//! Rasterising is deterministic, so every consumer of the same spec and canvas size gets
//! the same pixels. Scaling that raster past 1.0 afterwards softens its edges.

use crate::color::Color;

/// The outline of a shape, in canvas pixels.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum ShapeKind {
    /// A rectangle from `(x, y)`, `width` by `height`, its corners rounded by
    /// `corner_radius` (clamped to half the shorter side).
    Rectangle {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        width: f32,
        /// Height.
        height: f32,
        /// Corner radius; `0` for square corners.
        corner_radius: f32,
    },
    /// An ellipse centred on `(cx, cy)` with radii `rx` and `ry`.
    Ellipse {
        /// Centre, horizontally.
        cx: f32,
        /// Centre, vertically.
        cy: f32,
        /// Horizontal radius.
        rx: f32,
        /// Vertical radius.
        ry: f32,
    },
    /// A straight line from `from` to `to`. It has no inside, so only its stroke
    /// is drawn.
    Line {
        /// Start point.
        from: (f32, f32),
        /// End point.
        to: (f32, f32),
    },
    /// A closed polygon through `points`, filled by the even-odd rule. An arrow is
    /// a polygon.
    Polygon {
        /// The corners, in order.
        points: Vec<(f32, f32)>,
    },
}

/// A shape's outline and how it is painted.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct ShapeSpec {
    /// The outline.
    pub kind: ShapeKind,
    /// The colour inside it, with alpha; `None` for no fill.
    pub fill: Option<Color>,
    /// The colour and width of its outline, centred on the edge; `None` for none.
    pub stroke: Option<(Color, f32)>,
}

impl ShapeSpec {
    /// A shape with `fill` and no stroke.
    #[must_use]
    pub fn filled(kind: ShapeKind, fill: Color) -> Self {
        Self {
            kind,
            fill: Some(fill),
            stroke: None,
        }
    }

    /// The shape drawn into a transparent `width` by `height` RGBA frame, straight
    /// (not premultiplied) alpha, antialiased by 4x4 supersampling per pixel.
    #[must_use]
    pub fn rasterize(&self, width: u32, height: u32) -> Vec<u8> {
        const GRID: u32 = 4;
        let mut out = vec![0u8; width as usize * height as usize * 4];
        let half_stroke = self.stroke.map_or(0.0, |(_, w)| w.max(0.0) / 2.0);
        for py in 0..height {
            for px in 0..width {
                let (mut fill, mut stroke) = (0u32, 0u32);
                for sy in 0..GRID {
                    for sx in 0..GRID {
                        #[allow(clippy::cast_precision_loss)]
                        let p = (
                            px as f32 + (sx as f32 + 0.5) / GRID as f32,
                            py as f32 + (sy as f32 + 0.5) / GRID as f32,
                        );
                        let d = self.distance(p);
                        if self.fill.is_some()
                            && d <= 0.0
                            && !matches!(self.kind, ShapeKind::Line { .. })
                        {
                            fill += 1;
                        }
                        if self.stroke.is_some() && d.abs() <= half_stroke {
                            stroke += 1;
                        }
                    }
                }
                #[allow(clippy::cast_precision_loss)]
                let cover = |n: u32| n as f32 / (GRID * GRID) as f32;
                let px_out = over(
                    self.stroke.map(|(c, _)| (c, cover(stroke))),
                    self.fill.map(|c| (c, cover(fill))),
                );
                let i = (py as usize * width as usize + px as usize) * 4;
                out[i..i + 4].copy_from_slice(&px_out);
            }
        }
        out
    }

    /// The signed distance from `p` to the shape's edge: negative inside.
    fn distance(&self, p: (f32, f32)) -> f32 {
        match &self.kind {
            ShapeKind::Rectangle {
                x,
                y,
                width,
                height,
                corner_radius,
            } => {
                let (hw, hh) = (width / 2.0, height / 2.0);
                let r = corner_radius.max(0.0).min(hw.min(hh));
                let q = (
                    (p.0 - (x + hw)).abs() - hw + r,
                    (p.1 - (y + hh)).abs() - hh + r,
                );
                let outside = (q.0.max(0.0).powi(2) + q.1.max(0.0).powi(2)).sqrt();
                outside + q.0.max(q.1).min(0.0) - r
            }
            ShapeKind::Ellipse { cx, cy, rx, ry } => {
                // The implicit function over its gradient's length: a distance that holds
                // along both axes, so a stroke is as wide at the ends of the long axis as
                // at the ends of the short one.
                let (rx, ry) = (rx.max(f32::MIN_POSITIVE), ry.max(f32::MIN_POSITIVE));
                let q = ((p.0 - cx) / rx, (p.1 - cy) / ry);
                let k = q.0.hypot(q.1);
                let g = (q.0 / rx).hypot(q.1 / ry);
                if g > 0.0 {
                    k * (k - 1.0) / g
                } else {
                    -rx.min(ry)
                }
            }
            ShapeKind::Line { from, to } => segment_distance(p, *from, *to),
            ShapeKind::Polygon { points } => {
                if points.len() < 2 {
                    return f32::INFINITY;
                }
                let edges = points.iter().zip(points.iter().cycle().skip(1));
                let mut inside = false;
                let mut nearest = f32::INFINITY;
                for (&a, &b) in edges {
                    nearest = nearest.min(segment_distance(p, a, b));
                    if (a.1 > p.1) != (b.1 > p.1)
                        && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0
                    {
                        inside = !inside;
                    }
                }
                if inside { -nearest } else { nearest }
            }
        }
    }
}

/// The distance from `p` to the segment from `a` to `b`.
fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((p.0 - (a.0 + t * dx)).powi(2) + (p.1 - (a.1 + t * dy)).powi(2)).sqrt()
}

/// `top` over `bottom`, each a colour and the share of the pixel it covers, as a
/// straight-alpha RGBA pixel.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn over(top: Option<(Color, f32)>, bottom: Option<(Color, f32)>) -> [u8; 4] {
    let layer = |l: Option<(Color, f32)>| {
        l.map_or(([0.0; 3], 0.0), |(c, cover)| {
            (
                [c.r, c.g, c.b].map(|v| f32::from(v) / 255.0),
                f32::from(c.a) / 255.0 * cover,
            )
        })
    };
    let ((tc, ta), (bc, ba)) = (layer(top), layer(bottom));
    let a = ta + ba * (1.0 - ta);
    if a <= 0.0 {
        return [0; 4];
    }
    let mut px = [0u8; 4];
    for i in 0..3 {
        let v = (tc[i] * ta + bc[i] * ba * (1.0 - ta)) / a;
        px[i] = (v * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    px[3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    }

    #[test]
    fn a_rounded_rectangle_should_fill_its_inside_and_clear_its_corners() {
        // Mutation: ignoring the radius fills the corner pixel.
        let red = Color::rgba(255, 0, 0, 255);
        let spec = ShapeSpec::filled(
            ShapeKind::Rectangle {
                x: 8.0,
                y: 8.0,
                width: 48.0,
                height: 32.0,
                corner_radius: 10.0,
            },
            red,
        );
        let img = spec.rasterize(64, 64);
        assert_eq!(at(&img, 64, 32, 24), [255, 0, 0, 255], "interior");
        assert_eq!(at(&img, 64, 8, 8)[3], 0, "the rounded corner is empty");
        assert_eq!(at(&img, 64, 4, 4), [0, 0, 0, 0], "outside");
        assert_eq!(at(&img, 64, 20, 8)[3], 255, "the straight edge is filled");
    }

    #[test]
    fn a_fill_should_keep_its_alpha() {
        let spec = ShapeSpec::filled(
            ShapeKind::Ellipse {
                cx: 16.0,
                cy: 16.0,
                rx: 10.0,
                ry: 6.0,
            },
            Color::rgba(0, 0, 255, 128),
        );
        let img = spec.rasterize(32, 32);
        assert_eq!(at(&img, 32, 16, 16), [0, 0, 255, 128]);
        assert_eq!(at(&img, 32, 16, 4)[3], 0, "outside the shorter radius");
        assert_eq!(at(&img, 32, 24, 16)[3], 128, "inside the longer one");
    }

    #[test]
    fn an_ellipse_stroke_should_be_as_wide_on_both_axes() {
        // Mutation: a distance scaled by the short radius alone widens the stroke at
        // the ends of the long axis by rx / ry.
        let spec = ShapeSpec {
            kind: ShapeKind::Ellipse {
                cx: 64.0,
                cy: 32.0,
                rx: 50.0,
                ry: 10.0,
            },
            fill: None,
            stroke: Some((Color::WHITE, 4.0)),
        };
        let img = spec.rasterize(128, 64);
        let solid = |pixels: Vec<u8>| pixels.iter().filter(|&&a| a == 255).count();
        let across_long = solid((90..128).map(|x| at(&img, 128, x, 32)[3]).collect());
        let across_short = solid((0..32).map(|y| at(&img, 128, 64, y)[3]).collect());
        assert_eq!(across_short, 4);
        assert_eq!(across_long, 4);
    }

    #[test]
    fn a_line_should_be_as_wide_as_its_stroke() {
        // Mutation: a stroke drawn at its full width on each side doubles it.
        let spec = ShapeSpec {
            kind: ShapeKind::Line {
                from: (0.0, 16.0),
                to: (32.0, 16.0),
            },
            fill: Some(Color::WHITE),
            stroke: Some((Color::rgba(0, 255, 0, 255), 4.0)),
        };
        let img = spec.rasterize(32, 32);
        let column: Vec<u8> = (0..32).map(|y| at(&img, 32, 16, y)[3]).collect();
        let solid = column.iter().filter(|&&a| a == 255).count();
        assert_eq!(solid, 4, "{column:?}");
        assert_eq!(at(&img, 32, 16, 15), [0, 255, 0, 255]);
    }

    #[test]
    fn a_stroke_should_be_drawn_over_the_fill() {
        let spec = ShapeSpec {
            kind: ShapeKind::Polygon {
                points: vec![(4.0, 4.0), (28.0, 4.0), (28.0, 28.0), (4.0, 28.0)],
            },
            fill: Some(Color::rgba(255, 0, 0, 255)),
            stroke: Some((Color::rgba(0, 0, 255, 255), 2.0)),
        };
        let img = spec.rasterize(32, 32);
        assert_eq!(at(&img, 32, 16, 16), [255, 0, 0, 255], "fill inside");
        assert_eq!(at(&img, 32, 16, 4), [0, 0, 255, 255], "stroke on the edge");
        assert_eq!(at(&img, 32, 1, 1)[3], 0, "outside");
    }
}
