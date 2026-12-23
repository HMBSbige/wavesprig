use std::mem::{MaybeUninit, offset_of};

use wavesprig_core::EndpointId;
use windows::{
    Win32::{
        Media::{
            Audio::{
                Apo::{
                    APOInitBaseStruct, APOInitSystemEffects, APOInitSystemEffects2,
                    APOInitSystemEffects3,
                },
                PKEY_AudioEndpoint_GUID,
            },
            KernelStreaming::AUDIO_SIGNALPROCESSINGMODE_RAW,
        },
        System::Variant::VT_LPWSTR,
        UI::Shell::PropertiesSystem::IPropertyStore,
    },
    core::{GUID, Interface},
};

#[derive(Debug, Default)]
pub(crate) struct Init {
    pub endpoint: Option<EndpointId>,
    pub untapped: bool,
    pub issues: Vec<String>,
}

/// 所有初始化结构共用端点属性存储前缀；仅按确切长度读取模式和发现标志。
const ENDPOINT_PROPERTIES: usize = offset_of!(APOInitSystemEffects, pAPOEndpointProperties);
const CLSID: usize = offset_of!(APOInitBaseStruct, clsid);

/// # Safety
/// `data` 为空，或可读 `size` 字节且其中的接口指针在调用期间有效。
pub(crate) unsafe fn parse(size: u32, data: *const u8, clsid: GUID) -> Init {
    let mut init = Init::default();
    let size = size as usize;
    if data.is_null() || size < size_of::<APOInitBaseStruct>() {
        init.issues.push(format!(
            "initialization data missing or too short: {size} bytes"
        ));
        return init;
    }
    // SAFETY: 至少有一个基础结构的字节。
    let base = unsafe { data.cast::<APOInitBaseStruct>().read_unaligned() };
    if base.cbSize as usize != size {
        init.issues.push(format!(
            "cbSize {} does not match data length {size}",
            base.cbSize
        ));
    }
    if base.clsid != clsid {
        init.issues.push(format!(
            "CLSID {:?} is not this instance's class {clsid:?}",
            base.clsid
        ));
    }
    // SAFETY: 长度等于对应结构；其中的接口字段是 ManuallyDrop，按位复制不影响引用。
    let extended = unsafe {
        match size {
            n if n == size_of::<APOInitSystemEffects2>() => {
                let effects = data.cast::<APOInitSystemEffects2>().read_unaligned();
                Some((
                    effects.AudioProcessingMode,
                    effects.InitializeForDiscoveryOnly,
                ))
            }
            n if n == size_of::<APOInitSystemEffects3>() => {
                let effects = data.cast::<APOInitSystemEffects3>().read_unaligned();
                Some((
                    effects.AudioProcessingMode,
                    effects.InitializeForDiscoveryOnly,
                ))
            }
            _ => None,
        }
    };
    init.untapped = extended.is_some_and(|(mode, discovery)| {
        mode == AUDIO_SIGNALPROCESSINGMODE_RAW || discovery.as_bool()
    });

    let store = if size >= ENDPOINT_PROPERTIES + size_of::<usize>() {
        // SAFETY: 已确认字段完整；初始化数据可能未对齐。
        unsafe {
            data.add(ENDPOINT_PROPERTIES)
                .cast::<*mut core::ffi::c_void>()
                .read_unaligned()
        }
    } else {
        std::ptr::null_mut()
    };
    // SAFETY: 非空时是调用方在本次调用期间持有的 IPropertyStore。
    match unsafe { IPropertyStore::from_raw_borrowed(&store) } {
        Some(store) => match endpoint_of(store) {
            Ok(endpoint) => init.endpoint = Some(endpoint),
            Err(issue) => init.issues.push(issue),
        },
        None => init.issues.push("no endpoint property store".to_owned()),
    }
    init
}

/// 仅替换 CLSID，借用其中的接口；不足基础结构或分配失败时由调用方原样转发。
///
/// # Safety
/// 同 [`parse`]。
pub(crate) unsafe fn retarget(
    size: u32,
    data: *const u8,
    child: GUID,
) -> Option<Vec<MaybeUninit<u64>>> {
    let size = size as usize;
    if data.is_null() || size < size_of::<APOInitBaseStruct>() {
        return None;
    }
    let mut copy = Vec::new();
    // 保持 8 字节对齐，允许结构内有未初始化的填充字节。
    let words = size.div_ceil(8);
    copy.try_reserve_exact(words).ok()?;
    copy.resize(words, MaybeUninit::uninit());
    let bytes = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: 源可读 `size` 字节，副本至少同样大且不重叠；clsid 字段在基础结构之内。
    unsafe {
        bytes.copy_from_nonoverlapping(data, size);
        bytes.add(CLSID).cast::<GUID>().write_unaligned(child);
    }
    Some(copy)
}

fn endpoint_of(store: &IPropertyStore) -> Result<EndpointId, String> {
    const MISSING: &str = "PKEY_AudioEndpoint_GUID is missing or not a string";

    // SAFETY: 接口有效；键为常量。
    let value = unsafe { store.GetValue(&PKEY_AudioEndpoint_GUID) }.map_err(|e| {
        format!(
            "read PKEY_AudioEndpoint_GUID: 0x{:08X}",
            e.code().0.cast_unsigned()
        )
    })?;
    if value.vt() != VT_LPWSTR {
        return Err(MISSING.into());
    }
    // SAFETY: VT_LPWSTR 的非空指针在 value 存活期间指向 NUL 结尾的宽字符串。
    let text = unsafe {
        let text = value.Anonymous.Anonymous.Anonymous.pwszVal;
        if text.is_null() {
            return Err(MISSING.into());
        }
        text.to_string()
    }
    .map_err(|e| format!("PKEY_AudioEndpoint_GUID is not valid UTF-16: {e}"))?;
    text.parse()
        .map_err(|_| format!("PKEY_AudioEndpoint_GUID is not a GUID: {text}"))
}
