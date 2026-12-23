//! 手写 COM 方法表以支持聚合、捕获 panic，并保留格式协商的 S_FALSE 与建议格式。
//! 首接口是非委托 IUnknown，公开接口的身份与引用归控制者；未聚合时由实例自己控制。
//! 扩展 IID 转给子 APO，因此引擎在 Initialize 前即可选用它支持的初始化结构。

use std::{
    alloc::{self, Layout},
    ffi::c_void,
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering, fence},
};

use wavesprig_core::apo;
use wavesprig_shm::{PAGE_SIZE, qpc_now};
use windows::{
    Win32::{
        Foundation::{
            CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOINTERFACE, E_OUTOFMEMORY,
            E_POINTER, E_UNEXPECTED, S_FALSE, S_OK,
        },
        Media::Audio::Apo::{
            APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY, APO_FLAG, APO_REG_PROPERTIES,
            APOERR_NOT_INITIALIZED, IAudioMediaType, IAudioProcessingObject,
            IAudioProcessingObject_Vtbl, IAudioProcessingObjectConfiguration,
            IAudioProcessingObjectConfiguration_Vtbl, IAudioProcessingObjectRT,
            IAudioProcessingObjectRT_Vtbl, IAudioSystemEffects, IAudioSystemEffects_Vtbl,
        },
        System::Com::{CoTaskMemAlloc, IClassFactory, IClassFactory_Vtbl},
    },
    core::{BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface},
};

use crate::{
    child::{self, Child},
    effect::Effect,
    etw::{self, Level},
    format,
    format::Connection,
    guard, init,
    lookup::Machine,
};

/// 存活的实例、类工厂与 `LockServer` 计数之和；为 0 时才允许卸载。
static MODULE_REFS: AtomicUsize = AtomicUsize::new(0);

pub(crate) const CLSID: GUID = GUID::from_u128(apo::APO_CLSID.as_u128());

#[repr(C)]
struct Port(*const c_void);

#[repr(C, align(4096))]
struct Object {
    unknown: Port,
    apo: Port,
    config: Port,
    rt: Port,
    effects: Port,
    /// 子 APO 的控制者：转给 `outer`，`absorbing` 时吸收 `AddRef`/`Release`。
    relay: Port,
    outer: *mut c_void,
    refs: AtomicU32,
    absorbing: AtomicBool,
    clsid: GUID,
    effect: Effect,
    child: Option<Child>,
}

const _: () = assert!(size_of::<Object>() == PAGE_SIZE && offset_of!(Object, unknown) == 0);

impl Drop for Object {
    fn drop(&mut self) {
        let Some(child) = self.child.take() else {
            return;
        };
        // 子 APO 析构时仍可增减控制者的引用；未聚合时控制者是本对象，留一个引用以免再次销毁。
        self.refs.store(1, Ordering::Relaxed);
        // 与创建时的吸收窗口配对；恢复转发后才自动释放 child.inner 和模块。
        self.absorbing.store(true, Ordering::Relaxed);
        drop((child.apo, child.config, child.rt));
        self.absorbing.store(false, Ordering::Relaxed);
    }
}

/// # Safety
/// `this` 是本模块交出的、位于 `Object` 内 `offset` 处的接口指针，且对象仍存活。
unsafe fn object<'a>(this: *mut c_void, offset: usize) -> &'a Object {
    // SAFETY: 由调用方保证。
    unsafe { &*this.byte_sub(offset).cast::<Object>() }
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
    guard::control(E_UNEXPECTED, || {
        if out.is_null() {
            return E_POINTER;
        }
        // SAFETY: `out` 非空且可写。
        unsafe { out.write(ptr::null_mut()) };
        if iid.is_null() {
            return E_POINTER;
        }
        // SAFETY: `this` 是对象首地址；`iid` 非空。
        let (object, id) = unsafe { (&*this.cast::<Object>(), *iid) };
        let port = match id {
            IUnknown::IID => {
                object.refs.fetch_add(1, Ordering::Relaxed);
                // SAFETY: out 已检查且可写。
                unsafe { out.write(this) };
                return S_OK;
            }
            IAudioProcessingObject::IID => APO,
            IAudioProcessingObjectConfiguration::IID => CONFIG,
            IAudioProcessingObjectRT::IID => RT,
            IAudioSystemEffects::IID => EFFECTS,
            _ => {
                let Some(child) = &object.child else {
                    return E_NOINTERFACE;
                };
                // SAFETY: 参数已检查；子 APO 在本对象存活期间有效。
                return unsafe { child.inner.query(iid, out) };
            }
        };
        // SAFETY: 控制者在本对象存活期间有效；接口指针由对象首地址偏移得到。
        unsafe {
            (vtable(object.outer).AddRef)(object.outer);
            out.write(this.byte_add(port));
        }
        S_OK
    })
}

