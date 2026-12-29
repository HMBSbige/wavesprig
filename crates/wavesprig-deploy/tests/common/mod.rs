//! 按真实端点形态构造的效果存储样例与测试辅助。厂商组件 CLSID、厂商属性键与端点标识都是虚构的，
//! 大小写、值类型与键布局保持系统写法。

#![allow(dead_code, reason = "各测试文件只用到其中一部分")]

use std::collections::BTreeMap;

use uuid::Uuid;
use wavesprig_core::EndpointId;
use wavesprig_deploy::memory::{MemorySystem, World};
use wavesprig_deploy::{
    APO_CLSID, ApoProperties, ApoRegistration, ComponentRegistration, Deployer, DeploymentState,
    ENTRY_KEYS, Environment, FxSnapshot, FxValue, LFX, PropertyKey, SignatureStatus, chain_clsids,
    format_clsid, parse_clsid, pid, proxy_clsid,
};

const PID_UI: u32 = 3;
const PID_OFFLOAD_SFX: u32 = 19;
const PID_OFFLOAD_MFX: u32 = 20;
pub(crate) const DEFAULT_MODE: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";
pub(crate) const READER: &str = "S-1-5-21-1000000001-1000000002-1000000003-1001";
pub(crate) const DLL: &str = r"C:\Program Files\WaveSprig\apo\0123abcd\wavesprig_apo.dll";

pub(crate) const SINGLE_SFX: EndpointId =
    EndpointId::from_u128(0x0a000000_0000_4000_8000_000000000001);
pub(crate) const SFX_LIST: EndpointId =
    EndpointId::from_u128(0x0c000000_0000_4000_8000_000000000002);
pub(crate) const SFX_AND_MFX: EndpointId =
    EndpointId::from_u128(0x00f00000_0000_4000_8000_000000000003);
pub(crate) const NO_STORE: EndpointId =
    EndpointId::from_u128(0x0000057e_0000_4000_8000_000000000004);
pub(crate) const EMPTY_STORE: EndpointId =
    EndpointId::from_u128(0x000e3970_0000_4000_8000_000000000005);
pub(crate) const MFX_ONLY: EndpointId =
    EndpointId::from_u128(0x00f60000_0000_4000_8000_000000000006);
pub(crate) const LEGACY: EndpointId = EndpointId::from_u128(0x01f00000_0000_4000_8000_000000000007);

pub(crate) const OPEN: Environment = Environment {
    audio_process_protected: false,
    signature: SignatureStatus::Unsigned,
};

pub(crate) fn sz(text: &str) -> FxValue {
    FxValue::String(text.into())
}

pub(crate) fn multi(items: &[&str]) -> FxValue {
    FxValue::MultiString(items.iter().map(|s| (*s).into()).collect())
}

pub(crate) fn id(text: &str) -> Uuid {
    parse_clsid(text).unwrap()
}

pub(crate) fn key(name: &str) -> PropertyKey {
    name.parse().unwrap()
}

pub(crate) fn fx(pid: u32) -> PropertyKey {
    PropertyKey::fx(pid)
}

fn mode(pid: u32) -> PropertyKey {
    key(&format!("{{d3993a3f-99c2-4402-b5ec-a92a0367664b}},{pid}"))
}

pub(crate) fn tap() -> String {
    format_clsid(APO_CLSID)
}

pub(crate) fn proxy_of(hosted: &str) -> String {
    format_clsid(proxy_clsid(parse_clsid(hosted).unwrap()))
}

fn store(values: impl IntoIterator<Item = (PropertyKey, FxValue)>) -> FxSnapshot {
    FxSnapshot {
        store_present: true,
        sysfx_disabled: false,
        values: values.into_iter().collect(),
    }
}

pub(crate) const SINGLE_SFX_APO: &str = "{EEEE0001-0000-4000-8000-000000000001}";
pub(crate) const SFX_LIST_APO: &str = "{EEEE0011-0000-4000-8000-000000000011}";
/// 系统自带的 `CWMAudioCAPXLFXAPO`。
pub(crate) const SFX_AND_MFX_APO: &str = "{C9453E73-8C5C-4463-9984-AF8BAB2F5447}";
pub(crate) const LEGACY_LFX_APO: &str = "{EEEE0021-0000-4000-8000-000000000021}";
pub(crate) const LEGACY_GFX_APO: &str = "{EEEE0022-0000-4000-8000-000000000022}";
/// 系统自带的 `CWMAudioCAPXGFXAPO`。
pub(crate) const MFX_APO: &str = "{13AB3EBD-137E-4903-9D89-60BE8277FD17}";

pub(crate) fn original(name: &str) -> ApoRegistration {
    ApoRegistration {
        server_path: format!(r"C:\Windows\System32\DriverStore\FileRepository\{name}.dll"),
        server_present: true,
        properties: Some(ApoProperties {
            friendly_name: name.into(),
            copyright: "Copyright (c) Vendor".into(),
            flags: 4,
            ..ComponentRegistration::wavesprig("").properties
        }),
        hosts: None,
    }
}

