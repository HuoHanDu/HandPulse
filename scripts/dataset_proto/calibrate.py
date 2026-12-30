"""键盘平面标定：点 4 个角 -> 单应矩阵 -> 每个键在图像中的位置。

用法：
    python calibrate.py                 # 默认 --camera 0
    python calibrate.py --camera 1 --width 1280 --height 720 --out calibration.json

操作：
    SPACE   冻结当前画面（建议先把手移开，让键盘完整可见）
    鼠标左键 依次点键盘上「左上 -> 右上 -> 右下 -> 左下」四个角，
            点的位置对准键帽区域的外沿（Esc 左上角 / 小键盘右下角）
    R       重来
    S       保存并退出
    ESC     放弃退出

标定结果 calibration.json 里是「键盘平面 mm -> 图像 px」的单应矩阵，
外加 104 个键的中心点/四角点在图像中的坐标。换机位/换键盘就要重标。
"""

from __future__ import annotations

import argparse
import json
import sys
import time
from datetime import datetime
from pathlib import Path

sys.stdout.reconfigure(encoding="utf-8", errors="replace")
sys.path.insert(0, str(Path(__file__).resolve().parent))

import cv2  # noqa: E402
import numpy as np  # noqa: E402

import hp_layout  # noqa: E402
from cam import Grabber  # noqa: E402
from util import imwrite_unicode  # noqa: E402

HERE = Path(__file__).resolve().parent
ORDER = ("左上", "右上", "右下", "左下")


class State:
    def __init__(self) -> None:
        self.frozen = False
        self.frame = None
        self.points: list[tuple[float, float]] = []


def on_mouse(event, x, y, flags, st: State):
    if event == cv2.EVENT_LBUTTONDOWN and st.frozen and len(st.points) < 4:
        st.points.append((float(x), float(y)))


def homography(plane_w: float, plane_h: float, pts_px: list[tuple[float, float]]) -> np.ndarray:
    src = np.float32([[0, 0], [plane_w, 0], [plane_w, plane_h], [0, plane_h]])
    dst = np.float32(pts_px)
    return cv2.getPerspectiveTransform(src, dst)


def project(keys: list[dict], H: np.ndarray) -> tuple[dict, dict]:
    pts = np.float32([[[k["x_mm"], k["y_mm"]], [k["x_mm"] + k["w_mm"], k["y_mm"]],
                       [k["x_mm"] + k["w_mm"], k["y_mm"] + k["h_mm"]], [k["x_mm"], k["y_mm"] + k["h_mm"]]]
                      for k in keys]).reshape(-1, 1, 2)
    proj = cv2.perspectiveTransform(pts, H).reshape(len(keys), 4, 2)
    centers, boxes = {}, {}
    for k, box in zip(keys, proj):
        c = box.mean(axis=0)
        centers[str(k["key_id"])] = [round(float(c[0]), 1), round(float(c[1]), 1)]
        boxes[str(k["key_id"])] = [[round(float(p[0]), 1), round(float(p[1]), 1)] for p in box]
    return centers, boxes


