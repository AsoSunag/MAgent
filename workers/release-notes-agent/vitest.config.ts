import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    include: ["test/**/*.test.ts"],
    // The end-to-end tests start a real board and wait on 2-second leases.
    testTimeout: 30_000,
    hookTimeout: 30_000,
  },
});