pub(crate) fn originals() -> BTreeMap<Uuid, ApoRegistration> {
    [
        (SINGLE_SFX_APO, "HeadsetSFX"),
        (SFX_LIST_APO, "SpeakerSFX"),
        (SFX_AND_MFX_APO, "HomeTheaterSFX"),
        (LEGACY_LFX_APO, "LegacyLFX"),
    ]
    .into_iter()
    .map(|(text, name)| (parse_clsid(text).unwrap(), original(name)))
    .collect()
}

pub(crate) fn single_sfx() -> FxSnapshot {
    store([
        (fx(0), sz("{DFF21CE1-F70F-11D0-B917-00A0C9223196}")),
        (fx(pid::PRE_MIX), sz(SINGLE_SFX_APO)),
        (fx(PID_UI), sz("{EEEE0002-0000-4000-8000-000000000002}")),
        (fx(pid::SFX), sz(SINGLE_SFX_APO)),
        (mode(5), multi(&[DEFAULT_MODE])),
        (
            key("{b725f130-47ef-101a-a5f1-02608c9eebac},10"),
            sz("Vendor Headset Surround Sound Effect"),
        ),
        (
            key("{eeee1001-0000-4000-8000-000000001001},100"),
            FxValue::DWord(1),
        ),
        (
            key("{eeee1001-0000-4000-8000-000000001001},1000"),
            sz("HEADSET"),
        ),
        (
            key("{eeee0001-0000-4000-8000-000000000001},100"),
            sz(r"SWD\DRIVERENUM\HEADSETRENDER&0&00000000&0"),
        ),
        (
            key("{eeee1002-0000-4000-8000-000000001002},0"),
            FxValue::Binary([0x02, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0x80, 0x3f].repeat(8)),
        ),
    ])
}

pub(crate) fn sfx_list() -> FxSnapshot {
    let mut values = vec![
        (
            key("{eeee1003-0000-4000-8000-000000001003},0"),
            FxValue::DWord(1),
        ),
        (fx(0), sz("{00000000-0000-0000-0000-000000000000}")),
        (fx(pid::COMPOSITE_SFX), multi(&[SFX_LIST_APO])),
        (
            fx(pid::COMPOSITE_MFX),
            multi(&["{EEEE0012-0000-4af9-8000-000000000012}"]),
        ),
        (
            fx(pid::COMPOSITE_EFX),
            multi(&["{EEEE0013-0000-4ee2-8000-000000000013}"]),
        ),
        (
            fx(PID_OFFLOAD_SFX),
            multi(&["{EEEE0014-0000-4939-8000-000000000014}"]),
        ),
        (
            fx(PID_OFFLOAD_MFX),
            multi(&["{EEEE0015-0000-4C77-8000-000000000015}"]),
        ),
        (
            key("{eeee1004-0000-4000-8000-000000001004},7"),
            FxValue::Binary(vec![0x07, 0, 0, 0, 1, 0, 0, 0, 0xff, 0xff, 0, 0]),
        ),
    ];
    values.extend([5, 6, 7, 11, 12].map(|p| (mode(p), multi(&[DEFAULT_MODE]))));
    values.extend((1..=22).map(|p| {
        (
            key(&format!("{{EEEE1005-0000-4000-8000-000000001005}},{p}")),
            FxValue::DWord(p % 3),
        )
    }));
    values.extend([16, 17, 18, 19, 20, 21].map(|p| {
        (
            key(&format!("{{EEEE1006-0000-4000-8000-000000001006}},{p}")),
            FxValue::DWord(0x200 >> (p - 16)),
        )
    }));
    values.push((
        key("{EEEE1007-0000-4000-8000-000000001007},23"),
        FxValue::Binary(vec![5, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]),
    ));
    store(values)
}

/// 单个 SFX 与 MFX 并存（系统自带的 LFX/GFX APO），UI 与两种处理模式。
pub(crate) fn sfx_and_mfx() -> FxSnapshot {
    store([
        (
            key("{b725f130-47ef-101a-a5f1-02608c9eebac},10"),
            sz("Microsoft Audio Home Theater Effects"),
        ),
        (fx(pid::SFX), sz(SFX_AND_MFX_APO)),
        (fx(pid::MFX), sz(MFX_APO)),
        (fx(PID_UI), sz("{5860E1C5-F95C-4a7a-8EC8-8AEF24F379A1}")),
        (mode(5), multi(&[DEFAULT_MODE])),
        (mode(6), multi(&[DEFAULT_MODE])),
        (
            key("{eeee1004-0000-4000-8000-000000001004},7"),
            FxValue::Binary(vec![0x07, 0, 0, 0, 1, 0, 0, 0, 0xff, 0xff, 0, 0]),
        ),
    ])
}

pub(crate) fn mfx_only() -> FxSnapshot {
    store([
        (fx(pid::MFX), sz(MFX_APO)),
        (fx(PID_UI), sz("{5860E1C5-F95C-4a7a-8EC8-8AEF24F379A1}")),
        (mode(6), multi(&[DEFAULT_MODE])),
    ])
}

