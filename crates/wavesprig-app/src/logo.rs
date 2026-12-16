//! 侧栏标志：与 `assets/icon.png` 同一图案，颜色随主题。

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2};

// 坐标以 32 × 32 为准。
const BARS: [(f32, f32, f32); 4] = [
    // 横坐标、顶端、线宽
    (9.0, 17.0, 2.6),
    (14.0, 11.0, 2.6),
    (19.0, 15.0, 2.6),
    (24.0, 10.0, 1.8),
];
const LEAF: [Pos2; 3] = [pos2(24.0, 10.0), pos2(29.0, 11.5), pos2(25.0, 15.0)];

pub(crate) fn paint(painter: &Painter, rect: Rect, accent: Color32, on_accent: Color32) {
    let scale = rect.width() / 32.0;
    let point = |p: Pos2| rect.min + p.to_vec2() * scale;
    painter.rect_filled(rect, (7.0 * scale) as u8, accent);
    for (x, top, width) in BARS {
        painter.line_segment(
            [point(pos2(x, 25.0)), point(pos2(x, top))],
            Stroke::new(width * scale, on_accent),
        );
    }
    painter.add(Shape::convex_polygon(
        LEAF.into_iter().map(point).collect(),
        on_accent,
        Stroke::NONE,
    ));
}
