import { defineConfig, type UserConfig } from "vite";
import react from "@vitejs/plugin-react";
import { asterFolderPreview } from "./vite-folder-preview";
import { asterLanguages } from "./vite-languages";

const host = process.env.TAURI_DEV_HOST;

/** The phone companion's page (`vite build --mode companion`): built apart from Aster and served by Aster itself. */
const companion: UserConfig = {
  root: "src/companion",
  publicDir: false,
  plugins: [react()],
  build: {
    outDir: "../../dist-companion",
    emptyOutDir: true,
    // The page's Content-Security-Policy allows files of its own only, no data: addresses.
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    target: ["chrome107", "safari16", "firefox104"],
  },
};

export default defineConfig(({ mode }) => mode === "companion" ? companion : {
  plugins: [react(), asterFolderPreview(), asterLanguages()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: "ws", host, port: 1421 } : undefined,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    target: "chrome120",
  },
});
