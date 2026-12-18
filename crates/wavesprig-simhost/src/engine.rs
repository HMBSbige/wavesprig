//! 按音频引擎的节奏驱动多个流：同一线程、同一周期依次处理所有活动的流。

use std::{f64::consts::TAU, path::Path, thread, time::Duration};

use wavesprig_core::EndpointId;
use wavesprig_simhost::{
    CLSID,
    apo::{Apo, Buffer, InitParams, connection},
    format::SampleFormat,
    hosting::TestMachine,
    library::ApoLibrary,
    report::{Report, StreamReport},
    sfx::{Behavior, FakeSfx, Registration},
    signal::fill_markers,
};

use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, HANDLE, S_OK},
        Media::Audio::Apo::{APO_CONNECTION_PROPERTY_V2, BUFFER_INVALID, BUFFER_VALID},
        System::{
            Com::IClassFactory,
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{
                AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE,
                SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
            },
        },
    },
    core::{Error, GUID, HRESULT, Owned, PCWSTR, Result, w},
};

use super::{Cli, SignalKind};

const RATE: u32 = 48_000;
const FRAMES: u32 = 480;

struct Class {
    factory: IClassFactory,
    clsid: GUID,
}

struct Classes {
    wavesprig: Class,
    direct: Option<Class>,
    _registration: Option<Registration>,
}

impl Classes {
    fn load(cli: &Cli, library: &ApoLibrary) -> Result<Self> {
        if cli.host.is_none() {
            return Ok(Self {
                wavesprig: Class {
                    factory: library.factory()?,
                    clsid: CLSID,
                },
                direct: None,
                _registration: None,
            });
        }
        let fake = FakeSfx::new(
            GUID::new()?,
            Behavior {
                effects_version: cli.fake_version,
                ..Behavior::default()
            },
        );
        let registration = fake.register()?;
        let machine = TestMachine::new()?;
        let proxy = machine.register_proxy(fake.clsid)?;
        // 只有 DllGetClassObject 需要读取代理注册。
        let factory = machine.overriding(|| library.factory_for(proxy))??;
        Ok(Self {
            wavesprig: Class {
                factory,
                clsid: proxy,
            },
            direct: Some(Class {
                factory: fake.factory(),
                clsid: fake.clsid,
            }),
            _registration: Some(registration),
        })
    }
}

pub(super) fn run(cli: &Cli, dll: &Path, endpoint: EndpointId) -> Result<Report> {
    if !cli.ppm.is_finite() || cli.ppm <= -1e6 {
        return Err(Error::new(
            E_INVALIDARG,
            "device rate must be finite and positive",
        ));
    }
    let input = SampleFormat::float(cli.channels, RATE, cli.mask);
    let channels = cli.output_channels.unwrap_or(cli.channels);
    let mask = cli.output_mask.unwrap_or(if channels == cli.channels {
        cli.mask
    } else {
        0
    });
    let output = SampleFormat::float(channels, RATE, mask);
    if cli.in_place && channels != cli.channels {
        return Err(Error::new(
            E_INVALIDARG,
            "in-place processing needs equal frame sizes",
        ));
    }
    let library = ApoLibrary::load(dll)?;
    let classes = Classes::load(cli, &library)?;
    let engine = Engine {
        cli,
        endpoint,
        input,
        output,
        classes,
    };
    let streams = engine.drive();
    Ok(Report {
        host_pid: std::process::id(),
        hosted: cli.host.is_some(),
        streams,
        can_unload: library.can_unload_now(),
    })
}

struct Engine<'a> {
    cli: &'a Cli,
    endpoint: EndpointId,
    input: SampleFormat,
    output: SampleFormat,
    classes: Classes,
}

