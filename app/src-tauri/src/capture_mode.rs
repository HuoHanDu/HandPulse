//! 采集权限模式：偏好解析、启动决策、任务/进程编排、状态聚合。
//!
//! 设计要点（见 `docs/12-capture-privilege-modes.md`）：
//!
//! - 主程序始终 asInvoker：`full` 通过计划任务 `HandPulse-Capture`（HighestAvailable）启动
//!   helper，`standard` 直接 `CreateProcess` 普通权限启动 helper；两条路径都不经过 IPC 提权；
//! - 启动/恢复决策放在 [`LaunchPolicy`] 里，由 `CaptureClient` 的连接失败回调在后台线程调用：
//!   UI/命令只修改偏好并立刻返回状态，不阻塞等待 UAC；
//! - `full + 没有任务` 时最多自动请求一次 UAC（`uac_attempted` 去抖），取消后不再骚扰，
//!   必须由用户主动点「启动采集组件 / 提升采集权限」才重置；
//! - 任务状态（是否存在 / 是否有登录触发）用 5 分钟缓存并在所有变更路径主动失效，
//!   避免后台轮询反复 spawn `schtasks.exe`。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;

use crate::autostart;
use crate::capture::CaptureHandle;
use crate::capture_prefs::{CONSENT_SCHEMA, CaptureMode, CapturePrefs};

/// 「正在启动」的展示时长：发起启动后这段时间内仍未连上，状态回到「采集未连接」。
const STARTING_TTL: Duration = Duration::from_secs(8);
/// 两次自动拉起之间的最小间隔：崩溃/失败时不要无限刷进程或计划任务。
const LAUNCH_INTERVAL: Duration = Duration::from_secs(5);
/// 任务状态缓存时间（5 分钟）：所有变更路径主动调用 `invalidate_task_cache()`，
/// 空闲/游戏期间零 `schtasks.exe` 子进程尖峰。
const TASK_CACHE_TTL: Duration = Duration::from_secs(300);

/// 采集模式状态（IPC 返回，camelCase）。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureModeStatus {
    /// 当前生效的偏好（含本次「稍后决定」= standard）。
    pub capture_mode: CaptureMode,
    /// 实际运行模式：管理员 helper 已连接 = full。
    pub effective_mode: CaptureMode,
    pub helper_connected: bool,
    pub helper_elevated: Option<bool>,
    pub task_registered: bool,
    pub task_logon_enabled: bool,
    pub autostart_enabled: bool,
    pub starting: bool,
    pub needs_consent: bool,
    pub corrupt: bool,
    pub foreground_elevated: bool,
    pub uipi_suspected: bool,
    pub error: Option<String>,
}

/// `get_capture_prefs` 返回（给首次选择窗口判断是否需要询问）。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturePrefsView {
    pub capture_mode: Option<CaptureMode>,
    pub consent_schema: u32,
    pub needs_consent: bool,
    pub corrupt: bool,
}

/// 启动计划（纯函数结果，便于单元测试）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchPlan {
    /// 普通模式：直接普通权限启动 helper。
    SpawnStandard,
    /// 完整模式且已注册任务：`schtasks /Run` 触发。
    TriggerTask,
    /// 完整模式、没有任务：需要一次 UAC 注册按需任务。
    RegisterTaskViaUac,
    /// 完整模式、没有任务、但本次已请求过 UAC：不再重复弹窗，等用户主动操作。
    WaitForUser,
    /// 完整模式、没有任务、也不允许 UAC：只报告，不提权。
    RefuseNeedsUac,
}

/// 纯函数：根据模式/任务/授权状态决定下一步动作。
pub fn plan_launch(
    mode: CaptureMode,
    task_registered: bool,
    allow_uac: bool,
    uac_attempted: bool,
) -> LaunchPlan {
    match mode {
        CaptureMode::Standard => LaunchPlan::SpawnStandard,
        CaptureMode::Full => {
            if task_registered {
                LaunchPlan::TriggerTask
            } else if !allow_uac {
                LaunchPlan::RefuseNeedsUac
            } else if uac_attempted {
                LaunchPlan::WaitForUser
            } else {
                LaunchPlan::RegisterTaskViaUac
            }
        }
    }
}

/// 纯函数：实际生效模式只由「是否连上管理员 helper」决定。
pub fn effective_mode(connected: bool, helper_elevated: Option<bool>) -> CaptureMode {
    if connected && helper_elevated == Some(true) {
        CaptureMode::Full
    } else {
        CaptureMode::Standard
    }
}

