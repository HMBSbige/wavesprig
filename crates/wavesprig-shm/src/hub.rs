use std::{
    fmt,
    ops::Range,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::NonNull,
    sync::Arc,
};

use wavesprig_core::EndpointId;
use wavesprig_transport::{
    CommitError, HUB_SIZE, HubReader, HubWriter, LayoutError, METADATA_SIZE, SharedMemory,
    WritableMemory, segment_name,
};
use windows::{
    Win32::{
        Foundation::{
            E_INVALIDARG, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE,
            INVALID_HANDLE_VALUE, SetLastError, WIN32_ERROR,
        },
        Security::SECURITY_ATTRIBUTES,
        System::{
            Memory::{
                CreateFileMappingW, FILE_MAP, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT,
                MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
                OpenFileMappingW, PAGE_READWRITE, SEC_RESERVE, UnmapViewOfFile, VirtualAlloc,
                VirtualQuery,
            },
            RemoteDesktop::ProcessIdToSessionId,
        },
    },
    core::{Error, HSTRING},
};

use crate::{
    MemoryLock,
    process::current_process,
    qpc_frequency,
    security::{Dacl, Identity, SYSTEM_SID, canonical_sid, owner_of},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Namespace {
    Global,
    Local,
}

impl Namespace {
    pub(crate) fn object_name(self, endpoint: EndpointId) -> String {
        let prefix = match self {
            Self::Global => "Global",
            Self::Local => "Local",
        };
        format!("{prefix}\\{}", segment_name(endpoint))
    }
}

#[derive(Debug)]
pub enum ShmError {
    NoRegisteredReader,
    InvalidReaderSid(String),
    UntrustedOwner(String),
    SizeMismatch(usize),
    Layout(LayoutError),
    Os(Error),
}

impl fmt::Display for ShmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRegisteredReader => {
                f.write_str("no reader is registered for session 0; shared section not created")
            }
            Self::InvalidReaderSid(sid) => write!(f, "invalid reader SID: {sid}"),
            Self::UntrustedOwner(owner) => write!(
                f,
                "a section with the same name was created by untrusted account {owner}"
            ),
            Self::SizeMismatch(size) => write!(
                f,
                "a section with the same name is {size} bytes, expected {HUB_SIZE}"
            ),
            Self::Layout(e) => e.fmt(f),
            // 系统消息随系统语言变化，只给错误码。
            Self::Os(e) => write!(f, "system error 0x{:08X}", e.code().0.cast_unsigned()),
        }
    }
}

impl std::error::Error for ShmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Layout(e) => Some(e),
            Self::Os(e) => Some(e),
            _ => None,
        }
    }
}

impl From<Error> for ShmError {
    fn from(e: Error) -> Self {
        Self::Os(e)
    }
}

// SEC_RESERVE 仅保留地址空间。MEM_COMMIT 对所有视图可见，段销毁前不可撤销。
struct View {
    // 最后一个句柄关闭时段就失去名称，即使视图仍在。
    _handle: OwnedHandle,
    base: NonNull<u8>,
}

impl View {
    fn map(handle: OwnedHandle, access: FILE_MAP) -> Result<Self, ShmError> {
        // SAFETY: 句柄有效；映射整个段。
        let address = unsafe { MapViewOfFile(HANDLE(handle.as_raw_handle()), access, 0, 0, 0) };
        let base = NonNull::new(address.Value.cast()).ok_or_else(Error::from_thread)?;
        let view = Self {
            _handle: handle,
            base,
        };
        let size = view.size()?;
        if size != HUB_SIZE {
            return Err(ShmError::SizeMismatch(size));
        }
        Ok(view)
    }

    // 已提交页和保留页分属不同区域，但同一视图共用 AllocationBase。
    fn size(&self) -> windows::core::Result<usize> {
        let mut size = 0;
        loop {
            let at = self.base.as_ptr().wrapping_add(size);
            let info = query(at)?;
            if info.AllocationBase != self.base.as_ptr().cast() {
                return Ok(size);
            }
            size += info.RegionSize;
        }
    }

