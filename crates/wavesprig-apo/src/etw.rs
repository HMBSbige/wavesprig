//! 只在控制路径写 TraceLogging。注册时不设回调，避免 ETW 调入已卸载的 DLL。

use std::sync::{Mutex, PoisonError};

use wavesprig_core::EndpointId;
use windows::{
    Win32::System::Diagnostics::Etw::{
        EVENT_DATA_DESCRIPTOR, EVENT_DATA_DESCRIPTOR_0, EVENT_DATA_DESCRIPTOR_TYPE_EVENT_METADATA,
        EVENT_DATA_DESCRIPTOR_TYPE_PROVIDER_METADATA, EVENT_DESCRIPTOR, EventRegister,
        EventUnregister, EventWriteTransfer, REGHANDLE,
    },
    core::{GUID, HRESULT},
};

const PROVIDER_NAME: &str = "WaveSprig.Apo";
const PROVIDER_ID: GUID = GUID::from_u128(0x9656817c_25ce_599b_0f2a_ff256fb062fa);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Level {
    Error = 2,
    Warning = 3,
    Info = 4,
}

/// TraceLogging 事件统一走的通道（`WINEVENT_CHANNEL_TRACELOGGING`）。
const CHANNEL: u8 = 11;
/// 以 NUL 结尾的 8 位字符串，后跟输出类型字节。
const IN_STRING: u8 = 2 | 0x80;
const OUT_UTF8: u8 = 35;
const IN_HEX32: u8 = 20;

/// 已注册的句柄；0 表示未注册。
static HANDLE: Mutex<i64> = Mutex::new(0);

pub(crate) fn write(
    level: Level,
    name: &str,
    endpoint: Option<EndpointId>,
    hresult: HRESULT,
    detail: &str,
) {
    let mut handle = HANDLE.lock().unwrap_or_else(PoisonError::into_inner);
    if *handle == 0 {
        let mut registered = REGHANDLE::default();
        // SAFETY: GUID 与输出指针有效；不注册回调。
        if unsafe { EventRegister(&PROVIDER_ID, None, None, &raw mut registered) } != 0 {
            return;
        }
        *handle = registered.0;
    }
    let provider = provider_metadata();
    let event = event_metadata(name);
    let endpoint = endpoint.map_or_else(|| String::from("\0"), |e| format!("{e}\0"));
    let detail = c_string(detail);
    let hresult = hresult.0.to_le_bytes();
    let descriptors = [
        descriptor(&provider, EVENT_DATA_DESCRIPTOR_TYPE_PROVIDER_METADATA),
        descriptor(&event, EVENT_DATA_DESCRIPTOR_TYPE_EVENT_METADATA),
        descriptor(endpoint.as_bytes(), 0),
        descriptor(&hresult, 0),
        descriptor(&detail, 0),
    ];
    let header = EVENT_DESCRIPTOR {
        Channel: CHANNEL,
        Level: level as u8,
        ..Default::default()
    };
    // SAFETY: 描述符指向的缓冲在调用期间有效；写入失败（如缓冲满）只丢这一条。
    unsafe {
        EventWriteTransfer(
            REGHANDLE(*handle),
            &raw const header,
            None,
            None,
            Some(&descriptors),
        )
    };
}

pub(crate) fn unregister() {
    let mut handle = HANDLE.lock().unwrap_or_else(PoisonError::into_inner);
    if *handle != 0 {
        // SAFETY: 句柄来自 EventRegister，只注销一次。
        unsafe { EventUnregister(REGHANDLE(*handle)) };
        *handle = 0;
    }
}

fn provider_metadata() -> Vec<u8> {
    sized(|meta| meta.extend_from_slice(&c_string(PROVIDER_NAME)))
}

fn event_metadata(name: &str) -> Vec<u8> {
    sized(|meta| {
        // 无事件标签。
        meta.push(0);
        meta.extend_from_slice(&c_string(name));
        for (field, ty) in [
            ("Endpoint", &[IN_STRING, OUT_UTF8][..]),
            ("HResult", &[IN_HEX32]),
            ("Detail", &[IN_STRING, OUT_UTF8]),
        ] {
            meta.extend_from_slice(&c_string(field));
            meta.extend_from_slice(ty);
        }
    })
}

/// 以 16 位总长度（含自身）开头的元数据块。
fn sized(fill: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut meta = vec![0; 2];
    fill(&mut meta);
    let len = u16::try_from(meta.len()).unwrap_or(u16::MAX);
    #[expect(
        clippy::indexing_slicing,
        reason = "已预留两字节长度字段，两个填充函数只追加数据"
    )]
    meta[..2].copy_from_slice(&len.to_le_bytes());
    meta
}

/// UTF-8 加 NUL；内嵌的 NUL 处截断。
fn c_string(text: &str) -> Vec<u8> {
    let mut bytes = text
        .split_once('\0')
        .map_or(text, |(s, _)| s)
        .as_bytes()
        .to_vec();
    bytes.push(0);
    bytes
}

fn descriptor(data: &[u8], kind: u32) -> EVENT_DATA_DESCRIPTOR {
    EVENT_DATA_DESCRIPTOR {
        Ptr: data.as_ptr().addr() as u64,
        Size: data.len() as u32,
        Anonymous: EVENT_DATA_DESCRIPTOR_0 { Reserved: kind },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_tracelogging_metadata() {
        assert_eq!(provider_metadata(), b"\x10\x00WaveSprig.Apo\0");
        let mut expected = vec![0, 0, 0];
        expected.extend_from_slice(b"Test\0Endpoint\0\x82\x23HResult\0\x14Detail\0\x82\x23");
        expected[0] = expected.len() as u8;
        assert_eq!(event_metadata("Test"), expected);
        assert_eq!(c_string("a\0b"), b"a\0");
    }

    #[test]
    fn writes_without_listener_and_reregisters() {
        write(Level::Info, "Test", None, HRESULT(0), "no listener");
        unregister();
        unregister();
        write(Level::Info, "Test", None, HRESULT(0), "registered again");
    }
}