unsafe extern "system" fn inner_add_ref(this: *mut c_void) -> u32 {
    guard::control(0, || {
        // SAFETY: `this` 是存活对象的首地址。
        let object = unsafe { &*this.cast::<Object>() };
        object.refs.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    })
}

unsafe extern "system" fn inner_release(this: *mut c_void) -> u32 {
    guard::control(0, || {
        let object = this.cast::<Object>();
        // SAFETY: this 持有实例引用。
        let remaining = unsafe { &(*object).refs }
            .fetch_sub(1, Ordering::Release)
            .wrapping_sub(1);
        if remaining == 0 {
            fence(Ordering::Acquire);
            // SAFETY: 最后一个引用：对象由 `create_instance` 以同一布局分配，此后无人再访问。
            // 先释放子 APO（`Object::drop`），再释放本对象的内存。
            unsafe {
                ptr::drop_in_place(object);
                alloc::dealloc(object.cast(), Layout::new::<Object>());
            }
            MODULE_REFS.fetch_sub(1, Ordering::Release);
        }
        remaining
    })
}

const fn delegating<const OFFSET: usize>() -> IUnknown_Vtbl {
    unsafe extern "system" fn query<const OFFSET: usize>(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        guard::control(E_UNEXPECTED, || {
            // SAFETY: `this` 是本对象的接口指针；控制者有效。
            unsafe {
                let outer = object(this, OFFSET).outer;
                (vtable(outer).QueryInterface)(outer, iid, out)
            }
        })
    }
    unsafe extern "system" fn add_ref<const OFFSET: usize>(this: *mut c_void) -> u32 {
        guard::control(0, || {
            // SAFETY: this 是本对象的接口，控制者有效。
            unsafe {
                let outer = object(this, OFFSET).outer;
                (vtable(outer).AddRef)(outer)
            }
        })
    }
    unsafe extern "system" fn release<const OFFSET: usize>(this: *mut c_void) -> u32 {
        guard::control(0, || {
            // SAFETY: 先取出有效的控制者，它可能在 Release 中销毁本对象。
            unsafe {
                let outer = object(this, OFFSET).outer;
                (vtable(outer).Release)(outer)
            }
        })
    }
    IUnknown_Vtbl {
        QueryInterface: query::<OFFSET>,
        AddRef: add_ref::<OFFSET>,
        Release: release::<OFFSET>,
    }
}

const RELAY: usize = offset_of!(Object, relay);

static RELAY_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: delegating::<RELAY>().QueryInterface,
    AddRef: relay_add_ref,
    Release: relay_release,
};

unsafe extern "system" fn relay_add_ref(this: *mut c_void) -> u32 {
    guard::control(0, || {
        // SAFETY: 子 APO 只在本对象存活期间持有中继。
        let object = unsafe { object(this, RELAY) };
        if object.absorbing.load(Ordering::Relaxed) {
            return 1;
        }
        // SAFETY: 控制者有效。
        unsafe { (vtable(object.outer).AddRef)(object.outer) }
    })
}

unsafe extern "system" fn relay_release(this: *mut c_void) -> u32 {
    guard::control(0, || {
        // SAFETY: 中继由存活的实例提供。
        let object = unsafe { object(this, RELAY) };
        if object.absorbing.load(Ordering::Relaxed) {
            return 1;
        }
        let outer = object.outer;
        // SAFETY: 控制者有效，Release 后本对象可能已销毁。
        unsafe { (vtable(outer).Release)(outer) }
    })
}

const APO: usize = offset_of!(Object, apo);

