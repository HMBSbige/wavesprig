//! 通过进程内类工厂托管测试 SFX，与直接调用它的结果对照。

use std::{
    env,
    ffi::c_void,
    mem::{ManuallyDrop, offset_of},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use wavesprig_core::{EndpointId, apo};
use wavesprig_shm::open_reader;
use wavesprig_simhost::{
    apo::{Apo, Buffer, InitKind, InitParams, MODE_DEFAULT, MODE_RAW, connection},
    com::{DeviceCollection, EndpointProperties, Outer},
    format::SampleFormat,
    hosting::TestMachine,
    library::find_built_dll,
    sfx::{
        Behavior, Call, FLAGS, Failures, FakeSfx, Instance, PROBE_IID, PROBE_TAG, Registration,
        probe_tag_of, transform,
    },
    signal::{fill_markers, marker_bits},
};
use wavesprig_transport::{FailureCode, STREAM_SLOTS};
use windows::{
    Win32::{
        Foundation::{
            CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_NOINTERFACE,
            REGDB_E_CLASSNOTREG, S_FALSE, S_OK,
        },
        Media::Audio::Apo::{
            APO_BUFFER_FLAGS, APO_CONNECTION_BUFFER_TYPE_EXTERNAL, APO_CONNECTION_DESCRIPTOR,
            APO_CONNECTION_PROPERTY_V2, APO_REG_PROPERTIES, APOERR_ALREADY_INITIALIZED,
            APOERR_ALREADY_UNLOCKED, APOERR_FORMAT_NOT_SUPPORTED, APOERR_NOT_INITIALIZED,
            APOInitBaseStruct, APOInitSystemEffects2, BUFFER_INVALID, BUFFER_SILENT, BUFFER_VALID,
            IAudioProcessingObject, IAudioSystemEffects, IAudioSystemEffects2,
            IAudioSystemEffects3,
        },
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, IClassFactory},
    },
    core::{GUID, HRESULT, IUnknown, Interface},
};

use super::{
    FRAMES, HEAP_CALLS, Rig, check_markers, endpoint, f32x, initialize_bytes, read_all, streams,
};
use crate::{
    child::{self, Child, Origin},
    com::class_object,
    fault::{Fault, inject},
    lookup::Machine,
};

/// 本线程加入 MTA（与 audiodg 相同），`CoCreateInstance` 与类对象注册都需要。
fn com() {
    // SAFETY: 重复初始化返回 S_FALSE；线程结束前不反初始化。
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .unwrap();
}

struct Hosted {
    machine: TestMachine,
    fake: Arc<FakeSfx>,
    _registration: Option<Registration>,
    proxy: GUID,
}

impl Hosted {
    fn new(behavior: Behavior) -> Self {
        Self::with(behavior, true)
    }

    fn unregistered() -> Self {
        Self::with(Behavior::default(), false)
    }

    fn with(behavior: Behavior, register: bool) -> Self {
        com();
        let fake = FakeSfx::new(GUID::new().unwrap(), behavior);
        let machine = TestMachine::new().unwrap();
        let proxy = machine.register_proxy(fake.clsid).unwrap();
        Self {
            _registration: register.then(|| fake.register().unwrap()),
            machine,
            fake,
            proxy,
        }
    }

    fn machine(&self) -> Machine {
        Machine::under(self.machine.path())
    }

    fn factory(&self) -> IClassFactory {
        factory_of(&self.machine(), self.proxy).unwrap()
    }

    fn child(&self) -> Arc<Instance> {
        let child = self.fake.instances().pop().expect("没有替身实例");
        assert_ne!(child.controller, 0, "托管的实例总是被聚合");
        child
    }
}

fn factory_of(machine: &Machine, clsid: GUID) -> Result<IClassFactory, HRESULT> {
    let mut out = ptr::null_mut();
    // SAFETY: 参数有效；成功时得到一个引用。
    let result =
        unsafe { class_object(machine, &raw const clsid, &IClassFactory::IID, &raw mut out) };
    if result.is_err() {
        assert!(out.is_null());
        return Err(result);
    }
    // SAFETY: class_object 成功返回工厂引用。
    Ok(unsafe { IClassFactory::from_raw(out) })
}

/// 同一输入交给经代理托管的替身与直接使用的替身，两者都锁定在 `input` → `output` 格式。
struct Pair {
    hosted: Apo,
    child: Arc<Instance>,
    direct: Apo,
    endpoint: EndpointId,
    input: SampleFormat,
    output: SampleFormat,
    buffers: [(Buffer, Option<Buffer>); 2],
    position: u64,
}

