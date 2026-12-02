//! DOC-15 §12.2、ADR-0036：构建、装配、签名与归档组成一次发布。

mod artifacts;
mod files;
mod platform;
mod plugins;
mod privacy;
mod secrets;
mod signing;

use crate::{Result, tooling};
use artifacts::Artifacts;
use clap::Args;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use toml::{Table, Value};

#[derive(Args)]
pub struct Options {
    #[arg(long, default_value = ".")]
    project: PathBuf,
    #[arg(long, default_value = "dist")]
    out: PathBuf,
    #[arg(long)]
    target: String,
    /// Cargo 编译产物目录，相对路径以项目目录为基准。
    #[arg(long, default_value = "target")]
    target_dir: PathBuf,
    #[arg(long)]
    app: bool,
    #[arg(long)]
    sign: Option<String>,
    #[arg(long, requires = "sign")]
    allow_third_party: bool,
    #[arg(long)]
    runtime_dir: Option<PathBuf>,
    /// 将发布路径隐私检查的命中显式降级为警告。
    #[arg(long)]
    allow_private_paths: bool,
}

struct Plan {
    project: PathBuf,
    configuration: Table,
    build: artifacts::Build,
    web_outputs: BTreeMap<String, PathBuf>,
    settings: Table,
    name: String,
    version: String,
    identifier: String,
    core: PathBuf,
    host: PathBuf,
    embedded: bool,
    platform: platform::Platform,
    descriptions: BTreeMap<PathBuf, Arc<cordis_up::payload::Plugin>>,
    secret_paths: BTreeSet<PathBuf>,
}

/// AU-12：输出目录由本次命令创建；失败保留装配目录与具体错误。
pub async fn run(options: Options) -> Result<()> {
    let mut plan = plan(&options).await?;
    let requested = plugins::requested(&plan.configuration)?;
    for name in plan.build.plugins.keys() {
        if !requested.contains_key(name) {
            return Err(format!("build.plugins 中的 {name} 缺少部署引用").into());
        }
    }
    let mut names = BTreeSet::new();
    for web in &plan.build.web {
        if !requested.contains_key(&web.name) || !names.insert(&web.name) {
            return Err(format!("网页构建 {} 需要唯一的部署引用", web.name).into());
        }
        if web.command.first().is_none_or(String::is_empty) {
            return Err("网页构建需要程序和参数数组".into());
        }
    }
    let target_dir = absolute(&plan.project, &options.target_dir);
    let artifacts =
        artifacts::build(&plan.project, &plan.build, &options.target, &target_dir).await?;
    for web in &plan.build.web {
        let directory = plan.project.join(&web.directory);
        tooling::command(web.command.clone(), &directory, Duration::from_secs(600)).await?;
        let output = directory.join(&web.output).canonicalize()?;
        if !output.is_dir() {
            return Err(format!("网页 {} 的构建输出需要目录", web.name).into());
        }
        plan.web_outputs.insert(web.name.clone(), output);
    }
    let sources = plugins::prepare(&mut plan, &artifacts, requested).await?;
    let out = absolute(&plan.project, &options.out);
    fs::create_dir_all(&out)?;
    let staging = plan.project.join("target/pack");
    fs::create_dir_all(&staging)?;
    let destination = if options.app {
        out.join(format!("{}.app", plan.name))
    } else {
        staging.join(format!("{}-{}-{}", plan.name, plan.version, options.target))
    };
    fs::create_dir(&destination)?;
    let (binaries, deployment) = layout(&destination, options.app)?;
    fs::copy(
        &plan.core,
        binaries.join(plan.platform.executable("cordis")),
    )?;
    if !plan.embedded {
        fs::copy(
            &plan.host,
            binaries.join(plan.platform.executable("cordis-host")),
        )?;
    }
    let runtimes = plugins::runtimes(&plan, &deployment)?;
    let native = plugins::assemble(
        &mut plan,
        &artifacts,
        sources,
        &deployment,
        &runtimes,
        options.app.then_some(binaries.as_path()),
    )?;
    assets(&plan, &deployment)?;
    configuration(&mut plan, &deployment, options.app)?;
    if options.app {
        platform::bundle(&plan, &destination)?;
    }
    let code = platform::code_files(&destination, plan.platform)?;
    signing::sign(&plan, &options, &destination, &binaries, &runtimes, &code).await?;
    plugins::verification::run(&plan, &artifacts, &deployment, &native).await?;
    service(&plan, &binaries, &deployment)?;
    signing::finish(&plan, &options, &destination, &code).await?;
    privacy::check(&destination, options.allow_private_paths)?;
    let delivered = if options.app {
        destination
    } else {
        files::archive(&destination, &out)?
    };
    println!("已生成发布包 {}", delivered.display());
    Ok(())
}