static APO_VTBL: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl {
    base__: delegating::<APO>(),
    Reset: reset,
    GetLatency: get_latency,
    GetRegistrationProperties: get_registration_properties,
    Initialize: initialize,
    IsInputFormatSupported: format_supported::<true>,
    IsOutputFormatSupported: format_supported::<false>,
    GetInputChannelCount: get_input_channel_count,
};

unsafe extern "system" fn reset(this: *mut c_void) -> HRESULT {
    guard::control(S_OK, || {
        // SAFETY: `this` 是本对象的 IAudioProcessingObject。
        let object = unsafe { object(this, APO) };
        object.effect.reset();
        // SAFETY: 子 APO 有效。
        object.child.as_ref().map_or(S_OK, |child| unsafe {
            (child.apo.vtable().Reset)(child.apo.as_raw())
        })
    })
}

unsafe extern "system" fn get_latency(this: *mut c_void, time: *mut i64) -> HRESULT {
    guard::control(E_UNEXPECTED, || {
        // SAFETY: `this` 是本对象的 IAudioProcessingObject。
        if let Some(child) = &unsafe { object(this, APO) }.child {
            // SAFETY: 参数原样转交。
            return unsafe { (child.apo.vtable().GetLatency)(child.apo.as_raw(), time) };
        }
        if time.is_null() {
            return E_POINTER;
        }
        // SAFETY: 非空且可写。
        unsafe { time.write(0) };
        S_OK
    })
}

unsafe extern "system" fn get_registration_properties(
    this: *mut c_void,
    out: *mut *mut APO_REG_PROPERTIES,
) -> HRESULT {
    guard::control(E_UNEXPECTED, || {
        // SAFETY: `this` 是本对象的 IAudioProcessingObject。
        let object = unsafe { object(this, APO) };
        if let Some(child) = &object.child {
            // SAFETY: 参数原样转交；成功时 `*out` 是子 APO 以 CoTaskMemAlloc 分配的结构。
            unsafe {
                let result =
                    (child.apo.vtable().GetRegistrationProperties)(child.apo.as_raw(), out);
                if result.is_ok()
                    && let Some(properties) = out.as_ref().and_then(|p| p.as_mut())
                {
                    properties.clsid = object.clsid;
                }
                return result;
            }
        }
        if out.is_null() {
            return E_POINTER;
        }
        // SAFETY: 调用方以 CoTaskMemFree 释放。
        let properties =
            unsafe { CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()) }.cast::<APO_REG_PROPERTIES>();
        if !properties.is_null() {
            let registration = registration(object.clsid);
            // SAFETY: 大小与对齐（CoTaskMemAlloc 按 16 字节对齐）满足结构要求。
            unsafe { properties.write(registration) };
        }
        // SAFETY: `out` 非空且可写。
        unsafe { out.write(properties) };
        if properties.is_null() {
            E_OUTOFMEMORY
        } else {
            S_OK
        }
    })
}

/// 与部署写入的 ComponentRegistration 保持一致。
fn registration(clsid: GUID) -> APO_REG_PROPERTIES {
    let mut properties = APO_REG_PROPERTIES {
        clsid,
        Flags: APO_FLAG(apo::APO_FLAGS.cast_signed()),
        u32MajorVersion: apo::APO_MAJOR_VERSION,
        u32MinorVersion: apo::APO_MINOR_VERSION,
        u32MinInputConnections: 1,
        u32MaxInputConnections: 1,
        u32MinOutputConnections: 1,
        u32MaxOutputConnections: 1,
        u32MaxInstances: u32::MAX,
        u32NumAPOInterfaces: 1,
        iidAPOInterfaceList: [IAudioProcessingObject::IID],
        ..Default::default()
    };
    copy_wide(&mut properties.szFriendlyName, apo::APO_FRIENDLY_NAME);
    copy_wide(&mut properties.szCopyrightInfo, apo::APO_COPYRIGHT);
    properties
}

/// 截断到缓冲容量并保留结尾的 NUL。
fn copy_wide(buffer: &mut [u16], text: &str) {
    let capacity = buffer.len().saturating_sub(1);
    for (slot, unit) in buffer.iter_mut().take(capacity).zip(text.encode_utf16()) {
        *slot = unit;
    }
}

