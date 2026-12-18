//! 经 COM 方法表驱动 APO（与 DLL 相同的代码），引擎一侧的对象来自 `wavesprig-simhost`。

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    mem::offset_of,
    ptr,
};

use wavesprig_core::{EndpointId, apo};
use wavesprig_shm::open_reader;
use wavesprig_simhost::{
    apo::{Apo, Buffer, InitKind, InitParams, connection},
    com::{EndpointProperties, MediaType},
    format::{Encoding, SampleFormat},
    library::class_factory,
    signal::{fill_markers, marker_bits},
};
use wavesprig_transport::{FailureCode, HubReader, Read, Start, StreamInfo};
use windows::{
    Win32::{
        Foundation::{
            CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOINTERFACE, E_POINTER, S_FALSE,
            S_OK,
        },
        Media::Audio::Apo::{
            APO_BUFFER_FLAGS, APO_CONNECTION_PROPERTY_V2, APOERR_ALREADY_INITIALIZED,
            APOERR_ALREADY_UNLOCKED, APOERR_FORMAT_NOT_SUPPORTED, APOERR_NOT_INITIALIZED,
            APOInitBaseStruct, APOInitSystemEffects, BUFFER_INVALID, BUFFER_SILENT, BUFFER_VALID,
            IAudioProcessingObject, IAudioSystemEffects,
        },
        System::Com::{CoTaskMemFree, IClassFactory},
    },
    core::{GUID, IUnknown, Interface},
};

use crate::{
    DllGetClassObject,
    fault::{Fault, inject},
};

mod hosted;

struct Counting;

thread_local! {
    static HEAP_CALLS: Cell<u64> = const { Cell::new(0) };
}

fn count_heap_call() {
    let _ = HEAP_CALLS.try_with(|n| n.set(n.get() + 1));
}

// SAFETY: 原样转交系统分配器，只额外计数。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_heap_call();
        // SAFETY: 同 GlobalAlloc 约定。
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count_heap_call();
        // SAFETY: 按 GlobalAlloc 契约原样转交。
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count_heap_call();
        // SAFETY: 按 GlobalAlloc 契约原样转交。
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count_heap_call();
        // SAFETY: 按 GlobalAlloc 契约原样转交。
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const FRAMES: u32 = 480;

fn factory() -> IClassFactory {
    class_factory(DllGetClassObject).unwrap()
}

fn endpoint() -> EndpointId {
    EndpointId::from_u128(GUID::new().unwrap().to_u128())
}

fn format(encoding: Encoding, channels: u32, mask: u32) -> SampleFormat {
    SampleFormat {
        encoding,
        channels,
        sample_rate: 48_000,
        channel_mask: mask,
    }
}

fn f32x(channels: u32) -> SampleFormat {
    format(Encoding::F32, channels, 0)
}

struct Rig {
    apo: Apo,
    endpoint: EndpointId,
    format: SampleFormat,
    input: Buffer,
    output: Option<Buffer>,
    position: u64,
}

impl Rig {
    fn new(format: SampleFormat, in_place: bool) -> Self {
        Self::with_endpoint(format, in_place, endpoint())
    }

    fn with_endpoint(format: SampleFormat, in_place: bool, endpoint: EndpointId) -> Self {
        let apo = Apo::aggregated(&factory()).unwrap();
        assert_eq!(apo.initialize(Some(endpoint)), S_OK);
        apo.negotiate(&format, &format).unwrap();
        assert_eq!(apo.lock_format(&format, FRAMES), S_OK);
        let bytes = FRAMES as usize * format.frame_bytes();
        Self {
            apo,
            endpoint,
            format,
            input: Buffer::new(bytes),
            output: (!in_place).then(|| Buffer::new(bytes)),
            position: 0,
        }
    }

