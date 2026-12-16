use eframe::egui::{Color32, IconData, Painter, Pos2, Rect, Shape, Stroke, pos2};

const ACCENT: [u8; 3] = [0x00, 0x5f, 0xb8];
const SIZE: u32 = 64;
const SAMPLES: u32 = 4;

// 窗口图标和侧栏标志共用 32 × 32 的设计坐标。
const BARS: [(f32, f32, f32); 4] = [
    // 横坐标、顶端、线宽
    (9.0, 17.0, 2.6),
    (14.0, 11.0, 2.6),
    (19.0, 15.0, 2.6),
    (24.0, 10.0, 1.8),
];
const LEAF: [Pos2; 3] = [pos2(24.0, 10.0), pos2(29.0, 11.5), pos2(25.0, 15.0)];

pub(crate) fn paint_logo(painter: &Painter, rect: Rect, accent: Color32, on_accent: Color32) {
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

fn foreground(p: Pos2) -> bool {
    let [a, b, c] = LEAF;
    let inside = |a: Pos2, b: Pos2| (b - a).rot90().dot(p - a) <= 0.0;
    inside(a, b) && inside(b, c) && inside(c, a)
        || BARS.into_iter().any(|(x, top, width)| {
            Rect::from_min_max(pos2(x, top), pos2(x, 25.0)).distance_to_pos(p) <= width / 2.0
        })
}

pub fn rgba(size: u32) -> Vec<u8> {
    let interior = Rect::from_min_max(pos2(7.0, 7.0), pos2(25.0, 25.0));
    let scale = 32.0 / size as f32;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut base, mut fore) = (0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * scale;
                    let point = pos2(x, y);
                    if interior.distance_sq_to_pos(point) <= 7.0 * 7.0 {
                        if foreground(point) {
                            fore += 1;
                        } else {
                            base += 1;
                        }
                    }
                }
            }
            let total = SAMPLES * SAMPLES;
            let covered = base + fore;
            if covered == 0 {
                pixels.extend([0, 0, 0, 0]);
                continue;
            }
            let mix = |c: u8| ((u32::from(c) * base + 255 * fore) / covered) as u8;
            pixels.extend([
                mix(ACCENT[0]),
                mix(ACCENT[1]),
                mix(ACCENT[2]),
                (255 * covered / total) as u8,
            ]);
        }
    }
    pixels
}

pub fn icon() -> IconData {
    IconData {
        rgba: rgba(SIZE),
        width: SIZE,
        height: SIZE,
    }
}