impl Pair {
    fn new(fixture: &Hosted, input: SampleFormat, output: SampleFormat, in_place: bool) -> Self {
        Self::with_endpoint(fixture, input, output, in_place, endpoint())
    }

    fn with_endpoint(
        fixture: &Hosted,
        input: SampleFormat,
        output: SampleFormat,
        in_place: bool,
        endpoint: EndpointId,
    ) -> Self {
        let open = |factory: &IClassFactory, clsid| {
            let apo = Apo::aggregated(factory).unwrap();
            let init = InitParams::new(apo.init_kind(), clsid, Some(endpoint));
            assert_eq!(apo.initialize_with(&init), S_OK);
            apo.negotiate(&input, &output).unwrap();
            let result = apo.lock(&input.media_type(), &output.media_type(), FRAMES);
            assert_eq!(result, S_OK);
            apo
        };
        let buffers = || {
            (
                Buffer::new(FRAMES as usize * input.frame_bytes()),
                (!in_place).then(|| Buffer::new(FRAMES as usize * output.frame_bytes())),
            )
        };
        let hosted = open(&fixture.factory(), fixture.proxy);
        Self {
            hosted,
            child: fixture.child(),
            direct: open(&fixture.fake.factory(), fixture.fake.clsid),
            endpoint,
            input,
            output,
            buffers: [buffers(), buffers()],
            position: 0,
        }
    }

    fn process(
        &mut self,
        frames: u32,
        flags: APO_BUFFER_FLAGS,
        qpc: Option<u64>,
    ) -> APO_CONNECTION_PROPERTY_V2 {
        let [hosted, direct] = &mut self.buffers;
        fill_markers(hosted.0.bytes_mut(), self.input, 0, self.position);
        direct.0.bytes_mut().copy_from_slice(hosted.0.bytes());
        let outputs = [(&self.hosted, hosted), (&self.direct, direct)]
            .map(|(apo, buffer)| run(apo, buffer, frames, flags, qpc));
        let [ours, theirs] = &outputs;
        assert_eq!(
            (
                ours.property.u32ValidFrameCount,
                ours.property.u32BufferFlags,
                ours.u64QPCTime
            ),
            (
                theirs.property.u32ValidFrameCount,
                theirs.property.u32BufferFlags,
                theirs.u64QPCTime
            )
        );
        let shown = ours.property.u32ValidFrameCount as usize * self.output.frame_bytes();
        let [hosted, direct] = &self.buffers;
        assert_eq!(
            &output_of(hosted)[..shown],
            &output_of(direct)[..shown],
            "托管输出与直接使用原 SFX 不同"
        );
        for (input, output) in &self.buffers {
            assert!(input.intact() && output.as_ref().is_none_or(Buffer::intact));
        }
        self.position += u64::from(frames);
        outputs[0]
    }

    fn reader(&self) -> wavesprig_transport::HubReader {
        open_reader(self.endpoint).unwrap().expect("共享段应已创建")
    }
}

fn run(
    apo: &Apo,
    (input, output): &mut (Buffer, Option<Buffer>),
    frames: u32,
    flags: APO_BUFFER_FLAGS,
    qpc: Option<u64>,
) -> APO_CONNECTION_PROPERTY_V2 {
    let from = input.as_mut_ptr();
    let to = output.as_mut().map_or(from, Buffer::as_mut_ptr);
    let input = connection(from, frames, flags, qpc);
    let mut output = connection(to, 0, BUFFER_INVALID, qpc.map(|_| 0));
    // SAFETY: 缓冲按锁定时的最大帧数分配。
    unsafe { apo.process(&input, &mut output) };
    output
}

fn output_of((input, output): &(Buffer, Option<Buffer>)) -> &[u8] {
    output.as_ref().unwrap_or(input).bytes()
}

fn upmix() -> (SampleFormat, SampleFormat) {
    (
        SampleFormat::float(2, 48_000, 0x3),
        SampleFormat::float(8, 48_000, 0x63f),
    )
}

fn query(unknown: &IUnknown, iid: GUID) -> Result<IUnknown, HRESULT> {
    let mut out = ptr::null_mut();
    // SAFETY: 参数有效；成功时得到一个引用。
    let result = unsafe { unknown.query(&raw const iid, &raw mut out) };
    if result.is_ok() {
        // SAFETY: 查询成功，接管接口引用。
        Ok(unsafe { IUnknown::from_raw(out) })
    } else {
        assert!(out.is_null());
        Err(result)
    }
}