unsafe extern "system" fn initialize(this: *mut c_void, size: u32, data: *const u8) -> HRESULT {
    guard::control(S_OK, || {
        // SAFETY: `this` 是本对象的 IAudioProcessingObject。
        let object = unsafe { object(this, APO) };
        let Some(child) = &object.child else {
            // SAFETY: 数据由引擎提供。
            return unsafe { object.effect.initialize(size, data, object.clsid) };
        };
        // SAFETY: 引擎在调用期间持有初始化数据和其中的接口。
        let (init, copy) = unsafe {
            (
                init::parse(size, data, object.clsid),
                init::retarget(size, data, child.clsid),
            )
        };
        let forwarded = copy.as_ref().map_or(data, |copy| copy.as_ptr().cast());
        // SAFETY: 副本与原数据同长；其中的接口指针在本次调用期间由引擎持有。
        let result =
            unsafe { (child.apo.vtable().Initialize)(child.apo.as_raw(), size, forwarded) };
        if result.is_ok() {
            object.effect.adopt(init);
        }
        result
    })
}

unsafe extern "system" fn format_supported<const INPUT: bool>(
    this: *mut c_void,
    opposite: *mut c_void,
    requested: *mut c_void,
    supported: *mut *mut c_void,
) -> HRESULT {
    guard::control(E_UNEXPECTED, || {
        // SAFETY: this 是本对象的 IAudioProcessingObject。
        if let Some(child) = &unsafe { object(this, APO) }.child {
            let table = child.apo.vtable();
            let call = if INPUT {
                table.IsInputFormatSupported
            } else {
                table.IsOutputFormatSupported
            };
            // SAFETY: 引擎提供的接口和输出指针原样转交。
            return unsafe { call(child.apo.as_raw(), opposite, requested, supported) };
        }
        if supported.is_null() {
            return E_POINTER;
        }
        // SAFETY: 非空且可写。
        unsafe { supported.write(ptr::null_mut()) };
        // SAFETY: 两个媒体类型为空或由引擎持有。
        let (opposite, requested) = unsafe {
            (
                IAudioMediaType::from_raw_borrowed(&opposite),
                IAudioMediaType::from_raw_borrowed(&requested),
            )
        };
        let (result, format) = format::negotiate(opposite, requested);
        if let Some(format) = format {
            // SAFETY: supported 非空且可写，交出接口引用。
            unsafe { supported.write(format.into_raw()) };
        }
        result
    })
}

unsafe extern "system" fn get_input_channel_count(this: *mut c_void, count: *mut u32) -> HRESULT {
    guard::control(E_UNEXPECTED, || {
        // SAFETY: `this` 是本对象的 IAudioProcessingObject。
        let object = unsafe { object(this, APO) };
        if let Some(child) = &object.child {
            // SAFETY: 参数原样转交。
            return unsafe { (child.apo.vtable().GetInputChannelCount)(child.apo.as_raw(), count) };
        }
        if count.is_null() {
            return E_POINTER;
        }
        let channels = object.effect.input_channels();
        // SAFETY: 非空且可写。
        unsafe { count.write(channels.unwrap_or(0)) };
        if channels.is_some() {
            S_OK
        } else {
            APOERR_NOT_INITIALIZED
        }
    })
}

const CONFIG: usize = offset_of!(Object, config);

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
    guard::control(S_OK, || {
        let first = |count: u32, list: *const *const APO_CONNECTION_DESCRIPTOR| {
            // SAFETY: 引擎提供 `count` 个描述指针。
            (count != 0 && !list.is_null()).then(|| unsafe { Connection::read(*list) })?
        };
        // SAFETY: `this` 是本对象的配置接口。
        let object = unsafe { object(this, CONFIG) };
        let instance = ptr::from_ref(object).cast();
        let Some(child) = &object.child else {
            // SAFETY: 对象独占整页且在解锁前存活。
            unsafe {
                object.effect.lock(
                    first(input_count, inputs),
                    first(output_count, outputs),
                    instance,
                    size_of::<Object>(),
                );
            }
            return S_OK;
        };
        // SAFETY: 参数原样转交。
        let result = unsafe {
            (child.config.vtable().LockForProcess)(
                child.config.as_raw(),
                input_count,
                inputs,
                output_count,
                outputs,
            )
        };
        // 子 APO 拒绝锁定时保留原会话。
        if result.is_ok() {
            // SAFETY: 实例独占整页且在解锁前存活。
            unsafe {
                object.effect.lock_hosted(
                    first(input_count, inputs),
                    instance,
                    size_of::<Object>(),
                );
            }
        }
        result
    })
}

