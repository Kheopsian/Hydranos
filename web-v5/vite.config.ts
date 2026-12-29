import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vite";

// `bun run dev` sends the API calls to a running daemon.
const daemon = process.env.HYDRANOS_URL ?? "http://127.0.0.1:8199";

export default defineConfig({
  plugins: [tailwindcss()],
  // Relative addresses: the same build works at /v5/ today and at / later.
  base: "./",
  build: {
    target: "es2022",
    // The content security policy refuses data: addresses for scripts and
    // fonts, so every asset stays a file.
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
  },
  server: {
    proxy: { "/api": { target: daemon }, "/health": { target: daemon } },
  },
  test: { include: ["test/**/*.test.ts"] },
} as Parameters<typeof defineConfig>[0]);
