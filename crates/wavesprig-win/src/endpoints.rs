//! 进程保持 MTA，未初始化 COM 的线程也能访问播放端点。

use std::sync::OnceLock;

use wavesprig_core::{ChannelMask, EndpointId, EndpointState, StreamFormat};
use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, PROPERTYKEY};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
    IAudioMeterInformation,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED,
    DEVICE_STATE_NOTPRESENT, DEVICE_STATE_UNPLUGGED, DEVICE_STATEMASK_ALL, EDataFlow, ERole,
    IMMDevice, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
    MMDeviceEnumerator, PKEY_AudioEngine_DeviceFormat, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};
use windows::Win32::System::Variant::{VT_BLOB, VT_LPWSTR};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{HSTRING, PCWSTR, implement};

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;

fn ensure_mta() -> windows::core::Result<()> {
    static MTA: OnceLock<windows::core::Result<()>> = OnceLock::new();
    MTA.get_or_init(windows::core::init_mta).clone()
}

fn endpoint_state(state: DEVICE_STATE) -> Option<EndpointState> {
    Some(match state {
        DEVICE_STATE_ACTIVE => EndpointState::Active,
        DEVICE_STATE_DISABLED => EndpointState::Disabled,
        DEVICE_STATE_NOTPRESENT => EndpointState::NotPresent,
        DEVICE_STATE_UNPLUGGED => EndpointState::Unplugged,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointInfo {
    pub id: EndpointId,
    pub friendly_name: String,
    /// 设备接口名，如“USB Gaming Headset”。
    pub device_name: String,
    pub state: EndpointState,
    /// 是否为控制台角色的默认播放端点，查询失败时为 `false`。
    pub is_default: bool,
    /// 共享模式混音格式的采样率与声道布局；样本在混音器中总是 float32。
    pub mix_format: Option<StreamFormat>,
}

/// 主音量实际施加的电平。滑块标量与 dB 之间是非线性的音频锥度曲线，衰减以 dB 为准。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumeLevel {
    pub db: f32,
    /// 可调范围的上限，通常为 0 dB，个别设备可以增益。
    pub max_db: f32,
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndpointEvent {
    Added(EndpointId),
    Removed(EndpointId),
    StateChanged(EndpointId, Option<EndpointState>),
    DefaultChanged(Option<EndpointId>),
    PropertyChanged(EndpointId, PROPERTYKEY),
}

pub struct Endpoints {
    enumerator: IMMDeviceEnumerator,
}

impl Endpoints {
    pub fn new() -> windows::core::Result<Self> {
        ensure_mta()?;
        // SAFETY: MTA 已保持；按系统注册的 CLSID 创建枚举器。
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        Ok(Self { enumerator })
    }

    pub fn list(&self) -> windows::core::Result<Vec<EndpointInfo>> {
        let default = self.default_endpoint().unwrap_or_default();
        // SAFETY: 枚举器有效；集合中的设备由集合持有引用。
        unsafe {
            let collection = self
                .enumerator
                .EnumAudioEndpoints(eRender, DEVICE_STATE(DEVICE_STATEMASK_ALL))?;
            (0..collection.GetCount()?)
                .filter_map(|i| {
                    collection
                        .Item(i)
                        .and_then(|device| describe(&device, default))
                        .transpose()
                })
                .collect()
        }
    }

    pub fn info(&self, id: EndpointId) -> windows::core::Result<Option<EndpointInfo>> {
        describe(
            &self.device(id)?,
            self.default_endpoint().unwrap_or_default(),
        )
    }

    pub fn meter(&self, id: EndpointId) -> windows::core::Result<PeakMeter> {
        Ok(PeakMeter(self.activate(id)?))
    }

    pub fn watch(
        &self,
        callback: impl Fn(EndpointEvent) + Send + Sync + 'static,
    ) -> windows::core::Result<EndpointWatcher> {
        let client: IMMNotificationClient = NotificationClient {
            callback: Box::new(callback),
        }
        .into();
        // SAFETY: 枚举器与回调对象有效；回调在 Drop 中注销。
        unsafe {
            self.enumerator
                .RegisterEndpointNotificationCallback(&client)?;
        }
        Ok(EndpointWatcher {
            enumerator: self.enumerator.clone(),
            client,
        })
    }

    pub fn watch_volume(
        &self,
        id: EndpointId,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> windows::core::Result<VolumeWatcher> {
        let volume = self.activate::<IAudioEndpointVolume>(id)?;
        let client: IAudioEndpointVolumeCallback = VolumeCallback {
            callback: Box::new(callback),
        }
        .into();
        // SAFETY: 接口与回调对象有效；回调在 Drop 中注销。
        unsafe { volume.RegisterControlChangeNotify(&client)? };
        Ok(VolumeWatcher { volume, client })
    }

    pub(crate) fn device(&self, id: EndpointId) -> windows::core::Result<IMMDevice> {
        // SAFETY: 设备 ID 为以 NUL 结尾的宽字符串。
        unsafe { self.enumerator.GetDevice(&HSTRING::from(id.mmdevice_id())) }
    }

    pub(crate) fn activate<T: windows::core::Interface>(
        &self,
        id: EndpointId,
    ) -> windows::core::Result<T> {
        // SAFETY: 设备有效；不传激活参数。
        unsafe { self.device(id)?.Activate(CLSCTX_ALL, None) }
    }

    pub fn default_endpoint(&self) -> windows::core::Result<Option<EndpointId>> {
        // SAFETY: 枚举器有效。
        match unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) } {
            Ok(device) => Ok(endpoint_id(&device)),
            // 没有默认端点时返回 E_NOTFOUND，即 HRESULT 形式的 ERROR_NOT_FOUND。
            Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(None),
            Err(e) => Err(e),
        }
    }
}

fn endpoint_id(device: &IMMDevice) -> Option<EndpointId> {
    // SAFETY: GetId 转交 COM 分配的设备 ID。
    unsafe { crate::take_com_string(device.GetId().ok()?) }
        .ok()?
        .parse()
        .ok()
}

/// 未连接或已移除的端点可能读不到部分属性，此时相应字段留空。
fn describe(
    device: &IMMDevice,
    default: Option<EndpointId>,
) -> windows::core::Result<Option<EndpointInfo>> {
    let Some(id) = endpoint_id(device) else {
        return Ok(None);
    };
    // SAFETY: 设备有效；属性存储以只读打开。
    let (state, store) = unsafe { (device.GetState()?, device.OpenPropertyStore(STGM_READ).ok()) };
    let Some(state) = endpoint_state(state) else {
        return Ok(None);
    };
    let string = |key| {
        store
            .as_ref()
            .and_then(|s| string_property(s, key))
            .unwrap_or_default()
    };
    Ok(Some(EndpointInfo {
        id,
        friendly_name: string(&PKEY_Device_FriendlyName),
        device_name: string(&PKEY_DeviceInterface_FriendlyName),
        state,
        is_default: default == Some(id),
        mix_format: store.as_ref().and_then(mix_format),
    }))
}

fn string_property(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: 属性存储和键有效。
    let value = unsafe { store.GetValue(key) }.ok()?;
    if value.vt() != VT_LPWSTR {
        return None;
    }
    // SAFETY: VT_LPWSTR 的非空指针在 value 存活期间指向 NUL 结尾的宽字符串。
    unsafe {
        let text = value.Anonymous.Anonymous.Anonymous.pwszVal;
        if text.is_null() {
            return None;
        }
        text.to_string().ok()
    }
}

fn mix_format(store: &IPropertyStore) -> Option<StreamFormat> {
    // SAFETY: 属性存储有效，键为常量。
    let value = unsafe { store.GetValue(&PKEY_AudioEngine_DeviceFormat) }.ok()?;
    if value.vt() != VT_BLOB {
        return None;
    }
    // SAFETY: VT_BLOB 的非空数据在 value 存活期间可读 cbSize 字节。
    unsafe {
        let blob = value.Anonymous.Anonymous.Anonymous.blob;
        if blob.pBlobData.is_null() {
            return None;
        }
        parse_wave_format(std::slice::from_raw_parts(
            blob.pBlobData,
            blob.cbSize as usize,
        ))
    }
}

fn parse_wave_format(bytes: &[u8]) -> Option<StreamFormat> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let tag = u16_at(0)?;
    let channels = u16_at(2)?;
    let rate = u32_at(4)?;
    let extra = u16_at(16)?;
    let mask = if tag == WAVE_FORMAT_EXTENSIBLE && extra >= 22 {
        u32_at(20)?
    } else {
        0
    };
    StreamFormat::new(rate, channels.into(), ChannelMask::from_bits_truncate(mask)).ok()
}

pub struct PeakMeter(IAudioMeterInformation);

impl PeakMeter {
    /// 最近一个周期的峰值，0..=1。
    pub fn peak(&self) -> windows::core::Result<f32> {
        // SAFETY: 接口有效。
        unsafe { self.0.GetPeakValue() }
    }
}

#[implement(IMMNotificationClient)]
struct NotificationClient {
    callback: Box<dyn Fn(EndpointEvent) + Send + Sync>,
}

fn parse_device(id: PCWSTR) -> Option<EndpointId> {
    if id.is_null() {
        return None;
    }
    // SAFETY: 系统传入的非空 ID 以 NUL 结尾。
    unsafe { id.to_string() }.ok()?.parse().ok()
}

impl IMMNotificationClient_Impl for NotificationClient_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, state: DEVICE_STATE) -> windows::core::Result<()> {
        if let Some(id) = parse_device(*id) {
            (self.callback)(EndpointEvent::StateChanged(id, endpoint_state(state)));
        }
        Ok(())
    }

    fn OnDeviceAdded(&self, id: &PCWSTR) -> windows::core::Result<()> {
        if let Some(id) = parse_device(*id) {
            (self.callback)(EndpointEvent::Added(id));
        }
        Ok(())
    }

    fn OnDeviceRemoved(&self, id: &PCWSTR) -> windows::core::Result<()> {
        if let Some(id) = parse_device(*id) {
            (self.callback)(EndpointEvent::Removed(id));
        }
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        id: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && role == eConsole {
            (self.callback)(EndpointEvent::DefaultChanged(parse_device(*id)));
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, id: &PCWSTR, key: &PROPERTYKEY) -> windows::core::Result<()> {
        if let Some(id) = parse_device(*id) {
            (self.callback)(EndpointEvent::PropertyChanged(id, *key));
        }
        Ok(())
    }
}

