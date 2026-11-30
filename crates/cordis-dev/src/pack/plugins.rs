//! DOC-15 §12.2、ADR-0036：插件引用改写为发布目录，验证结果继续绑定实际库字节。

pub(super) mod verification;

use super::{Artifacts, Plan, absolute, artifacts, files, secrets, string};
use crate::{Result, tooling};
use cordis_up::payload;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use toml::{Table, Value};

pub struct Native {
    pub source: PathBuf,
    pub deployed: PathBuf,
    pub descriptor: Arc<payload::Plugin>,
    pub instances: Vec<Table>,
}

pub(super) struct Source<'a> {
    reference: String,
    path: PathBuf,
    manifest: Option<Table>,
    library: Option<Library<'a>>,
    instances: Vec<Table>,
}

struct Library<'a> {
    source: PathBuf,
    artifact: Option<&'a artifacts::Artifact>,
    descriptor: Arc<payload::Plugin>,
}

/// 同一来源解析的清单、产物和描述符由资源过滤、装配与验证共用。
pub(super) async fn prepare<'a>(
    plan: &mut Plan,
    artifacts: &'a Artifacts,
    requested: BTreeMap<String, Vec<Table>>,
) -> Result<Vec<Source<'a>>> {
    let mut sources = Vec::with_capacity(requested.len());
    for (reference, instances) in requested {
        let path = source(plan, &reference)?;
        let manifest: Option<Table> = if path.is_dir() {
            Some(toml::from_str(&fs::read_to_string(
                path.join("cordis-plugin.toml"),
            )?)?)
        } else {
            None
        };
        let declared = match &manifest {
            None => Some(path.clone()),
            Some(manifest) if string(manifest, "socket")? == Some("native") => {
                let library = string(manifest, "library")?.ok_or("原生清单需要 library")?;
                Some(absolute(&path, Path::new(library)))
            }
            Some(_) => None,
        };
        let mut library = None;
        if let Some(declared) = declared {
            let (source, artifact) = native_library(plan, artifacts, &reference, &declared)?;
            let canonical = source.canonicalize()?;
            let descriptor = match plan.descriptions.entry(canonical) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.get().clone(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    plan.platform.binary(entry.key())?;
                    let payload = tooling::describe(
                        &plan.host,
                        entry.key(),
                        &plan.project,
                        Duration::from_secs(30),
                    )
                    .await?;
                    entry.insert(Arc::new(payload)).clone()
                }
            };
            secrets::collect(plan, &descriptor, &instances)?;
            library = Some(Library {
                source,
                artifact,
                descriptor,
            });
        }
        sources.push(Source {
            reference,
            path,
            manifest,
            library,
            instances,
        });
    }
    Ok(sources)
}

/// AU-12：同一引用复制一次，各实例保留组件、配置与隔离元数据。
pub(super) fn assemble(
    plan: &mut Plan,
    artifacts: &Artifacts,
    sources: Vec<Source<'_>>,
    deployment: &Path,
    runtime_root: &BTreeMap<String, PathBuf>,
    app_binaries: Option<&Path>,
) -> Result<Vec<Native>> {
    let mut mapping = BTreeMap::new();
    let mut native = Vec::new();
    for (index, source) in sources.into_iter().enumerate() {
        let reference = source.reference;
        let target = format!("plugin-{}", index + 1);
        let root = deployment.join("plugins").join(&target);
        fs::create_dir(&root)?;
        let manifest = source.manifest.unwrap_or_default();
        let web_output = plan.web_outputs.get(&reference);
        if web_output.is_some() && !manifest.contains_key("web") {
            return Err(format!("网页构建 {reference} 需要 web 资源声明").into());
        }
        if let Some(library) = source.library {
            assets(plan, &source.path, &root, &manifest, web_output)?;
            native.push(native_package(library, &root, manifest, source.instances)?);
        } else {
            let context = AssemblyContext {
                plan,
                artifacts,
                runtimes: runtime_root,
                app_binaries,
            };
            directory(
                &context,
                &reference,
                &source.path,
                &root,
                manifest,
                web_output,
            )?;
        }
        mapping.insert(reference, target);
    }
    references(&mut plan.configuration, &mapping);
    Ok(native)
}

