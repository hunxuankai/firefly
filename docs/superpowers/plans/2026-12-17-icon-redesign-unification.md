# Firefly Icon Redesign & Cross-App Unification Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Redesign Firefly's brand icon (Faceted Lantern squircle) and transparent-background system tray icon (normal + retrying badge), build a deterministic single-source-of-truth SVG-to-asset generation pipeline, and unify every icon usage across the desktop shell, tray, window, React console, favicon, and READMEs.

**Architecture:** Three master SVGs in `assets/branding/` (`firefly-app.svg`, `firefly-tray.svg`, `firefly-tray-retrying.svg`) act as the sole editable source. A Node script (`scripts/generate-icons.mjs`) powered by `@resvg/resvg-js` rasterizes all Tauri PNGs/ICO and syncs frontend SVG/favicon assets. The Tauri Rust backend (`src-tauri/src/lib.rs`) embeds the transparent 64×64 tray icons, switches them reactively from existing `LiveStatusSnapshot` events, and explicitly attaches `default_window_icon()` when recreating the destroyed main window; the React UI extracts a shared `<BrandLogo />` component consuming the synced SVG asset.

**Tech Stack:** SVG, Node.js (ESM), `@resvg/resvg-js`, Rust + Tauri 2 (`tray-icon`, `image-png`), React 19 + TypeScript + Vite 6 + Vitest.

---

## File Structure

- **Create** `assets/branding/firefly-app.svg` — Master 512×512 app icon (Direction A: obsidian squircle + Faceted Lantern Firefly).
- **Create** `assets/branding/firefly-tray.svg` — Master 512×512 transparent-background tray icon (T1: enlarged vivid amber Firefly).
- **Create** `assets/branding/firefly-tray-retrying.svg` — Master 512×512 transparent-background retrying tray icon (T1 + bottom-right status badge).
- **Create** `scripts/generate-icons.mjs` — Deterministic generator producing all PNG/ICO/SVG outputs from `assets/branding/`.
- **Modify** `package.json` — Add `@resvg/resvg-js` devDependency and `"icons:generate"` script.
- **Overwrite / Create (generated)** `src-tauri/icons/{32x32.png,128x128.png,128x128@2x.png,icon.png,icon.ico,tray.png,tray-retrying.png}`.
- **Create (generated)** `ui/public/favicon.svg`, `ui/public/favicon-32x32.png`, `ui/src/assets/firefly-icon.svg`.
- **Modify** `src-tauri/src/lib.rs` — Embed `tray.png` & `tray-retrying.png`, add `TrayVisualState` + reactive tray icon updates, bind `default_window_icon()` on window recreation, add unit tests.
- **Modify** `ui/tsconfig.json` — Add `"vite/client"` to `compilerOptions.types` for static `.svg` asset imports.
- **Create** `ui/src/components/BrandLogo.tsx` — Reusable brand icon component with optional retrying indicator dot.
- **Create** `ui/src/__tests__/BrandLogo.test.tsx` — Vitest component tests for `BrandLogo`.
- **Modify** `ui/src/components/Layout.tsx` — Replace hardcoded sidebar `<svg>` with `<BrandLogo retryingCount={retryingCount} />`.
- **Modify** `ui/index.html` — Add `./favicon.svg` and `./favicon-32x32.png` `<link>` tags.
- **Modify** `README.md` & `README.zh-CN.md` — Add centered brand logo above title.
- **Modify** `.gitignore` — Ignore `.superpowers/`.

---

### Task 1: Master Branding SVGs & Automated Icon Generation Pipeline

**Files:**
- Create: `assets/branding/firefly-app.svg`
- Create: `assets/branding/firefly-tray.svg`
- Create: `assets/branding/firefly-tray-retrying.svg`
- Create: `scripts/generate-icons.mjs`
- Modify: `package.json`
- Generate: `src-tauri/icons/{32x32.png,128x128.png,128x128@2x.png,icon.png,icon.ico,tray.png,tray-retrying.png}`, `ui/public/favicon.svg`, `ui/public/favicon-32x32.png`, `ui/src/assets/firefly-icon.svg`

- [ ] **Step 1: Create `assets/branding/firefly-app.svg`**

