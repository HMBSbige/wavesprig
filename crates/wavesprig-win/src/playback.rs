//! RAW 试听绕过流效果。驱动未声明支持时系统可能回退到普通模式，形成回授，
//! 因此必须同时检查设备属性和 SetClientProperties。

use std::collections::VecDeque;
use std::mem::MaybeUninit;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use wavesprig_core::EndpointId;
use windows::Win32::Foundation::{E_UNEXPECTED, HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_RAW_MODE_UNSUPPORTED, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_NOPERSIST, AUDCLNT_STREAMOPTIONS_RAW,
    AudioClientProperties, IAudioClient2, IAudioRenderClient, IAudioSessionControl, IMMDevice,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::Storage::EnhancedStorage::PKEY_Devices_AudioDevice_RawProcessingSupported;
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::core::{GUID, HSTRING, h};

use crate::endpoints::Endpoints;
use crate::mmcss::Mmcss;

/// RAW 试听独占的会话及分组标记，供其他进程中的扫描器识别。
pub(super) const RAW_PREVIEW_SESSION: GUID =
    GUID::from_u128(0x64f6eb3f_6598_4698_8bfd_f2bf8883170c);

// 100 ns 为单位。
const BUFFER_HNS: i64 = 200_000;
/// 队列积累到这么多毫秒才开始出声，欠载后同样重新积累。
const START_MS: u32 = 30;
/// 积压超过这么多毫秒时丢弃最旧的数据，回到 [`START_MS`]。
const MAX_MS: u32 = 150;
const FEED_CHUNKS: usize = 64;
const WAIT_MS: u32 = 500;

pub fn raw_supported(endpoints: &Endpoints, id: EndpointId) -> windows::core::Result<bool> {
    Ok(raw_client(&endpoints.device(id)?)?.is_some())
}

fn raw_client(device: &IMMDevice) -> windows::core::Result<Option<IAudioClient2>> {
    if !declares_raw(device) {
        return Ok(None);
    }
    // SAFETY: 在声明支持 RAW 的同一设备上激活，不传激活参数。
    let client: IAudioClient2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
    let properties = AudioClientProperties {
        cbSize: size_of::<AudioClientProperties>() as u32,
        Options: AUDCLNT_STREAMOPTIONS_RAW,
        ..Default::default()
    };
    // SAFETY: 结构大小匹配，客户端尚未初始化。
    match unsafe { client.SetClientProperties(&raw const properties) } {
        Ok(()) => Ok(Some(client)),
        Err(e) if e.code() == AUDCLNT_E_RAW_MODE_UNSUPPORTED => Ok(None),
        Err(e) => Err(e),
    }
}

fn declares_raw(device: &IMMDevice) -> bool {
    // SAFETY: 设备有效；属性存储以只读打开，键为常量。
    let value = unsafe {
        device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Devices_AudioDevice_RawProcessingSupported))
    };
    value.is_ok_and(|value| bool::try_from(&value).unwrap_or(false))
}