def main() -> int:
    ap = argparse.ArgumentParser(description="键盘四角标定")
    ap.add_argument("--camera", type=int, default=0)
    ap.add_argument("--backend", default="dshow", choices=["dshow", "msmf", "any"])
    ap.add_argument("--width", type=int, default=1280)
    ap.add_argument("--height", type=int, default=720)
    ap.add_argument("--fps", type=float, default=60.0)
    ap.add_argument("--out", default=str(HERE / "calibration.json"))
    args = ap.parse_args()

    keys = hp_layout.load()
    plane_w, plane_h = hp_layout.plane_size_mm(keys)
    print(f"[cal] 键盘平面 {plane_w} x {plane_h} mm（1u=19.05mm，104 键标准布局）")

    grab = Grabber(args.camera, args.width, args.height, args.fps, args.backend)
    info = grab.open(probe_s=0.8)
    grab.start()
    print(f"[cal] 相机 {info.width}x{info.height} {info.fourcc} ~{info.measured_fps:.1f}fps")

    st = State()
    win = "HandPulse calibration - SPACE freeze / click 4 corners / S save / R reset / ESC quit"
    cv2.namedWindow(win, cv2.WINDOW_NORMAL)
    cv2.setMouseCallback(win, on_mouse, st)
    saved = False

    while True:
        if not st.frozen:
            item = grab.latest()
            if item is not None:
                st.frame = item[2].copy()
        if st.frame is None:
            if cv2.waitKey(10) & 0xFF == 27:
                break
            continue
        vis = st.frame.copy()
        h, w = vis.shape[:2]
        if not st.frozen:
            msg = "SPACE = freeze frame (move hands away, keyboard fully visible)"
            cv2.putText(vis, msg, (20, 34), cv2.FONT_HERSHEY_SIMPLEX, 0.6, (0, 0, 0), 3, cv2.LINE_AA)
            cv2.putText(vis, msg, (20, 34), cv2.FONT_HERSHEY_SIMPLEX, 0.6, (230, 230, 230), 1, cv2.LINE_AA)
        else:
            for i, p in enumerate(st.points):
                cv2.circle(vis, (int(p[0]), int(p[1])), 7, (0, 220, 255), -1)
                cv2.putText(vis, ORDER[i], (int(p[0]) + 9, int(p[1]) - 8),
                            cv2.FONT_HERSHEY_SIMPLEX, 0.6, (0, 220, 255), 2, cv2.LINE_AA)
            if len(st.points) >= 2:
                for i in range(len(st.points) - 1):
                    cv2.line(vis, tuple(map(int, st.points[i])), tuple(map(int, st.points[i + 1])),
                             (0, 220, 255), 1, cv2.LINE_AA)
            if len(st.points) == 4:
                H = homography(plane_w, plane_h, st.points)
                centers, _boxes = project(keys, H)
                for kid, (cx, cy) in centers.items():
                    cv2.circle(vis, (int(cx), int(cy)), 2, (90, 240, 120), -1)
                # 键盘外框
                pts = np.float32([[0, 0], [plane_w, 0], [plane_w, plane_h], [0, plane_h]]
                                 ).reshape(-1, 1, 2)
                poly = cv2.perspectiveTransform(pts, H).reshape(-1, 2).astype(int)
                cv2.polylines(vis, [poly], True, (90, 240, 120), 2, cv2.LINE_AA)
                hint = "S = save    R = redo    ESC = cancel"
            else:
                hint = f"click {ORDER[len(st.points)]} corner  ({len(st.points)}/4)"
            cv2.putText(vis, hint, (20, h - 18), cv2.FONT_HERSHEY_SIMPLEX, 0.65,
                        (0, 0, 0), 3, cv2.LINE_AA)
            cv2.putText(vis, hint, (20, h - 18), cv2.FONT_HERSHEY_SIMPLEX, 0.65,
                        (240, 240, 240), 1, cv2.LINE_AA)
        cv2.imshow(win, vis)
        k = cv2.waitKey(10) & 0xFF
        if k == 27:
            break
        if k == ord(" ") and not st.frozen:
            st.frozen = True
            st.points = []
        elif k in (ord("r"), ord("R")):
            st.points = []
        elif k in (ord("s"), ord("S")) and st.frozen and len(st.points) == 4:
            H = homography(plane_w, plane_h, st.points)
            centers, boxes = project(keys, H)
            payload = {
                "v": 1,
                "created_at": datetime.now().astimezone().isoformat(timespec="seconds"),
                "layout": "qwerty-104",
                "plane_mm": [plane_w, plane_h],
                "pitch_mm": hp_layout.PITCH_MM,
                "corners_px": {"tl": st.points[0], "tr": st.points[1],
                               "br": st.points[2], "bl": st.points[3]},
                "homography_mm_to_px": [[float(x) for x in row] for row in H],
                "image_size_px": [int(w), int(h)],
                "camera": {"index": info.index, "width": info.width, "height": info.height,
                           "fourcc": info.fourcc},
                "key_centers_px": centers,
                "key_boxes_px": boxes,
                "note": "点在键帽区域外沿四角；换键盘/换机位必须重标",
            }
            out = Path(args.out)
            out.write_text(json.dumps(payload, ensure_ascii=False, indent=1), encoding="utf-8")
            # 存一张带叠加的参考图，方便回看标定质量
            ref = st.frame.copy()
            pts = np.float32([[0, 0], [plane_w, 0], [plane_w, plane_h], [0, plane_h]]
                             ).reshape(-1, 1, 2)
            poly = cv2.perspectiveTransform(pts, H).reshape(-1, 2).astype(int)
            cv2.polylines(ref, [poly], True, (0, 220, 255), 2, cv2.LINE_AA)
            for kid, (cx, cy) in centers.items():
                cv2.circle(ref, (int(cx), int(cy)), 2, (90, 240, 120), -1)
            imwrite_unicode(out.with_name(out.stem + "_preview.jpg"), ref)
            saved = True
            print(f"[cal] 已保存 -> {out}（含参考图 {out.stem}_preview.jpg）")
            break

    grab.stop()
    cv2.destroyAllWindows()
    return 0 if saved else 1


if __name__ == "__main__":
    raise SystemExit(main())
