#![forbid(unsafe_code)]
//! `cordis.storage@1.0` 契约：由核心 `caller(metadata)` 强隔离的命名空间持久化键值存储。

use cordis_sdk::Result;

#[cordis_sdk::interface(name = "cordis.storage", version = "1.0")]
pub trait Storage: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>>;
    fn put(&self, key: &str, value: Vec<u8>) -> Result<()>;
    fn delete(&self, key: &str) -> Result<bool>;
    fn list(&self, prefix: &str) -> Result<Vec<String>>;
}
