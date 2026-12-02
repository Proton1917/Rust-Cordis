use super::{BACKEND, Host};
use crate::host::Inner;
use cordis_abi::{Error, Object, Result};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Context,
    Scope,
    Effect,
}

struct Target {
    host: Weak<Inner>,
    wire: u64,
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static TARGETS: LazyLock<Mutex<HashMap<(Kind, u64), Target>>> = LazyLock::new(Mutex::default);
static OBJECTS: LazyLock<Mutex<HashMap<u64, Arc<Object>>>> = LazyLock::new(Mutex::default);

fn next() -> Result<u64> {
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| Error::new(8, "进程内 ABI 句柄已耗尽"))
}

/// ABI v1 以整数定位宿主。连接内的编号由此租约映射到进程内的唯一编号。
pub(crate) struct Binding {
    pub id: u64,
    registered: Option<Kind>,
}

impl Binding {
    pub fn new(host: &Host, wire: u64, kind: Kind) -> Result<Self> {
        if wire == 0 || BACKEND.get().is_some() {
            return Ok(Self {
                id: wire,
                registered: None,
            });
        }
        // 上下文身份同时出现在运行快照里，保留监管器分配的进程级编号。
        let id = match kind {
            Kind::Context | Kind::Scope => wire,
            Kind::Effect => next()?,
        };
        let mut targets = TARGETS.lock();
        let std::collections::hash_map::Entry::Vacant(entry) = targets.entry((kind, id)) else {
            return Err(Error::new(4, "同一 ABI 句柄已有所有者"));
        };
        entry.insert(Target {
            host: Arc::downgrade(&host.0),
            wire,
        });
        Ok(Self {
            id,
            registered: Some(kind),
        })
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(kind) = self.registered {
            TARGETS.lock().remove(&(kind, self.id));
        }
    }
}

pub(crate) fn resolve(id: u64, kind: Kind) -> Result<(Host, u64)> {
    if let Some(host) = BACKEND.get() {
        return Ok((host.clone(), id));
    }
    TARGETS
        .lock()
        .get(&(kind, id))
        .and_then(|target| Some((Host(target.host.upgrade()?), target.wire)))
        .ok_or_else(|| Error::new(4, "ABI 句柄已释放或类型不匹配"))
}

/// 编码缓冲拥有 ABI 对象引用，各连接在发送时取得自己的出口引用。
pub(super) fn export_object(object: Object) -> Result<u64> {
    if let Some(host) = BACKEND.get() {
        return Ok(host.objects().insert(object));
    }
    let id = next()?;
    OBJECTS.lock().insert(id, Arc::new(object));
    Ok(id)
}

pub(crate) fn import_object(id: u64) -> Result<Object> {
    if let Some(host) = BACKEND.get() {
        return host.objects().import(id);
    }
    let object = OBJECTS
        .lock()
        .get(&id)
        .cloned()
        .ok_or_else(|| Error::new(4, "ABI 对象引用已释放"))?;
    object.try_clone()
}

pub(super) fn release_object(id: u64) -> Result<()> {
    if let Some(host) = BACKEND.get() {
        return host.objects().release(id);
    }
    let object = OBJECTS.lock().remove(&id);
    object
        .map(drop)
        .ok_or_else(|| Error::new(4, "ABI 对象引用已释放"))
}
