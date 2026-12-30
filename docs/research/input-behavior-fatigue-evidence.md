# 用键盘/鼠标输入行为推断疲劳：可核查证据综述

检索日期 2026-12；仅收录能打开原文/摘要的来源。

## A. 打字行为

**1. 方向：疲劳 → IKI 变长，量级 5–12 ms（约 5–7%）。** 实验室 2 小时"打字+鼠标瞄准"交替任务（N=24 青年 18–30 岁、24 中老年 50–67 岁）：一般 IKI 青年 152→162 ms、中老年 228→240 ms，整句打字时间 7.25→8.03 s。现场研究（45 人报名，22 人纳入）复现：上午 IKI 稳定，下午 2 小时连续打字 +11.6 ms。键按压时长在 136M 按键数据集中均值 116 ms（SD 24），快/慢打字者仅差约 20 ms，可承载的疲劳信号空间有限；**未找到** hold time 随疲劳方向的可复现报告。→ **强（方向）/ 中（量级）**。人群 IKI 均值 238.7 ms、SD 111.6 ms，快慢打字者 121 vs 481 ms——个体差异远大于疲劳效应。
[PMC6049040](https://pmc.ncbi.nlm.nih.gov/articles/PMC6049040/) · [PMC7537853](https://pmc.ncbi.nlm.nih.gov/articles/PMC7537853/) · [CHI'18 136M keystrokes](https://userinterfaces.aalto.fi/136Mkeystrokes/resources/chi-18-analysis.pdf)

**2. 变异性比均值更敏感：只有机制层面的间接证据。** Kalfaoğlu & Stafford (2014)：打字错误发生前，打字速度的**变异**上升，而平均速度未见同向变化。→ **中（机制）/ 弱（缺"CV/熵 的 AUC > 均值 AUC"头对头比较，未找到）**。
[QJEP 2014](https://journals.sagepub.com/doi/10.1080/17470218.2013.820762) · [postprint](https://eprints.whiterose.ac.uk/id/eprint/85855/1/Kalfaoglu_Stafford_postprint.pdf)

**3. 错误/backspace：方向稳定，但被年龄与星期调节。** 实验室：青年错误词 1.8%→2.7%，backspace 使用与连续 backspace 序列长度随时长上升；中老年错误率持平（2.5%），呈"速度优先 vs 准确优先"策略差。现场：backspace 占比随时长上升，周一最高（8.6%，周三–五 7.8–8.0%）。→ **中**（星期效应会污染疲劳判定）。
同上两条链接。

**4. 睡眠剥夺：键盘层面直接证据薄弱。** 睡眠剥夺/飞行员文献的结局是 PVT、KSS、Samn-Perelli、FAID（如 237 名飞行员、730 航段的现场分析），**不以打字为结局**。**未找到**"睡眠剥夺 → IKI/hold time"同行评审研究。→ **未找到**。

## B. 鼠标

**5. 速度–精度权衡是唯一有大样本现场证据的鼠标指标。** 70 人 × 7 周 × 1829 次观测（30 min 窗口、125 Hz、轨迹切 1–10 s，精度=运动方向未被修正的比例）：速度×精度交互项 β=−0.32（95% HPDI −0.58~−0.08），1 SD 同向变化对应压力 odds ×1.53；**单看速度或精度均不显著**。结局是自报"压力"，非肌肉疲劳。→ **强**。
[Banholzer 2021, JMIR](https://pmc.ncbi.nlm.nih.gov/articles/PMC8052599/)

轨迹抖动/熵、路径效率、停顿时间与疲劳：**未找到**可核查的直接研究（熵类指标多见于身份认证与可用性研究）。

**6. 肌肉疲劳对精细运动：绩效常被策略性补偿保住。** Fitts 任务在肘部屈肌疲劳后仍保持终点精度，但运动学改变（修正亚运动增多）；重复鼠标点击研究显示主观疲劳与伸肌活动升高，**瞄准绩效未必下降**。→ **中**：靠"点击精度/命中率"检测肌肉疲劳不敏感，需看运动学。
[Missenard 2009](https://pubmed.ncbi.nlm.nih.gov/19344754/) · [Forman, repetitive clicking](https://www.semanticscholar.org/paper/Impact-of-repetitive-mouse-clicking-on-forearm-and-Forman-Melchiorre/5d009edc4f7971131e29bc106e11104ea3495386)

**7. 鼠标动力学做疲劳检测：性能普遍不高。** 10 名大学生、约 5 小时、每小时自报为 ground truth：以"垂直位移与左键点击数的相关系数升高"判定疲劳，F1 0.54、P 0.54、R 0.53（RF 0.53 / LR 0.40）。综述宣称多模态 85–93%、纯键盘最高 88%，属二次综述、无原始样本细节。→ **弱**。
[WCSE 2025](https://www.wcse.org/wcse_2025/31.pdf) · [IEEE 综述](https://ieeexplore.ieee.org/document/11258925/)

## C. 键盘+鼠标多模态

**8. 有融合工作，但现场性能远低于实验室宣称。** 最强一手证据：8 周现场研究（N=36，鼠标+键盘+HRV，自报压力）——one-fits-all 的 Spearman ρ=0.078（LOSO），个人化 XGBoost（鼠标+键盘特征）ρ=0.188，全模型/特征最优 ρ=0.296。数据集开源。另有 2025 多模态 HCI 数据集（键盘/鼠标/生理，面向"神经认知状态"）。→ **中**（方法学质量高，结论是"难"）。
[Naegelin 2025 medRxiv](https://www.medrxiv.org/content/10.1101/2025.08.02.25332538v1) · [OSF 数据](https://osf.io/qpekf/) · [bioRxiv 数据集](https://www.biorxiv.org/content/10.1101/2025.09.03.673947v1)

**9. 作者自认的局限（可直接当设计约束引用）**：个体差异大、one-fits-all 失效需个人化；现场无法控制任务难度→混淆，"无法估计因果"；结局靠自报而非生理金标准；键盘数据因隐私被拒采（Banholzer 未收键盘）；样本小（Acien n=14、鼠标 n=10）；小样本 ML 的通病另有专文讨论。→ **强**。
[PMC8052599 局限节](https://pmc.ncbi.nlm.nih.gov/articles/PMC8052599/) · [Acien 2022](https://pmc.ncbi.nlm.nih.gov/articles/PMC11041424/) · [Jeworutzki 2023](https://dl.acm.org/doi/abs/10.1145/3594806.3594825)

## D. 现有产品

**10. 现有工具几乎全是"活动时长计时 + 空闲检测"，不做输入行为建模。** WorkRave：Active Time 仅在使用键鼠时累加，达阈值才提醒，另有每日使用上限（纯计时）。Stretchly：定时提醒，空闲 5 分钟暂停；"natural breaks" 只是把提醒**推迟到检测到键鼠停顿**。RSIGuard BreakTimer 声称"按工作强度与自然休息节律"建议休息（营销语，无算法细节）；Wellnomics 同类。→ **强**（前两者有文档）/ **中**（商业产品）。
[WorkRave Breaks](https://workrave.org/docs/1.11/breaks/) · [Stretchly](https://hovancik.net/stretchly/about/) · [RSIGuard](https://www.rsiguard.com/productinfo/index.html) · [Wellnomics](https://wellnomics.com/solutions/stretch-break-coaching-tool/)

**11. 明确用输入行为做健康推断的产品少，靠"非医疗器械"措辞隔离监管。** 疲劳风险管理产品 BaselineNC 首页："is not a medical device and does not diagnose, treat, cure, prevent, monitor or alleviate any disease…"。→ **中**（个案，非系统调查）。
[BaselineNC](https://www.baselinenc.com/)

## E. 统计方法

**12. 个人基线是标准做法，但没有标准窗口。** 键盘认证基准：51 人 × 8 会话 × 每会话 50 次 × 同一密码共 400 次重复——冷启动需**数百次同质击键**才稳。疲劳文献实际窗口：现场打字"前 15 min 滚动均值"、鼠标 30 min 记录、疲劳判定 10 min 聚合；数据充足性门槛：要求 ≥30 个 >45 min 连续打字片段，否则剔除（22/45 人被剔）。→ **中**（经验值来自个别研究）。
[CMU 基准集](https://www.kaggle.com/datasets/carnegiecylab/keystroke-dynamics-benchmark-data-set) · [PMC7537853](https://pmc.ncbi.nlm.nih.gov/articles/PMC7537853/)

漂移处理：**未找到**针对"疲劳基线漂移"的专门研究；认证领域已知跨会话/跨设备误差显著上升，只能作类比。

**13. CUSUM 适合小漂移，但代价是 ARL 与 μ0/σ 估计。** NIST：CUSUM 对 ≤2σ 均值漂移优于 Shewhart；经验取 k=δ/2、h≈4–5；需"在控"均值与标准差。在个人行为序列上，μ0/σ 本身受昼夜与任务混杂——这是主要坑。PELT 类离线分割适合回溯（工具 ruptures），**未找到**其用于个人输入行为疲劳检测的对照研究。→ **中（方法）/ 弱（领域验证）**。
[NIST 6.3.2.3 CUSUM](https://www.itl.nist.gov/div898/handbook/pmc/section3/pmc323.htm)

## 对我们项目的 5 条最重要启示

1. 主打 IKI 的**分布**特征（中位数、P90、CV），不要主打 hold time 或速度均值——后者个体差异约为疲劳效应的 4 倍。
2. 必须个人基线 + 个人化模型；跨人模型已被现场研究证否（ρ≈0.08）。
3. 期望值要低：可复现的效应只有"压力→速度-精度权衡 OR 1.53"和"2 小时连续打字 IKI +11.6 ms"。定位为节律/休息提示，不是疲劳测量。
4. 先控混杂：星期（周一 backspace 最高）、时段（上午稳定、下午上升）、任务类型；按"连续打字片段 >45 min"切窗，而非自然日。
5. 措辞照行业惯例"not a medical device / 不用于诊断"，原始键击仅本地处理（有伦理审查就因键盘隐私拒绝采集的判例）。

## 检索失败 / 没找到

- hold time / dwell time 随疲劳的方向与量级：未找到可复现报告。
- "变异性 vs 均值"的敏感性头对头比较（AUC/效应量）：未找到。
- 睡眠剥夺 ↔ 打字动力学的直接研究：未找到（现有均为 PVT/KSS 结局）。
- 鼠标熵/路径效率/停顿时间 ↔ 疲劳：未找到直接研究。
- 专门"疲劳"标注的大规模开源键鼠数据集：未找到（只有压力数据集与小样本 Kaggle 集）。
- 商业产品是否真用输入行为建模：只见营销语，无技术白皮书。
- 工具故障：Firecrawl 对 JMIR/PMC 的 PDF 多次报 schema 错误，Acien 2022 的特征级结果改用 PubMed 摘要核对；medRxiv 正文经本地 daemon 抓取。
