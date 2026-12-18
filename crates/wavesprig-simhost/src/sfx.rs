//! 可聚合的测试 SFX：校验初始化结构，记录控制调用，实时回调按位变换并映射声道。

use std::{
    ffi::c_void,
    mem::offset_of,
    ptr, slice,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence},
    },
};

use windows::{
    Win32::{
        Foundation::{
            CLASS_E_NOAGGREGATION, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_OUTOFMEMORY,
            E_POINTER, HANDLE, S_OK,
        },
        Media::Audio::Apo::{
            APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY, APO_CONNECTION_PROPERTY_V2,
            APO_FLAG, APO_REG_PROPERTIES, APOERR_ALREADY_INITIALIZED, APOERR_ALREADY_UNLOCKED,
            APOERR_APO_LOCKED, APOERR_FORMAT_NOT_SUPPORTED, APOERR_NOT_INITIALIZED,
            APOInitBaseStruct, AUDIO_SYSTEMEFFECT_STATE, BUFFER_INVALID, BUFFER_SILENT,
            BUFFER_VALID, IAudioMediaType, IAudioProcessingObject, IAudioProcessingObject_Vtbl,
            IAudioProcessingObjectConfiguration, IAudioProcessingObjectConfiguration_Vtbl,
            IAudioProcessingObjectRT, IAudioProcessingObjectRT_Vtbl, IAudioSystemEffects,
            IAudioSystemEffects_Vtbl, IAudioSystemEffects2, IAudioSystemEffects2_Vtbl,
            IAudioSystemEffects3, IAudioSystemEffects3_Vtbl, UNCOMPRESSEDAUDIOFORMAT,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, CoRegisterClassObject, CoRevokeClassObject, CoTaskMemAlloc,
            IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE,
        },
    },
    core::{BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Ref, Result, implement},
};

use crate::{
    apo::{InitKind, SIGNATURE_V2},
    format::SUBTYPE_FLOAT,
};

/// `APO_FLAG_FRAMESPERSECOND_MUST_MATCH`：只要求采样率相同。
pub const FLAGS: u32 = 0x4;
/// 私有探测接口：`IUnknown` 加一个返回 [`PROBE_TAG`] 的方法。
pub const PROBE_IID: GUID = GUID::from_u128(0x3c5f0b5e_8f0e_4a52_9d0b_6b7f3f2a9e11);
pub const PROBE_TAG: u32 = 0x5f5f_c0de;
const MAX_CHANNELS: u32 = 32;

pub const fn transform(bits: u32, channel: u32) -> u32 {
    bits.rotate_left(channel % 31 + 1) ^ 0x5a5a_5a5a
}

#[derive(Clone, Debug)]
pub struct Behavior {
    /// 支持到的 `IAudioSystemEffects` 版本：1、2 或 3。
    pub effects_version: u32,
    pub refuse_aggregation: bool,
    pub fail: Failures,
    pub latency: i64,
    /// `CalcInputFrames`/`CalcOutputFrames` 在帧数上加的值，用来区分转发与直通。
    pub calc_delta: u32,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            effects_version: 1,
            refuse_aggregation: false,
            fail: Failures::default(),
            latency: 0,
            calc_delta: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Failures {
    pub is_input: Option<HRESULT>,
    pub is_output: Option<HRESULT>,
    pub lock: Option<HRESULT>,
    pub unlock: Option<HRESULT>,
    pub reset: Option<HRESULT>,
    pub latency: Option<HRESULT>,
    pub channel_count: Option<HRESULT>,
    pub registration: Option<HRESULT>,
}

/// 收到的控制调用。指针参数记为地址，用于确认原样转交。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Reset,
    GetLatency {
        time: usize,
    },
    GetRegistrationProperties {
        out: usize,
    },
    Initialize {
        size: u32,
        bytes: Vec<u8>,
    },
    IsInputFormatSupported {
        opposite: usize,
        requested: usize,
        supported: usize,
    },
    IsOutputFormatSupported {
        opposite: usize,
        requested: usize,
        supported: usize,
    },
    GetInputChannelCount {
        count: usize,
    },
    LockForProcess {
        inputs: (u32, usize),
        outputs: (u32, usize),
    },
    UnlockForProcess,
}

