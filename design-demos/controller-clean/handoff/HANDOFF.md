# HandPulse · 三只手柄 SVG 重绘交付说明

> 交付对象：负责接回 app 的开发 agent
> 源目录：`design-demos/controller-clean/handoff/`
> 目标：替换 `app/src/components/controller/*.svg` + 更新 `app/src/components/ControllerGraphic.tsx` 里的坐标

---

## 1. 交付物

| 文件 | 说明 |
|---|---|
| `xbox.svg` | 替换 `app/src/components/controller/xbox.svg` |
| `switch.svg` | 替换 `app/src/components/controller/switch.svg` |
| `ps.svg` | 替换 `app/src/components/controller/ps.svg` |
| `points.ts` | 三套按键坐标（可直接粘进 `ControllerGraphic.tsx`） |
| `points.json` | 同上，JSON 版本，给脚本/测试用 |
| `annot-xbox.png` / `annot-switch.png` / `annot-ps.png` | 按键编号示意图（编号 = Gamepad API 索引） |

三个 SVG 都是**自包含**的：`xmlns`、`viewBox`、颜色、描边、字号全部写在文件里，不依赖外部 CSS，也没有 Tailwind 类。

---

## 2. 落地步骤（3 步）

### ① 覆盖 SVG

```
app/src/components/controller/xbox.svg    ← handoff/xbox.svg
app/src/components/controller/switch.svg  ← handoff/switch.svg
app/src/components/controller/ps.svg      ← handoff/ps.svg
```

`viewBox` 保持不变，所以 `ControllerGraphic.tsx` 里的 `viewBox` 字段不用改：

| 手柄 | viewBox | 内容范围 |
|---|---|---|
| Xbox | `0 0 441 383` | x 4–437 / y 14.5–378.5 |
| Switch | `0 0 400 250` | x 75–325 / y 9.8–225 |
| PS | `0 0 128 128` | x 7–121 / y 9.8–101.6 |

### ② 替换 `ControllerGraphic.tsx` 里的坐标

打开 `points.ts`，把 `XBOX_POINTS` / `SWITCH_POINTS` / `PS_POINTS` 粘到对应的 `Art` 对象里，`sticks` 一并替换：

```ts
const XBOX: Art = {
  svg: xboxSvg,
  viewBox: '0 0 441 383',
  points: XBOX_POINTS,
  sticks: XBOX_STICKS
};
// SWITCH / PS 同理
```

`r` 的语义没变：渲染层用 `r+5` 画光晕（`pad-hit-halo`）、`r` 画高亮环（`pad-hit-ring`）。所以**贴进去的 r 不要再加 5**。

### ③ 删掉扳机的临时代码

`ControllerGraphic.tsx` 末尾有一段给扳机用的 `pad-trigger-mark`（硬编码 x/y/width，按 `type` 写死三套值、`y=57 / 22 / 25`）。**新版三只手柄都有真正的扳机图形了**，这块可以整段删掉；如果保留，`y` 要按新坐标改（Xbox `y≈38`、Switch `y≈40`、PS `y≈16`）。

---

## 3. 索引含义

编号就是 `navigator.getGamepads()` 的标准映射：

| 索引 | 标准名 | Xbox | Switch | PS |
|---|---|---|---|---|
| 0 | A | A | A | ✕ |
| 1 | B | B | B | ○ |
| 2 | X | X | X | □ |
| 3 | Y | Y | Y | △ |
| 4 | LB | LB | L | L1 |
| 5 | RB | RB | R | R1 |
| 6 | LT | LT | ZL | L2 |
| 7 | RT | RT | ZR | R2 |
| 8 | Back | View | − | Share |
| 9 | Start | Menu | + | Options |
| 10 | L3 | 左摇杆按下 | 左摇杆按下 | 左摇杆按下 |
| 11 | R3 | 右摇杆按下 | 右摇杆按下 | 右摇杆按下 |
| 12–15 | D-pad | 上/下/左/右 | 上/下/左/右 | 上/下/左/右 |
| 16 | Guide | Guide（X 标） | Home 圆点 | PS 键 |

⚠️ **Switch 的 A/B/X/Y 是任天堂排布**：A 上、B 右、X 左、Y 下，和 Xbox 正好相反。不要照抄 Xbox 的顺序。
⚠️ **PS 的面键按 API 索引**：0 是 ✕（下）、1 是 ○（右）、2 是 □（左）、3 是 △（上）。

---

## 4. 与旧代码相比，坐标改了哪些

### Xbox（渐进修改，逐项核对）

| 索引 | 旧 | 新 |
|---|---|---|
| 0 A | `330,181` r14 | `329,180` r13 |
| 1 B | `348,161` r14 | `349,160` r13 |
| 2 X | `310,162` r14 | `309,160` r13 |
| 3 Y | `329,140` r14 | `329,140` r13 |
| 8 View | `188,162` r13 | `188,162` r10 |
| 9 Menu | `253,162` r13 | `253,162` r10 |
| 10 L3 / 11 R3 | r30 | r28 |
| 12 ↑ | `166,220` | `166,224` |
| 13 ↓ | `166,256` | `166,252` |
| 14 ← | `150,238` | `152,238` |
| 15 → | `182,238` | `180,238` |
| 16 Guide | `220.5,125` r17 | `220.5,125` r16 |