    fn process(
        &mut self,
        frames: u32,
        flags: APO_BUFFER_FLAGS,
        qpc: Option<u64>,
    ) -> APO_CONNECTION_PROPERTY_V2 {
        fill_markers(self.input.bytes_mut(), self.format, 0, self.position);
        if let Some(output) = &mut self.output {
            output.bytes_mut().fill(0x5a);
        }
        let expected = self.input.bytes().to_vec();
        let output = self.run(frames, flags, qpc);
        let shown = output.property.u32ValidFrameCount as usize * self.format.frame_bytes();
        if output.property.u32BufferFlags != BUFFER_INVALID {
            assert_eq!(
                &self.output_bytes()[..shown],
                &expected[..shown],
                "输出与输入不一致"
            );
        }
        assert!(
            self.input.intact() && self.output.as_ref().is_none_or(Buffer::intact),
            "缓冲越界写"
        );
        self.position += u64::from(frames);
        output
    }

    fn run(
        &mut self,
        frames: u32,
        flags: APO_BUFFER_FLAGS,
        qpc: Option<u64>,
    ) -> APO_CONNECTION_PROPERTY_V2 {
        let from = self.input.as_mut_ptr();
        let to = self.output.as_mut().map_or(from, Buffer::as_mut_ptr);
        let input = connection(from, frames, flags, qpc);
        let mut output = connection(to, 0, BUFFER_INVALID, qpc.map(|_| 0));
        // SAFETY: 两个缓冲都按 FRAMES 分配；帧数超限时由 APO 截断。
        unsafe { self.apo.process(&input, &mut output) };
        output
    }

    fn output_bytes(&self) -> &[u8] {
        self.output.as_ref().unwrap_or(&self.input).bytes()
    }

    fn reader(&self) -> HubReader {
        open_reader(self.endpoint).unwrap().expect("共享段应已创建")
    }
}

fn streams(reader: &HubReader) -> Vec<StreamInfo> {
    reader.streams().collect()
}

fn read_all(
    reader: &HubReader,
    stream: &StreamInfo,
) -> Vec<(wavesprig_transport::BlockHeader, Vec<f32>)> {
    let channels = stream.format.channels();
    let mut stream = reader.attach(stream, Start::Earliest).unwrap();
    let mut out = vec![0.0; stream.max_block_samples()];
    let mut blocks = Vec::new();
    loop {
        match stream.read(&mut out) {
            Read::Block(header) => {
                let len = header.frames as usize * channels;
                blocks.push((header, out[..len].to_vec()));
            }
            Read::Pending | Read::Ended => return blocks,
            other => panic!("读取失败：{other:?}"),
        }
    }
}

fn check_markers(header: &wavesprig_transport::BlockHeader, samples: &[f32], channels: u32) {
    for (i, s) in samples.iter().enumerate() {
        let (frame, channel) = (i as u64 / u64::from(channels), i as u32 % channels);
        assert_eq!(
            s.to_bits(),
            marker_bits(0, header.frame_position + frame, channel),
            "{header:?} 第 {i} 个采样"
        );
    }
}

#[test]
fn class_object_and_factory_contract() {
    let mut out = ptr::null_mut();
    let other = GUID::from_u128(1);
    // SAFETY: 参数有效。
    unsafe {
        assert_eq!(
            DllGetClassObject(&raw const other, &IClassFactory::IID, &raw mut out),
            CLASS_E_CLASSNOTAVAILABLE
        );
        assert_eq!(
            DllGetClassObject(ptr::null(), &IClassFactory::IID, &raw mut out),
            E_POINTER
        );
        assert_eq!(
            DllGetClassObject(&crate::com::CLSID, &IClassFactory::IID, ptr::null_mut()),
            E_POINTER
        );
        assert_eq!(
            DllGetClassObject(
                &crate::com::CLSID,
                &IAudioProcessingObject::IID,
                &raw mut out
            ),
            E_NOINTERFACE
        );
    }
    let factory = factory();
    assert!(factory.cast::<IUnknown>().is_ok());
    let outer = wavesprig_simhost::com::Outer::new();
    // SAFETY: 聚合时请求非 IUnknown 接口必须被拒绝。
    let refused = unsafe { factory.CreateInstance::<_, IAudioProcessingObject>(outer.unknown()) };
    assert_eq!(refused.unwrap_err().code(), CLASS_E_NOAGGREGATION);
}

