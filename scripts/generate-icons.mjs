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

function encodeIco(frames) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(frames.length, 4);

  const dirEntries = [];
  let offset = 6 + frames.length * 16;

  for (const { size, png } of frames) {
    const entry = Buffer.alloc(16);
    entry.writeUInt8(size >= 256 ? 0 : size, 0);
    entry.writeUInt8(size >= 256 ? 0 : size, 1);
    entry.writeUInt8(0, 2);
    entry.writeUInt8(0, 3);
    entry.writeUInt16LE(1, 4);
    entry.writeUInt16LE(32, 6);
    entry.writeUInt32LE(png.length, 8);
    entry.writeUInt32LE(offset, 12);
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

  const icoSizes = [16, 32, 48, 64, 128, 256];
  const icoFrames = icoSizes.map((size) => ({
    size,
    png: pngBySize.get(size) ?? renderPng(appSvg, size),
  }));
  const icoBuffer = encodeIco(icoFrames);
  await writeFile(path.join(TAURI_ICONS_DIR, "icon.ico"), icoBuffer);

  await writeFile(path.join(TAURI_ICONS_DIR, "tray.png"), renderPng(traySvg, 64));
  await writeFile(
    path.join(TAURI_ICONS_DIR, "tray-retrying.png"),
    renderPng(trayRetrySvg, 64),
  );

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
