use std::path::Path;

use uuid::Uuid;
use wavesprig_core::apo::HOSTS_VALUE;
use wavesprig_deploy::ports::{ComponentRegistry, PortError};
use wavesprig_deploy::{
    ApoProperties, ApoRegistration, ComponentRegistration, format_clsid, parse_clsid,
};
use wavesprig_registration::{device_class_server, server_path};
use windows::Win32::System::Registry::{KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_SET_VALUE};
use windows_registry::Key;

use crate::error::port_error;
use crate::registry::{DELETE, Hive, RegistryLayout, absent_as_none, create, open_optional};

pub struct RegistryComponentRegistry {
    hive: Hive,
    classes: Site,
    device_class: String,
}

struct Site {
    clsid: String,
    apo: String,
}

impl Site {
    fn classes(classes: &str) -> Self {
        Self {
            clsid: format!(r"{classes}\CLSID"),
            apo: format!(r"{classes}\AudioEngine\AudioProcessingObjects"),
        }
    }

    /// APO 设备类的实例键：音频引擎属性与 `Classes` 并列。
    fn device_class_instance(instance: &str) -> Self {
        Self {
            clsid: format!(r"{instance}\Classes\CLSID"),
            apo: format!(r"{instance}\AudioEngine\AudioProcessingObjects"),
        }
    }

    fn class(&self, name: &str) -> String {
        format!(r"{}\{name}", self.clsid)
    }

    fn server(&self, name: &str) -> String {
        format!(r"{}\{name}\InprocServer32", self.clsid)
    }

    fn properties(&self, name: &str) -> String {
        format!(r"{}\{name}", self.apo)
    }
}

const INTERFACE_PREFIX: &str = "APOInterface";

impl RegistryComponentRegistry {
    pub fn new(layout: &RegistryLayout) -> Self {
        Self {
            hive: layout.hive,
            classes: Site::classes(&layout.classes),
            device_class: layout.device_class.clone(),
        }
    }

    fn register(&self, name: &str, r: &ComponentRegistration) -> windows_registry::Result<()> {
        let p = &r.properties;
        let apo = create(
            self.hive,
            &self.classes.properties(name),
            KEY_SET_VALUE | KEY_QUERY_VALUE,
        )?;
        apo.set_string("FriendlyName", &p.friendly_name)?;
        apo.set_string("Copyright", &p.copyright)?;
        for (value, number) in [
            ("MajorVersion", p.major_version),
            ("MinorVersion", p.minor_version),
            ("Flags", p.flags),
            ("MinInputConnections", p.min_input_connections),
            ("MaxInputConnections", p.max_input_connections),
            ("MinOutputConnections", p.min_output_connections),
            ("MaxOutputConnections", p.max_output_connections),
            ("MaxInstances", p.max_instances),
            ("NumAPOInterfaces", p.interfaces.len() as u32),
        ] {
            apo.set_u32(value, number)?;
        }
        for (i, interface) in p.interfaces.iter().enumerate() {
            apo.set_string(format!("{INTERFACE_PREFIX}{i}"), format_clsid(*interface))?;
        }
        let stale: Vec<String> = apo
            .values()?
            .map(|(value, _)| value)
            .filter(|value| {
                value
                    .strip_prefix(INTERFACE_PREFIX)
                    .and_then(|i| i.parse::<usize>().ok())
                    .is_some_and(|i| i >= p.interfaces.len())
            })
            .collect();
        for value in stale {
            apo.remove_value(value)?;
        }

        let class = create(self.hive, &self.classes.class(name), KEY_SET_VALUE)?;
        class.set_string("", &p.friendly_name)?;
        match r.hosts {
            Some(hosted) => class.set_string(HOSTS_VALUE, format_clsid(hosted))?,
            None => _ = absent_as_none(class.remove_value(HOSTS_VALUE))?,
        }
        // 服务器路径最后写入：它出现时注册的其余部分已经齐全。
        let server = create(self.hive, &self.classes.server(name), KEY_SET_VALUE)?;
        server.set_string("ThreadingModel", &r.threading_model)?;
        server.set_expand_string("", &r.server_path)
    }

    fn unregister(&self, name: &str) -> windows_registry::Result<()> {
        for parent in [&self.classes.clsid, &self.classes.apo] {
            if let Some(key) = open_optional(
                self.hive,
                parent,
                DELETE | KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
            )? {
                absent_as_none(key.remove_tree(name))?;
            }
        }
        Ok(())
    }

