# ExplorerBlankUp（双击空白返回上级）

一个轻巧、原生、零运行时依赖的 Windows Rust 工具：在涉及文件夹交互的窗口中，**双击文件列表空白处 → 返回上一级目录**；双击文件或文件夹仍按系统默认方式打开，不影响任何原有操作。

---

## 覆盖场景

1. **Windows 资源管理器**（`CabinetWClass` / `ExploreWClass`）
   - 支持 Windows 10 / 11 多标签页、普通视图、分组视图（如“下载”）、空文件夹提示区、网络共享及内置 `.zip` 浏览。
   - 自动排除分组标题（`UIGroupHeader`）、顶部标签栏（`ListView`）、列头排序、导航窗格、地址栏与滚动条，避免误触发。
2. **系统“打开 / 保存 / 另存为 / 选择文件夹”对话框**（`#32770`）
   - 覆盖各类软件调用的现代 `IFileDialog` 与传统公共文件对话框。
   - 通过 UI Automation 定位 `UpBand` 内启用的向上按钮并调用 `Invoke()`；同时追踪对话框地址栏 `ToolbarWindow32`（控件 ID `1001`）路径，防止双击进入子目录后因标题不变而弹回。
3. **常见压缩与文件管理软件**（可通过配置开关）
   - 适配 `7-Zip`（`7zFM.exe`，定位 `AutomationId="1002"` 向上按钮）以及 `WinRAR`、`Bandizip`、`好压` 等文件列表空白区。

---

## 技术特性

- **单文件纯原生 Rust**：基于官方 `windows` crate 编译，无外部运行时依赖，体积约 403 KB。
- **双线程无阻塞架构**：
  - 主线程负责 `WH_MOUSE_LL` 低级鼠标钩子与系统托盘菜单，毫秒级放行点击事件，不卡顿鼠标；
  - 独立 MTA COM 工作线程常驻复用 `IUIAutomation` 实例，通过内存信道与 `PostMessageW` 返回判定结论，零磁盘轮询。
- **双重防“进去又弹回”机制**：
  - 第一下按下即异步发起 UIA 预检（命中文件/文件夹项时直接放弃后续动作）；
  - 第二下前后比对窗口标题或 `#32770` 地址栏真实路径快照，目录已切换则跳过。
- **细节完善**：
  - `Per-Monitor DPI v2` 感知，兼容多屏异构缩放；
  - 首/次点击拖拽阈值过滤（框选不误触发）、对齐系统双击时间与距离、触发后冷却（吃掉三连击）；
  - 单实例互斥锁，支持托盘右键“重载配置”热生效。
- **UIPI 与开机自启说明**：
  - 托盘“开机自启”会优先创建一个最高权限（`HighestAvailable`）的登录计划任务（无 UAC 弹窗、关闭电池限制与 72 小时超时），从而同时兼容普通权限与以管理员权限运行的软件所弹出的文件对话框；若当前为非管理员运行，则自动回退到启动文件夹快捷方式。

---

## 下载与使用

1. 前往 [Releases](https://github.com/blooflyrich/ExplorerBlankUp/releases) 下载最新的 `ExplorerBlankUp.exe`，放到任意目录直接运行即可。
2. 首次运行会在同目录生成 `ExplorerBlankUp.ini`（目录不可写时日志会回退到 `%TEMP%`）。
3. 右键系统托盘文件夹图标可进行以下操作：
   - **启用**（也可双击托盘图标快速暂停/恢复）
   - **开机自启**
   - **重载配置**（修改 `.ini` 后热生效，无需重启）
   - **打开配置文件** / **查看日志** / **打开所在文件夹**
   - **检查更新 (vX.Y.Z)**（仅手动点击时通过系统 WinHTTP 请求 GitHub Releases，经 SHA-256 校验后无黑框原地替换重启，不带浏览器下载标记，不再触发 SmartScreen）
   - **退出**

### 配置项说明（`ExplorerBlankUp.ini`）

```ini
[ExplorerBlankUp]
SettleMs=0
CooldownMs=180
DragPx=4
DoubleClickMs=0
SupportExplorer=1
SupportFileDialog=1
SupportArchiveManagers=1
LogEnabled=1
```

| 配置项 | 默认值 | 说明 |
| --- | --- | --- |
| `SettleMs` | `0` | 判定为空白后等待复核目录变化的毫秒数；慢盘/网络盘可设 `25~90` |
| `CooldownMs` | `180` | 触发后忽略后续点击的毫秒数（过滤三连击与多余点击） |
| `DragPx` | `4` | 允许的最大点击位移（像素），超过视为框选拖拽 |
| `DoubleClickMs` | `0` | `0` 表示跟随系统双击速度，也可指定固定毫秒数 |
| `SupportExplorer` | `1` | 是否启用 Windows 资源管理器支持 |
| `SupportFileDialog` | `1` | 是否启用系统打开/保存/选择文件夹对话框支持 |
| `SupportArchiveManagers` | `1` | 是否启用常见压缩/文件管理软件支持 |
| `LogEnabled` | `1` | 是否记录运行日志到 `ExplorerBlankUp.log`（自动限制大小） |

---

## 从源码构建

环境要求：Windows x64 + Rust（MSVC 工具链）

```powershell
cargo build --release
```

编译产物位于 `target\release\ExplorerBlankUp.exe`。

---

## License

[MIT](LICENSE)
