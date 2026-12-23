use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::core::HSTRING;

/// 当前线程按系统预置的多媒体任务调度，释放时恢复。
pub struct Mmcss(HANDLE);

impl Mmcss {
    pub fn join(task: &HSTRING) -> windows::core::Result<Self> {
        let mut index = 0;
        // SAFETY: 任务名以 NUL 结尾，输出指针有效。
        unsafe { AvSetMmThreadCharacteristicsW(task, &raw mut index) }.map(Self)
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        // SAFETY: 句柄不可跨线程转移，来自本线程的 AvSetMmThreadCharacteristicsW。
        _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}
