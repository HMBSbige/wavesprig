//! 注册表端口的真实注册表测试：全部写入都在 `HKCU\Software\WaveSprigTest-{随机}` 下，结束时精确删除。

use std::collections::BTreeMap;
use std::hash::{BuildHasher, RandomState};

use crate::{
    Hive, LoadedModules, RegistryAudioProtection, RegistryComponentRegistry, RegistryEffectStore,
    RegistryLayout, RegistryStateStore, current_user_sid,
};
use uuid::Uuid;
use wavesprig_core::EndpointId;
use wavesprig_deploy::helper::{Action, Exit, Note, Output};
use wavesprig_deploy::memory::MemorySystem;
use wavesprig_deploy::ports::{
    AudioProtection, ComponentRegistry, EffectStore, ServiceControl, StateStore,
};
use wavesprig_deploy::{
    APO_CLSID, ApoProperties, ApoRegistration, Assessment, ComponentRegistration, Deployer,
    Environment, FxValue, Outcome, PropertyKey, SignatureStatus, Status, format_clsid, kind,
    parse_clsid, pid, proxy_clsid,
};
use windows::Win32::Foundation::HLOCAL;
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::Win32::System::Registry::{
    HKEY, KEY_ALL_ACCESS, KEY_QUERY_VALUE, KEY_SET_VALUE, RegSetKeySecurity,
};
use windows::core::{HSTRING, Owned};
use windows_registry::{CURRENT_USER, Key, Type};

const EP: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0001);
const READER: &str = "S-1-5-21-1000000001-1000000002-1000000003-1001";
const OPEN: Environment = Environment {
    audio_process_protected: false,
    signature: SignatureStatus::Unsigned,
};
const SINGLE_SFX_APO: &str = "{EEEE0001-0000-4000-8000-000000000001}";

struct TestRoot {
    base: String,
}

impl TestRoot {
    fn new() -> Self {
        let random =
            RandomState::new().hash_one((std::process::id(), std::time::SystemTime::now()));
        let base = format!(r"Software\WaveSprigTest-{random:016x}");
        CURRENT_USER.create(&base).unwrap();
        Self { base }
    }

    fn layout(&self) -> RegistryLayout {
        let base = &self.base;
        RegistryLayout {
            hive: Hive::CurrentUser,
            render: format!(r"{base}\Render"),
            state: format!(r"{base}\WaveSprig"),
            classes: format!(r"{base}\Classes"),
            device_class: format!(r"{base}\DeviceClass"),
            audio_policy: format!(r"{base}\Audio"),
        }
    }

    fn key(&self, path: &str) -> Key {
        CURRENT_USER
            .create(format!(r"{}\{path}", self.base))
            .unwrap()
    }

    fn open(&self, path: &str) -> Option<Key> {
        CURRENT_USER.open(format!(r"{}\{path}", self.base)).ok()
    }

    /// 把 `path` 的 DACL 换成 `sddl`（受保护、不继承）。所有者总能改 DACL，所以之后还能放宽并删除。
    fn set_dacl(&self, path: &str, sddl: &str) {
        const WRITE_DAC: u32 = 0x0004_0000;
        let key = CURRENT_USER
            .options()
            .access(WRITE_DAC)
            .open(format!(r"{}\{path}", self.base))
            .unwrap();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: 输出指针有效；成功后 `sd` 由 LocalFree 释放，键句柄在调用期间有效。
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl),
                SDDL_REVISION_1,
                &raw mut sd,
                None,
            )
            .unwrap();
            let _allocation = Owned::new(HLOCAL(sd.0));
            RegSetKeySecurity(HKEY(key.as_raw()), DACL_SECURITY_INFORMATION, sd)
                .ok()
                .unwrap();
        }
    }

    fn restrict(&self, path: &str, access: u32) {
        let sid = current_user_sid().unwrap();
        self.set_dacl(path, &format!("D:P(A;;{access:#x};;;{sid})"));
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        CURRENT_USER.remove_tree(&self.base).unwrap();
        assert!(CURRENT_USER.open(&self.base).is_err(), "测试根键未删除");
    }
}

fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn single_sfx_raw() -> Vec<(&'static str, Type, Vec<u8>)> {
    vec![
        (
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},0",
            Type::String,
            wide("{DFF21CE1-F70F-11D0-B917-00A0C9223196}\0"),
        ),
        (
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},1",
            Type::String,
            wide(&format!("{SINGLE_SFX_APO}\0")),
        ),
        (
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},3",
            Type::String,
            wide("{EEEE0002-0000-4000-8000-000000000002}\0"),
        ),
        (
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5",
            Type::String,
            wide(&format!("{SINGLE_SFX_APO}\0")),
        ),
        (
            "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5",
            Type::MultiString,
            wide("{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}\0\0"),
        ),
        (
            "{eeee1001-0000-4000-8000-000000001001},100",
            Type::U32,
            1u32.to_le_bytes().to_vec(),
        ),
        (
            "{eeee1002-0000-4000-8000-000000001002},0",
            Type::Bytes,
            [0x02u8, 0, 0, 0, 1, 0, 0, 0].repeat(6),
        ),
    ]
}

fn fx_path(endpoint: EndpointId) -> String {
    format!(r"Render\{endpoint}\FxProperties")
}

fn seed(root: &TestRoot, endpoint: EndpointId, values: &[(&str, Type, Vec<u8>)]) {
    let fx = root.key(&fx_path(endpoint));
    root.key(&format!(r"Render\{endpoint}\Properties"));
    for (name, ty, bytes) in values {
        fx.set_bytes(name, *ty, bytes).unwrap();
    }
}

fn raw_values(key: &Key) -> BTreeMap<String, (u32, Vec<u8>)> {
    key.values()
        .unwrap()
        .map(|(name, value)| (name.to_lowercase(), (value.ty().into(), value.to_vec())))
        .collect()
}

const DLL: &str = r"C:\Program Files\WaveSprig\apo\0123abcd\wavesprig_apo.dll";
const PRESENT: &str = r"%SystemRoot%\System32\kernel32.dll";
const PRESENT_TOO: &str = r"%SystemRoot%\System32\ntdll.dll";

fn registration() -> ComponentRegistration {
    ComponentRegistration::wavesprig(DLL)
}

fn expanded(path: &str) -> String {
    path.replace("%SystemRoot%", &std::env::var("SystemRoot").unwrap())
}

fn properties(name: &str) -> ApoProperties {
    ApoProperties {
        friendly_name: name.into(),
        copyright: "Copyright (c) Vendor".into(),
        major_version: 1,
        minor_version: 2,
        flags: 4,
        min_input_connections: 1,
        max_input_connections: 1,
        min_output_connections: 1,
        max_output_connections: 1,
        max_instances: u32::MAX,
        interfaces: vec![uuid::uuid!("7ddae649-c908-4609-aef4-8e68f977ffc0")],
    }
}

fn seed_apo(root: &TestRoot, site: &str, clsid: &str, server: &str, p: &ApoProperties) {
    let (classes, apo) = if site == "Classes" {
        (site.to_owned(), site.to_owned())
    } else {
        (format!(r"{site}\Classes"), site.to_owned())
    };
    root.key(&format!(r"{classes}\CLSID\{clsid}\InprocServer32"))
        .set_expand_string("", server)
        .unwrap();
    let key = root.key(&format!(
        r"{apo}\AudioEngine\AudioProcessingObjects\{clsid}"
    ));
    key.set_string("FriendlyName", &p.friendly_name).unwrap();
    key.set_string("Copyright", &p.copyright).unwrap();
    for (name, value) in [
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
        key.set_u32(name, value).unwrap();
    }
    for (i, interface) in p.interfaces.iter().enumerate() {
        key.set_string(format!("APOInterface{i}"), format_clsid(*interface))
            .unwrap();
    }
}

fn found(server: &str, p: ApoProperties) -> ApoRegistration {
    ApoRegistration {
        server_path: expanded(server),
        server_present: true,
        properties: Some(p),
        hosts: None,
    }
}

