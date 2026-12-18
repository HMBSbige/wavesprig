//! 引擎一侧的 COM 对象：聚合用的外层对象、端点属性存储、设备集合与音频格式。

use std::{
    ffi::c_void,
    ptr,
    sync::{
        OnceLock,
        atomic::{AtomicU32, Ordering, fence},
    },
};

use wavesprig_core::EndpointId;
use windows::{
    Win32::{
        Foundation::{
            E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER, E_UNEXPECTED, PROPERTYKEY, S_OK,
        },
        Media::Audio::{
            Apo::{IAudioMediaType, IAudioMediaType_Impl, UNCOMPRESSEDAUDIOFORMAT},
            DEVICE_STATE, DEVICE_STATE_ACTIVE, IMMDevice, IMMDevice_Impl, IMMDeviceCollection,
            IMMDeviceCollection_Impl, PKEY_AudioEndpoint_GUID, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
        },
        System::{
            Com::{
                CLSCTX, CoTaskMemAlloc, IServiceProvider, IServiceProvider_Impl, STGM,
                StructuredStorage::PROPVARIANT,
            },
            Variant::VT_LPWSTR,
        },
        UI::Shell::PropertiesSystem::{IPropertyStore, IPropertyStore_Impl},
    },
    core::{
        BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PWSTR, Ref, Result, implement,
    },
};

/// 音频引擎聚合 APO 时的外层对象：自己回答 `IUnknown`，其余接口转交内层的非委托 `IUnknown`。
#[repr(C)]
struct OuterObject {
    vtable: &'static IUnknown_Vtbl,
    refs: AtomicU32,
    inner: OnceLock<IUnknown>,
}

static OUTER_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: outer_query,
    AddRef: outer_add_ref,
    Release: outer_release,
};

unsafe extern "system" fn outer_query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || iid.is_null() {
        return E_POINTER;
    }
    // SAFETY: `this` 是存活的外层对象，指针参数已检查。
    unsafe {
        out.write(ptr::null_mut());
        let outer = &*this.cast::<OuterObject>();
        if *iid == IUnknown::IID {
            outer.refs.fetch_add(1, Ordering::Relaxed);
            out.write(this);
            return S_OK;
        }
        match outer.inner.get() {
            Some(inner) => inner.query(iid, out),
            None => E_NOINTERFACE,
        }
    }
}

