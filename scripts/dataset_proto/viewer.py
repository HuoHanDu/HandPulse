"""数据集会话可视化查看器（本地 HTTP + 浏览器）。

用法：
    python viewer.py                       # 默认扫描 %USERPROFILE%\\HandPulseDatasets
    python viewer.py --root D:\\some\\dir --port 8765 --open

页面能力：
    - 视频播放 + 手部关键点叠层（按 pose 数据逐帧对齐）
    - 键盘按键时间线（按下区间的钢琴卷帘），点击/拖拽跳转
    - 当前帧的按下键、检手状态、QC 结论、同步滞后
    - 键盘几何小地图（有标定时显示 104 键位置，按下高亮）

所有时间以 QPC 微秒为准；视频 PTS 由 video_frames.jsonl 的逐帧时间戳映射。
"""

from __future__ import annotations

import argparse
import json
import mimetypes
import os
import re
import sys
import threading
import webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import unquote, urlparse

sys.stdout.reconfigure(encoding="utf-8", errors="replace")
sys.path.insert(0, str(Path(__file__).resolve().parent))

import hp_layout  # noqa: E402
from util import default_root  # noqa: E402

ROOT = default_root()
_CACHE: dict[str, dict] = {}
_LOCK = threading.Lock()
MAX_POSE_HZ = 20.0


