# `cordis-registry/v1` 插件索引格式

注册表索引支持 UTF-8 JSON 和 TOML，文件开头可带 UTF-8 BOM。解析器按去除 BOM 后的文本识别格式，产物下载仍按索引中的大小和摘要校验。

`cordis-registry/v1` 定义插件索引文件的 JSON 和 TOML 格式，给外部的 `installer` 插件用来查找、下载、校验和缓存插件。核心进程（`cordis` / `cordis-runtime`）不读这份格式，也不包含任何网络代码。

## 示例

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

## 字段说明

| 字段 | 必填 | 说明 |
|---|---|---|
| `schema` | 是 | 固定写 `"cordis-registry/v1"`。 |
| `registry_id` | 否 | 索引来源名字，方便区分多个源和查日志。 |
| `updated_at` | 否 | RFC 3339 时间戳。 |
| `mirrors` | 否 | 备用镜像地址列表（支持 `http://`、`https://`、`file://`），主地址失败或相对路径时会依次尝试。 |
| `plugins[].name` | 是 | 插件名（小写字母开头，只允许小写字母、数字和 `-`）。 |
| `plugins[].versions[].version` | 是 | SemVer 版本号。 |
| `plugins[].versions[].requires_core` | 否 | 允许的 `cordis` 核心版本范围，不填表示不限制。 |
| `plugins[].versions[].requires_abi` | 否 | 原生插件要求的 ABI 版本范围（目前基线是 `1.2.0`）。 |
| `plugins[].versions[].provides` | 否 | 这个版本对外提供的带版本接口列表。 |
| `plugins[].versions[].inject` | 否 | 这个版本依赖的带版本接口列表。 |
| `plugins[].versions[].artifacts` | 是 | 按目标平台分组的产物表，键为 `aarch64-apple-darwin`、`x86_64-unknown-linux-gnu`、`x86_64-pc-windows-msvc`，跨平台脚本插件用 `any`。 |
| `artifacts[target].kind` | 是 | `"native"`（单个动态库）或 `"tar.gz"`（包含 `cordis-plugin.toml` 的目录或单库压缩包）。 |
| `artifacts[target].url` | 是 | 完整下载链接，或相对于索引文件目录的相对路径。 |
| `artifacts[target].sha256` | 是 | 64 位小写十六进制 SHA-256，校验不过就不会交给核心。 |
| `artifacts[target].size` | 否 | 预期文件大小（字节），填了就会核对。 |
| `artifacts[target].filename` | 否 | 缓存文件名，禁止带路径分隔符和 `..`。 |
| `plugins[].versions[].verification` | 否 | 可选契约验证记录（`VerificationReceipt`）。 |

## 校验与缓存规则

1. **先核对再进缓存：** 下载内容先写到 `installer` 自己数据目录的临时文件，确认 `size` 和 `sha256` 都对得上，再重命名移进 `<data_dir>/cache/<sha256>/`。
2. **离线直接复用：** 如果缓存里已经有同哈希文件且重新算出来的 SHA-256 一致，直接复用，不再联网。
3. **安全解压：** 解压 `tar.gz` 时拒绝绝对路径、`..` 上级路径以及软硬链接。
4. **失败不弄脏运行态：** 下载、校验或解压任何一步失败都直接报错，不会调用 `cordis.manage@2`；如果插件进核心后激活失败，由核心自动退回旧版本，`installer` 记录保持原样。

安装清单按核心当前的实例引用与实际分组查询。安装器保留固定引用与仓库产物之间的对应关系；同一实例再次选择字节相同的产物时沿用首次记录的来源。归档每次从校验过的压缩包解到本次安装专用目录，核心取得副本后释放该目录。

v0.4.0 的旧登记只保存每个实例最近一次安装的来源。迁移后回滚到更早的引用时，安装器从核心返回实际包名、包版本和引用；缺少历史仓库记录时，目标三元组和归档摘要返回空字符串。仓库逻辑名与包名不同时，下一次升级可显式指定仓库逻辑名。
