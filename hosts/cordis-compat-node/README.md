# `cordis-compat-node`

独立于 Rust 核心的 Node 兼容宿主（落地 [ADR-0050](../../docs/adr/0050-upstream-compat-host.md) 与 [E3 计划](../../docs/18-public-ecosystem-roadmap.md)），让基于原版 `import { Context, Service } from 'cordis'` API 编写的 JavaScript/TypeScript 插件直接在 `cordis.toml` 中声明加载，并与 Rust 原生插件和 Python 进程插件共享生命周期与跨语言双向服务互调。

## 启动清单示例

在插件目录下准备 `cordis-plugin.toml` 与 `compat-plugins.json`：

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

完整支持边界与跨宿主异步契约说明见 [原版 JS 兼容矩阵](../../docs/20-js-compat-matrix.md)。