/// 与运行时共用目录优先级，发布准备和装配解析同一个插件。
fn source(plan: &Plan, reference: &str) -> Result<PathBuf> {
    let paths = crate::tooling::plugin_paths(&plan.project, &plan.configuration, reference)?;
    if let Some(path) = paths
        .iter()
        .find(|path| path.join("cordis-plugin.toml").is_file() || path.is_file())
    {
        return Ok(path.clone());
    }
    if Path::new(reference).extension().is_none() {
        let filename = plan
            .platform
            .library(&artifacts::filename(Path::new(reference))?);
        if let Some(library) = paths
            .iter()
            .map(|path| path.with_file_name(&filename))
            .find(|path| path.is_file())
        {
            return Ok(library);
        }
    }
    Ok(paths[0].clone())
}

fn native_library<'a>(
    plan: &Plan,
    artifacts: &'a Artifacts,
    reference: &str,
    declared: &Path,
) -> Result<(PathBuf, Option<&'a artifacts::Artifact>)> {
    let name = artifacts::filename(declared)?;
    let filename = if declared.extension().is_some() {
        name
    } else {
        plan.platform.library(&name)
    };
    let built = artifacts.select("cdylib", &filename, plan.build.plugins.get(reference))?;
    let path = built
        .map(|artifact| artifact.path.clone())
        .unwrap_or_else(|| declared.with_file_name(filename));
    Ok((path, built))
}

/// DOC-15 §12.2：按部署引用合并同一个库的组件配置。
pub(super) fn requested(configuration: &Table) -> Result<BTreeMap<String, Vec<Table>>> {
    let instances = configuration
        .get("instance")
        .and_then(Value::as_table)
        .ok_or("发布配置需要 instance 表")?;
    let mut requested: BTreeMap<String, Vec<Table>> = BTreeMap::new();
    for instance in instances.values() {
        let instance = instance.as_table().ok_or("实例配置需要 TOML 表")?;
        let reference = string(instance, "plugin")?.ok_or("实例需要 plugin 引用")?;
        requested
            .entry(reference.into())
            .or_default()
            .push(instance.clone());
    }
    Ok(requested)
}

/// ADR-0036：已解析实例使用本轮装配产生的完整引用映射。
fn references(configuration: &mut Table, mapping: &BTreeMap<String, String>) {
    for (_, instance) in configuration
        .get_mut("instance")
        .unwrap()
        .as_table_mut()
        .unwrap()
        .iter_mut()
    {
        let instance = instance.as_table_mut().unwrap();
        let reference = instance["plugin"].as_str().unwrap();
        instance["plugin"] = Value::String(mapping[reference].clone());
    }
}

struct AssemblyContext<'a> {
    plan: &'a Plan,
    artifacts: &'a Artifacts,
    runtimes: &'a BTreeMap<String, PathBuf>,
    app_binaries: Option<&'a Path>,
}

/// DOC-15 §9：目录清单保留原元数据，原生库与进程命令按其插口分别发布。
fn directory(
    context: &AssemblyContext<'_>,
    reference: &str,
    source: &Path,
    destination: &Path,
    mut manifest: Table,
    web_output: Option<&PathBuf>,
) -> Result<()> {
    let plan = context.plan;
    if manifest.contains_key("requires_version") {
        return Err(format!(
            "进程和网页插件 {reference} 需要明确的 version，requires_version 适用于原生插件"
        )
        .into());
    }
    match string(&manifest, "socket")?.ok_or("插件清单需要 socket")? {
        "process" => {
            let declared = manifest
                .get("protocol")
                .map(|v| v.as_integer().ok_or("protocol 需要整数"))
                .transpose()?;
            let protocol = cordis_artifact::process_protocol(declared)?;
            manifest.insert("protocol".into(), Value::Integer(i64::from(protocol)));
            if source.join("Cargo.toml").is_file() {
                assets(plan, source, destination, &manifest, web_output)?;
            } else if let Some(output) = web_output {
                let assets_path = web_assets(&manifest)?.ok_or("网页构建需要 web.assets")?;
                let mut excluded = plan.secret_paths.clone();
                let old = source.join(assets_path);
                if old.try_exists()? {
                    excluded.insert(old.canonicalize()?);
                }
                files::copy_tree(source, destination, &excluded)?;
                files::copy_tree(output, &destination.join(assets_path), &plan.secret_paths)?;
            } else {
                files::copy_tree(source, destination, &plan.secret_paths)?;
            }
            process_command(context, reference, source, destination, &mut manifest)?;
        }
        "web" => {
            if manifest.get("web").is_none() {
                return Err("网页插件需要 web 资源声明".into());
            }
            if plan.build.plugins.contains_key(reference) {
                return Err(format!("网页插件 {reference} 需要网页构建来源").into());
            }
            assets(plan, source, destination, &manifest, web_output)?;
        }
        other => return Err(format!("发布清单需要 native、process 或 web，收到 {other}").into()),
    }
    fs::write(
        destination.join("cordis-plugin.toml"),
        toml::to_string_pretty(&manifest)?,
    )?;
    Ok(())
}