    fn committed(&self, range: Range<usize>) -> bool {
        if range.start > range.end || range.end > HUB_SIZE {
            return false;
        }
        let mut at = range.start;
        while at < range.end {
            match query(self.base.as_ptr().wrapping_add(at)) {
                Ok(info) if info.State == MEM_COMMIT => {
                    at = info.BaseAddress.addr() - self.base.addr().get() + info.RegionSize;
                }
                _ => return false,
            }
        }
        true
    }

    fn commit(&self, range: Range<usize>) -> windows::core::Result<()> {
        if range.start > range.end || range.end > HUB_SIZE {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        let start = self.base.as_ptr().wrapping_add(range.start);
        // SAFETY: 范围位于以可写方式映射的保留段视图内；提交不改变已提交页的内容。
        let committed =
            unsafe { VirtualAlloc(Some(start.cast()), range.len(), MEM_COMMIT, PAGE_READWRITE) };
        if committed.is_null() {
            Err(Error::from_thread())
        } else {
            Ok(())
        }
    }

    fn region(&self) -> NonNull<[u8]> {
        NonNull::slice_from_raw_parts(self.base, HUB_SIZE)
    }
}

pub(crate) fn query(address: *const u8) -> windows::core::Result<MEMORY_BASIC_INFORMATION> {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: 只查询地址空间信息，输出缓冲有效。
    if unsafe { VirtualQuery(Some(address.cast()), &raw mut info, size_of_val(&info)) } == 0 {
        return Err(Error::from_thread());
    }
    Ok(info)
}

impl Drop for View {
    fn drop(&mut self) {
        let address = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: self.base.as_ptr().cast(),
        };
        // SAFETY: 地址来自 MapViewOfFile，只解除一次；之后句柄随字段释放关闭。
        let _ = unsafe { UnmapViewOfFile(address) };
    }
}

// SAFETY: 视图与句柄可在线程间转移和共享；对内容的访问只经原子操作。
unsafe impl Send for View {}
// SAFETY: 视图保活期间只通过原子操作并发访问。
unsafe impl Sync for View {}

pub struct SharedHub {
    view: View,
    #[cfg(test)]
    pub(crate) created: bool,
}