pub(crate) fn legacy() -> FxSnapshot {
    store([
        (fx(pid::PRE_MIX), sz(LEGACY_LFX_APO)),
        (fx(pid::POST_MIX), sz(LEGACY_GFX_APO)),
        (fx(PID_UI), sz("{EEEE0023-0000-4000-8000-000000000023}")),
    ])
}

pub(crate) fn empty_store() -> FxSnapshot {
    store([])
}

pub(crate) fn samples() -> Vec<(EndpointId, FxSnapshot)> {
    vec![
        (SINGLE_SFX, single_sfx()),
        (SFX_LIST, sfx_list()),
        (SFX_AND_MFX, sfx_and_mfx()),
        (MFX_ONLY, mfx_only()),
        (LEGACY, legacy()),
        (NO_STORE, FxSnapshot::default()),
        (EMPTY_STORE, empty_store()),
    ]
}

pub(crate) fn system(
    endpoints: impl IntoIterator<Item = (EndpointId, FxSnapshot)>,
) -> MemorySystem {
    MemorySystem::new(World {
        endpoints: endpoints.into_iter().collect(),
        apos: originals(),
        ..World::default()
    })
}

pub(crate) fn deployer(system: &MemorySystem) -> Deployer<'_> {
    Deployer::new(system, system, system, system)
}

pub(crate) fn deployment(world: &World) -> DeploymentState {
    world
        .state
        .as_deref()
        .map_or_default(|json| DeploymentState::from_json(json).unwrap())
}

/// 回滚掉刚加入的条目也算一次引用移除，所以移除引用时的音频服务进程不参与比较，由专门的测试检查。
pub(crate) fn observable(world: &World) -> (World, DeploymentState) {
    let mut state = deployment(world);
    state.audio_process_at_removal = None;
    (
        World {
            state: None,
            last_operation: None,
            ..world.clone()
        },
        state,
    )
}

/// 不含组件注册（及部署状态中的对应记录）的可比较内容：撤销引用后保留已发布注册，留待卸载。
pub(crate) fn observable_endpoints(world: &World) -> (World, DeploymentState) {
    let (mut world, mut state) = observable(world);
    world.components.clear();
    state.components.clear();
    (world, state)
}

/// 检查链、读者、原注册及留下的注册；调用方另按发布进度断言注册集合，防止漏留。
pub(crate) fn assert_rolled_back(before: &World, after: &World) {
    assert_eq!(observable_endpoints(after), observable_endpoints(before));
    for (clsid, registration) in &before.components {
        assert_eq!(after.components.get(clsid), Some(registration));
    }
    let state = deployment(after);
    assert_eq!(state.components, after.components);
    for (clsid, registration) in &after.components {
        if !before.components.contains_key(clsid) {
            assert_eq!(*registration, expected_registration(after, *clsid));
            assert!(state.audio_process_at_removal.is_some());
        }
    }
}

fn is_ours(world: &World, id: Uuid) -> bool {
    id == APO_CLSID
        || world.components.contains_key(&id)
        || world.apos.keys().any(|hosted| proxy_clsid(*hosted) == id)
}

pub(crate) fn entry_count(world: &World, endpoint: EndpointId) -> usize {
    chain_clsids(&world.endpoints[&endpoint])
        .filter(|id| is_ours(world, *id))
        .count()
}

pub(crate) fn expected_registration(world: &World, clsid: Uuid) -> ComponentRegistration {
    if clsid == APO_CLSID {
        return ComponentRegistration::wavesprig(DLL);
    }
    let (hosted, original) = world
        .apos
        .iter()
        .find(|(hosted, _)| proxy_clsid(**hosted) == clsid)
        .expect("代理托管的是样例原 SFX");
    ComponentRegistration::proxy(DLL, *hosted, original.properties.as_ref().unwrap())
}

fn clsids_at(snapshot: &FxSnapshot, key: PropertyKey) -> Vec<Uuid> {
    match snapshot.get(&key) {
        Some(FxValue::String(text)) => parse_clsid(text).into_iter().collect(),
        Some(FxValue::MultiString(list)) => list.iter().filter_map(|t| parse_clsid(t)).collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn assert_enabled(world: &World, endpoint: EndpointId) {
    let state = deployment(world);
    assert!(state.journal.is_none());
    let record = &state.endpoints[&endpoint];
    let snapshot = &world.endpoints[&endpoint];
    for (key, applied) in &record.applied {
        assert_eq!(snapshot.get(key), applied.as_ref(), "{key}");
    }
    for key in ENTRY_KEYS {
        let ids = clsids_at(snapshot, key);
        let ours: Vec<usize> = (0..ids.len()).filter(|i| is_ours(world, ids[*i])).collect();
        let expected: &[usize] = if key == LFX || !ids.is_empty() {
            &[0]
        } else {
            &[]
        };
        assert_eq!(ours, expected, "{key}: {ids:?}");
    }
    for id in chain_clsids(snapshot).filter(|id| is_ours(world, *id)) {
        let registration = expected_registration(world, id);
        assert_eq!(world.components.get(&id), Some(&registration));
        assert_eq!(state.components.get(&id), Some(&registration));
    }
    assert_eq!(
        world.readers.get(&endpoint).map(String::as_str),
        Some(READER)
    );
}