fn succeeded(status: &Status) -> (&Outcome, bool) {
    match status {
        Status::Succeeded { outcome, changed } => (outcome, *changed),
        Status::Failed { error } => panic!("{error}"),
    }
}

#[test]
fn deploy_round_trip_against_real_registry() {
    let root = TestRoot::new();
    let layout = root.layout();
    seed(&root, EP, &single_sfx_raw());
    root.key(r"DeviceClass\0001")
        .set_string("DriverVersion", "2024.7.60.8851")
        .unwrap();
    seed_apo(
        &root,
        r"DeviceClass\0001",
        SINGLE_SFX_APO,
        PRESENT,
        &properties("HeadsetSFX"),
    );
    let before = raw_values(&root.open(&fx_path(EP)).unwrap());

    let effects = RegistryEffectStore::new(&layout);
    let state = RegistryStateStore::new(&layout);
    let components = RegistryComponentRegistry::new(&layout);
    let audio = MemorySystem::default();
    let deployer = Deployer::new(&effects, &state, &components, &audio);

    assert_eq!(effects.endpoints().unwrap(), vec![EP]);
    let hosted = parse_clsid(SINGLE_SFX_APO).unwrap();
    let proxy = proxy_clsid(hosted);
    assert!(matches!(
        deployer.assess(EP, &OPEN).unwrap(),
        Assessment::Ready { plan } if plan.entries == [(proxy, Some(hosted))].into()
    ));

    let report = deployer.enable(EP, READER, &OPEN, DLL);
    assert_eq!(succeeded(&report.result), (&Outcome::Enabled, true));
    let fx = raw_values(&root.open(&fx_path(EP)).unwrap());
    let ours = format_clsid(proxy);
    for pid in [1, 5] {
        assert_eq!(
            fx[&format!("{{d04e05a6-594b-4fb6-a80d-01af5eed7d1d}},{pid}")],
            (kind::SZ, wide(&format!("{ours}\0")))
        );
    }
    assert!(!fx.contains_key("{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},13"));
    assert_eq!(state.reader(EP).unwrap().as_deref(), Some(READER));
    let expected = ComponentRegistration::proxy(DLL, hosted, &properties("HeadsetSFX"));
    assert_eq!(components.read(proxy).unwrap(), Some(expected.clone()));
    assert_eq!(components.read(APO_CLSID).unwrap(), None);
    let class = root.open(&format!(r"Classes\CLSID\{ours}")).unwrap();
    assert_eq!(class.get_string("Hosts").unwrap(), SINGLE_SFX_APO);
    let server = root
        .open(&format!(r"Classes\CLSID\{ours}\InprocServer32"))
        .unwrap();
    assert_eq!(server.get_type("").unwrap(), Type::ExpandString);
    assert!(matches!(
        deployer.assess(EP, &OPEN).unwrap(),
        Assessment::Enabled
    ));

    let report = deployer.disable(EP);
    succeeded(&report.result);
    assert_eq!(raw_values(&root.open(&fx_path(EP)).unwrap()), before);
    assert_eq!(state.reader(EP).unwrap(), None);
    assert!(root.open(&format!(r"WaveSprig\Endpoints\{EP}")).is_none());
    assert_eq!(components.read(proxy).unwrap(), Some(expected));
    audio
        .restart_audio(std::time::Duration::from_secs(60))
        .unwrap();
    let report = deployer.uninstall(&LoadedModules);
    assert_eq!(
        succeeded(&report.result),
        (
            &Outcome::Uninstalled {
                endpoints: Vec::new(),
                retained: None
            },
            true
        )
    );
    assert_eq!(components.read(proxy).unwrap(), None);
    assert!(root.open(&format!(r"Classes\CLSID\{ours}")).is_none());
    assert!(
        root.open(&format!(
            r"Classes\AudioEngine\AudioProcessingObjects\{ours}"
        ))
        .is_none()
    );
    let wavesprig = root.open("WaveSprig").unwrap();
    assert!(wavesprig.get_value("State").is_err());
    assert!(root.open(r"WaveSprig\Endpoints").is_none());
    assert!(components.find(hosted).unwrap().is_some());

    let output = Output {
        command: Action::Uninstall,
        exit: Exit::of(&report),
        pid: std::process::id(),
        finished_at: 1,
        error: None,
        report: Some(report),
        install: None,
        service: None,
        notes: vec![Note::CleanupDeferred],
    };
    output.save(&state).unwrap();
    assert_eq!(Output::load(&state).unwrap(), Some(output));
}

