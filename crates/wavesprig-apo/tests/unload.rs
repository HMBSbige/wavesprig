#![cfg(test)]

//! 模块计数是进程全局状态，本测试须独占进程。

use wavesprig_apo::{DllCanUnloadNow, DllGetClassObject};
use wavesprig_simhost::{CLSID, apo::Apo, library::class_factory};
use windows::Win32::Foundation::{S_FALSE, S_OK};

#[test]
fn counts_factories_locks_and_instances() {
    assert_eq!(DllCanUnloadNow(), S_OK);
    let factory = class_factory(DllGetClassObject, CLSID).unwrap();
    assert_eq!(DllCanUnloadNow(), S_FALSE);

    // SAFETY: 成对的 LockServer。
    unsafe { factory.LockServer(true) }.unwrap();
    let aggregated = Apo::aggregated(&factory).unwrap();
    let direct = Apo::direct(&factory).unwrap();
    drop(factory);
    assert_eq!(DllCanUnloadNow(), S_FALSE);
    let factory = class_factory(DllGetClassObject, CLSID).unwrap();
    // SAFETY: 释放上面的锁。
    unsafe { factory.LockServer(false) }.unwrap();
    drop(factory);
    assert_eq!(DllCanUnloadNow(), S_FALSE);

    // 聚合体由最后一个公开接口的 Release 经外层销毁。
    let rt = aggregated.rt.clone();
    drop((aggregated, direct));
    assert_eq!(DllCanUnloadNow(), S_FALSE);
    drop(rt);
    assert_eq!(DllCanUnloadNow(), S_OK);
}
