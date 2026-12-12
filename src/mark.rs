//! The approved Faseela mark (2026-11-28): a minimal gold palm with a
//! solid sun disc on deep lapis, drawn from the exact geometry of
//! `data/icons/org.faseela.Store.svg` (128×128 viewBox) so the in-app
//! logo, hero artwork, and window icon are the same mark at any size —
//! vector-sharp, no rasterizer dependency, no blurry upscale.

use faseela_ui::egui::{self, Color32, Pos2, Rect, pos2};

/// Brand lapis (icon background / hero gradient base).
pub const LAPIS: Color32 = Color32::from_rgb(0x0F, 0x19, 0x6C);
/// Brand gold (palm + sun).
pub const GOLD: Color32 = Color32::from_rgb(0xEB, 0xC1, 0x56);

/// One cubic Bézier segment from the SVG path data.
struct Cubic {
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
}

impl Cubic {
    fn sample(&self, out: &mut Vec<(f32, f32)>, steps: usize) {
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            out.push((
                a * self.p0.0 + b * self.p1.0 + c * self.p2.0 + d * self.p3.0,
                a * self.p0.1 + b * self.p1.1 + c * self.p2.1 + d * self.p3.1,
            ));
        }
    }
}

/// SVG group transform: `translate(14 12) scale(0.833)` in the 128 box.
fn to_icon_space(point: (f32, f32)) -> (f32, f32) {
    (14.0 + 0.833 * point.0, 12.0 + 0.833 * point.1)
}

/// One palm frond outline in icon space: the SVG leaf path
/// `M0 0 C-6 -14 -7 -30 0 -42 C7 -30 6 -14 0 0Z`, rotated about the
/// crown at (60, 66).
fn frond(degrees: f32) -> Vec<(f32, f32)> {
    let mut local = vec![(0.0, 0.0)];
    Cubic {
        p0: (0.0, 0.0),
        p1: (-6.0, -14.0),
        p2: (-7.0, -30.0),
        p3: (0.0, -42.0),
    }
    .sample(&mut local, 18);
    Cubic {
        p0: (0.0, -42.0),
        p1: (7.0, -30.0),
        p2: (6.0, -14.0),
        p3: (0.0, 0.0),
    }
    .sample(&mut local, 18);
    let (sin, cos) = degrees.to_radians().sin_cos();
    local
        .into_iter()
        .map(|(x, y)| to_icon_space((60.0 + x * cos - y * sin, 66.0 + x * sin + y * cos)))
        .collect()
}

/// Trunk outline in icon space:
/// `M56 66 C57 84 56 98 50 112 L70 112 C64 98 63 84 64 66Z`.
fn trunk() -> Vec<(f32, f32)> {
    let mut points = vec![(56.0, 66.0)];
    Cubic {
        p0: (56.0, 66.0),
        p1: (57.0, 84.0),
        p2: (56.0, 98.0),
        p3: (50.0, 112.0),
    }
    .sample(&mut points, 18);
    points.push((70.0, 112.0));
    Cubic {
        p0: (70.0, 112.0),
        p1: (64.0, 98.0),
        p2: (63.0, 84.0),
        p3: (64.0, 66.0),
    }
    .sample(&mut points, 18);
    points.into_iter().map(to_icon_space).collect()
}

/// All gold shapes (sun disc handled separately as a circle).
fn gold_polygons() -> Vec<Vec<(f32, f32)>> {
    let mut polygons: Vec<Vec<(f32, f32)>> = [-68.0, -40.0, -14.0, 14.0, 40.0, 68.0]
        .into_iter()
        .map(frond)
        .collect();
    polygons.push(trunk());
    polygons
}

/// Sun disc in icon space: centre + radius.
fn sun() -> ((f32, f32), f32) {
    (to_icon_space((60.0, 15.0)), 6.0 * 0.833)
}

/// Map an icon-space point into `rect` (the mark is square; a non-square
/// rect letterboxes it centred).
fn map_point(rect: Rect, point: (f32, f32)) -> Pos2 {
    let side = rect.width().min(rect.height());
    let origin = pos2(rect.center().x - side / 2.0, rect.center().y - side / 2.0);
    pos2(
        origin.x + point.0 / 128.0 * side,
        origin.y + point.1 / 128.0 * side,
    )
}

