#![forbid(unsafe_code)]
//! `cordis.installer@1.0` 契约：面向远端插件索引同步、哈希校验安装、热升级、回滚与卸载。

use cordis_sdk::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSummary {
    pub sources: u32,
    pub plugins: u32,
    pub versions: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailablePlugin {
    pub name: String,
    pub description: Option<String>,
    pub versions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledRecord {
    pub instance: String,
    pub plugin: String,
    pub version: String,
    pub target: String,
    pub sha256: String,
    pub reference: String,
    pub group: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRequest {
    pub instance: String,
    pub plugin: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub config_json: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeRequest {
    pub instance: String,
    #[serde(default)]
    pub plugin: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallOutcome {
    pub instance: String,
    pub plugin: String,
    pub version: String,
    pub reference: String,
    pub ticket: String,
    pub state: String,
    pub cached: bool,
    pub error: Option<String>,
}

#[cordis_sdk::interface(name = "cordis.installer", version = "1.0")]
pub trait Installer: Send + Sync {
    async fn sync(&self) -> Result<SyncSummary>;
    fn list_available(&self) -> Result<Vec<AvailablePlugin>>;
    fn list_installed(&self) -> Result<Vec<InstalledRecord>>;
    async fn install(&self, request: InstallRequest) -> Result<InstallOutcome>;
    async fn upgrade(&self, request: UpgradeRequest) -> Result<InstallOutcome>;
    async fn rollback(&self, instance: &str) -> Result<InstallOutcome>;
    async fn uninstall(&self, instance: &str) -> Result<InstallOutcome>;
}
