#![forbid(unsafe_code)]
//! ADR-0028：运行时、宿主与 SDK 共用的接口数据，序列化形式由各接口版本定义。

mod context;
mod registry;
mod verification;
pub use context::{ContextOptions, Interception, Isolation};
pub use registry::{
    ArtifactKind, REGISTRY_SCHEMA_V1, RegistryArtifact, RegistryIndex, RegistryPlugin,
    RegistryVersion, valid_filename, valid_plugin_name, valid_sha256_hex,
};
pub use verification::{ContractAssertion, ContractReport, VerificationReceipt, VerificationSuite};

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// 原生宿主的位置由部署格式和显式设置共同决定。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum NativeHost {
    #[default]
    Process,
    Embedded,
}

impl NativeHost {
    pub fn for_deployment(format: u32, declared: Option<Self>) -> Self {
        declared.unwrap_or(if format >= 3 {
            Self::Embedded
        } else {
            Self::Process
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LibraryInfo {
    pub id: u64,
    pub name: String,
    pub version: String,
    pub sdk_version: String,
    pub build_info: String,
    pub sequence: u64,
    pub path: PathBuf,
    pub verified: bool,
    pub leases: usize,
    pub quiescent: bool,
    pub retired: bool,
    pub closed: bool,
    pub components: Vec<ComponentInfo>,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub connection: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ComponentInfo {
    pub name: String,
    pub inject: Vec<DependencyInfo>,
    pub provides: Vec<String>,
    pub listens: Vec<String>,
    pub state_schema: String,
    pub state_version_min: u32,
    pub state_version_max: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DependencyInfo {
    pub interface: String,
    pub required: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstanceInfo<F = String> {
    pub name: String,
    pub plugin: String,
    pub component: String,
    pub state: String,
    pub revision: Option<u64>,
    pub bindings: Vec<u64>,
    pub error: Option<F>,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub context: Option<u64>,
    #[serde(default)]
    pub reference: Option<String>,
    /// DOC-15 §11：页面投影所属的部署实例，由核心网页部署事实填写。
    #[serde(default)]
    pub page_of: Option<String>,
}

/// ADR-0052：回滚撤销的候选纪元及确认窗口，仅携带实例身份与时间。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfirmationDiscard {
    pub instances: Vec<String>,
    pub configured_ms: u64,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SwapReport {
    pub plugin: String,
    pub previous_library: u64,
    pub candidate_library: u64,
    pub affected_instances: usize,
    pub pause_ms: u64,
    pub quiescence_ms: Option<u64>,
    #[serde(default)]
    pub committed: bool,
    pub succeeded: bool,
    pub rolled_back: bool,
    pub failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discarded_confirmation: Option<ConfirmationDiscard>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginInfo {
    pub reference: String,
    pub name: String,
    pub version: String,
    pub path: PathBuf,
    pub components: Vec<ComponentInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupInfo<P = String, F = String> {
    pub name: String,
    pub connection: Option<u64>,
    pub pid: Option<u32>,
    pub state: String,
    pub restarts: u32,
    pub plugins: Vec<P>,
    pub error: Option<F>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupReplaceReport<F = String> {
    pub group: String,
    pub previous_connection: u64,
    pub candidate_connection: u64,
    pub affected_instances: usize,
    #[serde(default)]
    pub pause_ms: u64,
    #[serde(default)]
    pub committed: bool,
    pub succeeded: bool,
    pub rolled_back: bool,
    pub failure: Option<F>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discarded_confirmation: Option<ConfirmationDiscard>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessSnapshot<P = String, F = String> {
    pub groups: Vec<GroupInfo<P, F>>,
    pub instances: Vec<InstanceInfo<F>>,
    pub last_replace: Vec<GroupReplaceReport<F>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum LogOrigin {
    Protocol,
    Stderr,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogRecord {
    pub origin: LogOrigin,
    pub connection: u64,
    pub context: u64,
    pub instance: String,
    pub level: u32,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BatchTicket {
    pub id: String,
}

/// 管理队列最近一次操作的内存结果，按调用实例和票据标识关联。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BatchOutcome {
    pub id: String,
    pub caller: String,
    pub state: String,
    pub error: Option<String>,
    /// 执行、恢复或提交后清理的错误码。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discarded_confirmation: Option<ConfirmationDiscard>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeSnapshot {
    pub libraries: Vec<LibraryInfo>,
    pub instances: Vec<InstanceInfo>,
    pub last_swap: Vec<SwapReport>,
    #[serde(default)]
    pub available_plugins: Vec<PluginInfo>,
    #[serde(default)]
    pub groups: Vec<GroupInfo>,
    #[serde(default)]
    pub last_replace: Vec<GroupReplaceReport>,
    #[serde(default)]
    pub last_batch: Vec<BatchOutcome>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub library_sample_errors: BTreeMap<String, String>,
}
