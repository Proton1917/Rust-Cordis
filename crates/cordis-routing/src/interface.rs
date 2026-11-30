//! DOC-11 §3、ADR-0041：协议接口名称、主版本键与次版本要求。

use crate::{Result, error};

#[derive(Clone, Debug)]
pub struct Interface {
    pub full: String,
    pub key: String,
    pub minor: u32,
}

impl Interface {
    /// DOC-11 §3：完整接口与主版本标识归一到同一服务键。
    pub fn key(name: &str) -> Result<String> {
        let (service, version) = name
            .rsplit_once('@')
            .ok_or_else(|| error(2, "接口需要名称和版本"))?;
        // 隔离与拦截按主版本选键，允许直接使用 WIT 包的完整发行版本。
        if version.bytes().filter(|&b| b == b'.').count() == 2
            && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        {
            let parsed =
                semver::Version::parse(version).map_err(|problem| error(2, problem.to_string()))?;
            return Self::parse(&format!("{service}@{}.{}", parsed.major, parsed.minor))
                .map(|iface| iface.key);
        }
        if version.contains('.') {
            Self::parse(name).map(|interface| interface.key)
        } else {
            Self::parse(&format!("{name}.0")).map(|interface| interface.key)
        }
    }

    /// DOC-11 §3：格式错误在描述符或请求边界返回，版本解析使用 semver。
    pub fn parse(full: &str) -> Result<Self> {
        let (name, version) = full
            .rsplit_once('@')
            .ok_or_else(|| error(2, "接口需要名称和版本"))?;
        if name.is_empty()
            || !name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
            })
        {
            return Err(error(2, "接口名称需要小写字母、数字、短横线或点"));
        }
        let version = semver::Version::parse(&format!("{version}.0"))
            .map_err(|problem| error(2, problem.to_string()))?;
        let major =
            u32::try_from(version.major).map_err(|problem| error(2, problem.to_string()))?;
        let minor =
            u32::try_from(version.minor).map_err(|problem| error(2, problem.to_string()))?;
        Ok(Self {
            full: full.into(),
            key: format!("{name}@{major}"),
            minor,
        })
    }
}