#[test]
fn writes_never_create_the_effect_store() {
    let root = TestRoot::new();
    let layout = root.layout();
    root.key(&format!(r"Render\{EP}\Properties"));
    let effects = RegistryEffectStore::new(&layout);
    let key = PropertyKey::fx(pid::COMPOSITE_SFX);

    let snapshot = effects.snapshot(EP).unwrap();
    assert!(!snapshot.store_present);
    assert!(effects.write(EP, &key, Some(&FxValue::DWord(1))).is_err());
    assert!(root.open(&fx_path(EP)).is_none());
    assert_eq!(effects.read(EP, &key).unwrap(), None);
    assert_eq!(effects.endpoints().unwrap(), []);
}

#[test]
fn snapshot_reads_types_and_disable_flag() {
    let root = TestRoot::new();
    let layout = root.layout();
    let mut values = single_sfx_raw();
    values.push((
        "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7",
        Type::Bytes,
        vec![1, 2, 3],
    ));
    values.push(("NotAPropertyKey", Type::String, wide("x\0")));
    seed(&root, EP, &values);
    let effects = RegistryEffectStore::new(&layout);

    let snapshot = effects.snapshot(EP).unwrap();
    assert!(snapshot.store_present && !snapshot.sysfx_disabled);
    assert_eq!(snapshot.values.len(), values.len() - 1);
    assert_eq!(
        snapshot.get(&PropertyKey::fx(pid::SFX)),
        Some(&FxValue::String(SINGLE_SFX_APO.into()))
    );

    let flag = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";
    for path in [
        format!(
            r"{}\{{b13412ee-07af-4c57-b08b-e327f8db085b}}\User",
            fx_path(EP)
        ),
        format!(r"Render\{EP}\Properties"),
        fx_path(EP),
    ] {
        let key = root.key(&path);
        key.set_u32(flag, 0).unwrap();
        assert!(!effects.snapshot(EP).unwrap().sysfx_disabled, "{path}");
        key.set_u32(flag, 1).unwrap();
        assert!(effects.snapshot(EP).unwrap().sysfx_disabled, "{path}");
        key.remove_value(flag).unwrap();
    }
}

#[test]
fn component_registration_overwrites_and_reads_partial_state() {
    let root = TestRoot::new();
    let components = RegistryComponentRegistry::new(&root.layout());
    let mut wide_registration = registration();
    wide_registration
        .properties
        .interfaces
        .push(uuid::uuid!("00000000-1111-2222-3333-444444444444"));
    components
        .write(APO_CLSID, Some(&wide_registration))
        .unwrap();
    assert_eq!(components.read(APO_CLSID).unwrap(), Some(wide_registration));

    components.write(APO_CLSID, Some(&registration())).unwrap();
    assert_eq!(components.read(APO_CLSID).unwrap(), Some(registration()));
    let ours = format_clsid(APO_CLSID);
    let apo = root
        .open(&format!(
            r"Classes\AudioEngine\AudioProcessingObjects\{ours}"
        ))
        .unwrap();
    assert!(
        apo.get_value("APOInterface1").is_err(),
        "多余的接口项应被删除"
    );

    components.write(APO_CLSID, None).unwrap();
    root.key(&format!(r"Classes\CLSID\{ours}"));
    let partial = components.read(APO_CLSID).unwrap().unwrap();
    assert_ne!(partial, registration());
    components.write(APO_CLSID, None).unwrap();
    assert_eq!(components.read(APO_CLSID).unwrap(), None);

    let hosted = uuid::uuid!("eeee0001-0000-4000-8000-000000000001");
    let proxy = ComponentRegistration::proxy(DLL, hosted, &properties("HeadsetSFX"));
    components.write(proxy.clsid, Some(&proxy)).unwrap();
    assert_eq!(components.read(proxy.clsid).unwrap(), Some(proxy.clone()));
    let found = components.find(proxy.clsid).unwrap().unwrap();
    assert_eq!(found.hosts, Some(hosted));
    assert_eq!(found.server_path, DLL);
    assert!(!found.server_present, "DLL 不存在");
    components.write(proxy.clsid, None).unwrap();
}