#[derive(Debug, Default)]
pub struct Instance {
    calls: Mutex<Vec<Call>>,
    /// 非委托 `IUnknown` 的引用计数。
    refs: AtomicU32,
    pub processed: AtomicU64,
    destroyed: AtomicBool,
    /// 创建时的控制者（地址）；未聚合时为 0。
    pub controller: usize,
}

impl Instance {
    pub fn take_calls(&self) -> Vec<Call> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn refs(&self) -> u32 {
        self.refs.load(Ordering::Acquire)
    }

    pub fn destroyed(&self) -> bool {
        self.destroyed.load(Ordering::Acquire)
    }

    fn log(&self, call: Call) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
    }
}

type Hook = Box<dyn Fn(&Instance) + Send + Sync>;

pub struct FakeSfx {
    pub clsid: GUID,
    behavior: Behavior,
    instances: Mutex<Vec<Arc<Instance>>>,
    on_destroy: Mutex<Option<Hook>>,
}

impl FakeSfx {
    pub fn new(clsid: GUID, behavior: Behavior) -> Arc<Self> {
        Arc::new(Self {
            clsid,
            behavior,
            instances: Mutex::new(Vec::new()),
            on_destroy: Mutex::new(None),
        })
    }

    pub fn factory(self: &Arc<Self>) -> IClassFactory {
        Factory(self.clone()).into()
    }

    /// 在本进程注册类对象，`CoCreateInstance` 因此能找到它；返回值释放时注销。调用线程须已初始化 COM。
    pub fn register(self: &Arc<Self>) -> Result<Registration> {
        // SAFETY: 工厂由 COM 持有，Registration 释放时注销。
        unsafe {
            CoRegisterClassObject(
                &raw const self.clsid,
                &self.factory(),
                CLSCTX_INPROC_SERVER,
                REGCLS_MULTIPLEUSE,
            )
        }
        .map(Registration)
    }

    pub fn instances(&self) -> Vec<Arc<Instance>> {
        self.instances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// 每个实例析构时（在其内存释放之前）调用。
    pub fn on_destroy(&self, hook: impl Fn(&Instance) + Send + Sync + 'static) {
        *self
            .on_destroy
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(hook));
    }
}

pub struct Registration(u32);

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: cookie 来自 CoRegisterClassObject，只撤销一次。
        let _ = unsafe { CoRevokeClassObject(self.0) };
    }
}

#[implement(IClassFactory)]
struct Factory(Arc<FakeSfx>);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: 非空。
        let (iid, out) = unsafe { (*iid, &mut *out) };
        *out = ptr::null_mut();
        let outer = outer.as_ref().map_or(ptr::null_mut(), Interface::as_raw);
        if !outer.is_null() && (self.0.behavior.refuse_aggregation || iid != IUnknown::IID) {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let instance = Arc::new(Instance {
            refs: AtomicU32::new(1),
            controller: outer as usize,
            ..Default::default()
        });
        self.0
            .instances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(instance.clone());
        let object = Box::into_raw(Box::new(Sfx {
            unknown: Port(ptr::from_ref(&INNER_VTBL).cast()),
            apo: Port(ptr::from_ref(&APO_VTBL).cast()),
            config: Port(ptr::from_ref(&CONFIG_VTBL).cast()),
            rt: Port(ptr::from_ref(&RT_VTBL).cast()),
            effects: Port(ptr::from_ref(&EFFECTS_VTBL).cast()),
            probe: Port(ptr::from_ref(&PROBE_VTBL).cast()),
            outer,
            class: self.0.clone(),
            instance,
            initialized: AtomicBool::new(false),
            input_channels: AtomicU32::new(0),
            output_channels: AtomicU32::new(0),
            max_frames: AtomicU32::new(0),
        }));
        let inner = object.cast::<c_void>();
        if outer.is_null() {
            // SAFETY: 刚创建的对象：查询后放下初始引用，失败时对象随之销毁。
            let result = unsafe {
                (*object).outer = inner;
                let result = inner_query(inner, &raw const iid, out);
                inner_release(inner);
                result
            };
            return result.ok();
        }
        *out = inner;
        Ok(())
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

#[repr(C)]
struct Port(*const c_void);

#[repr(C)]
struct Sfx {
    unknown: Port,
    apo: Port,
    config: Port,
    rt: Port,
    effects: Port,
    probe: Port,
    outer: *mut c_void,
    class: Arc<FakeSfx>,
    instance: Arc<Instance>,
    initialized: AtomicBool,
    /// 锁定的输入、输出声道数与最大帧数；未锁定时为 0。
    input_channels: AtomicU32,
    output_channels: AtomicU32,
    max_frames: AtomicU32,
}

/// # Safety
/// `this` 是位于 `Sfx` 内 `offset` 处的接口指针，对象存活。
unsafe fn sfx<'a>(this: *mut c_void, offset: usize) -> &'a Sfx {
    // SAFETY: 由调用方保证。
    unsafe { &*this.byte_sub(offset).cast::<Sfx>() }
}

/// # Safety
/// `unknown` 是有效的 COM 接口指针。
unsafe fn vtable<'a>(unknown: *mut c_void) -> &'a IUnknown_Vtbl {
    // SAFETY: COM 接口指针的首个字段是方法表指针。
    unsafe { &**unknown.cast::<*const IUnknown_Vtbl>() }
}

static INNER_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: inner_query,
    AddRef: inner_add_ref,
    Release: inner_release,
};

