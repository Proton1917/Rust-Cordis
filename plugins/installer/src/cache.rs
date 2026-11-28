//! 私有数据目录内的内容寻址离线缓存、SHA-256 强校验与安全归档解包。

use cordis_sdk::{Error, Result};
use cordis_types::{ArtifactKind, RegistryArtifact, valid_filename};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub(crate) fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .map_err(|e| Error::new(1, format!("打开缓存文件失败 {}：{e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| Error::new(1, format!("读取缓存文件失败 {}：{e}", path.display())))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

pub(crate) fn artifact_filename(artifact: &RegistryArtifact) -> Result<String> {
    if let Some(name) = &artifact.filename {
        if !valid_filename(name) {
            return Err(Error::new(2, format!("产物文件名非法：{name}")));
        }
        return Ok(name.clone());
    }
    let candidate = artifact
        .url
        .split('?')
        .next()
        .unwrap_or(&artifact.url)
        .rsplit('/')
        .next()
        .unwrap_or("");
    if valid_filename(candidate) {
        return Ok(candidate.to_owned());
    }
    Ok(match artifact.kind {
        ArtifactKind::Native => format!(
            "{}plugin{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        ),
        ArtifactKind::TarGz => "plugin.tar.gz".into(),
    })
}

/// 若离线缓存命中且磁盘重新校验 SHA-256 一致，直接返回核心可安装的本地路径。
pub(crate) fn try_cached_source(
    data_dir: &Path,
    artifact: &RegistryArtifact,
) -> Result<Option<PathBuf>> {
    let filename = artifact_filename(artifact)?;
    let entry_dir = data_dir.join("cache").join(&artifact.sha256);
    let raw_file = entry_dir.join(&filename);
    if !raw_file.is_file() {
        return Ok(None);
    }
    let actual = sha256_file(&raw_file)?;
    if actual != artifact.sha256 {
        return Ok(None);
    }
    if let Some(expected_size) = artifact.size {
        let len = fs::metadata(&raw_file)
            .map_err(|e| Error::new(1, format!("读取缓存文件大小失败：{e}")))?
            .len();
        if len != expected_size {
            return Ok(None);
        }
    }
    let source = materialize_source(&entry_dir, &raw_file, artifact.kind)?;
    Ok(Some(source))
}

/// 校验字节摘要与大小，原子落盘到内容寻址缓存目录并返回核心可安装的本地路径。
pub(crate) fn verify_and_store(
    data_dir: &Path,
    artifact: &RegistryArtifact,
    bytes: &[u8],
) -> Result<PathBuf> {
    if let Some(expected_size) = artifact.size
        && bytes.len() as u64 != expected_size
    {
        return Err(Error::new(
            2,
            format!(
                "产物大小校验失败：期望 {expected_size} 字节，实得 {} 字节",
                bytes.len()
            ),
        ));
    }
    let actual = sha256_hex(bytes);
    if actual != artifact.sha256 {
        return Err(Error::new(
            2,
            format!(
                "产物 SHA-256 校验失败：期望 {}，实得 {actual}",
                artifact.sha256
            ),
        ));
    }
    let filename = artifact_filename(artifact)?;
    let staging_dir = data_dir.join("staging");
    let entry_dir = data_dir.join("cache").join(&artifact.sha256);
    fs::create_dir_all(&staging_dir)
        .map_err(|e| Error::new(1, format!("创建暂存目录失败：{e}")))?;
    fs::create_dir_all(&entry_dir).map_err(|e| Error::new(1, format!("创建缓存目录失败：{e}")))?;

    let staged = staging_dir.join(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file =
        fs::File::create(&staged).map_err(|e| Error::new(1, format!("创建暂存文件失败：{e}")))?;
    file.write_all(bytes)
        .map_err(|e| Error::new(1, format!("写入暂存文件失败：{e}")))?;
    file.sync_all()
        .map_err(|e| Error::new(1, format!("刷盘暂存文件失败：{e}")))?;
    drop(file);

    let target_file = entry_dir.join(&filename);
    if target_file.exists() {
        let _ = fs::remove_file(&staged);
    } else {
        fs::rename(&staged, &target_file)
            .map_err(|e| Error::new(1, format!("提交缓存文件失败：{e}")))?;
    }
    materialize_source(&entry_dir, &target_file, artifact.kind)
}

fn materialize_source(entry_dir: &Path, raw_file: &Path, kind: ArtifactKind) -> Result<PathBuf> {
    match kind {
        ArtifactKind::Native => Ok(raw_file.to_owned()),
        ArtifactKind::TarGz => {
            let extracted = entry_dir.join("extracted");
            if !extracted.is_dir() {
                let temp = entry_dir.join(format!("extract-{}", uuid::Uuid::new_v4()));
                fs::create_dir_all(&temp)
                    .map_err(|e| Error::new(1, format!("创建解压暂存目录失败：{e}")))?;
                if let Err(problem) = extract_tar_gz_safe(raw_file, &temp) {
                    let _ = fs::remove_dir_all(&temp);
                    return Err(problem);
                }
                if extracted.is_dir() {
                    let _ = fs::remove_dir_all(&temp);
                } else {
                    fs::rename(&temp, &extracted)
                        .map_err(|e| Error::new(1, format!("提交解压目录失败：{e}")))?;
                }
            }
            locate_installable_root(&extracted)
        }
    }
}

/// 严格校验归档成员路径，拒绝绝对路径、父目录越界与逃逸链接。
fn extract_tar_gz_safe(archive_path: &Path, destination: &Path) -> Result<()> {
    let file = fs::File::open(archive_path)
        .map_err(|e| Error::new(1, format!("打开 tar.gz 失败：{e}")))?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| Error::new(2, format!("解析 tar.gz 条目失败：{e}")))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| Error::new(2, format!("读取 tar 条目失败：{e}")))?;
        let rel = entry
            .path()
            .map_err(|e| Error::new(2, format!("读取 tar 路径失败：{e}")))?
            .into_owned();
        if rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(Error::new(
                2,
                format!("归档包含非法路径：{}", rel.display()),
            ));
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            return Err(Error::new(
                2,
                format!("归档暂不接受软硬链接成员：{}", rel.display()),
            ));
        }
        let out_path = destination.join(&rel);
        if kind.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| Error::new(1, format!("创建归档子目录失败：{e}")))?;
        } else if kind.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| Error::new(1, format!("创建父目录失败：{e}")))?;
            }
            let mut out = fs::File::create(&out_path)
                .map_err(|e| Error::new(1, format!("创建解压文件失败：{e}")))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| Error::new(1, format!("写出解压文件失败：{e}")))?;
            #[cfg(unix)]
            if let Ok(mode) = entry.header().mode() {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode & 0o777));
            }
        }
    }
    Ok(())
}

