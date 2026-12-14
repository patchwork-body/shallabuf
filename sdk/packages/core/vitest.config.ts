import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    // Every group and test, in a terminal or not: the test names read as the client's spec.
    reporters: ["tree"],
    coverage: {
      provider: "v8",
      include: ["src/**/*.ts"],
      // `src/protocol/` is generated from the Rust protocol crate.
      exclude: ["src/**/*.test.ts", "src/protocol/**"],
      reporter: ["text", "html"],
    },
    projects: [
      {
        test: {
          name: "unit",
          include: ["src/**/*.test.ts"],
        },
      },
      {
        test: {
          name: "e2e",
          include: ["tests/**/*.e2e.ts"],
          // The realtime service and its dependencies, in Docker, started once per run.
          globalSetup: ["tests/global-setup.ts"],
          // Starting the containers takes a while on a first run, when the images are pulled.
          hookTimeout: 180_000,
        },
      },
    ],
  },
});
