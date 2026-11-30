//! DOC-15 §9、CP-9：以 TOML 和声明类型解析清单，插口约束在转换边界完成。

use crate::config::{Result, instance_name, parameter, text};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(try_from = "RawManifest")]
pub struct Manifest {
    pub name: String,
    pub version: String,
    #[serde(flatten)]
    pub entry: Entry,
    #[serde(default)]
    pub web: Option<Web>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    name: Option<String>,
    version: Option<String>,
    requires_version: Option<semver::VersionReq>,
    socket: String,
    library: Option<PathBuf>,
    protocol: Option<u32>,
    command: Option<Vec<String>>,
    restart: Option<Restart>,
    web: Option<Web>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "socket", rename_all = "lowercase")]
pub enum Entry {
    Native {
        library: PathBuf,
    },
    Process {
        protocol: u32,
        command: Vec<String>,
        #[serde(default)]
        restart: Restart,
    },
    Web,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Web {
    pub assets: PathBuf,
    pub mount: String,
    pub entry: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Restart {
    pub max: u32,
    pub backoff_ms: u64,
}
impl Default for Restart {
    fn default() -> Self {
        Self {
            max: 5,
            backoff_ms: 500,
        }
    }
}

/// 读取身份已写全的清单。原生源码清单可用 declaration 配合动态库描述符解析。
pub fn parse(bytes: &[u8]) -> Result<Manifest> {
    toml::from_str(text(bytes)?).map_err(parameter)
}

pub struct Declaration {
    pub name: Option<String>,
    pub version: Option<String>,
    pub requires_version: Option<semver::VersionReq>,
    pub entry: Entry,
    pub web: Option<Web>,
}

/// 解析源码清单。原生插件可在描述符探测后补全身份。
pub fn declaration(bytes: &[u8]) -> Result<Declaration> {
    let raw: RawManifest = toml::from_str(text(bytes)?).map_err(parameter)?;
    raw.try_into()
}

impl TryFrom<RawManifest> for Declaration {
    type Error = cordis_up::WireError;
    fn try_from(raw: RawManifest) -> Result<Self> {
        if let Some(name) = &raw.name {
            instance_name(name)?;
        }
        if let Some(version) = &raw.version {
            semver::Version::parse(version).map_err(parameter)?;
        }
        if raw.requires_version.is_some() && raw.socket != "native" {
            return Err(parameter("requires_version 适用于带动态库描述符的原生插件"));
        }
        let entry = match raw.socket.as_str() {
            "native" => {
                let library = raw
                    .library
                    .filter(|path| !path.as_os_str().is_empty())
                    .ok_or_else(|| parameter("原生插件需要库路径"))?;
                if raw.protocol.is_some() || raw.command.is_some() || raw.restart.is_some() {
                    return Err(parameter("原生插件由宿主管理启动与重启"));
                }
                Entry::Native { library }
            }
            "process" => {
                let protocol = cordis_artifact::process_protocol(raw.protocol.map(i64::from))
                    .map_err(parameter)?;
                let command = raw
                    .command
                    .filter(|command| !command.is_empty() && !command[0].is_empty())
                    .ok_or_else(|| parameter("进程插件需要启动命令"))?;
                if raw.library.is_some() {
                    return Err(parameter("进程插件通过启动命令接入"));
                }
                Entry::Process {
                    protocol,
                    command,
                    restart: raw.restart.unwrap_or_default(),
                }
            }
            "web" => {
                if raw.web.is_none() {
                    return Err(parameter("网页插件需要 web 声明"));
                }
                if raw.library.is_some()
                    || raw.protocol.is_some()
                    || raw.command.is_some()
                    || raw.restart.is_some()
                {
                    return Err(parameter("网页插件通过网页宿主接入"));
                }
                Entry::Web
            }
            _ => return Err(parameter("socket 需要 native、process 或 web")),
        };
        Ok(Self {
            name: raw.name,
            version: raw.version,
            requires_version: raw.requires_version,
            entry,
            web: raw.web,
        })
    }
}

impl Declaration {
    /// 原生来源可传入实际描述符中的名称与版本。独立进程和网页由清单给出身份。
    pub fn resolve(self, native: Option<(&str, &str)>) -> Result<Manifest> {
        let (name, version) = match native {
            Some((name, version)) => {
                if !matches!(self.entry, Entry::Native { .. }) {
                    return Err(parameter("进程与网页插件的身份来自清单"));
                }
                let (name, version) = cordis_artifact::resolve_native_identity(
                    self.name.as_deref(),
                    self.version.as_deref(),
                    self.requires_version.as_ref(),
                    name,
                    version,
                )
                .map_err(parameter)?;
                (name.to_owned(), version.to_owned())
            }
            None => {
                let name = self.name.ok_or_else(|| parameter("插件清单缺少 name"))?;
                let version = self
                    .version
                    .ok_or_else(|| parameter("插件清单缺少 version"))?;
                if let Some(range) = &self.requires_version {
                    cordis_artifact::resolve_native_identity(
                        None,
                        None,
                        Some(range),
                        &name,
                        &version,
                    )
                    .map_err(parameter)?;
                }
                (name, version)
            }
        };
        Ok(Manifest {
            name,
            version,
            entry: self.entry,
            web: self.web,
        })
    }
}

impl TryFrom<RawManifest> for Manifest {
    type Error = cordis_up::WireError;
    fn try_from(raw: RawManifest) -> Result<Self> {
        Declaration::try_from(raw)?.resolve(None)
    }
}