```svg
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">
  <defs>
    <linearGradient id="ff-app-bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#1A2030"/>
      <stop offset="55%" stop-color="#111520"/>
      <stop offset="100%" stop-color="#090B10"/>
    </linearGradient>
    <linearGradient id="ff-app-rim" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#FDE68A" stop-opacity="0.38"/>
      <stop offset="45%" stop-color="#F59E0B" stop-opacity="0.10"/>
      <stop offset="100%" stop-color="#FBBF24" stop-opacity="0.28"/>
    </linearGradient>
    <radialGradient id="ff-app-aura" cx="50%" cy="56%" r="44%">
      <stop offset="0%" stop-color="#FBBF24" stop-opacity="0.42"/>
      <stop offset="55%" stop-color="#EA580C" stop-opacity="0.14"/>
      <stop offset="100%" stop-color="#EA580C" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="ff-app-wing-l" x1="15%" y1="10%" x2="90%" y2="90%">
      <stop offset="0%" stop-color="#FEF3C7"/>
      <stop offset="45%" stop-color="#FBBF24"/>
      <stop offset="100%" stop-color="#D97706"/>
    </linearGradient>
    <linearGradient id="ff-app-wing-r" x1="85%" y1="10%" x2="10%" y2="90%">
      <stop offset="0%" stop-color="#FEF3C7"/>
      <stop offset="45%" stop-color="#FBBF24"/>
      <stop offset="100%" stop-color="#D97706"/>
    </linearGradient>
    <linearGradient id="ff-app-tail" x1="50%" y1="0%" x2="50%" y2="100%">
      <stop offset="0%" stop-color="#FFFBEB"/>
      <stop offset="38%" stop-color="#FDE047"/>
      <stop offset="78%" stop-color="#F59E0B"/>
      <stop offset="100%" stop-color="#EA580C"/>
    </linearGradient>
    <linearGradient id="ff-app-core" x1="50%" y1="0%" x2="50%" y2="100%">
      <stop offset="0%" stop-color="#FFFFFF"/>
      <stop offset="60%" stop-color="#FEF08A"/>
      <stop offset="100%" stop-color="#FBBF24"/>
    </linearGradient>
  </defs>
  <rect x="20" y="20" width="472" height="472" rx="116" fill="url(#ff-app-bg)"/>
  <circle cx="256" cy="284" r="196" fill="url(#ff-app-aura)"/>
  <rect x="23" y="23" width="466" height="466" rx="113" fill="none" stroke="url(#ff-app-rim)" stroke-width="5"/>
  <path d="M 256 108 C 272 130, 276 154, 256 172 C 236 154, 240 130, 256 108 Z" fill="url(#ff-app-core)"/>
  <path d="M 238 206 C 206 146, 140 118, 92 134 C 76 139, 74 158, 86 176 C 118 222, 180 246, 232 238 Z" fill="url(#ff-app-wing-l)"/>
  <path d="M 232 212 C 204 166, 152 142, 106 148 C 134 188, 182 214, 228 224 Z" fill="#FFFBEB" opacity="0.35"/>
  <path d="M 274 206 C 306 146, 372 118, 420 134 C 436 139, 438 158, 426 176 C 394 222, 332 246, 280 238 Z" fill="url(#ff-app-wing-r)"/>
  <path d="M 280 212 C 308 166, 360 142, 406 148 C 378 188, 330 214, 284 224 Z" fill="#FFFBEB" opacity="0.35"/>
  <path d="M 256 218 C 288 218, 310 248, 308 290 C 305 342, 278 388, 256 404 C 234 388, 207 342, 204 290 C 202 248, 224 218, 256 218 Z" fill="url(#ff-app-tail)"/>
  <path d="M 256 244 C 275 244, 288 264, 286 294 C 284 326, 268 356, 256 368 C 244 356, 228 326, 226 294 C 224 264, 237 244, 256 244 Z" fill="url(#ff-app-core)"/>
</svg>
```

- [ ] **Step 2: Create `assets/branding/firefly-tray.svg`**