unsafe extern "system" fn inner_query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || iid.is_null() {
        return E_POINTER;
    }
    // SAFETY: 指针已检查；`this` 是对象首地址。
    unsafe {
        out.write(ptr::null_mut());
        let object = &*this.cast::<Sfx>();
        let version = object.class.behavior.effects_version;
        let offset = match *iid {
            IUnknown::IID => {
                object.instance.refs.fetch_add(1, Ordering::Relaxed);
                out.write(this);
                return S_OK;
            }
            IAudioProcessingObject::IID => offset_of!(Sfx, apo),
            IAudioProcessingObjectConfiguration::IID => offset_of!(Sfx, config),
            IAudioProcessingObjectRT::IID => offset_of!(Sfx, rt),
            IAudioSystemEffects::IID => offset_of!(Sfx, effects),
            IAudioSystemEffects2::IID if version >= 2 => offset_of!(Sfx, effects),
            IAudioSystemEffects3::IID if version >= 3 => offset_of!(Sfx, effects),
            PROBE_IID => offset_of!(Sfx, probe),
            _ => return E_NOINTERFACE,
        };
        (vtable(object.outer).AddRef)(object.outer);
        out.write(this.byte_add(offset));
        S_OK
    }
}

unsafe extern "system" fn inner_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: 存活对象的首地址。
    unsafe { &*this.cast::<Sfx>() }
        .instance
        .refs
        .fetch_add(1, Ordering::Relaxed)
        + 1
}

unsafe extern "system" fn inner_release(this: *mut c_void) -> u32 {
    let object = this.cast::<Sfx>();
    // SAFETY: this 指向存活的 SFX 的首接口。
    let instance = unsafe { &(*object).instance };
    let remaining = instance.refs.fetch_sub(1, Ordering::Release) - 1;
    if remaining == 0 {
        fence(Ordering::Acquire);
        // SAFETY: 最后一个引用；对象由 `CreateInstance` 以 Box 分配。
        let object = unsafe { Box::from_raw(object) };
        object.instance.destroyed.store(true, Ordering::Release);
        if let Some(hook) = &*object
            .class
            .on_destroy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            hook(&object.instance);
        }
    }
    remaining
}

const fn delegating<const OFFSET: usize>() -> IUnknown_Vtbl {
    unsafe extern "system" fn query<const OFFSET: usize>(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        // SAFETY: 控制者在对象存活期间有效。
        unsafe {
            let outer = sfx(this, OFFSET).outer;
            (vtable(outer).QueryInterface)(outer, iid, out)
        }
    }
    unsafe extern "system" fn add_ref<const OFFSET: usize>(this: *mut c_void) -> u32 {
        // SAFETY: 控制者在对象存活期间有效。
        unsafe {
            let outer = sfx(this, OFFSET).outer;
            (vtable(outer).AddRef)(outer)
        }
    }
    unsafe extern "system" fn release<const OFFSET: usize>(this: *mut c_void) -> u32 {
        // SAFETY: 控制者有效，Release 后本对象可能已销毁。
        unsafe {
            let outer = sfx(this, OFFSET).outer;
            (vtable(outer).Release)(outer)
        }
    }
    IUnknown_Vtbl {
        QueryInterface: query::<OFFSET>,
        AddRef: add_ref::<OFFSET>,
        Release: release::<OFFSET>,
    }
}

