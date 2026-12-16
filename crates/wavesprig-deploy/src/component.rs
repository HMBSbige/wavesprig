use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wavesprig_core::apo;

use crate::key::format_clsid;

pub use wavesprig_core::apo::{APO_CLSID, proxy_clsid};

pub const IID_AUDIO_PROCESSING_OBJECT: Uuid = uuid::uuid!("fd7f2b29-24d0-4b5c-b177-592c39f9ca10");

/// `AudioEngine\AudioProcessingObjects\{clsid}` 下的音频引擎属性。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApoProperties {
    pub friendly_name: String,
    pub copyright: String,
    pub major_version: u32,
    pub minor_version: u32,
    pub flags: u32,
    pub min_input_connections: u32,
    pub max_input_connections: u32,
    pub min_output_connections: u32,
    pub max_output_connections: u32,
    pub max_instances: u32,
    pub interfaces: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentRegistration {
    pub clsid: Uuid,
    pub server_path: String,
    pub threading_model: String,
    /// 代理托管的原效果；基础 CLSID 为 `None`。
    pub hosts: Option<Uuid>,
    pub properties: ApoProperties,
}

impl ComponentRegistration {
    /// 基础 CLSID 指向 `server_path` 的注册，与 APO 直通实例的 `GetRegistrationProperties` 一致。
    pub fn wavesprig(server_path: impl Into<String>) -> Self {
        Self {
            clsid: APO_CLSID,
            server_path: server_path.into(),
            threading_model: "Both".into(),
            hosts: None,
            properties: ApoProperties {
                friendly_name: apo::APO_FRIENDLY_NAME.into(),
                copyright: apo::APO_COPYRIGHT.into(),
                major_version: apo::APO_MAJOR_VERSION,
                minor_version: apo::APO_MINOR_VERSION,
                flags: apo::APO_FLAGS,
                min_input_connections: 1,
                max_input_connections: 1,
                min_output_connections: 1,
                max_output_connections: 1,
                max_instances: u32::MAX,
                interfaces: vec![IID_AUDIO_PROCESSING_OBJECT],
            },
        }
    }

    pub fn proxy(server_path: impl Into<String>, hosted: Uuid, original: &ApoProperties) -> Self {
        let name = match original.friendly_name.as_str() {
            "" => &format_clsid(hosted),
            name => name,
        };
        let properties = ApoProperties {
            friendly_name: format!("{} hosting {name}", apo::APO_FRIENDLY_NAME),
            ..original.clone()
        };
        Self {
            clsid: proxy_clsid(hosted),
            server_path: server_path.into(),
            threading_model: "Both".into(),
            hosts: Some(hosted),
            properties,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApoRegistration {
    /// `InprocServer32` 的路径，已展开环境变量。
    pub server_path: String,
    /// 路径是绝对路径且文件存在。
    pub server_present: bool,
    pub properties: Option<ApoProperties>,
    pub hosts: Option<Uuid>,
}

impl ApoRegistration {
    pub(crate) fn hostable(&self) -> Option<&ApoProperties> {
        self.properties.as_ref().filter(|_| self.server_present)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_copies_the_original_properties_and_names_the_relationship() {
        let hosted = uuid::uuid!("12345678-9abc-4def-8123-456789abcdef");
        let original = ApoProperties {
            friendly_name: "Vendor SFX".into(),
            copyright: "Copyright (c) Vendor".into(),
            flags: 4,
            interfaces: vec![uuid::uuid!("7ddae649-c908-4609-aef4-8e68f977ffc0")],
            ..ComponentRegistration::wavesprig("").properties
        };
        let proxy = ComponentRegistration::proxy(r"C:\x.dll", hosted, &original);
        assert_eq!(
            proxy.clsid,
            uuid::uuid!("79e72d0c-041a-58f1-a4b7-38f708f9c1bc")
        );
        assert_eq!(proxy.hosts, Some(hosted));
        assert_eq!(
            proxy.properties,
            ApoProperties {
                friendly_name: "WaveSprig Tap hosting Vendor SFX".into(),
                ..original.clone()
            }
        );
        let unnamed = ApoProperties {
            friendly_name: String::new(),
            ..original
        };
        assert_eq!(
            ComponentRegistration::proxy("", hosted, &unnamed)
                .properties
                .friendly_name,
            "WaveSprig Tap hosting {12345678-9ABC-4DEF-8123-456789ABCDEF}"
        );
    }
}