```svg
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">
  <defs>
    <linearGradient id="ff-tray-wing-l" x1="10%" y1="10%" x2="90%" y2="90%">
      <stop offset="0%" stop-color="#FDE047"/>
      <stop offset="48%" stop-color="#F59E0B"/>
      <stop offset="100%" stop-color="#D97706"/>
    </linearGradient>
    <linearGradient id="ff-tray-wing-r" x1="90%" y1="10%" x2="10%" y2="90%">
      <stop offset="0%" stop-color="#FDE047"/>
      <stop offset="48%" stop-color="#F59E0B"/>
      <stop offset="100%" stop-color="#D97706"/>
    </linearGradient>
    <linearGradient id="ff-tray-tail" x1="50%" y1="0%" x2="50%" y2="100%">
      <stop offset="0%" stop-color="#FEF08A"/>
      <stop offset="42%" stop-color="#F59E0B"/>
      <stop offset="100%" stop-color="#C2410C"/>
    </linearGradient>
    <linearGradient id="ff-tray-core" x1="50%" y1="0%" x2="50%" y2="100%">
      <stop offset="0%" stop-color="#FFFBEB"/>
      <stop offset="65%" stop-color="#FDE047"/>
      <stop offset="100%" stop-color="#F59E0B"/>
    </linearGradient>
  </defs>
  <g transform="translate(256 256) scale(1.28) translate(-256 -256)">
    <path d="M 256 106 C 273 129, 277 154, 256 173 C 235 154, 239 129, 256 106 Z" fill="#F59E0B" stroke="#B45309" stroke-width="6" stroke-linejoin="round"/>
    <path d="M 238 206 C 206 146, 140 118, 92 134 C 76 139, 74 158, 86 176 C 118 222, 180 246, 232 238 Z" fill="url(#ff-tray-wing-l)" stroke="#B45309" stroke-width="6" stroke-linejoin="round"/>
    <path d="M 274 206 C 306 146, 372 118, 420 134 C 436 139, 438 158, 426 176 C 394 222, 332 246, 280 238 Z" fill="url(#ff-tray-wing-r)" stroke="#B45309" stroke-width="6" stroke-linejoin="round"/>
    <path d="M 256 218 C 290 218, 312 248, 310 292 C 307 344, 279 390, 256 406 C 233 390, 205 344, 202 292 C 200 248, 222 218, 256 218 Z" fill="url(#ff-tray-tail)" stroke="#B45309" stroke-width="6" stroke-linejoin="round"/>
    <path d="M 256 246 C 275 246, 287 266, 285 295 C 283 326, 268 355, 256 367 C 244 355, 229 326, 227 295 C 225 266, 237 246, 256 246 Z" fill="url(#ff-tray-core)"/>
  </g>
</svg>
```

- [ ] **Step 3: Create `assets/branding/firefly-tray-retrying.svg`**

```svg
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">
  <defs>
    <linearGradient id="ff-tray-r-wing-l" x1="10%" y1="10%" x2="90%" y2="90%">
      <stop offset="0%" stop-color="#FDE047"/>
      <stop offset="48%" stop-color="#F59E0B"/>
      <stop offset="100%" stop-color="#D97706"/>
    </linearGradient>
    <linearGradient id="ff-tray-r-wing-r" x1="90%" y1="10%" x2="10%" y2="90%">
      <stop offset="0%" stop-color="#FDE047"/>
      <stop offset="48%" stop-color="#F59E0B"/>
      <stop offset="100%" stop-color="#D97706"/>
    </linearGradient>
    <linearGradient id="ff-tray-r-tail" x1="50%" y1="0%" x2="50%" y2="100%">
      <stop offset="0%" stop-color="#FEF08A"/>
      <stop offset="42%" stop-color="#F59E0B"/>
      <stop offset="100%" stop-color="#C2410C"/>
    </linearGradient>
    <linearGradient id="ff-tray-r-core" x1="50%" y1="0%" x2="50%" y2="100%">
      <stop offset="0%" stop-color="#FFFBEB"/>
      <stop offset="65%" stop-color="#FDE047"/>
      <stop offset="100%" stop-color="#F59E0B"/>
    </linearGradient>
  </defs>
  <g transform="translate(256 256) scale(1.28) translate(-256 -256)">
    <path d="M 256 106 C 273 129, 277 154, 256 173 C 235 154, 239 129, 256 106 Z" fill="#F59E0B" stroke="#B45309" stroke-width="6" stroke-linejoin="round"/>
    <path d="M 238 206 C 206 146, 140 118, 92 134 C 76 139, 74 158, 86 176 C 118 222, 180 246, 232 238 Z" fill="url(#ff-tray-r-wing-l)" stroke="#B45309" stroke-width="6" stroke-linejoin="round"/>
    <path d="M 274 206 C 306 146, 372 118, 420 134 C 436 139, 438 158, 426 176 C 394 222, 332 246, 280 238 Z" fill="url(#ff-tray-r-wing-r)" stroke="#B45309" stroke-width="6" stroke-linejoin="round"/>
    <path d="M 256 218 C 290 218, 312 248, 310 292 C 307 344, 279 390, 256 406 C 233 390, 205 344, 202 292 C 200 248, 222 218, 256 218 Z" fill="url(#ff-tray-r-tail)" stroke="#B45309" stroke-width="6" stroke-linejoin="round"/>
    <path d="M 256 246 C 275 246, 287 266, 285 295 C 283 326, 268 355, 256 367 C 244 355, 229 326, 227 295 C 225 266, 237 246, 256 246 Z" fill="url(#ff-tray-r-core)"/>
  </g>
  <!-- Retrying status badge nestled cleanly in open bottom-right negative space -->
  <circle cx="412" cy="412" r="88" fill="#18181B" opacity="0.88"/>
  <circle cx="412" cy="412" r="66" fill="#EF4444"/>
  <circle cx="412" cy="412" r="24" fill="#FEF2F2"/>
</svg>
```

