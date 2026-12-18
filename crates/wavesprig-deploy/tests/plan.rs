#![cfg(test)]

mod common;

use std::collections::BTreeMap;

use common::*;
use uuid::Uuid;
use wavesprig_deploy::{
    APO_CLSID, ApoRegistration, Assessment, COMPOSITE_SFX, Catalog, ComponentRegistration,
    EffectChange, EndpointRecord, Environment, FxSnapshot, FxValue, LFX, Merge, PropertyKey,
    Reason, SFX, SFX_MODES, SignatureStatus, adopt, assess, chain_clsids, kind, pid, plan_disable,
    plan_enable, plan_repair, proxy_clsid,
};

fn change(key: PropertyKey, old: Option<FxValue>, new: Option<FxValue>) -> EffectChange {
    EffectChange { key, old, new }
}

fn with(mut snapshot: FxSnapshot, edit: impl FnOnce(&mut FxSnapshot)) -> FxSnapshot {
    edit(&mut snapshot);
    snapshot
}

fn catalog_with(snapshot: &FxSnapshot, components: &[ComponentRegistration]) -> Catalog {
    let system = system([]);
    system.external(|w| {
        for c in components {
            w.components.insert(c.clsid, c.clone());
        }
    });
    let mut catalog = Catalog::read(components, [snapshot], &system).unwrap();
    catalog.look_up_hosted(&system).unwrap();
    catalog
}

fn catalog(snapshot: &FxSnapshot) -> Catalog {
    catalog_with(snapshot, &[])
}

type Entry = (Uuid, Option<Uuid>);

fn host(hosted: &str) -> Entry {
    (proxy_clsid(id(hosted)), Some(id(hosted)))
}

const TAP: Entry = (APO_CLSID, None);

const OTHER: &str = "{11111111-2222-4333-8444-555555555555}";

