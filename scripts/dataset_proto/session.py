"""一次录制的会话目录 + manifest + 事件/统计写盘。

目录（自包含，可整目录拷走）：
    <root>/<YYYYmmddTHHMMSS>_<participant>_<tag>/
        session.json        会话元数据（结束时补全统计）
        keys.jsonl          键盘状态迁移事件
        counters.jsonl      1Hz 采集健康度
        video.mp4           H.264
        pose.bin            手部关键点定长二进制
        pose_index.jsonl    每帧时间戳/检手状态
        calibration.json    键盘四角 + 单应矩阵（若已标定）
        DONE                完成标记
"""

from __future__ import annotations

import json
import os
import platform
import socket
import sys
import time
from datetime import datetime
from pathlib import Path

TOOL_VERSION = "0.1.0"


def _iso_now() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


class Session:
    def __init__(self, root: Path, participant: str, tag: str, notes: str = ""):
        stamp = datetime.now().strftime("%Y%m%dT%H%M%S")
        slug = f"{stamp}_{participant or 'p'}_{tag or 'rec'}"
        self.dir = Path(root) / slug
        self.dir.mkdir(parents=True, exist_ok=True)
        self.session_id = slug
        self.participant = participant
        self.tag = tag
        self.notes = notes
        self.video_path = self.dir / "video.mp4"
        self.keys_path = self.dir / "keys.jsonl"
        self.counters_path = self.dir / "counters.jsonl"
        self.pose_bin = self.dir / "pose.bin"
        self.pose_index = self.dir / "pose_index.jsonl"
        self._keys = open(self.keys_path, "w", encoding="utf-8", buffering=1 << 16)
        self._counters = open(self.counters_path, "w", encoding="utf-8", buffering=1 << 14)
        self.start_qpc_us = time.perf_counter_ns() // 1000
        self.start_unix_ns = time.time_ns()
        self.clock_start = self.clock_samples(3)
        self.meta: dict = {}
        self.counts = {"kd": 0, "ku": 0, "kr": 0, "orphans": 0, "unmapped": 0}
        self.unique_keys: set[int] = set()
        self.hold_sum_us = 0
        self.hold_n = 0
        self.counter_rows: list[dict] = []

    # ---- 时钟 ----
    @staticmethod
    def clock_samples(n: int = 3, gap_s: float = 0.1) -> list[list[int]]:
        out = []
        for _ in range(n):
            qpc = time.perf_counter_ns()
            unix = time.time_ns()
            out.append([qpc, unix])
            time.sleep(gap_s)
        return out

    # ---- 写入 ----
    def write_events(self, events: list[dict]) -> None:
        for ev in events:
            self._keys.write(json.dumps(ev, ensure_ascii=False, separators=(",", ":")) + "\n")
            kind = ev["k"]
            self.counts[kind] = self.counts.get(kind, 0) + 1
            if ev.get("keyId") is not None:
                self.unique_keys.add(int(ev["keyId"]))
            if kind == "ku" and isinstance(ev.get("hold"), int) and ev["hold"] > 0:
                self.hold_sum_us += ev["hold"]
                self.hold_n += 1
            if kind == "ku" and ev.get("keyId") is None:
                pass

    def write_counter(self, row: dict) -> None:
        row = dict(row)
        row["t"] = time.perf_counter_ns() // 1000
        self._counters.write(json.dumps(row, separators=(",", ":")) + "\n")
        self.counter_rows.append(row)

    def save_calibration(self, payload: dict) -> None:
        (self.dir / "calibration.json").write_text(
            json.dumps(payload, ensure_ascii=False, indent=1), encoding="utf-8")

    # ---- 收尾 ----
    def finalize(self, extra: dict) -> Path:
        self._keys.flush()
        self._keys.close()
        self._counters.flush()
        self._counters.close()
        end_qpc = time.perf_counter_ns() // 1000
        clock_end = self.clock_samples(3, 0.05)
        manifest = {
            "v": 1,
            "session_id": self.session_id,
            "tool": "dataset_proto",
            "tool_version": TOOL_VERSION,
            "created_at": _iso_now(),
            "created_unix_ns": self.start_unix_ns,
            "participant": self.participant,
            "tag": self.tag,
            "notes": self.notes,
            "host": {"hostname": socket.gethostname(), "platform": platform.platform()},
            "python": sys.version.split()[0],
            "clock": {
                "unit": "qpc_us",
                "description": "时间戳均为 time.perf_counter_ns()//1000（Windows QPC），"
                               "与 Rust Instant 同一时基；下列采样给出 QPC->Unix 的映射",
                "start_samples": self.clock_start,
                "end_samples": clock_end,
                "offset_us_est": (clock_end[0][0] // 1000) - (clock_end[0][1] // 1000),
            },
            "recording": {
                "start_qpc_us": self.start_qpc_us,
                "stop_qpc_us": end_qpc,
                "duration_s": round((end_qpc - self.start_qpc_us) / 1e6, 3),
            },
            "counts": {
                **self.counts,
                "unique_keys": len(self.unique_keys),
                "hold_avg_ms": round(self.hold_sum_us / self.hold_n / 1000.0, 1) if self.hold_n else 0,
            },
            "files": {
                "video": "video.mp4",
                "video_frames": "video_frames.jsonl",
                "keys": "keys.jsonl",
                "counters": "counters.jsonl",
                "pose": "pose.bin",
                "pose_index": "pose_index.jsonl",
                "calibration": "calibration.json" if (self.dir / "calibration.json").exists() else None,
            },
        }
        manifest.update({k: v for k, v in extra.items() if k != "recording"})
        if isinstance(extra.get("recording"), dict):
            manifest["recording"].update(extra["recording"])
        (self.dir / "session.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=1), encoding="utf-8")
        (self.dir / "DONE").write_text(
            f"{datetime.now().astimezone().isoformat(timespec='seconds')}\n", encoding="utf-8")
        return self.dir
