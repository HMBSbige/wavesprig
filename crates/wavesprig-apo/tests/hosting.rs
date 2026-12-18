#![cfg(test)]

//! HKLM 映射与模块计数是进程全局状态，本测试须独占进程。

use std::sync::{
    Arc,
    atomic::{AtomicI32, Ordering},
};

use wavesprig_apo::{DllCanUnloadNow, DllGetClassObject};
use wavesprig_simhost::{
    apo::Apo,
    hosting::TestMachine,
    library::class_factory_for,
    sfx::{Behavior, FakeSfx, PROBE_IID},
};
use windows::{
    Win32::{
        Foundation::{CLASS_E_CLASSNOTAVAILABLE, S_FALSE, S_OK},
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
    },
    core::{GUID, IUnknown, Interface},
};

#[test]
fn hosted_instance_releases_child_before_itself() {
    const NOT_YET: i32 = -1;

    // SAFETY: 本线程加入 MTA，进程结束前不反初始化。
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .unwrap();
    assert_eq!(DllCanUnloadNow(), S_OK);
    let fake = FakeSfx::new(GUID::new().unwrap(), Behavior::default());
    let _registration = fake.register().unwrap();
    let machine = TestMachine::new().unwrap();
    let proxy = machine.register_proxy(fake.clsid).unwrap();

    // 没有映射时真实的 HKLM 中没有这个代理。
    let missing = class_factory_for(DllGetClassObject, proxy).unwrap_err();
    assert_eq!(missing.code(), CLASS_E_CLASSNOTAVAILABLE);
    let factory = machine
        .overriding(|| class_factory_for(DllGetClassObject, proxy))
        .unwrap()
        .unwrap();

    // 子 APO 析构时本实例必须仍然存活（仍计入模块引用）。记下那一刻 DllCanUnloadNow 的结果。
    let seen = Arc::new(AtomicI32::new(NOT_YET));
    let during = seen.clone();
    fake.on_destroy(move |_| during.store(DllCanUnloadNow().0, Ordering::Release));
    let apo = Apo::aggregated(&factory).unwrap();
    drop(factory);
    let mut forwarded = std::ptr::null_mut();
    // SAFETY: 参数有效；成功时得到一个引用。
    unsafe { apo.identity.query(&PROBE_IID, &raw mut forwarded) }
        .ok()
        .unwrap();
    // SAFETY: 查询成功，接管接口引用。
    let forwarded = unsafe { IUnknown::from_raw(forwarded) };
    drop(apo);
    assert_eq!(DllCanUnloadNow(), S_FALSE);
    assert_eq!(seen.load(Ordering::Acquire), NOT_YET, "子 APO 不应提前析构");
    // 最后一个引用是子 APO 的接口：外层随之销毁本实例，本实例先释放子 APO。
    drop(forwarded);
    assert_eq!(seen.load(Ordering::Acquire), S_FALSE.0);
    assert!(fake.instances().iter().all(|i| i.destroyed()));
    assert_eq!(DllCanUnloadNow(), S_OK);
}