#[test]
fn aggregated_identity_delegates_to_outer() {
    let apo = Apo::aggregated(&factory()).unwrap();
    let outer = apo.outer().unwrap();
    let inner = outer.inner().unwrap();
    // Outer 自身、identity、三个公开接口。
    assert_eq!(outer.refs(), 5);
    assert_ne!(inner.as_raw(), outer.unknown().as_raw());
    // 非委托 IUnknown 是内层自己的身份，不暴露类工厂等无关接口。
    assert_eq!(inner.cast::<IUnknown>().unwrap().as_raw(), inner.as_raw());
    assert_eq!(
        inner.cast::<IClassFactory>().unwrap_err().code(),
        E_NOINTERFACE
    );
    let effects = inner.cast::<IAudioSystemEffects>().unwrap();
    assert_eq!(outer.refs(), 6);
    // 公开接口的身份与引用计数归外层。
    for id in [
        apo.apo.cast::<IUnknown>(),
        apo.config.cast(),
        apo.rt.cast(),
        effects.cast(),
    ] {
        assert_eq!(id.unwrap().as_raw(), outer.unknown().as_raw());
    }
    assert!(apo.rt.cast::<IAudioProcessingObject>().is_ok());
    assert_eq!(
        apo.rt.cast::<IClassFactory>().unwrap_err().code(),
        E_NOINTERFACE
    );
    drop(effects);
    assert_eq!(outer.refs(), 5);
    // SAFETY: GetLatency 与 CalcFrames 只读。
    unsafe {
        assert_eq!(apo.apo.GetLatency().unwrap(), 0);
        assert_eq!(apo.rt.CalcInputFrames(480), 480);
        assert_eq!(apo.rt.CalcOutputFrames(17), 17);
    }
}

#[test]
fn outer_may_destroy_aggregate_inside_interface_release() {
    let apo = Apo::aggregated(&factory()).unwrap();
    assert_eq!(apo.initialize(Some(endpoint())), S_OK);
    assert_eq!(apo.lock_format(&f32x(2), FRAMES), S_OK);
    let rt = apo.rt.clone();
    drop(apo);
    // 最后一个引用是公开接口：其 Release 委托外层，外层随即销毁整个聚合体（含锁定中的流）。
    drop(rt);
}

#[test]
fn direct_identity_and_refcount() {
    let apo = Apo::direct(&factory()).unwrap();
    assert!(apo.outer().is_none());
    let raw = apo.identity.as_raw();
    for id in [apo.apo.cast::<IUnknown>(), apo.config.cast(), apo.rt.cast()] {
        assert_eq!(id.unwrap().as_raw(), raw);
    }
    // SAFETY: 成对的 AddRef/Release。identity 与三个接口各持一个引用。
    unsafe {
        let vtable = apo.identity.vtable();
        assert_eq!((vtable.AddRef)(raw), 5);
        assert_eq!((vtable.Release)(raw), 4);
    }
    // SAFETY: 直接创建时可以请求任意接口。
    let direct: IAudioProcessingObject = unsafe { factory().CreateInstance(None) }.unwrap();
    assert!(direct.cast::<IAudioSystemEffects>().is_ok());
}