const APO: usize = offset_of!(Sfx, apo);

static APO_VTBL: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl {
    base__: delegating::<APO>(),
    Reset: reset,
    GetLatency: get_latency,
    GetRegistrationProperties: get_registration_properties,
    Initialize: initialize,
    IsInputFormatSupported: is_input_format_supported,
    IsOutputFormatSupported: is_output_format_supported,
    GetInputChannelCount: get_input_channel_count,
};

fn enter(object: &Sfx, call: Call, fail: impl Fn(&Failures) -> Option<HRESULT>) -> Option<HRESULT> {
    object.instance.log(call);
    fail(&object.class.behavior.fail)
}

unsafe extern "system" fn reset(this: *mut c_void) -> HRESULT {
    // SAFETY: 本对象的接口。
    let object = unsafe { sfx(this, APO) };
    enter(object, Call::Reset, |f| f.reset).unwrap_or(S_OK)
}

unsafe extern "system" fn get_latency(this: *mut c_void, time: *mut i64) -> HRESULT {
    // SAFETY: this 是本对象的 APO 接口。
    let object = unsafe { sfx(this, APO) };
    let call = Call::GetLatency {
        time: time as usize,
    };
    if let Some(fail) = enter(object, call, |f| f.latency) {
        return fail;
    }
    // SAFETY: 非空时可写。
    match unsafe { time.as_mut() } {
        Some(time) => {
            *time = object.class.behavior.latency;
            S_OK
        }
        None => E_POINTER,
    }
}

unsafe extern "system" fn get_registration_properties(
    this: *mut c_void,
    out: *mut *mut APO_REG_PROPERTIES,
) -> HRESULT {
    // SAFETY: this 是本对象的 APO 接口。
    let object = unsafe { sfx(this, APO) };
    let call = Call::GetRegistrationProperties { out: out as usize };
    if let Some(fail) = enter(object, call, |f| f.registration) {
        return fail;
    }
    if out.is_null() {
        return E_POINTER;
    }
    let mut properties = APO_REG_PROPERTIES {
        clsid: object.class.clsid,
        Flags: APO_FLAG(FLAGS.cast_signed()),
        u32MajorVersion: 1,
        u32MinInputConnections: 1,
        u32MaxInputConnections: 1,
        u32MinOutputConnections: 1,
        u32MaxOutputConnections: 1,
        u32MaxInstances: u32::MAX,
        u32NumAPOInterfaces: 1,
        iidAPOInterfaceList: [IAudioProcessingObject::IID],
        ..Default::default()
    };
    for (slot, unit) in properties
        .szFriendlyName
        .iter_mut()
        .zip("FakeSfx".encode_utf16())
    {
        *slot = unit;
    }
    // SAFETY: 调用方以 CoTaskMemFree 释放；大小与对齐满足结构要求。
    unsafe {
        let p = CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()).cast::<APO_REG_PROPERTIES>();
        out.write(p);
        if p.is_null() {
            return E_OUTOFMEMORY;
        }
        p.write(properties);
    }
    S_OK
}

impl Behavior {
    fn init_kind(&self) -> InitKind {
        match self.effects_version {
            3 => InitKind::Effects3,
            2 => InitKind::Effects2,
            _ => InitKind::Effects,
        }
    }
}