impl Engine<'_> {
    fn drive(self) -> Vec<StreamReport> {
        let cli = self.cli;
        let period = f64::from(FRAMES) / f64::from(RATE);
        let periods = |d: Duration| (d.as_secs_f64() / period).round() as u64;
        let preroll = periods(cli.preroll);
        let active = periods(cli.duration).max(1);
        let stagger = periods(cli.stagger);
        let mut streams: Vec<_> = (0..cli.streams)
            .map(|index| Stream {
                index,
                open: u64::from(index) * stagger,
                pipes: None,
                report: StreamReport::default(),
            })
            .collect();
        let mut task = 0;
        // SAFETY: 名称为常量，输出指针有效；未加入 MMCSS 也可运行。
        let mmcss = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &raw mut task) }.ok();
        let clock = Clock::new();
        let tick = period * clock.frequency as f64 / (1.0 + cli.ppm * 1e-6);
        let jitter = cli.jitter.as_secs_f64() * clock.frequency as f64;
        let start = Clock::now() + clock.frequency / 20;
        // xorshift64* 只用于调度抖动。
        let mut random = start | 1;
        for k in 0..=u64::from(cli.streams - 1) * stagger + preroll + active {
            let deadline = start + (k as f64 * tick) as u64;
            random ^= random >> 12;
            random ^= random << 25;
            random ^= random >> 27;
            let delay = random.wrapping_mul(0x2545_f491_4f6c_dd1d) as f64 / u64::MAX as f64;
            clock.sleep_until(deadline + (delay * jitter) as u64);
            for stream in &mut streams {
                let Some(age) = k.checked_sub(stream.open) else {
                    continue;
                };
                if age == 0 {
                    match Pipes::open(&self) {
                        Ok(pipes) => stream.pipes = Some(pipes),
                        Err((stage, result)) => {
                            stream.report.error = Some(format!("{stage}: {result}"));
                        }
                    }
                }
                if age == preroll + active {
                    if let Some(pipes) = stream.pipes.take() {
                        pipes.close(&mut stream.report);
                    }
                } else if age >= preroll
                    && let Some(pipes) = &mut stream.pipes
                {
                    pipes.process(&self, stream.index, deadline, &mut stream.report);
                }
            }
        }
        if let Some(handle) = mmcss {
            // SAFETY: 同一线程由 AvSetMmThreadCharacteristicsW 取得的句柄。
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }

        streams.into_iter().map(|s| s.report).collect()
    }
}

struct Stream {
    index: u32,
    open: u64,
    pipes: Option<Pipes>,
    report: StreamReport,
}

struct Pipe {
    apo: Apo,
    input: Buffer,
    output: Option<Buffer>,
}

