# R7 Duo PreGameFromStartup / Loader 最小只读诊断

父链：`e526879` → `77d4a5e` → `f77d34e`。本候选只用于 **iOS Simulator**
（`target_os=ios`、`target_abi=sim`、非 `cpu-aot-strict`），默认关闭；
不是修复，不声称已进入第 1 章。

## 先更正分类

f77 的 133 条 Headphone 更新显示：parent `index=1/count=2`，child vtable
`0xa86e68`；frame60 起 state1，frame69 timer=1000，frame511 timer=45200；
全部 hold 时 child `gate38=1/gate39=0`。f77 没有 draw 日志，是因为挂的是
`PreMenuFromStartupSplash` 的 draw 点，没有命中实际类；不能据此推 PreMenu。

独立 Win 空档首启对照已确认：

```text
ShowSoftGate 0x2b5ed0
  -> Settings::GotProfileActive false 0x2b5f94
  -> StartNewGameWithDifficulty 0xab18
  -> LoadLevel flags=2 0xab60
  -> PreGameFromStartup
```

PreGameFromStartup 在 `0x264520` 构造耳机，并在 `0x264654` 把最后一个
child 的 `+0x38` 写 1；PreGameFromMenu 同一路径在 `0x2642ac`。所以
child gate38=1 是该真实类的预期初始化，不是 f77 探针错；需要等 loader
完成回调把 child gate39 置 1。PreMenuFromStartup 则在 `0x2649d4` 直接给
临时 child 调 slot+0x14，不是本路径。

`LayerSplash::OnLoadingFinished 0x263074`：

- 取 parent 当前 child，调 child vtable+0x14；Headphone 是 `0x265D54`，
  只置 child `+0x39=1`；
- 然后置 parent `+0x38=1`；
- parent child 切换 `0x263274` 以 parent `+0x38` 调新 child vtable+0x10
  （Headphone `0x265D4C`），覆盖新 child gate39。早通知/晚切 child 的时序
  也必须在本轮日志中核对。

当前 f77 只看到 child gate38=1/gate39=0，说明 loader 完成通知没有到达
Headphone child。`splash-update` 的 `accumulated_timer`（有符号）是
`+0x2C` 的已累计值，`timer_field` 是同一字段原始位；它不是 frame delta。
下一步必须定位 cache 更新、cache 完成、LoadTaskGameWorld 完成还是
ILoadingWaiter 回调。

## 真实 loader 链

```text
LoadLevel flags=2
  -> PreGameFromStartup (LayerSplash parent)
  -> LoadTaskCache (Application+0x634)
  -> LayerLoadingGameWorld::OnEvent 0xd458c
       IsCacheTaskFinished 0x3b34: task+0x28
       start LoadTaskGameWorld 0xd4710
       task+0x5d set -> ILoadingWaiter callback 0xd4744
  -> LayerSplash::OnLoadingFinished 0x263074 -> child +0x39
```

`LayerLoadingGameWorld::OnDraw 0xd4768` 在真实 draw 开头调用
`CacheTaskUpdateRender 0x8748`；后者调 `LoadTaskCache::Update 0xEE998`。
`Update` 用 render 进度，只有 >0.9 才在 `0xEE9F0` 写 `cache+0x28`。
所以要分开：

1. loader layer draw / cache update 没执行；
2. cache update 执行但 worker 没完成；
3. cache 完成但 `LayerLoadingGameWorld::OnEvent` 没看到/没启动下一步；
4. LoadTaskGameWorld 的 `+0x5d` 未置位；
5. `+0x5d` 已置位但 ILoadingWaiter 回调未到；
6. 回调已到但 parent/child gate 时序又覆盖 gate39。

## 探针（默认关，现有 env）

```text
TOUCHHLE_DS_SPLASH_TRACE=1
```

在 f77 的 splash 探针上增加只读 loader 附读；安装前仍核对原 ARM 字：

| 用途 | site | 原指令 | 复放 |
|---|---|---|---|
| LayerSplash parent vtable | `0x2631C8` 既有点 | — | 只附读 parent `[+0]` |
| PreGameFromStartup 真正 Draw | `0x2643B8` | `MOV r1,r4` | `r1=r4` |
| PreGameFromMenu 真正 Draw | `0x26400C` | `MOV r1,r4` | `r1=r4` |
| Loader draw 后 | `0xD4784` | `LDR r0,[r5,#0x34]` | **required typed** `task` |
| CacheTaskFinished 为真 | `0xD4598` | `LDR r0,[r4,#0x34]` | **required typed** `task` |
| LoadTaskGameWorld flag | `0xD4718` | `LDRB r0,[r0,#0x5D]` | **required typed u8**，零扩展 |
| Waiter callback 前 | `0xD473C` | `LDR r4,[r0]` | **required typed** waiter vtable |
| Cache update 入口 | `0xEE9A0` | `MOV r5,r0` | `r5=task` |
| Cache progress >0.9 | `0xEE9D4` | `MOV r1,#0x3F800000` | `r1=1.0f bits` |
| Cache worker 入口 | `0xEBF1C` | `ADD r5,sp,#0xB0` | `r5=sp+0xB0` |

