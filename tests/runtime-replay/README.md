# 工具调用跨换代的事件回放

本用例在固定版本的上游 TypeScript 内核和当前工作树的 Rust 内核中挂载读取组件，通过公开的 `serial` 事件调用文件服务，再用 `registry.replace` 替换组件实现。上游从临时目录实际读取两次文件。测试驱动保存文件内容和文件缺失错误，控制两次应答的交付次序。Rust 侧自行派发事件，文件服务在相应步骤收到同一份应答。

旧组件发出第一次请求后开始换代。两个场景都先交付新调用的应答，再交付旧调用的应答。第一组让旧调用收到 `ENOENT`、新调用读到文件内容；第二组交换两个调用所读的文件，因此新调用先失败，旧调用随后成功。测试逐步比较工具名、请求参数、处理应答的组件、调用方收到的结果，以及换代和卸载后实际响应探测事件的监听器。共同观察还要满足用例给出的预期。Rust 回调另外使用发起调用时捕获的上下文登记监听器，检验当前加载代的登记和旧加载代的失活错误。[组件语义](../../docs/01-semantics.md)

在仓库根目录使用 Node.js 22 或更高版本、仓库固定的 Rust 工具链，以及位于 `cordis/` 的上游修订 `261c5fdae6edb54e7ed4f071024f530acd18903b`。首次准备 JavaScript 依赖时执行以下命令。测试沿用 TypeScript SDK 的 esbuild，在内存中编译上游源码。

```sh
npm ci --prefix sdks/typescript
npm ci --prefix tests/runtime-replay
```

```sh
npm test --prefix tests/runtime-replay
```

两个场景各自输出一份 `trace.json`，包含操作序列、两次文件读取的结果、两个内核各步的观察和 Rust 加载代检查。断言失败时报告首个出现差异的步骤。单独执行旧调用迟到成功的场景可用 `npm run test:late-success --prefix tests/runtime-replay`。

## MCP 工具换代与 UP/1 取消

MCP 端到端用例通过 HTTP 调用 Python 工具。旧工具按操作编号追加一条记录并执行 `fsync`，随后挂起应答。运行时替换该工具后，原请求应收到提供方退役错误，新请求应由新版本处理。客户端再用新的 JSON-RPC 编号发送原工具参数。该测试工具每次调用都会追加记录，用例分别读取主动重试前后的文件，核对同一业务编号在两个版本中各执行一次，并保存三次客户端调用的应答。[MCP 用例](../../plugins/mcp/tests/mcp_e2e.rs)

UP/1 用例连接两个 TypeScript SDK 运行时。提供方接单后暂缓执行，调用方取消请求，再让提供方打开文件并生成应答。两端交付原始协议帧，验证迟到资源在提供方关闭一次，并使用同一连接完成下一次调用。[UP/1 用例](../typescript-sdk/terminal-ownership.mjs)

```sh
cargo test --locked -p cordis-mcp --test mcp_e2e
npm run build --workspace cordis-sdk --prefix sdks/typescript
node --test --test-name-pattern='cancelled call releases a late file handle' tests/typescript-sdk/terminal-ownership.mjs
```
