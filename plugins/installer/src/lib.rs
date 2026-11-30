#![forbid(unsafe_code)]
//! E2：独立 `installer` 插件，提供 `cordis.installer@1.0`，保持核心零网络依赖。
//!
//! 职责边界：
//! - 唯一拥有远端索引同步、镜像回退、离线缓存、SHA-256 强校验与本地已安装台账；
//! - 实例增删、热替换、自动回滚与票据终态全部交由核心 `cordis.manage@2.0` 决定。

mod cache;
mod fetch;

use cordis_sdk::{
    builtin::{BatchOutcome, DataDir, Manage, Runtime, RuntimeSnapshot},
    prelude::*,
};
use cordis_types::{RegistryArtifact, RegistryIndex, RegistryVersion};
use installer_api::{
    AvailablePlugin, InstallOutcome, InstallRequest, InstalledRecord, Installer, SyncSummary,
    UpgradeRequest,
};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

const CURRENT_ABI_VERSION: &str = "1.2.0";
const DEFAULT_CORE_VERSION: &str = "0.1.11";
const DEFAULT_MAX_ARTIFACT_BYTES: usize = 128 * 1024 * 1024;
const DEFAULT_DOWNLOAD_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_TICKET_TIMEOUT_MS: u64 = 20_000;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// 索引源地址列表（支持 JSON/TOML，`http://`、`https://`、`file://`）。
    pub registries: Vec<String>,
    /// 内网或就近镜像基址列表，下载失败时按序回退。
    pub mirrors: Vec<String>,
    /// 目标三元组覆盖（缺省使用当前宿主编译平台）。
    pub target: Option<String>,
    /// 核心版本声明（用于预检 `requires_core`）。
    pub core_version: String,
    /// 单次下载超时（毫秒）。
    pub download_timeout_ms: u64,
    /// 管理票据等待超时（毫秒）。
    pub ticket_timeout_ms: u64,
    /// 单个产物下载上限（字节）。
    pub max_artifact_bytes: usize,
    /// 组件激活时是否自动同步索引（离线部署可设为 false）。
    pub sync_on_start: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            registries: Vec::new(),
            mirrors: Vec::new(),
            target: None,
            core_version: DEFAULT_CORE_VERSION.into(),
            download_timeout_ms: DEFAULT_DOWNLOAD_TIMEOUT_MS,
            ticket_timeout_ms: DEFAULT_TICKET_TIMEOUT_MS,
            max_artifact_bytes: DEFAULT_MAX_ARTIFACT_BYTES,
            sync_on_start: false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CachedRegistry {
    source_url: String,
    base_url: Option<String>,
    index: RegistryIndexRecord,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RegistryIndexRecord {
    index: RegistryIndex,
}

impl Default for RegistryIndexRecord {
    fn default() -> Self {
        Self {
            index: RegistryIndex {
                schema: cordis_types::REGISTRY_SCHEMA_V1.into(),
                registry_id: None,
                updated_at: None,
                mirrors: Vec::new(),
                plugins: Vec::new(),
            },
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct InstallerState {
    registries: Vec<CachedRegistry>,
    // 磁盘保留来源元数据；活动版本由核心快照中的实例引用决定。
    #[serde(default)]
    sources: BTreeMap<String, BTreeMap<String, InstalledRecord>>,
    // 旧格式只保存当前版本，较早引用的仓库标签和摘要已不可恢复。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    legacy: BTreeSet<String>,
}

struct ResolvedArtifact {
    plugin: String,
    version: String,
    target: String,
    artifact: RegistryArtifact,
    index_base: Option<String>,
    mirrors: Vec<String>,
}

struct InstallerService {
    context: Context,
    manage: Service<dyn Manage>,
    runtime: Service<dyn Runtime>,
    config: Config,
    target: String,
    data_dir: PathBuf,
    state_path: PathBuf,
    state: Mutex<InstallerState>,
}

impl InstallerService {
    fn update_state(&self, edit: impl FnOnce(&mut InstallerState)) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        edit(&mut next);
        cache::atomic_write_json(&self.state_path, &next)?;
        *state = next;
        Ok(())
    }

    fn remember(
        &self,
        instance: &str,
        resolved: &ResolvedArtifact,
        reference: &str,
    ) -> Result<InstalledRecord> {
        let mut current = self.state.lock().unwrap();
        if let Some(record) = current
            .sources
            .get(instance)
            .and_then(|records| records.get(reference))
        {
            return Ok(record.clone());
        }
        let record = InstalledRecord {
            instance: instance.to_owned(),
            plugin: resolved.plugin.clone(),
            version: resolved.version.clone(),
            target: resolved.target.clone(),
            sha256: resolved.artifact.sha256.clone(),
            reference: reference.to_owned(),
            group: None,
        };
        let mut next = current.clone();
        next.sources
            .entry(instance.to_owned())
            .or_default()
            .insert(reference.to_owned(), record.clone());
        cache::atomic_write_json(&self.state_path, &next)?;
        *current = next;
        Ok(record)
    }

    fn installed(&self, snapshot: &RuntimeSnapshot) -> BTreeMap<String, InstalledRecord> {
        self.state.lock().unwrap().installed(snapshot)
    }
}

impl InstallerState {
    fn installed(&self, snapshot: &RuntimeSnapshot) -> BTreeMap<String, InstalledRecord> {
        snapshot
            .instances
            .iter()
            .filter(|instance| instance.page_of.is_none())
            .filter_map(|instance| {
                let reference = instance.reference.as_ref()?;
                let origins = self.sources.get(&instance.name)?;
                let known = origins
                    .get(reference)
                    .or_else(|| self.sources.values().find_map(|s| s.get(reference)));
                let mut record = match known {
                    Some(record) => record.clone(),
                    None if self.legacy.contains(&instance.name) => {
                        let pkg = snapshot
                            .available_plugins
                            .iter()
                            .find(|p| &p.reference == reference)?;
                        InstalledRecord {
                            instance: instance.name.clone(),
                            reference: reference.clone(),
                            plugin: pkg.name.clone(),
                            version: pkg.version.clone(),
                            target: String::new(),
                            sha256: String::new(),
                            group: None,
                        }
                    }
                    None => return None,
                };
                record.instance.clone_from(&instance.name);
                record.group = (!instance.group.is_empty()).then(|| instance.group.clone());
                Some((instance.name.clone(), record))
            })
            .collect()
    }
}

impl InstallerService {
    fn resolve_artifact(&self, plugin: &str, version: Option<&str>) -> Result<ResolvedArtifact> {
        let guard = self.state.lock().unwrap();
        for cached in &guard.registries {
            if let Some(entry) = cached.index.index.find_version(plugin, version) {
                self.check_compatibility(plugin, entry)?;
                let (matched_target, artifact) =
                    entry.artifact_for(&self.target).ok_or_else(|| {
                        Error::new(
                            3,
                            format!(
                                "插件 {plugin}@{} 不支持目标平台 {}",
                                entry.version, self.target
                            ),
                        )
                    })?;
                let mut mirrors = self.config.mirrors.clone();
                for mirror in &cached.index.index.mirrors {
                    if !mirrors.contains(mirror) {
                        mirrors.push(mirror.clone());
                    }
                }
                return Ok(ResolvedArtifact {
                    plugin: plugin.to_owned(),
                    version: entry.version.clone(),
                    target: matched_target.to_owned(),
                    artifact: artifact.clone(),
                    index_base: cached.base_url.clone(),
                    mirrors,
                });
            }
        }
        Err(Error::new(
            3,
            match version {
                Some(v) => format!("索引中未找到插件 {plugin}@{v}"),
                None => format!("索引中未找到插件 {plugin}"),
            },
        ))
    }

    fn check_compatibility(&self, plugin: &str, version: &RegistryVersion) -> Result<()> {
        if let Some(req_str) = &version.requires_core {
            let req = VersionReq::parse(req_str)
                .map_err(|e| Error::new(2, format!("非法 requires_core 范围 {req_str}: {e}")))?;
            let core_ver = Version::parse(&self.config.core_version)
                .map_err(|e| Error::new(2, format!("非法 core_version： {e}")))?;
            if !req.matches(&core_ver) {
                return Err(Error::new(
                    2,
                    format!(
                        "插件 {plugin}@{} 要求核心 {req_str}，当前核心 {core_ver}",
                        version.version
                    ),
                ));
            }
        }
        if let Some(req_str) = &version.requires_abi {
            let req = VersionReq::parse(req_str)
                .map_err(|e| Error::new(2, format!("非法 requires_abi 范围 {req_str}: {e}")))?;
            let abi_ver = Version::parse(CURRENT_ABI_VERSION).expect("static ABI semver");
            if !req.matches(&abi_ver) {
                return Err(Error::new(
                    2,
                    format!(
                        "插件 {plugin}@{} 要求 ABI {req_str}，当前 ABI {abi_ver}",
                        version.version
                    ),
                ));
            }
        }
        Ok(())
    }

    async fn install_source(&self, resolved: &ResolvedArtifact) -> Result<(String, bool)> {
        let cached_source = cache::try_cached_source(&self.data_dir, &resolved.artifact)?;
        let cached = cached_source.is_some();
        let source = match cached_source {
            Some(source) => source,
            None => {
                let candidates = fetch::resolve_candidates(
                    &resolved.artifact.url,
                    resolved.index_base.as_deref(),
                    &resolved.mirrors,
                );
                let timeout = Duration::from_millis(self.config.download_timeout_ms);
                let (_source_url, bytes) = fetch::fetch_with_fallback(
                    &candidates,
                    timeout,
                    self.config.max_artifact_bytes,
                )
                .await?;
                cache::verify_and_store(&self.data_dir, &resolved.artifact, &bytes)?
            }
        };
        let reference = self.manage.install(&source.path.to_string_lossy()).await?;
        Ok((reference, cached))
    }

    async fn wait_ticket(&self, ticket_id: &str) -> Result<BatchOutcome> {
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(self.config.ticket_timeout_ms);
        loop {
            if let Some(outcome) = self.manage.result(ticket_id)?
                && outcome.state != "pending"
            {
                return Ok(outcome);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(Error::new(6, format!("等待管理票据 {ticket_id} 终态超时")));
            }
            self.context.sleep(Duration::from_millis(30)).await?;
        }
    }
}

fn parse_registry_index(bytes: &[u8]) -> Result<RegistryIndex> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| Error::new(2, format!("注册表索引不是有效 UTF-8：{e}")))?;
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text).trim_start();
    let index: RegistryIndex = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed)
            .map_err(|e| Error::new(2, format!("解析 JSON 索引失败：{e}")))?
    } else {
        toml::from_str(trimmed).map_err(|e| Error::new(2, format!("解析 TOML 索引失败：{e}")))?
    };
    index.validate().map_err(|e| Error::new(2, e))?;
    Ok(index)
}

