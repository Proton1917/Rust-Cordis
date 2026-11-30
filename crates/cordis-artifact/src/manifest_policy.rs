// 由 formal/GenerateHostContracts.lean 生成。
use super::invalid;
use std::io;

pub fn resolve_native_identity<'a>(
    declared_name: Option<&str>,
    pinned_version: Option<&str>,
    requirement: Option<&semver::VersionReq>,
    name: &'a str,
    version: &'a str,
) -> io::Result<(&'a str, &'a str)> {
    let actual = semver::Version::parse(version).map_err(|e| invalid(e.to_string()))?;
    if let Some(declared) = declared_name
        && declared != name
    {
        return Err(invalid(format!(
            "原生插件名称冲突：清单为 {declared}，动态库为 {name}"
        )));
    }
    if let Some(pinned) = pinned_version
        && pinned != version
    {
        return Err(invalid(format!(
            "插件 {name} 版本冲突：清单为 {pinned}，动态库为 {version}"
        )));
    }
    if let Some(range) = requirement
        && !range.matches(&actual)
    {
        return Err(invalid(format!(
            "插件 {name} 需要版本 {range}，动态库为 {version}"
        )));
    }
    Ok((name, version))
}

pub fn process_protocol(declared: Option<i64>) -> io::Result<u32> {
    const SUPPORTED: u32 = 1;
    let version = declared.unwrap_or(i64::from(SUPPORTED));
    if version == i64::from(SUPPORTED) {
        Ok(SUPPORTED)
    } else {
        Err(invalid(format!(
            "进程插件声明 UP/{version}，此运行时支持 UP/{SUPPORTED}"
        )))
    }
}