unsafe extern "system" fn initialize(this: *mut c_void, size: u32, data: *const u8) -> HRESULT {
    // SAFETY: this 是本对象的 APO 接口。
    let object = unsafe { sfx(this, APO) };
    let bytes = if data.is_null() {
        Vec::new()
    } else {
        // SAFETY: 引擎提供 `size` 字节。
        unsafe { slice::from_raw_parts(data, size as usize) }.to_vec()
    };
    object.instance.log(Call::Initialize { size, bytes });
    let kind = object.class.behavior.init_kind();
    if data.is_null() || size as usize != kind.size() {
        return E_INVALIDARG;
    }
    // SAFETY: 长度已检查；各字段都在结构之内。
    let (base, interfaces) = unsafe {
        let pointer = |offset: usize| data.add(offset).cast::<usize>().read_unaligned();
        (
            data.cast::<APOInitBaseStruct>().read_unaligned(),
            kind.required_interfaces().map(pointer),
        )
    };
    if base.cbSize != size || base.clsid != object.class.clsid || interfaces.contains(&0) {
        return E_INVALIDARG;
    }
    if object.initialized.swap(true, Ordering::Relaxed) {
        return APOERR_ALREADY_INITIALIZED;
    }
    S_OK
}

fn float_format(media: Option<&IAudioMediaType>) -> Option<UNCOMPRESSEDAUDIOFORMAT> {
    let media = media?;
    let mut format = UNCOMPRESSEDAUDIOFORMAT::default();
    // SAFETY: 接口有效，输出缓冲有效。
    unsafe { media.GetUncompressedAudioFormat(&raw mut format) }.ok()?;
    (format.guidFormatType == SUBTYPE_FLOAT
        && format.dwBytesPerSampleContainer == 4
        && (1..=MAX_CHANNELS).contains(&format.dwSamplesPerFrame))
    .then_some(format)
}

/// 接受任意 float32 声道组合（只要求采样率与相反方向相同）。
///
/// # Safety
/// 指针为空或有效。
unsafe fn negotiate(
    opposite: *mut c_void,
    requested: *mut c_void,
    supported: *mut *mut c_void,
) -> HRESULT {
    if supported.is_null() {
        return E_POINTER;
    }
    // SAFETY: 由调用方保证。
    unsafe {
        supported.write(ptr::null_mut());
        let opposite = IAudioMediaType::from_raw_borrowed(&opposite);
        let Some(media) = IAudioMediaType::from_raw_borrowed(&requested) else {
            return E_POINTER;
        };
        let Some(format) = float_format(Some(media)) else {
            return APOERR_FORMAT_NOT_SUPPORTED;
        };
        if let Some(other) = opposite.and_then(|o| float_format(Some(o)))
            && other.fFramesPerSecond.to_bits() != format.fFramesPerSecond.to_bits()
        {
            return APOERR_FORMAT_NOT_SUPPORTED;
        }
        supported.write(media.clone().into_raw());
    }
    S_OK
}

unsafe extern "system" fn is_input_format_supported(
    this: *mut c_void,
    opposite: *mut c_void,
    requested: *mut c_void,
    supported: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: 本对象的接口。
    let object = unsafe { sfx(this, APO) };
    let call = Call::IsInputFormatSupported {
        opposite: opposite as usize,
        requested: requested as usize,
        supported: supported as usize,
    };
    match enter(object, call, |f| f.is_input) {
        Some(fail) => fail,
        // SAFETY: 参数由调用方提供。
        None => unsafe { negotiate(opposite, requested, supported) },
    }
}

unsafe extern "system" fn is_output_format_supported(
    this: *mut c_void,
    opposite: *mut c_void,
    requested: *mut c_void,
    supported: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: 本对象的接口。
    let object = unsafe { sfx(this, APO) };
    let call = Call::IsOutputFormatSupported {
        opposite: opposite as usize,
        requested: requested as usize,
        supported: supported as usize,
    };
    match enter(object, call, |f| f.is_output) {
        Some(fail) => fail,
        // SAFETY: 参数由调用方提供。
        None => unsafe { negotiate(opposite, requested, supported) },
    }
}

unsafe extern "system" fn get_input_channel_count(this: *mut c_void, count: *mut u32) -> HRESULT {
    // SAFETY: 本对象的接口。
    let object = unsafe { sfx(this, APO) };
    let call = Call::GetInputChannelCount {
        count: count as usize,
    };
    if let Some(fail) = enter(object, call, |f| f.channel_count) {
        return fail;
    }
    // SAFETY: 非空时可写。
    let Some(count) = (unsafe { count.as_mut() }) else {
        return E_POINTER;
    };
    *count = object.input_channels.load(Ordering::Relaxed);
    if *count == 0 {
        APOERR_NOT_INITIALIZED
    } else {
        S_OK
    }
}