#[test]
fn every_candidate_position_hosts_its_original_effect() {
    let lfx = |old: Option<&str>, new: &str| change(LFX, old.map(sz), Some(sz(new)));
    let sfx = |old: &str| change(SFX, Some(sz(old)), Some(sz(&proxy_of(old))));
    let composite = |old: Option<&[&str]>, new: &[&str]| {
        change(COMPOSITE_SFX, old.map(multi), Some(multi(new)))
    };
    let cases = [
        (
            "仅 LFX/GFX",
            legacy(),
            vec![host(LEGACY_LFX_APO)],
            vec![lfx(Some(LEGACY_LFX_APO), &proxy_of(LEGACY_LFX_APO))],
        ),
        (
            "仅 GFX",
            with(legacy(), |s| _ = s.values.remove(&LFX)),
            vec![TAP],
            vec![lfx(None, &tap())],
        ),
        (
            "空组合 MFX",
            with(empty_store(), |s| {
                s.values.insert(fx(pid::COMPOSITE_MFX), multi(&[]));
            }),
            vec![TAP],
            vec![lfx(None, &tap())],
        ),
        (
            "单个 SFX，LFX 与它相同：两处都换成同一个代理",
            single_sfx(),
            vec![host(SINGLE_SFX_APO)],
            vec![
                lfx(Some(SINGLE_SFX_APO), &proxy_of(SINGLE_SFX_APO)),
                sfx(SINGLE_SFX_APO),
            ],
        ),
        (
            "单个 SFX，LFX 与它不同：各自托管",
            with(single_sfx(), |s| {
                s.values.insert(LFX, sz(LEGACY_LFX_APO));
            }),
            vec![host(SINGLE_SFX_APO), host(LEGACY_LFX_APO)],
            vec![
                lfx(Some(LEGACY_LFX_APO), &proxy_of(LEGACY_LFX_APO)),
                sfx(SINGLE_SFX_APO),
            ],
        ),
        (
            "单个 SFX 与 MFX：PID 1 写基础 CLSID，PID 5 换成代理",
            sfx_and_mfx(),
            vec![TAP, host(SFX_AND_MFX_APO)],
            vec![lfx(None, &tap()), sfx(SFX_AND_MFX_APO)],
        ),
        (
            "组合 SFX 列表：首项换成代理，其余不动",
            with(sfx_list(), |s| {
                s.values
                    .insert(COMPOSITE_SFX, multi(&[SFX_LIST_APO, OTHER]));
            }),
            vec![TAP, host(SFX_LIST_APO)],
            vec![
                lfx(None, &tap()),
                composite(
                    Some(&[SFX_LIST_APO, OTHER]),
                    &[&proxy_of(SFX_LIST_APO), OTHER],
                ),
            ],
        ),
        (
            "组合列表首项与 LFX 相同：共用一个代理",
            with(sfx_list(), |s| {
                s.values.insert(LFX, sz(SFX_LIST_APO));
            }),
            vec![host(SFX_LIST_APO)],
            vec![
                lfx(Some(SFX_LIST_APO), &proxy_of(SFX_LIST_APO)),
                composite(Some(&[SFX_LIST_APO]), &[&proxy_of(SFX_LIST_APO)]),
            ],
        ),
        (
            "单个 SFX 与组合列表并存：两处都换",
            with(sfx_list(), |s| {
                s.values.insert(SFX, sz(SINGLE_SFX_APO));
            }),
            vec![TAP, host(SINGLE_SFX_APO), host(SFX_LIST_APO)],
            vec![
                lfx(None, &tap()),
                sfx(SINGLE_SFX_APO),
                composite(Some(&[SFX_LIST_APO]), &[&proxy_of(SFX_LIST_APO)]),
            ],
        ),
        (
            "单个 SFX 与空的组合列表：空列表不动",
            with(single_sfx(), |s| {
                s.values.insert(COMPOSITE_SFX, multi(&[]));
            }),
            vec![host(SINGLE_SFX_APO)],
            vec![
                lfx(Some(SINGLE_SFX_APO), &proxy_of(SINGLE_SFX_APO)),
                sfx(SINGLE_SFX_APO),
            ],
        ),
        (
            "只有 MFX：新建只含基础 CLSID 的组合列表，先补 DEFAULT 处理模式",
            mfx_only(),
            vec![TAP],
            vec![
                change(SFX_MODES, None, Some(multi(&[DEFAULT_MODE]))),
                lfx(None, &tap()),
                composite(None, &[&tap()]),
            ],
        ),
        (
            "只有组合 MFX/EFX，已有 DEFAULT 处理模式：新建列表，模式不动",
            with(sfx_list(), |s| _ = s.values.remove(&COMPOSITE_SFX)),
            vec![TAP],
            vec![lfx(None, &tap()), composite(None, &[&tap()])],
        ),
        (
            "只有 EFX 与旧式 LFX：LFX 托管，另新建组合列表，空列表也被替换",
            with(legacy(), |s| {
                s.values
                    .insert(fx(pid::EFX), sz("{EEEE0024-0000-4000-8000-000000000024}"));
                s.values.insert(COMPOSITE_SFX, multi(&[]));
            }),
            vec![TAP, host(LEGACY_LFX_APO)],
            vec![
                change(SFX_MODES, None, Some(multi(&[DEFAULT_MODE]))),
                lfx(Some(LEGACY_LFX_APO), &proxy_of(LEGACY_LFX_APO)),
                composite(Some(&[]), &[&tap()]),
            ],
        ),
        (
            "缺 DEFAULT 的处理模式：补在已有模式之后",
            with(mfx_only(), |s| {
                s.values.insert(SFX_MODES, multi(&[RAW_MODE]));
            }),
            vec![TAP],
            vec![
                change(
                    SFX_MODES,
                    Some(multi(&[RAW_MODE])),
                    Some(multi(&[RAW_MODE, DEFAULT_MODE])),
                ),
                lfx(None, &tap()),
                composite(None, &[&tap()]),
            ],
        ),
    ];
    for (name, snapshot, entries, changes) in cases {
        let plan = plan_enable(&snapshot, &OPEN, &catalog(&snapshot))
            .unwrap_or_else(|reasons| panic!("{name}: {reasons:?}"));
        assert_eq!(plan.entries, BTreeMap::from_iter(entries), "{name}");
        assert_eq!(plan.changes, changes, "{name}");
    }
}

const RAW_MODE: &str = "{9E90EA20-B493-4FD1-A1A8-7E1361A956CF}";