#[test]
fn class_object_requires_valid_hosts() {
    let fixture = Hosted::new(Behavior::default());
    let machine = fixture.machine();
    assert!(factory_of(&machine, fixture.proxy).is_ok());
    assert!(factory_of(&machine, crate::com::CLSID).is_ok());
    let other = fixture
        .machine
        .register_proxy(GUID::new().unwrap())
        .unwrap();
    let other = format!("{{{other:?}}}");
    for (value, why) in [
        ("", "空值"),
        ("{not-a-guid}", "不是 GUID"),
        ("{cc6e6db1-09d1-4c3f-a9bf-dd5f3889bcd0}", "基础 CLSID"),
        (other.as_str(), "另一个代理"),
    ] {
        let proxy = GUID::new().unwrap();
        fixture.machine.set_hosts(proxy, value).unwrap();
        assert_eq!(
            factory_of(&machine, proxy).unwrap_err(),
            CLASS_E_CLASSNOTAVAILABLE,
            "{why}"
        );
    }
    let looped = GUID::new().unwrap();
    fixture
        .machine
        .set_hosts(looped, &format!("{looped:?}"))
        .unwrap();
    assert_eq!(
        factory_of(&machine, looped).unwrap_err(),
        CLASS_E_CLASSNOTAVAILABLE
    );
    assert_eq!(
        factory_of(&machine, GUID::new().unwrap()).unwrap_err(),
        CLASS_E_CLASSNOTAVAILABLE
    );
}

#[test]
fn hosted_identity_follows_com_rules() {
    let fixture = Hosted::new(Behavior {
        effects_version: 3,
        ..Behavior::default()
    });
    let apo = Apo::aggregated(&fixture.factory()).unwrap();
    let outer = apo.outer().unwrap();
    let child = fixture.child();
    // 子 APO 以中继为控制者，只有我们持有它的非委托 IUnknown。
    assert!(child.controller != 0 && child.controller != outer.unknown().as_raw() as usize);
    assert_eq!(child.refs(), 1);
    // Outer 自身、identity、三个公开接口；子 APO 的缓存接口不计入外层。
    assert_eq!(outer.refs(), 5);
    let ours = query(&apo.identity, IAudioProcessingObject::IID).unwrap();
    assert_eq!(ours.as_raw(), apo.apo.as_raw());
    // 其余接口来自子 APO，引用归外层。
    let forwarded: Vec<_> = [
        IAudioSystemEffects2::IID,
        IAudioSystemEffects3::IID,
        PROBE_IID,
    ]
    .into_iter()
    .map(|iid| (iid, query(&apo.identity, iid).unwrap()))
    .collect();
    assert_eq!(outer.refs(), 6 + 3);
    assert_eq!(child.refs(), 1);
    let probe = &forwarded[2].1;
    // SAFETY: 经 PROBE_IID 查询得到。
    assert_eq!(unsafe { probe_tag_of(probe.as_raw()) }, PROBE_TAG);
    for (iid, interface) in &forwarded {
        // 自反、对称、传递；IUnknown 唯一。
        assert_eq!(query(interface, *iid).unwrap().as_raw(), interface.as_raw());
        assert_eq!(
            query(interface, IUnknown::IID).unwrap().as_raw(),
            outer.unknown().as_raw()
        );
        assert_eq!(
            query(interface, IAudioProcessingObject::IID)
                .unwrap()
                .as_raw(),
            apo.apo.as_raw()
        );
        assert_eq!(
            query(&apo.rt.cast().unwrap(), *iid).unwrap().as_raw(),
            interface.as_raw()
        );
    }
    let unknown = GUID::new().unwrap();
    assert_eq!(query(&apo.identity, unknown).unwrap_err(), E_NOINTERFACE);
    assert_eq!(query(probe, unknown).unwrap_err(), E_NOINTERFACE);
    drop(forwarded);
    assert_eq!(outer.refs(), 6);
    drop(ours);
    assert_eq!(outer.refs(), 5);
    assert_eq!(apo.init_kind(), InitKind::Effects3);
    assert!(!child.destroyed());
}

#[test]
fn extension_support_is_exactly_the_childs() {
    for (version, kind) in [
        (1, InitKind::Effects),
        (2, InitKind::Effects2),
        (3, InitKind::Effects3),
    ] {
        let fixture = Hosted::new(Behavior {
            effects_version: version,
            ..Behavior::default()
        });
        let apo = Apo::aggregated(&fixture.factory()).unwrap();
        assert_eq!(apo.init_kind(), kind, "版本 {version}");
        assert!(query(&apo.identity, IAudioSystemEffects::IID).is_ok());
    }
}