- [ ] **Step 4: Create `scripts/generate-icons.mjs`**

```js
import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { Resvg } from "@resvg/resvg-js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, "..");

const APP_SVG_PATH = path.join(ROOT, "assets", "branding", "firefly-app.svg");
const TRAY_SVG_PATH = path.join(ROOT, "assets", "branding", "firefly-tray.svg");
const TRAY_RETRY_SVG_PATH = path.join(
  ROOT,
  "assets",
  "branding",
  "firefly-tray-retrying.svg",
);

const TAURI_ICONS_DIR = path.join(ROOT, "src-tauri", "icons");
const UI_PUBLIC_DIR = path.join(ROOT, "ui", "public");
const UI_ASSETS_DIR = path.join(ROOT, "ui", "src", "assets");

/**
 * Rasterizes a square SVG buffer to a PNG Buffer of exact `size x size`.
 */
function renderPng(svgBuffer, size) {
  const resvg = new Resvg(svgBuffer, {
    fitTo: {
      mode: "width",
      value: size,
    },
    font: {
      loadSystemFonts: false,
    },
  });
  const rendered = resvg.render();
  if (rendered.width !== size || rendered.height !== size) {
    throw new Error(
      `Expected ${size}x${size} render, got ${rendered.width}x${rendered.height}`,
    );
  }
  return Buffer.from(rendered.asPng());
}

/**
 * Encodes an array of `{ size, png }` frames into a standard multi-size Windows ICO file
 * using PNG-compressed frames (supported by Windows Vista+ and Tauri/winresource).
 */
function encodeIco(frames) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0); // reserved
  header.writeUInt16LE(1, 2); // type: 1 = ICO
  header.writeUInt16LE(frames.length, 4);

  const dirEntries = [];
  let offset = 6 + frames.length * 16;

  for (const { size, png } of frames) {
    const entry = Buffer.alloc(16);
    entry.writeUInt8(size >= 256 ? 0 : size, 0); // width (0 means 256)
    entry.writeUInt8(size >= 256 ? 0 : size, 1); // height (0 means 256)
    entry.writeUInt8(0, 2); // color palette
    entry.writeUInt8(0, 3); // reserved
    entry.writeUInt16LE(1, 4); // color planes
    entry.writeUInt16LE(32, 6); // bits per pixel
    entry.writeUInt32LE(png.length, 8); // image data length
    entry.writeUInt32LE(offset, 12); // image data offset
    dirEntries.push(entry);
    offset += png.length;
  }

  return Buffer.concat([header, ...dirEntries, ...frames.map((f) => f.png)]);
}

async function main() {
  const [appSvg, traySvg, trayRetrySvg] = await Promise.all([
    readFile(APP_SVG_PATH),
    readFile(TRAY_SVG_PATH),
    readFile(TRAY_RETRY_SVG_PATH),
  ]);

  await Promise.all([
    mkdir(TAURI_ICONS_DIR, { recursive: true }),
    mkdir(UI_PUBLIC_DIR, { recursive: true }),
    mkdir(UI_ASSETS_DIR, { recursive: true }),
  ]);

  // 1. Tauri app PNGs
  const appPngTargets = [
    { file: "32x32.png", size: 32 },
    { file: "128x128.png", size: 128 },
    { file: "128x128@2x.png", size: 256 },
    { file: "icon.png", size: 512 },
  ];
  const pngBySize = new Map();
  for (const { file, size } of appPngTargets) {
    const png = renderPng(appSvg, size);
    pngBySize.set(size, png);
    await writeFile(path.join(TAURI_ICONS_DIR, file), png);
  }

  // 2. Multi-resolution Windows ICO (16, 32, 48, 64, 128, 256)
  const icoSizes = [16, 32, 48, 64, 128, 256];
  const icoFrames = icoSizes.map((size) => ({
    size,
    png: pngBySize.get(size) ?? renderPng(appSvg, size),
  }));
  const icoBuffer = encodeIco(icoFrames);
  await writeFile(path.join(TAURI_ICONS_DIR, "icon.ico"), icoBuffer);

  // 3. Transparent-background Tauri system tray icons (64x64 for 100%-400% DPI)
  await writeFile(path.join(TAURI_ICONS_DIR, "tray.png"), renderPng(traySvg, 64));
  await writeFile(
    path.join(TAURI_ICONS_DIR, "tray-retrying.png"),
    renderPng(trayRetrySvg, 64),
  );

  // 4. Frontend favicon & BrandLogo SVG synced directly from master app SVG
  await copyFile(APP_SVG_PATH, path.join(UI_PUBLIC_DIR, "favicon.svg"));
  await writeFile(
    path.join(UI_PUBLIC_DIR, "favicon-32x32.png"),
    pngBySize.get(32),
  );
  await copyFile(APP_SVG_PATH, path.join(UI_ASSETS_DIR, "firefly-icon.svg"));

  console.log("Generated Firefly icon assets successfully:");
  console.log("  - src-tauri/icons/{32x32,128x128,128x128@2x,icon}.png");
  console.log("  - src-tauri/icons/icon.ico (16, 32, 48, 64, 128, 256)");
  console.log("  - src-tauri/icons/{tray,tray-retrying}.png (64x64 transparent)");
  console.log("  - ui/public/{favicon.svg,favicon-32x32.png}");
  console.log("  - ui/src/assets/firefly-icon.svg");
}

main().catch((err) => {
  console.error("Failed to generate Firefly icons:", err);
  process.exit(1);
});
```

