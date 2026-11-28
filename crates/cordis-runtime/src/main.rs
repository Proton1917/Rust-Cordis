//! DOC-15 §3.1：核心命令入口，开发命令经同目录 cordis-dev 执行。
#![forbid(unsafe_code)]

use clap::Parser;
use cordis_runtime::cli::{self, Action, Cli, ServiceAction};

const RUNTIME_STACK_BYTES: usize = 8 * 1024 * 1024;

fn main() {
    let code = std::thread::Builder::new()
        .name("cordis-main".into())
        .stack_size(RUNTIME_STACK_BYTES)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(RUNTIME_STACK_BYTES)
                .build()
                .expect("创建核心 Tokio 运行时");
            runtime.block_on(run_cli())
        })
        .expect("启动核心主线程")
        .join()
        .expect("等待核心主线程结束");
    std::process::exit(code);
}

async fn run_cli() -> i32 {
    let result = match Cli::parse().command {
        None => Box::pin(cli::run_default()).await.map(|_| 0),
        Some(Action::Run(arguments)) => Box::pin(arguments.run()).await.map(|_| 0),
        Some(Action::Status(arguments)) => arguments.read().map(|status| {
            println!("{status}");
            0
        }),
        Some(Action::Version) => {
            println!("cordis {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some(Action::Service {
            action: ServiceAction::Install(options),
        }) => cli::service(options).map(|path| {
            println!("{}", path.display());
            0
        }),
        Some(Action::Service {
            action: ServiceAction::Uninstall(options),
        }) => cli::uninstall(options).map(|path| {
            println!("已删除 {}", path.display());
            0
        }),
        Some(Action::Developer(arguments)) => cli::forward(&arguments),
    };
    match result {
        Ok(code) => code,
        Err(problem) => {
            eprintln!("cordis: {problem}");
            1
        }
    }
}
