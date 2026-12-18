use std::mem::size_of;

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    GetDIBits, GetObjectW, HDC,
};
use windows::Win32::UI::Shell::{
    SHDefExtractIconW, SHGSI_ICONLOCATION, SHGetStockIconInfo, SHSTOCKICONINFO, SIID_SHIELD,
};
use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, HICON, ICONINFO};
use windows::core::{Error, Owned, PCWSTR, Result};

/// 自上而下逐行、未预乘 alpha 的 RGBA 像素。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub fn shield_icon(size: u16) -> Result<RgbaImage> {
    let mut info = SHSTOCKICONINFO {
        cbSize: size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: cbSize 已设置；只取图标位置，不返回需要释放的句柄。
    unsafe { SHGetStockIconInfo(SIID_SHIELD, SHGSI_ICONLOCATION, &raw mut info)? };
    let mut icon = HICON::default();
    // SAFETY: szPath 以 NUL 结尾；只请求大图标，尺寸放在低位字。
    unsafe {
        SHDefExtractIconW(
            PCWSTR(info.szPath.as_ptr()),
            info.iIcon,
            0,
            Some(&raw mut icon),
            None,
            size.into(),
        )
        .ok()?;
    }
    if icon.is_invalid() {
        return Err(Error::new(E_FAIL, "stock icon not found"));
    }
    // SAFETY: 图标由上面的调用创建，归本函数所有。
    let icon = unsafe { Owned::new(icon) };
    rgba(*icon)
}

fn rgba(icon: HICON) -> Result<RgbaImage> {
    let mut info = ICONINFO::default();
    // SAFETY: 图标句柄有效；返回的位图副本归调用方所有。
    let (color, _mask) = unsafe {
        GetIconInfo(icon, &raw mut info)?;
        (Owned::new(info.hbmColor), Owned::new(info.hbmMask))
    };
    if color.is_invalid() {
        return Err(Error::new(E_FAIL, "monochrome icon"));
    }
    let mut bitmap = BITMAP::default();
    // SAFETY: 位图句柄有效；输出缓冲区为 BITMAP。
    if unsafe {
        GetObjectW(
            (*color).into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut bitmap).cast()),
        )
    } == 0
    {
        return Err(Error::new(E_FAIL, "GetObjectW failed"));
    }
    let (width, height) = (bitmap.bmWidth, bitmap.bmHeight);
    let mut header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // 负高度：自上而下逐行。
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let dc = MemoryDc::new()?;
    // SAFETY: 位图未选入任何 DC；缓冲区恰好容纳 height 行 32 位像素（32 位行天然 4 字节对齐）。
    let lines = unsafe {
        GetDIBits(
            dc.0,
            *color,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &raw mut header,
            DIB_RGB_COLORS,
        )
    };
    if lines != height {
        return Err(Error::new(E_FAIL, "GetDIBits failed"));
    }
    let (bgra, _) = pixels.as_chunks_mut::<4>();
    if bgra.iter().all(|[.., a]| *a == 0) {
        return Err(Error::new(E_FAIL, "icon has no alpha channel"));
    }
    // BGRA → RGBA；图标位图的 alpha 未预乘，原样保留。
    for px in bgra {
        px.swap(0, 2);
    }
    Ok(RgbaImage {
        width: width as u32,
        height: height as u32,
        pixels,
    })
}

struct MemoryDc(HDC);

impl MemoryDc {
    fn new() -> Result<Self> {
        // SAFETY: 无输入句柄。
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(Error::new(E_FAIL, "CreateCompatibleDC failed"));
        }
        Ok(Self(dc))
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: DC 由 CreateCompatibleDC 创建，未选入任何对象。
        unsafe { _ = DeleteDC(self.0) };
    }
}