- [ ] **Step 5: Update root `package.json` to add `icons:generate` and `@resvg/resvg-js`**

Add `"icons:generate": "node scripts/generate-icons.mjs"` under `"scripts"`, and install `@resvg/resvg-js` as a workspace-root devDependency:

Run:
```bash
pnpm add -D -w @resvg/resvg-js
```
Expected: `@resvg/resvg-js` installs cleanly with prebuilt Windows binary and updates `package.json` + `pnpm-lock.yaml`.

- [ ] **Step 6: Run `pnpm icons:generate` and verify all outputs**

Run:
```bash
pnpm icons:generate
```
Expected: Prints all 5 output lines with exit code 0.

Run verification script to assert exact dimensions, ICO sizes, and transparent tray corners:
```bash
python -c "
from PIL import Image

checks = {
    'src-tauri/icons/32x32.png': (32, 32),
    'src-tauri/icons/128x128.png': (128, 128),
    'src-tauri/icons/128x128@2x.png': (256, 256),
    'src-tauri/icons/icon.png': (512, 512),
    'src-tauri/icons/tray.png': (64, 64),
    'src-tauri/icons/tray-retrying.png': (64, 64),
    'ui/public/favicon-32x32.png': (32, 32),
}
for path, expected in checks.items():
    im = Image.open(path)
    assert im.size == expected, f'{path}: {im.size} != {expected}'
    assert im.mode == 'RGBA', f'{path}: mode {im.mode}'

for tray in ['src-tauri/icons/tray.png', 'src-tauri/icons/tray-retrying.png']:
    im = Image.open(tray)
    for x, y in [(0, 0), (63, 0), (0, 63), (63, 63)]:
        assert im.getpixel((x, y))[3] == 0, f'{tray} corner ({x},{y}) not transparent'

ico = Image.open('src-tauri/icons/icon.ico')
expected_ico = {(16, 16), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)}
assert ico.info.get('sizes') == expected_ico, f'ICO sizes mismatch: {ico.info.get(\"sizes\")}'
print('ALL ICON ASSETS VERIFIED OK')
"
```
Expected: `ALL ICON ASSETS VERIFIED OK`

