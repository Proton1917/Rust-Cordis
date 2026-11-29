#![forbid(unsafe_code)]
//! E4：`cordis.storage@1.0` 强隔离命名空间存储参考插件。
//!
//! 职责边界（第一性原理推论 2.1 / 2.2）：
//! - 命名空间完全由核心提供的 `cordis_sdk::metadata::caller(metadata)` 唯一决定；
//! - 接口不接受调用方自报的命名空间参数，调用方 A 绝无法读取、列举或覆盖调用方 B 的数据；
//! - 每次写入原子落盘至实例私有数据目录，并支持 `storage.state@1` 热替换状态继承。

use cordis_sdk::{Caller, builtin::DataDir, caller as parse_caller, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};
use storage_api::Storage;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StorageSnapshot {
    /// caller_namespace -> (key -> bytes)
    namespaces: BTreeMap<String, BTreeMap<String, cordis_sdk::Bytes>>,
}

struct StorageEngine {
    state: Mutex<StorageSnapshot>,
    frozen: Frozen,
    file_path: PathBuf,
}

impl StorageEngine {
    fn persist(&self, snapshot: &StorageSnapshot) -> Result<()> {
        let bytes = cordis_sdk::encode(snapshot)?;
        let staged = self.file_path.with_extension("pending");
        let mut file = fs::File::create(&staged)
            .map_err(|e| Error::new(1, format!("创建存储暂存文件失败：{e}")))?;
        let written = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        written
            .and_then(|()| fs::rename(&staged, &self.file_path))
            .map_err(|e| {
                let _ = fs::remove_file(&staged);
                Error::new(1, format!("提交存储文件失败：{e}"))
            })
    }

    fn get_in(&self, namespace: &str, key: &str) -> Result<Option<Vec<u8>>> {
        let guard = self.state.lock().unwrap();
        Ok(guard
            .namespaces
            .get(namespace)
            .and_then(|ns| ns.get(key))
            .map(|b| b.0.clone()))
    }

    fn put_in(&self, namespace: &str, key: &str, value: Vec<u8>) -> Result<()> {
        self.update(namespace, key, Some(value)).map(|_| ())
    }

    fn delete_in(&self, namespace: &str, key: &str) -> Result<bool> {
        self.update(namespace, key, None)
    }

    fn update(&self, namespace: &str, key: &str, value: Option<Vec<u8>>) -> Result<bool> {
        let mut current = self.state.lock().unwrap();
        self.frozen.check()?;
        let mut next = current.clone();
        if let Some(value) = value {
            next.namespaces
                .entry(namespace.to_owned())
                .or_default()
                .insert(key.to_owned(), value.into());
        } else if next
            .namespaces
            .get_mut(namespace)
            .and_then(|ns| ns.remove(key))
            .is_none()
        {
            return Ok(false);
        }
        self.persist(&next)?;
        *current = next;
        Ok(true)
    }