#[test]
fn find_prefers_classes_then_chooses_among_device_class_instances() {
    let root = TestRoot::new();
    let components = RegistryComponentRegistry::new(&root.layout());
    let clsid = SINGLE_SFX_APO;
    let id = parse_clsid(clsid).unwrap();
    assert_eq!(components.find(id).unwrap(), None);

    for (instance, version, server, name) in [
        ("0000", "1.0", PRESENT, "Old"),
        ("0001", "2.0", r"C:\does\not\exist.dll", "Gone"),
        ("0002", "2.0", PRESENT_TOO, "New"),
    ] {
        let site = format!(r"DeviceClass\{instance}");
        root.key(&site)
            .set_string("DriverVersion", version)
            .unwrap();
        seed_apo(&root, &site, clsid, server, &properties(name));
    }
    // 设备类下的 `Properties` 一类子键普通用户无权打开。
    root.key(r"DeviceClass\Properties");
    root.restrict(r"DeviceClass\Properties", 0);
    assert_eq!(
        components.find(id).unwrap(),
        Some(found(PRESENT_TOO, properties("New")))
    );

    // 版本相同时取实例键名小的；相对路径不用。
    root.key(r"DeviceClass\0001")
        .set_string("DriverVersion", "3.0.0.0")
        .unwrap();
    root.key(&format!(
        r"DeviceClass\0001\Classes\CLSID\{clsid}\InprocServer32"
    ))
    .set_string("", "kernel32.dll")
    .unwrap();
    root.key(r"DeviceClass\0000")
        .set_string("DriverVersion", "2.0.0.0")
        .unwrap();
    assert_eq!(
        components.find(id).unwrap(),
        Some(found(PRESENT, properties("Old")))
    );

    seed_apo(
        &root,
        "Classes",
        clsid,
        r"C:\does\not\exist.dll",
        &properties("Com"),
    );
    assert_eq!(
        components.find(id).unwrap(),
        Some(found(PRESENT, properties("Old")))
    );
    seed_apo(&root, "Classes", clsid, PRESENT_TOO, &properties("Com"));
    assert_eq!(
        components.find(id).unwrap(),
        Some(found(PRESENT_TOO, properties("Com")))
    );

    root.restrict(r"DeviceClass\Properties", KEY_ALL_ACCESS.0);
}

#[test]
fn effect_writes_need_only_set_value_access() {
    let root = TestRoot::new();
    let layout = root.layout();
    seed(&root, EP, &single_sfx_raw());
    root.restrict(&fx_path(EP), (KEY_QUERY_VALUE | KEY_SET_VALUE).0);
    let effects = RegistryEffectStore::new(&layout);
    let key = PropertyKey::fx(pid::COMPOSITE_SFX);
    let value = FxValue::MultiString(vec![SINGLE_SFX_APO.into()]);

    let result = (|| {
        effects.write(EP, &key, Some(&value))?;
        let written = effects.read(EP, &key)?;
        effects.write(EP, &key, None)?;
        Ok::<_, wavesprig_deploy::ports::PortError>((written, effects.read(EP, &key)?))
    })();
    root.restrict(&fx_path(EP), KEY_ALL_ACCESS.0);
    assert_eq!(result.unwrap(), (Some(value), None));
}

