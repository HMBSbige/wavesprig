//! 共享内存单写多读广播。每个端点一段，每槽一条流；读者游标只存本地，写者不等待读者。
//!
//! # 布局与按需提交
//!
//! 全零即初始状态。页对齐的头部和各槽元数据（控制、游标、描述环）之后，
//! 每槽保留 2 MiB 交错 float32 采样环。块号索引描述环，累计非静音帧数索引采样环。
//!
//! 访问未提交页会使宿主崩溃。构造视图先确认元数据已提交；写者在占槽前提交实际
//! 使用的采样页，发布 ACTIVE 后读者才能附着。读者复查世代、校验容量，并向系统
//! 确认整段采样可读，防止写者漏提交。只为已确认的范围构造引用；映射存续期间
//! 提交不可撤销，换代或写者退出也不影响地址有效性。
//!
//! # 发布与复查
//!
//! 只读映射仅保证不超过 8 字节的 Relaxed 原子读，获取语义用 Acquire 栅栏。
//! 写者先公布 block_reserve（下一块号）和 ring_reserve（环末端），经 Release
//! 栅栏写采样和描述，最后以 Release 写 block_commit。其余块写入均为 Relaxed。
//!
//! - 读 commit 后的 Acquire 栅栏保证已提交块完整可见。
//! - 复制后经 Acquire 栅栏再读 reserve。若复制到覆盖写入，两侧栅栏同步，必看到
//!   对应或更大的 reserve。块 b 仅在 block_reserve ≤ b + 描述容量，且静音或
//!   ring_reserve ≤ 块起点 + 环容量时有效，否则报告缺口。
//! - 占槽 CAS 更新世代后经 Release 栅栏重置游标、写参数，再以 Release 发布 ACTIVE。
//!   读者读取状态后与复查状态前各有 Acquire 栅栏，读到新一代的参数、游标或数据
//!   必能发现换代。世代号为 30 位，假定读者持有期间不回绕；跨映射另核对打开时刻。
//! - 最后一块提交后以 Release 发布 ENDED；读者看到 ENDED 后经 Acquire 栅栏
//!   重读 commit，排空本代余块才返回 [`Read::Ended`]。

#[cfg(not(target_pointer_width = "64"))]
compile_error!(
    "readers rely on 8-byte relaxed atomic loads from read-only mappings; only 64-bit targets are supported"
);

mod diag;
#[cfg(feature = "testing")]
mod heap;
mod layout;
mod memory;
mod reader;
mod sync;
mod writer;

use wavesprig_core::EndpointId;

pub use diag::{Failure, FailureCode, HubDiagnostics};
#[cfg(feature = "testing")]
pub use heap::HeapMemory;
use layout::VERSION;
pub use layout::{BLOCKS_PER_STREAM, HUB_SIZE, METADATA_SIZE, STREAM_SLOTS, ring_frames};
pub use memory::{CommitError, LayoutError, SharedMemory, WritableMemory};
pub use reader::{BlockHeader, HubReader, Read, Start, StreamInfo, StreamReader};
pub use writer::{BlockInfo, HubWriter, OpenError, PushError, Samples, StreamWriter};

/// 端点共享段的名称（不含 `Global\` 或 `Local\` 前缀）。
pub fn segment_name(endpoint: EndpointId) -> String {
    format!("WaveSprig.v{VERSION}.{endpoint}")
}