unsafe extern "system" fn unlock_for_process(this: *mut c_void) -> HRESULT {
    guard::control(S_OK, || {
        // SAFETY: `this` 是本对象的配置接口。
        let object = unsafe { object(this, CONFIG) };
        let ours = object.effect.unlock();
        // SAFETY: 子 APO 有效。
        object.child.as_ref().map_or(ours, |child| unsafe {
            (child.config.vtable().UnlockForProcess)(child.config.as_raw())
        })
    })
}

const RT: usize = offset_of!(Object, rt);

static RT_VTBL: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl {
    base__: delegating::<RT>(),
    APOProcess: apo_process,
    CalcInputFrames: calc_frames::<true>,
    CalcOutputFrames: calc_frames::<false>,
};

unsafe extern "system" fn apo_process(
    this: *mut c_void,
    input_count: u32,
    inputs: *const *const APO_CONNECTION_PROPERTY,
    output_count: u32,
    outputs: *mut *mut APO_CONNECTION_PROPERTY,
) {
    let qpc = qpc_now();
    // SAFETY: `this` 是本对象的 RT 接口。
    let object = unsafe { object(this, RT) };
    let (input, output) =
        if input_count == 0 || output_count == 0 || inputs.is_null() || outputs.is_null() {
            (ptr::null(), ptr::null_mut())
        } else {
            // SAFETY: 引擎提供各一个以上的连接属性指针。
            unsafe { (*inputs, *outputs) }
        };
    match &object.child {
        // 先分流（子 APO 可能原地改写输入），分流侧的任何问题都不影响随后的调用。
        Some(child) => {
            // SAFETY: 连接属性由引擎提供。
            guard::realtime((), || unsafe { object.effect.tap(qpc, input) });
            // SAFETY: 参数原样转交。
            unsafe {
                child
                    .rt
                    .APOProcess(input_count, inputs, output_count, outputs);
            }
        }
        // SAFETY: 引擎提供连接属性和满足锁定容量的缓冲区。
        None => guard::realtime((), || unsafe { object.effect.process(qpc, input, output) }),
    }
}

unsafe extern "system" fn calc_frames<const INPUT: bool>(this: *mut c_void, frames: u32) -> u32 {
    guard::realtime(frames, || {
        // SAFETY: this 是本对象的 RT 接口，子 APO 在回调期间存活。
        let Some(child) = &unsafe { object(this, RT) }.child else {
            return frames;
        };
        // SAFETY: child 持有已查询的 RT 接口。
        unsafe {
            if INPUT {
                child.rt.CalcInputFrames(frames)
            } else {
                child.rt.CalcOutputFrames(frames)
            }
        }
    })
}

const EFFECTS: usize = offset_of!(Object, effects);

static EFFECTS_VTBL: IAudioSystemEffects_Vtbl = IAudioSystemEffects_Vtbl {
    base__: delegating::<EFFECTS>(),
};

enum Class {
    Base,
    Proxy {
        clsid: GUID,
        hosted: GUID,
        machine: Machine,
    },
}

#[repr(C)]
struct Factory {
    vtbl: &'static IClassFactory_Vtbl,
    refs: AtomicU32,
    class: Class,
}

static FACTORY_VTBL: IClassFactory_Vtbl = IClassFactory_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: factory_query,
        AddRef: factory_add_ref,
        Release: factory_release,
    },
    CreateInstance: create_instance,
    LockServer: lock_server,
};

/// # Safety
/// `this` 是本模块交出的、存活的工厂。
unsafe fn factory<'a>(this: *mut c_void) -> &'a Factory {
    // SAFETY: 由调用方保证。
    unsafe { &*this.cast::<Factory>() }
}