fn native_package(
    library: Library<'_>,
    destination: &Path,
    mut manifest: Table,
    instances: Vec<Table>,
) -> Result<Native> {
    let Library {
        source,
        artifact,
        descriptor,
    } = library;
    if let Some(artifact) = artifact {
        artifact.publish(destination)?;
    }
    let requirement = string(&manifest, "requires_version")?
        .map(semver::VersionReq::parse)
        .transpose()?;
    let (plugin_name, plugin_version) = cordis_artifact::resolve_native_identity(
        string(&manifest, "name")?,
        string(&manifest, "version")?,
        requirement.as_ref(),
        &descriptor.name,
        &descriptor.version,
    )
    .map_err(|e| format!("原生插件 {}：{e}", source.display()))?;
    manifest.remove("requires_version");
    for (name, value) in [("name", plugin_name), ("version", plugin_version)] {
        manifest.insert(name.into(), Value::String(value.into()));
    }
    manifest.insert("socket".into(), Value::String("native".into()));
    let filename = artifacts::filename(&source)?;
    let deployed = destination.join(&filename);
    fs::copy(&source, &deployed)?;
    manifest.insert("library".into(), Value::String(filename));
    fs::write(
        destination.join("cordis-plugin.toml"),
        toml::to_string_pretty(&manifest)?,
    )?;
    Ok(Native {
        source,
        deployed,
        descriptor,
        instances,
    })
}

fn web_assets(manifest: &Table) -> Result<Option<&Path>> {
    if let Some(web) = manifest.get("web").and_then(Value::as_table) {
        let assets = string(web, "assets")?.ok_or("web 需要 assets")?;
        let path = Path::new(assets);
        if path.is_absolute()
            || path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Err("发布 assets 需要插件目录内的相对路径".into());
        }
        return Ok(Some(path));
    }
    Ok(None)
}

fn assets(
    plan: &Plan,
    source: &Path,
    destination: &Path,
    manifest: &Table,
    built: Option<&PathBuf>,
) -> Result<()> {
    if let Some(path) = web_assets(manifest)? {
        let original = source.join(path);
        files::copy_tree(
            built.unwrap_or(&original),
            &destination.join(path),
            &plan.secret_paths,
        )?;
    }
    Ok(())
}

