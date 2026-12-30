"""会话质量检查 + 相机/键盘同步延迟估计。

用法：
    python analyze.py <session_dir>
    python analyze.py <session_dir> --json

产出：<session_dir>/qc.json，并在终端打印一份摘要。
"""

from __future__ import annotations

import argparse
import json
import struct
import subprocess
import sys
from pathlib import Path

import numpy as np

sys.stdout.reconfigure(encoding="utf-8", errors="replace")

FRAME_HDR_LEN = 24
HAND_REC_LEN = 512
FINGERTIPS = (4, 8, 12, 16, 20)


def _pct(v, p):
    if len(v) == 0:
        return 0.0
    v = sorted(v)
    return round(float(v[min(len(v) - 1, int(round((len(v) - 1) * p)))]), 3)


def load_events(path: Path) -> list[dict]:
    out = []
    if not path.exists():
        return out
    with path.open(encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line:
                out.append(json.loads(line))
    return out


def load_pose(session: Path) -> tuple[list[dict], np.ndarray]:
    """返回 (index 列表, poses[N,2,21,3] 图像归一化坐标)。

    布局见 cam.py: FRAME_HDR "<IQQBBH" + 每手 HAND_REC "<fB3x" + 126*f32。
    """
    idx_rows: list[dict] = []
    ip = session / "pose_index.jsonl"
    if ip.exists():
        with ip.open(encoding="utf-8") as f:
            idx_rows = [json.loads(s) for s in f if s.strip()]
    pb = session / "pose.bin"
    img = np.zeros((len(idx_rows), 2, 21, 3), dtype=np.float32)
    if not pb.exists() or not idx_rows:
        return idx_rows, img
    raw = pb.read_bytes()
    off, i, n = 0, 0, len(raw)
    header = struct.Struct("<IQQBBH")
    while off + header.size <= n and i < len(idx_rows):
        _fi, _t, _td, nh, _a, _b = header.unpack_from(raw, off)
        off += header.size
        for h in range(int(nh)):
            if off + HAND_REC_LEN > n:
                break
            if h < 2:
                vals = np.frombuffer(raw[off + 8: off + 8 + 504], dtype="<f4")
                img[i, h] = vals[:63].reshape(21, 3)
            off += HAND_REC_LEN
        i += 1
    return idx_rows, img


def motion_energy(idx_rows: list[dict], poses: np.ndarray, w: int, h: int) -> tuple[np.ndarray, np.ndarray]:
    """每帧手部指尖运动能量（像素/秒）。只用连续两帧都检出的手。"""
    t = np.array([r["t"] for r in idx_rows], dtype=np.float64) / 1e6  # 秒
    n = len(idx_rows)
    energy = np.zeros(n, dtype=np.float64)
    if n < 2:
        return t, energy
    xy = poses[..., :2].copy()
    xy[..., 0] *= w
    xy[..., 1] *= h
    for i in range(1, n):
        dt = max(t[i] - t[i - 1], 1e-4)
        acc = 0.0
        cnt = 0
        for hand in range(2):
            a, b = xy[i - 1, hand], xy[i, hand]
            if np.allclose(a, 0) or np.allclose(b, 0):
                continue
            d = np.linalg.norm(b[list(FINGERTIPS)] - a[list(FINGERTIPS)], axis=1).mean()
            acc += d
            cnt += 1
        if cnt:
            energy[i] = acc / cnt / dt
    return t, energy


def _smooth(x: np.ndarray, sigma_bins: float) -> np.ndarray:
    if sigma_bins <= 0:
        return x
    r = int(max(1, round(3 * sigma_bins)))
    k = np.exp(-0.5 * (np.arange(-r, r + 1) / sigma_bins) ** 2)
    k /= k.sum()
    return np.convolve(x, k, mode="same")


def estimate_lag(t_frames: np.ndarray, energy: np.ndarray, key_times_s: np.ndarray,
                 start_s: float, end_s: float,
                 grid: float = 0.01, max_lag: float = 0.5, sigma_s: float = 0.02) -> dict:
    """把「按键下沿脉冲串」和「指尖运动能量」做互相关，估计相机链路滞后。"""
    if len(t_frames) < 10 or len(key_times_s) < 10 or end_s - start_s < 5:
        return {"ok": False, "reason": "样本不足"}
    g = np.arange(start_s, end_s, grid)
    e = np.interp(g, t_frames, energy)
    imp = np.zeros_like(g)
    idx = np.searchsorted(g, key_times_s)
    idx = idx[(idx >= 0) & (idx < len(g))]
    np.add.at(imp, idx, 1.0)

    e = _smooth(e, sigma_s / grid)
    imp = _smooth(imp, sigma_s / grid)
    if e.std() < 1e-9 or imp.std() < 1e-9:
        return {"ok": False, "reason": "信号无变化"}

    lags = np.arange(-max_lag, max_lag + 1e-9, grid)
    corr = np.empty_like(lags)
    pad = int(round(max_lag / grid)) + 1
    imp_p = np.concatenate([np.zeros(pad), imp, np.zeros(pad)])
    for i, lag in enumerate(lags):
        s = int(round(lag / grid))
        seg = imp_p[pad + s: pad + s + len(g)]
        corr[i] = float(np.corrcoef(e, seg)[0, 1]) if seg.std() > 1e-12 else 0.0
    best = int(np.nanargmax(corr))
    order = np.argsort(corr)[::-1][:3]
    return {
        "ok": True,
        "lag_ms": round(float(lags[best]) * 1000.0, 1),
        "corr": round(float(corr[best]), 4),
        "top3": [{"lag_ms": round(float(lags[i]) * 1000.0, 1), "corr": round(float(corr[i]), 4)}
                 for i in order],
        "grid_ms": grid * 1000,
        "note": "正值 = 相机侧比键盘事件晚；这是「拍摄+传输+缓冲+推理」的整体滞后估计",
    }


def ffprobe_video(path: Path) -> dict:
    from util import find_ffmpeg
    ff = find_ffmpeg()
    probe = str(Path(ff).with_name("ffprobe.exe"))
    if not Path(probe).exists():
        probe = "ffprobe"
    try:
        out = subprocess.run(
            [probe, "-v", "error", "-select_streams", "v:0", "-count_frames",
             "-show_entries", "stream=nb_read_frames,width,height,avg_frame_rate,duration",
             "-of", "json", str(path)],
            capture_output=True, text=True, timeout=120)
        if out.returncode != 0:
            return {"error": out.stderr.strip()[-200:]}
        st = json.loads(out.stdout)["streams"][0]
        return {
            "frames": int(st.get("nb_read_frames", 0) or 0),
            "width": int(st.get("width", 0)), "height": int(st.get("height", 0)),
            "avg_frame_rate": st.get("avg_frame_rate"),
            "duration_s": float(st.get("duration", 0) or 0),
        }
    except Exception as exc:
        return {"error": str(exc)}


def load_calibration(session: Path) -> dict | None:
    p = session / "calibration.json"
    if not p.exists():
        return None
    try:
        return json.loads(p.read_text(encoding="utf-8"))
    except Exception:
        return None


def compute_key_footprint(events: list[dict], cal: dict | None) -> dict | None:
    """统计按键落点在键盘平面/图像上的分布（有标定时给出图像坐标质心）。"""
    if not cal:
        return None
    centers = {int(k): v for k, v in (cal.get("key_centers_px") or {}).items()}
    if not centers:
        return None
    pts = []
    for ev in events:
        if ev["k"] != "kd":
            continue
        kid = ev.get("keyId")
        if kid is None or int(kid) not in centers:
            continue
        pts.append(centers[int(kid)])
    if not pts:
        return None
    a = np.array(pts, dtype=float)
    return {"n": len(a), "mean_px": [round(float(a[:, 0].mean()), 1), round(float(a[:, 1].mean()), 1)],
            "std_px": [round(float(a[:, 0].std()), 1), round(float(a[:, 1].std()), 1)]}


def report(session_path, write: bool = True, verbose: bool = True) -> dict:
    session = Path(session_path)
    manifest = json.loads((session / "session.json").read_text(encoding="utf-8"))
    events = load_events(session / "keys.jsonl")
    idx_rows, poses = load_pose(session)
    cal = load_calibration(session)

    kd = [e for e in events if e["k"] == "kd"]
    ku = [e for e in events if e["k"] == "ku"]
    unmatched = [e for e in ku if e.get("orphan")]
    holds = [e["hold"] / 1000.0 for e in ku if isinstance(e.get("hold"), int) and e["hold"] > 0]
    cam = manifest.get("camera", {})
    w, h = int(cam.get("width") or 1280), int(cam.get("height") or 720)

    frame_t = np.array([r["t"] for r in idx_rows], dtype=np.float64) / 1e6
    frame_dt_ms = np.diff(frame_t) * 1000.0 if len(frame_t) > 1 else np.array([])
    hand_frames = sum(1 for r in idx_rows if r.get("n", 0) > 0)

    start_s = float(manifest["recording"]["start_qpc_us"]) / 1e6
    end_s = float(manifest["recording"].get("stop_qpc_us") or 0) / 1e6 or (
        float(frame_t[-1]) if len(frame_t) else start_s + 1)

    qc: dict = {
        "session": manifest.get("session_id"),
        "duration_s": manifest.get("recording", {}).get("duration_s"),
        "camera": {
            "frames_recorded": cam.get("frames"),
            "video_frames_written": cam.get("video_frames_written"),
            "video_dropped": cam.get("video_dropped"),
            "measured_fps": cam.get("actual_fps") or cam.get("probe_fps"),
            "video_fps": cam.get("video_fps"),
            "frame_interval_ms": manifest.get("frame_interval_ms") or {
                "p50": _pct(frame_dt_ms, 0.50), "p95": _pct(frame_dt_ms, 0.95),
                "p99": _pct(frame_dt_ms, 0.99),
                "max": round(float(frame_dt_ms.max()), 2) if len(frame_dt_ms) else 0,
            },
        },
        "pose": {
            "frames": len(idx_rows),
            "hand_frames": hand_frames,
            "hand_rate": round(hand_frames / len(idx_rows), 3) if idx_rows else 0,
            "covered_ratio": manifest.get("pose", {}).get("covered_ratio"),
            "interval_ms_p50": _pct(frame_dt_ms, 0.50),
            "interval_ms_p95": _pct(frame_dt_ms, 0.95),
            "infer_ms_p50": manifest.get("pose", {}).get("infer_ms_p50"),
            "infer_ms_p95": manifest.get("pose", {}).get("infer_ms_p95"),
        },
        "keys": {
            "kd": len(kd), "ku": len(ku),
            "per_min": round(len(kd) / max((end_s - start_s) / 60.0, 1e-6), 1),
            "unique_keys": len({e.get("keyId") for e in kd if e.get("keyId") is not None}),
            "hold_ms_p50": _pct(holds, 0.50), "hold_ms_p95": _pct(holds, 0.95),
            "orphan_ups": len(unmatched),
            "repeats": manifest.get("keyboard", {}).get("repeats", 0),
            "unmapped": manifest.get("keyboard", {}).get("unmapped", 0),
        },
        "video": ffprobe_video(session / "video.mp4") if (session / "video.mp4").exists() else None,
    }

    # 事件与帧的时间覆盖
    if len(frame_t) and kd:
        kt = np.array([e["t"] / 1e6 for e in kd])
        nearest = np.abs(kt[:, None] - frame_t[None, :]).min(axis=1) * 1000 if len(frame_t) < 3000 else None
        qc["events_vs_frames"] = {
            "kd_outside_frame_span": int(((kt < frame_t[0]) | (kt > frame_t[-1])).sum()),
            "kd_nearest_frame_ms_p95": _pct(list(nearest), 0.95) if nearest is not None else None,
        }

    # 同步估计
    if len(frame_t) > 10 and kd:
        t_energy, energy = motion_energy(idx_rows, poses, w, h)
        sync = estimate_lag(t_energy, energy, np.array([e["t"] / 1e6 for e in kd]),
                            start_s=max(start_s, frame_t[0]) if len(frame_t) else start_s,
                            end_s=min(end_s, frame_t[-1]) if len(frame_t) else end_s)
        qc["sync"] = sync
    else:
        qc["sync"] = {"ok": False, "reason": "缺少帧或按键"}

    fp = compute_key_footprint(events, cal)
    if fp:
        qc["key_footprint"] = fp

    # 结论
    flags = []
    p50 = (qc["camera"]["frame_interval_ms"] or {}).get("p50") or 0
    mean_fps = qc["camera"].get("measured_fps") or 0
    if p50 and mean_fps:
        jitter_fps = 1000.0 / p50
        qc["camera"]["fps_from_median_interval"] = round(jitter_fps, 2)
        if abs(mean_fps - jitter_fps) / jitter_fps > 0.3:
            flags.append(f"相机帧率不稳（均值 {mean_fps:.1f}fps，间隔中位数折算 {jitter_fps:.1f}fps）："
                         f"换稳定的相机/降低分辨率，时间对齐靠逐帧时间戳")
    if not idx_rows:
        flags.append("没有 pose 帧")
    elif qc["pose"]["hand_rate"] == 0:
        flags.append("全程未检出手：检查构图/光照/镜头角度")
    elif qc["pose"]["hand_rate"] < 0.5:
        flags.append("检手率偏低（<50%）：手部经常出画或被遮挡")
    cov = qc["pose"].get("covered_ratio")
    if cov is not None and cov < 0.8:
        flags.append(f"姿态只覆盖 {cov:.0%} 的帧（推理跟不上采集）：可用视频离线重跑姿态")
    if cam.get("video_dropped"):
        flags.append(f"视频写盘丢帧 {cam['video_dropped']} 帧")
    v = qc.get("video") or {}
    vf = session / "video_frames.jsonl"
    if vf.exists() and v:
        rows = load_events(vf)
        v["timestamped_frames"] = len(rows)
        if len(rows) > 1:
            span = (rows[-1]["t"] - rows[0]["t"]) / 1e6
            v["timestamp_span_s"] = round(span, 2)
            v["effective_fps"] = round((len(rows) - 1) / max(span, 1e-6), 2)
    if qc.get("duration_s") and v.get("duration_s"):
        drift = abs(v["duration_s"] - float(qc["duration_s"])) / float(qc["duration_s"])
        qc["video_duration_drift_pct"] = round(drift * 100, 1)
        if drift > 0.08 and not v.get("timestamped_frames"):
            flags.append(f"视频时长与实际录制差 {drift:.0%}（名义帧率偏差，且缺逐帧时间戳）")
    if qc["keys"]["orphan_ups"] > max(5, len(kd) * 0.02):
        flags.append("孤立抬键偏多：录制开始前可能已有按键按下")
    s = qc["sync"]
    if s.get("ok"):
        if s.get("corr", 0) < 0.15:
            flags.append(f"同步相关性弱（corr={s['corr']}）：这一段没有真实连续打字，lag 不可信")
        elif abs(s.get("lag_ms") or 0) > 200:
            flags.append(f"同步滞后较大（{s.get('lag_ms')}ms），建议检查相机缓冲/分辨率")
    qc["flags"] = flags

    if write:
        (session / "qc.json").write_text(json.dumps(qc, ensure_ascii=False, indent=1), encoding="utf-8")

    if verbose:
        print("\n=== QC ===")
        print(f"session      {qc['session']}  {qc['duration_s']}s")
        c = qc["camera"]
        print(f"camera       {c['measured_fps']}fps  frames={c['frames_recorded']} "
              f"video={c['video_frames_written']} dropped={c['video_dropped']} "
              f"interval p50={c['frame_interval_ms']['p50']}ms p99={c['frame_interval_ms']['p99']}ms")
        p = qc["pose"]
        print(f"pose         frames={p['frames']} hand_rate={p['hand_rate']} "
              f"infer p50={p['infer_ms_p50']}ms p95={p['infer_ms_p95']}ms")
        k = qc["keys"]
        print(f"keys         kd={k['kd']} ({k['per_min']}/min) ku={k['ku']} "
              f"unique={k['unique_keys']} hold p50={k['hold_ms_p50']}ms orphan={k['orphan_ups']}")
        s = qc["sync"]
        print(f"sync         {s.get('lag_ms')}ms  corr={s.get('corr')}" if s.get("ok")
              else f"sync         n/a ({s.get('reason')})")
        v = qc.get("video")
        if v and "frames" in v:
            print(f"video        {v['frames']} frames {v['width']}x{v['height']} "
                  f"{v['avg_frame_rate']} {v['duration_s']}s "
                  f"effective={v.get('effective_fps')}fps")
        elif v:
            print(f"video        probe failed: {v.get('error')}")
        if qc["flags"]:
            print("flags        " + "; ".join(qc["flags"]))
        print(f"-> {session / 'qc.json'}")
    return qc


def main() -> int:
    ap = argparse.ArgumentParser(description="数据集会话 QC + 同步估计")
    ap.add_argument("session")
    ap.add_argument("--json", action="store_true", help="输出完整 JSON")
    args = ap.parse_args()
    qc = report(args.session, write=True, verbose=not args.json)
    if args.json:
        print(json.dumps(qc, ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