unsafe extern "system" fn factory_query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    guard::control(E_UNEXPECTED, || {
        if out.is_null() {
            return E_POINTER;
        }
        // SAFETY: 非空且可写。
        unsafe { out.write(ptr::null_mut()) };
        // SAFETY: 非空时可读。
        match unsafe { iid.as_ref() } {
            None => E_POINTER,
            Some(&(IUnknown::IID | IClassFactory::IID)) => {
                // SAFETY: `this` 是存活的工厂。
                unsafe {
                    factory_add_ref(this);
                    out.write(this);
                }
                S_OK
            }
            Some(_) => E_NOINTERFACE,
        }
    })
}

unsafe extern "system" fn factory_add_ref(this: *mut c_void) -> u32 {
    guard::control(0, || {
        // SAFETY: `this` 是存活的工厂。
        unsafe { factory(this) }
            .refs
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    })
}

unsafe extern "system" fn factory_release(this: *mut c_void) -> u32 {
    guard::control(0, || {
        // SAFETY: this 持有工厂引用。
        let remaining = unsafe { factory(this) }
            .refs
            .fetch_sub(1, Ordering::Release)
            .wrapping_sub(1);
        if remaining == 0 {
            fence(Ordering::Acquire);
            // SAFETY: 最后一个引用；工厂由 `class_object` 以 Box 分配。
            drop(unsafe { Box::from_raw(this.cast::<Factory>()) });
            MODULE_REFS.fetch_sub(1, Ordering::Release);
        }
        remaining
    })
}

unsafe extern "system" fn lock_server(_this: *mut c_void, lock: BOOL) -> HRESULT {
    guard::control(E_UNEXPECTED, || {
        if lock.as_bool() {
            MODULE_REFS.fetch_add(1, Ordering::Relaxed);
        } else {
            MODULE_REFS.fetch_sub(1, Ordering::Release);
        }
        S_OK
    })
}

unsafe extern "system" fn create_instance(
    this: *mut c_void,
    outer: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    guard::control(E_UNEXPECTED, || {
        if out.is_null() {
            return E_POINTER;
        }
        // SAFETY: 非空且可写。
        unsafe { out.write(ptr::null_mut()) };
        // SAFETY: 非空时可读。
        let Some(&iid) = (unsafe { iid.as_ref() }) else {
            return E_POINTER;
        };
        // 聚合时只能请求非委托的 IUnknown。
        if !outer.is_null() && iid != IUnknown::IID {
            return CLASS_E_NOAGGREGATION;
        }
        // SAFETY: `this` 是存活的工厂。
        let class = &unsafe { factory(this) }.class;
        let layout = Layout::new::<Object>();
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "alloc 按 Object 的布局分配，保证页对齐"
        )]
        // SAFETY: 布局大小非零。
        let object = unsafe { alloc::alloc(layout) }.cast::<Object>();
        if object.is_null() {
            return E_OUTOFMEMORY;
        }
        let inner = object.cast::<c_void>();
        // SAFETY: 新分配、大小与对齐正确。
        unsafe {
            object.write(Object {
                unknown: Port(ptr::from_ref(&INNER_VTBL).cast()),
                apo: Port(ptr::from_ref(&APO_VTBL).cast()),
                config: Port(ptr::from_ref(&CONFIG_VTBL).cast()),
                rt: Port(ptr::from_ref(&RT_VTBL).cast()),
                effects: Port(ptr::from_ref(&EFFECTS_VTBL).cast()),
                relay: Port(ptr::from_ref(&RELAY_VTBL).cast()),
                outer: if outer.is_null() { inner } else { outer },
                refs: AtomicU32::new(1),
                absorbing: AtomicBool::new(true),
                clsid: match class {
                    Class::Base => CLSID,
                    Class::Proxy { clsid, .. } => *clsid,
                },
                effect: Effect::new(),
                child: None,
            });
        }
        MODULE_REFS.fetch_add(1, Ordering::Relaxed);
        if let Class::Proxy {
            clsid,
            hosted,
            machine,
        } = class
        {
            // SAFETY: 对象尚未交出，只有本线程访问；中继的吸收窗口开着。
            unsafe { host(object, *clsid, *hosted, machine) };
        }
        // SAFETY: 对象尚未发布；创建已完成，中继可以转发。
        unsafe { &*object }
            .absorbing
            .store(false, Ordering::Release);
        if !outer.is_null() {
            // 初始引用即交给外层的非委托 IUnknown。
            // SAFETY: `out` 可写。
            unsafe { out.write(inner) };
            return S_OK;
        }
        // SAFETY: `inner` 是刚创建的对象；查询后释放初始引用，失败时对象随之销毁。
        unsafe {
            let result = inner_query(inner, &raw const iid, out);
            inner_release(inner);
            result
        }
    })
}