# ---------------------------------------------------------------- payload
def _read_jsonl(path: Path) -> list[dict]:
    if not path.exists():
        return []
    out = []
    with path.open(encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line:
                out.append(json.loads(line))
    return out


def _read_pose(session: Path, max_hz: float) -> tuple[list[dict], list]:
    """返回 (pose_index 子采样, poses[i][hand] = 63 floats)。"""
    idx = _read_jsonl(session / "pose_index.jsonl")
    pb = session / "pose.bin"
    if not idx or not pb.exists():
        return [], []
    raw = pb.read_bytes()
    header_len, rec_len = 24, 512
    import struct
    hdr = struct.Struct("<IQQBBH")
    poses: list[list[list[float]]] = []
    off = 0
    n = len(raw)
    for row in idx:
        if off + header_len > n:
            break
        _fi, _t, _td, nh, _a, _b = hdr.unpack_from(raw, off)
        off += header_len
        hands = []
        for h in range(int(nh)):
            if off + rec_len > n:
                break
            if h < 2:
                import numpy as np
                vals = np.frombuffer(raw[off + 8: off + 8 + 504], dtype="<f4")
                hands.append([round(float(v), 4) for v in vals[:63]])
            off += rec_len
        poses.append(hands)
    # 子采样
    if len(idx) > 2:
        span = (idx[-1]["t"] - idx[0]["t"]) / 1e6
        want = max(2, int(span * max_hz))
        if len(idx) > want:
            step = len(idx) / want
            keep = sorted({min(len(idx) - 1, int(i * step)) for i in range(want)})
            idx = [idx[i] for i in keep]
            poses = [poses[i] for i in keep]
    return idx, poses


def build_payload(session: Path) -> dict:
    manifest = json.loads((session / "session.json").read_text(encoding="utf-8"))
    qc_path = session / "qc.json"
    qc = json.loads(qc_path.read_text(encoding="utf-8")) if qc_path.exists() else {}
    cal_path = session / "calibration.json"
    cal = json.loads(cal_path.read_text(encoding="utf-8")) if cal_path.exists() else None

    keys = _read_jsonl(session / "keys.jsonl")
    keys.sort(key=lambda e: e["t"])
    vframes = [r["t"] for r in _read_jsonl(session / "video_frames.jsonl")]

    # 按下区间（键位钢琴卷帘用）
    down_at: dict[int, list[int]] = {}
    holds: list[list[int]] = []
    for e in keys:
        kid = e.get("keyId")
        if kid is None:
            continue
        if e["k"] == "kd":
            down_at.setdefault(kid, []).append(e["t"])
        elif e["k"] == "ku":
            lst = down_at.get(kid)
            if lst:
                t0 = lst.pop(0)
                holds.append([int(kid), int(t0), int(e["t"])])
    for kid, lst in down_at.items():  # 未闭合的按下延伸到末尾
        for t0 in lst:
            holds.append([int(kid), int(t0), None])

    idx, poses = _read_pose(session, MAX_POSE_HZ)
    layout = [{"id": k["key_id"], "label": k["label"], "x": k["x_mm"], "y": k["y_mm"],
               "w": k["w_mm"], "h": k["h_mm"]} for k in hp_layout.load()]
    labels = {int(k["key_id"]): k["label"] for k in hp_layout.load()}

    rec = manifest.get("recording", {})
    starts = [int(rec.get("start_qpc_us") or 0)]
    ends = [int(rec.get("stop_qpc_us") or 0)]
    if vframes:
        starts.append(vframes[0])
        ends.append(vframes[-1])
    # 用视频/录制窗口的并集，避免播放头跑到负时间
    t0 = min(starts) if min(starts) else (vframes[0] if vframes else 0)
    t1 = max(ends) if max(ends) else t0 + 1
    if keys:
        t0 = min(t0, keys[0]["t"])
        t1 = max(t1, keys[-1]["t"])

    return {
        "session": manifest,
        "qc": qc,
        "calibration": cal,
        "labels": labels,
        "layout": layout,
        "span": [t0, t1],
        "video": {
            "fps": (manifest.get("camera") or {}).get("video_fps") or 30.0,
            "frames": vframes,
            "w": (manifest.get("camera") or {}).get("width"),
            "h": (manifest.get("camera") or {}).get("height"),
        },
        "events": [
            {"t": e["t"], "k": e["k"], "keyId": e.get("keyId"),
             "label": e.get("label"), "hold": e.get("hold"), "inj": bool(e.get("inj"))}
            for e in keys
        ],
        "holds": holds,
        "pose": {"t": [r["t"] for r in idx], "fi": [r["fi"] for r in idx],
                 "n": [r.get("n", 0) for r in idx], "hands": poses},
    }


def session_dirs(root: Path) -> list[Path]:
    out = []
    for d in sorted(root.iterdir() if root.exists() else []):
        if d.is_dir() and (d / "session.json").exists():
            out.append(d)
    return out


# ---------------------------------------------------------------- http
class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # 静默
        pass

    def _json(self, obj, code: int = 200):
        body = json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _send_file(self, path: Path, mime: str | None = None):
        if not path.exists():
            self.send_error(404)
            return
        size = path.stat().st_size
        mime = mime or mimetypes.guess_type(str(path))[0] or "application/octet-stream"
        rng = self.headers.get("Range")
        start, end = 0, size - 1
        if rng:
            m = re.match(r"bytes=(\d*)-(\d*)", rng)
            if m:
                if m.group(1):
                    start = int(m.group(1))
                if m.group(2):
                    end = min(int(m.group(2)), size - 1)
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        else:
            self.send_response(200)
        length = max(0, end - start + 1)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(length))
        self.send_header("Accept-Ranges", "bytes")
        self.end_headers()
        with path.open("rb") as f:
            f.seek(start)
            left = length
            while left > 0:
                chunk = f.read(min(1 << 20, left))
                if not chunk:
                    break
                self.wfile.write(chunk)
                left -= len(chunk)

    def do_GET(self):
        url = urlparse(self.path)
        path = unquote(url.path)
        try:
            if path in ("/", "/index.html"):
                body = HTML.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            if path == "/api/sessions":
                sessions = []
                for d in session_dirs(ROOT):
                    try:
                        m = json.loads((d / "session.json").read_text(encoding="utf-8"))
                    except Exception:
                        continue
                    cam = m.get("camera") or {}
                    sessions.append({
                        "id": d.name,
                        "participant": m.get("participant"), "tag": m.get("tag"),
                        "created_at": m.get("created_at"),
                        "duration_s": (m.get("recording") or {}).get("duration_s"),
                        "kd": (m.get("counts") or {}).get("kd"),
                        "camera": f'{cam.get("width")}x{cam.get("height")}',
                        "fps": cam.get("actual_fps"),
                        "has_calibration": bool((d / "calibration.json").exists()),
                    })
                self._json({"root": str(ROOT), "sessions": sessions})
                return
            m = re.match(r"^/api/session/(.+)$", path)
            if m:
                name = m.group(1)
                d = ROOT / name
                if not (d / "session.json").exists():
                    self._json({"error": "session not found"}, 404)
                    return
                with _LOCK:
                    if name not in _CACHE:
                        _CACHE[name] = build_payload(d)
                    payload = _CACHE[name]
                self._json(payload)
                return
            m = re.match(r"^/media/(.+)$", path)
            if m:
                name = m.group(1)
                d = ROOT / name
                self._send_file(d / "video.mp4", "video/mp4")
                return
            self.send_error(404)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except Exception as exc:
            self._json({"error": str(exc)}, 500)