#[test]
fn state_store_round_trip() {
    let root = TestRoot::new();
    let state = RegistryStateStore::new(&root.layout());
    assert_eq!(state.load_state().unwrap(), None);
    assert_eq!(state.readers().unwrap(), []);
    state.save_state(None).unwrap();
    state.save_state(Some(r#"{"format":1}"#)).unwrap();
    assert_eq!(
        state.load_state().unwrap().as_deref(),
        Some(r#"{"format":1}"#)
    );
    state.set_reader(EP, Some(READER)).unwrap();
    assert_eq!(state.readers().unwrap(), vec![EP]);
    state.save_last_operation("{}").unwrap();

    state.save_state(None).unwrap();
    assert_eq!(state.load_state().unwrap(), None);
    assert_eq!(state.readers().unwrap(), vec![EP]);

    state.set_reader(EP, None).unwrap();
    state.set_reader(EP, None).unwrap();
    assert_eq!(state.readers().unwrap(), []);
    assert!(root.open(r"WaveSprig\Endpoints").is_some());
    state.save_state(None).unwrap();
    assert!(root.open(r"WaveSprig\Endpoints").is_none());
    assert_eq!(state.last_operation().unwrap().as_deref(), Some("{}"));
}

#[test]
fn audio_protection_is_read_conservatively() {
    let root = TestRoot::new();
    let protection = RegistryAudioProtection::new(&root.layout());
    assert!(protection.protected().unwrap(), "缺少策略键视为开启");
    let policy = root.key("Audio");
    for (ty, bytes, protected) in [
        (Type::U32, 1u32.to_le_bytes().to_vec(), false),
        (Type::U32, 0u32.to_le_bytes().to_vec(), true),
        (Type::String, wide("1\0"), true),
    ] {
        policy
            .set_bytes("DisableProtectedAudioDG", ty, &bytes)
            .unwrap();
        assert_eq!(protection.protected().unwrap(), protected, "{ty:?}");
    }
}

#[test]
fn audio_protection_writes_need_only_set_value_access() {
    let root = TestRoot::new();
    let protection = RegistryAudioProtection::new(&root.layout());
    assert!(protection.set_protected(false).is_err(), "不创建策略键");
    assert!(root.open("Audio").is_none());

    root.key("Audio").set_string("Other", "kept").unwrap();
    root.restrict("Audio", (KEY_QUERY_VALUE | KEY_SET_VALUE).0);
    let values = || {
        let path = format!(r"{}\Audio", root.base);
        raw_values(
            &CURRENT_USER
                .options()
                .access(KEY_QUERY_VALUE.0)
                .open(path)
                .unwrap(),
        )
    };
    let result = (|| {
        protection.set_protected(false)?;
        let off = (values(), protection.protected()?);
        protection.set_protected(true)?;
        protection.set_protected(true)?;
        let on = (values(), protection.protected()?);
        Ok::<_, wavesprig_deploy::ports::PortError>((off, on))
    })();
    root.restrict("Audio", KEY_ALL_ACCESS.0);
    let ((off_values, off), (on_values, on)) = result.unwrap();
    let other = (
        "other".to_owned(),
        (u32::from(Type::String), wide("kept\0")),
    );
    assert!(!off && on);
    assert_eq!(
        off_values,
        BTreeMap::from([
            (
                "disableprotectedaudiodg".to_owned(),
                (u32::from(Type::U32), 1u32.to_le_bytes().to_vec())
            ),
            other.clone(),
        ])
    );
    assert_eq!(on_values, BTreeMap::from([other]));
}

#[test]
fn real_system_is_readable_without_elevation() {
    let layout = RegistryLayout::system();
    let effects = RegistryEffectStore::new(&layout);
    let endpoints = effects.endpoints().unwrap();
    if endpoints.is_empty() {
        eprintln!("no playback endpoints; effect snapshots skipped");
    }
    for endpoint in endpoints {
        let snapshot = effects.snapshot(endpoint).unwrap();
        assert!(snapshot.store_present);
    }
    RegistryAudioProtection::new(&layout).protected().unwrap();
    RegistryStateStore::new(&layout).load_state().unwrap();
    let components = RegistryComponentRegistry::new(&layout);
    components.read(APO_CLSID).unwrap();
    // 设备类下有普通用户无权打开的子键，查找须跳过而不是失败。
    components.find(Uuid::from_u128(1)).unwrap();
}