/// ADR-0036：编译与装载都在目标平台执行，版本检查使用发布核心的实际版本。
async fn plan(options: &Options) -> Result<Plan> {
    let platform = platform::Platform::parse(&options.target)?;
    platform.local()?;
    if options.app && !platform.macos() {
        return Err("app 发布格式需要 macOS 目标".into());
    }
    let project = options.project.canonicalize()?;
    let mut configuration: Table =
        toml::from_str(&fs::read_to_string(project.join("cordis.toml"))?)?;
    let format: u32 = configuration
        .get("format_version")
        .cloned()
        .map(Value::try_into)
        .transpose()?
        .unwrap_or(1);
    let build = match format {
        1 => {
            if configuration.contains_key("build") {
                return Err("build 表需要部署格式 2".into());
            }
            let manifest = project.join("Cargo.toml");
            artifacts::Build {
                workspace: manifest.try_exists()?.then_some(manifest),
                ..Default::default()
            }
        }
        2 | 3 => configuration
            .remove("build")
            .map(Value::try_into)
            .transpose()?
            .unwrap_or_default(),
        other => return Err(format!("部署格式 {other} 超出支持的版本 1 至 3").into()),
    };
    let settings = configuration
        .get("pack")
        .map(|value| value.as_table().ok_or("pack 需要 TOML 表"))
        .transpose()?
        .cloned()
        .unwrap_or_default();
    if let Some(overrides) = settings.get("instance_config") {
        let overrides = overrides
            .as_table()
            .ok_or("pack.instance_config 需要 TOML 表")?;
        let instances = configuration
            .get_mut("instance")
            .and_then(Value::as_table_mut)
            .ok_or("pack.instance_config 需要已声明的实例")?;
        for (name, config) in overrides {
            let instance = instances
                .get_mut(name)
                .and_then(Value::as_table_mut)
                .ok_or_else(|| format!("pack.instance_config 引用了未知实例 {name}"))?;
            let config = config
                .as_table()
                .ok_or_else(|| format!("pack.instance_config.{name} 需要 TOML 表"))?;
            instance.insert("config".into(), Value::Table(config.clone()));
        }
    }
    let name = string(&settings, "name")?
        .map(str::to_owned)
        .unwrap_or_else(|| project.file_name().unwrap().to_string_lossy().into_owned());
    if name.is_empty() || Path::new(&name).components().count() != 1 {
        return Err("发布名称需要单个目录名称".into());
    }
    let version = string(&settings, "version")?.unwrap_or("0.1.0").to_owned();
    semver::Version::parse(&version)?;
    let identifier = string(&settings, "identifier")?
        .map(str::to_owned)
        .unwrap_or_else(|| format!("org.cordis.{name}"));
    if identifier.is_empty()
        || !identifier
            .bytes()
            .all(|value| value.is_ascii_alphanumeric() || matches!(value, b'.' | b'-'))
    {
        return Err("pack.identifier 使用英文字母、数字、点和短横线".into());
    }
    let core = tooling::executable("cordis", options.runtime_dir.as_deref())?;
    let declared = configuration
        .get("runtime")
        .and_then(|v| v.get("native_host"))
        .cloned()
        .map(Value::try_into)
        .transpose()?;
    let embedded = cordis_types::NativeHost::for_deployment(format, declared)
        == cordis_types::NativeHost::Embedded;
    let host = tooling::executable("cordis-host", options.runtime_dir.as_deref())?;
    platform.binary(&core)?;
    platform.binary(&host)?;
    core_version(&core, &project, &configuration).await?;
    Ok(Plan {
        project,
        configuration,
        build,
        web_outputs: BTreeMap::new(),
        settings,
        name,
        version,
        identifier,
        core,
        host,
        embedded,
        platform,
        descriptions: BTreeMap::new(),
        secret_paths: BTreeSet::new(),
    })
}

/// DOC-15 §12.2：核心的实际版本满足部署声明后进入产物构建。
async fn core_version(core: &Path, project: &Path, configuration: &Table) -> Result<()> {
    let output = tooling::command(
        vec![core.to_string_lossy().into_owned(), "version".into()],
        project,
        Duration::from_secs(10),
    )
    .await?;
    let output = std::str::from_utf8(&output)?.trim();
    let core_version = semver::Version::parse(
        output
            .strip_prefix("cordis ")
            .ok_or("核心版本输出需要 cordis 前缀")?,
    )?;
    let required = string(configuration, "requires_core")?.unwrap_or("*");
    if !semver::VersionReq::parse(required)?.matches(&core_version) {
        return Err(format!("部署需要核心 {required}，打包核心版本为 {core_version}").into());
    }
    Ok(())
}

