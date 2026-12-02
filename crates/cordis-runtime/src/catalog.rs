//! DOC-15 §4、§9：安装引用、原生描述符探测与插件进程分组。

use crate::{
    cli,
    config::{NativeHost, Result, RuntimeSettings, Unload, parameter},
    deployment::Locations,
    manifest::{self, Entry},
    storage::{self, io_error},
};
use cordis_supervisor::{
    PeerOptions,
    manager::{GroupLaunch, GroupProgram, GroupSpec, RestartPolicy},
};
use cordis_up::payload;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Serialize)]
pub struct Package {
    pub reference: String,
    pub name: String,
    pub version: String,
    pub source: PathBuf,
    pub directory: PathBuf,
    pub entry: Entry,
    #[serde(default)]
    pub web: Option<manifest::Web>,
    pub descriptor: Option<payload::Plugin>,
}

#[derive(Default)]
pub struct Catalog {
    pub packages: BTreeMap<String, Package>,
    rejected: BTreeMap<String, (Option<String>, cordis_up::WireError)>,
}

impl Package {
    pub(crate) fn group(&self, declared: Option<&str>, format_version: u32) -> String {
        declared
            .unwrap_or_else(|| {
                if format_version >= 2 && matches!(self.entry, Entry::Native { .. }) {
                    "native"
                } else {
                    &self.name
                }
            })
            .to_owned()
    }
}