#[derive(Debug, thiserror::Error)]
pub enum PlayerError {
    #[error("the endpoint does not support raw playback")]
    RawUnsupported,
    #[error("the shared-mode mix format is not 32-bit float")]
    Format,
    #[error("the playback thread exited before it started")]
    Exited,
    #[error("spawn the playback thread: {0}")]
    Spawn(#[from] std::io::Error),
    #[error(transparent)]
    Os(#[from] windows::core::Error),
}

impl PlayerError {
    fn from_raw_request(error: windows::core::Error) -> Self {
        if error.code() == AUDCLNT_E_RAW_MODE_UNSUPPORTED {
            Self::RawUnsupported
        } else {
            Self::Os(error)
        }
    }
}

/// 投递立体声（帧交错）的句柄。投递从不等待，播放线程跟不上或已停止时丢弃。
#[derive(Clone)]
pub struct PlayerFeed(SyncSender<Vec<f32>>);

impl PlayerFeed {
    pub fn push(&self, stereo: Vec<f32>) {
        let _ = self.0.try_send(stereo);
    }
}

pub struct Player {
    feed: PlayerFeed,
    rate: u32,
    failure: Arc<OnceLock<windows::core::Error>>,
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    pub fn start(endpoint: EndpointId, name: &str) -> Result<Self, PlayerError> {
        let stop = Arc::new(event()?);
        let (feed, chunks) = mpsc::sync_channel(FEED_CHUNKS);
        let (ready, started) = mpsc::channel();
        let failure = Arc::new(OnceLock::new());
        let thread = thread::Builder::new()
            .name("wavesprig-preview".into())
            .spawn({
                let failure = Arc::clone(&failure);
                let stop = Arc::clone(&stop);
                let name = HSTRING::from(name);
                move || run(endpoint, &name, &stop, &chunks, &ready, &failure)
            })?;
        let mut player = Self {
            feed: PlayerFeed(feed),
            rate: 0,
            failure,
            stop,
            thread: Some(thread),
        };
        player.rate = started.recv().map_err(|_| PlayerError::Exited)??;
        Ok(player)
    }

    /// 设备的混音采样率；投递的数据须是这个采样率。
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn feed(&self) -> PlayerFeed {
        self.feed.clone()
    }

    pub fn failure(&self) -> Option<windows::core::Error> {
        self.failure.get().cloned()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: 事件由本对象持有，播放线程退出前一直有效。
        _ = unsafe { SetEvent(HANDLE(self.stop.as_raw_handle())) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn event() -> windows::core::Result<OwnedHandle> {
    // SAFETY: 成功创建的事件句柄归调用方所有，由 CloseHandle 关闭。
    unsafe {
        Ok(OwnedHandle::from_raw_handle(
            CreateEventW(None, false, false, None)?.0,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeviceFormat {
    rate: u32,
    channels: usize,
}

impl DeviceFormat {
    /// # Safety
    /// `mix` 指向有效的格式，其后还有 `cbSize` 字节可读。
    unsafe fn parse(mix: *const WAVEFORMATEX) -> Option<Self> {
        // SAFETY: 由调用方保证；结构按 1 字节对齐。
        let format = unsafe { *mix };
        let float = match u32::from(format.wFormatTag) {
            WAVE_FORMAT_IEEE_FLOAT => true,
            WAVE_FORMAT_EXTENSIBLE if format.cbSize >= 22 => {
                // SAFETY: cbSize 表明其后有完整的扩展字段。
                let subtype = unsafe { (*mix.cast::<WAVEFORMATEXTENSIBLE>()).SubFormat };
                subtype == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
            }
            _ => false,
        };
        (float && format.wBitsPerSample == 32 && format.nChannels > 0 && format.nSamplesPerSec > 0)
            .then_some(Self {
                rate: format.nSamplesPerSec,
                channels: format.nChannels.into(),
            })
    }
}

struct Queue {
    samples: VecDeque<[f32; 2]>,
    start: usize,
    max: usize,
    primed: bool,
}

impl Queue {
    fn new(rate: u32) -> Self {
        let frames = |ms: u32| (u64::from(rate) * u64::from(ms) / 1000) as usize;
        Self {
            samples: VecDeque::with_capacity(frames(MAX_MS) + 512),
            start: frames(START_MS),
            max: frames(MAX_MS),
            primed: false,
        }
    }

    fn push(&mut self, stereo: &[f32]) {
        self.samples.extend(stereo.as_chunks::<2>().0);
        if self.samples.len() > self.max {
            self.samples.retain_back(self.start);
        }
    }

    fn render<'a>(&mut self, buffer: &'a mut [MaybeUninit<f32>], channels: usize) -> &'a mut [f32] {
        buffer.fill(MaybeUninit::new(0.0));
        // SAFETY: 已用静音初始化整个 WASAPI 缓冲区。
        let out = unsafe { buffer.assume_init_mut() };
        if !self.primed {
            if self.samples.len() < self.start.max(1) {
                return out;
            }
            self.primed = true;
        }
        for frame in out.chunks_exact_mut(channels) {
            let Some([left, right]) = self.samples.pop_front() else {
                self.primed = false;
                break;
            };
            match frame {
                [mono] => *mono = f32::midpoint(left, right),
                // FL、FR 是掩码的最低两位；缺少任一时也按前两个声道播放。
                [fl, fr, ..] => [*fl, *fr] = [left, right],
                [] => unreachable!("chunks_exact_mut 不会产生空帧"),
            }
        }
        out
    }
}

type Started = mpsc::Sender<Result<u32, PlayerError>>;

fn run(
    endpoint: EndpointId,
    name: &HSTRING,
    stop: &OwnedHandle,
    chunks: &Receiver<Vec<f32>>,
    ready: &Started,
    failure: &OnceLock<windows::core::Error>,
) {
    let _mmcss = Mmcss::join(h!("Playback"));
    let device = match Device::open(endpoint, name) {
        Ok(device) => device,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(device.format.rate));
    if let Err(e) = device.play(stop, chunks) {
        _ = failure.set(e);
    }
    // SAFETY: 客户端有效；停止失败（设备已失效）无须处理。
    _ = unsafe { device.client.Stop() };
}

struct Device {
    client: IAudioClient2,
    render: IAudioRenderClient,
    event: OwnedHandle,
    format: DeviceFormat,
    buffer: u32,
}

impl Device {
    fn open(endpoint: EndpointId, name: &HSTRING) -> Result<Self, PlayerError> {
        let endpoints = Endpoints::new()?;
        let client =
            raw_client(&endpoints.device(endpoint)?)?.ok_or(PlayerError::RawUnsupported)?;
        // SAFETY: 混音格式由系统以 CoTaskMemAlloc 分配，长度与其声明一致，用完释放。
        let format = unsafe {
            let mix = client.GetMixFormat()?;
            let result = match DeviceFormat::parse(mix) {
                Some(format) => client
                    .Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
                        BUFFER_HNS,
                        0,
                        mix,
                        Some(&RAW_PREVIEW_SESSION),
                    )
                    .map(|()| format)
                    .map_err(PlayerError::from_raw_request),
                None => Err(PlayerError::Format),
            };
            CoTaskMemFree(Some(mix.cast()));
            result?
        };
        let event = event()?;
        // SAFETY: 客户端已初始化；事件在客户端释放前一直有效（同属本结构体，字段按声明顺序释放）。
        let (render, buffer) = unsafe {
            client.SetEventHandle(HANDLE(event.as_raw_handle()))?;
            let session: IAudioSessionControl = client.GetService()?;
            // 标记失败时不能启动，否则扫描器会把绕过分流点的试听当作候选来源。
            session.SetGroupingParam(&RAW_PREVIEW_SESSION, std::ptr::null())?;
            _ = session.SetDisplayName(name, std::ptr::null());
            let render: IAudioRenderClient = client.GetService()?;
            let buffer = client.GetBufferSize()?;
            // 先以静音填满缓冲区再启动，避免启动瞬间欠载。
            render.GetBuffer(buffer)?;
            render.ReleaseBuffer(buffer, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            client.Start()?;
            (render, buffer)
        };
        Ok(Self {
            client,
            render,
            event,
            format,
            buffer,
        })
    }

    fn play(&self, stop: &OwnedHandle, chunks: &Receiver<Vec<f32>>) -> windows::core::Result<()> {
        let channels = self.format.channels;
        let mut queue = Queue::new(self.format.rate);
        let handles = [
            HANDLE(stop.as_raw_handle()),
            HANDLE(self.event.as_raw_handle()),
        ];
        loop {
            // SAFETY: 两个事件句柄在等待期间都有效。
            let woke = unsafe { WaitForMultipleObjects(&handles, false, WAIT_MS) };
            match woke {
                WAIT_OBJECT_0 => return Ok(()),
                WAIT_FAILED => return Err(windows::core::Error::from_thread()),
                _ => {}
            }
            for chunk in chunks.try_iter() {
                queue.push(&chunk);
            }
            // SAFETY: 客户端与渲染接口有效；写入的帧数不超过取得的缓冲区。
            unsafe {
                let frames = self.buffer - self.client.GetCurrentPadding()?;
                if frames == 0 {
                    continue;
                }
                #[expect(clippy::cast_ptr_alignment, reason = "构造 f32 切片前检查缓冲区对齐")]
                let data = self.render.GetBuffer(frames)?.cast::<MaybeUninit<f32>>();
                if data.is_null() || !data.is_aligned() {
                    self.render.ReleaseBuffer(0, 0)?;
                    return Err(E_UNEXPECTED.into());
                }
                let out = std::slice::from_raw_parts_mut(data, frames as usize * channels);
                queue.render(out, channels);
                self.render.ReleaseBuffer(frames, 0)?;
            }
        }
    }
}

#[cfg(test)]
mod tests;
