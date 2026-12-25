const { defineConfig } = require("@playwright/test");

module.exports = defineConfig({
  testDir: ".",
  globalSetup: "./build.js",
  outputDir: "test-results",
  reporter: "list",
});
