"""全局低级键盘钩子（Windows WH_KEYBOARD_LL），语义对齐 HandPulse 的 Rust 采集层。

只取「物理键」信息：vk / scan / extended / injected，不取任何字符内容。
时间戳用 time.perf_counter_ns()（Windows 上是 QPC，与 Rust `Instant` 同一时基），
写成绝对微秒，便于和相机进程/未来的 Rust 进程直接对齐。

用法：
    hook = KeyboardHook(); hook.start()
    ...
    events = hook.drain()      # 原始记录，主线程/采集线程里消费
    hook.stop()
"""

from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import threading
import time
from collections import deque
from typing import Deque, Iterable

WH_KEYBOARD_LL = 13
WM_KEYDOWN, WM_KEYUP = 0x0100, 0x0101
WM_SYSKEYDOWN, WM_SYSKEYUP = 0x0104, 0x0105
WM_QUIT = 0x0012

LLKHF_EXTENDED = 0x01
LLKHF_INJECTED = 0x10

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)


class KBDLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [
        ("vkCode", wt.DWORD),
        ("scanCode", wt.DWORD),
        ("flags", wt.DWORD),
        ("time", wt.DWORD),
        ("dwExtraInfo", ctypes.c_size_t),
    ]


HOOKPROC = ctypes.WINFUNCTYPE(ctypes.c_ssize_t, ctypes.c_int, ctypes.c_size_t, ctypes.c_ssize_t)

user32.SetWindowsHookExW.argtypes = [ctypes.c_int, HOOKPROC, ctypes.c_void_p, wt.DWORD]
user32.SetWindowsHookExW.restype = ctypes.c_void_p
user32.CallNextHookEx.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_size_t, ctypes.c_ssize_t]
user32.CallNextHookEx.restype = ctypes.c_ssize_t
user32.UnhookWindowsHookEx.argtypes = [ctypes.c_void_p]
user32.UnhookWindowsHookEx.restype = wt.BOOL
user32.GetMessageW.argtypes = [ctypes.POINTER(wt.MSG), ctypes.c_void_p, wt.UINT, wt.UINT]
user32.GetMessageW.restype = wt.BOOL
user32.PostThreadMessageW.argtypes = [wt.DWORD, wt.UINT, ctypes.c_size_t, ctypes.c_ssize_t]
user32.PostThreadMessageW.restype = wt.BOOL
kernel32.GetCurrentThreadId.restype = wt.DWORD


class RawKey:
    __slots__ = ("t_us", "vk", "scan", "ext", "inj", "sys_key", "down")

    def __init__(self, t_us: int, vk: int, scan: int, ext: bool, inj: bool, sys_key: bool, down: bool):
        self.t_us = t_us
        self.vk = vk
        self.scan = scan
        self.ext = ext
        self.inj = inj
        self.sys_key = sys_key
        self.down = down

    def __repr__(self) -> str:
        return (f"RawKey(t={self.t_us} vk={self.vk} scan=0x{self.scan:02x} "
                f"ext={self.ext} inj={self.inj} down={self.down})")


