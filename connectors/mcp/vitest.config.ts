import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    include: ["test/**/*.test.ts"],
    // The tool tests start a real board, and the stdio test builds the server first.
    testTimeout: 30_000,
    hookTimeout: 60_000,
  },
});