const CONFIG: usize = offset_of!(Sfx, config);

static CONFIG_VTBL: IAudioProcessingObjectConfiguration_Vtbl =
    IAudioProcessingObjectConfiguration_Vtbl {
        base__: delegating::<CONFIG>(),
        LockForProcess: lock_for_process,
        UnlockForProcess: unlock_for_process,
    };

unsafe extern "system" fn lock_for_process(
    this: *mut c_void,
    input_count: u32,
    inputs: *const *const APO_CONNECTION_DESCRIPTOR,
    output_count: u32,
    outputs: *const *const APO_CONNECTION_DESCRIPTOR,
) -> HRESULT {
    // SAFETY: 本对象的接口。
    let object = unsafe { sfx(this, CONFIG) };
    let call = Call::LockForProcess {
        inputs: (input_count, inputs as usize),
        outputs: (output_count, outputs as usize),
    };
    if let Some(fail) = enter(object, call, |f| f.lock) {
        return fail;
    }
    if object.input_channels.load(Ordering::Relaxed) != 0 {
        return APOERR_APO_LOCKED;
    }
    let first = |count: u32, list: *const *const APO_CONNECTION_DESCRIPTOR| {
        // SAFETY: 引擎提供 `count` 个描述指针。
        let descriptor = (count == 1 && !list.is_null()).then(|| unsafe { (*list).as_ref() })??;
        Some((
            float_format(descriptor.pFormat.as_ref())?,
            descriptor.u32MaxFrameCount,
        ))
    };
    let (Some((input, in_frames)), Some((output, out_frames))) =
        (first(input_count, inputs), first(output_count, outputs))
    else {
        return APOERR_FORMAT_NOT_SUPPORTED;
    };
    object
        .max_frames
        .store(in_frames.min(out_frames), Ordering::Relaxed);
    object
        .output_channels
        .store(output.dwSamplesPerFrame, Ordering::Relaxed);
    object
        .input_channels
        .store(input.dwSamplesPerFrame, Ordering::Release);
    S_OK
}

unsafe extern "system" fn unlock_for_process(this: *mut c_void) -> HRESULT {
    // SAFETY: 本对象的接口。
    let object = unsafe { sfx(this, CONFIG) };
    if let Some(fail) = enter(object, Call::UnlockForProcess, |f| f.unlock) {
        return fail;
    }
    if object.input_channels.swap(0, Ordering::Relaxed) == 0 {
        APOERR_ALREADY_UNLOCKED
    } else {
        S_OK
    }
}

const RT: usize = offset_of!(Sfx, rt);

static RT_VTBL: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl {
    base__: delegating::<RT>(),
    APOProcess: apo_process,
    CalcInputFrames: calc_input_frames,
    CalcOutputFrames: calc_output_frames,
};

