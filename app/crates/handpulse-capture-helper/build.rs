//! helper 的嵌入清单：**asInvoker**（不再要求管理员权限）。
//!
//! 为什么改（0.9.29，docs/12-capture-privilege-modes.md §2）：
//! - 采集组件是否以管理员权限运行，改由**启动方式**决定，而不是写死在清单里：
//!   - 普通 `CreateProcess` 启动（主程序 standard 模式）→ 普通权限采集，
//!     只能读取同/低完整性进程的输入，但完全不弹 UAC；
//!   - 计划任务 `HandPulse-Capture`（`RunLevel=HighestAvailable`）启动 → 管理员采集，
//!     可采集管理员窗口 / 全屏游戏，且由任务计划程序静默启动、不弹 UAC。
//! - 清单若仍是 `requireAdministrator`，普通启动要么弹 UAC、要么直接失败（os error 740），
//!   等于把「普通采集模式」这条路堵死，所以必须去掉。
//!
//! 实现说明：
//! - 只留 `/MANIFEST:EMBED`。给了它、但没有 `/MANIFESTUAC` / `/MANIFESTINPUT` 时，
//!   link.exe 会生成并嵌入默认清单，其中就是
//!   `<requestedExecutionLevel level="asInvoker" uiAccess="false"/>`；
//! - 不要再用 `/MANIFESTINPUT` 提供自定义片段：会和默认清单合并报
//!   `c1010001: Values of attribute "level" not equal`；
//! - debug 构建不额外传参数（没有清单 = asInvoker，`cargo test` 的 bin harness 因此
//!   不会被要求提升权限，行为和 release 一致）。

fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    }
}
