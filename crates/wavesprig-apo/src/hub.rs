//! 进程内按端点共享的 Hub：同端点的实例共用一个共享段，最后一个实例释放后关闭。

use std::sync::{Arc, Mutex, PoisonError, Weak};

use wavesprig_core::apo::{READER_SID, READERS_SUBKEY, STATE_KEY};
use wavesprig_core::{EndpointId, Qpc, StreamFormat};
use wavesprig_shm::{MemoryLock, SharedHub, ShmError, is_process_alive, open_writer};
use wavesprig_transport::{Failure, FailureCode, HubWriter, OpenError, StreamWriter};
use windows::{
    Win32::Foundation::E_FAIL,
    core::{Error, HRESULT, Result},
};

use crate::fault::{self, Fault};

static HUBS: Mutex<Vec<Weak<Hub>>> = Mutex::new(Vec::new());

pub(crate) struct Hub {
    endpoint: EndpointId,
    shared: Arc<SharedHub>,
    writer: HubWriter,
    header: Mutex<Option<MemoryLock>>,
}

impl Hub {
    pub(crate) fn acquire(endpoint: EndpointId) -> std::result::Result<Arc<Self>, ShmError> {
        let mut hubs = HUBS.lock().unwrap_or_else(PoisonError::into_inner);
        hubs.retain(|hub| hub.strong_count() > 0);
        if let Some(hub) = hubs
            .iter()
            .filter_map(Weak::upgrade)
            .find(|hub| hub.endpoint == endpoint)
        {
            return Ok(hub);
        }
        if fault::hit(Fault::Segment) {
            return Err(ShmError::Os(Error::from_hresult(E_FAIL)));
        }
        let (shared, writer) = open_writer(endpoint, registered_reader(endpoint).as_deref())?;
        let hub = Arc::new(Self {
            endpoint,
            shared,
            writer,
            header: Mutex::new(None),
        });
        hubs.push(Arc::downgrade(&hub));
        Ok(hub)
    }

    /// 实时路径会写头部诊断，须先锁定。
    pub(crate) fn lock_header(&self) -> Result<()> {
        let mut header = self.header.lock().unwrap_or_else(PoisonError::into_inner);
        if header.is_none() {
            if fault::hit(Fault::HeaderLock) {
                return Err(Error::from_hresult(E_FAIL));
            }
            *header = Some(self.shared.lock(self.writer.header_range())?);
        }
        Ok(())
    }

    pub(crate) fn open_stream(
        &self,
        format: StreamFormat,
        now: Qpc,
    ) -> std::result::Result<StreamWriter, OpenError> {
        self.writer.open_stream(format, now, is_process_alive)
    }

    pub(crate) fn lock_stream(&self, stream: &StreamWriter) -> Result<[MemoryLock; 2]> {
        if fault::hit(Fault::StreamLock) {
            return Err(Error::from_hresult(E_FAIL));
        }
        let [metadata, ring] = stream.memory_ranges().map(|range| self.shared.lock(range));
        Ok([metadata?, ring?])
    }

    pub(crate) fn record(&self, code: FailureCode, hresult: HRESULT, qpc: Qpc) {
        self.writer.record_failure(Failure {
            code,
            hresult: hresult.0,
            qpc,
        });
    }

    pub(crate) fn reject(&self, code: FailureCode, qpc: Qpc) {
        self.writer.reject_stream(Failure {
            code,
            hresult: 0,
            qpc,
        });
    }
}

/// 部署时登记的读者 SID。会话 0 的宿主没有它就不创建共享段；其他会话忽略它。
fn registered_reader(endpoint: EndpointId) -> Option<String> {
    windows_registry::LOCAL_MACHINE
        .open(format!(r"{STATE_KEY}\{READERS_SUBKEY}\{endpoint}"))
        .and_then(|key| key.get_string(READER_SID))
        .ok()
}
