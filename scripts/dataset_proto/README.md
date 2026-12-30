# dataset_proto — 键盘 + 手部姿态数据集原型（纯 Python，不动主程序）

目的：在**不改动 HandPulse 任何现有代码**的前提下，先把「键盘事件 × 摄像头画面 × 手部关键点」
这条链路跑通，用真实数据验证格式、时间对齐与采集质量；确认后再决定怎么落到 Rust 侧。

当前只采 **键盘**（鼠标按约定先不进）。摄像头与姿态检测在独立进程里，后续可原样替换成
正式的 sidecar（或由 Rust 侧拉起）。

## 结构

```
hp_layout.py   从仓库只读重建 104 键几何（keymap/qwerty-104.json + mock.ts 的键位坐标）× 19.05mm 键距
kbd.py         WH_KEYBOARD_LL 低级钩子 -> kd/ku 状态迁移（去重口径对齐 Rust aggregator）
cam.py         抓帧（QPC 时间戳）+ ffmpeg 落盘 + MediaPipe HandLandmarker
session.py     会话目录 / manifest / 事件与统计写盘
calibrate.py   键盘四角标定 -> 单应矩阵 -> 每个键在图像中的坐标
record.py      一次录制入口（钩子 + 相机 + 姿态，倒计时、统计、QC）
analyze.py     会话 QC + 键盘/相机同步滞后估计
```

一次录制产出一个自包含目录（可整目录拷走）：

```
<root>/20261118T173106_p01_typing/
  session.json        元数据：相机参数、时钟采样、帧率/间隔分位、计数
  keys.jsonl          键盘状态迁移事件（kd/ku，含 scan/ext/keyId/hold/inj）
  counters.jsonl      1Hz 健康度（帧率/丢帧/检手/推理耗时）
  video.mp4           H.264（优先 h264_nvenc，自动降级）
  video_frames.jsonl  视频每一帧的真实 QPC 时间戳（名义帧率不准时靠它对时）
  pose.bin            手部关键点定长二进制：每帧 24B 头 + 每手 512B
  pose_index.jsonl    姿态帧的 QPC 时间戳 / 手数 / 置信度
  calibration.json    四角 + 单应矩阵 + 104 键中心/四角（可选）
  qc.json             质量检查结论 + 同步滞后估计
  DONE                完成标记
```

## 环境

```powershell
python -m venv --system-site-packages .venv
.venv\Scripts\python.exe -m pip install mediapipe -i https://pypi.tuna.tsinghua.edu.cn/simple
# ffmpeg 需在 PATH（本机 D:\ffmpeg\bin\ffmpeg.exe）
```

本机踩过、代码里已绕开的坑：

- `cv2.imread/imwrite` 不支持非 ASCII 路径（仓库在 `D:\Code\壳隐\...`）→ 统一
  `np.fromfile+imdecode` / `imencode+tofile`。
- **MediaPipe 模型必须放纯 ASCII 路径**（其 C++ 层用 ANSI 打开），默认落在
  `%LOCALAPPDATA%\HandPulseDataset\models\hand_landmarker.task`。
- **本机 ffmpeg 没有 libx264**（LGPL 构建）；按 `h264_nvenc → h264_mf → libopenh264 → libx264 → mpeg4`
  自动选择。
- **MediaPipe 1.2.3 的 `HandLandmarker.close()` 会永久卡住**（`__del__` 里也会），
  所以用模块级强引用钉住实例、不调用 close；否则退出要卡 10s 以上。

## 标定（换机位/换键盘必须重来）

```powershell
python calibrate.py --camera 0
```
SPACE 冻结画面（先把手移开）→ 依次点键盘键帽区域的 **左上 / 右上 / 右下 / 左下** 四角 → S 保存。
产物是「键盘平面 mm → 图像 px」的单应矩阵 + 每个键的图像坐标，用于后续「指尖到键心」的几何
监督和左右手归因。

## 录制

```powershell
python record.py --camera 0 --duration 60 --participant p01 --tag typing --preview
python record.py --camera 0 --duration 0      # 0 = 直到 Ctrl+C
```

`--preview` 开预览窗口（REC 计时、实时检手数、当前按下的键），ESC 提前结束。
`--no-pose` 只录视频（姿态可事后离线重跑）。

## 质检

```powershell
python analyze.py <会话目录>
```
看 `qc.json`：帧间隔 p50/p99、视频丢帧、检手率、按键数/长按分布、`sync.lag_ms`
（相机链路相对键盘事件的滞后估计，正值=画面更晚）、以及 `flags` 里的警告。

同步估计：按键下沿脉冲串 × 手部指尖运动能量做互相关（10ms 网格，±500ms）。
只有真实连续打字才会出高相关；`corr < 0.15` 时结论不可信。

## 可视化查看器

```powershell
python viewer.py --open         # 起本地服务并自动开浏览器（默认 127.0.0.1:8765）
python viewer.py --root D:\some\dir --port 8765
```

页面：左侧会话列表；中间视频 + 手部关键点叠层（有手时画骨架）、播放/逐帧/跳到上一个/下一个按键、
按键时间线（按下区间的钢琴卷帘，绿条=该时段检出手，黄色竖线=播放头，可点击/拖拽跳转）、
下方键盘状态条（无标定时按物理布局示意，有标定时投影到画面几何，绿色=当前按下）；
右侧会话统计、当前帧按下键、同步滞后、QC 告警。

时间映射：视频 PTS ← `video_frames.jsonl` 的逐帧 QPC 时间戳，所以即使视频名义帧率不准，
画面与按键/姿态仍然对齐。


## 时间基准

所有时间戳都是 `time.perf_counter_ns()//1000`（Windows QPC），与 Rust `Instant` 同一硬件计数器，
跨进程只需一个常数偏移。`session.json.clock` 给了 QPC ↔ Unix 的采样（起止各 3 组）。

## 实测限制（本机）

- 集成摄像头（`Integrated Camera`，VID_5986&PID_118A）实测 **15–32fps 波动**、只出 YUY2
  （试过 MJPG 未生效），且**机位朝向人脸，拍不到键盘和手**；`20261118T173106` 那一段
  检手率只有 1.7%。正式采集必须外接 USB 相机架在键盘前上方（720p60 优先）。
- 姿态推理 15–30ms/帧，30fps 时可覆盖 ~93% 帧；跟不上时自动跳帧（`covered_ratio`）。
  但因为视频逐帧时间戳都在，姿态随时可以用 `video.mp4` 离线重跑，不丢数据。
- 视频名义帧率只能是启动时估计值；相机帧率会漂，**以 `video_frames.jsonl` 为准**。
- 未做崩溃恢复：中途崩溃的会话缺 `DONE` / `session.json`。
- 鼠标未接；`pose.bin` 只存 2 只手。