#[test]
fn releasing_the_last_forwarded_interface_destroys_the_aggregate() {
    let fixture = Hosted::new(Behavior::default());
    let destroyed = Arc::new(AtomicBool::new(false));
    let flag = destroyed.clone();
    fixture
        .fake
        .on_destroy(move |_| flag.store(true, Ordering::Release));
    let apo = Apo::aggregated(&fixture.factory()).unwrap();
    let initialized = apo.initialize_with(&InitParams::new(
        InitKind::Effects,
        fixture.proxy,
        Some(endpoint()),
    ));
    assert_eq!(initialized, S_OK);
    let (input, output) = upmix();
    assert_eq!(
        apo.lock(&input.media_type(), &output.media_type(), FRAMES),
        S_OK
    );
    let child = fixture.child();
    let probe = query(&apo.identity, PROBE_IID).unwrap();
    // 引擎只剩子 APO 的一个接口：它的 Release 经中继到外层，外层销毁本对象，本对象再释放子 APO。
    drop(apo);
    assert!(!child.destroyed());
    drop(probe);
    assert!(destroyed.load(Ordering::Acquire) && child.destroyed());
    assert_eq!(child.refs(), 0);
}

#[test]
fn direct_creation_hosts_with_own_identity() {
    let fixture = Hosted::new(Behavior {
        effects_version: 2,
        ..Behavior::default()
    });
    let apo = Apo::direct(&fixture.factory()).unwrap();
    let child = fixture.child();
    // 未聚合时控制者是本对象的非委托 IUnknown，转发的接口也回到它。
    let forwarded = query(&apo.identity, IAudioSystemEffects2::IID).unwrap();
    assert_eq!(
        query(&forwarded, IUnknown::IID).unwrap().as_raw(),
        apo.identity.as_raw()
    );
    drop(forwarded);
    // 子 APO 析构时仍可成对增减控制者的引用，不能因此再次销毁本对象。
    fixture.fake.on_destroy(|child| {
        let controller = ptr::with_exposed_provenance_mut(child.controller);
        // SAFETY: 控制者在子 APO 析构期间有效。
        drop(unsafe { IUnknown::from_raw_borrowed(&controller) }.cloned());
    });
    drop(apo);
    assert!(child.destroyed());
}

#[test]
fn initialize_forwards_each_structure_with_childs_clsid() {
    for (version, discovery, mode, tapped) in [
        (1, false, MODE_DEFAULT, true),
        (2, false, MODE_DEFAULT, true),
        (2, true, MODE_DEFAULT, false),
        (2, false, MODE_RAW, false),
        (3, false, MODE_DEFAULT, true),
        (3, true, MODE_DEFAULT, false),
        (3, false, MODE_RAW, false),
    ] {
        let fixture = Hosted::new(Behavior {
            effects_version: version,
            ..Behavior::default()
        });
        let apo = Apo::aggregated(&fixture.factory()).unwrap();
        let child = fixture.child();
        let endpoint = endpoint();
        let params = InitParams {
            discovery_only: discovery,
            mode,
            ..InitParams::new(apo.init_kind(), fixture.proxy, Some(endpoint))
        };
        let size = params.kind.size() as u32;
        assert_eq!(apo.initialize_with(&params), S_OK);
        let Some(Call::Initialize { size: got, bytes }) = child.take_calls().pop() else {
            panic!("子 APO 没有收到 Initialize");
        };
        assert_eq!(got, size);
        assert_eq!(&bytes[..4], &size.to_le_bytes());
        // SAFETY: 长度至少是基础结构。
        let base = unsafe { bytes.as_ptr().cast::<APOInitBaseStruct>().read_unaligned() };
        assert_eq!(base.clsid, fixture.fake.clsid);
        let (input, output) = upmix();
        assert_eq!(
            apo.lock(&input.media_type(), &output.media_type(), FRAMES),
            S_OK
        );
        let found = open_reader(endpoint)
            .unwrap()
            .map_or(0, |r| streams(&r).len());
        assert_eq!(
            found,
            usize::from(tapped),
            "版本 {version} 仅发现 {discovery} 模式 {mode:?}"
        );
    }
}