#[test]
fn registration_properties_match_core_constants() {
    let apo = Apo::direct(&factory()).unwrap();
    // SAFETY: 返回的内存以 CoTaskMemFree 释放。
    unsafe {
        let properties = apo.apo.GetRegistrationProperties().unwrap();
        let p = &*properties;
        assert_eq!(p.clsid, crate::com::CLSID);
        assert_eq!(p.Flags.0 as u32, apo::APO_FLAGS);
        let name: Vec<u16> = apo::APO_FRIENDLY_NAME.encode_utf16().chain([0]).collect();
        assert_eq!(&p.szFriendlyName[..name.len()], &name[..]);
        assert_eq!(p.szCopyrightInfo[apo::APO_COPYRIGHT.len()], 0);
        assert_eq!(
            (p.u32MajorVersion, p.u32MinorVersion),
            (apo::APO_MAJOR_VERSION, apo::APO_MINOR_VERSION)
        );
        assert_eq!((p.u32MinInputConnections, p.u32MaxInputConnections), (1, 1));
        assert_eq!(
            (p.u32MinOutputConnections, p.u32MaxOutputConnections),
            (1, 1)
        );
        assert_eq!((p.u32MaxInstances, p.u32NumAPOInterfaces), (u32::MAX, 1));
        assert_eq!(p.iidAPOInterfaceList[0], IAudioProcessingObject::IID);
        CoTaskMemFree(Some(properties.cast()));
    }
}

fn format_matrix() -> Vec<SampleFormat> {
    vec![
        f32x(2),
        format(Encoding::F32, 8, 0x63f),
        f32x(1),
        f32x(16),
        f32x(20),
        format(Encoding::S16, 2, 0x3),
        format(Encoding::S24, 6, 0),
        format(Encoding::S24In32, 2, 0),
        format(Encoding::S32, 4, 0x33),
        SampleFormat {
            sample_rate: 44_100,
            ..f32x(2)
        },
        SampleFormat {
            sample_rate: 192_000,
            ..format(Encoding::S16, 1, 0)
        },
    ]
}

#[test]
fn negotiation_accepts_identical_uncompressed_formats() {
    let apo = Apo::aggregated(&factory()).unwrap();
    for format in format_matrix() {
        let media = format.media_type();
        for (result, out) in [
            apo.is_input_format_supported(None, Some(&media)),
            apo.is_output_format_supported(None, Some(&media)),
            apo.is_input_format_supported(Some(&format.media_type()), Some(&media)),
            apo.is_output_format_supported(Some(&media), Some(&media)),
        ] {
            assert_eq!(result, S_OK, "{format}");
            assert_eq!(out.unwrap().as_raw(), media.as_raw(), "{format}");
        }
    }
}

#[test]
fn negotiation_suggests_opposite_format_with_s_false() {
    let apo = Apo::aggregated(&factory()).unwrap();
    let opposite = f32x(8).media_type();
    let compressed = MediaType::compressed(f32x(2).uncompressed());
    for requested in [
        f32x(2).media_type(),
        format(Encoding::S16, 8, 0).media_type(),
        compressed.clone(),
    ] {
        for (result, out) in [
            apo.is_input_format_supported(Some(&opposite), Some(&requested)),
            apo.is_output_format_supported(Some(&opposite), Some(&requested)),
        ] {
            assert_eq!(result, S_FALSE);
            assert_eq!(out.unwrap().as_raw(), opposite.as_raw());
        }
    }
    let (result, out) = apo.is_input_format_supported(Some(&opposite), None);
    assert_eq!(
        (result, out.map(|o| o.as_raw())),
        (S_FALSE, Some(opposite.as_raw()))
    );
    let (result, out) = apo.is_input_format_supported(Some(&compressed), Some(&compressed));
    assert_eq!((result, out.is_none()), (APOERR_FORMAT_NOT_SUPPORTED, true));
    let (result, out) = apo.is_output_format_supported(None, None);
    assert_eq!((result, out.is_none()), (E_POINTER, true));
}

