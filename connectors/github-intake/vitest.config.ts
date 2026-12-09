import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    include: ["test/**/*.test.ts"],
    // The intake tests start a real board.
    testTimeout: 30_000,
    hookTimeout: 30_000,
  },
});