#[test]
fn refusal_rules() {
    const EXPAND_SZ: u32 = 2;
    let refused = |snapshot: FxSnapshot, env: Environment, reasons: Vec<Reason>| {
        assert_eq!(
            assess(&snapshot, None, &env, &catalog(&snapshot)),
            Assessment::Unsupported { reasons },
            "{snapshot:?}"
        );
    };
    refused(FxSnapshot::default(), OPEN, vec![Reason::NoEffectStore]);
    refused(
        FxSnapshot {
            sysfx_disabled: true,
            ..single_sfx()
        },
        OPEN,
        vec![Reason::SystemEffectsDisabled],
    );
    for (mut snapshot, key, value) in [
        (
            single_sfx(),
            SFX,
            FxValue::from_raw(EXPAND_SZ, &sz(SINGLE_SFX_APO).to_raw()),
        ),
        (legacy(), LFX, sz("not-a-clsid")),
        (sfx_list(), COMPOSITE_SFX, multi(&["not-a-clsid"])),
        (legacy(), fx(pid::MFX), FxValue::DWord(1)),
        (mfx_only(), SFX_MODES, sz(DEFAULT_MODE)),
    ] {
        let kind = value.kind();
        snapshot.values.insert(key, value);
        refused(
            snapshot,
            OPEN,
            vec![Reason::UnrecognizedValue { key, kind }],
        );
    }
    for changes in [
        vec![(SFX, sz(OTHER))],
        vec![(LFX, sz(OTHER))],
        vec![(LFX, sz(OTHER)), (SFX, sz(OTHER))],
        vec![(COMPOSITE_SFX, multi(&[OTHER, SFX_LIST_APO]))],
    ] {
        let mut snapshot = single_sfx();
        snapshot.values.extend(changes);
        refused(
            snapshot,
            OPEN,
            vec![Reason::HostedEffectMissing { clsid: id(OTHER) }],
        );
    }
    for signature in [SignatureStatus::Unsigned, SignatureStatus::ThirdParty] {
        refused(
            sfx_list(),
            Environment {
                audio_process_protected: true,
                signature,
            },
            vec![Reason::SignatureRejected { signature }],
        );
    }
    for audio_process_protected in [true, false] {
        refused(
            FxSnapshot::default(),
            Environment {
                audio_process_protected,
                signature: SignatureStatus::Invalid,
            },
            vec![Reason::SignatureInvalid, Reason::NoEffectStore],
        );
    }
    let microsoft = Environment {
        audio_process_protected: true,
        signature: SignatureStatus::Microsoft,
    };
    for (mut snapshot, key, value) in [
        (legacy(), fx(pid::POST_MIX), FxValue::DWord(1)),
        (single_sfx(), SFX_MODES, sz(DEFAULT_MODE)),
    ] {
        snapshot.values.insert(key, value);
        assert!(plan_enable(&snapshot, &microsoft, &catalog(&snapshot)).is_ok());
    }
}

#[test]
fn unusable_registrations_are_refused() {
    for (snapshot, hosted) in [(single_sfx(), SINGLE_SFX_APO), (legacy(), LEGACY_LFX_APO)] {
        for (name, edit) in [
            (
                "DLL 不存在",
                (|r: &mut ApoRegistration| r.server_present = false) as fn(&mut ApoRegistration),
            ),
            ("没有音频引擎属性", |r| r.properties = None),
        ] {
            let system = system([]);
            system.external(|w| edit(w.apos.get_mut(&id(hosted)).unwrap()));
            let catalog = Catalog::read([], [&snapshot], &system).unwrap();
            assert_eq!(
                plan_enable(&snapshot, &OPEN, &catalog),
                Err(vec![Reason::HostedEffectMissing { clsid: id(hosted) }]),
                "{name}"
            );
        }
    }
}

fn enabled(snapshot: &FxSnapshot) -> (FxSnapshot, EndpointRecord, Vec<ComponentRegistration>) {
    let plan = plan_enable(snapshot, &OPEN, &catalog(snapshot)).unwrap();
    let after = apply(snapshot, &plan.changes);
    let originals = originals();
    let registrations = plan
        .entries
        .iter()
        .map(|(clsid, hosted)| {
            let registration = match hosted {
                Some(hosted) => ComponentRegistration::proxy(
                    DLL,
                    *hosted,
                    originals[hosted].properties.as_ref().unwrap(),
                ),
                None => ComponentRegistration::wavesprig(DLL),
            };
            assert_eq!(registration.clsid, *clsid);
            registration
        })
        .collect();
    (after, plan.record(READER), registrations)
}

