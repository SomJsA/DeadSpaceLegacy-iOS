# R7 iOS 运行期旋转 / 逻辑方向与宿主 SDL 分离

父：`ee1a7549064431c3c0e28f50a69f5b3ad49ab7e0`。
工单 `MACIOS-DSH-20261209-005`；设备由 Mac 固定 DSH 协调独占。

## 证据

`D:/DeadSpaceR6/report/r7-display-20261208/ios-r7/ee1a754-runtime-rotate-lock/mac-verify-005/fold-menu-touch/`
exact `ee1a754`，PID **8426**，`2026-12-09 12:22:39–12:25 +08:00`：

- `host-log.txt:26201–26212`：Play → guest callback/起 EA 和耳机 →
  `source-locked ... orientation=3 panel=2007x2853 drawable=2853x2007
  points=951x669 camera=1.42152`。
- `:26940`、`:27426`：`runtime-rotate-locked requested=LandscapeLeft
  current=Portrait source_orientation=Some(3)`。旧 guard 把逻辑方向冻结在
  Portrait，输出因此仍是 identity matrix。
- `:27532`：first present；`:29026–29031`：真物理翻盖 outer
  `destination=2034x1398 rect=1987x1398+23+0`，回内满幅 2853×2007。
- 整个 Play/真翻盖/回内过程没有旧 `set_fullscreen(True)` panic。
- 但 t20 EA 和 t120 耳机画面都相对系统状态栏侧转约 90°。对 t120 旋转
  +90° 后文字/耳机图标正向，而系统状态栏反向——说明旋转的是 guest 输出，
  不是宿主状态栏。

### 耳机页

- t20 是 EA logo；t120（约 2 分钟后）仍是耳机提示页，期间无自动前进：
  该页是等待用户操作的提示页，不是自动过场。
- 当前目录没有对耳机页的 tap 记录，也没有“原宽候选同页可点”的证据；
  不能断言已可点。旧 Portrait→identity 矩阵下，触点反变换与侧转画面不一致，
  即使有 tap 也不能作为可点证据。
- 修复后应让 Mac 用原宽页中心/原版坐标 tap 同一页；不需要新增宿主按钮，
  也不要把该页误当成黑边。

## 方向拆分

- **锁定的 guest source**：drawable 2853×2007、panel 2007×2853、
  aspect/camera 1.42152。`ios_display` 的 source/destination 语义不变；
  翻盖只更新 destination。
- **逻辑方向**：`Window.device_orientation` 决定唯一 `rotation_matrix()`，
  EAGL present 和 `window.rs` 触点 inverse 都用它。它不应由 source 宽高或
  90° 魔数直接改写，也不应反复切 SDL mode。
- **首个原版横屏请求**：exact guest request 是 `LandscapeLeft`；source scene
  orientation=3 只用于确认 **source 是横轴**。当 current 仍为 Portrait、
  source 已是横轴时，接受**这一次**逻辑方向切换：
  - 只更新 `device_orientation`；
  - 不调 `set_sdl2_orientation`/`set_fullscreen`；
  - 不改 source/FBO/aspect/camera；
  - 不重建窗口；
  - `rotation_matrix()`/触控 inverse 使用同一个枚举，因此输出和触点一致。
- 一旦 current 已是 landscape，后续请求（包括相反方向）记录
  `runtime-rotate-locked` 并忽略，避免 180 反复翻转。
- 没有在 `ios_display.rs::configure` 里硬塞一个 source-derived 方向：source
  orientation=3 对外屏/旧路径不能可靠区分 left/right 和初值；实际 first
  original landscape request 才是原始 1.3.34 的权威方向，且在 first present
  之前到达（本 log :26940 早于 :27532）。configure 仍只负责 source
  尺寸/scale/aspect/camera。非 R7 路径不经过该 guard。

## 唯一矩阵/纯测试

`rotation_matrix_for(DeviceOrientation)` 是唯一纯映射：
Portrait identity、UpsideDown π、LandscapeLeft -π/2、LandscapeRight +π/2。
`Window::rotation_matrix()`（含 `screen_flipped` 后）调用它；
`eagl::present_renderbuffer` 和 `window.rs:1615` 的 inverse 共用它。

`window.rs` 内测试覆盖：

- Portrait 轴 identity；
- LandscapeLeft 与 LandscapeRight 的 +x/+y 轴互补；
- inverse 对 left/right 都能把任何点还原；
- UpsideDown 是半转，不是横轴。

黑边仍由 `ios_display_policy::fit_rect` 的源 camera aspect 决定，方向变化
不改变 letterbox 阴性/无重建；非 R7 与其它平台的 `rotate_device` 全文不变。

## 预期日志

```text
[IOSDisplay] runtime-rotate-accept requested=LandscapeLeft current=Portrait
  source_orientation=Some(3) source=... drawable=2853x2007 ...
  destination=... action=logical-only-no-host-mode
[IOSDisplay] runtime-rotate-locked requested=LandscapeLeft current=LandscapeLeft
  ... action=keep-source-locked
[IOSDisplay] compose source_aspect=1.42152 ...
```

- 不应再出现该时刻的 `[SDL] uikit-display-mode phase=error` 或
  `set_fullscreen(True)` panic。
- 输出内容应正向；触控逆矩阵与输出同源。
- 物理翻盖仍只改 destination/黑边/输入。
- 若 Mac 在 t120 原宽页中心 tap 后仍无反应，保留 tap 坐标和该段 log；
  再判断是 guest 页面等待手势/准星还是输入坐标问题，不先改源 aspect。

## 未验证

最终候选尚未 Mac 实测；ObjC/SDL 编译、耳机页可点、内屏/翻盖/外屏回归仍需
协调会话。设备操作固定 Mac；不触 SE3。