/// Fill a simple (star-convex) polygon with a centroid triangle fan;
/// egui's own path fill only supports convex polygons.
fn fill_polygon(painter: &egui::Painter, points: &[Pos2], color: Color32) {
    if points.len() < 3 {
        return;
    }
    let centroid = points.iter().fold(Pos2::ZERO, |acc, p| acc + p.to_vec2()) / points.len() as f32;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(centroid, color);
    for point in points {
        mesh.colored_vertex(*point, color);
    }
    for i in 0..points.len() {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % points.len()) as u32;
        mesh.add_triangle(0, a, b);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Paint the gold palm + sun (no background) into `rect`.
pub fn paint_palm(painter: &egui::Painter, rect: Rect, color: Color32) {
    let (centre, radius) = sun();
    let side = rect.width().min(rect.height());
    painter.circle_filled(map_point(rect, centre), radius / 128.0 * side, color);
    for polygon in gold_polygons() {
        let points: Vec<Pos2> = polygon.iter().map(|&p| map_point(rect, p)).collect();
        fill_polygon(painter, &points, color);
    }
}

/// Paint the full app-icon mark: lapis rounded square + gold palm.
pub fn paint_mark(painter: &egui::Painter, rect: Rect) {
    let side = rect.width().min(rect.height());
    let square = Rect::from_center_size(rect.center(), egui::vec2(side, side));
    painter.rect_filled(square, side * 28.0 / 128.0, LAPIS);
    paint_palm(painter, square, GOLD);
}

fn point_in_polygon(point: (f32, f32), polygon: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut previous = polygon[polygon.len() - 1];
    for &current in polygon {
        if (current.1 > point.1) != (previous.1 > point.1) {
            let x = current.0
                + (point.1 - current.1) / (previous.1 - current.1) * (previous.0 - current.0);
            if point.0 < x {
                inside = !inside;
            }
        }
        previous = current;
    }
    inside
}

/// Colour of the mark at an icon-space point (transparent outside the
/// rounded lapis square).
fn color_at(point: (f32, f32), polygons: &[Vec<(f32, f32)>]) -> [u8; 4] {
    // Rounded-rect signed distance (128 box, corner radius 28).
    let dx = (point.0 - 64.0).abs() - (64.0 - 28.0);
    let dy = (point.1 - 64.0).abs() - (64.0 - 28.0);
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - 28.0;
    if outside > 0.0 {
        return [0, 0, 0, 0];
    }
    let (centre, radius) = sun();
    let in_sun = (point.0 - centre.0).powi(2) + (point.1 - centre.1).powi(2) <= radius * radius;
    if in_sun
        || polygons
            .iter()
            .any(|polygon| point_in_polygon(point, polygon))
    {
        [GOLD.r(), GOLD.g(), GOLD.b(), 255]
    } else {
        [LAPIS.r(), LAPIS.g(), LAPIS.b(), 255]
    }
}

/// Rasterize the mark for the window/taskbar icon, supersampled 3×3 per
/// pixel so edges stay smooth at 128×128.
pub fn window_icon() -> egui::IconData {
    const SIZE: u32 = 128;
    const SS: u32 = 3;
    let polygons = gold_polygons();
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut sum = [0u32; 4];
            for sy in 0..SS {
                for sx in 0..SS {
                    let point = (
                        (x * SS + sx) as f32 / SS as f32 + 0.5 / SS as f32,
                        (y * SS + sy) as f32 / SS as f32 + 0.5 / SS as f32,
                    );
                    let color = color_at(point, &polygons);
                    // Alpha-weighted so transparent corners don't darken edges.
                    for channel in 0..3 {
                        sum[channel] += u32::from(color[channel]) * u32::from(color[3]) / 255;
                    }
                    sum[3] += u32::from(color[3]);
                }
            }
            let samples = SS * SS;
            let alpha = sum[3] / samples;
            for channel_sum in &sum[..3] {
                let value = if alpha > 0 {
                    (channel_sum / samples) * 255 / alpha.max(1)
                } else {
                    0
                };
                rgba.push(value.min(255) as u8);
            }
            rgba.push(alpha as u8);
        }
    }
    egui::IconData {
        rgba,
        width: SIZE,
        height: SIZE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_stays_inside_icon_box() {
        for polygon in gold_polygons() {
            for (x, y) in polygon {
                assert!((0.0..=128.0).contains(&x), "x={x} outside box");
                assert!((0.0..=128.0).contains(&y), "y={y} outside box");
            }
        }
        let (centre, radius) = sun();
        assert!(centre.0 - radius >= 0.0 && centre.0 + radius <= 128.0);
        assert!(centre.1 - radius >= 0.0 && centre.1 + radius <= 128.0);
    }

    #[test]
    fn window_icon_has_brand_pixels() {
        let icon = window_icon();
        assert_eq!((icon.width, icon.height), (128, 128));
        let pixel = |x: usize, y: usize| {
            let i = (y * 128 + x) * 4;
            [
                icon.rgba[i],
                icon.rgba[i + 1],
                icon.rgba[i + 2],
                icon.rgba[i + 3],
            ]
        };
        assert_eq!(pixel(2, 2)[3], 0, "corner must be transparent");
        // Trunk centre (icon space ~(64, 95)) is gold.
        assert_eq!(pixel(64, 95), [GOLD.r(), GOLD.g(), GOLD.b(), 255]);
        // Sun disc centre (~(64, 24)) is gold.
        assert_eq!(pixel(64, 24), [GOLD.r(), GOLD.g(), GOLD.b(), 255]);
        // Empty lapis field left of the trunk.
        assert_eq!(pixel(20, 100), [LAPIS.r(), LAPIS.g(), LAPIS.b(), 255]);
    }
}