- [ ] **Step 7: Commit master SVGs, generator script, and generated assets**

```bash
git add assets/branding scripts/generate-icons.mjs package.json pnpm-lock.yaml src-tauri/icons ui/public ui/src/assets/firefly-icon.svg
git commit -m "feat(branding): redesign Firefly icon assets and add SVG generator pipeline"
```

---

### Task 2: Tauri Desktop Shell — Dual-State Transparent Tray Icon & Window Icon Binding

**Files:**
- Modify: `src-tauri/src/lib.rs`
- Test: `src-tauri/src/lib.rs` (`mod tests`)

- [ ] **Step 1: Write failing unit tests in `src-tauri/src/lib.rs`**

Add these tests inside `#[cfg(test)] mod tests` in `src-tauri/src/lib.rs`:

```rust
    #[test]
    fn tray_visual_state_tracks_retrying_requests() {
        let idle = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 0,
            retrying_count: 0,
            requests: Vec::new(),
        };
        assert_eq!(tray_visual_state(&idle), TrayVisualState::Normal);

        let streaming = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 2,
            retrying_count: 0,
            requests: Vec::new(),
        };
        assert_eq!(tray_visual_state(&streaming), TrayVisualState::Normal);

        let retrying = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 2,
            retrying_count: 1,
            requests: Vec::new(),
        };
        assert_eq!(tray_visual_state(&retrying), TrayVisualState::Retrying);
    }

    #[test]
    fn embedded_tray_icons_decode_as_64x64_rgba() {
        let normal = load_tray_icon(TrayVisualState::Normal).expect("decode normal tray icon");
        assert_eq!(normal.width(), 64);
        assert_eq!(normal.height(), 64);

        let retrying =
            load_tray_icon(TrayVisualState::Retrying).expect("decode retrying tray icon");
        assert_eq!(retrying.width(), 64);
        assert_eq!(retrying.height(), 64);
        assert_ne!(normal.rgba(), retrying.rgba());
    }
```

- [ ] **Step 2: Run tests to verify failure**

Run:
```bash
cargo test --manifest-path src-tauri/Cargo.toml
```
Expected: FAIL to compile because `TrayVisualState`, `tray_visual_state`, and `load_tray_icon` do not exist yet.

- [ ] **Step 3: Implement transparent dual-state tray icon + recreated window icon in `src-tauri/src/lib.rs`**

