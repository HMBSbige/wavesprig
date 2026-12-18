#![cfg(test)]

use std::{collections::HashMap, env};

use wavesprig_core::{EndpointId, StreamKey};
use wavesprig_shm::open_reader;
use wavesprig_simhost::{
    apo::{Apo, Buffer, connection},
    format::SampleFormat,
    library::{ApoLibrary, find_built_dll},
    signal::{decode_marker, fill_markers, marker_bits},
};
use wavesprig_transport::{FailureCode, HubReader, Read, STREAM_SLOTS, Start};
use windows::{
    Win32::{
        Foundation::S_OK,
        Media::Audio::Apo::{BUFFER_INVALID, BUFFER_VALID},
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, IClassFactory},
    },
    core::GUID,
};

const FRAMES: u32 = 480;
const FORMAT: SampleFormat = SampleFormat::float(2, 48_000, 0x3);

struct Instance {
    apo: Apo,
    index: u32,
    input: Buffer,
    output: Buffer,
    position: u64,
}

impl Instance {
    fn open(factory: &IClassFactory, endpoint: EndpointId, index: u32) -> Self {
        let apo = Apo::aggregated(factory).unwrap();
        assert_eq!(apo.initialize(Some(endpoint)), S_OK);
        apo.negotiate(&FORMAT, &FORMAT).unwrap();
        assert_eq!(apo.lock_format(&FORMAT, FRAMES), S_OK);
        let bytes = FRAMES as usize * FORMAT.frame_bytes();
        Self {
            apo,
            index,
            input: Buffer::new(bytes),
            output: Buffer::new(bytes),
            position: 0,
        }
    }

    fn process(&mut self) {
        fill_markers(self.input.bytes_mut(), FORMAT, self.index, self.position);
        self.output.bytes_mut().fill(0x5a);
        let input = connection(self.input.as_mut_ptr(), FRAMES, BUFFER_VALID, Some(1));
        let mut output = connection(self.output.as_mut_ptr(), 0, BUFFER_INVALID, Some(0));
        // SAFETY: 两个缓冲都按锁定时的最大帧数分配。
        unsafe { self.apo.process(&input, &mut output) };
        assert_eq!(
            (
                output.property.u32ValidFrameCount,
                output.property.u32BufferFlags
            ),
            (FRAMES, BUFFER_VALID),
            "流 {}",
            self.index
        );
        assert_eq!(self.output.bytes(), self.input.bytes(), "流 {}", self.index);
        assert!(self.input.intact() && self.output.intact());
        self.position += u64::from(FRAMES);
    }
}

fn read_streams(hub: &HubReader) -> HashMap<StreamKey, (u32, u64)> {
    let mut found = HashMap::new();
    let mut out = vec![0.0; 1 << 17];
    for info in hub.streams() {
        let mut reader = hub.attach(&info, Start::Earliest).unwrap();
        let (mut index, mut frames) = (None, 0);
        loop {
            match reader.read(&mut out) {
                Read::Block(header) => {
                    assert_eq!(header.frame_position, frames);
                    let samples = &out[..header.frames as usize * 2];
                    let (stream, _, _) = decode_marker(samples[0].to_bits()).unwrap();
                    assert_eq!(*index.get_or_insert(stream), stream, "串流");
                    for (i, s) in samples.iter().enumerate() {
                        let frame = header.frame_position + i as u64 / 2;
                        assert_eq!(s.to_bits(), marker_bits(stream, frame, i as u32 % 2));
                    }
                    frames += u64::from(header.frames);
                }
                Read::Pending | Read::Ended => break,
                other => panic!("{other:?}"),
            }
        }
        found.insert(info.key, (index.unwrap(), frames));
    }
    found
}

#[test]
fn sixty_fifth_stream_passes_through_and_released_slots_are_tapped_again() {
    // SAFETY: 本线程加入 MTA，与 audiodg 相同。
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .unwrap();
    let dll =
        find_built_dll(&env::current_exe().unwrap()).expect("找不到构建出的 wavesprig_apo.dll");
    let library = ApoLibrary::load(&dll).unwrap();
    let factory = library.factory().unwrap();
    let endpoint = EndpointId::from_u128(GUID::new().unwrap().to_u128());

    let mut instances: Vec<_> = (0..=STREAM_SLOTS as u32)
        .map(|index| Instance::open(&factory, endpoint, index))
        .collect();
    for _ in 0..3 {
        instances.iter_mut().for_each(Instance::process);
    }
    let hub = open_reader(endpoint).unwrap().unwrap();
    let tapped = read_streams(&hub);
    let mut indices: Vec<_> = tapped.values().map(|&(index, _)| index).collect();
    indices.sort_unstable();
    assert!(indices.into_iter().eq(0..STREAM_SLOTS as u32));
    assert!(
        tapped
            .values()
            .all(|&(_, frames)| frames == 3 * u64::from(FRAMES))
    );
    let diagnostics = hub.diagnostics();
    assert_eq!(
        (diagnostics.streams_opened, diagnostics.streams_rejected),
        (STREAM_SLOTS as u64, 1)
    );
    assert_eq!(
        diagnostics.last_failure.map(|f| f.code),
        Some(FailureCode::SlotsExhausted)
    );

    let mut released: HashMap<_, _> = tapped
        .iter()
        .filter(|(_, (index, _))| (10..14).contains(index))
        .map(|(&key, _)| (key.slot, key))
        .collect();
    let mut stale: Vec<_> = released
        .values()
        .map(|key| {
            let info = hub.stream(key.slot).unwrap();
            hub.attach(&info, Start::Latest).unwrap()
        })
        .collect();
    for instance in instances.drain(10..14) {
        assert_eq!(instance.apo.unlock(), S_OK);
    }
    let mut fresh: Vec<_> = (100..104)
        .map(|index| Instance::open(&factory, endpoint, index))
        .collect();
    for _ in 0..2 {
        instances.iter_mut().for_each(Instance::process);
        fresh.iter_mut().for_each(Instance::process);
    }
    let mut out = vec![0.0; 4096];
    assert!(
        stale
            .iter_mut()
            .all(|reader| reader.read(&mut out) == Read::Replaced)
    );

    let now = read_streams(&hub);
    assert_eq!(now.len(), STREAM_SLOTS);
    let mut fresh_indices = Vec::new();
    for (key, &(index, frames)) in &now {
        if let Some(old) = released.remove(&key.slot) {
            fresh_indices.push(index);
            assert_eq!(frames, 2 * u64::from(FRAMES));
            assert_eq!(key.generation, old.generation + 1);
            assert!(key.opened > old.opened);
        } else {
            assert_eq!(tapped[key].0, index);
            assert_eq!(frames, 5 * u64::from(FRAMES));
        }
    }
    fresh_indices.sort_unstable();
    assert_eq!(fresh_indices, [100, 101, 102, 103]);
    assert_eq!(hub.diagnostics().streams_rejected, 1);

    for instance in instances.iter().chain(&fresh) {
        assert_eq!(instance.apo.unlock(), S_OK);
    }
    drop((instances, fresh, factory));
    assert!(library.can_unload_now());
}
