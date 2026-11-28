# `cordis-registry/v1` 插件分发索引规范

`cordis-registry/v1` 定义 Rust-cordis 公共与私有插件索引的数据格式，支持 JSON 与 TOML 两种编码，供外部 `installer` 插件解析、校验、缓存并调用 `cordis.manage@2` 完成原子热插拔。核心（`cordis` / `cordis-runtime`）不解析该格式，也不引入任何网络依赖。

## 顶层索引结构

```json
{
  "schema": "cordis-registry/v1",
  "registry_id": "official",
  "updated_at": "2026-11-28T00:00:00Z",
  "mirrors": [
    "https://mirror.example.com/cordis-registry"
  ],
  "plugins": [
    {
      "name": "greeter",
      "description": "示例插件",
      "versions": [
        {
          "version": "1.0.0",
          "requires_core": ">=0.1.10,<0.2.0",
          "requires_abi": ">=1.2,<2.0",
          "provides": ["demo.greeter@1.0"],
          "inject": ["cordis.kv@1.0"],
          "artifacts": {
            "aarch64-apple-darwin": {
              "kind": "native",
              "url": "https://registry.example.com/plugins/greeter/1.0.0/libgreeter.dylib",
              "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
              "size": 102400,
              "filename": "libgreeter.dylib"
            },
            "any": {
              "kind": "tar.gz",
              "url": "plugins/greeter/1.0.0/greeter.tar.gz",
              "sha256": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
              "size": 4096,
              "filename": "greeter.tar.gz"
            }
          }
        }
      ]
    }
  ]
}
```

## 字段语义

| 字段 | 必需 | 说明 |
|---|---|---|
| `schema` | 是 | 固定为 `"cordis-registry/v1"`。 |
| `registry_id` | 否 | 索引来源逻辑标识，用于多源合并与日志诊断。 |
| `updated_at` | 否 | RFC 3339 时间戳。 |
| `mirrors` | 否 | 镜像基址列表（`http://`、`https://`、`file://`），相对产物 URL 依次按主索引源与镜像列表解析。 |
| `plugins[].name` | 是 | 逻辑插件名（小写字母开头，仅含小写字母、数字和 `-`）。 |
| `plugins[].versions[].version` | 是 | 语义化版本号（SemVer）。 |
| `plugins[].versions[].requires_core` | 否 | 兼容的 `cordis` 核心 SemVer 范围，缺省表示不限。 |
| `plugins[].versions[].requires_abi` | 否 | 原生插件兼容的 ABI SemVer 范围（当前基线为 `1.2.0`）。 |
| `plugins[].versions[].provides` | 否 | 该版本提供的带版本接口列表。 |
| `plugins[].versions[].inject` | 否 | 该版本依赖的带版本接口列表。 |
| `plugins[].versions[].artifacts` | 是 | 目标三元组到产物描述的映射，键为 `aarch64-apple-darwin`、`x86_64-unknown-linux-gnu`、`x86_64-pc-windows-msvc` 或平台无关进程插件的 `any`。 |
| `artifacts[target].kind` | 是 | `"native"`（单文件动态库）或 `"tar.gz"`（解压为带 `cordis-plugin.toml` 的目录或单库）。 |
| `artifacts[target].url` | 是 | 绝对 URL 或相对索引源基址的路径。 |
| `artifacts[target].sha256` | 是 | 64 位小写十六进制 SHA-256 摘要，校验通过前绝不进入核心安装流程。 |
| `artifacts[target].size` | 否 | 预期字节数；提供时须与下载实际字节一致。 |
| `artifacts[target].filename` | 否 | 缓存文件名提示；仅允许普通文件名，禁止路径分隔符与 `..`。 |
| `plugins[].versions[].verification` | 否 | 可选契约验证凭据（`VerificationReceipt`）。 |

## 安全与缓存不变量

1. **先校验后落盘：** 下载先写入 `installer` 私有数据目录的暂存文件，核对 `size`（若提供）与 `sha256` 完全一致后，才原子移入 `<data_dir>/cache/<sha256>/`。
2. **离线复用：** 若 `<data_dir>/cache/<sha256>/` 已存在对应产物且重新计算 SHA-256 匹配，直接复用离线缓存而不访问网络。
3. **归档防越界：** 解压 `tar.gz` 拒绝绝对路径、父目录跳转（`..`）与指向解压根目录之外的链接。
4. **运行态零污染：** 下载、校验或解压任一步失败均直接返回错误，不调用 `cordis.manage@2`；若远端插件在核心加载阶段失败，核心自动回滚至原已确认引用，`installer` 保持原有安装记录不变。
