fn main() {
    // Phase 4：主程序保持 asInvoker（普通权限）。管理员清单只属于采集组件
    // （crates/handpulse-capture-helper/build.rs）。普通启动不再弹 UAC。
    tauri_build::build();
}