unsafe extern "system" fn outer_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` 是存活的外层对象。
    unsafe { &*this.cast::<OuterObject>() }
        .refs
        .fetch_add(1, Ordering::Relaxed)
        + 1
}

unsafe extern "system" fn outer_release(this: *mut c_void) -> u32 {
    let outer = this.cast::<OuterObject>();
    // SAFETY: this 是存活的外层对象。
    let remaining = unsafe { &(*outer).refs }.fetch_sub(1, Ordering::Release) - 1;
    if remaining == 0 {
        fence(Ordering::Acquire);
        // 与引擎一样：外层销毁时释放内层，可能就发生在内层公开接口的 Release 调用之中。
        // SAFETY: 最后一个引用；对象由 `Outer::new` 以 Box 分配。
        drop(unsafe { Box::from_raw(outer) });
    }
    remaining
}

pub struct Outer(IUnknown);

impl Outer {
    pub fn new() -> Self {
        let object = Box::into_raw(Box::new(OuterObject {
            vtable: &OUTER_VTBL,
            refs: AtomicU32::new(1),
            inner: OnceLock::new(),
        }));
        // SAFETY: 刚创建的 COM 对象，初始引用交给返回值。
        Self(unsafe { IUnknown::from_raw(object.cast()) })
    }

    pub fn unknown(&self) -> &IUnknown {
        &self.0
    }

    fn object(&self) -> &OuterObject {
        // SAFETY: self.0 持有 new 创建的 OuterObject 的首接口。
        unsafe { &*self.0.as_raw().cast() }
    }

    pub(crate) fn set_inner(&self, inner: IUnknown) -> Result<()> {
        self.object()
            .inner
            .set(inner)
            .map_err(|_| E_UNEXPECTED.into())
    }

    pub fn inner(&self) -> Option<&IUnknown> {
        self.object().inner.get()
    }

    pub fn refs(&self) -> u32 {
        self.object().refs.load(Ordering::Relaxed)
    }
}

impl Default for Outer {
    fn default() -> Self {
        Self::new()
    }
}

#[implement(IPropertyStore)]
pub struct EndpointProperties(Option<EndpointId>);

impl EndpointProperties {
    pub fn store(endpoint: Option<EndpointId>) -> IPropertyStore {
        Self(endpoint).into()
    }
}

#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "windows-rs generated interface methods take raw pointers without being marked unsafe"
)]
impl IPropertyStore_Impl for EndpointProperties_Impl {
    fn GetCount(&self) -> Result<u32> {
        Ok(u32::from(self.0.is_some()))
    }

    fn GetAt(&self, index: u32, key: *mut PROPERTYKEY) -> Result<()> {
        if key.is_null() {
            return Err(E_POINTER.into());
        }
        if index != 0 || self.0.is_none() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: 非空且可写。
        unsafe { key.write(PKEY_AudioEndpoint_GUID) };
        Ok(())
    }

    fn GetValue(&self, key: *const PROPERTYKEY) -> Result<PROPVARIANT> {
        // SAFETY: 非空时可读。
        let key = unsafe { key.as_ref() }.ok_or(E_POINTER)?;
        let mut value = PROPVARIANT::default();
        // 与系统属性存储一样，缺失的键返回 VT_EMPTY。
        if let Some(endpoint) = self.0.filter(|_| *key == PKEY_AudioEndpoint_GUID) {
            let text = task_string(&endpoint.to_string())?;
            // SAFETY: 按 VT_LPWSTR 填写联合体；调用方以 PropVariantClear 释放字符串。
            unsafe {
                let inner = &mut value.Anonymous.Anonymous;
                inner.vt = VT_LPWSTR;
                inner.Anonymous.pwszVal = text;
            }
        }
        Ok(value)
    }

    fn SetValue(&self, _: *const PROPERTYKEY, _: *const PROPVARIANT) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self) -> Result<()> {
        Ok(())
    }
}

/// 以 `CoTaskMemAlloc` 分配的宽字符串，调用方以 `CoTaskMemFree`（或 `PropVariantClear`）释放。
fn task_string(text: &str) -> Result<PWSTR> {
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: 分配足够的字节；失败时返回空指针。
    let buffer = unsafe { CoTaskMemAlloc(text.len() * 2) }.cast::<u16>();
    if buffer.is_null() {
        return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
    }
    // SAFETY: 缓冲刚分配，长度足够。
    unsafe { buffer.copy_from_nonoverlapping(text.as_ptr(), text.len()) };
    Ok(PWSTR(buffer))
}

#[implement(IMMDeviceCollection)]
pub struct DeviceCollection(Option<EndpointId>);

impl DeviceCollection {
    pub fn create(endpoint: Option<EndpointId>) -> IMMDeviceCollection {
        Self(endpoint).into()
    }
}

impl IMMDeviceCollection_Impl for DeviceCollection_Impl {
    fn GetCount(&self) -> Result<u32> {
        Ok(1)
    }

    fn Item(&self, index: u32) -> Result<IMMDevice> {
        match index {
            0 => Ok(Device(self.0).into()),
            _ => Err(E_INVALIDARG.into()),
        }
    }
}

#[implement(IMMDevice)]
struct Device(Option<EndpointId>);

impl IMMDevice_Impl for Device_Impl {
    fn Activate(
        &self,
        _iid: *const GUID,
        _context: CLSCTX,
        _parameters: *const PROPVARIANT,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if !out.is_null() {
            // SAFETY: 非空且可写。
            unsafe { out.write(ptr::null_mut()) };
        }
        Err(E_NOINTERFACE.into())
    }

    fn OpenPropertyStore(&self, _access: STGM) -> Result<IPropertyStore> {
        Ok(EndpointProperties::store(self.0))
    }

    fn GetId(&self) -> Result<PWSTR> {
        task_string(&self.0.unwrap_or(EndpointId::from_u128(0)).mmdevice_id())
    }

    fn GetState(&self) -> Result<DEVICE_STATE> {
        Ok(DEVICE_STATE_ACTIVE)
    }
}

/// `APOInitSystemEffects3` 中的服务提供者：不提供任何服务。
#[implement(IServiceProvider)]
pub(crate) struct ServiceProvider;

impl ServiceProvider {
    pub(crate) fn create() -> IServiceProvider {
        Self.into()
    }
}

impl IServiceProvider_Impl for ServiceProvider_Impl {
    fn QueryService(
        &self,
        _service: *const GUID,
        _iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if !out.is_null() {
            // SAFETY: 非空且可写。
            unsafe { out.write(ptr::null_mut()) };
        }
        Err(E_NOINTERFACE.into())
    }
}

#[implement(IAudioMediaType)]
pub struct MediaType {
    format: UNCOMPRESSEDAUDIOFORMAT,
    wave: WAVEFORMATEXTENSIBLE,
    compressed: bool,
}

/// `AUDIOMEDIATYPE_EQUAL_FORMAT_TYPES | _FORMAT_DATA | _FORMAT_USER_DATA`。
const EQUAL: u32 = 0x7;
/// `WAVE_FORMAT_EXTENSIBLE`。
const EXTENSIBLE: u16 = 0xfffe;

impl MediaType {
    pub(crate) fn uncompressed(format: UNCOMPRESSEDAUDIOFORMAT) -> IAudioMediaType {
        Self::with(format, false)
    }

    pub fn compressed(format: UNCOMPRESSEDAUDIOFORMAT) -> IAudioMediaType {
        Self::with(format, true)
    }

    fn with(format: UNCOMPRESSEDAUDIOFORMAT, compressed: bool) -> IAudioMediaType {
        let block = format.dwSamplesPerFrame * format.dwBytesPerSampleContainer;
        let rate = format.fFramesPerSecond as u32;
        let mut wave = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: EXTENSIBLE,
                nChannels: format.dwSamplesPerFrame as u16,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate.wrapping_mul(block),
                nBlockAlign: block as u16,
                wBitsPerSample: (format.dwBytesPerSampleContainer * 8) as u16,
                cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
            },
            dwChannelMask: format.dwChannelMask,
            SubFormat: format.guidFormatType,
            ..Default::default()
        };
        wave.Samples.wValidBitsPerSample = format.dwValidBitsPerSample as u16;
        Self {
            format,
            wave,
            compressed,
        }
        .into()
    }
}

#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "windows-rs generated interface methods take raw pointers without being marked unsafe"
)]
impl IAudioMediaType_Impl for MediaType_Impl {
    fn IsCompressedFormat(&self) -> Result<BOOL> {
        Ok(self.compressed.into())
    }

    fn IsEqual(&self, other: Ref<IAudioMediaType>) -> Result<u32> {
        let other = other.ok()?;
        let mut format = UNCOMPRESSEDAUDIOFORMAT::default();
        // SAFETY: 接口有效，输出缓冲有效。
        unsafe { other.GetUncompressedAudioFormat(&raw mut format) }?;
        let same = format.guidFormatType == self.format.guidFormatType
            && format.dwSamplesPerFrame == self.format.dwSamplesPerFrame
            && format.dwBytesPerSampleContainer == self.format.dwBytesPerSampleContainer
            && format.dwValidBitsPerSample == self.format.dwValidBitsPerSample
            && format.fFramesPerSecond.to_bits() == self.format.fFramesPerSecond.to_bits()
            && format.dwChannelMask == self.format.dwChannelMask;
        Ok(if same { EQUAL } else { 0 })
    }

    fn GetAudioFormat(&self) -> *mut WAVEFORMATEX {
        ptr::from_ref(&self.wave).cast_mut().cast()
    }

    fn GetUncompressedAudioFormat(&self, out: *mut UNCOMPRESSEDAUDIOFORMAT) -> Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        if self.compressed {
            return Err(windows::Win32::Media::Audio::Apo::APOERR_FORMAT_NOT_SUPPORTED.into());
        }
        // SAFETY: 非空且可写。
        unsafe { out.write(self.format) };
        Ok(())
    }
}
