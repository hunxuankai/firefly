# Firefly (萤火) 图标重设计与全端统一规格文档

- **Date**: 2026-12-17
- **Status**: Approved for Planning
- **Scope**: 品牌主图标重设计、透明底系统托盘图标（含重试态徽标）、单一真相源（Single Source of Truth）自动构建流水线，以及软件内与文档中所有图标使用位置的全面统一。

---

## 1. 背景与目标

当前 Firefly（萤火）在视觉识别与图标资产管理上存在明显割裂：

1. **视觉不统一**：桌面端 `src-tauri/icons/*` 使用旧版暗棕底模糊光晕萤火虫，而前端侧边栏 `ui/src/components/Layout.tsx` 使用另一套硬编码的琥珀渐变底线条 `<svg>`。
2. **小尺寸清晰度不足**：旧版桌面/托盘图标依赖大范围径向渐变光晕且带有方形暗底，在 16×16px Windows 系统托盘中主体偏小且边缘发糊。
3. **关键位置缺失**：
   - `ui/index.html` 缺少网页/开发模式 Favicon。
   - `src-tauri/src/lib.rs` 在轻量托盘模式下销毁并按需重建主窗口（`open_or_focus_main_window`）时未显式绑定默认窗口图标。
   - 系统托盘图标始终为静态图标，未像控制台侧边栏一样在请求重试时给出视觉反馈。
   - `README.md` 与 `README.zh-CN.md` 顶部缺少统一品牌 Logo。

**核心目标**：建立以纯矢量 SVG 为单一真相源的图标资产体系，使用自动化脚本一键生成并同步全平台全部衍生资源，并统一桌面应用、系统托盘、窗口、前端侧边栏、Favicon 及 README 中的图标呈现。

---

## 2. 视觉设计规范

### 2.1 品牌主图标：方案 A（棱光萤火 · Faceted Lantern）

用于桌面快捷方式、安装包、任务栏应用图标、窗口标题栏、侧边栏 BrandLogo、网页 Favicon 与 README 顶栏。

- **画布与安全区**：`512×512` 视图框，外轮廓圆角矩形 `x=20, y=20, width=472, height=472, rx=116`（约 22.7% 圆角比例，兼容 Windows/macOS/Linux 及网页圆角观感）。
- **底色与质感**：
  - 对角深曜石渐变 `#1A2030` → `#111520` → `#090B10`（与控制台深色界面 `#10131a` / `#0c0e12` 保持一致）。
  - 中心偏下叠加柔和琥珀环境光晕（`#FBBF24` 42% → `#EA580C` 14% → 0%），衬托暗夜微光氛围。
  - 内边缘 5px 细金渐变描边（`#FDE68A` 38% → `#F59E0B` 10% → `#FBBF24` 28%），保证深色任务栏和浅色界面边缘均锐利清晰。
- **萤火虫核心几何骨架**（完全轴对称，硬朗矢量轮廓）：
  - **顶冠光核**：水滴形菱尖（`y: 108..172`），明亮白金渐变 `#FFFBEB → #FDE047 → #F59E0B`。
  - **左右棱面光翼**：向上外展的空气动力学飞翼（`x: 74..238` 与镜像 `274..438`），使用暖白金到深琥珀线性渐变（`#FEF3C7 → #FBBF24 → #D97706`），叠加 35% 不透明度内侧高光棱面，呈现折纸/棱光质感。
  - **灯笼尾核**：饱满倒水滴尾腹（`y: 218..404`），外层暖金至赤橙渐变（`#FFFBEB → #FDE047 → #F59E0B → #EA580C`），内嵌炽亮核心层（`#FFFFFF → #FEF08A → #FBBF24`）。

### 2.2 系统托盘图标：T1（纯琥珀全彩透明底）

参照原生系统托盘应用（如 CC Switch）体验，去除方形底色，仅保留透明背景的萤火虫几何主体：

- **正常态（`firefly-tray.svg`）**：
  - 透明背景，复用方案 A 的同一萤火虫几何骨架并绕中心等比放大 `1.28×` 铺满 `512×512` 画布，最大化 16×16px 托盘格子内的视觉面积。
  - 配色采用略高饱和度的暖金至深琥珀渐变（`#FDE047 → #F59E0B → #C2410C`），搭配 6px 极细暖棕描边（`#B45309`，`stroke-linejoin="round"`），确保**单套资源同时在深色与浅色 Windows 任务栏上清晰可读**，既不发白消失也不显沉重。
- **重试态（`firefly-tray-retrying.svg`）**：
  - 在正常态透明底托盘图标的基础上，于右下角开放负空间（`cx=412, cy=412`）叠加醒目状态徽标：暗色描边隔离环（`r=88`, `#18181B`, opacity `0.88`）+ 鲜红高亮主圆（`r=66`, `#EF4444`）+ 中心微亮点（`r=24`, `#FEF2F2`）。
  - 选择右下角放置，完全避开上方展翼轮廓，在 16px 缩放下依然轮廓分明、一眼识别“正在重试”。

