//! `cordis-registry/v1` 分发索引数据结构与格式校验。

use crate::VerificationReceipt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const REGISTRY_SCHEMA_V1: &str = "cordis-registry/v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistryIndex {
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
    #[serde(default)]
    pub plugins: Vec<RegistryPlugin>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistryPlugin {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub versions: Vec<RegistryVersion>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistryVersion {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_core: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_abi: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inject: Vec<String>,
    #[serde(default)]
    pub artifacts: BTreeMap<String, RegistryArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationReceipt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtifactKind {
    #[serde(rename = "native")]
    Native,
    #[serde(rename = "tar.gz")]
    TarGz,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryArtifact {
    pub kind: ArtifactKind,
    pub url: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
}

impl RegistryIndex {
    /// 校验索引模式版本、插件名称、摘要格式与产物文件名边界。
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != REGISTRY_SCHEMA_V1 {
            return Err(format!(
                "不支持的注册表模式 {}，需要 {REGISTRY_SCHEMA_V1}",
                self.schema
            ));
        }
        for plugin in &self.plugins {
            if !valid_plugin_name(&plugin.name) {
                return Err(format!("非法插件逻辑名：{}", plugin.name));
            }
            if plugin.versions.is_empty() {
                return Err(format!("插件 {} 缺少版本声明", plugin.name));
            }
            for entry in &plugin.versions {
                if entry.version.trim().is_empty() {
                    return Err(format!("插件 {} 存在空版本号", plugin.name));
                }
                if entry.artifacts.is_empty() {
                    return Err(format!(
                        "插件 {}@{} 缺少产物声明",
                        plugin.name, entry.version
                    ));
                }
                for (target, artifact) in &entry.artifacts {
                    if target.trim().is_empty() {
                        return Err(format!(
                            "插件 {}@{} 存在空目标平台键",
                            plugin.name, entry.version
                        ));
                    }
                    if artifact.url.trim().is_empty() {
                        return Err(format!(
                            "插件 {}@{} ({target}) 缺少产物 URL",
                            plugin.name, entry.version
                        ));
                    }
                    if !valid_sha256_hex(&artifact.sha256) {
                        return Err(format!(
                            "插件 {}@{} ({target}) 的 sha256 必须为 64 位小写十六进制",
                            plugin.name, entry.version
                        ));
                    }
                    if let Some(filename) = &artifact.filename {
                        if !valid_filename(filename) {
                            return Err(format!(
                                "插件 {}@{} ({target}) 的 filename 非法：{filename}",
                                plugin.name, entry.version
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// 查找指定逻辑插件的指定版本（缺省取声明的最后一个版本）。
    pub fn find_version(&self, name: &str, version: Option<&str>) -> Option<&RegistryVersion> {
        let plugin = self.plugins.iter().find(|p| p.name == name)?;
        match version {
            Some(target) => plugin.versions.iter().find(|v| v.version == target),
            None => plugin.versions.last(),
        }
    }
}

impl RegistryVersion {
    /// 优先匹配精确目标三元组，其次回退平台无关的 `any`。
    pub fn artifact_for(&self, target: &str) -> Option<(&str, &RegistryArtifact)> {
        self.artifacts
            .get_key_value(target)
            .or_else(|| self.artifacts.get_key_value("any"))
            .map(|(k, v)| (k.as_str(), v))
    }
}

pub fn valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_index() -> RegistryIndex {
        let mut artifacts = BTreeMap::new();
        artifacts.insert(
            "any".into(),
            RegistryArtifact {
                kind: ArtifactKind::TarGz,
                url: "plugins/demo/1.0.0/demo.tar.gz".into(),
                sha256: "a".repeat(64),
                size: Some(128),
                filename: Some("demo.tar.gz".into()),
            },
        );
        RegistryIndex {
            schema: REGISTRY_SCHEMA_V1.into(),
            registry_id: Some("test".into()),
            updated_at: None,
            mirrors: vec!["http://127.0.0.1:8000".into()],
            plugins: vec![RegistryPlugin {
                name: "demo-plugin".into(),
                description: Some("Demo".into()),
                versions: vec![RegistryVersion {
                    version: "1.0.0".into(),
                    requires_core: Some(">=0.1.10,<0.2.0".into()),
                    requires_abi: Some(">=1.2.0,<2.0.0".into()),
                    provides: vec!["demo.service@1.0".into()],
                    inject: vec![],
                    artifacts,
                    verification: None,
                }],
            }],
        }
    }

    #[test]
    fn valid_registry_index_passes_and_resolves_target_fallback() {
        let index = sample_index();
        assert!(index.validate().is_ok());
        let version = index.find_version("demo-plugin", Some("1.0.0")).unwrap();
        let (target, artifact) = version.artifact_for("aarch64-apple-darwin").unwrap();
        assert_eq!(target, "any");
        assert_eq!(artifact.kind, ArtifactKind::TarGz);
    }

    #[test]
    fn registry_validation_rejects_bad_schema_hash_and_filename() {
        let mut bad_schema = sample_index();
        bad_schema.schema = "cordis-registry/v2".into();
        assert!(bad_schema.validate().is_err());

        let mut bad_hash = sample_index();
        bad_hash.plugins[0].versions[0]
            .artifacts
            .get_mut("any")
            .unwrap()
            .sha256 = "not-hex".into();
        assert!(bad_hash.validate().is_err());

        let mut bad_file = sample_index();
        bad_file.plugins[0].versions[0]
            .artifacts
            .get_mut("any")
            .unwrap()
            .filename = Some("../escape.dylib".into());
        assert!(bad_file.validate().is_err());
    }
}