class KeyboardHook:
    def __init__(self) -> None:
        self._records: Deque[RawKey] = deque()
        self._lock = threading.Lock()
        self._ready = threading.Event()
        self._thread: threading.Thread | None = None
        self._hook: int | None = None
        self._proc: HOOKPROC | None = None
        self._tid: int = 0
        self.error: str | None = None

    # ---- 回调：只做最少的记录，绝不阻塞 ----
    def _callback(self, code, wparam, lparam):
        if code >= 0:
            try:
                info = ctypes.cast(lparam, ctypes.POINTER(KBDLLHOOKSTRUCT)).contents
                msg = int(wparam)
                down = msg in (WM_KEYDOWN, WM_SYSKEYDOWN)
                rec = RawKey(
                    t_us=time.perf_counter_ns() // 1000,
                    vk=int(info.vkCode),
                    scan=int(info.scanCode),
                    ext=bool(info.flags & LLKHF_EXTENDED),
                    inj=bool(info.flags & LLKHF_INJECTED),
                    sys_key=msg in (WM_SYSKEYDOWN, WM_SYSKEYUP),
                    down=down,
                )
                with self._lock:
                    self._records.append(rec)
            except Exception as exc:  # 回调里绝不能抛
                self.error = repr(exc)
        return user32.CallNextHookEx(None, code, wparam, lparam)

    def _run(self) -> None:
        self._tid = int(kernel32.GetCurrentThreadId())
        self._proc = HOOKPROC(self._callback)
        self._hook = user32.SetWindowsHookExW(WH_KEYBOARD_LL, self._proc, None, 0)
        if not self._hook:
            self.error = f"SetWindowsHookExW 失败, err={ctypes.get_last_error()}"
            self._ready.set()
            return
        self._ready.set()
        msg = wt.MSG()
        while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
            pass
        user32.UnhookWindowsHookEx(self._hook)
        self._hook = None

    def start(self, timeout: float = 3.0) -> None:
        self._thread = threading.Thread(target=self._run, name="kbd-hook", daemon=True)
        self._thread.start()
        if not self._ready.wait(timeout):
            raise RuntimeError("键盘钩子启动超时")
        if self.error:
            raise RuntimeError(self.error)

    def drain(self) -> list[RawKey]:
        with self._lock:
            out = list(self._records)
            self._records.clear()
        return out

    def stop(self) -> None:
        if self._hook and self._tid:
            user32.PostThreadMessageW(self._tid, WM_QUIT, 0, 0)
        if self._thread:
            self._thread.join(timeout=2.0)


class Canonicalizer:
    """把原始 down/up 归一到「状态迁移」事件，和 HandPulse aggregator 的去重口径一致。

    - 按住不放产生的重复 down 不计为新按下，计为 repeat
    - 没有对应 down 的 up 记为 orphan
    - scan+ext -> keyId 用仓库里的 keymap
    """

    def __init__(self, scan_map: dict[tuple[int, bool], dict], keep_repeats: bool = False):
        self.scan_map = scan_map
        self.keep_repeats = keep_repeats
        self.pressed: dict[tuple[int, bool], int] = {}
        self.repeats = 0
        self.orphans = 0
        self.unmapped = 0

    def events(self, records: Iterable[RawKey]) -> list[dict]:
        out: list[dict] = []
        for r in records:
            key = (r.scan, r.ext)
            meta = self.scan_map.get(key)
            if meta is None:
                self.unmapped += 1
            if r.down:
                if key in self.pressed:
                    self.repeats += 1
                    if self.keep_repeats:
                        out.append(self._mk(r, "kr", meta, 0))
                    continue
                self.pressed[key] = r.t_us
                out.append(self._mk(r, "kd", meta, 0))
            else:
                start = self.pressed.pop(key, None)
                if start is None:
                    self.orphans += 1
                    out.append(self._mk(r, "ku", meta, -1))
                else:
                    out.append(self._mk(r, "ku", meta, (r.t_us - start) // 1))
        return out

    @staticmethod
    def _mk(r: RawKey, kind: str, meta: dict | None, hold_us: int) -> dict:
        ev = {
            "t": r.t_us,
            "k": kind,
            "keyId": meta["key_id"] if meta else None,
            "label": meta["label"] if meta else None,
            "scan": r.scan,
            "ext": r.ext,
            "vk": r.vk,
        }
        if r.inj:
            ev["inj"] = True
        if kind == "ku":
            if hold_us < 0:
                ev["orphan"] = True
            else:
                ev["hold"] = hold_us
        return ev


if __name__ == "__main__":
    # 自检：装钩子 3 秒，打印捕获到的事件（需要人工按键）
    import json

    hook = KeyboardHook()
    hook.start()
    print("钩子已安装，3 秒内随便按几个键...")
    t0 = time.perf_counter()
    while time.perf_counter() - t0 < 3.0:
        time.sleep(0.2)
    recs = hook.drain()
    hook.stop()
    print(f"捕获 {len(recs)} 条原始事件")
    for r in recs[:10]:
        print(" ", json.dumps({"t": r.t_us, "vk": r.vk, "scan": r.scan, "ext": r.ext,
                               "inj": r.inj, "down": r.down}))