---

## 3. 单一真相源与自动化构建体系

### 3.1 源文件目录

新增 `assets/branding/` 作为唯一可编辑的图标源文件目录：

- `assets/branding/firefly-app.svg`
- `assets/branding/firefly-tray.svg`
- `assets/branding/firefly-tray-retrying.svg`

### 3.2 生成脚本与产物映射

新增 `scripts/generate-icons.mjs`（根目录 `package.json` 新增 `"icons:generate": "node scripts/generate-icons.mjs"`），使用根目录 `devDependencies` 中的 `@resvg/resvg-js` 进行纯本地确定性光栅化，并内置标准多分辨率 ICO（PNG-in-ICO）编码器，不依赖系统级 ImageMagick / Python / Inkscape。

完整产物映射表：

| 源文件 | 目标产物 | 尺寸 / 格式 | 用途 |
| :--- | :--- | :--- | :--- |
| `assets/branding/firefly-app.svg` | `src-tauri/icons/32x32.png` | 32×32 RGBA PNG | Tauri 桌面/窗口小尺寸图标 |
| `assets/branding/firefly-app.svg` | `src-tauri/icons/128x128.png` | 128×128 RGBA PNG | Tauri 桌面中尺寸图标 |
| `assets/branding/firefly-app.svg` | `src-tauri/icons/128x128@2x.png` | 256×256 RGBA PNG | Tauri 高分屏图标 |
| `assets/branding/firefly-app.svg` | `src-tauri/icons/icon.png` | 512×512 RGBA PNG | 主高分图标（从旧 256 升级为 512） |
| `assets/branding/firefly-app.svg` | `src-tauri/icons/icon.ico` | 多分辨率 ICO (`16, 32, 48, 64, 128, 256`) | Windows EXE 嵌入图标、安装包与任务栏 |
| `assets/branding/firefly-app.svg` | `ui/public/favicon.svg` | 原样复制 SVG | 现代浏览器 / 开发模式矢量 Favicon |
| `assets/branding/firefly-app.svg` | `ui/public/favicon-32x32.png` | 32×32 RGBA PNG | Favicon 光栅回退 |
| `assets/branding/firefly-app.svg` | `ui/src/assets/firefly-icon.svg` | 原样复制 SVG | 前端 `BrandLogo` 组件静态资源 |
| `assets/branding/firefly-tray.svg` | `src-tauri/icons/tray.png` | 64×64 RGBA 透明 PNG | Tauri 系统托盘正常态图标（适配 100%~400% DPI） |
| `assets/branding/firefly-tray-retrying.svg` | `src-tauri/icons/tray-retrying.png` | 64×64 RGBA 透明 PNG | Tauri 系统托盘重试态图标 |

> 说明：生成的 `src-tauri/icons/*`、`ui/public/favicon*` 与 `ui/src/assets/firefly-icon.svg` 均随仓库提交，保证 `cargo build` 与 `pnpm build:ui` 在无额外前置步骤的情况下直接可用；日后只需修改 `assets/branding/*.svg` 并运行 `pnpm icons:generate` 即可一键同步全端。

---

## 4. 软件各模块统一改造细节

### 4.1 桌面壳与系统托盘（`src-tauri/src/lib.rs`）

1. **嵌入双态透明底托盘图标**：
   - 替换原 `const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/32x32.png");` 为：
     - `const TRAY_ICON_NORMAL_PNG: &[u8] = include_bytes!("../icons/tray.png");`
     - `const TRAY_ICON_RETRYING_PNG: &[u8] = include_bytes!("../icons/tray-retrying.png");`
   - 提取纯函数 `TrayVisualState` 枚举（`Normal` / `Retrying`）：
     ```rust
     #[derive(Debug, Clone, Copy, PartialEq, Eq)]
     enum TrayVisualState {
         Normal,
         Retrying,
     }

     fn tray_visual_state(snapshot: &LiveStatusSnapshot) -> TrayVisualState {
         if snapshot.retrying_count > 0 {
             TrayVisualState::Retrying
         } else {
             TrayVisualState::Normal
         }
     }

     fn load_tray_icon(state: TrayVisualState) -> tauri::Result<Image<'static>> {
         let bytes = match state {
             TrayVisualState::Normal => TRAY_ICON_NORMAL_PNG,
             TrayVisualState::Retrying => TRAY_ICON_RETRYING_PNG,
         };
         Ok(Image::from_bytes(bytes)?.to_owned())
     }
     ```
