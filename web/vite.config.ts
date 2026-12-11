import { defineConfig } from "vite";

// The board serves the build at /ui (design decision 13), under a strict
// Content Security Policy: no inline script or style, nothing from another
// origin. So nothing is inlined into index.html or as a data: URL.
export default defineConfig({
  base: "/ui/",
  build: {
    outDir: "dist",
    emptyOutDir: true,
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    sourcemap: false,
    target: "es2022",
  },
  server: {
    // `npm run dev` against a board on its default address: the API routes
    // go to the board, so the session cookie stays same-origin.
    proxy: Object.fromEntries(
      ["/session", "/inbox", "/tasks", "/policies", "/workers", "/metrics", "/leases", "/transcripts", "/health"].map(
        (route) => [route, { target: process.env.BOARD_URL ?? "http://127.0.0.1:7700" }],
      ),
    ),
  },
});
