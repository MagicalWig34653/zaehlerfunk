const { test, expect, signIn, PASSWORD } = require("./fixtures");

const phone = { width: 390, height: 844 };
const KEY = "000102030405060708090A0B0C0D0E0F";
const LONG_NAME = "Wasserzaehlerkuechenanschlussx"; // 30 characters without a space
const save = (page) => page.getByRole("button", { name: "Speichern" });
const bulkField = (page) => page.getByRole("textbox", { name: "Liste der Schlüssel" });
const meterRow = (page, id) => page.locator(`#list .row`, { hasText: id });

// Signs in and gets to a view the way a person does.
async function openView(page, view) {
  await signIn(page);
  await go(page, view);
}
async function go(page, view) {
  if (view === "settings") await page.getByRole("button", { name: "Einstellungen" }).click();
  else if (view === "bulk") await page.getByRole("button", { name: "Mehrere Schlüssel eintragen" }).click();
  else await meterRow(page, view).click();
}

test("1: changing the password asks to repeat it and says what a forgotten one means", async ({ page }) => {
  await openView(page, "settings");
  const card = page.locator("form", { has: page.getByRole("heading", { name: "Passwort" }) });
  await expect(card).toContainText("Passwort vergessen?");
  await expect(card).toContainText("alle Schlüssel und Einstellungen gehen dabei verloren");
  await card.getByLabel("Bisheriges Passwort").fill(PASSWORD);
  await card.getByLabel("Neues Passwort (mindestens 8 Zeichen)").fill("neues-passwort");
  await card.getByLabel("Neues Passwort wiederholen").fill("neues-pasword");
  await card.getByRole("button", { name: "Passwort ändern" }).click();
  await expect(card).toContainText("Die beiden neuen Passwörter sind verschieden.");
  expect((await page.request.post("/api/login", { data: { password: PASSWORD } })).status()).toBe(200);
  await card.getByLabel("Neues Passwort wiederholen").fill("neues-passwort");
  await card.getByRole("button", { name: "Passwort ändern" }).click();
  await expect(card).toContainText("Geändert.");
});

test("1: the login page says what a forgotten password means", async ({ page }) => {
  await page.request.post("/api/setup", { data: { password: PASSWORD } });
  await page.context().clearCookies();
  await page.goto("/");
  await expect(page.locator("#gate")).toContainText("Passwort vergessen?");
});