impl SharedHub {
    /// 会话 0 只为已登记的读者创建全局段，SYSTEM 和宿主完全控制，读者只读。
    /// 其他会话只允许当前用户访问本地段。复用同名段前须核对所有者和大小。
    pub(crate) fn create<S: AsRef<str>>(
        endpoint: EndpointId,
        readers: impl IntoIterator<Item = S>,
    ) -> Result<Self, ShmError> {
        let me = Identity::current()?;
        let mut session = 0;
        // SAFETY: 输出指针有效。
        unsafe { ProcessIdToSessionId(std::process::id(), &raw mut session) }?;
        if session != 0 {
            let dacl = Dacl {
                full: vec![me.user.clone()],
                read: Vec::new(),
            };
            return Self::create_in(endpoint, Namespace::Local, &dacl, &me);
        }
        let read = readers
            .into_iter()
            .map(|sid| {
                let sid = sid.as_ref();
                canonical_sid(sid).ok_or_else(|| ShmError::InvalidReaderSid(sid.to_owned()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if read.is_empty() {
            return Err(ShmError::NoRegisteredReader);
        }
        let mut full = vec![SYSTEM_SID.to_owned()];
        if me.user != SYSTEM_SID {
            full.push(me.user.clone());
        }
        Self::create_in(endpoint, Namespace::Global, &Dacl { full, read }, &me)
    }

    pub(crate) fn create_in(
        endpoint: EndpointId,
        namespace: Namespace,
        dacl: &Dacl,
        me: &Identity,
    ) -> Result<Self, ShmError> {
        let sd = dacl.descriptor()?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        // SAFETY: 参数均有效；页面文件支持的保留段。先清除错误码以便区分新建与复用。
        let handle = unsafe {
            SetLastError(WIN32_ERROR(0));
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(&raw const attributes),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                HUB_SIZE as u32,
                &HSTRING::from(namespace.object_name(endpoint)),
            )
        }?;
        // SAFETY: 紧接在成功的 CreateFileMappingW 之后读取。
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        // SAFETY: 句柄刚创建，交由 OwnedHandle 关闭。
        let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        if existed {
            let owner = owner_of(HANDLE(handle.as_raw_handle()))?;
            if !me.trusts(&owner) {
                return Err(ShmError::UntrustedOwner(owner));
            }
        }
        let view = View::map(handle, FILE_MAP_WRITE)?;
        view.commit(0..METADATA_SIZE)?;
        Ok(Self {
            view,
            #[cfg(test)]
            created: !existed,
        })
    }

    pub fn lock(self: &Arc<Self>, range: Range<usize>) -> windows::core::Result<MemoryLock> {
        MemoryLock::new(Arc::clone(self), range)
    }

    pub(crate) fn base(&self) -> NonNull<u8> {
        self.view.base
    }
}

// SAFETY: View 保活整个映射，已提交页持续可读，内容只经原子访问。
unsafe impl SharedMemory for SharedHub {
    fn region(&self) -> NonNull<[u8]> {
        self.view.region()
    }

    fn committed(&self, range: Range<usize>) -> bool {
        self.view.committed(range)
    }
}

// SAFETY: FILE_MAP_WRITE 视图可写，MEM_COMMIT 在各视图间生效且不可撤销。
unsafe impl WritableMemory for SharedHub {
    fn commit(&self, range: Range<usize>) -> Result<(), CommitError> {
        self.view.commit(range).map_err(|e| CommitError {
            hresult: e.code().0,
        })
    }
}

pub struct SharedHubView {
    view: View,
}

/// 端点共享段在 `Global\` 与 `Local\` 中的名称。反复打开同一端点时预先构造，打开失败不分配。
pub struct HubName([HSTRING; 2]);

impl HubName {
    pub fn new(endpoint: EndpointId) -> Self {
        Self([Namespace::Global, Namespace::Local].map(|n| n.object_name(endpoint).into()))
    }
}

impl SharedHubView {
    /// 依次尝试 `Global\` 与 `Local\`。两处都不存在时返回 `Ok(None)`。
    pub fn open(name: &HubName) -> Result<Option<Self>, ShmError> {
        let mut failure = None;
        for object in &name.0 {
            match open_named(object, FILE_MAP_READ.0) {
                Ok(handle) => {
                    let view = View::map(handle, FILE_MAP_READ)?;
                    return Ok(Some(Self { view }));
                }
                Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {}
                Err(e) => {
                    failure.get_or_insert(e);
                }
            }
        }
        failure.map_or(Ok(None), |e| Err(e.into()))
    }

    #[cfg(test)]
    pub(crate) fn base(&self) -> NonNull<u8> {
        self.view.base
    }
}

// SAFETY: View 保活，已提交页持续可读，transport 在只读视图上仅做 Relaxed 原子读。
unsafe impl SharedMemory for SharedHubView {
    fn region(&self) -> NonNull<[u8]> {
        self.view.region()
    }

    fn committed(&self, range: Range<usize>) -> bool {
        self.view.committed(range)
    }
}

#[cfg(test)]
pub(crate) fn open_section(
    namespace: Namespace,
    endpoint: EndpointId,
    access: u32,
) -> windows::core::Result<OwnedHandle> {
    open_named(&namespace.object_name(endpoint).into(), access)
}

fn open_named(name: &HSTRING, access: u32) -> windows::core::Result<OwnedHandle> {
    // SAFETY: 名称有效。
    let handle = unsafe { OpenFileMappingW(access, false, name) }?;
    // SAFETY: 句柄刚打开，交由 OwnedHandle 关闭。
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

pub fn open_writer<S: AsRef<str>>(
    endpoint: EndpointId,
    readers: impl IntoIterator<Item = S>,
) -> Result<(Arc<SharedHub>, HubWriter), ShmError> {
    let hub = Arc::new(SharedHub::create(endpoint, readers)?);
    let writer = HubWriter::new(hub.clone(), current_process()?, qpc_frequency())
        .map_err(ShmError::Layout)?;
    Ok((hub, writer))
}

/// 接收端：打开只读视图。共享段尚不存在或尚未初始化时返回 `Ok(None)`。
pub fn open_reader(endpoint: EndpointId) -> Result<Option<HubReader>, ShmError> {
    let Some(view) = SharedHubView::open(&HubName::new(endpoint))? else {
        return Ok(None);
    };
    match HubReader::new(Arc::new(view)) {
        Ok(reader) => Ok(Some(reader)),
        Err(LayoutError::NotReady) => Ok(None),
        Err(e) => Err(ShmError::Layout(e)),
    }
}