2. **事件驱动动态切换托盘图标**：
   - 在现有 `spawn_tray_tooltip_task` 中同步维护 `last_visual_state: TrayVisualState`（初始为 `tray_visual_state(&initial)`，并在初始化托盘图标时使用相同逻辑，避免初始状态不一致）。
   - 每当收到 `LiveEvent` 或活跃态 2 秒刷新检查 `snapshot` 时，同时比较 `next_state != last_visual_state`：仅在状态真正发生切换（`Normal ↔ Retrying`）时调用 `tray.set_icon(Some(icon))`，零额外后台任务、零轮询开销。
   - 若 `load_tray_icon` 或 `tray.set_icon` 偶发失败，记录 `tracing::debug!` 日志而不中断状态循环（与现有 `tray.set_tooltip` 错误处理保持一致）。
3. **重建主窗口显式绑定统一图标**：
   - 在 `open_or_focus_main_window`（返回 `()`）中构造 `WebviewWindowBuilder` 时，若 `app.default_window_icon().cloned()` 存在，则调用 `builder.icon(icon)` 显式绑定窗口图标（若返回 `Err` 仅记录 `tracing::warn!` 并回退继续建窗，不阻塞窗口打开），确保轻量托盘模式销毁并重建窗口后，窗口标题栏与任务栏图标始终与首次启动一致。

### 4.2 前端控制台（`ui/`）

1. **统一品牌组件 `ui/src/components/BrandLogo.tsx`**：
   - 通过 Vite 静态导入 `import fireflyIconUrl from "../assets/firefly-icon.svg";`。
   - 提供清晰受控接口：
     ```tsx
     export interface BrandLogoProps {
       size?: "sm" | "md" | "lg"; // 默认 "md" (32x32)
       retryingCount?: number;
       className?: string;
     }
     ```
   - 渲染 `<img src={fireflyIconUrl} alt="Firefly 萤火" draggable={false} />`（规避内联 SVG 多实例渐变 ID 冲突，同时在开发模式、Vitest `jsdom`、Tauri `custom-protocol` 嵌入式构建下均稳定工作）。
   - 当 `retryingCount > 0` 时，在右上角叠加呼吸灯圆点（保留现有 `.firefly-glow-dot` 样式与 `title` 提示文案），与系统托盘重试状态呼应。
2. **更新 `ui/src/components/Layout.tsx`**：
   - 移除第 61–83 行硬编码的琥珀渐变底容器与旧 `<svg>`，直接替换为 `<BrandLogo retryingCount={retryingCount} />`。
3. **补充网页 Favicon（`ui/index.html`）**：
   - 在 `<head>` 中加入：
     ```html
     <link rel="icon" type="image/svg+xml" href="./favicon.svg" />
     <link rel="icon" type="image/png" sizes="32x32" href="./favicon-32x32.png" />
     ```
   - 使用 `./` 相对路径以兼容 `ui/vite.config.ts` 的 `base: "./"` 配置。

### 4.3 文档与仓库 hygiene

- **`README.md` 与 `README.zh-CN.md`**：在顶部 `<div align="center">` 区块 `# Firefly (萤火)` 标题上方加入：
  ```html
  <img src="assets/branding/firefly-app.svg" width="88" height="88" alt="Firefly Logo" />
  ```
- **`.gitignore`**：追加 `.superpowers/`，忽略头脑风暴临时产物。

---

## 5. 测试与验收标准

1. **图标生成脚本验证**：
   - 执行 `pnpm icons:generate` 无报错，所有 10 个目标产物成功生成且文件非空。
   - 校验 PNG 尺寸与 RGBA 透明通道：`tray.png` 与 `tray-retrying.png` 为 `64×64` 且四角像素完全透明（alpha = 0）；`icon.png` 为 `512×512`；`icon.ico` 包含 `{16, 32, 48, 64, 128, 256}` 六档尺寸。
   - 视觉回看生成的 `icon.png`、`32x32.png`、`tray.png`、`tray-retrying.png` 确认渲染无渐变丢失或锯齿异常。
2. **Rust 桌面端测试与编译**：
   - `cargo test --manifest-path src-tauri/Cargo.toml` 全部通过，包含新增单测：
     - `tray_visual_state` 对空态、流式活跃态、重试态的判定断言；
     - `load_tray_icon(TrayVisualState::Normal)` 与 `load_tray_icon(TrayVisualState::Retrying)` 解码成功且尺寸为 `64×64`。
   - `cargo check --manifest-path src-tauri/Cargo.toml --features custom-protocol` 编译通过（确保 `tauri-build` 对新 `icon.ico` 与全部 `icons/*.png` 校验通过）。
3. **前端测试与构建**：
   - 新增 `ui/src/__tests__/BrandLogo.test.tsx`，覆盖默认渲染、`retryingCount === 0` 不显示重试徽标、`retryingCount > 0` 显示带提示文本的重试徽标。
   - `pnpm test:ui` 与 `pnpm build:ui` 全部通过，且 `ui/dist` 中存在 `favicon.svg` 与 `favicon-32x32.png`。