#[test]
fn passthrough_is_bit_exact_and_taps_only_float32() {
    for format in format_matrix() {
        for in_place in [false, true] {
            for qpc in [None, Some(123_456_789)] {
                let mut rig = Rig::new(format, in_place);
                for _ in 0..5 {
                    let out = rig.process(FRAMES, BUFFER_VALID, qpc);
                    assert_eq!(out.property.u32ValidFrameCount, FRAMES);
                    assert_eq!(out.property.u32BufferFlags, BUFFER_VALID);
                    if let Some(qpc) = qpc {
                        assert_eq!(out.u64QPCTime, qpc);
                    }
                }
                let reader = rig.reader();
                let found = streams(&reader);
                let tapped = format.encoding == Encoding::F32 && format.channels <= 16;
                assert_eq!(
                    found.len(),
                    usize::from(tapped),
                    "{format} 原地 {in_place} {:?}",
                    reader.diagnostics()
                );
                if !tapped {
                    let diagnostics = reader.diagnostics();
                    assert_eq!(diagnostics.streams_rejected, 1);
                    assert_eq!(
                        diagnostics.last_failure.unwrap().code,
                        FailureCode::UnsupportedFormat
                    );
                    continue;
                }
                let blocks = read_all(&reader, &found[0]);
                assert_eq!(
                    blocks.len(),
                    5,
                    "{format} 原地 {in_place} qpc {qpc:?} {:?} {:?}",
                    found[0],
                    reader.diagnostics()
                );
                for (i, (header, samples)) in blocks.iter().enumerate() {
                    assert_eq!(header.frame_position, i as u64 * u64::from(FRAMES));
                    assert_eq!(header.engine_time, qpc);
                    assert!(!header.silent && !header.discontinuity);
                    check_markers(header, samples, format.channels);
                }
                let mask = wavesprig_core::ChannelMask::from_bits_truncate(format.channel_mask);
                let expected = wavesprig_core::StreamFormat::new(
                    format.sample_rate,
                    format.channels as usize,
                    mask,
                );
                assert_eq!(found[0].format, expected.unwrap());
            }
        }
    }
}

#[test]
fn silent_invalid_and_oversized_buffers_are_bounded() {
    let mut rig = Rig::new(f32x(2), false);
    rig.process(FRAMES, BUFFER_VALID, None);
    let out = rig.process(FRAMES, BUFFER_SILENT, None);
    assert_eq!(
        (out.property.u32ValidFrameCount, out.property.u32BufferFlags),
        (FRAMES, BUFFER_SILENT)
    );

    rig.output.as_mut().unwrap().bytes_mut().fill(0x5a);
    let out = rig.run(FRAMES, BUFFER_INVALID, None);
    assert_eq!(
        (out.property.u32ValidFrameCount, out.property.u32BufferFlags),
        (FRAMES, BUFFER_INVALID)
    );
    assert!(rig.output_bytes().iter().all(|&b| b == 0x5a));
    rig.position += u64::from(FRAMES);
    let out = rig.run(FRAMES * 4, BUFFER_VALID, None);
    assert_eq!(out.property.u32ValidFrameCount, FRAMES);
    assert!(rig.input.intact() && rig.output.as_ref().unwrap().intact());
    rig.position += u64::from(FRAMES) * 4;
    let out = rig.run(FRAMES, APO_BUFFER_FLAGS(7), None);
    assert_eq!(out.property.u32BufferFlags, APO_BUFFER_FLAGS(7));
    rig.position += u64::from(FRAMES);
    // SAFETY: 无参数。
    unsafe { rig.apo.apo.Reset() }.unwrap();
    rig.process(FRAMES, BUFFER_VALID, None);

    let reader = rig.reader();
    let stream = streams(&reader)[0];
    assert_eq!(stream.dropped_blocks, 3);
    let blocks = read_all(&reader, &stream);
    let positions: Vec<_> = blocks
        .iter()
        .map(|(h, _)| (h.frame_position, h.silent, h.discontinuity))
        .collect();
    let f = u64::from(FRAMES);
    assert_eq!(
        positions,
        [(0, false, false), (f, true, false), (8 * f, false, true)]
    );
    assert!(blocks[1].1.iter().all(|&s| s == 0.0));
    check_markers(&blocks[2].0, &blocks[2].1, 2);
    assert_eq!(
        reader.diagnostics().last_failure.unwrap().code,
        FailureCode::InvalidBuffer
    );
}

