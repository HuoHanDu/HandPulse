"""从 HandPulse 仓库里「只读」地重建 104 键布局，供数据集原型使用。

数据来源：
  app/src-tauri/keymap/qwerty-104.json -> keyId / label / scan / extended（权威顺序）
  app/src/mock/mock.ts                 -> 键盘平面几何（单位 u）

mock.ts 里大部分行是 `forEach` 循环生成的，不能靠正则抓 label，所以这里按同一套
生成规则重写一遍（rows 数组 + F 行 + 小键盘），并用 mock.ts 里字面量写死的 K(...)
逐个交叉校验坐标，确保没抄错。

1u = 19.05 mm。主键区 19u，含小键盘整体 24u × 6u = 457.2 × 114.3 mm。
输出：同目录 layout_104.json
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

sys.stdout.reconfigure(encoding="utf-8", errors="replace")

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
KEYMAP = REPO / "app" / "src-tauri" / "keymap" / "qwerty-104.json"
MOCK = REPO / "app" / "src" / "mock" / "mock.ts"
OUT = HERE / "layout_104.json"

PITCH_MM = 19.05

# --- 与 mock.ts 196-231 行逐行对应的几何定义（单位 u；h 缺省 1）---------------------
F_ROW = [(f"F{i + 1}", x, 0.0) for i, x in enumerate([2, 3, 4, 5, 6.5, 7.5, 8.5, 9.5, 11, 12, 13, 14])]


def _gen() -> list[tuple[str, float, float, float, float]]:
    ks: list[tuple[str, float, float, float, float]] = []

    def K(label, x, y, w=1.0, h=1.0):
        ks.append((label, float(x), float(y), float(w), float(h)))

    # 功能行
    K("Esc", 0, 0)
    for label, x, y in F_ROW:
        K(label, x, y)
    for label, x in (("PrtSc", 16.5), ("ScrLk", 17.5), ("Pause", 18.5)):
        K(label, x, 0)
    # 数字行
    for i, label in enumerate("`1234567890-="):
        K(label, i, 1)
    K("Backspace", 13, 1, 2)
    for label, x in (("Ins", 16.5), ("Home", 17.5), ("PgUp", 18.5)):
        K(label, x, 1)
    # QWERTY
    K("Tab", 0, 2, 1.5)
    for i, label in enumerate("QWERTYUIOP[]"):
        K(label, 1.5 + i, 2)
    K("\\", 13.5, 2, 1.5)
    for label, x in (("Del", 16.5), ("End", 17.5), ("PgDn", 18.5)):
        K(label, x, 2)
    # ASDF
    K("Caps", 0, 3, 1.75)
    for i, label in enumerate(["A", "S", "D", "F", "G", "H", "J", "K", "L", ";", "'"]):
        K(label, 1.75 + i, 3)
    K("Enter", 12.75, 3, 2.25)
    # ZXCV
    K("LShift", 0, 4, 2.25)
    for i, label in enumerate(list("ZXCVBNM") + [",", ".", "/"]):
        K(label, 2.25 + i, 4)
    K("RShift", 12.25, 4, 2.75)
    K("↑", 17.5, 4)
    # 底行
    for label, x, w in (("LCtrl", 0, 1.25), ("LWin", 1.25, 1.25), ("LAlt", 2.5, 1.25)):
        K(label, x, 5, w)
    K("Space", 3.75, 5, 6.25)
    for label, x, w in (("RAlt", 10, 1.25), ("RWin", 11.25, 1.25),
                        ("Menu", 12.5, 1.25), ("RCtrl", 13.75, 1.25)):
        K(label, x, 5, w)
    for label, x in (("←", 16.5), ("↓", 17.5), ("→", 18.5)):
        K(label, x, 5)
    # 小键盘
    for label, x in (("NumLock", 20), ("NDiv", 21), ("NMul", 22), ("NSub", 23)):
        K(label, x, 1)
    for label, x in (("N7", 20), ("N8", 21), ("N9", 22)):
        K(label, x, 2)
    K("NAdd", 23, 2, 1, 2)
    for label, x in (("N4", 20), ("N5", 21), ("N6", 22)):
        K(label, x, 3)
    for label, x in (("N1", 20), ("N2", 21), ("N3", 22)):
        K(label, x, 4)
    K("NEnter", 23, 4, 1, 2)
    K("N0", 20, 5, 2)
    K("NDot", 22, 5)
    return ks


_K_RE = re.compile(
    r"K\(\s*'((?:[^'\\]|\\.)*)'\s*,\s*(-?\d+(?:\.\d+)?)\s*,\s*(-?\d+(?:\.\d+)?)"
    r"\s*(?:,\s*(-?\d+(?:\.\d+)?)\s*(?:,\s*(-?\d+(?:\.\d+)?)\s*)?)?\)"
)


def _literals() -> dict[str, tuple[float, float, float, float]]:
    """mock.ts 里用字面量写死的键（用于交叉校验）。"""
    out: dict[str, tuple[float, float, float, float]] = {}
    for m in _K_RE.finditer(MOCK.read_text(encoding="utf-8")):
        label = m.group(1).replace("\\'", "'").replace("\\\\", "\\")
        out[label] = (float(m.group(2)), float(m.group(3)),
                      float(m.group(4) or 1.0), float(m.group(5) or 1.0))
    return out


def build() -> list[dict]:
    keymap = json.loads(KEYMAP.read_text(encoding="utf-8"))
    geom = _gen()
    if len(keymap) != 104 or len(geom) != 104:
        raise SystemExit(f"数量不对: keymap={len(keymap)} geom={len(geom)}")

    lit = _literals()
    bad = []
    for i, (label, x, y, w, h) in enumerate(geom):
        if label in lit and lit[label] != (x, y, w, h):
            bad.append((label, (x, y, w, h), lit[label]))
    if bad:
        raise SystemExit(f"与 mock.ts 字面量坐标不一致 {len(bad)} 处: {bad[:5]}")

    keys = []
    for i, (label, x, y, w, h) in enumerate(geom):
        km = keymap[i]
        keys.append({
            "key_id": km["id"],
            "label": km["label"],
            "scan": km["scan"],
            "extended": bool(km["extended"]),
            "x_mm": round(x * PITCH_MM, 3),
            "y_mm": round(y * PITCH_MM, 3),
            "w_mm": round(w * PITCH_MM, 3),
            "h_mm": round(h * PITCH_MM, 3),
            "cx_mm": round((x + w / 2.0) * PITCH_MM, 3),
            "cy_mm": round((y + h / 2.0) * PITCH_MM, 3),
        })
    labels_mock = [g[0] for g in geom]
    labels_km = [k["label"] for k in keymap]
    if labels_mock != labels_km:
        diff = [(i, a, b) for i, (a, b) in enumerate(zip(labels_mock, labels_km)) if a != b]
        print(f"[warn] mock 顺序与 keymap 顺序不一致 {len(diff)} 处: {diff[:6]}", file=sys.stderr)
    return keys


def load() -> list[dict]:
    if OUT.exists():
        return json.loads(OUT.read_text(encoding="utf-8"))
    keys = build()
    OUT.write_text(json.dumps(keys, ensure_ascii=False, indent=1), encoding="utf-8")
    return keys


def scan_index(keys: list[dict]) -> dict[tuple[int, bool], dict]:
    return {(k["scan"], k["extended"]): k for k in keys}


def plane_size_mm(keys: list[dict]) -> tuple[float, float]:
    return (round(max(k["x_mm"] + k["w_mm"] for k in keys), 3),
            round(max(k["y_mm"] + k["h_mm"] for k in keys), 3))


if __name__ == "__main__":
    keys = build()
    OUT.write_text(json.dumps(keys, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"keys={len(keys)} plane_mm={plane_size_mm(keys)} literals_checked={len(_literals())}")
    print("first:", keys[0])
    print("last :", keys[-1])