#[test]
fn initialize_bytes_are_copied_except_clsid() {
    let fixture = Hosted::new(Behavior {
        effects_version: 2,
        ..Behavior::default()
    });
    let apo = Apo::aggregated(&fixture.factory()).unwrap();
    let child = fixture.child();
    let store = EndpointProperties::store(Some(endpoint()));
    let devices = DeviceCollection::create(Some(endpoint()));
    // 填充字节和其余字段也须原样转发。
    let mut bytes = [0x5au8; size_of::<APOInitSystemEffects2>()];
    let base = APOInitBaseStruct {
        cbSize: bytes.len() as u32,
        clsid: fixture.proxy,
    };
    // SAFETY: 按字段写入保留已初始化的填充字节；属性存储和设备集合在两次调用期间均存活。
    unsafe {
        let data = bytes.as_mut_ptr();
        data.cast::<APOInitBaseStruct>().write_unaligned(base);
        for (offset, value) in [
            (
                offset_of!(APOInitSystemEffects2, pAPOEndpointProperties),
                store.as_raw(),
            ),
            (
                offset_of!(APOInitSystemEffects2, pAPOSystemEffectsProperties),
                store.as_raw(),
            ),
            (
                offset_of!(APOInitSystemEffects2, pDeviceCollection),
                devices.as_raw(),
            ),
            (
                offset_of!(APOInitSystemEffects2, pReserved),
                ptr::without_provenance_mut(0x1234),
            ),
        ] {
            data.add(offset)
                .cast::<*mut c_void>()
                .write_unaligned(value);
        }
        assert_eq!(initialize_bytes(&apo, &bytes), S_OK);
        let mut expected = bytes;
        expected
            .as_mut_ptr()
            .add(offset_of!(APOInitBaseStruct, clsid))
            .cast::<GUID>()
            .write_unaligned(fixture.fake.clsid);
        assert_eq!(
            child.take_calls(),
            [Call::Initialize {
                size: base.cbSize,
                bytes: expected.to_vec()
            }]
        );
        assert_eq!(initialize_bytes(&apo, &bytes), APOERR_ALREADY_INITIALIZED);
    }
}

#[test]
fn methods_forward_arguments_and_failures_verbatim() {
    const LATENCY: HRESULT = HRESULT(0x8000_0123_u32 as i32);
    const REGISTRATION: HRESULT = HRESULT(0x8000_0124_u32 as i32);
    const COUNT: HRESULT = HRESULT(0x8000_0125_u32 as i32);
    const RESET: HRESULT = HRESULT(0x8000_0126_u32 as i32);
    let fixture = Hosted::new(Behavior {
        calc_delta: 5,
        fail: Failures {
            is_input: Some(APOERR_FORMAT_NOT_SUPPORTED),
            is_output: Some(E_INVALIDARG),
            lock: Some(E_FAIL),
            unlock: Some(APOERR_ALREADY_UNLOCKED),
            reset: Some(RESET),
            latency: Some(LATENCY),
            channel_count: Some(COUNT),
            registration: Some(REGISTRATION),
        },
        ..Behavior::default()
    });
    let apo = Apo::aggregated(&fixture.factory()).unwrap();
    let child = fixture.child();
    let endpoint = endpoint();
    assert_eq!(
        apo.initialize_with(&InitParams::new(
            InitKind::Effects,
            fixture.proxy,
            Some(endpoint)
        )),
        S_OK
    );
    child.take_calls();
    let (input, output) = upmix();
    let (input, output) = (input.media_type(), output.media_type());
    let vtable = apo.apo.vtable();
    let raw = apo.apo.as_raw();
    let mut supported = ptr::null_mut();
    let mut latency = 0i64;
    let mut count = 0u32;
    let mut properties: *mut APO_REG_PROPERTIES = ptr::null_mut();
    let descriptor =
        |format: &windows::Win32::Media::Audio::Apo::IAudioMediaType| APO_CONNECTION_DESCRIPTOR {
            Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
            pBuffer: 0,
            u32MaxFrameCount: FRAMES,
            pFormat: ManuallyDrop::new(Some(format.clone())),
            u32Signature: 0,
        };
    let descriptors = [descriptor(&input), descriptor(&output)];
    let inputs = [ptr::from_ref(&descriptors[0])];
    let outputs = [ptr::from_ref(&descriptors[1])];
    // SAFETY: 参数都指向本函数内的有效对象。
    let results = unsafe {
        [
            (vtable.IsInputFormatSupported)(
                raw,
                output.as_raw(),
                input.as_raw(),
                &raw mut supported,
            ),
            (vtable.IsOutputFormatSupported)(
                raw,
                input.as_raw(),
                output.as_raw(),
                &raw mut supported,
            ),
            (vtable.GetLatency)(raw, &raw mut latency),
            (vtable.GetRegistrationProperties)(raw, &raw mut properties),
            (vtable.GetInputChannelCount)(raw, &raw mut count),
            (vtable.Reset)(raw),
            (apo.config.vtable().LockForProcess)(
                apo.config.as_raw(),
                1,
                inputs.as_ptr(),
                1,
                outputs.as_ptr(),
            ),
            (apo.config.vtable().UnlockForProcess)(apo.config.as_raw()),
        ]
    };
    assert_eq!(
        results,
        [
            APOERR_FORMAT_NOT_SUPPORTED,
            E_INVALIDARG,
            LATENCY,
            REGISTRATION,
            COUNT,
            RESET,
            E_FAIL,
            APOERR_ALREADY_UNLOCKED,
        ]
    );
    let address = |p: *const c_void| p as usize;
    assert_eq!(
        child.take_calls(),
        [
            Call::IsInputFormatSupported {
                opposite: address(output.as_raw()),
                requested: address(input.as_raw()),
                supported: address(ptr::from_mut(&mut supported).cast()),
            },
            Call::IsOutputFormatSupported {
                opposite: address(input.as_raw()),
                requested: address(output.as_raw()),
                supported: address(ptr::from_mut(&mut supported).cast()),
            },
            Call::GetLatency {
                time: address(ptr::from_mut(&mut latency).cast()),
            },
            Call::GetRegistrationProperties {
                out: address(ptr::from_mut(&mut properties).cast()),
            },
            Call::GetInputChannelCount {
                count: address(ptr::from_mut(&mut count).cast()),
            },
            Call::Reset,
            Call::LockForProcess {
                inputs: (1, address(inputs.as_ptr().cast())),
                outputs: (1, address(outputs.as_ptr().cast())),
            },
            Call::UnlockForProcess,
        ]
    );
    assert!(
        open_reader(endpoint)
            .unwrap()
            .is_none_or(|r| streams(&r).is_empty())
    );
    // SAFETY: 只读。
    unsafe {
        assert_eq!(apo.rt.CalcInputFrames(480), 485);
        assert_eq!(apo.rt.CalcOutputFrames(480), 490);
    }
    for d in descriptors {
        drop(ManuallyDrop::into_inner(d.pFormat));
    }
}

