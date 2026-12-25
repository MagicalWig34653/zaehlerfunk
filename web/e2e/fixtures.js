const { test: base, expect } = require("@playwright/test");
const { spawn } = require("child_process");

const PASSWORD = "nur-ein-test";

// A fresh device with invented meters per test.
const test = base.extend({
  seed: ["two", { option: true }],
  server: async ({ seed }, use) => {
    const child = spawn("cargo", ["test", "-q", "--locked", "--lib", "preview_server", "--", "--ignored", "--nocapture"], {
      cwd: `${__dirname}/../../core`,
      env: { ...process.env, PREVIEW: "1", SEED: seed },
      stdio: ["pipe", "pipe", "inherit"],
    });
    const port = await new Promise((resolve, reject) => {
      let out = "";
      child.stdout.on("data", (d) => {
        const found = (out += d).match(/PORT (\d+)/);
        if (found) resolve(found[1]);
      });
      child.on("exit", (code) => reject(new Error(`preview server ended: ${code}`)));
    });
    await use(`http://127.0.0.1:${port}`);
    child.stdin.end();
  },
  baseURL: async ({ server }, use) => use(server),
});

// Chooses the password and opens the page logged in.
async function signIn(page, hash = "") {
  await page.request.post("/api/setup", { data: { password: PASSWORD } });
  await page.goto("/" + hash);
  await expect(page.locator("#app")).toBeVisible();
}

module.exports = { test, expect, signIn, PASSWORD };