fn apply(snapshot: &FxSnapshot, changes: &[EffectChange]) -> FxSnapshot {
    let mut after = snapshot.clone();
    for c in changes {
        assert_eq!(after.get(&c.key), c.old.as_ref());
        match &c.new {
            Some(v) => after.values.insert(c.key, v.clone()),
            None => after.values.remove(&c.key),
        };
    }
    after
}

fn samples_with_store() -> Vec<FxSnapshot> {
    vec![
        single_sfx(),
        sfx_list(),
        with(sfx_list(), |s| {
            s.values
                .insert(COMPOSITE_SFX, multi(&[SFX_LIST_APO, OTHER]));
        }),
        with(sfx_list(), |s| {
            s.values.insert(SFX, sz(SINGLE_SFX_APO));
            s.values.insert(LFX, sz(LEGACY_LFX_APO));
        }),
        sfx_and_mfx(),
        mfx_only(),
        legacy(),
        empty_store(),
    ]
}

#[test]
fn assessment_reports_unrecorded_entries() {
    let (after, record, components) = enabled(&single_sfx());
    let catalog = catalog_with(&after, &components);
    assert_eq!(
        assess(&after, Some(&record), &OPEN, &catalog),
        Assessment::Enabled
    );

    assert_eq!(
        assess(&after, None, &OPEN, &catalog),
        Assessment::Drifted {
            recorded: false,
            entry_present: true,
            diffs: vec![]
        }
    );
}

#[test]
fn disable_restores_original_or_reverts_only_our_entries() {
    for original in samples_with_store() {
        let (after, record, components) = enabled(&original);
        let catalog = catalog_with(&after, &components);

        let plan = plan_disable(&after, Some(&record), &catalog);
        assert_eq!(plan.merge, Merge::RestoreOriginal);
        assert_eq!(apply(&after, &plan.changes), original);

        let mut recased = after.clone();
        for key in wavesprig_deploy::ENTRY_KEYS {
            match recased.values.get_mut(&key) {
                Some(FxValue::String(text)) => text.make_ascii_lowercase(),
                Some(FxValue::MultiString(list)) => {
                    for text in list {
                        text.make_ascii_lowercase();
                    }
                }
                _ => {}
            }
        }
        let plan = plan_disable(&recased, Some(&record), &catalog);
        assert_eq!(plan.merge, Merge::RestoreOriginal);
        assert_eq!(apply(&recased, &plan.changes), original);

        let prepend = |s: &mut FxSnapshot| {
            let value = s.values.entry(COMPOSITE_SFX).or_insert_with(|| multi(&[]));
            let FxValue::MultiString(list) = value else {
                panic!()
            };
            list.insert(0, OTHER.into());
        };
        let extended = with(after, prepend);
        let plan = plan_disable(&extended, Some(&record), &catalog);
        assert_eq!(plan.merge, Merge::RevertEntries);
        let result = apply(&extended, &plan.changes);
        assert!(
            chain_clsids(&result).all(|id| !catalog.is_ours(id)),
            "{result:?}"
        );
        let mut expected = with(original, prepend);
        // 新建的组合列表只剩他人插入的一项；处理模式是我们补的，他人改动后保留。
        if let Some(Some(modes)) = record.applied.get(&SFX_MODES) {
            expected.values.insert(SFX_MODES, modes.clone());
        }
        assert_eq!(result, expected);
    }
}

#[test]
fn disable_after_overwrite_puts_back_only_remaining_entries() {
    let (after, record, components) = enabled(&single_sfx());
    let catalog = catalog_with(&after, &components);
    let driver = "{22222222-0000-4000-8000-000000000000}";
    let new_sfx = with(after, |s| _ = s.values.insert(SFX, sz(driver)));
    let plan = plan_disable(&new_sfx, Some(&record), &catalog);
    assert_eq!(plan.merge, Merge::RevertEntries);
    assert_eq!(
        plan.changes,
        [change(
            LFX,
            Some(sz(&proxy_of(SINGLE_SFX_APO))),
            Some(sz(SINGLE_SFX_APO))
        )]
    );
    let overwritten = with(new_sfx, |s| _ = s.values.insert(LFX, sz(driver)));
    assert!(
        plan_disable(&overwritten, Some(&record), &catalog)
            .changes
            .is_empty()
    );
}