#[test]
fn repeated_lock_and_unlock() {
    let format = f32x(2);
    let mut rig = Rig::new(format, false);
    assert_eq!(
        rig.apo.initialize(Some(rig.endpoint)),
        APOERR_ALREADY_INITIALIZED
    );
    // SAFETY: 只读。
    assert_eq!(unsafe { rig.apo.apo.GetInputChannelCount() }.unwrap(), 2);
    let first = streams(&rig.reader())[0];
    assert_eq!(rig.apo.lock_format(&format, FRAMES), S_OK);
    let reader = rig.reader();
    let now = streams(&reader);
    assert_eq!(now.len(), 2);
    assert!(now.iter().any(|s| s.key == first.key && s.ended));
    rig.process(FRAMES, BUFFER_VALID, None);
    assert_eq!(rig.apo.unlock(), S_OK);
    assert_eq!(rig.apo.unlock(), APOERR_ALREADY_UNLOCKED);
    // SAFETY: 只读。
    let unlocked = unsafe { rig.apo.apo.GetInputChannelCount() };
    assert_eq!(unlocked.unwrap_err().code(), APOERR_NOT_INITIALIZED);
    assert!(streams(&reader).iter().all(|s| s.ended));
    let out = rig.run(FRAMES, BUFFER_VALID, None);
    assert_eq!(
        (out.property.u32ValidFrameCount, out.property.u32BufferFlags),
        (0, BUFFER_INVALID)
    );
    assert_eq!(rig.apo.lock_format(&format, FRAMES), S_OK);
    rig.process(FRAMES, BUFFER_VALID, None);
    assert_eq!(rig.apo.unlock(), S_OK);
}

#[test]
fn exhausted_slots_still_pass_through() {
    let endpoint = endpoint();
    let rigs: Vec<_> = (0..wavesprig_transport::STREAM_SLOTS)
        .map(|_| Rig::with_endpoint(f32x(1), false, endpoint))
        .collect();
    let mut extra = Rig::with_endpoint(f32x(1), false, endpoint);
    for _ in 0..3 {
        extra.process(FRAMES, BUFFER_VALID, Some(1));
    }
    let reader = extra.reader();
    assert_eq!(streams(&reader).len(), wavesprig_transport::STREAM_SLOTS);
    let diagnostics = reader.diagnostics();
    assert_eq!(diagnostics.streams_rejected, 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics.last_failure.unwrap().code,
        FailureCode::SlotsExhausted
    );
    drop(rigs);
}

#[test]
fn missing_or_malformed_init_data_still_passes_through() {
    for init in [None, Some(&b"short"[..]), Some(&[0; 200][..])] {
        let apo = Apo::aggregated(&factory()).unwrap();
        let result = match init {
            None => apo.initialize(None),
            // SAFETY: 测试数据要么过短，要么所有接口指针都为空。
            Some(bytes) => unsafe { initialize_bytes(&apo, bytes) },
        };
        assert_eq!(result, S_OK);
        assert_eq!(apo.lock_format(&f32x(2), FRAMES), S_OK);
        let mut rig = Rig {
            apo,
            endpoint: endpoint(),
            format: f32x(2),
            input: Buffer::new(FRAMES as usize * 8),
            output: Some(Buffer::new(FRAMES as usize * 8)),
            position: 0,
        };
        rig.process(FRAMES, BUFFER_VALID, None);
        assert!(open_reader(rig.endpoint).unwrap().is_none());
    }
}

unsafe fn initialize_bytes(apo: &Apo, bytes: &[u8]) -> windows::core::HRESULT {
    // SAFETY: 调用方保证初始化数据中所有非空接口有效。
    unsafe { (apo.apo.vtable().Initialize)(apo.apo.as_raw(), bytes.len() as u32, bytes.as_ptr()) }
}