所有附加读取用 fallible + `missing` bitmask；**loader draw 的 task、
CacheTaskFinished 的 task、`+0x5D` flag、callback 的 waiter vtable 是
required load**，必须用 typed `Mem::read` 后再回放，缺读不得用 0/0x5f
继续。既有 splash state/index required load 同样如此。新增点只读；不改
cache/task/loader/waiter/gate；只回放原指令目标寄存器和 PC，flags 不改。
cache 完成/ready/callback/worker 只记首次；loader/cache 采样沿用
`Sampler`（前两条、状态变化、稳定 1000ms）。

`0xD473C` 的 r0 是 loader+0x1c 取出的 **ILoadingWaiter 对象**，不是
shared_ptr；原 `LDR r4,[r0]` 得到对象 vtable（required typed），随后
`0xD4740` 的 `LDR r4,[r4]` 才是 callback target，只作为附读并在日志
`callback_target` 记录，missing 时不替代 required 值。

`cache-update` 附读 `task+0x1C` 的 f32 进度（`0x47B024 GetProgress` 原确定），
日志 `progress=`，便于区分 0/缓慢/接近 0.9；不再只看 `finished28=0`。

2f 真 Duo 已显示：PID38700，cache-worker 入口 task `0x3014df90`；152 个
cache-update 到 frame529，progress=0/finished=0；loader-draw 的 `+0x34=0`；
无 cache-complete/ready/loader-task/callback，耳机保持 hold。原
`LoadTaskCache::Run` 唯一直接 SetProgress 在 `0xEE8FC`（0x3F733333≈0.95），
位于扫描几十项资源后临近尾部，故 progress=0 **不能**断言第一项资源未动，
更不能推为 NSDate/网络阻塞。

因此从既有低频 cache-update 读取记录到的 worker 线程：

- `cache-worker` 入口保存任务地址和 `env.current_thread`；
- cache-update 通过已有采样节流且任务地址匹配后，才读取 `env.threads[tid].active`、`blocked_by`、
  `guest_context.regs[PC/LR]`（当前线程才用 `env.cpu`）；
- 不 swap、不切线程、不改调度；日志 `worker=tid=... active=...
  saved=... pc=... lr=... block=...`。

## 一次运行预期

```text
[DSsplash] kind=layer-update frame=... layer_vtable=0xa86f98 ...
[DSsplash] kind=loader-draw frame=... loader=... task=... task_flag5d=0 ...
[DSsplash] kind=cache-worker frame=... thread=... task=... finished28=0 ...
[DSsplash] kind=loader-phase frame=... site=... phase=image2d-first-return task=... thread=... elapsed_ms=... progress=...
[DSsplash] kind=cache-update frame=... task=... finished28=0 progress=0.123456 ... worker=tid=... active=... saved=... pc=... lr=... block=...
[DSsplash] kind=cache-complete frame=... task=... finished28=0 progress=...
[DSsplash] kind=cache-ready frame=... loader=... task=...
[DSsplash] kind=loader-task frame=... task_flag5d=1 ...
[DSsplash] kind=loader-callback frame=... waiter=... waiter_vtable=... callback_target=...
```

parent vtable 用来区分 `PreGameFromStartup`/`PreGameFromMenu`（以及是否
仍是 PreMenu）；不以静态名字假定。

分流：

- 无 `loader-draw` / `cache-update`：loader layer draw 未执行，cache 渲染
  更新没有被驱动；
- 有 `cache-update`、无 `cache-worker`：cache worker 未启动；
- 有 worker、无 `cache-complete`：progress 未过 0.9，worker/资源实际卡住；
- 有 complete、无 `cache-ready`：`LayerLoadingGameWorld::OnEvent` 没看到
  cache finished，或事件未到；
- 有 ready、无 `loader-task flag5d=1`：LoadTaskGameWorld 未完成；
- 有 flag5d=1、无 `loader-callback`：ILoadingWaiter 缺失/未回调；
- 有 callback、但 Headphone 后续 gate39 仍 0：parent OnLoadingFinished
  或 child 切换时序问题。

