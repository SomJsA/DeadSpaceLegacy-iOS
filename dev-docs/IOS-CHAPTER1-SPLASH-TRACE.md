# R7 Duo 耳机/第 1 章 Splash 最小只读诊断

父候选：`e526879027f931501e3d6485113b14d9ffefa048`。
工单 `MACIOS-DSH-20261209-005`。本候选只用于 **iOS Simulator**
(`target_os=ios`, `target_abi=sim`, 非 `cpu-aot-strict`)，默认关闭；不是修复，
也不声称已进入第 1 章。

## 为什么现在做

Mac 长时钟已证：同 PID64627、内屏 Play，EAGL 22→932，M3G 158 窗/942 ticks、
`native_ms/wall_ms=0.999974`，frame 83 与 932 游戏区域逐像素同为正向前向
耳机提示。因此外层 Timer 不慢；不能改 clock、不能强制跳过 Splash。

原版只读反汇编确认 `HeadphoneSplash` 由 `Splash::Update 0x2630B0` 自动推进：
ctor 参数 `1000,state=0`；`+0x2C` 累计、`+0x28` state、`+0x34` hold(1000)、
`+0x38/+0x39` 为 Layer/Splash 加载标志。Headphone 自身 ctor 使 `+0x38/+0x39=0`，
`OnPress 0x265D60` 空返回。故正常时钟下约 3 秒游戏时间应自动走完，不是等点击。

现有未决分流只能在原版对象/父层/draw 上观察，而不是再改 Timer 或内容。

## 探针（默认关，四处）

环境：

```text
TOUCHHLE_DS_SPLASH_TRACE=1
```

四处断点均在安装前核对原版 ARM 指令与 vtable。任何一处不匹配都会保持关闭。

| 用途 | site | 原指令 | 复放 |
|---|---|---|---|
| Headphone Splash::Update | `0x2630BC` | `LDR r2,[r0,#0x28]` | typed read state，`r2=state`，`PC+=4` |
| LayerSplash::Update 活动子对象 | `0x2631C8` | `LDR r1,[r4,#0x34]` | typed read index，`r1=index`，`PC+=4` |
| LayerSplash::OnDraw 实际子页 | `0x263F90` | `MOV r1,r4` | `r1=r4`，`PC+=4` |
| PreMenuFromStartupSplash::OnDraw 实际子页 | `0x264760` | `MOV r1,r4` | `r1=r4`，`PC+=4` |

正常冷启在 `PreMenuFromStartupSplash::InitSplashScreens` 的 `0x2648A4` 构造耳机页。该层重写 `OnDraw`，活动子页在 `0x264760` 分派。按日志的 `site` 区分冷启层与基类。

四处均不改 APSR/flags、时间、state、gate、
timer、layer roster、draw 参数。`0x2630BC` 处 `r1` 已经是 `add`/`str` 后的
**累计 timer**，日志字段为 `accumulated_timer`（有符号），不是原始 frame delta。

- **required load** `+0x28 state`、`+0x34 index` 使用 `Mem::read` 的 typed
  read；不可读时不会 `unwrap_or(0)` 静默继续。
- 附读 vtable/timer/hold/gate38/gate39/child 允许缺失，但 `missing=` bitmask
  记录；不是 required load。Splash：`01 vtable, 02 timer, 04 hold, 08 gate38,
  10 gate39`；Layer update：`01 begin, 02 end, 04 child, 08 vtable, 10 child_state`；
  draw：`01 index, 02 vtable, 04 child_state`。
- 同一 `Sampler`：保留前两条，state/vtable/index 变化立即，稳定时 1000ms
  一次；其他 splash vtable 只记首次。
- `frame=` 使用 `DS_FRAME_COUNTER`，与 Mac 现有 EAGL/frame 日志对齐。

## 一次运行该看什么

```text
[DSsplash] original Splash/LayerSplash observer armed pid=... sites=4 ...
[DSsplash] kind=splash-update frame=... accumulated_timer=... timer_field=...
  state=0(fade-in)/1(hold)/3(fade-out)/4(done) hold=1000 gate38=0 gate39=0
  missing=0x00 hits=...
[DSsplash] kind=layer-update frame=... index=0 count=1 child=... child_vtable=...
[DSsplash] kind=layer-draw frame=... site=0x264760 index=0 child_vtable=... child_state=...
```

Mac 命令（复用上一轮脚本；只改 env 并保留同一 base/PID）：

