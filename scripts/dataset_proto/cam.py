"""采集：摄像头抓帧 + ffmpeg 视频落盘 + MediaPipe 手部关键点。

三条线程：
  Grabber     只做 cap.read() 并立刻打 perf_counter 时间戳，不碰磁盘/推理
  VideoWriter 把帧通过管道喂给 ffmpeg(libx264)，有界队列，满了丢帧并计数
  PoseWorker  取「最新」一帧做 HandLandmarker(VIDEO 模式)，记录推理耗时

所有时间戳都是绝对 QPC 微秒（perf_counter_ns()//1000），与 kbd.py 同一时基。
"""

from __future__ import annotations

import collections
import struct
import threading
import time
from dataclasses import dataclass, field
from typing import Callable

import cv2
import numpy as np

from util import hand_model_path

# pose 二进制记录（定长，方便 numpy/struct 直接读）
#   frame: fi(u32) t_grab_us(u64) t_done_us(u64) n_hands(u8) pad(u8) pad2(u16) = 24B
#   hand : score(f32) hand(u8:0=Left,1=Right) pad(3B) img21x3(f32) world21x3(f32) = 512B
FRAME_HDR = struct.Struct("<IQQBBH")
HAND_REC = struct.Struct("<fB3x" + "f" * 63 + "f" * 63)
HAND_LABEL = {0: "Left", 1: "Right", 2: "Unknown"}

# MediaPipe 1.2.3 的 HandLandmarker.close() 会卡在永不完成的 future 上，连 __del__ 也会卡。
# 用模块级强引用把实例钉住，避免线程退出时触发析构；进程退出时由系统回收。
_KEEP_ALIVE: list = []


@dataclass
class CameraInfo:
    index: int
    backend: str
    width: int = 0
    height: int = 0
    nominal_fps: float = 0.0
    measured_fps: float = 0.0
    fourcc: str = ""
    frames: int = 0
    frames_dropped: int = 0
    read_failures: int = 0