type OpenResult<T> = std::result::Result<T, (&'static str, HRESULT)>;

impl Pipe {
    fn open(engine: &Engine, class: &Class) -> OpenResult<Self> {
        let apo = Apo::aggregated(&class.factory).map_err(|e| ("CreateInstance", e.code()))?;
        let init = InitParams::new(apo.init_kind(), class.clsid, Some(engine.endpoint));
        let result = apo.initialize_with(&init);
        if result != S_OK {
            return Err(("Initialize", result));
        }
        apo.negotiate(&engine.input, &engine.output)
            .map_err(|e| ("IsInput/OutputFormatSupported", e.code()))?;
        let result = apo.lock(
            &engine.input.media_type(),
            &engine.output.media_type(),
            FRAMES,
        );
        if result != S_OK {
            return Err(("LockForProcess", result));
        }
        Ok(Self {
            apo,
            input: Buffer::new(FRAMES as usize * engine.input.frame_bytes()),
            output: (!engine.cli.in_place)
                .then(|| Buffer::new(FRAMES as usize * engine.output.frame_bytes())),
        })
    }

    fn run(&mut self, qpc: u64) -> APO_CONNECTION_PROPERTY_V2 {
        let from = self.input.as_mut_ptr();
        let to = self.output.as_mut().map_or(from, Buffer::as_mut_ptr);
        let input = connection(from, FRAMES, BUFFER_VALID, Some(qpc));
        let mut output = connection(to, 0, BUFFER_INVALID, Some(0));
        // SAFETY: 两个缓冲都按锁定时的最大帧数分配。
        unsafe { self.apo.process(&input, &mut output) };
        output
    }

    fn output(&self) -> &[u8] {
        self.output.as_ref().unwrap_or(&self.input).bytes()
    }

    fn intact(&self) -> bool {
        self.input.intact() && self.output.as_ref().is_none_or(Buffer::intact)
    }
}

struct Pipes {
    wavesprig: Pipe,
    direct: Option<Pipe>,
    reference: Vec<u8>,
}

impl Pipes {
    fn open(engine: &Engine) -> OpenResult<Self> {
        let wavesprig = Pipe::open(engine, &engine.classes.wavesprig)?;
        let direct = engine
            .classes
            .direct
            .as_ref()
            .map(|class| Pipe::open(engine, class))
            .transpose()?;
        let reference = if direct.is_none() {
            vec![0; wavesprig.input.bytes().len()]
        } else {
            Vec::new()
        };
        Ok(Self {
            wavesprig,
            direct,
            reference,
        })
    }

    fn close(self, report: &mut StreamReport) {
        for pipe in [Some(self.wavesprig), self.direct].into_iter().flatten() {
            let result = pipe.apo.unlock();
            if result != S_OK {
                report
                    .error
                    .get_or_insert_with(|| format!("UnlockForProcess: {result}"));
            }
        }
    }

    fn process(&mut self, engine: &Engine, index: u32, qpc: u64, report: &mut StreamReport) {
        let input = self.wavesprig.input.bytes_mut();
        match engine.cli.signal {
            SignalKind::Marker => fill_markers(input, engine.input, index, report.frames),
            SignalKind::Sine => {
                for (j, frame) in input
                    .chunks_exact_mut(engine.input.frame_bytes())
                    .enumerate()
                {
                    let t = (report.frames + j as u64) as f64 / f64::from(RATE);
                    for (c, sample) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let hz = engine.cli.sine_hz * (1.0 + c as f64 / 16.0);
                        *sample = ((0.25 * (TAU * hz * t).sin()) as f32).to_le_bytes();
                    }
                }
            }
        }
        let (expected, data) = if let Some(direct) = &mut self.direct {
            direct.input.bytes_mut().copy_from_slice(input);
            (direct.run(qpc), direct.output())
        } else {
            self.reference.copy_from_slice(input);
            (
                connection(std::ptr::null_mut(), FRAMES, BUFFER_VALID, Some(qpc)),
                self.reference.as_slice(),
            )
        };
        let actual = self.wavesprig.run(qpc);
        let error = if actual.property.u32ValidFrameCount != expected.property.u32ValidFrameCount
            || actual.property.u32BufferFlags != expected.property.u32BufferFlags
            || actual.u64QPCTime != expected.u64QPCTime
        {
            Some("connection properties differ")
        } else if self.wavesprig.output() != data {
            Some("output differs")
        } else if !self.wavesprig.intact()
            || self.direct.as_ref().is_some_and(|pipe| !pipe.intact())
        {
            Some("buffer overrun")
        } else {
            None
        };
        if let Some(error) = error {
            report
                .error
                .get_or_insert_with(|| format!("frame {}: {error}", report.frames));
        }
        report.frames += u64::from(FRAMES);
    }
}

/// QPC 时钟与高精度可等待定时器。
struct Clock {
    frequency: u64,
    timer: Option<Owned<HANDLE>>,
}

impl Clock {
    fn new() -> Self {
        let mut frequency = 0;
        // SAFETY: 输出指针有效。
        let _ = unsafe { QueryPerformanceFrequency(&raw mut frequency) };
        // SAFETY: 匿名定时器；失败时退回 thread::sleep。
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok()
        // SAFETY: 句柄刚创建，归本线程独占。
        .map(|handle| unsafe { Owned::new(handle) });
        Self {
            frequency: frequency as u64,
            timer,
        }
    }

    fn now() -> u64 {
        let mut ticks = 0;
        // SAFETY: 输出指针有效。
        let _ = unsafe { QueryPerformanceCounter(&raw mut ticks) };
        ticks as u64
    }

    fn sleep_until(&self, deadline: u64) {
        let remaining = deadline.saturating_sub(Self::now());
        if remaining == 0 {
            return;
        }
        let hundred_ns = (u128::from(remaining) * 10_000_000 / u128::from(self.frequency)) as i64;
        if let Some(timer) = &self.timer {
            let handle = **timer;
            // 负值表示相对时间。
            // SAFETY: 句柄有效；不使用完成例程。
            if unsafe { SetWaitableTimer(handle, &-hundred_ns, 0, None, None, false) }.is_ok() {
                // SAFETY: 定时器已成功设置，句柄由 self 保活。
                unsafe { WaitForSingleObject(handle, INFINITE) };
                return;
            }
        }
        thread::sleep(Duration::from_nanos(hundred_ns as u64 * 100));
    }
}
