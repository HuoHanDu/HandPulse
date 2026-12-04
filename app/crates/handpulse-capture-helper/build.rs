//! 给 release 的 helper 可执行文件嵌管理员清单。
//!
//! helper 是唯一需要管理员权限的进程（Raw Input / 低级钩子要突破 UIPI）；主程序保持
//! asInvoker，普通启动不弹 UAC。
//!
//! - 只嵌 release：debug 的 bin 测试 harness 如果带 requireAdministrator，
//!   `cargo test` 会因 os error 740（需要提升）无法启动；
//! - debug 下需要提权时由主程序用 `runas` / 计划任务启动，两者都不依赖清单；
//! - 不用 `/MANIFESTINPUT`：link.exe 自动生成的片段里已有
//!   `requestedExecutionLevel level="asInvoker"`，两份清单合并会报
//!   `c1010001: Values of attribute "level" not equal`。`/MANIFESTUAC` 直接改写
//!   自动生成的清单片段，不产生冲突。

fn main() {
    #[cfg(windows)]
    {
        if std::env::var("PROFILE").as_deref() == Ok("release") {
            println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
            println!(
                "cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"
            );
        }
    }
}
