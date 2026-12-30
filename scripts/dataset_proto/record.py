"""一次性录制入口：键盘事件 + 摄像头视频 + 手部关键点，落到一个自包含会话目录。

示例：
    python record.py --camera 0 --duration 30 --participant p01 --tag typing --preview
    python record.py --camera 0 --duration 0            # 0 = 直到 Ctrl+C

键盘事件来自本文件的低级钩子（Windows），不依赖 HandPulse 主程序。
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
import time
from pathlib import Path

sys.stdout.reconfigure(encoding="utf-8", errors="replace")
sys.path.insert(0, str(Path(__file__).resolve().parent))

import cv2  # noqa: E402

import hp_layout  # noqa: E402
from cam import Grabber, PoseWorker, VideoWriter  # noqa: E402
from kbd import Canonicalizer, KeyboardHook  # noqa: E402
from session import Session  # noqa: E402
from util import default_root  # noqa: E402


def pct(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    return round(s[min(len(s) - 1, int(round((len(s) - 1) * p)))], 2)


def draw_overlay(frame, *, fps: float, duration: float, pressed: list[str],
                 calibration: dict | None, pose_hands: int):
    h, w = frame.shape[:2]
    cv2.circle(frame, (24, 24), 9, (40, 40, 220), -1)
    cv2.putText(frame, f"REC  {duration:6.1f}s", (42, 31), cv2.FONT_HERSHEY_SIMPLEX,
                0.7, (245, 245, 245), 2, cv2.LINE_AA)
    cv2.putText(frame, f"cam {fps:4.1f}fps  hands {pose_hands}", (42, 60),
                cv2.FONT_HERSHEY_SIMPLEX, 0.55, (200, 200, 200), 1, cv2.LINE_AA)
    if pressed:
        cv2.putText(frame, "down: " + " ".join(pressed[-8:]), (42, h - 18),
                    cv2.FONT_HERSHEY_SIMPLEX, 0.6, (120, 230, 120), 2, cv2.LINE_AA)


def main() -> int:
    ap = argparse.ArgumentParser(description="HandPulse 数据集原型：键盘 + 摄像头 + 手部关键点录制")
    ap.add_argument("--camera", type=int, default=0, help="摄像头索引")
    ap.add_argument("--backend", default="dshow", choices=["dshow", "msmf", "any"])
    ap.add_argument("--width", type=int, default=1280)
    ap.add_argument("--height", type=int, default=720)
    ap.add_argument("--fps", type=float, default=60.0, help="请求帧率（实际以设备为准）")
    ap.add_argument("--duration", type=float, default=30.0, help="录制秒数，0 表示直到 Ctrl+C")
    ap.add_argument("--participant", default="p00")
    ap.add_argument("--tag", default="rec", help="任务标签，如 typing / chords / mouse-free")
    ap.add_argument("--notes", default="")
    ap.add_argument("--out", default=str(default_root()), help="数据集根目录")
    ap.add_argument("--calibration", default=str(Path(__file__).resolve().parent / "calibration.json"))
    ap.add_argument("--no-pose", action="store_true")
    ap.add_argument("--preview", action="store_true", help="显示预览窗口（ESC 提前结束）")
    ap.add_argument("--keep-repeats", action="store_true", help="把自动重复的 down 也写进事件流")
    args = ap.parse_args()

    keys = hp_layout.load()
    scan_map = hp_layout.scan_index(keys)
    plane = hp_layout.plane_size_mm(keys)

    calibration = None
    cal_path = Path(args.calibration)
    if cal_path.exists():
        try:
            calibration = json.loads(cal_path.read_text(encoding="utf-8"))
            print(f"[cal] 已加载标定: {cal_path}")
        except Exception as exc:
            print(f"[cal] 标定文件读取失败，忽略: {exc}")
    else:
        print(f"[cal] 未找到标定文件（{cal_path}），本次不投影键位")

    hook = KeyboardHook()
    hook.start()
    print("[kbd] 低级键盘钩子已安装")

    grabber = Grabber(args.camera, args.width, args.height, args.fps, args.backend)
    info = grabber.open(probe_s=2.5)
    fps = info.measured_fps or info.nominal_fps or 30.0
    print(f"[cam] index={info.index} {info.width}x{info.height} {info.fourcc or '?'} "
          f"requested={args.fps:.0f} measured={fps:.1f}fps")

    sess = Session(Path(args.out), args.participant, args.tag, args.notes)
    if calibration:
        sess.save_calibration(calibration)
    print(f"[out] {sess.dir}")

    if not args.no_pose:
        print("[pose] 预热 mediapipe（约 7s，避免开头几秒没有姿态）", flush=True)
        import mediapipe  # noqa: F401

    video = None
    pose = None
    grabber.start()

    for i in (3, 2, 1):
        print(f"[rec] {i}...", flush=True)
        time.sleep(1.0)

    # 倒计时期间只有抓帧（预热），正式开始才落视频/姿态，避免把倒计时录进去
    frames0 = info.frames
    grabber.reset_recording_counters()
    steady = grabber.measure_fps(1.5)
    vid_fps = steady or fps
    print(f"[cam] 稳态帧率 {vid_fps:.1f}fps（视频名义帧率）", flush=True)
    video = VideoWriter(grabber, sess.video_path, vid_fps, sess.dir / "video_frames.jsonl")
    pose = None if args.no_pose else PoseWorker(grabber, sess.pose_bin, sess.pose_index)
    frames0 = info.frames
    grabber.reset_recording_counters()
    video.start()
    if pose:
        pose.start()
        time.sleep(0.25)  # landmarker 初始化 ~60ms
    # 丢掉倒计时/预热期间的按键记录，保证 keys.jsonl 只覆盖真实录制窗口
    hook.drain()
    canon = Canonicalizer(scan_map, keep_repeats=args.keep_repeats)
    rec_start_qpc = time.perf_counter_ns() // 1000
    print("[rec] 开始录制（Ctrl+C 结束）", flush=True)

    pressed_labels: list[str] = []
    t_start = time.perf_counter()
    last_counter = 0.0
    esc = False

    try:
        while True:
            now = time.perf_counter()
            elapsed = now - t_start
            if args.duration > 0 and elapsed >= args.duration:
                break
            events = canon.events(hook.drain())
            if events:
                sess.write_events(events)
                for ev in events:
                    kid = ev.get("keyId")
                    if kid is None:
                        continue
                    if ev["k"] == "kd":
                        pressed_labels.append(ev.get("label") or str(kid))
                    elif ev["k"] == "ku":
                        if ev.get("label") in pressed_labels:
                            pressed_labels.remove(ev["label"])

            if now - last_counter >= 1.0:
                last_counter = now
                infer = pose.infer_ms if pose else []
                sess.write_counter({
                    "elapsed": round(elapsed, 2),
                    "frames": info.frames - frames0,
                    "fps": round((info.frames - frames0) / max(elapsed, 0.5), 1),
                    "video_dropped": grabber.video_dropped,
                    "read_failures": info.read_failures,
                    "pose_frames": pose.processed if pose else 0,
                    "pose_hand_frames": pose.hand_frames if pose else 0,
                    "infer_p50_ms": round(statistics.median(infer[-60:]), 1) if infer else 0,
                    "kd": sess.counts["kd"],
                    "repeats": canon.repeats,
                    "orphans": canon.orphans,
                    "unmapped": canon.unmapped,
                })
                if args.preview:
                    item = grabber.latest()
                    if item is not None:
                        frame = item[2].copy()
                        draw_overlay(frame, fps=fps, duration=elapsed,
                                     pressed=pressed_labels, calibration=calibration,
                                     pose_hands=pose.hand_frames)
                        cv2.imshow("HandPulse dataset proto", frame)
                if args.preview and cv2.waitKey(1) & 0xFF == 27:
                    esc = True
                    break
            else:
                time.sleep(0.02)
    except KeyboardInterrupt:
        print("\n[rec] 用户中断")
    finally:
        rec_stop_qpc = time.perf_counter_ns() // 1000

    print("[rec] 收尾...", flush=True)
    t_stop = time.perf_counter()

    def _stop_one(name: str, fn) -> None:
        t0 = time.perf_counter()
        fn()
        print(f"[stop] {name} {time.perf_counter() - t0:.2f}s", flush=True)

    if pose:
        _stop_one("pose", pose.stop)
        if pose.error:
            print(f"[pose] 错误: {pose.error}")
    if video:
        _stop_one("video", video.stop)
    _stop_one("grabber", grabber.stop)
    _stop_one("hook", hook.stop)
    print(f"[stop] 合计 {time.perf_counter() - t_stop:.2f}s", flush=True)
    if args.preview:
        cv2.destroyAllWindows()

    intervals = grabber.frame_intervals_ms()
    infer = pose.infer_ms if pose else []
    lag = pose.lag_ms if pose else []
    rec_frames = info.frames - frames0
    rec_elapsed = max((rec_stop_qpc - rec_start_qpc) / 1e6, 1e-6)
    extra = {
        "camera": {
            "index": info.index, "backend": info.backend, "fourcc": info.fourcc,
            "width": info.width, "height": info.height,
            "nominal_fps": round(info.nominal_fps, 2),
            "probe_fps": round(fps, 2),
            "video_fps": round(vid_fps, 2),
            "actual_fps": round(rec_frames / rec_elapsed, 2),
            "frames": rec_frames,
            "video_frames_written": video.written if video else 0,
            "video_encoder": video.encoder if video else None,
            "video_dropped": grabber.video_dropped, "read_failures": info.read_failures,
        },
        "pose": {
            "enabled": pose is not None,
            "model": "hand_landmarker.task" if pose else None,
            "frames": pose.processed if pose else 0,
            "hand_frames": pose.hand_frames if pose else 0,
            "hand_rate": round(pose.hand_frames / pose.processed, 3) if pose and pose.processed else 0,
            "infer_ms_p50": round(statistics.median(infer), 1) if infer else 0,
            "infer_ms_p95": pct(infer, 0.95),
            "queue_lag_ms_p50": round(statistics.median(lag), 1) if lag else 0,
            "covered_ratio": round(pose.processed / max(rec_frames, 1), 3) if pose else 0,
            "error": pose.error if pose else None,
        },
        "keyboard": {
            "layout": "qwerty-104", "keys": len(keys), "plane_mm": list(plane),
            "repeats": canon.repeats, "orphans": canon.orphans, "unmapped": canon.unmapped,
            "esc_stopped": esc,
        },
        "frame_interval_ms": {
            "p50": pct(intervals, 0.50), "p95": pct(intervals, 0.95),
            "p99": pct(intervals, 0.99), "max": round(max(intervals), 2) if intervals else 0,
        },
        "recording": {
            "start_qpc_us": rec_start_qpc,
            "stop_qpc_us": rec_stop_qpc,
            "duration_s": round(rec_elapsed, 3),
        },
        "video_error": video.error if video else "video writer 未启动",
    }
    out = sess.finalize(extra)
    if video.error:
        print(f"[video] 错误: {video.error}")

    try:
        import analyze
        analyze.report(out, write=True)
    except Exception as exc:
        print(f"[qc] 分析失败（不影响数据）: {exc}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