/// # Safety
/// `object` 刚创建、尚未交出，中继处于吸收窗口。
unsafe fn host(object: *mut Object, clsid: GUID, hosted: GUID, machine: &Machine) {
    // SAFETY: 中继是本对象内的有效 IUnknown；子 APO 存活期间对象不会释放。
    let created = unsafe {
        let relay = object.byte_add(RELAY).cast::<c_void>();
        #[expect(
            clippy::expect_used,
            reason = "relay 是存活 Object 内的接口地址，必定非空"
        )]
        let controller = IUnknown::from_raw_borrowed(&relay).expect("relay is non-null");
        Child::create(machine, hosted, controller)
    };
    // SAFETY: 由调用方保证；创建期间子 APO 只经中继读取对象，此时已返回。
    let object = unsafe { &mut *object };
    match created {
        Ok(child) => {
            etw::write(
                Level::Info,
                "Hosted",
                None,
                S_OK,
                &format!("proxy {clsid:?} hosts {hosted:?} from {}", child.origin),
            );
            object.child = Some(child);
        }
        Err(unavailable) => {
            etw::write(
                Level::Error,
                "HostedEffectUnavailable",
                None,
                unavailable.hresult,
                &format!(
                    "{hosted:?} hosted by proxy {clsid:?} is unavailable; passthrough only: {}",
                    unavailable.detail
                ),
            );
            object.effect.hosting_unavailable(unavailable.hresult);
        }
    }
}

/// 本 DLL 的类对象：基础 CLSID，以及注册表中带 [`apo::HOSTS_VALUE`] 的代理 CLSID。
/// # Safety
/// COM 约定：指针参数为空或有效。
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: 由调用方保证。
    guard::control(E_UNEXPECTED, || unsafe {
        class_object(&Machine::SYSTEM, clsid, iid, out)
    })
}

/// [`DllGetClassObject`] 的实现，注册表根可注入。
/// # Safety
/// 同 [`DllGetClassObject`]。
pub(crate) unsafe fn class_object(
    machine: &Machine,
    clsid: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: 非空且可写。
    unsafe { out.write(ptr::null_mut()) };
    // SAFETY: 非空时可读。
    let Some(&clsid) = (unsafe { clsid.as_ref() }) else {
        return E_POINTER;
    };
    let class = if clsid == CLSID {
        Class::Base
    } else {
        match machine.hosted(clsid) {
            Ok(hosted) => Class::Proxy {
                clsid,
                hosted,
                machine: machine.clone(),
            },
            Err(reason) => {
                etw::write(
                    Level::Warning,
                    "ClassNotAvailable",
                    None,
                    CLASS_E_CLASSNOTAVAILABLE,
                    &format!("{clsid:?} is neither the base CLSID nor a valid proxy: {reason}"),
                );
                return CLASS_E_CLASSNOTAVAILABLE;
            }
        }
    };
    guard::install_hook();
    MODULE_REFS.fetch_add(1, Ordering::Relaxed);
    let factory = Box::into_raw(Box::new(Factory {
        vtbl: &FACTORY_VTBL,
        refs: AtomicU32::new(1),
        class,
    }))
    .cast::<c_void>();
    // SAFETY: 刚创建的工厂；查询后释放初始引用，失败时工厂随之销毁。
    unsafe {
        let result = factory_query(factory, iid, out);
        factory_release(factory);
        result
    }
}

/// 没有存活的实例、工厂引用或 `LockServer`，且手动加载的子 APO 模块都已卸载时允许卸载，
/// 并先注销 ETW 提供者。
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    guard::control(S_FALSE, || {
        if MODULE_REFS.load(Ordering::Acquire) == 0 && child::unload_unused_modules() {
            etw::unregister();
            S_OK
        } else {
            S_FALSE
        }
    })
}
