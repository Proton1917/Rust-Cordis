# `cordis-compat-node`

独立于 Rust 核心的 Node 兼容宿主（见 [ADR-0050](../../docs/adr/0050-upstream-compat-host.md)）。它让原本用 `import { Context, Service } from 'cordis'` 写的 JavaScript/TypeScript 插件可以直接写进 `cordis.toml`，和 Rust 原生插件、Python 进程插件一起运行并互相调用。

## 配置示例

在插件目录放好 `cordis-plugin.toml` 和 `compat-plugins.json`：

```toml
name = "my-js-plugins"
version = "0.1.0"
socket = "process"
protocol = 1
command = ["node", "/path/to/hosts/cordis-compat-node/src/host.mjs", "--manifest", "./compat-plugins.json"]
```

```json
{
  "name": "my-js-plugins",
  "version": "0.1.0",
  "plugins": [
    {
      "name": "greeter",
      "entry": "./greeter.mjs",
      "inject": {
        "kv": { "interface": "kv@1.0", "required": true }
      },
      "provides": ["greeter"],
      "interfaces": {
        "kv": "kv@1.0",
        "greeter": "compat.greeter@1.0"
      }
    }
  ]
}
```

支持哪些原版写法、跨进程调用有什么限制，详见 [支持范围说明](../../docs/20-js-compat-matrix.md)。

组件名依次取清单的 `name`、模块导出名称、入口文件名（去掉扩展名）。单个服务可写作 `"inject": "kv"` 或 `"provides": "greeter"`，多个服务使用数组。需要指定接口版本或可选依赖时，使用示例中的对象写法。
