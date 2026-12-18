use eframe::egui::{ColorImage, Context, IconData, Id, TextureHandle, TextureOptions};
use eframe::icon_data::from_png_bytes;

#[expect(clippy::expect_used, reason = "图标随程序嵌入，界面渲染测试覆盖解码")]
pub fn icon() -> IconData {
    from_png_bytes(include_bytes!("../../../assets/icon.png")).expect("图标是有效的 PNG")
}

pub(crate) fn texture(ctx: &Context) -> TextureHandle {
    let id = Id::unique("logo");
    if let Some(texture) = ctx.data(|d| d.get_temp(id)) {
        return texture;
    }
    let icon = icon();
    let size = [icon.width as usize, icon.height as usize];
    let image = ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
    let texture = ctx.load_texture("logo", image, TextureOptions::default());
    ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
    texture
}