unsafe extern "system" fn apo_process(
    this: *mut c_void,
    input_count: u32,
    inputs: *const *const APO_CONNECTION_PROPERTY,
    output_count: u32,
    outputs: *mut *mut APO_CONNECTION_PROPERTY,
) {
    // SAFETY: 本对象的接口。
    let object = unsafe { sfx(this, RT) };
    object.instance.processed.fetch_add(1, Ordering::Relaxed);
    if input_count != 1 || output_count != 1 || inputs.is_null() || outputs.is_null() {
        return;
    }
    // SAFETY: 引擎提供各一个连接属性。
    let (input, output) = unsafe { (*inputs, *outputs) };
    // SAFETY: 输入属性可读，输出属性由本次回调独占。
    let (source, out) = unsafe { (input.read(), &mut *output) };
    let channels_in = object.input_channels.load(Ordering::Acquire);
    let channels_out = object.output_channels.load(Ordering::Relaxed);
    if channels_in == 0 {
        out.u32ValidFrameCount = 0;
        out.u32BufferFlags = BUFFER_INVALID;
        return;
    }
    let frames = source
        .u32ValidFrameCount
        .min(object.max_frames.load(Ordering::Relaxed));
    let flags = match source.u32BufferFlags {
        BUFFER_VALID => {
            let from = ptr::with_exposed_provenance::<u32>(source.pBuffer);
            let to = ptr::with_exposed_provenance_mut::<u32>(out.pBuffer);
            let mut frame = [0u32; MAX_CHANNELS as usize];
            let (frame, _) = frame.split_at_mut(channels_in as usize);
            for f in 0..frames as usize {
                // SAFETY: 两个缓冲都至少容纳锁定时的最大帧数；先读完一帧再写，原地也正确。
                unsafe {
                    for (c, slot) in frame.iter_mut().enumerate() {
                        *slot = from.add(f * channels_in as usize + c).read_unaligned();
                    }
                    for (c, &sample) in (0..channels_out).zip(frame.iter().cycle()) {
                        let bits = transform(sample, c);
                        to.add(f * channels_out as usize + c as usize)
                            .write_unaligned(bits);
                    }
                }
            }
            BUFFER_VALID
        }
        BUFFER_SILENT => {
            // SAFETY: 输出缓冲至少容纳 `frames` 帧。
            unsafe {
                ptr::with_exposed_provenance_mut::<u32>(out.pBuffer)
                    .write_bytes(0, frames as usize * channels_out as usize);
            }
            BUFFER_SILENT
        }
        _ => BUFFER_INVALID,
    };
    out.u32ValidFrameCount = frames;
    out.u32BufferFlags = flags;
    if source.u32Signature == SIGNATURE_V2 && out.u32Signature == SIGNATURE_V2 {
        // SAFETY: 签名表明两侧都是 V2 结构。
        unsafe {
            (*output.cast::<APO_CONNECTION_PROPERTY_V2>()).u64QPCTime =
                (*input.cast::<APO_CONNECTION_PROPERTY_V2>()).u64QPCTime;
        }
    }
}

unsafe extern "system" fn calc_input_frames(this: *mut c_void, frames: u32) -> u32 {
    // SAFETY: 本对象的接口。
    frames.wrapping_add(unsafe { sfx(this, RT) }.class.behavior.calc_delta)
}

unsafe extern "system" fn calc_output_frames(this: *mut c_void, frames: u32) -> u32 {
    // SAFETY: this 是本对象的 RT 接口。
    frames.wrapping_add(unsafe { sfx(this, RT) }.class.behavior.calc_delta * 2)
}

static EFFECTS_VTBL: IAudioSystemEffects3_Vtbl = IAudioSystemEffects3_Vtbl {
    base__: IAudioSystemEffects2_Vtbl {
        base__: IAudioSystemEffects_Vtbl {
            base__: delegating::<{ offset_of!(Sfx, effects) }>(),
        },
        GetEffectsList: empty_list,
    },
    GetControllableSystemEffectsList: empty_list,
    SetAudioSystemEffectState: set_effect_state,
};

unsafe extern "system" fn empty_list<T>(
    _this: *mut c_void,
    list: *mut *mut T,
    count: *mut u32,
    _event: HANDLE,
) -> HRESULT {
    if list.is_null() || count.is_null() {
        return E_POINTER;
    }
    // SAFETY: 非空且可写。
    unsafe {
        list.write(ptr::null_mut());
        count.write(0);
    }
    S_OK
}

unsafe extern "system" fn set_effect_state(
    _this: *mut c_void,
    _effect: GUID,
    _state: AUDIO_SYSTEMEFFECT_STATE,
) -> HRESULT {
    E_NOTIMPL
}

/// [`PROBE_IID`] 的方法表。
#[repr(C)]
struct ProbeVtbl {
    base__: IUnknown_Vtbl,
    tag: unsafe extern "system" fn(*mut c_void) -> u32,
}

static PROBE_VTBL: ProbeVtbl = ProbeVtbl {
    base__: delegating::<{ offset_of!(Sfx, probe) }>(),
    tag: probe_tag,
};

unsafe extern "system" fn probe_tag(_this: *mut c_void) -> u32 {
    PROBE_TAG
}

/// # Safety
/// `probe` 是经 [`PROBE_IID`] 查询得到的接口指针。
pub unsafe fn probe_tag_of(probe: *mut c_void) -> u32 {
    // SAFETY: 由调用方保证。
    unsafe { ((**probe.cast::<*const ProbeVtbl>()).tag)(probe) }
}