#[test]
fn repair_replans_from_the_current_chain() {
    let registered = |snapshot: &FxSnapshot, components: &[ComponentRegistration]| {
        let system = system([]);
        system.external(|w| {
            w.apos.insert(id(OTHER), original("NewSFX"));
            for c in components {
                w.components.insert(c.clsid, c.clone());
            }
        });
        let mut catalog = Catalog::read(components, [snapshot], &system).unwrap();
        catalog.look_up_hosted(&system).unwrap();
        catalog
    };

    let (after, record, components) = enabled(&single_sfx());
    let driver = with(after.clone(), |s| _ = s.values.insert(SFX, sz(OTHER)));
    let catalog = registered(&driver, &components);
    let (plan, changes) = plan_repair(&driver, &record, &OPEN, &catalog).unwrap();
    assert_eq!(
        changes,
        [change(SFX, Some(sz(OTHER)), Some(sz(&proxy_of(OTHER))))]
    );
    assert_eq!(
        plan.entries,
        BTreeMap::from([host(SINGLE_SFX_APO), host(OTHER)])
    );
    let repaired = apply(&driver, &changes);
    let record = plan.record(READER);
    assert_eq!(record.original[&LFX], Some(sz(SINGLE_SFX_APO)));
    assert_eq!(record.original[&SFX], Some(sz(OTHER)));
    let components: Vec<_> = components
        .into_iter()
        .chain([ComponentRegistration::proxy(
            DLL,
            id(OTHER),
            original("NewSFX").properties.as_ref().unwrap(),
        )])
        .collect();
    let catalog = registered(&repaired, &components);
    assert_eq!(
        assess(&repaired, Some(&record), &OPEN, &catalog),
        Assessment::Enabled
    );
    let disabled = apply(
        &repaired,
        &plan_disable(&repaired, Some(&record), &catalog).changes,
    );
    assert_eq!(
        disabled,
        with(single_sfx(), |s| _ = s.values.insert(SFX, sz(OTHER)))
    );

    // 他人在组合列表中加了一项：链不用改，记录接受这处改动。
    let (after, record, components) = enabled(&sfx_list());
    let extended = with(after, |s| {
        s.values
            .insert(COMPOSITE_SFX, multi(&[&proxy_of(SFX_LIST_APO), OTHER]));
    });
    let catalog = registered(&extended, &components);
    let (plan, changes) = plan_repair(&extended, &record, &OPEN, &catalog).unwrap();
    assert!(changes.is_empty(), "{changes:?}");
    assert_eq!(
        assess(&extended, Some(&plan.record(READER)), &OPEN, &catalog),
        Assessment::Enabled
    );

    let (_, record, components) = enabled(&legacy());
    let replaced = with(legacy(), |s| _ = s.values.insert(LFX, sz(OTHER)));
    let catalog = registered(&replaced, &components);
    let (plan, changes) = plan_repair(&replaced, &record, &OPEN, &catalog).unwrap();
    assert_eq!(
        changes,
        [change(LFX, Some(sz(OTHER)), Some(sz(&proxy_of(OTHER))))]
    );
    assert_eq!(changes, plan.changes);
}