**不写 gate38/39、不跳过 Splash、不改时间/画幅/source lock/GPU/分辨率。**

## 进入第 1 章的可操作判据（本诊断不保证）

耳机页由真实 loader 完成回调自然结束；原版菜单出现且可点；真实操作选
难度；进入 CHAPTER_01 后移动、转向与输入可见关联；内屏 2853×2007/1.42152
和视口/逆输入保持；翻盖/外屏按比、黑边阴性并验证正/负触控；同一 exact 版
外屏 Play、同 PID 折返、暂停继续。未达成前不称可玩。

## 边界

- 非 Simulator、device、strict 不安装；显式 env 也不生效。
- 不改 AOT/签名/IPA/SE3；不改正常 present/readback；不写 loader/gate；
  不伪造 OnLoadingFinished；不自动过关。
- 未验证：本轮 loader 探针日志、真实完成路径、菜单与第 1 章；Mac 仅由
  指定协调会话操作。

## 007dee LoadTaskCache::Run phase-return anchors

The 007dee samples show tid 7 active with 119 distinct worker PCs and only one
temporary Mutex(2); they prove the worker is executing resource parsing and is
not pinned to one PC, but they do not identify a completed top-level resource
phase. Add seven one-shot phase-return anchors, each at the instruction after
the first call of a known stage. They are not per-vertex or per-frame hooks.

| phase | site | original word | first call completed |
|---|---|---|---|
| image2d-first-return | `0xEC0C0` | `E59D10D0` | `ModelCache::LoadImage2D` |
| sound-fsb-first-return | `0xECEBC` | `E59D1270` | `SoundManager::LoadFSB` |
| subtitle-first-return | `0xED3D4` | `E59D1330` | `SubtitleData::Load` |
| cache-node-first-return | `0xED5C0` | `E59D1370` | `ModelCache::CachePreloadNode` |
| cache-image-first-return | `0xEE05C` | `E59D1510` | `ModelCache::CachePreloadImage2D` |
| particle-first-return | `0xEE5F8` | `E59D1610` | `GameObjectParticleSystem::CacheSystem` |
| cache-node-last-return | `0xEDEEC` | `E59D14D0` | twelfth `CachePreloadNode` (`fx_linegun_mine_detonate.m3g`) |
| set-progress-0.95 | `0xEE900` | `E5DA0050` | `Task::SetProgress(0.95)` returned |

The first CachePreloadNode return is labelled `slasher.m3g`; the added last
return labels the twelfth model `fx_linegun_mine_detonate.m3g`, so the first
return is not mistaken for all twelve model preloads.

Attribution is checked against this Run frame, not just a bit: replay the
original LDR/LDRB, then safely read `[sp+0x18]` (the `this` stored by the
0xEBF10 prologue). Mark `phase_seen` and log only when
`(run_this, current_thread) == (cache_worker_task, cache_worker_tid)`; missing
or mismatching data leaves the phase unmarked. The log includes `thread=`.

Each anchor uses a required typed game-memory load and replays only the
original target register and PC. It logs once per process:
`kind=loader-phase phase=... elapsed_ms=... progress=...`, where elapsed time is
measured from the sampled cache-worker entry, not guest time. No clock, thread,
task, progress, gate, loader, input, resolution or splash value is changed.

## 007dee3 long-run world-task gate branch

The 007dee3 long run now proves the cache path finished, but not the world task:

- frame1193 `cache-complete progress=0.95`, frame1194 `cache-ready`;
- `loader-draw` binds task `0x3047A640`, yet `task_flag5d=0` through frame2147;
- 953 loader-task lines have no callback and gate39 stays 0, while world
  textures and chapter hooks continue;
- the original Run code explains the fork exactly:

```text
0xD324C  BL LayerGameWorld::LoadLevel
0xD3250  LDRB r0,[r4,#0x5C]   ; InitHud completion
0xD3254  CMP r0,#0
0xD3258  BNE 0xD3260
0xD325C  B 0xD325C            ; one-time read, then unconditional self-loop
0xD3260  ...                  ; success path
0xD3488  STRB r0=1,[r5,#0x5C] ; InitHud write
0xD3B58  UpdateRender -> renderer handoff, progress
0xD3BA4  STRB r0=1,[r5,#0x5D] ; completion flag
```

`+0x5C` is the InitHud gate read once after LoadLevel; `+0x5D` is the later
UpdateRender completion flag. They are not interchangeable. The new diagnostic
does not write either field.

### Six one-shot anchors