for (const colorScheme of ["light", "dark"]) {
  test(`27: placeholders reach 4.5 to 1 (${colorScheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme });
    await openView(page, "settings");
    await page.getByLabel("Meine Zähler an Home Assistant senden").check();
    const ratios = await page.evaluate(() => {
      const rgb = (c) => c.match(/[\d.]+/g).map(Number);
      const light = (c) => {
        const [r, g, b] = rgb(c).map((v) => ((v /= 255) <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
        return 0.2126 * r + 0.7152 * g + 0.0722 * b;
      };
      return [...document.querySelectorAll("input[placeholder],textarea[placeholder]")].map((field) => {
        const [a, b] = [getComputedStyle(field, "::placeholder").color, getComputedStyle(field).backgroundColor].map(light);
        return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
      });
    });
    expect(ratios.length).toBeGreaterThan(0);
    for (const ratio of ratios) expect(ratio).toBeGreaterThanOrEqual(4.5);
  });
}

test("6, 7: the bulk entry names unread lines, keeps them and warns before replacing", async ({ page }) => {
  await openView(page, "bulk");
  const main = page.locator("main");
  await expect(main).toContainText("Home Assistant");
  const broken = "99999903 0001020304";
  await bulkField(page).fill(`Zählernummer;Schlüssel\n99999901;${KEY}\n99999902;${KEY}\n${broken}`);
  await expect(main).toContainText("2 Zähler erkannt");
  await expect(main).toContainText(`Zeile 4: ${broken}`);
  await expect(main).toContainText("Für 99999901 ist schon ein Schlüssel gespeichert");
  await page.getByRole("button", { name: "Ersetzen und übernehmen" }).click();
  await expect(main).toContainText("2 Schlüssel gespeichert.");
  await expect(bulkField(page)).toHaveValue(broken);
  await expect(main).toContainText(`Zeile 1: ${broken}`);
});

test("6: lines that could not be saved stay in the field", async ({ page }) => {
  await openView(page, "bulk");
  await page.route("**/api/meters/99999902", (route) => route.abort());
  await bulkField(page).fill(`99999900 ${KEY}\n99999902 ${KEY}`);
  await page.getByRole("button", { name: "Übernehmen" }).click();
  await expect(page.locator("main")).toContainText("Der Empfänger antwortet nicht.");
  await expect(bulkField(page)).toHaveValue(`99999902 ${KEY}`);
});

test("10: keyboard focus stays through refreshing and saving", async ({ page }) => {
  await signIn(page);
  const bulk = page.getByRole("button", { name: "Mehrere Schlüssel eintragen" });
  await bulk.focus();
  await page.waitForResponse("**/api/meters");
  await page.waitForTimeout(200);
  await expect(bulk).toBeFocused();

  const own = page.getByLabel("Das ist mein Zähler");
  await own.focus();
  await page.keyboard.press("Space");
  await page.waitForResponse("**/api/meters");
  await page.waitForTimeout(200);
  await expect(own).toBeFocused();

  await save(page).focus();
  await page.keyboard.press("Enter");
  await expect(page.locator("main")).toContainText("Gespeichert.");
  await expect(save(page)).toBeFocused();
});

test.describe("many devices", () => {
  test.use({ seed: "many" });

  test("8: back leads to the list, reload stays on the meter, the list keeps its place", async ({ page }) => {
    await page.setViewportSize(phone);
    await page.goto("about:blank");
    await signIn(page);
    const row = page.locator("#list .row").nth(30);
    await expect(row).toBeAttached();
    const id = (await row.locator("small").textContent()).slice(0, 8);
    await row.scrollIntoViewIfNeeded();
    const place = await page.evaluate(() => scrollY);
    expect(place).toBeGreaterThan(200);
    // Clicks without scrolling first.
    const open = () => row.evaluate((n) => n.click());

    await open();
    await expect(page.locator("#list")).toBeHidden();
    await page.reload();
    await expect(page.locator("main")).toContainText(`Nr. ${id}`);
    await page.goBack();
    await expect(page.locator("#list")).toBeVisible();
    expect(page.url()).not.toContain("about:blank");

    await page.evaluate((y) => scrollTo(0, y), place);
    await open();
    await page.getByRole("button", { name: "‹ Alle Zähler" }).click();
    await expect(page.locator("#list")).toBeVisible();
    await expect.poll(() => page.evaluate(() => scrollY)).toBe(place);
  });

  test("8: choosing a device far down the list keeps the list where it is", async ({ page }) => {
    await signIn(page);
    const last = page.locator("#list .row").last();
    await last.scrollIntoViewIfNeeded();
    const box = await last.boundingBox();
    await last.click();
    await page.waitForTimeout(200);
    expect((await last.boundingBox()).y).toBeCloseTo(box.y, 0);
  });
});

test("5: removing a key names the consequence, can be cancelled and survives a double click", async ({ page }) => {
  await openView(page, "99999901");
  const remove = page.locator("main").getByRole("button", { name: "Schlüssel entfernen" });
  const dialog = page.getByRole("dialog");
  const hasKey = async () => (await (await page.request.get("/api/meters")).json()).meters.find((m) => m.id === "99999901").key;

  await remove.click();
  await expect(dialog).toContainText("nicht mehr an Home Assistant");
  await expect(dialog.getByRole("button", { name: "Abbrechen" })).toBeFocused();
  await dialog.getByRole("button", { name: "Abbrechen" }).click();
  await expect(dialog).toBeHidden();

  await remove.dblclick();
  const box = await dialog.getByRole("button", { name: "Schlüssel entfernen" }).boundingBox();
  await page.mouse.dblclick(box.x + box.width / 2, box.y + box.height / 2);
  await page.waitForTimeout(300);
  expect(await hasKey()).toBe("ok");

  await page.waitForTimeout(500);
  await dialog.getByRole("button", { name: "Schlüssel entfernen" }).click();
  await expect(page.getByRole("textbox", { name: "Schlüssel" })).toBeVisible();
  expect(await hasKey()).toBe("none");
});

test("2: failing Home Assistant settings show a message with retry", async ({ page }) => {
  let broken = true;
  await page.route("**/api/mqtt", (route) => (broken ? route.abort() : route.continue()));
  await openView(page, "settings");
  await expect(page.locator("main")).toContainText("Die Einstellungen konnten nicht geladen werden.");
  const retry = page.getByRole("button", { name: "Erneut versuchen" });
  await expect(retry).toBeVisible();
  broken = false;
  await retry.click();
  await expect(page.getByLabel("Meine Zähler an Home Assistant senden")).toBeVisible();
  await expect(retry).toBeHidden();
});

// Everything that sticks out of the window or is cut off inside its own box.
const cutOff = (page) =>
  page.evaluate(() => {
    const out = [...document.querySelectorAll("body *")]
      .filter((n) => n.checkVisibility() && !n.closest("svg"))
      .filter((n) => n.getBoundingClientRect().right > innerWidth + 1 || (n.matches("h1,h2,h3,b,p,button,dd,dt,small") && n.scrollWidth > n.clientWidth + 1))
      .map((n) => `${n.tagName} ${n.textContent.slice(0, 40)}`);
    if (document.documentElement.scrollWidth > innerWidth) out.push("page scrolls sideways");
    return out;
  });

for (const width of [320, 195]) {
  test(`3, 4: nothing is cut off at ${width} px with a long name`, async ({ page }) => {
    await page.setViewportSize({ width, height: 700 });
    await signIn(page);
    await page.request.post("/api/meters/99999901", { data: { name: LONG_NAME } });
    for (const view of ["list", "99999901", "99999902", "bulk", "settings"]) {
      await page.goto("/");
      await page.reload();
      await expect(meterRow(page, "99999901")).toBeVisible();
      if (view !== "list") {
        await go(page, view);
        await expect(page.locator("main h2").first()).toBeVisible();
      }
      expect(await cutOff(page), view).toEqual([]);
    }
  });
}

test("9: placeholders in the shape of the content while loading", async ({ page }) => {
  let release;
  const held = new Promise((r) => (release = r));
  for (const path of ["session", "meters", "mqtt"]) {
    await page.route(`**/api/${path}`, async (route) => {
      await held;
      await route.continue();
    });
  }
  await page.request.post("/api/setup", { data: { password: PASSWORD } });
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Zählerfunk" })).toBeVisible();
  await expect(page.locator(".skeleton:visible").first()).toBeVisible();
  release();
  await expect(meterRow(page, "99999901")).toBeVisible();
  await expect(page.locator(".skeleton:visible")).toHaveCount(0);
});

// The control that had the focus disappears or gets disabled; the focus has to move on, not vanish.
test("10: focus stays after entering a key with Enter", async ({ page }) => {
  await openView(page, "99999902");
  await page.getByRole("textbox", { name: "Schlüssel" }).fill(KEY);
  await page.keyboard.press("Enter");
  await expect(page.locator("main").getByRole("button", { name: "Schlüssel entfernen" })).toBeFocused();
});

test("10: focus stays after the bulk entry", async ({ page }) => {
  await openView(page, "bulk");
  await bulkField(page).fill(`99999902 ${KEY}`);
  await page.getByRole("button", { name: "Übernehmen" }).focus();
  await page.keyboard.press("Enter");
  await expect(page.locator("main")).toContainText("1 Schlüssel gespeichert.");
  await expect(bulkField(page)).toBeFocused();
});

test("10: focus stays after a successful retry", async ({ page }) => {
  let broken = true;
  await page.route("**/api/mqtt", (route) => (broken ? route.abort() : route.continue()));
  await openView(page, "settings");
  const retry = page.getByRole("button", { name: "Erneut versuchen" });
  await retry.focus();
  broken = false;
  await page.keyboard.press("Enter");
  await expect(page.getByLabel("Meine Zähler an Home Assistant senden")).toBeFocused();
});

test("6: a number with two different keys and lines without digits are named", async ({ page }) => {
  await openView(page, "bulk");
  const other = "F".repeat(32);
  await bulkField(page).fill(`Zählernummer;Schlüssel\n99999902 ${KEY}\nKeller links\n99999902 ${other}`);
  const main = page.locator("main");
  await expect(main).toContainText("99999902 steht mit verschiedenen Schlüsseln in der Liste. Es gilt der letzte.");
  await expect(main).toContainText("Zeile 3: Keller links");
  await expect(main).not.toContainText("Zeile 1:");
  await page.getByRole("button", { name: "Übernehmen" }).click();
  await expect(bulkField(page)).toHaveValue("Keller links");
});

test.describe("after reload", () => {
  test.use({ seed: "many", viewport: phone });
  test("8: the list keeps its place across a reload", async ({ page }) => {
    await signIn(page);
    const row = page.locator("#list .row").nth(30);
    await row.scrollIntoViewIfNeeded();
    const place = await page.evaluate(() => scrollY);
    await page.reload();
    await expect.poll(() => page.evaluate(() => scrollY)).toBe(place);
    await row.evaluate((n) => n.click());
    await page.reload();
    await page.getByRole("button", { name: "‹ Alle Zähler" }).click();
    await expect.poll(() => page.evaluate(() => scrollY)).toBe(place);
  });
});

test("3: the reading is not broken inside the number on a very narrow screen", async ({ page }) => {
  await page.setViewportSize({ width: 195, height: 700 });
  await openView(page, "99999901");
  const lines = await page.locator(".big").evaluate((n) => {
    const range = document.createRange();
    range.setStart(n.firstChild, 0);
    range.setEnd(n.firstChild, n.textContent.indexOf(" "));
    return range.getClientRects().length;
  });
  expect(lines).toBe(1);
});

test("9: the list placeholders are apart from each other", async ({ page }) => {
  await page.route("**/api/meters", () => {});
  await signIn(page);
  const [a, b] = await page.locator("#list .skeleton").evaluateAll((all) => all.slice(1, 3).map((n) => n.getBoundingClientRect().toJSON()));
  expect(b.top - a.bottom).toBeGreaterThanOrEqual(8);
});

test("1: the forgotten password hint says where the manual is", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator("#gate")).toContainText("github.com/MagicalWig34653/zaehlerfunk");
});