def main() -> int:
    global ROOT
    ap = argparse.ArgumentParser(description="数据集会话可视化查看器")
    ap.add_argument("--root", default=str(default_root()))
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--open", action="store_true", help="启动后用默认浏览器打开")
    args = ap.parse_args()
    ROOT = Path(args.root).resolve()
    if not ROOT.exists():
        print(f"[viewer] 根目录不存在: {ROOT}")
        return 1
    n = len(session_dirs(ROOT))
    print(f"[viewer] root = {ROOT}  会话数 = {n}")
    httpd = ThreadingHTTPServer((args.host, args.port), Handler)
    url = f"http://{args.host}:{args.port}/"
    print(f"[viewer] {url}")
    if args.open:
        threading.Timer(0.6, lambda: webbrowser.open(url)).start()
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        print("\n[viewer] 退出")
    finally:
        httpd.server_close()
    return 0


HTML = r"""<!DOCTYPE html>
<html lang="zh-CN"><head><meta charset="utf-8"/>
<title>HandPulse 数据集查看器</title>
<style>
:root{--bg:#0b0c0f;--panel:#13151a;--line:#22262e;--ink:#e7e9ee;--dim:#8a909c;
 --acc:#46a6c4;--acc2:#8fd06b;--warn:#ffc94a;--bad:#e05c5c;}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--ink);font:14px/1.5 "Inter","Segoe UI",system-ui,sans-serif}
button{font:inherit;color:var(--ink);background:#1b1e25;border:1px solid var(--line);border-radius:6px;padding:5px 10px;cursor:pointer}
button:hover{background:#242833}
button.on{background:var(--acc);color:#04161c;border-color:transparent;font-weight:600}
.app{display:grid;grid-template-columns:250px minmax(0,1fr) 300px;grid-template-rows:auto 1fr;height:100vh}
header{grid-column:1/-1;display:flex;align-items:center;gap:14px;padding:10px 16px;border-bottom:1px solid var(--line);background:var(--panel)}
header h1{font-size:15px;margin:0;font-weight:600;letter-spacing:.02em}
header .meta{color:var(--dim);font-size:12px}
aside.sessions{border-right:1px solid var(--line);overflow:auto;background:var(--panel)}
.session{padding:9px 12px;border-bottom:1px solid #1a1d23;cursor:pointer}
.session:hover{background:#1a1e26}
.session.sel{background:#1d2630;box-shadow:inset 3px 0 0 var(--acc)}
.session b{display:block;font-size:12px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.session span{font-size:11px;color:var(--dim)}
main{display:flex;flex-direction:column;min-width:0;overflow:hidden}
.stage{position:relative;flex:1;background:#000;display:flex;align-items:center;justify-content:center;overflow:hidden}
video{max-width:100%;max-height:100%;display:block}
#overlay{position:absolute;pointer-events:none}
.transport{display:flex;align-items:center;gap:8px;padding:8px 12px;border-top:1px solid var(--line);background:var(--panel);flex-wrap:wrap}
.transport .t{font-variant-numeric:tabular-nums;color:var(--dim);font-size:12px;min-width:132px}
.timeline{padding:6px 12px 12px;background:var(--panel);border-top:1px solid var(--line)}
#tl{width:100%;height:150px;display:block;cursor:crosshair}
.kbdstrip{flex:none;background:var(--panel);border-top:1px solid var(--line);padding:6px 12px 8px}
#kbdmap{width:100%;height:150px;display:block;background:#0f1115;border:1px solid var(--line);border-radius:8px}
.kbdstrip .cap{font-size:11px;color:var(--dim);margin-bottom:4px}
aside.right{border-left:1px solid var(--line);overflow:auto;background:var(--panel);padding:12px}
h2{font-size:11px;text-transform:uppercase;letter-spacing:.08em;color:var(--dim);margin:16px 0 8px;font-weight:600}
h2:first-child{margin-top:0}
.grid{display:grid;grid-template-columns:1fr 1fr;gap:6px}
.card{background:#171a21;border:1px solid var(--line);border-radius:8px;padding:8px 10px}
.card .k{font-size:10px;color:var(--dim);text-transform:uppercase;letter-spacing:.06em}
.card .v{font-size:16px;font-variant-numeric:tabular-nums}
.chips{display:flex;flex-wrap:wrap;gap:4px;min-height:24px}
.chip{background:#20263a;border:1px solid #2c3550;color:#bcd2ff;border-radius:5px;padding:1px 7px;font-size:12px;font-family:"JetBrains Mono",monospace}
.chip.inj{border-color:#5a4a20;color:#e8c877}
.chip.on{background:var(--acc2);color:#0d130b;border-color:transparent;font-weight:600}
.flag{font-size:12px;color:var(--warn);padding:3px 0;border-bottom:1px dashed #2a2a20}
.flag.bad{color:var(--bad)}
.empty{color:var(--dim);font-size:12px;padding:10px 0}
.legend{display:flex;gap:10px;font-size:11px;color:var(--dim);flex-wrap:wrap}
.legend i{display:inline-block;width:9px;height:9px;border-radius:2px;margin-right:4px;vertical-align:middle}
</style></head><body>
<div class="app">
<header>
  <h1>HandPulse 数据集查看器</h1>
  <span class="meta" id="hdrMeta">—</span>
  <span style="flex:1"></span>
  <span class="meta" id="hdrRoot"></span>
</header>
<aside class="sessions" id="sessions"></aside>
<main>
  <div class="stage">
    <video id="vid" preload="auto" muted playsinline></video>
    <canvas id="overlay"></canvas>
  </div>
  <div class="transport">
    <button id="play">▶ 播放</button>
    <button id="prevKey">⏮ 上一个按键</button>
    <button id="nextKey">⏭ 下一个按键</button>
    <button id="stepB">◀ 帧</button>
    <button id="stepF">帧 ▶</button>
    <span class="t" id="tTime">—</span>
    <span class="legend"><span><i style="background:#8fd06b"></i>左手</span>
      <span><i style="background:#46a6c4"></i>右手</span>
      <span><i style="background:#ffc94a"></i>标定按键中心</span></span>
  </div>
  <div class="timeline"><canvas id="tl"></canvas></div>
  <div class="kbdstrip">
    <div class="cap" id="kbdcap">键盘状态</div>
    <canvas id="kbdmap"></canvas>
  </div>
</main>
<aside class="right" id="right"></aside>
</div>
<script>
const $ = s => document.querySelector(s);
let S = null;            // payload
let sessId = null;
let tlCanvas = $('#tl'), tlCtx = tlCanvas.getContext('2d');
let ov = $('#overlay'), ovCtx = ov.getContext('2d');
let seeking = false;

function fmtS(us){ const s = us/1e6; return s.toFixed(2)+'s'; }
function fmtClock(us){ const s = us/1e6; const m = Math.floor(s/60); return (m? m+':' : '') + String(Math.floor(s%60)).padStart(m?2:1,'0') + '.' + String(Math.floor((s%1)*100)).padStart(2,'0'); }

async function loadSessions(){
  const r = await fetch('/api/sessions'); const j = await r.json();
  $('#hdrRoot').textContent = j.root;
  const box = $('#sessions'); box.innerHTML='';
  j.sessions.forEach(s=>{
    const el = document.createElement('div');
    el.className='session'; el.dataset.id=s.id;
    el.innerHTML = `<b>${s.id}</b><span>${s.kd??'?'} 键 · ${s.duration_s??'?'}s · ${s.fps??'?'}fps · ${s.camera}</span>`;
    el.onclick = ()=>selectSession(s.id);
    box.appendChild(el);
  });
  if(j.sessions.length) selectSession(j.sessions[j.sessions.length-1].id);
}

async function selectSession(id){
  sessId = id;
  document.querySelectorAll('.session').forEach(e=>e.classList.toggle('sel', e.dataset.id===id));
  const r = await fetch('/api/session/'+encodeURIComponent(id));
  S = await r.json();
  if(S.error){ console.warn(S.error); return; }
  const m = S.session, qc = S.qc||{};
  $('#hdrMeta').textContent = `${m.participant||''} · ${m.tag||''} · ${(m.recording||{}).duration_s??'?'}s · ${m.created_at||''}`;
  $('#vid').src = '/media/'+encodeURIComponent(id);
  renderRight();
  drawTimeline();
  resizeOverlay();
}

/* ---------------- 时间映射 ---------------- */
function frames(){ return (S && S.video && S.video.frames) || []; }
function span(){ return S ? S.span : [0,1]; }
function qpcFromVideoTime(t){ // video 秒 -> QPC 微秒
  const f = frames(); if(!f.length) return span()[0];
  const fps = S.video.fps || 30;
  let i = Math.round(t * fps); i = Math.max(0, Math.min(f.length-1, i));
  return f[i];
}
function videoTimeFromQpc(q){
  const f = frames(); if(!f.length) return 0;
  const fps = S.video.fps || 30;
  let lo=0, hi=f.length-1, idx=0;
  while(lo<=hi){ const mid=(lo+hi)>>1; if(f[mid]<=q){ idx=mid; lo=mid+1; } else hi=mid-1; }
  return idx / fps;
}
function curQpc(){ return qpcFromVideoTime($('#vid').currentTime||0); }
function poseAt(q){
  const P = S && S.pose; if(!P || !P.t.length) return null;
  const t = P.t; let lo=0, hi=t.length-1, idx=0;
  while(lo<=hi){ const mid=(lo+hi)>>1; if(t[mid]<=q){ idx=mid; lo=mid+1; } else hi=mid-1; }
  return idx;
}
function downKeysAt(q){
  const out=[];
  for(const [kid,t0,t1] of (S.holds||[])){
    if(q>=t0 && (t1==null || q<=t1)) out.push(kid);
  }
  return out;
}

/* ---------------- 渲染 ---------------- */
function resizeOverlay(){
  const v = $('#vid');
  const stage = v.parentElement.getBoundingClientRect();
  const vw = v.videoWidth||S?.video?.w||1280, vh = v.videoHeight||S?.video?.h||720;
  const s = Math.min(stage.width/vw, stage.height/vh);
  const w = vw*s, h = vh*s;
  ov.width = vw; ov.height = vh;
  ov.style.width = w+'px'; ov.style.height = h+'px';
  ov.style.left = (stage.width-w)/2+'px'; ov.style.top = (stage.height-h)/2+'px';
}

function drawOverlay(){
  if(!S) return;
  const v = $('#vid');
  const vw = ov.width, vh = ov.height;
  ovCtx.clearRect(0,0,vw,vh);
  const q = curQpc();
  // 标定：键盘外框 + 键心
  const cal = S.calibration;
  if(cal && cal.corners_px){
    const c = cal.corners_px;
    const pts = [c.tl,c.tr,c.br,c.bl].map(p=>p.map((x,i)=> x*(i? vh/(S.video.h||720) : vw/(S.video.w||1280))));
    ovCtx.strokeStyle='rgba(255,201,74,.55)'; ovCtx.lineWidth=2;
    ovCtx.beginPath(); pts.forEach((p,i)=> i? ovCtx.lineTo(p[0],p[1]) : ovCtx.moveTo(p[0],p[1]));
    ovCtx.closePath(); ovCtx.stroke();
    const down = new Set(downKeysAt(q));
    for(const kid in cal.key_centers_px){
      const p = cal.key_centers_px[kid];
      const x = p[0]*vw/(S.video.w||1280), y = p[1]*vh/(S.video.h||720);
      ovCtx.fillStyle = down.has(+kid) ? 'rgba(143,208,107,.95)' : 'rgba(255,201,74,.35)';
      ovCtx.beginPath(); ovCtx.arc(x,y, down.has(+kid)?5:2, 0, 7); ovCtx.fill();
    }
  }
  // 手部关键点
  const pi = poseAt(q);
  const P = S.pose;
  if(pi!=null && P && P.hands[pi]){
    const CONN = [[0,1],[1,2],[2,3],[3,4],[0,5],[5,6],[6,7],[7,8],[5,9],[9,10],[10,11],[11,12],
                  [9,13],[13,14],[14,15],[15,16],[13,17],[17,18],[18,19],[19,20],[0,17]];
    P.hands[pi].forEach((h,hi)=>{
      const col = hi===0 ? '#8fd06b' : '#46a6c4';
      const pts = [];
      for(let i=0;i<21;i++){ pts.push([h[i*3]*vw, h[i*3+1]*vh]); }
      ovCtx.strokeStyle = col; ovCtx.lineWidth = 2; ovCtx.globalAlpha=.9;
      CONN.forEach(([a,b])=>{ ovCtx.beginPath(); ovCtx.moveTo(pts[a][0],pts[a][1]); ovCtx.lineTo(pts[b][0],pts[b][1]); ovCtx.stroke(); });
      ovCtx.fillStyle = col;
      pts.forEach(p=>{ ovCtx.beginPath(); ovCtx.arc(p[0],p[1],2.2,0,7); ovCtx.fill(); });
      ovCtx.globalAlpha=1;
    });
  }
}

function drawTimeline(){
  if(!S) return;
  const dpr = window.devicePixelRatio||1;
  const w = tlCanvas.clientWidth, h = tlCanvas.clientHeight;
  tlCanvas.width = w*dpr; tlCanvas.height = h*dpr;
  tlCtx.setTransform(dpr,0,0,dpr,0,0);
  tlCtx.clearRect(0,0,w,h);
  const [t0,t1] = span(); const dur = Math.max(1, t1-t0);
  const padL=44, padR=8, padT=8, padB=26;
  const plotW = w-padL-padR, plotH = h-padT-padB;
  const xOf = t => padL + (t-t0)/dur*plotW;

  // 键位行
  const holds = S.holds||[];
  const rows = [...new Set(holds.map(h=>h[0]))].sort((a,b)=>a-b);
  const labels = S.labels||{};
  const rowH = Math.min(13, Math.max(4, plotH/Math.max(rows.length,1)));
  const rowY = {}; rows.forEach((k,i)=> rowY[k]=padT+i*rowH);
  tlCtx.font='10px "JetBrains Mono",monospace'; tlCtx.textBaseline='middle';

  // 网格
  tlCtx.strokeStyle='#1c2029'; tlCtx.lineWidth=1;
  const ticks = Math.max(2, Math.floor(dur/1e6/2));
  for(let i=0;i<=ticks;i++){
    const x = padL + plotW*i/ticks;
    tlCtx.beginPath(); tlCtx.moveTo(x,padT); tlCtx.lineTo(x,padT+plotH); tlCtx.stroke();
    tlCtx.fillStyle='#5d6470'; tlCtx.textAlign='center';
    tlCtx.fillText(((dur/1e6)*i/ticks).toFixed(0)+'s', x, padT+plotH+12);
  }
  // 按下条
  holds.forEach(([kid,a,b])=>{
    const y = rowY[kid]+1, hh = Math.max(2,rowH-2);
    const x1 = xOf(a), x2 = xOf(b==null? t1 : b);
    tlCtx.fillStyle = '#46a6c4';
    tlCtx.fillRect(x1, y, Math.max(2, x2-x1), hh);
  });
  // 行标签（只标有按键的）
  tlCtx.textAlign='right'; tlCtx.fillStyle='#8a909c';
  rows.forEach(k=>{ tlCtx.fillText(labels[k]||('#'+k), padL-6, rowY[k]+rowH/2); });

  // 姿态覆盖条
  const P = S.pose;
  if(P && P.t.length){
    const y0 = h-padB+2;
    const has = P.n.map(n=>n>0);
    tlCtx.fillStyle='#20252e'; tlCtx.fillRect(padL,y0,plotW,8);
    let runStart=null;
    for(let i=0;i<P.t.length;i++){
      if(has[i] && runStart==null) runStart=P.t[i];
      if((!has[i] || i===P.t.length-1) && runStart!=null){
        const end = has[i]? P.t[i] : P.t[i-1];
        tlCtx.fillStyle='#8fd06b';
        tlCtx.fillRect(xOf(runStart), y0, Math.max(1,xOf(end)-xOf(runStart)), 8);
        runStart=null;
      }
    }
    tlCtx.fillStyle='#5d6470'; tlCtx.textAlign='left'; tlCtx.font='10px sans-serif';
    tlCtx.fillText('绿条 = 该时段检出手', padL, y0+18);
  }

  // 播放头
  const q = curQpc();
  const x = xOf(q);
  tlCtx.strokeStyle='#ffc94a'; tlCtx.lineWidth=1.5;
  tlCtx.beginPath(); tlCtx.moveTo(x,padT); tlCtx.lineTo(x,h-padB); tlCtx.stroke();
}

function renderRight(){
  const m = S.session, qc = S.qc||{};
  const cam = m.camera||{}, pose = m.pose||{}, keys = m.counts||{};
  const q = curQpc();
  const down = downKeysAt(q).map(k=> (S.labels||{})[k] || ('#'+k));
  const pi = poseAt(q); const handsNow = (pi!=null && S.pose && S.pose.n[pi]) || 0;
  const sync = qc.sync||{};
  const camQ = qc.camera||{};
  const flags = (qc.flags||[]);
  $('#right').innerHTML = `
  <h2>本次会话</h2>
  <div class="grid">
    <div class="card"><div class="k">时长</div><div class="v">${(m.recording||{}).duration_s??'—'}s</div></div>
    <div class="card"><div class="k">相机</div><div class="v">${cam.actual_fps??'?'}<span style="font-size:11px;color:#8a909c">fps</span></div></div>
    <div class="card"><div class="k">按键</div><div class="v">${keys.kd??0}</div></div>
    <div class="card"><div class="k">检手率</div><div class="v">${((pose.hand_rate??0)*100).toFixed(0)}<span style="font-size:11px;color:#8a909c">%</span></div></div>
    <div class="card"><div class="k">姿态覆盖</div><div class="v">${((pose.covered_ratio??0)*100).toFixed(0)}<span style="font-size:11px;color:#8a909c">%</span></div></div>
    <div class="card"><div class="k">推理 p50</div><div class="v">${pose.infer_ms_p50??'—'}<span style="font-size:11px;color:#8a909c">ms</span></div></div>
  </div>
  <h2>当前帧</h2>
  <div id="curFrame"></div>
  <h2>同步</h2>
  <div class="card">
    <div class="k">相机滞后估计</div>
    <div class="v" id="syncLag">—</div>
    <div class="k" style="margin-top:4px">相关性 <span id="syncCorr">n/a</span></div>
    <div class="empty" id="syncNote"></div>
  </div>
  <h2>QC</h2>
  <div id="qclist">${flags.length? flags.map(f=>`<div class="flag">· ${f}</div>`).join('') : '<div class="empty">无告警</div>'}</div>
  `;
  const lagEl = $('#syncLag'), corrEl = $('#syncCorr'), noteEl = $('#syncNote');
  if(sync.ok){
    lagEl.textContent = sync.lag_ms + 'ms';
    corrEl.textContent = sync.corr;
    if(Math.abs(sync.corr||0) < 0.15){
      lagEl.style.color = '#8a909c';
      noteEl.textContent = '相关性过低，滞后估计不可信（这一段没有真实连续打字）';
    } else { lagEl.style.color = ''; noteEl.textContent = ''; }
  } else {
    lagEl.textContent = '—';
    noteEl.textContent = sync.reason || '样本不足';
  }
  drawKbdWide();
  updateCurFrame();
}

/* 键盘状态条：有标定就投影到画面几何，没标定就画物理布局示意图 */
function curFrameHtml(){
  if(!S) return '';
  const q = curQpc();
  const down = downKeysAt(q).map(k=> (S.labels||{})[k] || ('#'+k));
  const pi = poseAt(q);
  const handsNow = (pi!=null && S.pose && S.pose.n? S.pose.n[pi] : 0) || 0;
  return `<div class="card">
    <div class="k">时间 ${fmtClock(Math.max(0, q - span()[0]))}</div>
    <div style="margin:6px 0 4px" class="k">按下的键（${down.length}）</div>
    <div class="chips">${down.length? down.map(d=>`<span class="chip on">${d}</span>`).join('') : '<span class="empty">无</span>'}</div>
    <div style="margin:8px 0 4px" class="k">检出手（${handsNow}）</div>
    <div class="chips">${handsNow? '<span class="chip">已检出</span>' : '<span class="empty">未检出手</span>'}</div>
  </div>`;
}
function updateCurFrame(){
  const el = $('#curFrame'); if(el) el.innerHTML = curFrameHtml();
}

function drawKbdWide(){
  const cv = $('#kbdmap'); if(!cv || !S) return;
  const dpr = window.devicePixelRatio||1;
  const w = cv.clientWidth, h = cv.clientHeight;
  if(cv.width !== Math.round(w*dpr) || cv.height !== Math.round(h*dpr)){
    cv.width = Math.round(w*dpr); cv.height = Math.round(h*dpr);
  }
  const ctx = cv.getContext('2d'); ctx.setTransform(dpr,0,0,dpr,0,0);
  ctx.clearRect(0,0,w,h);
  const down = new Set(downKeysAt(curQpc()));
  const cal = S.calibration;
  let rects = [];
  if(cal && cal.key_boxes_px && Object.keys(cal.key_boxes_px).length){
    const boxes = cal.key_boxes_px;
    let xs=[], ys=[];
    for(const k in boxes){ boxes[k].forEach(p=>{ xs.push(p[0]); ys.push(p[1]); }); }
    const minx=Math.min(...xs), maxx=Math.max(...xs), miny=Math.min(...ys), maxy=Math.max(...ys);
    const pad=8;
    const s = Math.min((w-2*pad)/Math.max(1,maxx-minx), (h-2*pad)/Math.max(1,maxy-miny));
    const ox=(w-(maxx-minx)*s)/2 - minx*s, oy=(h-(maxy-miny)*s)/2 - miny*s;
    for(const kid in boxes){
      const pts = boxes[kid].map(p=>[p[0]*s+ox, p[1]*s+oy]);
      rects.push({id:+kid, poly: pts, label:(S.labels||{})[kid]});
    }
    $('#kbdcap').textContent = '键盘状态（已按标定投影到画面；绿 = 当前按下）';
  } else {
    const L = S.layout || [];
    if(!L.length) return;
    const pw = Math.max(...L.map(k=>k.x+k.w)), ph = Math.max(...L.map(k=>k.y+k.h));
    const pad = 6;
    const s = Math.min((w-2*pad)/pw, (h-2*pad)/ph);
    const ox = (w-pw*s)/2, oy = (h-ph*s)/2;
    L.forEach(k=>{
      const x = k.x*s+ox, y = k.y*s+oy, kw = k.w*s, kh = k.h*s;
      rects.push({id:k.id, rect:[x,y,kw,kh], label:k.label});
    });
    $('#kbdcap').textContent = '键盘状态（无标定：按物理布局示意；绿 = 当前按下）';
  }
  rects.forEach(r=>{
    const on = down.has(r.id);
    ctx.beginPath();
    if(r.rect){
      const [x,y,kw,kh] = r.rect;
      ctx.roundRect(x+0.5, y+0.5, Math.max(1,kw-1), Math.max(1,kh-1), 2);
    } else {
      r.poly.forEach((p,i)=> i? ctx.lineTo(p[0],p[1]) : ctx.moveTo(p[0],p[1]));
      ctx.closePath();
    }
    ctx.fillStyle = on ? 'rgba(143,208,107,.92)' : 'rgba(70,166,196,.10)';
    ctx.strokeStyle = on ? '#8fd06b' : 'rgba(120,140,165,.35)';
    ctx.lineWidth = 1; ctx.fill(); ctx.stroke();
    if(r.rect && r.rect[2] > 19 && r.rect[3] > 9){
      ctx.fillStyle = on ? '#0d130b' : '#7c8492';
      ctx.font = '8px "JetBrains Mono",monospace'; ctx.textAlign='center'; ctx.textBaseline='middle';
      ctx.fillText(r.label||'', r.rect[0]+r.rect[2]/2, r.rect[1]+r.rect[3]/2);
    }
  });
}

/* ---------------- 交互 ---------------- */
function seekQpc(q){
  const v = $('#vid');
  v.currentTime = videoTimeFromQpc(q);
  drawOverlay(); drawTimeline(); renderRight();
}
let tickN = 0;
function tick(){
  if(S){ drawOverlay(); drawTimeline(); drawKbdWide();
    if((++tickN % 6) === 0) updateCurFrame();
    const q = curQpc();
    $('#tTime').textContent = `${fmtClock(q - span()[0])} / ${fmtS(span()[1]-span()[0])}`;
  }
  requestAnimationFrame(tick);
}

$('#play').onclick = ()=>{
  const v = $('#vid');
  if(v.paused){ v.play(); $('#play').textContent='⏸ 暂停'; $('#play').classList.add('on'); }
  else { v.pause(); $('#play').textContent='▶ 播放'; $('#play').classList.remove('on'); }
};
$('#stepF').onclick = ()=>{ const v=$('#vid'); const fps=S?.video?.fps||30; v.pause(); v.currentTime = Math.min(v.duration||1e9, v.currentTime+1/fps); };
$('#stepB').onclick = ()=>{ const v=$('#vid'); const fps=S?.video?.fps||30; v.pause(); v.currentTime = Math.max(0, v.currentTime-1/fps); };
function jumpKey(dir){
  const q = curQpc(); const ks = (S.events||[]).filter(e=>e.k==='kd').map(e=>e.t);
  if(!ks.length) return;
  const t = dir>0 ? ks.find(x=> x> q+1000) : [...ks].reverse().find(x=> x< q-1000);
  if(t!=null) seekQpc(t);
}
$('#nextKey').onclick = ()=>jumpKey(1);
$('#prevKey').onclick = ()=>jumpKey(-1);

// 时间线点击/拖拽
function tlSeek(ev){
  const r = tlCanvas.getBoundingClientRect();
  const x = ev.clientX - r.left;
  const padL=44, padR=8; const plotW = r.width-padL-padR;
  const [t0,t1]=span(); const f = Math.max(0, Math.min(1, (x-padL)/plotW));
  seekQpc(t0 + f*(t1-t0));
}
tlCanvas.addEventListener('mousedown', e=>{ seeking=true; $('#vid').pause(); $('#play').classList.remove('on'); $('#play').textContent='▶ 播放'; tlSeek(e); });
window.addEventListener('mousemove', e=>{ if(seeking) tlSeek(e); });
window.addEventListener('mouseup', ()=> seeking=false);

$('#vid').addEventListener('loadedmetadata', ()=>{ resizeOverlay(); });
window.addEventListener('resize', ()=>{ resizeOverlay(); drawTimeline(); });
$('#vid').addEventListener('timeupdate', ()=>{ if(S){ drawOverlay(); drawTimeline(); } });
$('#vid').addEventListener('ended', ()=>{ $('#play').textContent='▶ 播放'; $('#play').classList.remove('on'); });

loadSessions();
requestAnimationFrame(tick);
</script></body></html>
"""

if __name__ == "__main__":
    raise SystemExit(main())