impl Catalog {
    /// DOC-11 §10：按来源建立插件库存，单个来源错误记入诊断并继续其他来源。
    pub async fn discover(
        &mut self,
        directory: &Path,
        options: &RuntimeSettings,
        locations: &Locations,
        previous: &Catalog,
    ) -> Result<()> {
        let mut paths = fs::read_dir(directory)
            .map_err(io_error)?
            .map(|entry| entry.map(|entry| entry.path()).map_err(io_error))
            .collect::<Result<Vec<_>>>()?;
        paths.sort();
        for path in paths {
            let Some(reference) = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
            else {
                continue;
            };
            if reference.starts_with('.') || self.packages.contains_key(&reference) {
                continue;
            }
            // 安装副本按不可变序号发布；当前扫描实际见到同一路径时复用其描述符。
            if directory == locations.installed
                && reference
                    .strip_prefix("installed-")
                    .and_then(|suffix| suffix.split('.').next())
                    .is_some_and(|number| number.parse::<u64>().is_ok())
                && let Some(package) = previous.packages.get(&reference)
                && package.source == path
            {
                self.packages.insert(reference, package.clone());
                continue;
            }
            if path.join("cordis-plugin.toml").is_file() || native(&path) {
                let mut alias = None;
                match inspect_source(reference.clone(), path, options, locations, &mut alias).await
                {
                    Ok(package) => {
                        self.rejected.remove(&reference);
                        self.packages.insert(reference, package);
                    }
                    Err(problem) => {
                        self.rejected.insert(reference, (alias, problem));
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn errors(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.rejected
            .iter()
            .map(|(source, (_, problem))| (source.clone(), problem.to_string()))
    }

    /// DOC-11 §10：优先解析精确引用，逻辑名称存在歧义时返回参数错误。
    pub fn get(&self, reference: &str) -> Result<Package> {
        if let Some(package) = self.packages.get(reference) {
            return Ok(package.clone());
        }
        if let Some((_, cause)) = self.rejected.get(reference) {
            return Err(cordis_up::WireError::new(
                cause.code,
                format!("插件来源 {reference}：{}", cause.message),
            ));
        }
        let mut matches = self.packages.values().filter(|package| {
            package.name == reference && !package.reference.starts_with("installed-")
        });
        let package = matches.next().ok_or_else(|| {
            let failure = self
                .rejected
                .iter()
                .find(|(_, (name, _))| name.as_deref() == Some(reference));
            match failure {
                Some((path, (_, cause))) => cordis_up::WireError::new(
                    cause.code,
                    format!("插件来源 {path}：{}", cause.message),
                ),
                None => missing_reference(reference),
            }
        })?;
        if matches.next().is_some() {
            return Err(parameter(format!(
                "插件 {reference} 有多个来源，请在配置中指定文件或目录名"
            )));
        }
        Ok(package.clone())
    }
}

/// ADR-0032：缺席引用同时报告外部构建目录，帮助调用方定位实际插件产物。
fn missing_reference(reference: &str) -> cordis_up::WireError {
    let message = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(directory) => format!(
            "插件引用 {reference} 缺席；CARGO_TARGET_DIR={} 会改变 Cargo 产物位置，请核对 runtime.plugin_dir。脚手架项目使用 cargo build --target-dir target。",
            PathBuf::from(directory).display()
        ),
        None => format!("插件引用 {reference} 缺席"),
    };
    parameter(message)
}

/// DOC-15 Q0、§9：解析清单后通过独立宿主探测原生库，校验声明的名称和版本。
pub async fn inspect(
    reference: String,
    source: PathBuf,
    options: &RuntimeSettings,
    locations: &Locations,
) -> Result<Package> {
    inspect_source(reference, source, options, locations, &mut None).await
}

async fn inspect_source(
    reference: String,
    source: PathBuf,
    options: &RuntimeSettings,
    locations: &Locations,
    alias: &mut Option<String>,
) -> Result<Package> {
    let source = source.canonicalize().map_err(io_error)?;
    let declaration = if source.is_dir() {
        let declared = manifest::declaration(&storage::read(&source.join("cordis-plugin.toml"))?)?;
        alias.clone_from(&declared.name);
        Some(declared)
    } else {
        None
    };
    let (directory, entry) = if let Some(declared) = &declaration {
        (source.clone(), declared.entry.clone())
    } else {
        (
            source.parent().expect("plugin parent").to_owned(),
            Entry::Native {
                library: source.clone(),
            },
        )
    };
    let entry = match entry {
        Entry::Native { library } => Entry::Native {
            library: native_path(&directory, &library)?,
        },
        other => other,
    };
    let descriptor = if let Entry::Native { library } = &entry {
        let native = native_description(library, &directory, options, locations).await?;
        alias.get_or_insert_with(|| native.name.clone());
        Some(native)
    } else {
        None
    };
    let (name, version, web) = match (declaration, &descriptor) {
        (Some(declared), native) => {
            let info = declared.resolve(
                native
                    .as_ref()
                    .map(|d| (d.name.as_str(), d.version.as_str())),
            )?;
            (info.name, info.version, info.web)
        }
        (None, Some(native)) => (native.name.clone(), native.version.clone(), None),
        (None, None) => return Err(parameter("插件来源缺少清单或原生描述符")),
    };
    Ok(Package {
        reference,
        name,
        version,
        source,
        directory,
        entry,
        web,
        descriptor,
    })
}

/// 文件身份：大小、修改时间与 inode 都相同时视为同一份字节。
#[derive(PartialEq, Serialize, Deserialize)]
struct FileStamp {
    len: u64,
    modified_ns: u128,
    inode: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        let modified_ns = metadata
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
        #[cfg(not(unix))]
        let inode = 0;
        Some(Self {
            len: metadata.len(),
            modified_ns,
            inode,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Described {
    library: FileStamp,
    host: FileStamp,
    descriptor: payload::Plugin,
}

/// 重启时复用描述符：库文件与宿主程序都未变化时跳过探测子进程。
/// macOS 首次加载每份新复制的库都要做签名评估，逐个探测会显著拖慢启动。
async fn native_description(
    library: &Path,
    directory: &Path,
    options: &RuntimeSettings,
    locations: &Locations,
) -> Result<payload::Plugin> {
    let host = match options.native_host.unwrap_or_default() {
        NativeHost::Embedded => std::env::current_exe().map_err(io_error)?,
        NativeHost::Process => cli::executable("cordis-host")?,
    };
    let cache = (!options.require_verified)
        .then(|| locations.cache.join("discovery").join("descriptions.json"));
    let stamps = FileStamp::of(library).zip(FileStamp::of(&host));
    let key = library.to_string_lossy().into_owned();
    let mut known: BTreeMap<String, Described> = cache
        .as_deref()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    if let (Some((library_stamp, host_stamp)), Some(hit)) = (&stamps, known.get(&key))
        && hit.library == *library_stamp
        && hit.host == *host_stamp
    {
        return Ok(hit.descriptor.clone());
    }
    let descriptor = match options.native_host.unwrap_or_default() {
        NativeHost::Embedded => {
            let library_options = embedded_options("discovery", options, locations, Vec::new());
            let inspector = cordis_host::host::Host::embedded(
                library_options,
                tokio::runtime::Handle::current(),
            )
            .map_err(cordis_host::wire::to_wire)?;
            tokio::time::timeout(
                Duration::from_millis(options.lifecycle_timeout_ms),
                inspector.describe_file(library.to_owned()),
            )
            .await
            .map_err(|_| cordis_up::WireError::new(6, "插件描述探测超时"))?
            .map_err(cordis_host::wire::to_wire)?
        }
        NativeHost::Process => {
            probe_description(&host, library, directory, options, locations).await?
        }
    };
    if let (Some(path), Some((library_stamp, host_stamp))) = (cache, stamps) {
        known.retain(|name, _| Path::new(name).exists());
        known.insert(
            key,
            Described {
                library: library_stamp,
                host: host_stamp,
                descriptor: descriptor.clone(),
            },
        );
        // 缓存只影响下次启动速度；写入失败时下次重新探测。
        let _ = fs::create_dir_all(path.parent().expect("discovery directory"))
            .map_err(io_error)
            .and_then(|()| serde_json::to_vec(&known).map_err(parameter))
            .and_then(|bytes| storage::write(&path, &bytes));
    }
    Ok(descriptor)
}

/// DOC-15 Q0、CP-4：描述符来自受限宿主子进程，截止时间和输出上限由进程层执行。
async fn probe_description(
    host: &Path,
    library: &Path,
    directory: &Path,
    options: &RuntimeSettings,
    locations: &Locations,
) -> Result<payload::Plugin> {
    let mut command = vec![
        host.to_string_lossy().into_owned(),
        "--describe".into(),
        library.to_string_lossy().into_owned(),
        "--cache-dir".into(),
        locations
            .cache
            .join("discovery")
            .to_string_lossy()
            .into_owned(),
    ];
    if options.require_verified {
        locations.verification_arguments(&mut command);
    }
    let bytes = cordis_supervisor::run_capture(
        &command,
        directory,
        Duration::from_millis(options.lifecycle_timeout_ms),
        cordis_up::Limits::DEFAULT.max_frame,
    )
    .await?;
    serde_json::from_slice(&bytes).map_err(parameter)
}

/// DOC-15 §4：原生库共享指定宿主，进程插件独占分组，插口冲突在构造命令前返回。
pub fn plan(
    group: &str,
    packages: &[Package],
    project: &Path,
    options: &RuntimeSettings,
    locations: &Locations,
) -> Result<GroupLaunch> {
    let first = packages
        .first()
        .ok_or_else(|| parameter("分组需要至少一个插件"))?;
    let (command, directory, restart) = match &first.entry {
        Entry::Native { .. } => (
            match options.native_host.unwrap_or_default() {
                NativeHost::Embedded => {
                    let libraries = native_libraries(packages)?
                        .into_iter()
                        .map(Path::to_owned)
                        .collect();
                    GroupProgram::Embedded(embedded_options(group, options, locations, libraries))
                }
                NativeHost::Process => {
                    GroupProgram::Process(native_command(group, packages, options, locations)?)
                }
            },
            project.to_owned(),
            RestartPolicy {
                max: options.restart_max,
                backoff: Duration::from_millis(options.restart_backoff_ms),
            },
        ),
        Entry::Process {
            command, restart, ..
        } => {
            if packages.len() != 1 {
                return Err(parameter("一个进程插件独占一个分组"));
            }
            (
                GroupProgram::Process(command.clone()),
                first.directory.clone(),
                RestartPolicy {
                    max: restart.max,
                    backoff: Duration::from_millis(restart.backoff_ms),
                },
            )
        }
        Entry::Web => return Err(cordis_up::WireError::new(3, "网页插件需要网页宿主连接")),
    };
    Ok(GroupSpec {
        name: group.into(),
        command,
        directory,
        peer: PeerOptions::default(),
        restart,
    })
}

/// DOC-15 §4.1：宿主参数包含该组全部库及生命周期策略，原生库代码由宿主执行。
fn native_command(
    group: &str,
    packages: &[Package],
    options: &RuntimeSettings,
    locations: &Locations,
) -> Result<Vec<String>> {
    let mut command = vec![
        cli::executable("cordis-host")?
            .to_string_lossy()
            .into_owned(),
        "--cache-dir".into(),
        locations.cache.join(group).to_string_lossy().into_owned(),
        "--unload".into(),
        match options.unload {
            Unload::Auto | Unload::Never => "never",
            Unload::WhenUnleased => "when-unleased",
        }
        .into(),
        "--request-timeout-ms".into(),
        options.invoke_timeout_ms.to_string(),
    ];
    if options.require_verified {
        locations.verification_arguments(&mut command);
    }
    for library in native_libraries(packages)? {
        command.extend(["--library".into(), library.to_string_lossy().into_owned()]);
    }
    Ok(command)
}

fn native_libraries(packages: &[Package]) -> Result<Vec<&Path>> {
    packages
        .iter()
        .map(|package| match &package.entry {
            Entry::Native { library } => Ok(library.as_path()),
            _ => Err(parameter("一个原生分组需要全部成员使用原生插口")),
        })
        .collect()
}

fn embedded_options(
    group: &str,
    options: &RuntimeSettings,
    locations: &Locations,
    libraries: Vec<PathBuf>,
) -> cordis_host::host::HostOptions {
    use cordis_host::{LibraryOptions, host::HostOptions, lease::UnloadPolicy};
    HostOptions {
        libraries,
        library: LibraryOptions {
            directory: locations.cache.join(group),
            verified_dirs: locations.verified.clone(),
            require_verified: options.require_verified,
            unload: match options.unload {
                Unload::Never => UnloadPolicy::Never,
                Unload::Auto | Unload::WhenUnleased => UnloadPolicy::WhenUnleased,
            },
            allow_panic_abort: false,
        },
        request_timeout: Duration::from_millis(options.invoke_timeout_ms),
        native_workers: 2,
        max_active_callbacks: 64,
        max_callback_bytes: 64 * 1024 * 1024,
    }
}

fn native(path: &Path) -> bool {
    path.is_file()
        && matches!(
            path.extension().and_then(|value| value.to_str()),
            Some("dylib" | "so" | "dll")
        )
}

fn native_path(directory: &Path, library: &Path) -> Result<PathBuf> {
    let library = crate::config::resolve_path(directory, library);
    let resolved = if library.extension().is_some() {
        library
    } else {
        let filename = library
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| parameter("原生库名称需要UTF-8"))?;
        library.with_file_name(format!(
            "{}{filename}.{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_EXTENSION
        ))
    };
    resolved.canonicalize().map_err(io_error)
}