#[test]
fn successful_results_reach_the_engine() {
    let fixture = Hosted::new(Behavior {
        latency: 12_345,
        ..Behavior::default()
    });
    let apo = Apo::aggregated(&fixture.factory()).unwrap();
    let (input, output) = upmix();
    // SAFETY: 只读；返回的内存以 CoTaskMemFree 释放。
    unsafe {
        assert_eq!(apo.apo.GetLatency().unwrap(), 12_345);
        let properties = apo.apo.GetRegistrationProperties().unwrap();
        assert_eq!((*properties).clsid, fixture.proxy);
        assert_eq!((*properties).Flags.0 as u32, FLAGS);
        CoTaskMemFree(Some(properties.cast()));
        assert_eq!(
            apo.apo.GetInputChannelCount().unwrap_err().code(),
            APOERR_NOT_INITIALIZED
        );
    }
    let (result, suggested) =
        apo.is_input_format_supported(Some(&output.media_type()), Some(&input.media_type()));
    assert_eq!((result, suggested.is_some()), (S_OK, true));
    assert_eq!(
        apo.initialize_with(&InitParams::new(
            InitKind::Effects,
            fixture.proxy,
            Some(endpoint())
        )),
        S_OK
    );
    assert_eq!(
        apo.lock(&input.media_type(), &output.media_type(), FRAMES),
        S_OK
    );
    // SAFETY: 只读。
    assert_eq!(unsafe { apo.apo.GetInputChannelCount() }.unwrap(), 2);
    assert_eq!(apo.unlock(), S_OK);
    assert_eq!(apo.unlock(), APOERR_ALREADY_UNLOCKED);
}