fn json_to_cbor(value: serde_json::Value) -> cordis_sdk::CborValue {
    match value {
        serde_json::Value::Null => cordis_sdk::CborValue::Null,
        serde_json::Value::Bool(b) => cordis_sdk::CborValue::Bool(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                cordis_sdk::CborValue::Integer(i.into())
            } else if let Some(u) = n.as_u64() {
                cordis_sdk::CborValue::Integer(u.into())
            } else {
                cordis_sdk::CborValue::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => cordis_sdk::CborValue::Text(s),
        serde_json::Value::Array(items) => {
            cordis_sdk::CborValue::Array(items.into_iter().map(json_to_cbor).collect())
        }
        serde_json::Value::Object(map) => cordis_sdk::CborValue::Map(
            map.into_iter()
                .map(|(k, v)| (cordis_sdk::CborValue::Text(k), json_to_cbor(v)))
                .collect(),
        ),
    }
}

fn host_target() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else {
        "any"
    }
}

#[cordis_sdk::interface]
impl Installer for InstallerService {
    async fn sync(&self) -> Result<SyncSummary> {
        if self.config.registries.is_empty() {
            return Err(Error::new(2, "未配置任何 registries 索引地址"));
        }
        let timeout = Duration::from_millis(self.config.download_timeout_ms);
        let mut refreshed = Vec::new();
        let mut total_plugins = 0u32;
        let mut total_versions = 0u32;
        for url in &self.config.registries {
            let candidates = fetch::resolve_candidates(url, None, &self.config.mirrors);
            let (used_url, bytes) =
                fetch::fetch_with_fallback(&candidates, timeout, self.config.max_artifact_bytes)
                    .await?;
            let index = parse_registry_index(&bytes)?;
            total_plugins = total_plugins.saturating_add(index.plugins.len() as u32);
            for plugin in &index.plugins {
                total_versions = total_versions.saturating_add(plugin.versions.len() as u32);
            }
            refreshed.push(CachedRegistry {
                base_url: fetch::base_dir_url(&used_url),
                source_url: used_url,
                index: RegistryIndexRecord { index },
            });
        }
        let sources = refreshed.len() as u32;
        self.update_state(|state| state.registries = refreshed)?;
        Ok(SyncSummary {
            sources,
            plugins: total_plugins,
            versions: total_versions,
        })
    }

