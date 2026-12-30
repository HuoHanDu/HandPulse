//! 采集线程启动：真实采集（委托 core）或脚本化模拟（测试/演示）。
//!
//! 两种模式共用同一个 `Aggregator` 与 `BucketSink`，差别只在 `RawEvent` 从哪来。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::bounded;
use handpulse_capture_core::{BucketSink, Shared, aggregator, keymap};

use crate::HelperError;
use crate::sim::{ScriptedStep, demo_script};

#[derive(Clone, Debug, Default)]
pub enum CaptureMode {
    /// 真实 Raw Input / 钩子 / 手柄。
    #[default]
    Real,
    /// 脚本事件（测试与 `--simulate`）。
    Simulated(Vec<ScriptedStep>),
}

impl CaptureMode {
    pub fn simulated_demo() -> Self {
        Self::Simulated(demo_script())
    }
}

/// 采集线程的生命周期包装；`stop` 只等待模拟喂事件线程退出。
pub struct CaptureGuard {
    simulated_feed: Option<SimulatedFeed>,
}

struct SimulatedFeed {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

impl CaptureGuard {
    pub fn stop(self) {
        if let Some(feed) = self.simulated_feed {
            feed.stop.store(true, Ordering::Relaxed);
            let _ = feed.handle.join();
        }
    }
}

pub fn start(
    shared: Arc<Shared>,
    sink: Option<Arc<dyn BucketSink>>,
    mode: &CaptureMode,
) -> Result<CaptureGuard, HelperError> {
    match mode {
        CaptureMode::Real => {
            handpulse_capture_core::start(shared, sink);
            Ok(CaptureGuard {
                simulated_feed: None,
            })
        }
        CaptureMode::Simulated(script) => {
            let (tx, rx) = bounded(8192);
            let keymap = Arc::new(keymap::load());
            let feed_blocked = shared.clone();
            std::thread::Builder::new()
                .name("hp-sim-aggregator".into())
                .spawn(move || aggregator::run(shared, keymap, rx, sink))
                .map_err(|e| HelperError::CaptureStart(format!("模拟 aggregator 线程：{e}")))?;
            let script = script.clone();
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = stop.clone();
            let handle = std::thread::Builder::new()
                .name("hp-sim-feed".into())
                .spawn(move || {
                    for step in script {
                        if step.delay_ms > 0 {
                            std::thread::sleep(Duration::from_millis(step.delay_ms));
                        }
                        let blocked = feed_blocked.input_blocked();
                        if tx
                            .send(handpulse_capture_core::CapturedEvent::new(
                                step.event.to_raw(),
                                blocked,
                            ))
                            .is_err()
                        {
                            return;
                        }
                    }
                    // 脚本播完后不立刻退出：这里还持有 RawEvent 发送端，一旦释放，
                    // aggregator 会因为 channel 断开而提前结束，关闭不了当前桶。
                    // 真实采集中 Raw Input 线程的生命周期天然覆盖整个进程，没有这个问题。
                    while !thread_stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    drop(tx);
                })
                .map_err(|e| HelperError::CaptureStart(format!("模拟事件线程：{e}")))?;
            Ok(CaptureGuard {
                simulated_feed: Some(SimulatedFeed { stop, handle }),
            })
        }
    }
}