#[test]
fn hosted_output_matches_direct_and_tap_is_the_input() {
    let (input, output) = upmix();
    for (input, output, in_place) in [
        (input, output, false),
        (input, input, true),
        (f32x(6), f32x(2), false),
    ] {
        let fixture = Hosted::new(Behavior::default());
        let mut pair = Pair::new(&fixture, input, output, in_place);
        for qpc in [Some(42), None, Some(43)] {
            let out = pair.process(FRAMES, BUFFER_VALID, qpc);
            assert_eq!(
                (out.property.u32ValidFrameCount, out.property.u32BufferFlags),
                (FRAMES, BUFFER_VALID)
            );
        }
        // 原 SFX 确实改了数据（原地时改的就是输入缓冲）。
        let first = u32::from_le_bytes(output_of(&pair.buffers[0])[..4].try_into().unwrap());
        assert_eq!(
            first,
            transform(marker_bits(0, 2 * u64::from(FRAMES), 0), 0)
        );
        let reader = pair.reader();
        let found = streams(&reader);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].format.channels(), input.channels as usize);
        let blocks = read_all(&reader, &found[0]);
        assert_eq!(blocks.len(), 3);
        for (i, (header, samples)) in blocks.iter().enumerate() {
            assert_eq!(header.frame_position, i as u64 * u64::from(FRAMES));
            check_markers(header, samples, input.channels);
        }
        assert_eq!(
            blocks
                .iter()
                .map(|(h, _)| h.engine_time)
                .collect::<Vec<_>>(),
            [Some(42), None, Some(43)]
        );
    }
}

#[test]
fn hosted_silent_invalid_and_reset_match_passthrough_semantics() {
    let (input, output) = upmix();
    let fixture = Hosted::new(Behavior::default());
    let mut pair = Pair::new(&fixture, input, output, false);
    pair.process(FRAMES, BUFFER_VALID, None);
    let out = pair.process(FRAMES, BUFFER_SILENT, None);
    assert_eq!(out.property.u32BufferFlags, BUFFER_SILENT);
    let out = pair.process(FRAMES, BUFFER_INVALID, None);
    assert_eq!(out.property.u32BufferFlags, BUFFER_INVALID);
    // SAFETY: 无参数。
    unsafe {
        pair.hosted.apo.Reset().unwrap();
        pair.direct.apo.Reset().unwrap();
    }
    pair.process(FRAMES, BUFFER_VALID, None);
    let reader = pair.reader();
    let stream = streams(&reader)[0];
    assert_eq!(stream.dropped_blocks, 1);
    let f = u64::from(FRAMES);
    let blocks: Vec<_> = read_all(&reader, &stream)
        .into_iter()
        .map(|(h, _)| (h.frame_position, h.silent, h.discontinuity))
        .collect();
    assert_eq!(
        blocks,
        [(0, false, false), (f, true, false), (3 * f, false, true)]
    );
    let diagnostics = reader.diagnostics();
    assert_eq!(
        diagnostics.last_failure.unwrap().code,
        FailureCode::InvalidBuffer
    );
}

#[test]
fn tap_failures_never_change_the_hosted_output() {
    let (input, output) = upmix();
    for fault in [
        Fault::Segment,
        Fault::HeaderLock,
        Fault::StreamLock,
        Fault::InstanceLock,
        Fault::OpenPanic,
        Fault::TapPanic,
    ] {
        let fixture = Hosted::new(Behavior::default());
        let _faults = inject(fault);
        let mut pair = Pair::new(&fixture, input, output, false);
        for _ in 0..4 {
            pair.process(FRAMES, BUFFER_VALID, Some(1));
        }
        assert_eq!(pair.hosted.unlock(), S_OK, "{fault:?}");
    }
    let endpoint = endpoint();
    let rigs: Vec<_> = (0..STREAM_SLOTS)
        .map(|_| Rig::with_endpoint(f32x(1), false, endpoint))
        .collect();
    let fixture = Hosted::new(Behavior::default());
    let mut pair = Pair::with_endpoint(&fixture, input, output, false, endpoint);
    for _ in 0..3 {
        pair.process(FRAMES, BUFFER_VALID, Some(1));
    }
    let diagnostics = pair.reader().diagnostics();
    assert_eq!(
        diagnostics.last_failure.unwrap().code,
        FailureCode::SlotsExhausted
    );
    drop(rigs);
}

#[test]
fn hosted_realtime_path_does_not_allocate() {
    let (input, output) = upmix();
    let fixture = Hosted::new(Behavior::default());
    let mut pair = Pair::new(&fixture, input, output, false);
    let before = HEAP_CALLS.get();
    for i in 0..200 {
        let flags = [BUFFER_VALID, BUFFER_SILENT, BUFFER_INVALID][i % 3];
        let frames = if i % 7 == 0 { FRAMES * 2 } else { FRAMES };
        let [hosted, _] = &mut pair.buffers;
        run(
            &pair.hosted,
            hosted,
            frames,
            flags,
            (i % 2 == 0).then_some(i as u64),
        );
        // SAFETY: 只读。
        unsafe {
            pair.hosted.rt.CalcInputFrames(FRAMES);
            pair.hosted.rt.CalcOutputFrames(FRAMES);
        }
    }
    assert_eq!(HEAP_CALLS.get(), before);
    assert_eq!(pair.child.processed.load(Ordering::Relaxed), 200);
}