    fn list_available(&self) -> Result<Vec<AvailablePlugin>> {
        let state = self.state.lock().unwrap();
        let mut merged = BTreeMap::<String, AvailablePlugin>::new();
        for cached in &state.registries {
            for plugin in &cached.index.index.plugins {
                let entry = merged
                    .entry(plugin.name.clone())
                    .or_insert_with(|| AvailablePlugin {
                        name: plugin.name.clone(),
                        description: plugin.description.clone(),
                        versions: Vec::new(),
                    });
                for version in &plugin.versions {
                    if version.artifact_for(&self.target).is_some()
                        && !entry.versions.contains(&version.version)
                    {
                        entry.versions.push(version.version.clone());
                    }
                }
            }
        }
        Ok(merged
            .into_values()
            .filter(|p| !p.versions.is_empty())
            .collect())
    }

    fn list_installed(&self) -> Result<Vec<InstalledRecord>> {
        Ok(self
            .installed(&self.runtime.snapshot()?)
            .into_values()
            .collect())
    }

    async fn install(&self, request: InstallRequest) -> Result<InstallOutcome> {
        let resolved = self.resolve_artifact(&request.plugin, request.version.as_deref())?;
        let config_cbor = match &request.config_json {
            Some(raw) if !raw.trim().is_empty() => {
                let parsed: serde_json::Value = serde_json::from_str(raw)
                    .map_err(|e| Error::new(2, format!("无效 config_json：{e}")))?;
                json_to_cbor(parsed)
            }
            _ => cordis_sdk::CborValue::Map(Vec::new()),
        };

        let (reference, cached) = self.install_source(&resolved).await?;
        let origin = self.remember(&request.instance, &resolved, &reference)?;
        let ticket = self
            .manage
            .add(
                &request.instance,
                &reference,
                request.group.clone(),
                config_cbor,
            )
            .await?;
        let outcome = self.wait_ticket(&ticket.id).await?;
        Ok(InstallOutcome {
            instance: request.instance,
            plugin: origin.plugin,
            version: origin.version,
            reference,
            ticket: ticket.id,
            state: outcome.state,
            cached,
            error: outcome.error,
        })
    }