class Grabber(threading.Thread):
    def __init__(self, index: int, width: int, height: int, fps: float,
                 backend: str = "dshow", queue_max: int = 8):
        super().__init__(name="grabber", daemon=True)
        self.info = CameraInfo(index=index, backend=backend)
        self._req_w, self._req_h, self._req_fps = width, height, fps
        self._queue: collections.deque = collections.deque(maxlen=1)
        self._video_q: collections.deque = collections.deque(maxlen=queue_max)
        self._cond = threading.Condition()
        self._stop = threading.Event()
        self._latest: tuple[int, int, np.ndarray] | None = None
        self._next_idx = 0
        self.frame_times: list[int] = []
        self.video_dropped = 0
        self.cap: cv2.VideoCapture | None = None

    # ---- 生命周期 ----
    def open(self, probe_s: float = 1.0) -> CameraInfo:
        api = {"dshow": cv2.CAP_DSHOW, "msmf": cv2.CAP_MSMF, "any": cv2.CAP_ANY}.get(
            self.info.backend.lower(), cv2.CAP_DSHOW)
        cap = cv2.VideoCapture(self.info.index, api)
        if not cap.isOpened():
            raise SystemExit(f"打不开摄像头 index={self.info.index} backend={self.info.backend}")
        cap.set(cv2.CAP_PROP_FRAME_WIDTH, self._req_w)
        cap.set(cv2.CAP_PROP_FRAME_HEIGHT, self._req_h)
        cap.set(cv2.CAP_PROP_FPS, self._req_fps)
        try:
            cap.set(cv2.CAP_PROP_BUFFERSIZE, 1)
        except Exception:
            pass
        self.cap = cap
        self.info.width = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
        self.info.height = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
        self.info.nominal_fps = float(cap.get(cv2.CAP_PROP_FPS) or 0.0)
        cc = int(cap.get(cv2.CAP_PROP_FOURCC) or 0)
        self.info.fourcc = "".join(chr((cc >> (8 * i)) & 0xFF) for i in range(4)) if cc > 0 else ""

        # 预热 + 实测帧率（丢弃前 1s 的自动曝光/带宽爬升，只看稳态）
        warm = 1.0
        t0 = time.perf_counter()
        stamps: list[float] = []
        while time.perf_counter() - t0 < probe_s:
            if cap.read()[0]:
                t = time.perf_counter()
                if t - t0 >= warm:
                    stamps.append(t)
            else:
                self.info.read_failures += 1
                time.sleep(0.005)
        if len(stamps) >= 5:
            span = stamps[-1] - stamps[0]
            self.info.measured_fps = (len(stamps) - 1) / span if span > 0 else 0.0
        elif stamps:
            self.info.measured_fps = len(stamps) / max(time.perf_counter() - t0 - warm, 1e-6)
        else:
            self.info.measured_fps = 0.0
        return self.info

    def run(self) -> None:
        assert self.cap is not None
        while not self._stop.is_set():
            ok, frame = self.cap.read()
            t_us = time.perf_counter_ns() // 1000
            if not ok:
                self.info.read_failures += 1
                time.sleep(0.004)
                continue
            self.info.frames += 1
            self.frame_times.append(t_us)
            item = (self._next_idx, t_us, frame)
            self._next_idx += 1
            with self._cond:
                if len(self._video_q) >= self._video_q.maxlen:
                    self.video_dropped += 1          # 写盘跟不上就丢，保证时间戳诚实
                else:
                    self._video_q.append(item)
                self._latest = item
                self._cond.notify_all()

    def stop(self) -> None:
        self._stop.set()
        self.join(timeout=3.0)
        if self.cap is not None:
            self.cap.release()

    def reset_recording_counters(self) -> None:
        """倒计时结束、正式开始录制时调用：丢掉预热帧、清零丢帧计数。"""
        with self._cond:
            self._video_q.clear()
            self.video_dropped = 0

    def measure_fps(self, duration: float = 1.5) -> float:
        """相机动起来之后测稳态帧率（间隔中位数），给视频写盘当名义帧率。"""
        t0 = time.perf_counter()
        while time.perf_counter() - t0 < duration:
            time.sleep(0.02)
        ts = self.frame_times[-max(10, int(duration * 60)):]
        if len(ts) < 6:
            return 0.0
        d = sorted((b - a) / 1000.0 for a, b in zip(ts, ts[1:]))
        med = d[len(d) // 2]
        return 1000.0 / med if med > 0 else 0.0

    # ---- 消费接口 ----
    def pop_video(self, timeout: float = 0.2) -> tuple[int, int, np.ndarray] | None:
        with self._cond:
            if not self._video_q:
                self._cond.wait(timeout)
            if not self._video_q:
                return None
            return self._video_q.popleft()

    def latest(self) -> tuple[int, int, np.ndarray] | None:
        with self._cond:
            return self._latest

    def frame_intervals_ms(self) -> list[float]:
        ts = self.frame_times
        return [(b - a) / 1000.0 for a, b in zip(ts, ts[1:])]


# 本机 ffmpeg 是 LGPL 构建，没有 libx264；按「硬件优先、兼容兜底」挑一个能用的 H.264 编码器
_ENCODER_PREFERENCE = [
    ("h264_nvenc", ["-c:v", "h264_nvenc", "-preset", "p1", "-rc", "vbr",
                    "-b:v", "6M", "-maxrate", "8M", "-bufsize", "12M"]),
    ("h264_mf", ["-c:v", "h264_mf", "-b:v", "6M"]),
    ("libopenh264", ["-c:v", "libopenh264", "-b:v", "6M"]),
    ("libx264", ["-c:v", "libx264", "-preset", "veryfast", "-crf", "23"]),
    ("mpeg4", ["-c:v", "mpeg4", "-q:v", "4"]),
]


def pick_encoder(ffmpeg_bin: str) -> tuple[str, list[str]]:
    import subprocess
    try:
        out = subprocess.run([ffmpeg_bin, "-hide_banner", "-encoders"],
                             capture_output=True, text=True, timeout=20).stdout
    except Exception:
        out = ""
    for name, args in _ENCODER_PREFERENCE:
        if name in out:
            return name, args
    return "mpeg4", ["-c:v", "mpeg4", "-q:v", "4"]


class VideoWriter(threading.Thread):
    """通过管道把 BGR 帧交给 ffmpeg，输出 H.264 mp4。"""

    def __init__(self, grabber: Grabber, out_path, fps: float, index_path=None):
        super().__init__(name="video-writer", daemon=True)
        self.grabber = grabber
        self.out_path = str(out_path)
        self.index_path = index_path
        self.fps = max(fps, 1.0)
        self._stop = threading.Event()
        self.written = 0
        self.error: str | None = None
        self.encoder: str = ""
        self._proc = None
        self._index_fh = None

    def run(self) -> None:
        import subprocess
        from util import find_ffmpeg

        ff = find_ffmpeg()
        self.encoder, enc_args = pick_encoder(ff)
        w, h = self.grabber.info.width, self.grabber.info.height
        cmd = [
            ff, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "rawvideo", "-pix_fmt", "bgr24", "-s", f"{w}x{h}",
            "-r", f"{self.fps:.3f}", "-i", "pipe:0",
            "-an", *enc_args, "-pix_fmt", "yuv420p",
            "-movflags", "+faststart", self.out_path,
        ]
        try:
            self._proc = subprocess.Popen(cmd, stdin=subprocess.PIPE,
                                          stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        except Exception as exc:
            self.error = f"ffmpeg 启动失败: {exc}"
            return
        try:
            if self.index_path:
                self._index_fh = open(self.index_path, "w", encoding="utf-8", buffering=1 << 14)
            while not self._stop.is_set():
                item = self.grabber.pop_video(0.2)
                if item is None:
                    continue
                idx, t_us, frame = item
                if frame.shape[1] != w or frame.shape[0] != h:
                    frame = cv2.resize(frame, (w, h))
                assert self._proc.stdin is not None
                self._proc.stdin.write(frame.tobytes())
                if self._index_fh is not None:
                    # 每帧真实时间戳：视频名义帧率不准时，靠这个对齐
                    self._index_fh.write('{"fi":%d,"t":%d}\n' % (idx, t_us))
                self.written += 1
        except (BrokenPipeError, OSError) as exc:
            self.error = f"ffmpeg 管道中断: {exc}"
        finally:
            if self._index_fh is not None:
                self._index_fh.close()
            try:
                assert self._proc.stdin is not None
                self._proc.stdin.close()
            except Exception:
                pass
            try:
                self._proc.wait(timeout=20)
            except Exception:
                self._proc.kill()
            if self._proc.returncode not in (0, None):
                err = b""
                if self._proc.stderr is not None:
                    err = self._proc.stderr.read()[-400:]
                self.error = f"ffmpeg 退出码 {self._proc.returncode}: {err.decode('utf-8', 'replace')}"

    def stop(self) -> None:
        self._stop.set()
        self.join(timeout=30.0)


class PoseWorker(threading.Thread):
    def __init__(self, grabber: Grabber, pose_bin, pose_index, num_hands: int = 2):
        super().__init__(name="pose", daemon=True)
        self.grabber = grabber
        self.out_bin = open(pose_bin, "wb")
        self.out_idx = open(pose_index, "w", encoding="utf-8")
        self.num_hands = num_hands
        self._stop = threading.Event()
        self._last_fi = -1
        self.processed = 0
        self.hand_frames = 0
        self.infer_ms: list[float] = []
        self.lag_ms: list[float] = []
        self.error: str | None = None

    def run(self) -> None:
        try:
            import mediapipe as mp
            from mediapipe.tasks.python import vision
            from mediapipe.tasks.python.core.base_options import BaseOptions
        except Exception as exc:  # pragma: no cover
            self.error = f"mediapipe 导入失败: {exc}"
            return
        model = hand_model_path()
        try:
            landmarker = vision.HandLandmarker.create_from_options(
                vision.HandLandmarkerOptions(
                    base_options=BaseOptions(model_asset_path=str(model)),
                    running_mode=vision.RunningMode.VIDEO,
                    num_hands=self.num_hands,
                    min_hand_detection_confidence=0.5,
                    min_hand_presence_confidence=0.5,
                    min_tracking_confidence=0.5,
                )
            )
        except Exception as exc:
            self.error = f"HandLandmarker 初始化失败: {exc}"
            return
        _KEEP_ALIVE.append(landmarker)

        import json

        while not self._stop.is_set():
            item = self.grabber.latest()
            if item is None or item[0] == self._last_fi:
                time.sleep(0.003)
                continue
            fi, t_grab, frame = item
            self._last_fi = fi
            rgb = cv2.cvtColor(frame, cv2.COLOR_BGR2RGB)
            mp_img = mp.Image(image_format=mp.ImageFormat.SRGB, data=rgb)
            ts_ms = int(t_grab // 1000)
            t_infer0 = time.perf_counter_ns()
            try:
                res = landmarker.detect_for_video(mp_img, ts_ms)
            except Exception as exc:
                self.error = f"detect_for_video 失败: {exc}"
                break
            t_infer1 = time.perf_counter_ns()
            t_done = t_infer1 // 1000
            self.infer_ms.append((t_infer1 - t_infer0) / 1e6)
            self.lag_ms.append((t_infer0 // 1000 - t_grab) / 1000.0)
            hands = []
            for hi, lm_list in enumerate(res.hand_landmarks):
                hand_idx = 2
                score = 0.0
                try:
                    cat = res.handedness[hi][0]
                    score = float(cat.score)
                    name = str(cat.category_name).lower()
                    hand_idx = 0 if name.startswith("left") else 1 if name.startswith("right") else 2
                except Exception:
                    pass
                img = [c for p in lm_list for c in (p.x, p.y, p.z)][:63]
                world = []
                try:
                    world = [c for p in res.world_landmarks[hi] for c in (p.x, p.y, p.z)][:63]
                except Exception:
                    pass
                img += [0.0] * (63 - len(img))
                world += [0.0] * (63 - len(world))
                hands.append((score, hand_idx, img, world))
            hands.sort(key=lambda h: -h[0])
            hands = hands[:2]
            self.out_bin.write(FRAME_HDR.pack(fi, t_grab, t_done, len(hands), 0, 0))
            for score, hand_idx, img, world in hands:
                self.out_bin.write(HAND_REC.pack(score, hand_idx, *img, *world))
            self.out_idx.write(json.dumps({
                "fi": fi, "t": t_grab, "td": t_done, "n": len(hands),
                "h": [[HAND_LABEL[h[1]], round(h[0], 3)] for h in hands],
            }, separators=(",", ":")) + "\n")
            self.processed += 1
            if hands:
                self.hand_frames += 1
            if self.processed % 30 == 0:
                self.out_bin.flush()
                self.out_idx.flush()

        # 注意：不要调用 landmarker.close()。MediaPipe 1.2.3 的 close() 会卡在一个永不完成的
        # future 上（实测 10s+ 不返回），进程退出时会自行回收，这里直接跳过。
        self.out_bin.flush()
        self.out_idx.flush()
        self.out_bin.close()
        self.out_idx.close()

    def stop(self) -> None:
        self._stop.set()
        self.join(timeout=10.0)
        if self.is_alive():
            import sys as _sys
            import traceback as _tb
            frame = _sys._current_frames().get(self.ident)
            where = "".join(_tb.format_stack(frame)) if frame else "?"
            self.error = (self.error or "") + f"\n[pose] 线程未退出:\n{where}"

    def fps(self) -> float:
        return len(self.infer_ms) / max(sum(self.infer_ms) / 1000.0, 1e-6) if self.infer_ms else 0.0