/// DOC-15 §12.2：可执行程序与配置分别放在平台约定目录。
fn layout(destination: &Path, app: bool) -> Result<(PathBuf, PathBuf)> {
    let (binaries, deployment) = if app {
        (
            destination.join("Contents/MacOS"),
            destination.join("Contents/Resources"),
        )
    } else {
        (destination.to_owned(), destination.to_owned())
    };
    fs::create_dir_all(&binaries)?;
    fs::create_dir_all(deployment.join("plugins"))?;
    Ok((binaries, deployment))
}

fn configuration(plan: &mut Plan, deployment: &Path, app: bool) -> Result<()> {
    let runtime = plan
        .configuration
        .entry("runtime")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .ok_or("runtime 需要 TOML 表")?;
    runtime.insert("plugin_dir".into(), Value::String("plugins".into()));
    runtime.remove("source_dirs");
    let state = if app {
        string(&plan.settings, "state_dir")?
            .unwrap_or("state")
            .to_owned()
    } else {
        "state".into()
    };
    runtime.insert("state_dir".into(), Value::String(state));
    let settings = plan
        .configuration
        .entry("pack")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .expect("已解析 pack 表");
    settings.insert("app".into(), Value::Boolean(app));
    settings.insert("identifier".into(), Value::String(plan.identifier.clone()));
    settings.remove("instance_config");
    if let Some(paths) = settings
        .get_mut("runtime_paths")
        .and_then(Value::as_table_mut)
    {
        for (name, source) in paths.iter_mut() {
            *source = Value::String(format!("runtimes/{name}"));
        }
    }
    fs::write(
        deployment.join("cordis.toml"),
        toml::to_string_pretty(&plan.configuration)?,
    )?;
    Ok(())
}

/// DOC-15 §12.2：显式资源列表随部署复制，供 HTTP 等插件的配置路径引用。
fn assets(plan: &Plan, deployment: &Path) -> Result<()> {
    let selected = plan
        .settings
        .get("assets")
        .map(|value| value.as_array().ok_or("pack.assets 需要数组"))
        .transpose()?;
    for value in selected.into_iter().flatten() {
        let name = value.as_str().ok_or("资源路径需要字符串")?;
        let path = Path::new(name);
        let reserved = [
            "plugins",
            "runtimes",
            "service",
            ".cordis",
            "state",
            "cordis",
            "cordis.exe",
            "cordis-host",
            "cordis-host.exe",
            "cordis.toml",
        ];
        if path.is_absolute()
            || path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            || path
                .components()
                .next()
                .is_some_and(|part| reserved.iter().any(|name| part.as_os_str() == *name))
        {
            return Err("发布资源使用独立于运行目录的相对路径".into());
        }
        let source = plan.project.join(path);
        if plan.secret_paths.contains(&source.canonicalize()?) {
            continue;
        }
        let destination = deployment.join(path);
        fs::create_dir_all(destination.parent().ok_or("资源需要目录路径")?)?;
        let metadata = fs::metadata(&source)?;
        if metadata.is_dir() {
            fs::create_dir(&destination)?;
            files::copy_tree(&source, &destination, &plan.secret_paths)?;
        } else {
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)?;
            std::io::copy(&mut fs::File::open(source)?, &mut output)?;
            fs::set_permissions(destination, metadata.permissions())?;
        }
    }
    Ok(())
}

fn service(plan: &Plan, binaries: &Path, deployment: &Path) -> Result<()> {
    let directory = deployment.join("service");
    fs::create_dir(&directory)?;
    let core = pathdiff::diff_paths(
        binaries.join(plan.platform.executable("cordis")),
        deployment,
    )
    .ok_or("服务与核心需要共同发布根目录")?;
    if plan.platform.windows() {
        let installer = directory.join("install.cmd");
        fs::write(
            &installer,
            format!(
                "@echo off\r\nsetlocal\r\nfor %%I in (\"%~dp0..\") do set \"PROJECT=%%~fI\"\r\n\"%PROJECT%\\{}\" service install --name \"{}\" --config \"%PROJECT%\\cordis.toml\" %*\r\n",
                core.display(),
                plan.identifier
            ),
        )?;
        return Ok(());
    }
    let installer = directory.join("install.sh");
    fs::write(
        &installer,
        format!(
            "#!/bin/sh\nset -eu\nproject=$(CDPATH= cd -- \"$(dirname -- \"$0\")/..\" && pwd)\nexec \"$project/{}\" service install --name '{}' --config \"$project/cordis.toml\" \"$@\"\n",
            core.display(),
            plan.identifier
        ),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&installer, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn absolute(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        root.join(path)
    }
}

fn string<'a>(table: &'a Table, name: &str) -> Result<Option<&'a str>> {
    table
        .get(name)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| format!("{name} 需要字符串").into())
        })
        .transpose()
}
