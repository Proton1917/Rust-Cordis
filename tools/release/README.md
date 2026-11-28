# Rust-cordis {{version}} ({{target}})

本发行包面向 `{{target}}`。`bin/` 包含 `cordis`、原生宿主 `cordis-host` 和开发工具 `cordis-dev`。`plugins/` 包含官方基础插件（`http`、`kv-mem`、`secrets`、`console-log`、`watch` 与桌面 `window`）。发行标签标识这一组程序，组件保留各自独立版本。

{{components}}

## 快速启动

Unix（macOS / Linux）：

```sh
tar -xzf {{archive}}
cd cordis-{{version}}-{{target}}
export PATH="$PWD/bin:$PATH"
cordis version
cordis run
```

Windows（PowerShell）：

```powershell
Expand-Archive -Path {{archive}} -DestinationPath .
Set-Location cordis-{{version}}-{{target}}
$env:PATH = "$PWD\bin;$env:PATH"
cordis.exe version
cordis.exe run
```

包内的 `cordis.toml` 启动 HTTP 插件，监听 `127.0.0.1:8080`。在另一终端请求 `http://127.0.0.1:8080/` 可读取页面响应。按 Ctrl-C 结束服务，核心执行实例清理并保存检查点。

## 查询与升级

在部署目录执行 `cordis status` 查看实例状态。`cordis status --offline --config cordis.toml` 在核心运行时及停机后均可读取最后确认的程序绑定。成功时输出含 `schema_version` 和 `instances` 的 JSON；每个实例对应声明来源、已安装引用及插件目录。配置或记录读取失败时命令返回非零退出码。

升级前先有序停机，并一起保留部署配置、完整状态目录、已确认的插件安装目录和业务数据。状态目录含已接纳的基础配置与恢复记录。回退核心时，使用与旧程序配套的升级前配置、状态和插件副本。出现 `recovery_required` 时，保留当前现场并用同一版本完成恢复，再通过离线查询核对程序来源。

## 应用插件与安全边界

格式 1 默认按原生插件名分组。格式 2 默认把省略 `group` 的原生插件放入同一宿主。开发工具生成格式 2 工程。管理接口 `cordis.manage@2.0` 为部署操作返回票据，按调用实例和票据 ID 用 `cordis status --caller <实例名> --ticket <票据 ID>` 查询。旧接口保留 `install`、`replace_batch` 和 `shutdown`。[管理操作与授权](https://github.com/Proton1917/Rust-Cordis/blob/{{version}}/docs/guide.md#提交管理操作与查询结果)

Python 与 Node 插件通过 UP/1 连接核心，使用时部署相应的解释器和依赖。macOS 资产采用 ad-hoc 签名，全平台资产均已通过路径重映射与构建账户路径零命中校验。

`secrets` 插件在 Unix 上校验运行用户拥有且权限至多 `0600`，在 Windows 上校验 NTFS 属主与 DACL。应用通过 `cordis.secrets@1.0` 取得获准的值。部署配置声明密钥文件位置和实例授权，凭据在目标环境配置。

[本版本使用指南](https://github.com/Proton1917/Rust-Cordis/blob/{{version}}/docs/guide.md) · [MIT 许可证](LICENSE)