/// DOC-15 §12.2：运行时来源显式声明，解释器入口在复制时确认。
pub(super) fn runtimes(plan: &Plan, deployment: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let selected = plan
        .settings
        .get("runtimes")
        .map(|value| value.as_array().ok_or("runtimes 需要数组"))
        .transpose()?;
    let mut paths = BTreeMap::new();
    let mut requested = BTreeSet::new();
    for runtime in selected.into_iter().flatten() {
        requested.insert(runtime.as_str().ok_or("runtimes 元素需要字符串")?);
    }
    for name in requested {
        let candidates: &[&str] = match (name, plan.platform.windows()) {
            ("python", false) => &["bin/python3"],
            ("node", false) => &["bin/node"],
            ("python", true) => &["python.exe", "bin/python.exe"],
            ("node", true) => &["node.exe", "bin/node.exe"],
            _ => return Err(format!("运行时名称支持 python、node，收到 {name}").into()),
        };
        let sources = plan
            .settings
            .get("runtime_paths")
            .and_then(Value::as_table)
            .ok_or("打包解释器需要 pack.runtime_paths")?;
        let source = string(sources, name)?.ok_or_else(|| format!("runtime_paths 缺少 {name}"))?;
        let source = absolute(&plan.project, Path::new(source));
        let destination = deployment.join("runtimes").join(name);
        files::copy_tree(&source, &destination, &plan.secret_paths)?;
        let binary = candidates
            .iter()
            .map(|relative| destination.join(relative))
            .find(|path| path.is_file())
            .unwrap_or_else(|| destination.join(candidates[0]));
        plan.platform.binary(&binary)?;
        paths.insert(name.to_owned(), binary);
    }
    Ok(paths)
}

fn process_command(
    context: &AssemblyContext<'_>,
    reference: &str,
    source: &Path,
    destination: &Path,
    manifest: &mut Table,
) -> Result<()> {
    let AssemblyContext {
        plan,
        artifacts,
        runtimes,
        app_binaries,
    } = *context;
    let command = manifest
        .get_mut("command")
        .and_then(Value::as_array_mut)
        .ok_or("进程清单需要 command 数组")?;
    let first = command
        .first()
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("command 需要启动程序")?;
    let name = artifacts::filename(Path::new(first))?;
    let base_name = name
        .strip_suffix(".exe")
        .unwrap_or(&name)
        .to_ascii_lowercase();
    let selection = plan.build.plugins.get(reference);
    if selection.is_some() && matches!(base_name.as_str(), "python" | "python3" | "node") {
        return Err(format!("进程插件 {reference} 的解释器与 Cargo 可执行目标冲突").into());
    }
    let runtime = match base_name.as_str() {
        "python" | "python3" => runtimes.get("python"),
        "node" => runtimes.get("node"),
        _ => None,
    };
    if let Some(runtime) = runtime {
        command[0] = Value::String(
            pathdiff::diff_paths(runtime, destination)
                .ok_or("解释器与插件需要共同发布根目录")?
                .to_string_lossy()
                .into_owned(),
        );
    } else if matches!(base_name.as_str(), "python" | "python3" | "node") {
        return Ok(());
    } else if let Some(binary) =
        artifacts.select("bin", &plan.platform.executable(&name), selection)?
    {
        plan.platform.binary(&binary.path)?;
        let filename = plan.platform.executable(&name);
        let executable = window_binary(&filename, destination, app_binaries);
        fs::copy(&binary.path, &executable)?;
        binary.publish(destination)?;
        command[0] = Value::String(relative_command(&executable, destination)?);
    } else {
        let binary = absolute(source, Path::new(first));
        if binary.is_file() {
            if Path::new(first).is_absolute()
                || source.join("Cargo.toml").is_file()
                || (base_name == "cordis-window" && app_binaries.is_some())
            {
                let executable = window_binary(&name, destination, app_binaries);
                let copied = destination.join(first);
                fs::copy(binary, &executable)?;
                let inside = !Path::new(first).is_absolute()
                    && !Path::new(first)
                        .components()
                        .any(|part| part == std::path::Component::ParentDir);
                if inside && !source.join("Cargo.toml").is_file() && executable != copied {
                    fs::remove_file(copied)?;
                }
                command[0] = Value::String(relative_command(&executable, destination)?);
            }
        } else if Path::new(first).is_absolute() {
            return Err(format!("进程程序缺席：{first}").into());
        }
    }
    Ok(())
}

fn window_binary(name: &str, destination: &Path, app_binaries: Option<&Path>) -> PathBuf {
    if name == "cordis-window" {
        app_binaries.unwrap_or(destination).join(name)
    } else {
        destination.join(name)
    }
}

fn relative_command(executable: &Path, directory: &Path) -> Result<String> {
    let relative =
        pathdiff::diff_paths(executable, directory).ok_or("进程程序与插件需要共同发布根目录")?;
    Ok(format!("./{}", relative.display()))
}