#[test]
fn reads_endpoint_from_every_init_structure() {
    for kind in [InitKind::Effects, InitKind::Effects2, InitKind::Effects3] {
        for discovery_only in [false, true] {
            let endpoint = endpoint();
            let apo = Apo::aggregated(&factory()).unwrap();
            let init = InitParams {
                discovery_only,
                ..InitParams::new(kind, crate::com::CLSID, Some(endpoint))
            };
            assert_eq!(apo.initialize_with(&init), S_OK);
            assert_eq!(apo.lock_format(&f32x(2), FRAMES), S_OK);
            let tapped = open_reader(endpoint)
                .unwrap()
                .map_or(0, |r| streams(&r).len());
            // APOInitSystemEffects 没有 InitializeForDiscoveryOnly 字段。
            assert_eq!(
                tapped,
                usize::from(!discovery_only || kind == InitKind::Effects),
                "{kind:?}"
            );
        }
    }
}

#[test]
fn larger_init_structure_uses_common_prefix() {
    let endpoint = endpoint();
    let store = EndpointProperties::store(Some(endpoint));
    let apo = Apo::aggregated(&factory()).unwrap();
    let mut bytes = [0u8; 128];
    let base = APOInitBaseStruct {
        cbSize: bytes.len() as u32,
        clsid: crate::com::CLSID,
    };
    // SAFETY: 两个字段都在缓冲区内，store 在调用期间存活。
    unsafe {
        bytes
            .as_mut_ptr()
            .cast::<APOInitBaseStruct>()
            .write_unaligned(base);
        bytes
            .as_mut_ptr()
            .add(offset_of!(APOInitSystemEffects, pAPOEndpointProperties))
            .cast::<*mut core::ffi::c_void>()
            .write_unaligned(store.as_raw());
        assert_eq!(initialize_bytes(&apo, &bytes), S_OK);
    }
    assert_eq!(apo.lock_format(&f32x(2), FRAMES), S_OK);
    assert_eq!(open_reader(endpoint).unwrap().unwrap().streams().count(), 1);
}

#[test]
fn injected_failures_never_fail_the_engine() {
    let cases: &[(Fault, Option<FailureCode>, bool)] = &[
        (Fault::Segment, None, false),
        (Fault::HeaderLock, Some(FailureCode::MemoryLock), false),
        (Fault::StreamLock, Some(FailureCode::MemoryLock), false),
        (Fault::InstanceLock, Some(FailureCode::MemoryLock), true),
        (Fault::ModuleLock, Some(FailureCode::MemoryLock), true),
        (Fault::OpenPanic, None, false),
        (Fault::TapPanic, Some(FailureCode::Internal), false),
    ];
    for &(fault, recorded, tapped) in cases {
        let endpoint = endpoint();
        let format = f32x(2);
        let _faults = inject(fault);
        let mut rig = Rig::with_endpoint(format, false, endpoint);
        for _ in 0..4 {
            rig.process(FRAMES, BUFFER_VALID, Some(7));
        }
        assert_eq!(rig.apo.unlock(), S_OK, "{fault:?}");
        let Some(reader) = open_reader(endpoint).unwrap() else {
            assert!(
                matches!(fault, Fault::Segment | Fault::OpenPanic),
                "{fault:?}"
            );
            continue;
        };
        let found = streams(&reader);
        assert_eq!(
            found
                .iter()
                .any(|s| s.ended && read_all(&reader, s).len() == 4),
            tapped,
            "{fault:?}"
        );
        let failure = reader.diagnostics().last_failure.map(|f| f.code);
        assert_eq!(failure, recorded, "{fault:?}");
    }
}

#[test]
fn realtime_path_does_not_allocate() {
    for format in [f32x(8), format(Encoding::S16, 2, 0)] {
        let mut rig = Rig::new(format, false);
        let before = HEAP_CALLS.get();
        for i in 0..200 {
            let flags = [BUFFER_VALID, BUFFER_SILENT, BUFFER_INVALID][i % 3];
            rig.run(
                if i % 7 == 0 { FRAMES * 2 } else { FRAMES },
                flags,
                (i % 2 == 0).then_some(i as u64),
            );
        }
        // SAFETY: 无参数。
        unsafe { rig.apo.apo.Reset() }.unwrap();
        rig.run(FRAMES, BUFFER_VALID, None);
        assert_eq!(HEAP_CALLS.get(), before, "{format}");
    }
}