    async fn upgrade(&self, request: UpgradeRequest) -> Result<InstallOutcome> {
        let current = self
            .installed(&self.runtime.snapshot()?)
            .remove(&request.instance);
        let plugin_name = match request.plugin {
            Some(name) => name,
            None => current
                .as_ref()
                .map(|record| record.plugin.clone())
                .ok_or_else(|| {
                    Error::new(
                        3,
                        format!(
                            "实例 {} 未由 installer 登记且未指定 plugin 名称",
                            request.instance
                        ),
                    )
                })?,
        };
        let resolved = self.resolve_artifact(&plugin_name, request.version.as_deref())?;
        let (reference, cached) = self.install_source(&resolved).await?;
        let origin = self.remember(&request.instance, &resolved, &reference)?;
        let ticket = self.manage.replace(&request.instance, &reference).await?;
        let outcome = self.wait_ticket(&ticket.id).await?;
        Ok(InstallOutcome {
            instance: request.instance,
            plugin: origin.plugin,
            version: origin.version,
            reference,
            ticket: ticket.id,
            state: outcome.state,
            cached,
            error: outcome.error,
        })
    }

    async fn rollback(&self, instance: &str) -> Result<InstallOutcome> {
        let ticket = self.manage.rollback(instance).await?;
        let outcome = self.wait_ticket(&ticket.id).await?;
        let snapshot = self.runtime.snapshot()?;
        let current = self.installed(&snapshot).remove(instance);
        let reference = snapshot
            .instances
            .iter()
            .find(|i| i.name == instance && i.page_of.is_none())
            .and_then(|i| i.reference.clone())
            .unwrap_or_default();
        let package = snapshot
            .available_plugins
            .iter()
            .find(|p| p.reference == reference);
        Ok(InstallOutcome {
            instance: instance.to_owned(),
            plugin: current
                .as_ref()
                .map(|r| r.plugin.clone())
                .or_else(|| package.map(|p| p.name.clone()))
                .unwrap_or_default(),
            version: current
                .as_ref()
                .map(|r| r.version.clone())
                .or_else(|| package.map(|p| p.version.clone()))
                .unwrap_or_default(),
            reference,
            ticket: ticket.id,
            state: outcome.state,
            cached: true,
            error: outcome.error,
        })
    }