#[test]
fn effects_appearing_or_vanishing_after_enabling_are_drift() {
    let mfx = fx(pid::MFX);
    let (after, record, components) = enabled(&legacy());
    assert_eq!(record.applied[&SFX], None);
    let added = with(after, |s| _ = s.values.insert(SFX, sz(SINGLE_SFX_APO)));
    let catalog = catalog_with(&added, &components);
    let Assessment::Drifted {
        recorded: true,
        entry_present: true,
        diffs,
    } = assess(&added, Some(&record), &OPEN, &catalog)
    else {
        panic!()
    };
    assert_eq!(diffs.len(), 1);
    let (_, changes) = plan_repair(&added, &record, &OPEN, &catalog).unwrap();
    assert_eq!(
        changes,
        [change(
            SFX,
            Some(sz(SINGLE_SFX_APO)),
            Some(sz(&proxy_of(SINGLE_SFX_APO)))
        )]
    );

    // 没有音效的端点后来有了 MFX：新建 SFX 列表，否则 PID 1 会被忽略。
    let (after, record, components) = enabled(&empty_store());
    let added = with(after, |s| _ = s.values.insert(mfx, sz(MFX_APO)));
    let catalog = catalog_with(&added, &components);
    let (_, changes) = plan_repair(&added, &record, &OPEN, &catalog).unwrap();
    assert_eq!(
        changes,
        [
            change(SFX_MODES, None, Some(multi(&[DEFAULT_MODE]))),
            change(COMPOSITE_SFX, None, Some(multi(&[&tap()]))),
        ]
    );

    // 只有 MFX 的端点后来没了 MFX：撤下新建的列表，否则系统仍按新式链处理而忽略原有的 LFX/GFX。
    let (after, record, components) = enabled(&mfx_only());
    let removed = with(after, |s| _ = s.values.remove(&mfx));
    let catalog = catalog_with(&removed, &components);
    let (plan, changes) = plan_repair(&removed, &record, &OPEN, &catalog).unwrap();
    assert_eq!(
        changes,
        [change(COMPOSITE_SFX, Some(multi(&[&tap()])), None)]
    );
    assert_eq!(plan.entries, BTreeMap::from([TAP]));
}

#[test]
fn orphan_proxies_are_recognized_from_hosts() {
    for original in [sfx_list(), single_sfx(), legacy()] {
        let (after, _, components) = enabled(&original);
        let catalog = catalog_with(&after, &components);
        let unrecorded = Catalog::read([], [&after], &{
            let system = system([]);
            system.external(|w| {
                for c in &components {
                    w.components.insert(c.clsid, c.clone());
                }
            });
            system
        })
        .unwrap();
        for catalog in [&catalog, &unrecorded] {
            assert!(wavesprig_deploy::contains_entry(&after, catalog));
            let record = adopt(&after, catalog, READER);
            assert_eq!(
                assess(&after, Some(&record), &OPEN, catalog),
                Assessment::Enabled
            );
            let plan = plan_disable(&after, Some(&record), catalog);
            assert_eq!(apply(&after, &plan.changes), original);
            let plan = plan_disable(&after, None, catalog);
            assert_eq!(apply(&after, &plan.changes), original);
        }
        // Hosts 与 CLSID 对不上的不是代理。
        let proxy = components.iter().find(|c| c.hosts.is_some()).unwrap();
        let forged = ComponentRegistration {
            hosts: Some(Uuid::from_u128(7)),
            ..proxy.clone()
        };
        let system = system([]);
        system.external(|w| _ = w.components.insert(forged.clsid, forged.clone()));
        let catalog = Catalog::read([], [&after], &system).unwrap();
        assert!(!catalog.is_ours(forged.clsid));
    }
}

#[test]
fn snapshot_from_raw_registry_bytes() {
    let wide = |s: &str| {
        s.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>()
    };
    let sfx = wide(&format!("{SINGLE_SFX_APO}\0"));
    let modes = wide(&format!("{DEFAULT_MODE}\0\0"));
    let raw: Vec<(&str, u32, &[u8])> = vec![
        ("{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5", kind::SZ, &sfx),
        (
            "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5",
            kind::MULTI_SZ,
            &modes,
        ),
        (
            "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5",
            kind::DWORD,
            &[0, 0, 0, 0],
        ),
        ("NotAPropertyKey", kind::SZ, &sfx),
    ];
    let snapshot = FxSnapshot::from_raw(&[], raw.iter().copied());
    assert!(snapshot.store_present);
    assert!(!snapshot.sysfx_disabled);
    assert_eq!(snapshot.values.len(), 3);
    assert_eq!(snapshot.get(&SFX), Some(&sz(SINGLE_SFX_APO)));

    let disabled = FxSnapshot::from_raw(&[FxValue::DWord(1)], raw.iter().copied());
    assert!(disabled.sysfx_disabled);
    let raw_disabled = [(
        "{1DA5D803-D492-4EDD-8C23-E0C0FFEE7F0E},5",
        kind::DWORD,
        &[1u8, 0, 0, 0][..],
    )];
    assert!(FxSnapshot::from_raw(&[], raw_disabled).sysfx_disabled);
}