1. Replace line 38:
```rust
const TRAY_ICON_NORMAL_PNG: &[u8] = include_bytes!("../icons/tray.png");
const TRAY_ICON_RETRYING_PNG: &[u8] = include_bytes!("../icons/tray-retrying.png");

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

2. Update `open_or_focus_main_window` to attach `app.default_window_icon()` cleanly before `.build()`:
```rust
    tracing::info!("recreating main WebView window on demand");
    let make_builder = || {
        WebviewWindowBuilder::new(
            app,
            MAIN_WINDOW_LABEL,
            WebviewUrl::App("index.html".into()),
        )
        .title(WINDOW_TITLE)
        .inner_size(WINDOW_WIDTH, WINDOW_HEIGHT)
        .min_inner_size(WINDOW_MIN_WIDTH, WINDOW_MIN_HEIGHT)
        .resizable(true)
        .center()
    };

    let builder = match app.default_window_icon().cloned() {
        Some(icon) => match make_builder().icon(icon) {
            Ok(with_icon) => with_icon,
            Err(err) => {
                tracing::warn!(error = %err, "failed to set default icon on recreated main window");
                make_builder()
            }
        },
        None => make_builder(),
    };

    match builder.build() {
```

3. Update `setup_tray` line 252 to use `load_tray_icon(TrayVisualState::Normal)?`.

4. Update `spawn_tray_tooltip_task` so it tracks both `last_tooltip` and `last_visual_state`, updating the tray icon only when `TrayVisualState` transitions:
```rust
        let initial = live.status_snapshot();
        let mut has_active = initial.active_count > 0;
        let mut last_tooltip = format_tray_tooltip(&initial, &proxy_host, proxy_port);
        let mut last_visual_state = TrayVisualState::Normal;

        let update_tray = |snapshot: &LiveStatusSnapshot,
                           last_tip: &mut String,
                           last_state: &mut TrayVisualState| {
            let next_tip = format_tray_tooltip(snapshot, &proxy_host, proxy_port);
            let next_state = tray_visual_state(snapshot);
            if *last_tip == next_tip && *last_state == next_state {
                return;
            }
            if let Some(tray) = app_handle.tray_by_id(TRAY_ID) {
                if *last_tip != next_tip {
                    if let Err(err) = tray.set_tooltip(Some(next_tip.as_str())) {
                        tracing::debug!(error = %err, "failed to update tray tooltip");
                    }
                    *last_tip = next_tip;
                }
                if *last_state != next_state {
                    match load_tray_icon(next_state) {
                        Ok(icon) => {
                            if let Err(err) = tray.set_icon(Some(icon)) {
                                tracing::debug!(error = %err, "failed to update tray icon");
                            } else {
                                *last_state = next_state;
                            }
                        }
                        Err(err) => {
                            tracing::debug!(error = %err, "failed to decode tray icon");
                        }
                    }
                }
            }
        };

        // Sync initial state in case a request is already active/retrying on startup.
        update_tray(&initial, &mut last_tooltip, &mut last_visual_state);
```
(Update the three `update_tooltip(...)` call sites in the loop to call `update_tray(&snapshot, &mut last_tooltip, &mut last_visual_state)`.)

- [ ] **Step 4: Run Rust tests and production-feature check**

Run:
```bash
cargo test --manifest-path src-tauri/Cargo.toml
cargo check --manifest-path src-tauri/Cargo.toml --features custom-protocol
```
Expected: All unit tests pass (including both new tests) and `cargo check` succeeds cleanly with zero warnings.

- [ ] **Step 5: Commit desktop shell updates**

```bash
git add src-tauri/src/lib.rs
git commit -m "feat(desktop): use transparent dual-state tray icon and bind recreated window icon"
```

---

### Task 3: Frontend Console — `<BrandLogo />`, Sidebar Unification, and Favicon

**Files:**
- Modify: `ui/tsconfig.json`
- Create: `ui/src/components/BrandLogo.tsx`
- Create: `ui/src/__tests__/BrandLogo.test.tsx`
- Modify: `ui/src/components/Layout.tsx:60-85`
- Modify: `ui/index.html`

- [ ] **Step 1: Add `"vite/client"` to `ui/tsconfig.json`**

Update `compilerOptions.types` in `ui/tsconfig.json`:
```json
    "types": ["vite/client", "vitest/globals", "@testing-library/jest-dom"]
```

- [ ] **Step 2: Write failing test `ui/src/__tests__/BrandLogo.test.tsx`**

```tsx
import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { BrandLogo } from "../components/BrandLogo";

describe("BrandLogo", () => {
  it("renders the unified Firefly SVG icon without retrying indicator by default", () => {
    render(<BrandLogo />);

    const img = screen.getByRole("img", { name: "Firefly 萤火" });
    expect(img).toBeInTheDocument();
    expect(img).toHaveAttribute("src");
    expect(screen.queryByTitle(/正在自动重试/)).not.toBeInTheDocument();
  });

  it("renders the retrying status indicator when retryingCount is greater than zero", () => {
    render(<BrandLogo retryingCount={2} />);

    const badge = screen.getByTitle("当前有 2 个请求正在自动重试");
    expect(badge).toBeInTheDocument();
  });
});
```

- [ ] **Step 3: Run Vitest to confirm the new test fails**

Run:
```bash
pnpm test:ui
```
Expected: FAIL because `../components/BrandLogo` does not exist yet.

- [ ] **Step 4: Create `ui/src/components/BrandLogo.tsx`**

```tsx
import fireflyIconUrl from "../assets/firefly-icon.svg";

export interface BrandLogoProps {
  size?: "sm" | "md" | "lg";
  retryingCount?: number;
  className?: string;
}

const SIZE_CLASSES: Record<NonNullable<BrandLogoProps["size"]>, string> = {
  sm: "h-6 w-6",
  md: "h-8 w-8",
  lg: "h-12 w-12",
};

export function BrandLogo({
  size = "md",
  retryingCount = 0,
  className = "",
}: BrandLogoProps) {
  return (
    <div
      className={`relative inline-flex shrink-0 items-center justify-center ${SIZE_CLASSES[size]} ${className}`.trim()}
    >
      <img
        src={fireflyIconUrl}
        alt="Firefly 萤火"
        draggable={false}
        className="h-full w-full select-none drop-shadow-[0_2px_10px_rgba(245,158,11,0.28)]"
      />
      {retryingCount > 0 && (
        <span
          className="firefly-glow-dot absolute -top-0.5 -right-0.5 h-2.5 w-2.5 rounded-full bg-amber-400 ring-2 ring-white dark:ring-[#10131a]"
          title={`当前有 ${retryingCount} 个请求正在自动重试`}
        />
      )}
    </div>
  );
}
```

- [ ] **Step 5: Replace the hardcoded sidebar SVG in `ui/src/components/Layout.tsx`**

Import `BrandLogo` at the top of `ui/src/components/Layout.tsx`:
```tsx
import { BrandLogo } from "./BrandLogo";
```
Replace lines 61–83 (the `<div className="relative flex h-8 w-8 ...">` block containing the old hardcoded `<svg>` and glow dot) with:
```tsx
          <BrandLogo retryingCount={retryingCount} />
```

- [ ] **Step 6: Add unified favicon links to `ui/index.html`**

Update `<head>` in `ui/index.html`:
```html
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <link rel="icon" type="image/svg+xml" href="./favicon.svg" />
    <link rel="icon" type="image/png" sizes="32x32" href="./favicon-32x32.png" />
    <title>萤火 · Firefly 桌面控制台</title>
  </head>
```

- [ ] **Step 7: Run frontend tests and production build**

Run:
```bash
pnpm test:ui
pnpm build:ui
```
Expected: All Vitest tests pass (including `BrandLogo.test.tsx`), `tsc --noEmit` passes with zero errors, Vite builds `ui/dist`, and both `ui/dist/favicon.svg` and `ui/dist/favicon-32x32.png` exist.

- [ ] **Step 8: Commit frontend unification**

```bash
git add ui/tsconfig.json ui/src/components/BrandLogo.tsx ui/src/__tests__/BrandLogo.test.tsx ui/src/components/Layout.tsx ui/index.html
git commit -m "feat(ui): unify sidebar BrandLogo and favicon with redesigned Firefly icon"
```

---

### Task 4: README Brand Logos & `.gitignore` Hygiene

**Files:**
- Modify: `README.md:1-6`
- Modify: `README.zh-CN.md:1-6`
- Modify: `.gitignore`

- [ ] **Step 1: Add centered logo to `README.md`**

Update lines 1–5 of `README.md`:
```markdown
<div align="center">

<img src="assets/branding/firefly-app.svg" width="88" height="88" alt="Firefly Logo" />

# Firefly (萤火)
```

- [ ] **Step 2: Add centered logo to `README.zh-CN.md`**

Update lines 1–5 of `README.zh-CN.md`:
```markdown
<div align="center">

<img src="assets/branding/firefly-app.svg" width="88" height="88" alt="Firefly Logo" />

# Firefly（萤火）
```

- [ ] **Step 3: Ignore `.superpowers/` in `.gitignore`**

Append `.superpowers/` to `.gitignore`.

- [ ] **Step 4: Commit documentation and `.gitignore` updates**

```bash
git add README.md README.zh-CN.md .gitignore
git commit -m "docs: display unified Firefly logo in READMEs and ignore .superpowers"
```

---

### Task 5: End-to-End Verification & Visual Audit

**Files:**
- Verify: `src-tauri/icons/{icon.png,32x32.png,tray.png,tray-retrying.png}`

- [ ] **Step 1: Verify idempotent regeneration and full test/build suite**

Run:
```bash
pnpm icons:generate
pnpm test:ui
pnpm build:ui
cargo test --manifest-path src-tauri/Cargo.toml
cargo check --manifest-path src-tauri/Cargo.toml --features custom-protocol
```
Expected: Every command exits 0 and `git status` reports clean working tree (no untracked or modified generated files after re-running `pnpm icons:generate`).

- [ ] **Step 2: Visual audit of rendered raster outputs**

Use the `Read` tool on:
- `src-tauri/icons/icon.png`
- `src-tauri/icons/32x32.png`
- `src-tauri/icons/tray.png`
- `src-tauri/icons/tray-retrying.png`

Verify crisp edges, accurate warm amber gradients, obsidian squircle on app icons, clean transparent background on tray icons, and legible bottom-right retrying badge on `tray-retrying.png`.