    fn open(&self, path: &str) -> windows_registry::Result<Option<Key>> {
        open_optional(self.hive, path, KEY_QUERY_VALUE)
    }

    fn apo_registration(
        &self,
        site: &Site,
        name: &str,
        server_path: String,
    ) -> windows_registry::Result<ApoRegistration> {
        let path = Path::new(&server_path);
        Ok(ApoRegistration {
            server_present: path.is_absolute() && path.is_file(),
            properties: self
                .open(&site.properties(name))?
                .map(|apo| properties(Some(&apo))),
            hosts: hosts(self.open(&site.class(name))?.as_ref()),
            server_path,
        })
    }

    fn device_class_registration(
        &self,
        name: &str,
    ) -> windows_registry::Result<Option<ApoRegistration>> {
        let Some(class) = open_optional(
            self.hive,
            &self.device_class,
            KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
        )?
        else {
            return Ok(None);
        };
        let Some(chosen) = device_class_server(&class, name)? else {
            return Ok(None);
        };
        let instance = format!(r"{}\{}", self.device_class, chosen.instance);
        self.apo_registration(&Site::device_class_instance(&instance), name, chosen.path)
            .map(Some)
    }
}

/// 键已打开后，值缺失或类型不符都按默认值读出，交由比较判定为“与目标不同”。
fn string(key: Option<&Key>, name: &str) -> String {
    key.and_then(|k| k.get_string(name).ok())
        .unwrap_or_default()
}

fn hosts(class: Option<&Key>) -> Option<Uuid> {
    parse_clsid(&class?.get_string(HOSTS_VALUE).ok()?)
}

fn properties(apo: Option<&Key>) -> ApoProperties {
    let number = |name: &str| apo.and_then(|k| k.get_u32(name).ok()).unwrap_or_default();
    ApoProperties {
        friendly_name: string(apo, "FriendlyName"),
        copyright: string(apo, "Copyright"),
        major_version: number("MajorVersion"),
        minor_version: number("MinorVersion"),
        flags: number("Flags"),
        min_input_connections: number("MinInputConnections"),
        max_input_connections: number("MaxInputConnections"),
        min_output_connections: number("MinOutputConnections"),
        max_output_connections: number("MaxOutputConnections"),
        max_instances: number("MaxInstances"),
        interfaces: (0..number("NumAPOInterfaces"))
            .map(|i| {
                parse_clsid(&string(apo, &format!("{INTERFACE_PREFIX}{i}"))).unwrap_or_default()
            })
            .collect(),
    }
}

impl ComponentRegistry for RegistryComponentRegistry {
    fn read(&self, clsid: Uuid) -> Result<Option<ComponentRegistration>, PortError> {
        let name = format_clsid(clsid);
        let read = || -> windows_registry::Result<Option<ComponentRegistration>> {
            let server = self.open(&self.classes.server(&name))?;
            let apo = self.open(&self.classes.properties(&name))?;
            let class = self.open(&self.classes.class(&name))?;
            if server.is_none() && apo.is_none() && class.is_none() {
                return Ok(None);
            }
            let server = server.as_ref();
            Ok(Some(ComponentRegistration {
                clsid,
                server_path: string(server, ""),
                threading_model: string(server, "ThreadingModel"),
                hosts: hosts(class.as_ref()),
                properties: properties(apo.as_ref()),
            }))
        };
        read().map_err(|e| port_error(format_args!("read registration of {name}"), &e))
    }

    fn write(
        &self,
        clsid: Uuid,
        registration: Option<&ComponentRegistration>,
    ) -> Result<(), PortError> {
        let name = format_clsid(clsid);
        match registration {
            Some(r) => self
                .register(&name, r)
                .map_err(|e| port_error(format_args!("register {name}"), &e)),
            None => self
                .unregister(&name)
                .map_err(|e| port_error(format_args!("unregister {name}"), &e)),
        }
    }

    fn find(&self, clsid: Uuid) -> Result<Option<ApoRegistration>, PortError> {
        let name = format_clsid(clsid);
        let find = || -> windows_registry::Result<Option<ApoRegistration>> {
            let classes = self
                .open(&self.classes.server(&name))?
                .map(|server| {
                    self.apo_registration(
                        &self.classes,
                        &name,
                        server_path(&server).unwrap_or_default(),
                    )
                })
                .transpose()?;
            if classes.as_ref().is_some_and(|r| r.server_present) {
                return Ok(classes);
            }
            Ok(self.device_class_registration(&name)?.or(classes))
        };
        find().map_err(|e| port_error(format_args!("find registration of {name}"), &e))
    }
}
