use std::{
    mem::{ManuallyDrop, MaybeUninit, offset_of},
    ptr, slice,
};

use wavesprig_core::EndpointId;
use windows::{
    Win32::{
        Foundation::{E_FAIL, S_OK},
        Media::Audio::Apo::{
            APO_BUFFER_FLAGS, APO_CONNECTION_BUFFER_TYPE_EXTERNAL, APO_CONNECTION_DESCRIPTOR,
            APO_CONNECTION_PROPERTY, APO_CONNECTION_PROPERTY_V2, APOInitBaseStruct,
            APOInitSystemEffects, APOInitSystemEffects2, APOInitSystemEffects3, IAudioMediaType,
            IAudioProcessingObject, IAudioProcessingObjectConfiguration, IAudioProcessingObjectRT,
            IAudioSystemEffects2, IAudioSystemEffects3,
        },
        System::Com::IClassFactory,
    },
    core::{Error, GUID, HRESULT, IUnknown, Interface, Result},
};

use crate::{
    com::{DeviceCollection, EndpointProperties, Outer, ServiceProvider},
    format::SampleFormat,
};

const SIGNATURE: u32 = u32::from_be_bytes(*b"ACPS");
pub(crate) const SIGNATURE_V2: u32 = u32::from_be_bytes(*b"ACP2");
const DESCRIPTOR_SIGNATURE: u32 = u32::from_be_bytes(*b"ACDS");
/// `AUDIO_SIGNALPROCESSINGMODE_DEFAULT`。
pub const MODE_DEFAULT: GUID = GUID::from_u128(0xc18e2f7e_933d_4965_b7d1_1eef228d2af3);
/// `AUDIO_SIGNALPROCESSINGMODE_RAW`。
pub const MODE_RAW: GUID = GUID::from_u128(0x9e90ea20_b493_4fd1_a1a8_7e1361a956cf);

/// 引擎传给 `Initialize` 的结构，按实例支持到哪个 `IAudioSystemEffects` 版本选择（[`Apo::init_kind`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitKind {
    Effects,
    Effects2,
    Effects3,
}

impl InitKind {
    pub const fn size(self) -> usize {
        match self {
            Self::Effects => size_of::<APOInitSystemEffects>(),
            Self::Effects2 => size_of::<APOInitSystemEffects2>(),
            Self::Effects3 => size_of::<APOInitSystemEffects3>(),
        }
    }

