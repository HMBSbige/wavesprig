//! 测试按线程注入故障，正式构建的 hit 恒为 false。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    Segment,
    HeaderLock,
    StreamLock,
    InstanceLock,
    ModuleLock,
    #[cfg(test)]
    TapPanic,
    #[cfg(test)]
    OpenPanic,
}

#[cfg(not(test))]
#[inline(always)]
pub(crate) fn hit(_: Fault) -> bool {
    false
}

#[cfg(test)]
pub(crate) use injected::{hit, inject};

#[cfg(test)]
mod injected {
    use std::cell::Cell;

    use super::Fault;

    thread_local! {
        static ACTIVE: Cell<Option<Fault>> = const { Cell::new(None) };
    }

    pub(crate) fn hit(fault: Fault) -> bool {
        ACTIVE.get() == Some(fault)
    }

    pub(crate) fn inject(fault: Fault) -> impl Drop {
        struct Reset(Option<Fault>);
        impl Drop for Reset {
            fn drop(&mut self) {
                ACTIVE.set(self.0);
            }
        }
        Reset(ACTIVE.replace(Some(fault)))
    }
}