> 十字键是老坐标系里唯一"错位"的地方：原图十字中心在 `y=235`、底盘在 `y=238`，差 3；重绘时已经对正到 238，所以四个方向整体下移了 3、左右各收 2。

### Switch（旧坐标基本是估的，整套重算）

- 整组右移 15（居中），所有 X 坐标 +15（例：左摇杆 `95 → 110`）
- **新增 6 / 7**（ZL / ZR）：`88,40` / `312,40`
- 4 / 5（L / R）从 `75,25` / `325,25` 移到顶部横杠中心 `128.5,21` / `271.5,21`
- 8 / 9 从底部 `65,190` / `315,190` 改成 −/+ 键 `125,45` / `275,45`
- 16 从 `200,27` 改成 Home `275,200`
- ABXY 全部按任天堂排布重算

### PS

| 索引 | 旧 | 新 |
|---|---|---|
| 0–3 面键 | r7 | r3.5 |
| 4 L1 / 5 R1 | `32,30` / `96,30` r7 | `28.8,29.5` / `98.8,29.5` r7.5 |
| 8 Share / 9 Options | `31,33` / `96,33` r5 | `37.5,36` / `90.5,36` r4.5（往中间收了） |
| 10 / 11 摇杆 | r10，scale 7 | r6，scale 6 |
| 16 PS | `65,61` r5 | `64,70` r4（下移，避让触摸板） |

> PS 面键 `r` 从 7 变 3.5 是因为旧值是照原图"空心环"的外径估的，新图形是实心 `r=3.5` 的键。光晕会因此变小，如果观感不好，可在渲染层给 PS 单独用 `r+2`。

---

## 5. 样式说明（重要）

新版 SVG **不再使用 Tailwind 类**，所有样式都是内联属性：

- 填充 `fill="#..."`、描边 `stroke="#..." stroke-width="..."`
- 文字 `font-size="10" font-weight="700" fill="#8b949f"`（不再依赖 `text-[10px]` / `font-bold` 这些**在项目里本来就不生效**的类）
- 三只各自一套配色：
  - **Xbox**：实心块 `#252a32` + 描边 `#414954`
  - **Switch**：深青 `#0b6574` / 深红 `#8d3933` 壳体 + 灰键
  - **PS**：描边黑底 `#0e1115` + 描边 `#4a5361`；面键符号上色（△绿 `#35d0a5` ○红 `#ff5c5c` ✕蓝 `#4c8dff` □粉 `#f56bb0`）

因此 `app/src/styles/gamepad.css` 里这一段可以视为**冗余**（保留无害，删掉更干净）：

```css
.pad-art svg [class~="fill-stone-50"], ...   /* 约 30 条颜色映射 */
.pad-art svg #XboxController > path:first-child,
.pad-art svg #XboxController > path:nth-child(2) { stroke-width: 3 }
```

最后这条要特别注意：新 Xbox SVG **没有 `#XboxController` 这个 id 了**（机身是一条 path，自带 `stroke-width:1`），所以它不会命中；如果以后有人把 id 加回去，注意别把别的 path 描边改成 3。

仍然生效、需要保留的：

```css
.pad-art-base svg { overflow: visible; filter: drop-shadow(0 18px 26px rgba(0,0,0,.45)); }
.pad-art svg { font-family: var(--sans); }
```

---

## 6. 已知小瑕疵（可接受）

- **PS 左下握把**有一个约 1 单位的小折角（机身轮廓是描点抽稀出来的，28 个锚点里那段取少了）。
- **PS 触摸板**比机身顶边高 1.9，是刻意保留的（原图如此，视觉上像微微凸起的板子）。
- **Xbox 肩键/扳机仍是悬空的**（肩键离机身上沿 8.2、扳机离肩键 5.5），沿用原图的"分层"风格。
- **Switch 只有两只 Joy-Con，没有中间屏幕**（原图就是这样）。
- PS 的 `r=3.5` 面键很小，光晕（`r+5=8.5`）会比按键本身大不少。

---

## 7. 验收清单

- [ ] 三个 layout 切换正常，图形与 `annot-*.png` 一致
- [ ] 逐个按键测试：高亮环落在按键**正中心**（重点看 Xbox 十字键、PS 面键）
- [ ] 摇杆推到底：蓝点仍在杆帽范围内（PS 现在是 scale 6）
- [ ] 扳机类（6/7）：按下时高亮出现在扳机位置，不是肩键
- [ ] 深色主题下对比度正常（PS 是"描边黑底"，确认在页面背景上不糊）
- [ ] 窗口缩放：三只都靠 `viewBox` 等比缩放，不应出现拉伸

---

## 8. 参考

- 按键编号示意图：`annot-xbox.png` / `annot-switch.png` / `annot-ps.png`
- 逐层拼装演示（理解 Xbox 的图层顺序）：`../xbox-layer-order.html`
- 每一步的中间版本：`../step-0*.svg`（Xbox）、`../switch-step-0*.svg`、`../ps-step-0*.svg`