    fn list_in(&self, namespace: &str, prefix: &str) -> Result<Vec<String>> {
        let guard = self.state.lock().unwrap();
        Ok(guard
            .namespaces
            .get(namespace)
            .map(|ns| {
                ns.keys()
                    .filter(|key| key.starts_with(prefix))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }
}

struct ScopedStorage {
    engine: Arc<StorageEngine>,
    namespace: Option<String>,
}

impl ScopedStorage {
    fn require_namespace(&self) -> Result<&str> {
        self.namespace
            .as_deref()
            .ok_or_else(|| Error::new(9, "cordis.storage@1.0 需要核心验证的调用方身份"))
    }
}

#[cordis_sdk::interface]
impl Storage for ScopedStorage {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.engine.get_in(self.require_namespace()?, key)
    }

    fn put(&self, key: &str, value: Vec<u8>) -> Result<()> {
        self.engine.put_in(self.require_namespace()?, key, value)
    }

    fn delete(&self, key: &str) -> Result<bool> {
        self.engine.delete_in(self.require_namespace()?, key)
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.engine.list_in(self.require_namespace()?, prefix)
    }
}

fn caller_namespace(meta: &cordis_sdk::CborValue) -> Option<String> {
    match parse_caller(meta) {
        Ok(Some(Caller::Instance(name))) => Some(format!("instance:{name}")),
        Ok(Some(Caller::PageOf(page_of))) => Some(format!("page:{page_of}")),
        _ => None,
    }
}

fn load_snapshot(
    path: &Path,
    bootstrap: impl FnOnce() -> Result<StorageSnapshot>,
) -> Result<StorageSnapshot> {
    match fs::read(path) {
        Ok(bytes) => cordis_sdk::decode(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bootstrap(),
        Err(e) => Err(Error::new(1, format!("读取持久化存储失败：{e}"))),
    }
}

pub struct StorageComponent;

impl Component for StorageComponent {
    const NAME: &'static str = "storage";
    type Config = EmptyConfig;

    fn inject() -> Inject {
        Inject::new().with::<dyn DataDir>()
    }

    fn provides() -> Provides {
        Provides::new().with::<dyn Storage>()
    }

    fn state() -> StateSchema {
        StateSchema::new("storage.state", 1, 1)
    }

    async fn apply(ctx: Context, _config: EmptyConfig) -> Result<()> {
        let data_dir = ctx.data_dir()?;
        fs::create_dir_all(&data_dir)
            .map_err(|e| Error::new(1, format!("创建存储数据目录失败：{e}")))?;
        let file_path = data_dir.join("storage.cbor");
        let snapshot = load_snapshot(&file_path, || match ctx.inherited_state()? {
            Some(blob) if blob.schema() == "storage.state" && blob.version() == 1 => {
                blob.decode::<StorageSnapshot>()
            }
            Some(_) => Err(Error::new(2, "storage 需要 storage.state 版本 1")),
            None => Ok(StorageSnapshot::default()),
        })?;
        let frozen = Frozen::new();
        let engine = Arc::new(StorageEngine {
            state: Mutex::new(snapshot),
            frozen: frozen.clone(),
            file_path,
        });
        ctx.export_state_with("storage.state", 1, frozen, {
            let engine = engine.clone();
            move || Ok(engine.state.lock().unwrap().clone())
        })?;

        let base: Arc<dyn Storage> = Arc::new(ScopedStorage {
            engine: engine.clone(),
            namespace: None,
        });
        ctx.provide_scoped::<dyn Storage>(Scoped::new(base, move |meta: cordis_sdk::CborValue| {
            Ok(Arc::new(ScopedStorage {
                engine: engine.clone(),
                namespace: caller_namespace(&meta),
            }) as Arc<dyn Storage>)
        }))
    }
}

cordis_sdk::export_plugin!(
    name = "storage",
    tokio = false,
    version = env!("CARGO_PKG_VERSION"),
    components = [StorageComponent]
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_strictly_isolates_namespaces_and_persists() {
        let case = cordis_testkit::cleanup::TestGuard::for_package(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            "storage-isolation",
        );
        let dir = case.directory("storage");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("storage.cbor");

        let engine = StorageEngine {
            state: Mutex::new(StorageSnapshot::default()),
            frozen: Frozen::new(),
            file_path: file.clone(),
        };
        engine
            .put_in("instance:plugin-a", "secret-key", b"alpha".to_vec())
            .unwrap();
        let pending = file.with_extension("pending");
        fs::create_dir(&pending).unwrap();
        assert!(
            engine
                .put_in("instance:plugin-a", "secret-key", b"rejected".to_vec())
                .is_err()
        );
        assert_eq!(
            engine
                .get_in("instance:plugin-a", "secret-key")
                .unwrap()
                .unwrap(),
            b"alpha"
        );
        assert!(engine.delete_in("instance:plugin-a", "secret-key").is_err());
        fs::remove_dir(pending).unwrap();
        engine
            .put_in("instance:plugin-b", "secret-key", b"beta".to_vec())
            .unwrap();

        assert_eq!(
            engine.get_in("instance:plugin-a", "secret-key").unwrap(),
            Some(b"alpha".to_vec())
        );
        assert_eq!(
            engine.get_in("instance:plugin-b", "secret-key").unwrap(),
            Some(b"beta".to_vec())
        );
        assert_eq!(
            engine.list_in("instance:plugin-c", "").unwrap(),
            Vec::<String>::new()
        );

        // Unauthenticated caller fails closed with code 9
        let engine = Arc::new(engine);
        std::thread::scope(|scope| {
            for key in ["first", "second"] {
                let engine = &engine;
                scope.spawn(move || {
                    engine
                        .put_in("parallel", key, key.as_bytes().to_vec())
                        .unwrap()
                });
            }
        });
        let anon = ScopedStorage {
            engine,
            namespace: None,
        };
        assert_eq!(anon.get("secret-key").unwrap_err().code(), 9);

        // Persisted snapshot survives reload
        let reloaded = load_snapshot(&file, || Ok(StorageSnapshot::default())).unwrap();
        assert_eq!(reloaded.namespaces["parallel"].len(), 2);
        assert_eq!(
            reloaded.namespaces["instance:plugin-a"]["secret-key"].0,
            b"alpha"
        );
        case.success();
    }
}