pub struct EndpointWatcher {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl Drop for EndpointWatcher {
    fn drop(&mut self) {
        // SAFETY: 注销本对象注册的同一回调。
        _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.client)
        };
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback {
    callback: Box<dyn Fn() + Send + Sync>,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        if !data.is_null() {
            (self.callback)();
        }
        Ok(())
    }
}

pub struct VolumeWatcher {
    volume: IAudioEndpointVolume,
    client: IAudioEndpointVolumeCallback,
}

impl VolumeWatcher {
    /// 当前电平。端点失效后返回错误，需重新订阅。
    pub fn level(&self) -> windows::core::Result<VolumeLevel> {
        let (mut min_db, mut max_db, mut step_db) = (0.0, 0.0, 0.0);
        // SAFETY: 接口有效，只读查询，输出指针有效。
        unsafe {
            self.volume
                .GetVolumeRange(&raw mut min_db, &raw mut max_db, &raw mut step_db)?;
            Ok(VolumeLevel {
                db: self.volume.GetMasterVolumeLevel()?,
                max_db,
                muted: self.volume.GetMute()?.as_bool(),
            })
        }
    }
}

impl Drop for VolumeWatcher {
    fn drop(&mut self) {
        // SAFETY: 注销本对象注册的同一回调。
        _ = unsafe { self.volume.UnregisterControlChangeNotify(&self.client) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_format_extensible_mask_is_used() {
        let mut bytes = vec![0u8; 40];
        bytes[0..2].copy_from_slice(&0xfffeu16.to_le_bytes());
        bytes[2..4].copy_from_slice(&6u16.to_le_bytes());
        bytes[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        bytes[16..18].copy_from_slice(&22u16.to_le_bytes());
        bytes[20..24].copy_from_slice(&0x3fu32.to_le_bytes());
        let format = parse_wave_format(&bytes).unwrap();
        assert_eq!((format.sample_rate(), format.channels()), (48_000, 6));
        assert_eq!(format.mask().bits(), 0x3f);

        bytes[0..2].copy_from_slice(&1u16.to_le_bytes());
        bytes[16..18].copy_from_slice(&0u16.to_le_bytes());
        let format = parse_wave_format(&bytes[..18]).unwrap();
        assert_eq!(format.mask(), ChannelMask::default_for(6));
        assert_eq!(parse_wave_format(&bytes[..10]), None);
    }
}
