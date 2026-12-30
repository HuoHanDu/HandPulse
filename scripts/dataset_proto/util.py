"""路径与 I/O 小工具。

两个 Windows 坑（本机已实测）：
1. cv2.imread / imwrite 不支持非 ASCII 路径（仓库路径含中文），一律用 np.fromfile +
   cv2.imdecode / cv2.imencode + tofile。
2. MediaPipe 的 C++ 层用 ANSI 打开模型文件，非 ASCII 路径直接 FileNotFoundError，
   所以模型统一放 %LOCALAPPDATA%\\HandPulseDataset\\models（ASCII）。
"""

from __future__ import annotations

import os
import pathlib
import shutil
import sys

import cv2
import numpy as np

MODEL_URL = ("https://storage.googleapis.com/mediapipe-models/hand_landmarker/"
             "hand_landmarker/float16/1/hand_landmarker.task")


def models_dir() -> pathlib.Path:
    d = pathlib.Path(os.environ.get("LOCALAPPDATA", os.path.expanduser("~"))) / "HandPulseDataset" / "models"
    d.mkdir(parents=True, exist_ok=True)
    return d


def hand_model_path(download: bool = True) -> pathlib.Path:
    p = models_dir() / "hand_landmarker.task"
    if not p.exists() and download:
        import urllib.request
        print(f"[setup] 下载 hand_landmarker.task -> {p}")
        urllib.request.urlretrieve(MODEL_URL, p)
    if not str(p).isascii():
        raise SystemExit(f"模型路径必须纯 ASCII（MediaPipe 限制）: {p}")
    return p


def default_root() -> pathlib.Path:
    """数据集根目录：默认 %USERPROFILE%\\HandPulseDatasets（避开中文路径，方便 ffmpeg/MediaPipe）。"""
    root = pathlib.Path(os.environ.get("HP_DATASET_ROOT")
                        or pathlib.Path.home() / "HandPulseDatasets")
    root.mkdir(parents=True, exist_ok=True)
    return root


def find_ffmpeg() -> str:
    for cand in (shutil.which("ffmpeg"), r"D:\ffmpeg\bin\ffmpeg.exe", r"C:\ffmpeg\bin\ffmpeg.exe"):
        if cand and pathlib.Path(cand).exists():
            return cand
    raise SystemExit("找不到 ffmpeg，请安装或把 ffmpeg 加进 PATH")


def imread_unicode(path) -> np.ndarray | None:
    try:
        buf = np.fromfile(str(path), dtype=np.uint8)
    except OSError:
        return None
    if buf.size == 0:
        return None
    return cv2.imdecode(buf, cv2.IMREAD_COLOR)


def imwrite_unicode(path, img, quality: int = 90) -> bool:
    ok, buf = cv2.imencode(".jpg", img, [int(cv2.IMWRITE_JPEG_QUALITY), quality])
    if not ok:
        return False
    buf.tofile(str(path))
    return True


def require_ascii(path, what: str) -> pathlib.Path:
    p = pathlib.Path(path)
    if not str(p.resolve()).isascii():
        print(f"[warn] {what} 路径含非 ASCII 字符，ffmpeg/部分原生库可能出错: {p}", file=sys.stderr)
    return p


def fmt_us(t_us: int) -> str:
    return f"{t_us}"


if __name__ == "__main__":
    print("models ->", models_dir())
    print("root   ->", default_root())
    print("ffmpeg ->", find_ffmpeg())
    print("model  ->", hand_model_path(download=False))
