# ADR-0018 原生代码的执行位置

原生宿主执行动态库代码，内核持有实例和已提交的依赖。部署选择宿主的位置。新工程启用 `runtime.native_host = "embedded"`，宿主和内核在同一应用进程内通过内存连接通信。原生库发生进程级错误时，操作系统回收整个应用。

采用 `runtime.native_host = "process"` 的部署将每个原生组交给独立进程，进程退出影响该组，监管器按部署策略恢复它。两种方式都按实例管理依赖、效应和热替换。

[相关规格](../15-universal-socket.md) · [历史版本原文](https://github.com/Proton1917/Rust-Cordis/blob/85860d8b1fd784f6935084c611b07e12755cd7b8/docs/adr/0018-core-isolation.md)
