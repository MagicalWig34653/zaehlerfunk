// Pictures of every view for review, written to shots/ (uploaded by CI).
const { test, expect, signIn, PASSWORD } = require("./fixtures");

const sizes = { phone: { width: 390, height: 844 }, desktop: { width: 1280, height: 860 } };

for (const [size, viewport] of Object.entries(sizes)) {
  for (const colorScheme of ["light", "dark"]) {
    test.describe(`${size} ${colorScheme}`, () => {
      test.use({ viewport, colorScheme });
      // From the top, or the sticky header lands in the middle of a full-page picture.
      const shot = async (page, name) => {
        await page.evaluate(() => scrollTo(0, 0));
        await page.screenshot({ path: `${__dirname}/shots/${size}-${colorScheme}-${name}.png`, fullPage: true });
      };
      // The address names the view; a reload renders it from scratch.
      const view = async (page, hash) => {
        await page.goto("/" + hash);
        await page.reload();
        await expect(page.locator(hash ? "main h2" : "#list .row").first()).toBeVisible();
      };

      test.describe("without meters", () => {
        test.use({ seed: "empty" });
        test("setup and empty list", async ({ page }) => {
          await page.goto("/");
          await expect(page.locator("#gate")).toBeVisible();
          await shot(page, "setup");
          await signIn(page);
          await expect(page.locator("#list")).toContainText("Noch keine gehört");
          await shot(page, "empty");
        });
      });

      test("filled views", async ({ page }) => {
        await signIn(page);
        await view(page, "");
        await shot(page, "list");
        await view(page, "#99999901");
        await shot(page, "meter");
        await page.locator("main").getByRole("button", { name: "Schlüssel entfernen" }).click();
        await page.screenshot({ path: `${__dirname}/shots/${size}-${colorScheme}-remove-key.png` });
        await view(page, "#99999902");
        await shot(page, "meter-without-key");
        await view(page, "#bulk");
        await page.getByRole("textbox", { name: "Liste der Schlüssel" }).fill("99999901 000102030405060708090A0B0C0D0E0F\n99999903 0001020304");
        await shot(page, "bulk");
        await view(page, "#settings");
        await expect(page.getByLabel("Meine Zähler an Home Assistant senden")).toBeVisible();
        await page.getByLabel("Meine Zähler an Home Assistant senden").check();
        await shot(page, "settings");
        await page.getByLabel("Bisheriges Passwort").fill(PASSWORD);
        await page.getByLabel("Neues Passwort (mindestens 8 Zeichen)").fill("neues-passwort");
        await page.getByLabel("Neues Passwort wiederholen").fill("neues-pasword");
        await page.getByRole("button", { name: "Passwort ändern" }).click();
        await shot(page, "error-password");
        await page.request.post("/api/meters/99999901", { data: { name: "Wasserzaehlerkuechenanschlussx" } });
        await page.setViewportSize({ width: size === "phone" ? 320 : viewport.width, height: viewport.height });
        await view(page, "#99999901");
        await shot(page, "long-name");
      });

      test("errors and loading", async ({ page }) => {
        await signIn(page);
        await page.route("**/api/mqtt", (route) => route.abort());
        await view(page, "#settings");
        await expect(page.getByRole("button", { name: "Erneut versuchen" })).toBeVisible();
        await shot(page, "error-settings");
        await view(page, "#99999901");
        await page.route("**/api/meters", (route) => route.abort());
        await expect(page.locator("#offline")).toBeVisible({ timeout: 10000 });
        await shot(page, "error-offline");
        await page.unroute("**/api/meters");
        await page.route("**/api/meters", () => {});
        await page.reload();
        await expect(page.locator("#list .skeleton").first()).toBeVisible();
        await shot(page, "loading");
      });
    });
  }
}