fn locate_installable_root(extracted: &Path) -> Result<PathBuf> {
    if extracted.join("cordis-plugin.toml").is_file() {
        return Ok(extracted.to_owned());
    }
    let mut dirs = Vec::new();
    let mut libs = Vec::new();
    for entry in
        fs::read_dir(extracted).map_err(|e| Error::new(1, format!("扫描解压目录失败：{e}")))?
    {
        let entry = entry.map_err(|e| Error::new(1, format!("读取解压目录项失败：{e}")))?;
        let path = entry.path();
        if path.is_dir() {
            if path.join("cordis-plugin.toml").is_file() {
                return Ok(path);
            }
            dirs.push(path);
        } else if matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("dylib" | "so" | "dll")
        ) {
            libs.push(path);
        }
    }
    if libs.len() == 1 {
        return Ok(libs.remove(0));
    }
    if dirs.len() == 1 {
        return Ok(dirs.remove(0));
    }
    Err(Error::new(
        2,
        "归档内容未包含可安装的 cordis-plugin.toml 目录或单一原生库",
    ))
}

pub(crate) fn atomic_write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| Error::new(2, format!("序列化状态失败：{e}")))?;
    let staged = path.with_extension("pending");
    let mut file = fs::File::create(&staged)
        .map_err(|e| Error::new(1, format!("创建暂存状态文件失败：{e}")))?;
    file.write_all(&bytes)
        .map_err(|e| Error::new(1, format!("写入暂存状态文件失败：{e}")))?;
    file.sync_all()
        .map_err(|e| Error::new(1, format!("刷盘暂存状态文件失败：{e}")))?;
    drop(file);
    #[cfg(windows)]
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&staged, path).map_err(|e| Error::new(1, format!("原子提交状态文件失败：{e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    #[test]
    fn verify_and_store_rejects_hash_mismatch_and_hits_offline_cache() {
        let case = cordis_testkit::cleanup::TestGuard::for_package(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            "installer-cache",
        );
        let data = case.directory("cache-data");
        fs::create_dir_all(&data).unwrap();
        let payload = b"native-library-bytes";
        let good = RegistryArtifact {
            kind: ArtifactKind::Native,
            url: "http://127.0.0.1/libdemo.dylib".into(),
            sha256: sha256_hex(payload),
            size: Some(payload.len() as u64),
            filename: Some("libdemo.dylib".into()),
        };
        let bad = RegistryArtifact {
            sha256: "0".repeat(64),
            ..good.clone()
        };
        assert!(verify_and_store(&data, &bad, payload).is_err());
        assert!(try_cached_source(&data, &good).unwrap().is_none());

        let stored = verify_and_store(&data, &good, payload).unwrap();
        assert!(stored.is_file());
        let cached = try_cached_source(&data, &good).unwrap().unwrap();
        assert_eq!(cached, stored);
        case.success();
    }

    #[test]
    fn tar_gz_extraction_rejects_parent_traversal() {
        let case = cordis_testkit::cleanup::TestGuard::for_package(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            "installer-tar-traversal",
        );
        let dir = case.directory("tar-traversal");
        fs::create_dir_all(&dir).unwrap();
        let archive_path = dir.join("evil.tar.gz");
        {
            let file = fs::File::create(&archive_path).unwrap();
            let enc = GzEncoder::new(file, Compression::default());
            let mut builder = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            let content = b"escape";
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            // Write raw header with `../escape.txt` directly via gnu bytes
            header.as_gnu_mut().unwrap().name[..13].copy_from_slice(b"../escape.txt");
            header.set_cksum();
            builder.append(&header, &content[..]).unwrap();
            builder.finish().unwrap();
        }
        let bytes = fs::read(&archive_path).unwrap();
        let artifact = RegistryArtifact {
            kind: ArtifactKind::TarGz,
            url: "http://127.0.0.1/evil.tar.gz".into(),
            sha256: sha256_hex(&bytes),
            size: Some(bytes.len() as u64),
            filename: Some("evil.tar.gz".into()),
        };
        assert!(verify_and_store(&dir, &artifact, &bytes).is_err());
        case.success();
    }
}