```sh
set +e
U=6224FFCA-CE1D-4DB4-904B-FD9F553B1BA7
D=/tmp/duoctl/duoctl-c6ff3e961a9858fb061907448e702d7d1617dc4a/skills/duoctl/scripts/duoctl
R=/tmp/r7-splash-$(date +%H%M%S); mkdir -p "$R"
xcrun simctl boot "$U" >/dev/null 2>&1
xcrun simctl bootstatus "$U" -b >/dev/null 2>&1
python3 "$D" -d "$U" open >/dev/null 2>&1; sleep 4
DATA=$(xcrun simctl get_app_container "$U" dev.somjs.deadspacelegacy.nojithost data)
HOST="$DATA/Documents/host-log.txt"; BASE=$(stat -f%z "$HOST" 2>/dev/null || echo 0)
INBOX="$DATA/Documents/005-splash-inbox.txt"; printf '0 mark\n' > "$INBOX"
echo BASE=$BASE > "$R/meta.txt"
SIMCTL_CHILD_TOUCHHLE_DS_SPLASH_TRACE=1 \
SIMCTL_CHILD_TOUCHHLE_DS_CONTROL_INBOX="$INBOX" \
SIMCTL_CHILD_TOUCHHLE_DS_TOUCH_LOG=1 \
SIMCTL_CHILD_TOUCHHLE_DS_MSAA=1 \
xcrun simctl launch --terminate-running-process "$U" \
  dev.somjs.deadspacelegacy.nojithost > "$R/launch.txt" 2>&1
PID=$(awk '{print $2}' "$R/launch.txt"); echo PID=$PID >> "$R/meta.txt"
sleep 8; python3 "$D" -d "$U" tap 128 548 > "$R/play.txt" 2>&1
sleep 40; python3 "$D" -d "$U" screenshot "$R/t-40.png" >/dev/null 2>&1
ps -p "$PID" -o pid,etime,time,state,comm >> "$R/ps.txt" 2>&1
sleep 50; python3 "$D" -d "$U" screenshot "$R/t-90.png" >/dev/null 2>&1
sleep 60; python3 "$D" -d "$U" screenshot "$R/t-150.png" >/dev/null 2>&1
sleep 30; python3 "$D" -d "$U" screenshot "$R/t-180.png" >/dev/null 2>&1
tail -c +$((BASE+1)) "$HOST" > "$R/host-new.txt"
cat "$R/meta.txt"
grep -E 'DSsplash|IOSDisplay|presentRenderbuffer' "$R/host-new.txt" | tail -80
```

不要设 `TOUCHHLE_DS_GAME_CLOCK_TRACE`，不要读回，不要点耳机页；只 Play 一次。
保存 `PID`、`BASE`、`Startup-final.json`、四张原图、`host-new.txt`。

## 分流判据

| 观测 | 结论 |
|---|---|
| 无 `splash-update`，有 layer/draw，child_vtable=headphone | 子 Splash Update 未被调用 |
| `splash-update` 持续 state 0/1，`accumulated_timer` 增长到 ≥1000 仍不切 | 状态推进/对象字段异常，不是外层时钟 |
| state 3/4 后不再 draw headphone，draw/log 出现新 vtable | 原版已切页；对比截图是否更新 |
| state 3/4、draw 仍 headphone | 父层仍画旧页/未移除 |
| 新 child/vtable 已 draw，HOST 截图仍旧 | 原版/宿主合成分流问题 |
| 完全无 layer/draw 日志 | 父层未跑该路径；先查 LayerSplash::Update 调用，不猜 |

注意：若新页面不是 LayerSplash，draw 关联可能不足；此情况以截图 + 现有 EAGL
present 关联，必要时再做**一次**有界 readback，不默认连续读回。

## 进入第 1 章的可操作判据（本诊断不保证）

- 耳机页自动结束，原版菜单可见、可点，不靠跳过/伪造 OnLoadingFinished；
- 新档/难度可操作，进入第 1 章；移动、转向与输入可见关联；
- 内屏 source 2853×2007/1.42152 与视口/逆输入保持；翻盖/外屏按比、黑边阴性；
- 同一 exact 版再做外屏 Play（2034×1398）、同 PID 折返、暂停继续。

## 边界

- 非 Simulator、device、`cpu-aot-strict` 不安装；显式 env 也不生效。
- 不改 AOT/签名/IPA/SE3；不改正常 present/readback/分辨率/GPU；不伪造输入。
- 未验证：真实探针日志、父层状态、是否进入菜单/第1章；当前只是待审候选。