The first four establish that the bound object is the real LoadTaskGameWorld
and how far Run gets; the last two establish HUD and renderer completion.

| phase | site | original word | purpose |
|---|---|---|---|
| world-run-entry | `0xD3064` | `E1A04000` | `this` in r0; record task, thread, vtable |
| runwithrenderer1-return | `0xD311C` | `E59D0058` | first RunWithRenderer returned |
| runwithrenderer2-return | `0xD31AC` | `E59D0068` | second RunWithRenderer returned |
| loadlevel-return | `0xD3250` | `E5D4005C` | LoadLevel returned; live `+0x5C` |
| hud-init-returned-prestore | `0xD3484` | `E3A00001` | original MOV before InitHud store |
| renderer-completion-prestore | `0xD3BA0` | `E3A00001` | original MOV before `+0x5D=1` |

Expected vtable is `0xA7C4E8`; the log prints raw `vtable` and `vtable_ok`.
Each site replays only the original register/PC, with required typed reads for
the LDR/LDRB. Memory and scheduler are unchanged.

The existing loader-task sample is now one-second throttled by the live task,
and when its task equals the world task it adds the saved worker
`pc/lr/active/block`. No per-frame 953-line repetition. There is no self-loop
breakpoint; the world PC sample shows whether it is at `0xD325C`.

### Logs

```text
[DSsplash] kind=world-run-entry ... task=0x... thread=... vtable=... vtable_ok=...
[DSsplash] kind=world-phase ... phase=runwithrenderer1-return ... thread=... world_tid=...
[DSsplash] kind=world-phase ... phase=runwithrenderer2-return ...
[DSsplash] kind=world-phase ... phase=loadlevel-return ... flag5c=... flag5d=... ...
[DSsplash] kind=world-phase ... phase=init-hud-will-write ... flag5c=...
[DSsplash] kind=world-phase ... phase=update-render-success ... progress=...
[DSsplash] kind=loader-task ... task_vtable=... task_flag5d=... world=tid=... pc=... lr=... block=...
```

### Decision

- Wrong vtable or `world-run-entry` absent: the bound object is not the real
  LoadTaskGameWorld Run; do not touch the flag.
- Both RunWithRenderer returns and LoadLevel return, `flag5c=0`, world PC at
  `0xD325C`: original self-loop is the blocker. If InitHud later writes `+5C=1`
  while the worker remains at `0xD325C`, a narrow re-read/scheduler fix is
  justified; if it never writes, continue at the original HUD entry path.
- `update-render-success` appears but `task_flag5d` remains 0: inspect the
  original store/task identity; do not set the field.
- If the world worker executes other PCs, follow those PCs instead of assuming
  the self-loop.

### Review corrections and DynamicText fork

- `0xD311C` and `0xD31AC` are in the same Run frame: `0xD3064 MOV r4,r0`
  and both calls are made with r0=r4, and the callee preserves r4. Use
  `regs[4]` for both, require the saved world tid, and do not borrow another
  thread's ID through a task=0 fallback.
- `0xD3484` is before the `+0x5C` store, so its label is
  `hud-init-returned-prestore`, not success. `0xD3BA0` is before the `+0x5D`
  store, so its label is `renderer-completion-prestore`. Neither substitutes
  for an actual renderer entry/wait observation.
- Add a throttled `world-renderer-entry` at `0xD3B64` (`MOV r5,r0`) to prove
  UpdateRender is actually entered, independent of the later completion store.
- Other-thread HUD/UpdateRender calls are legitimate, but still require the
  live task and vtable `0xA7C4E8`; the worker-only Run stages additionally
  require `current_thread == world_tid`.

The most important second fork is `DynamicTextData::IsValid`:

```text
0xD30B0  BL DynamicTextData::IsValid
0xD30B4  CMP r0,#0
0xD30B8  BEQ 0xD31E8        ; skip both RunWithRenderer calls
```

The new `0xD30B8` anchor replays only the conditional branch: it reads APSR Z
and r0, then selects `0xD31E8` or `0xD30BC`; it never rewrites flags. Its
`valid=0` log means both RunWithRenderer calls are skipped, and the later
`+0x5C`/`+0x5D` path cannot be assumed to have run. The constant `0xA7C510`
shows the second callback is `0xD33F4` InitHud, so this fork must be observed
before blaming HUD or setting any flag.

The long-run tail still shows `Apply specular mask` at frame2147. That is not
evidence of a permanent self-loop; the saved worker PC sample is the deciding
evidence. Renderer completion/prestore is not evidence that UpdateRender was
entered or waited.