    /// 引擎总是给出的接口指针在结构中的偏移：端点属性存储、设备集合，以及效果属性存储或服务提供者。
    pub(crate) const fn required_interfaces(self) -> [usize; 3] {
        match self {
            Self::Effects => [
                offset_of!(APOInitSystemEffects, pAPOEndpointProperties),
                offset_of!(APOInitSystemEffects, pAPOSystemEffectsProperties),
                offset_of!(APOInitSystemEffects, pDeviceCollection),
            ],
            Self::Effects2 => [
                offset_of!(APOInitSystemEffects2, pAPOEndpointProperties),
                offset_of!(APOInitSystemEffects2, pAPOSystemEffectsProperties),
                offset_of!(APOInitSystemEffects2, pDeviceCollection),
            ],
            Self::Effects3 => [
                offset_of!(APOInitSystemEffects3, pAPOEndpointProperties),
                offset_of!(APOInitSystemEffects3, pServiceProvider),
                offset_of!(APOInitSystemEffects3, pDeviceCollection),
            ],
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct InitParams {
    pub kind: InitKind,
    pub clsid: GUID,
    pub endpoint: Option<EndpointId>,
    pub mode: GUID,
    pub discovery_only: bool,
}

impl InitParams {
    pub fn new(kind: InitKind, clsid: GUID, endpoint: Option<EndpointId>) -> Self {
        Self {
            kind,
            clsid,
            endpoint,
            mode: MODE_DEFAULT,
            discovery_only: false,
        }
    }
}

pub struct Apo {
    pub apo: IAudioProcessingObject,
    pub config: IAudioProcessingObjectConfiguration,
    pub rt: IAudioProcessingObjectRT,
    /// 实例身份：聚合时是外层对象，否则是 APO 自己的 `IUnknown`。
    pub identity: IUnknown,
    outer: Option<Outer>,
}

impl Apo {
    pub fn aggregated(factory: &IClassFactory) -> Result<Self> {
        let outer = Outer::new();
        // SAFETY: 外层对象有效；聚合时只请求 IUnknown。
        let inner: IUnknown = unsafe { factory.CreateInstance(outer.unknown()) }?;
        outer.set_inner(inner)?;
        let identity = outer.unknown().clone();
        Self::from_identity(identity, Some(outer))
    }

    pub fn direct(factory: &IClassFactory) -> Result<Self> {
        // SAFETY: 不聚合。
        let identity: IUnknown = unsafe { factory.CreateInstance(None) }?;
        Self::from_identity(identity, None)
    }

    fn from_identity(identity: IUnknown, outer: Option<Outer>) -> Result<Self> {
        Ok(Self {
            apo: identity.cast()?,
            config: identity.cast()?,
            rt: identity.cast()?,
            identity,
            outer,
        })
    }

    pub fn outer(&self) -> Option<&Outer> {
        self.outer.as_ref()
    }

    pub fn initialize(&self, endpoint: Option<EndpointId>) -> HRESULT {
        self.initialize_with(&InitParams::new(InitKind::Effects2, crate::CLSID, endpoint))
    }

    /// 引擎的做法：按实例支持的最高 `IAudioSystemEffects` 版本选初始化结构。
    pub fn init_kind(&self) -> InitKind {
        if self.identity.cast::<IAudioSystemEffects3>().is_ok() {
            InitKind::Effects3
        } else if self.identity.cast::<IAudioSystemEffects2>().is_ok() {
            InitKind::Effects2
        } else {
            InitKind::Effects
        }
    }

    pub fn initialize_with(&self, params: &InitParams) -> HRESULT {
        let base = APOInitBaseStruct {
            cbSize: params.kind.size() as u32,
            clsid: params.clsid,
        };
        let endpoint = EndpointProperties::store(params.endpoint);
        let devices = DeviceCollection::create(params.endpoint);
        match params.kind {
            InitKind::Effects => {
                let effects = EndpointProperties::store(None);
                self.initialize_struct(|init: &mut APOInitSystemEffects| {
                    init.APOInit = base;
                    init.pAPOEndpointProperties = borrow(&endpoint);
                    init.pAPOSystemEffectsProperties = borrow(&effects);
                    init.pDeviceCollection = borrow(&devices);
                })
            }
            InitKind::Effects2 => {
                let effects = EndpointProperties::store(None);
                self.initialize_struct(|init: &mut APOInitSystemEffects2| {
                    init.APOInit = base;
                    init.pAPOEndpointProperties = borrow(&endpoint);
                    init.pAPOSystemEffectsProperties = borrow(&effects);
                    init.pDeviceCollection = borrow(&devices);
                    init.AudioProcessingMode = params.mode;
                    init.InitializeForDiscoveryOnly = params.discovery_only.into();
                })
            }
            InitKind::Effects3 => {
                let services = ServiceProvider::create();
                self.initialize_struct(|init: &mut APOInitSystemEffects3| {
                    init.APOInit = base;
                    init.pAPOEndpointProperties = borrow(&endpoint);
                    init.pServiceProvider = borrow(&services);
                    init.pDeviceCollection = borrow(&devices);
                    init.AudioProcessingMode = params.mode;
                    init.InitializeForDiscoveryOnly = params.discovery_only.into();
                })
            }
        }
    }

    /// 替身会复制整个结构，填充字节也须已初始化：原位清零后逐字段填写，不按值移动。
    fn initialize_struct<T>(&self, fill: impl FnOnce(&mut T)) -> HRESULT {
        let mut data = MaybeUninit::<T>::uninit();
        // SAFETY: T 只取 APO 初始化结构，全零是有效的空结构。
        let init = unsafe {
            data.as_mut_ptr().write_bytes(0, 1);
            data.assume_init_mut()
        };
        fill(init);
        // SAFETY: 结构和其中的接口在调用期间有效。
        unsafe {
            (self.apo.vtable().Initialize)(
                self.apo.as_raw(),
                size_of::<T>() as u32,
                ptr::from_ref(init).cast(),
            )
        }
    }

    /// 直接调用方法表，以区分 `S_OK` 与 `S_FALSE`。
    pub fn is_input_format_supported(
        &self,
        opposite: Option<&IAudioMediaType>,
        requested: Option<&IAudioMediaType>,
    ) -> (HRESULT, Option<IAudioMediaType>) {
        let f = self.apo.vtable().IsInputFormatSupported;
        self.format_call(f, opposite, requested)
    }

    pub fn is_output_format_supported(
        &self,
        opposite: Option<&IAudioMediaType>,
        requested: Option<&IAudioMediaType>,
    ) -> (HRESULT, Option<IAudioMediaType>) {
        let f = self.apo.vtable().IsOutputFormatSupported;
        self.format_call(f, opposite, requested)
    }

    fn format_call(
        &self,
        f: unsafe extern "system" fn(
            *mut core::ffi::c_void,
            *mut core::ffi::c_void,
            *mut core::ffi::c_void,
            *mut *mut core::ffi::c_void,
        ) -> HRESULT,
        opposite: Option<&IAudioMediaType>,
        requested: Option<&IAudioMediaType>,
    ) -> (HRESULT, Option<IAudioMediaType>) {
        let raw = |t: Option<&IAudioMediaType>| t.map_or(ptr::null_mut(), Interface::as_raw);
        let mut out = ptr::null_mut();
        // SAFETY: 接口指针有效或为空；成功时得到一个引用。
        unsafe {
            let result = f(
                self.apo.as_raw(),
                raw(opposite),
                raw(requested),
                &raw mut out,
            );
            (
                result,
                (!out.is_null()).then(|| IAudioMediaType::from_raw(out)),
            )
        }
    }

    /// 引擎的协商：先以输出（混音格式）为相反方向问输入（应用格式），再以输入为相反方向问输出。
    /// 两次都须 `S_OK`。
    pub fn negotiate(&self, input: &SampleFormat, output: &SampleFormat) -> Result<()> {
        let (input, output) = (input.media_type(), output.media_type());
        let results = [
            self.is_input_format_supported(Some(&output), Some(&input))
                .0,
            self.is_output_format_supported(Some(&input), Some(&output))
                .0,
        ];
        for result in results {
            if result != S_OK {
                return Err(Error::from_hresult(if result.is_ok() {
                    E_FAIL
                } else {
                    result
                }));
            }
        }
        Ok(())
    }

    pub fn lock(
        &self,
        input: &IAudioMediaType,
        output: &IAudioMediaType,
        max_frames: u32,
    ) -> HRESULT {
        let descriptor = |format: &IAudioMediaType| APO_CONNECTION_DESCRIPTOR {
            Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
            pBuffer: 0,
            u32MaxFrameCount: max_frames,
            pFormat: borrow(format),
            u32Signature: DESCRIPTOR_SIGNATURE,
        };
        let input = descriptor(input);
        let output = descriptor(output);
        // SAFETY: 描述在调用期间有效。
        hresult(unsafe {
            self.config
                .LockForProcess(&[&raw const input], &[&raw const output])
        })
    }

    pub fn lock_format(&self, format: &SampleFormat, max_frames: u32) -> HRESULT {
        let media = format.media_type();
        self.lock(&media, &media, max_frames)
    }

    pub fn unlock(&self) -> HRESULT {
        // SAFETY: 无参数。
        hresult(unsafe { self.config.UnlockForProcess() })
    }

    /// # Safety
    /// 两个连接的缓冲按锁定时的最大帧数分配。
    pub unsafe fn process(
        &self,
        input: &APO_CONNECTION_PROPERTY_V2,
        output: &mut APO_CONNECTION_PROPERTY_V2,
    ) {
        let input = ptr::from_ref(input).cast::<APO_CONNECTION_PROPERTY>();
        let mut output = ptr::from_mut(output).cast::<APO_CONNECTION_PROPERTY>();
        // SAFETY: 由调用方保证；各一个连接。
        unsafe { self.rt.APOProcess(1, &raw const input, 1, &raw mut output) };
    }
}

/// 放进初始化结构的接口：借用，不增加引用，`ManuallyDrop` 也不释放。
fn borrow<T: Interface>(interface: &T) -> ManuallyDrop<Option<T>> {
    // SAFETY: 与 `interface` 同一指针，在结构使用期间存活。
    ManuallyDrop::new(Some(unsafe { T::from_raw(interface.as_raw()) }))
}

pub fn connection(
    buffer: *mut u8,
    frames: u32,
    flags: APO_BUFFER_FLAGS,
    qpc: Option<u64>,
) -> APO_CONNECTION_PROPERTY_V2 {
    APO_CONNECTION_PROPERTY_V2 {
        property: APO_CONNECTION_PROPERTY {
            pBuffer: buffer.expose_provenance(),
            u32ValidFrameCount: frames,
            u32BufferFlags: flags,
            u32Signature: if qpc.is_some() {
                SIGNATURE_V2
            } else {
                SIGNATURE
            },
        },
        u64QPCTime: qpc.unwrap_or(0),
    }
}

fn hresult(result: Result<()>) -> HRESULT {
    result.map_or_else(|e| e.code(), |()| S_OK)
}

/// 引擎分配的连接缓冲：16 字节对齐，末尾带守护字节以发现越界写。
pub struct Buffer {
    words: Box<[u128]>,
    len: usize,
}

const GUARD_WORDS: usize = 4;
const CANARY: u8 = 0xcd;

impl Buffer {
    pub fn new(len: usize) -> Self {
        let mut buffer = Self {
            words: vec![0; len.div_ceil(size_of::<u128>()) + GUARD_WORDS].into_boxed_slice(),
            len,
        };
        buffer.parts_mut().1.fill(CANARY);
        buffer
    }

    fn parts_mut(&mut self) -> (&mut [u8], &mut [u8]) {
        let size = size_of_val(&*self.words);
        // SAFETY: u128 切片可按字节访问。
        unsafe { slice::from_raw_parts_mut(self.words.as_mut_ptr().cast(), size) }
            .split_at_mut(self.len)
    }

    fn parts(&self) -> (&[u8], &[u8]) {
        // SAFETY: 所有 u128 都已初始化，切片覆盖相同字节。
        unsafe { slice::from_raw_parts(self.words.as_ptr().cast(), size_of_val(&*self.words)) }
            .split_at(self.len)
    }

    pub fn bytes(&self) -> &[u8] {
        self.parts().0
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.parts_mut().0
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.words.as_mut_ptr().cast()
    }

    pub fn intact(&self) -> bool {
        self.parts().1.iter().all(|&b| b == CANARY)
    }
}