#[test]
fn unavailable_child_degrades_to_passthrough_with_diagnostic() {
    for (fixture, cause) in [
        (Hosted::unregistered(), REGDB_E_CLASSNOTREG),
        (
            Hosted::new(Behavior {
                refuse_aggregation: true,
                ..Behavior::default()
            }),
            CLASS_E_NOAGGREGATION,
        ),
    ] {
        let apo = Apo::aggregated(&fixture.factory()).unwrap();
        assert_eq!(query(&apo.identity, PROBE_IID).unwrap_err(), E_NOINTERFACE);
        // SAFETY: 返回的内存以 CoTaskMemFree 释放。
        unsafe {
            let properties = apo.apo.GetRegistrationProperties().unwrap();
            assert_eq!((*properties).clsid, fixture.proxy);
            assert_eq!((*properties).Flags.0 as u32, apo::APO_FLAGS);
            CoTaskMemFree(Some(properties.cast()));
        }
        let (input, output) = upmix();
        let (result, _) =
            apo.is_input_format_supported(Some(&output.media_type()), Some(&input.media_type()));
        assert_eq!(result, S_FALSE);
        let endpoint = endpoint();
        let init = InitParams::new(apo.init_kind(), fixture.proxy, Some(endpoint));
        assert_eq!(apo.initialize_with(&init), S_OK);
        let mut rig = Rig {
            apo,
            endpoint,
            format: f32x(2),
            input: Buffer::new(FRAMES as usize * 8),
            output: Some(Buffer::new(FRAMES as usize * 8)),
            position: 0,
        };
        assert_eq!(rig.apo.lock_format(&f32x(2), FRAMES), S_OK);
        rig.process(FRAMES, BUFFER_VALID, None);
        let reader = rig.reader();
        assert_eq!(streams(&reader).len(), 1);
        let failure = reader.diagnostics().last_failure.unwrap();
        assert_eq!(
            (failure.code, failure.hresult),
            (FailureCode::HostedEffectUnavailable, cause.0)
        );
    }
}

#[test]
fn device_class_server_is_loaded_by_full_path_and_unloaded_when_unused() {
    com();
    let dll =
        find_built_dll(&env::current_exe().unwrap()).expect("找不到构建出的 wavesprig_apo.dll");
    let machine = TestMachine::new().unwrap();
    let base = crate::com::CLSID;
    machine
        .register_device_class_server("0000", base, &dll.to_string_lossy(), false, "1.0")
        .unwrap();
    machine
        .register_device_class_server("0001", base, r"%SystemRoot%\no-such.dll", true, "9.0")
        .unwrap();
    let outer = Outer::new();
    // SAFETY: 外层比子 APO 长寿；直接作控制者，缓存接口的引用由 drop 归还。
    let child =
        unsafe { Child::load(&Machine::under(machine.path()), base, outer.unknown()) }.unwrap();
    assert_eq!(child.origin, Origin::DeviceClass(dll.clone()));
    assert!(!child::unload_unused_modules());
    drop(child);
    assert_eq!(outer.refs(), 1);
    assert!(child::unload_unused_modules());

    let empty = TestMachine::new().unwrap();
    // SAFETY: outer 在本次调用期间有效。
    let missing = unsafe { Child::load(&Machine::under(empty.path()), base, outer.unknown()) };
    assert_eq!(missing.err().unwrap().hresult, REGDB_E_CLASSNOTREG);
}

#[test]
fn device_class_lookup_expands_and_chooses() {
    let machine = TestMachine::new().unwrap();
    let clsid = GUID::new().unwrap();
    let system = env::var("SystemRoot").unwrap();
    machine
        .register_device_class_server(
            "0002",
            clsid,
            r"%SystemRoot%\System32\kernel32.dll",
            true,
            "2024.7.60.8851",
        )
        .unwrap();
    machine
        .register_device_class_server(
            "0001",
            clsid,
            r"%SystemRoot%\System32\ntdll.dll",
            true,
            "2024.7.60.8851",
        )
        .unwrap();
    machine
        .register_device_class_server("0003", clsid, r"relative.dll", false, "9999.0")
        .unwrap();
    let found = Machine::under(machine.path()).device_class_server(clsid);
    assert_eq!(
        found.unwrap(),
        std::path::Path::new(&system).join(r"System32\ntdll.dll")
    );
    assert_eq!(
        Machine::under(machine.path()).device_class_server(GUID::new().unwrap()),
        None
    );
}
