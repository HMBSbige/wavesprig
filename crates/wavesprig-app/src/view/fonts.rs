use std::sync::Arc;

use eframe::egui::epaint::text::{HintingTarget, SmoothHinting};
use eframe::egui::{Context, FontData, FontDefinitions, FontFamily, FontTweak};
use egui_system_font_provider::SystemFontProvider;
use fontique::{Collection, FontStyle, FontWeight, FontWidth, SourceCache};

const PROPORTIONAL: &[&str] = &["Segoe UI Variable Text", "Segoe UI"];
const MONOSPACE: &[&str] = &["Cascadia Mono", "Consolas"];
const CJK: &[&str] = &["Microsoft YaHei UI", "Microsoft YaHei"];

// Segoe UI 字形在行框内偏下，绘制时上移，不改变布局。
const Y_OFFSET_FACTOR: f32 = -0.04;

pub(super) fn install(ctx: &Context) {
    let mut definitions = FontDefinitions::default();
    let mut collection = Collection::default();
    let mut cache = SourceCache::default();
    let mut load = |names: &[&str]| -> Option<(String, Arc<FontData>)> {
        names.iter().find_map(|name| {
            let family = collection.family_by_name(name)?;
            let font = family.match_font(
                FontWidth::NORMAL,
                FontStyle::Normal,
                FontWeight::NORMAL,
                false,
            )?;
            let (blob, _) = font.load(Some(&mut cache))?.into_raw_parts();
            let data = FontData::from_blob(blob, font.index()).tweak(FontTweak {
                y_offset_factor: Y_OFFSET_FACTOR,
                // 灰度抗锯齿下让笔画对齐整像素，避免低分辨率下发虚。
                hinting_target: HintingTarget::Smooth(SmoothHinting {
                    symmetric_rendering: false,
                    preserve_linear_metrics: false,
                    ..SmoothHinting::default()
                }),
                ..FontTweak::default()
            });
            Some((format!("system:{name}"), Arc::new(data)))
        })
    };
    let cjk = load(CJK);
    for (family, names) in [
        (FontFamily::Proportional, PROPORTIONAL),
        (FontFamily::Monospace, MONOSPACE),
    ] {
        let list = definitions.families.entry(family).or_default();
        if let Some((name, data)) = load(names) {
            list.insert(0, name.clone());
            definitions.font_data.insert(name, data);
        }
        // 紧随首个字体（系统字体，或缺失时 egui 自带的同类字体），不让中文字体顶替等宽字体。
        if let Some((name, data)) = &cjk {
            list.insert(1, name.clone());
            definitions.font_data.insert(name.clone(), Arc::clone(data));
        }
    }
    ctx.set_fonts(definitions);
    ctx.add_font_provider(Arc::new(
        SystemFontProvider::new().with_locale(Some("zh-Hans")),
    ));
}