/// 客户端连接状态事件：由 `CaptureClient` 在重连线程里通知启动策略。
///
/// - `ConnectFailed`：一次连接尝试失败 → 按模式触发恢复动作；
/// - `Connected`：握手成功 → 清掉启动错误；
/// - `Disconnected`：一次会话结束（helper 崩溃/被杀/切换）→ 重新打开「启动中」窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchEvent {
    ConnectFailed,
    Connected,
    Disconnected,
}

/// 启动策略：连接失败时决定「触发任务 / UAC 注册 / 普通启动」，并记录「正在启动」与最近错误。
///
/// 「正在启动」的判定（UI 用）：
/// - 显式动作（应用启动 / 切换模式 / 点启动修复）立即打开一个 [`STARTING_TTL`] 窗口；
/// - 启动动作执行期间（尤其是等 UAC 弹窗）由 `launching` 标记一直保持「启动中」；
/// - 动作成功后再给一个窗口等连接建立；
/// - 超过窗口仍未连上 → 回到「未连接/异常」，不会无限显示启动中。
pub struct LaunchPolicy {
    helper: Option<PathBuf>,
    mode: Mutex<CaptureMode>,
    allow_uac: AtomicBool,
    uac_attempted: AtomicBool,
    /// 启动动作正在运行（可能阻塞在 UAC 上）。
    launching: AtomicBool,
    /// 「启动中」窗口起点（UI 用）。
    last_starting: Mutex<Option<Instant>>,
    /// 上一次真正发起启动的时间（节流用，避免崩溃循环刷进程/任务）。
    last_spawn: Mutex<Option<Instant>>,
    last_error: Mutex<Option<String>>,
    /// 用户取消 UAC 时的回调（写回 standard 偏好，见 docs/12 §5）。
    on_uac_cancelled: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl LaunchPolicy {
    pub fn new(helper: Option<PathBuf>, mode: CaptureMode) -> Self {
        Self {
            helper,
            mode: Mutex::new(mode),
            allow_uac: AtomicBool::new(false),
            uac_attempted: AtomicBool::new(false),
            launching: AtomicBool::new(false),
            last_starting: Mutex::new(None),
            last_spawn: Mutex::new(None),
            last_error: Mutex::new(None),
            on_uac_cancelled: Mutex::new(None),
        }
    }

    /// 注册「UAC 被取消」回调；由 `CaptureHandle` 在启动时接线。
    pub fn set_on_uac_cancelled(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        *self.on_uac_cancelled.lock() = Some(callback);
    }

    pub fn mode(&self) -> CaptureMode {
        *self.mode.lock()
    }

    pub fn set_mode(&self, mode: CaptureMode) {
        *self.mode.lock() = mode;
    }

    /// 允许 UAC 时重置「已请求过」标记：只有用户主动操作才会走到这里。
    pub fn set_allow_uac(&self, allow: bool) {
        self.allow_uac.store(allow, Ordering::Relaxed);
        if allow {
            self.uac_attempted.store(false, Ordering::Relaxed);
        }
    }

    pub fn error(&self) -> Option<String> {
        self.last_error.lock().clone()
    }

    pub fn clear_error(&self) {
        *self.last_error.lock() = None;
    }

    /// 显式打开「启动中」窗口（应用启动 / 切换模式 / 用户点启动修复时调用）。
    pub fn mark_starting(&self) {
        *self.last_starting.lock() = Some(Instant::now());
    }

    /// 重置自动拉起节流计时：用于用户显式切换模式、点启动修复或 UAC 取消回退后，
    /// 让重连循环立即按新模式启动 helper，不再卡在 5 秒节流窗口里。
    pub fn reset_throttle(&self) {
        *self.last_spawn.lock() = None;
    }

    /// 是否处于「正在启动、尚未连上」的状态。
    pub fn starting(&self, connected: bool) -> bool {
        if connected {
            return false;
        }
        if self.launching.load(Ordering::Relaxed) {
            return true;
        }
        self.last_starting
            .lock()
            .is_some_and(|at| at.elapsed() < STARTING_TTL)
    }

    /// 记录一次启动发起；节流，返回 false 表示本次跳过。
    fn begin_launch(&self) -> bool {
        let mut last = self.last_spawn.lock();
        let now = Instant::now();
        if last.is_some_and(|at| now.duration_since(at) < LAUNCH_INTERVAL) {
            return false;
        }
        *last = Some(now);
        true
    }

    /// `CaptureClient` 连接事件（后台重连线程）。
    pub fn on_event(&self, event: LaunchEvent) {
        match event {
            LaunchEvent::Connected => {
                self.clear_error();
            }
            LaunchEvent::Disconnected => {
                // helper 崩溃/被杀/切换：重新给一个「启动中」窗口再显示未连接。
                self.mark_starting();
            }
            LaunchEvent::ConnectFailed => {
                if !self.begin_launch() {
                    return;
                }
                match self.try_launch() {
                    Ok(()) => self.clear_error(),
                    Err(err) => {
                        crate::diag::log(format!("launch policy: {err}"));
                        *self.last_error.lock() = Some(err);
                    }
                }
            }
        }
    }

    fn helper_path(&self) -> Result<&Path, String> {
        self.helper.as_deref().ok_or_else(|| {
            "找不到采集组件 handpulse-capture-helper.exe，请确认安装目录完整".to_string()
        })
    }

    fn try_launch(&self) -> Result<(), String> {
        self.launching.store(true, Ordering::Relaxed);
        let result = self.do_launch();
        self.launching.store(false, Ordering::Relaxed);
        // 只有动作成功才重开连接等待窗口；失败就不再延长「启动中」，让 UI 落回未连接/异常。
        if result.is_ok() {
            self.mark_starting();
        }
        result
    }

    fn do_launch(&self) -> Result<(), String> {
        let task_registered = autostart::capture_task_exists().unwrap_or(false);
        let plan = plan_launch(
            self.mode(),
            task_registered,
            self.allow_uac.load(Ordering::Relaxed),
            self.uac_attempted.load(Ordering::Relaxed),
        );
        crate::diag::log(format!("launch policy: plan={plan:?}"));
        match plan {
            LaunchPlan::SpawnStandard => autostart::launch_helper_normal(self.helper_path()?),
            LaunchPlan::TriggerTask => {
                if let Err(err) = autostart::run_capture_task() {
                    // 任务存在但不可用（被禁用/指向旧路径）：退回一次 UAC 重新注册修复。
                    crate::diag::log(format!("capture task trigger failed: {err}"));
                    return self.register_via_uac();
                }
                Ok(())
            }
            LaunchPlan::RegisterTaskViaUac => self.register_via_uac(),
            LaunchPlan::WaitForUser => {
                Err("完整采集需要一次管理员授权：已取消或等待确认，请点「启动采集组件」重试".into())
            }
            LaunchPlan::RefuseNeedsUac => {
                Err("完整采集未启用：需要管理员权限注册采集任务（改为普通采集可免 UAC）".into())
            }
        }
    }

    fn register_via_uac(&self) -> Result<(), String> {
        if self.uac_attempted.swap(true, Ordering::Relaxed) {
            return Err(
                "完整采集需要一次管理员授权：已取消或等待确认，请点「启动采集组件」重试".into(),
            );
        }
        let helper = self.helper_path()?;
        // 如果用户已经开启「开机自启」，切到完整采集时注册的任务必须带 LogonTrigger；
        // 否则 full + autostart 会长期停留在按需任务，登录时不会自动启动。
        let with_logon = crate::autostart::hkcu_run_present().unwrap_or(false);
        crate::diag::log(format!(
            "launch policy: register capture task via UAC with_logon={with_logon}"
        ));
        let result = autostart::register_task_via_helper(helper, with_logon);
        invalidate_task_cache();
        // 用户取消 UAC：写回 standard，避免下次启动继续按 full 反复请求提权。
        // 之后客户端会退回普通 helper，重新进入「启动中」而不是停在「未连接」。
        if result.as_ref().err().is_some_and(|err| is_uac_cancel(err)) {
            let callback = self.on_uac_cancelled.lock().clone();
            if let Some(callback) = callback {
                callback();
            }
            self.reset_throttle();
            self.mark_starting();
        }
        result
    }
}

/// UAC 取消的识别（helper 配置进程的退出/错误信息）。
fn is_uac_cancel(message: &str) -> bool {
    message.contains("已取消管理员授权") || message.contains("1223")
}

// ---------------------------------------------------------------------------
// 任务状态缓存
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct TaskSnapshot {
    exists: bool,
    logon_enabled: bool,
}

type TaskCache = Mutex<Option<(Instant, TaskSnapshot)>>;

fn task_cache() -> &'static TaskCache {
    static CACHE: OnceLock<TaskCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn task_snapshot() -> TaskSnapshot {
    let mut cache = task_cache().lock();
    if let Some((at, snapshot)) = *cache
        && at.elapsed() < TASK_CACHE_TTL
    {
        return snapshot;
    }
    let exists = autostart::capture_task_exists().unwrap_or(false);
    let logon_enabled = exists && autostart::capture_task_logon_enabled().unwrap_or(false);
    let snapshot = TaskSnapshot {
        exists,
        logon_enabled,
    };
    *cache = Some((Instant::now(), snapshot));
    snapshot
}

/// 任务/自启状态变化后清缓存，让下一次状态查询立即反映。
pub fn invalidate_task_cache() {
    *task_cache().lock() = None;
}

// ---------------------------------------------------------------------------
// 状态聚合
// ---------------------------------------------------------------------------

fn elevation() -> (bool, bool) {
    #[cfg(windows)]
    {
        crate::capture::windows_raw::elevation_status()
    }
    #[cfg(not(windows))]
    {
        (false, false)
    }
}

pub fn capture_status(handle: &CaptureHandle) -> CaptureModeStatus {
    let prefs = handle.prefs_state();
    let connected = handle.connected();
    let helper_elevated = handle.helper_elevated();
    let task = task_snapshot();
    let (foreground_elevated, _) = elevation();
    // 已连接时以 helper 上报的错误为准（连接错误已在 mark_connected 里清掉）；
    // 未连接时优先显示启动策略的错误（UAC 取消、任务不可用等）。
    let error = if connected {
        handle.shared.error.lock().clone()
    } else {
        handle
            .launch_error()
            .or_else(|| handle.shared.error.lock().clone())
    };
    CaptureModeStatus {
        capture_mode: handle.resolved_mode(),
        effective_mode: effective_mode(connected, helper_elevated),
        helper_connected: connected,
        helper_elevated,
        task_registered: task.exists,
        task_logon_enabled: task.logon_enabled,
        autostart_enabled: autostart::hkcu_run_present().unwrap_or(false),
        starting: handle.starting(),
        needs_consent: prefs.needs_consent && handle.session_mode().is_none(),
        corrupt: prefs.corrupt,
        foreground_elevated,
        uipi_suspected: foreground_elevated && helper_elevated != Some(true),
        error,
    }
}

pub fn prefs_view(handle: &CaptureHandle) -> CapturePrefsView {
    let prefs = handle.prefs_state();
    CapturePrefsView {
        capture_mode: prefs.persisted_mode(),
        consent_schema: CONSENT_SCHEMA,
        needs_consent: prefs.needs_consent && handle.session_mode().is_none(),
        corrupt: prefs.corrupt,
    }
}

// ---------------------------------------------------------------------------
// 模式切换
// ---------------------------------------------------------------------------

/// 用户显式切换模式时是否需要停掉旧 helper。
///
/// - standard → full：普通 helper 必须换成管理员 helper；
/// - full → standard：管理员 helper 必须降级，避免设置显示普通采集但实际仍是管理员采集；
/// - 启动时不会调用这里，因此不会误杀登录任务已经拉起的 admin helper。
fn needs_mode_switch(connected: bool, target: CaptureMode, helper_elevated: Option<bool>) -> bool {
    if !connected {
        return false;
    }
    match target {
        CaptureMode::Full => helper_elevated != Some(true),
        CaptureMode::Standard => helper_elevated == Some(true),
    }
}
/// 应用一次模式选择。
///
/// - `persist = false` 用于「稍后决定」：本次按普通采集，不写配置；
/// - `allow_uac = true` 表示这是用户主动选择/提升，允许客户端线程请求一次 UAC；
/// - 已连接时的切换只发 Shutdown 让客户端自己按新模式恢复，避免两个 helper 并存。
pub fn apply_mode(
    handle: &CaptureHandle,
    mode: CaptureMode,
    persist: bool,
    allow_uac: bool,
) -> Result<CaptureModeStatus, String> {
    if persist {
        let dir = handle
            .data_dir()
            .ok_or_else(|| "无法获取配置目录，采集模式没有保存".to_string())?;
        let prefs = CapturePrefs::new(mode);
        crate::capture_prefs::write_prefs(dir, &prefs)?;
        handle.reload_prefs();
    }
    handle.set_session_mode(Some(mode));

    let policy = handle
        .launch_policy()
        .ok_or_else(|| "采集客户端未初始化".to_string())?;
    policy.set_mode(mode);
    policy.set_allow_uac(allow_uac);
    policy.clear_error();
    policy.reset_throttle();
    invalidate_task_cache();
    handle.resume_reconnect();

    // 用户显式切换模式时，权限不一致就先停掉旧 helper，再由重连线程按新模式启动；
    // 特别地，切回/确认 Standard 模式时不得静默继续复用残留的管理员 helper。
    let need_switch = needs_mode_switch(handle.connected(), mode, handle.helper_elevated());
    if need_switch {
        policy.mark_starting();
        handle.stop_helper();
    } else if !handle.connected() {
        // 用户刚做了选择/切换：立即进入「正在启动」，不要先闪一下「采集未连接」。
        policy.mark_starting();
    }
    // 未连接时不用命令线程自己拉起：客户端的重连循环会在下一次失败回调里按新模式启动，
    // 这样 UAC 不会阻塞 IPC 命令线程。
    Ok(capture_status(handle))
}

/// 首次选择窗口的三个选项：`full` / `standard` / `later`。
pub fn apply_prefs_choice(
    handle: &CaptureHandle,
    choice: &str,
) -> Result<CaptureModeStatus, String> {
    match choice {
        "full" => apply_mode(handle, CaptureMode::Full, true, true),
        "standard" => apply_mode(handle, CaptureMode::Standard, true, false),
        "later" => apply_mode(handle, CaptureMode::Standard, false, false),
        other => Err(format!("未知的采集模式：{other}")),
    }
}

/// 设置页切换：只接受 full / standard，并持久化。
pub fn set_capture_mode(handle: &CaptureHandle, mode: &str) -> Result<CaptureModeStatus, String> {
    match mode {
        "full" => apply_mode(handle, CaptureMode::Full, true, true),
        "standard" => apply_mode(handle, CaptureMode::Standard, true, false),
        other => Err(format!("未知的采集模式：{other}")),
    }
}

/// 「提升采集权限」：用户主动要求完整采集，持久化并允许一次 UAC。
pub fn elevate_capture(handle: &CaptureHandle) -> Result<CaptureModeStatus, String> {
    apply_mode(handle, CaptureMode::Full, true, true)
}

/// 「启动/修复采集组件」：按当前模式唤醒；这是用户主动操作，允许一次 UAC。
pub fn ensure_capture(handle: &CaptureHandle) -> Result<(), String> {
    let mode = handle.resolved_mode();
    let policy = handle
        .launch_policy()
        .ok_or_else(|| "采集客户端未初始化".to_string())?;
    policy.set_mode(mode);
    policy.set_allow_uac(true);
    policy.clear_error();
    policy.reset_throttle();
    invalidate_task_cache();
    handle.resume_reconnect();
    let need_switch = needs_mode_switch(handle.connected(), mode, handle.helper_elevated());
    if need_switch {
        policy.mark_starting();
        // 权限与目标模式不一致：停掉旧 helper 后由客户端按目标模式恢复。
        handle.stop_helper();
    } else if !handle.connected() {
        // 用户主动点「启动/修复」：立即显示「正在启动」。
        policy.mark_starting();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_prefs::{CapturePrefsState, PrefsLoad};

    #[test]
    fn explicit_switch_restarts_helper_in_both_directions() {
        assert!(!needs_mode_switch(false, CaptureMode::Full, Some(false)));
        assert!(needs_mode_switch(true, CaptureMode::Full, Some(false)));
        assert!(!needs_mode_switch(true, CaptureMode::Full, Some(true)));
        assert!(needs_mode_switch(true, CaptureMode::Standard, Some(true)));
        assert!(!needs_mode_switch(true, CaptureMode::Standard, Some(false)));
        assert!(!needs_mode_switch(true, CaptureMode::Standard, None));
    }

    #[test]
    fn effective_mode_follows_helper_elevation() {
        assert_eq!(effective_mode(true, Some(true)), CaptureMode::Full);
        assert_eq!(effective_mode(true, Some(false)), CaptureMode::Standard);
        assert_eq!(effective_mode(true, None), CaptureMode::Standard);
        assert_eq!(effective_mode(false, Some(true)), CaptureMode::Standard);
    }

    #[test]
    fn plan_launch_covers_all_combinations() {
        use CaptureMode::{Full, Standard};
        assert_eq!(
            plan_launch(Standard, true, false, false),
            LaunchPlan::SpawnStandard
        );
        assert_eq!(
            plan_launch(Standard, false, true, false),
            LaunchPlan::SpawnStandard
        );
        assert_eq!(
            plan_launch(Full, true, false, false),
            LaunchPlan::TriggerTask
        );
        assert_eq!(plan_launch(Full, true, true, true), LaunchPlan::TriggerTask);
        assert_eq!(
            plan_launch(Full, false, false, false),
            LaunchPlan::RefuseNeedsUac
        );
        assert_eq!(
            plan_launch(Full, false, true, false),
            LaunchPlan::RegisterTaskViaUac
        );
        assert_eq!(
            plan_launch(Full, false, true, true),
            LaunchPlan::WaitForUser
        );
    }

    #[test]
    fn prefs_state_defaults_to_standard_without_config() {
        let state = CapturePrefsState::from_load(PrefsLoad::Missing);
        assert_eq!(state.effective_mode(), CaptureMode::Standard);
        assert!(state.needs_consent);
        assert!(!state.corrupt);
        assert_eq!(state.persisted_mode(), None);

        let corrupt = CapturePrefsState::from_load(PrefsLoad::Corrupt("bad".into()));
        assert_eq!(corrupt.effective_mode(), CaptureMode::Standard);
        assert!(corrupt.corrupt);
        assert!(corrupt.needs_consent);
    }

    #[test]
    fn mark_starting_opens_bounded_window() {
        let policy = LaunchPolicy::new(None, CaptureMode::Standard);
        assert!(!policy.starting(false), "应用启动/切换前不应显示启动中");
        policy.mark_starting();
        assert!(policy.starting(false), "显式启动动作后应立即显示启动中");
        assert!(!policy.starting(true), "已连接就不再显示启动中");
    }

    #[test]
    fn launching_flag_keeps_starting_while_uac_blocks() {
        let policy = LaunchPolicy::new(None, CaptureMode::Full);
        // 模拟 `register_via_uac` 阻塞在 UAC 弹窗上：即便超过 STARTING_TTL，
        // 只要启动动作还没结束，也必须保持「启动中」，不能提前显示「未连接」。
        policy.launching.store(true, Ordering::Relaxed);
        assert!(policy.starting(false));
        policy.launching.store(false, Ordering::Relaxed);
        assert!(!policy.starting(false), "动作结束且窗口过期后才落回未连接");
    }

    #[test]
    fn disconnected_event_reopens_starting_window() {
        let policy = LaunchPolicy::new(None, CaptureMode::Standard);
        assert!(!policy.starting(false));
        policy.on_event(LaunchEvent::Disconnected);
        assert!(policy.starting(false), "helper 掉线/切换后应先显示启动中");
    }

    #[test]
    fn launch_attempts_are_throttled() {
        let policy = LaunchPolicy::new(None, CaptureMode::Standard);
        assert!(policy.begin_launch(), "第一次应当放行");
        assert!(!policy.begin_launch(), "节流窗口内不重复拉起");
        policy.reset_throttle();
        assert!(policy.begin_launch(), "reset_throttle 后应立刻放行");
    }

    #[test]
    fn uac_cancel_is_recognised() {
        assert!(is_uac_cancel("已取消管理员授权，开机自启没有变更"));
        assert!(is_uac_cancel("请求管理员权限失败：Win32 错误 1223"));
        assert!(!is_uac_cancel("采集组件配置失败（退出码 1）"));
        assert!(!is_uac_cancel("启动采集组件任务失败：任务不存在"));
    }

    #[test]
    fn uac_attempted_blocks_repeat_prompts_until_user_acts() {
        let policy = LaunchPolicy::new(None, CaptureMode::Full);
        assert!(!policy.allow_uac.load(Ordering::Relaxed));
        policy.set_allow_uac(true);
        assert!(!policy.uac_attempted.load(Ordering::Relaxed));
        assert!(!policy.uac_attempted.swap(true, Ordering::Relaxed));
        // 再次 set_allow_uac(true)（用户主动点按钮）才重置
        policy.set_allow_uac(true);
        assert!(!policy.uac_attempted.load(Ordering::Relaxed));
    }
}
