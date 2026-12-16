//! 部署写入的注册属性须与 APO 的 GetRegistrationProperties 一致。

use uuid::{Uuid, uuid};

pub const APO_CLSID: Uuid = uuid!("cc6e6db1-09d1-4c3f-a9bf-dd5f3889bcd0");
pub const APO_FRIENDLY_NAME: &str = "WaveSprig Tap";
pub const APO_COPYRIGHT: &str = "WaveSprig";
pub const APO_MAJOR_VERSION: u32 = 1;
pub const APO_MINOR_VERSION: u32 = 0;
/// APO_FLAG_INPLACE | APO_FLAG_DEFAULT：同格式，可共用输入输出缓冲区。
pub const APO_FLAGS: u32 = 0x0000_000f;

pub const APO_DLL_NAME: &str = "wavesprig_apo.dll";

/// 部署状态键（`HKLM`，仅管理员可写）。
pub const STATE_KEY: &str = r"SOFTWARE\WaveSprig";
/// 端点的 ReaderSid 决定共享段的读权限。
pub const READERS_SUBKEY: &str = "Endpoints";
pub const READER_SID: &str = "ReaderSid";

pub const CLSID_KEY: &str = r"SOFTWARE\Classes\CLSID";
/// 代理类键上原效果的 CLSID（REG_SZ，带花括号）。
pub const HOSTS_VALUE: &str = "Hosts";
/// 驱动包可把 APO 注册在设备类实例下，而非全局 Classes 下。
pub const APO_DEVICE_CLASS_KEY: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{5989fce8-9cd0-467d-8a6a-5419e31529d4}";

/// 代理 CLSID 以原效果 GUID 的网络字节序为名，不能使用 Windows GUID 的内存布局。
pub fn proxy_clsid(hosted: Uuid) -> Uuid {
    Uuid::new_v5(&APO_CLSID, hosted.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_clsid_is_uuid_v5_under_the_apo_clsid() {
        assert_eq!(
            proxy_clsid(uuid!("12345678-9abc-4def-8123-456789abcdef")),
            uuid!("79e72d0c-041a-58f1-a4b7-38f708f9c1bc")
        );
        assert_eq!(
            proxy_clsid(Uuid::nil()),
            uuid!("f0ab58c3-8e9a-50c5-9bb0-5e944e51dd23")
        );
    }
}