    async fn uninstall(&self, instance: &str) -> Result<InstallOutcome> {
        let current = self.installed(&self.runtime.snapshot()?).remove(instance);
        let ticket = self.manage.remove(instance).await?;
        let outcome = self.wait_ticket(&ticket.id).await?;
        Ok(InstallOutcome {
            instance: instance.to_owned(),
            plugin: current
                .as_ref()
                .map(|r| r.plugin.clone())
                .unwrap_or_default(),
            version: current
                .as_ref()
                .map(|r| r.version.clone())
                .unwrap_or_default(),
            reference: current
                .as_ref()
                .map(|r| r.reference.clone())
                .unwrap_or_default(),
            ticket: ticket.id,
            state: outcome.state,
            cached: true,
            error: outcome.error,
        })
    }
}

fn load_state(path: &Path) -> Result<InstallerState> {
    match fs::read(path) {
        Ok(bytes) => {
            #[derive(Deserialize)]
            struct Saved {
                #[serde(flatten)]
                state: InstallerState,
                #[serde(default)]
                installed: BTreeMap<String, InstalledRecord>,
            }
            let Saved {
                mut state,
                installed,
            } = serde_json::from_slice(&bytes)
                .map_err(|e| Error::new(2, format!("读取 installer 状态失败：{e}")))?;
            for (name, record) in installed {
                state.legacy.insert(name.clone());
                state
                    .sources
                    .entry(name)
                    .or_default()
                    .insert(record.reference.clone(), record);
            }
            Ok(state)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(InstallerState::default()),
        Err(e) => Err(Error::new(1, format!("读取 installer 状态失败：{e}"))),
    }
}

pub struct InstallerComponent;

impl Component for InstallerComponent {
    const NAME: &'static str = "installer";
    type Config = Config;

    fn inject() -> Inject {
        Inject::new()
            .with::<dyn Manage>()
            .with::<dyn DataDir>()
            .with::<dyn Runtime>()
    }

    fn provides() -> Provides {
        Provides::new().with::<dyn Installer>()
    }

    fn resolve(config: &Config) -> Result<()> {
        if config.download_timeout_ms == 0 || config.ticket_timeout_ms == 0 {
            return Err(Error::new(2, "超时配置必须大于 0"));
        }
        if config.max_artifact_bytes == 0 {
            return Err(Error::new(2, "max_artifact_bytes 必须大于 0"));
        }
        Version::parse(&config.core_version)
            .map_err(|e| Error::new(2, format!("非法 core_version： {e}")))?;
        Ok(())
    }

    async fn apply(ctx: Context, config: Config) -> Result<()> {
        let manage = ctx.get::<dyn Manage>()?;
        let data_dir = ctx
            .data_dir()?
            .canonicalize()
            .map_err(|e| Error::new(1, format!("解析数据目录失败：{e}")))?;
        let state_path = data_dir.join("installer-state.json");
        let saved = load_state(&state_path)?;
        let target = config
            .target
            .clone()
            .unwrap_or_else(|| host_target().to_owned());
        let service = Arc::new(InstallerService {
            context: ctx.clone(),
            manage,
            runtime: ctx.get::<dyn Runtime>()?,
            config: config.clone(),
            target,
            data_dir,
            state_path,
            state: Mutex::new(saved),
        });
        if config.sync_on_start && !config.registries.is_empty() {
            if let Err(problem) = service.sync().await {
                let _ = ctx.log(
                    1,
                    &format!("installer 启动同步失败（保留离线缓存）：{problem}"),
                );
            }
        }
        ctx.provide::<dyn Installer>(service)
    }
}

cordis_sdk::export_plugin!(
    name = "installer",
    version = env!("CARGO_PKG_VERSION"),
    components = [InstallerComponent]
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_and_toml_registry_formats() {
        let json = serde_json::json!({
            "schema": "cordis-registry/v1",
            "registry_id": "local",
            "plugins": [{
                "name": "sample",
                "versions": [{
                    "version": "1.0.0",
                    "artifacts": {
                        "any": {
                            "kind": "tar.gz",
                            "url": "sample.tar.gz",
                            "sha256": "b".repeat(64)
                        }
                    }
                }]
            }]
        });
        let parsed = parse_registry_index(json.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.plugins[0].name, "sample");

        let toml_text = format!(
            "schema = \"cordis-registry/v1\"\n\
             [[plugins]]\n\
             name = \"sample\"\n\
             [[plugins.versions]]\n\
             version = \"1.0.0\"\n\
             [plugins.versions.artifacts.any]\n\
             kind = \"tar.gz\"\n\
             url = \"sample.tar.gz\"\n\
             sha256 = \"{}\"\n",
            "c".repeat(64)
        );
        let parsed_toml = parse_registry_index(toml_text.as_bytes()).unwrap();
        assert_eq!(parsed_toml.plugins[0].name, "sample");
    }

    #[test]
    fn core_crates_have_no_network_dependencies() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for crate_toml in [
            root.join("crates/cordis/Cargo.toml"),
            root.join("crates/cordis-runtime/Cargo.toml"),
        ] {
            let text = fs::read_to_string(&crate_toml).unwrap();
            for forbidden in ["hyper", "reqwest", "axum", "tungstenite", "http ="] {
                assert!(
                    !text.contains(forbidden),
                    "{} 不得包含网络依赖 {forbidden}",
                    crate_toml.display()
                );
            }
        }
    }
}
