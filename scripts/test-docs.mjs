// Exercise the production build, including the real worker and its Wasm URL,
// without a server. Only files in the build may satisfy browser requests.
import { strict as assert } from "node:assert";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const root = fileURLToPath(new URL("../docs/.vitepress/dist/", import.meta.url));
const base = new URL(process.env.VITEPRESS_BASE ?? "/", "http://localhost");
const faults = [];
const browser = await chromium.launch({ channel: "chromium" });
try {
  const page = await browser.newPage({
    viewport: { width: 1440, height: 1024 },
    permissions: ["clipboard-write", "clipboard-read"],
  });
  page.setDefaultTimeout(8000);

  page.on("pageerror", (error) => faults.push(error.message));
  page.on("console", (msg) => {
    if (msg.type() === "error") faults.push(msg.text());
  });
  await page.route("**/*", async (route) => {
    const url = new URL(route.request().url());
    const path = resolve(
      root,
      decodeURIComponent(url.pathname.slice(base.pathname.length)) || "index.html",
    );
    if (
      url.origin !== base.origin ||
      !url.pathname.startsWith(base.pathname) ||
      !path.startsWith(root)
    ) {
      faults.push(url.href);
      return route.abort();
    }
    try {
      await route.fulfill({
        path,
        ...(path.endsWith(".wasm") && { contentType: "application/wasm" }),
      });
    } catch {
      faults.push(url.href);
      await route.abort();
    }
  });

  const capture = async (name) => {
    await page.evaluate(() => document.fonts.ready);
    assert(
      await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
      name + " overflows",
    );
    if (process.env.DOCS_SCREENSHOTS) {
      await page.screenshot({ path: resolve(process.env.DOCS_SCREENSHOTS, name + ".png") });
    }
  };
  const button = (name) => page.getByRole("button", { name, exact: true });
  const waitForOutput = async () => {
    await page.locator(".output[aria-busy=false] .cm-content").waitFor();
    assert.deepEqual(faults, []);
  };
  await page.goto(base.href);
  await waitForOutput();
  await capture("home");
  const output = page.locator(".output .cm-content");
  assert.match(await output.innerText(), /int plays\) \{/);
  await page.getByLabel("Example", { exact: true }).selectOption("Javadoc");
  await page.getByLabel("Line width", { exact: true }).fill("40");
  await page.getByLabel("Line width", { exact: true }).press("Enter");
  await page.getByLabel("Indent style").selectOption({ label: "Tabs" });
  await page.waitForFunction(() =>
    document.querySelector(".output .cm-content")?.textContent.includes("\t/**"),
  );
  await waitForOutput();
  await button("Diff").click();
  await page.locator(".added").first().waitFor();
  await button("Share").click();
  await button("Copied").waitFor();
  const share = await page.evaluate(() => navigator.clipboard.readText());
  assert(share.startsWith(base.href + "#play?"));
  await page.goto(share);
  await page.reload();
  await waitForOutput();
  assert.equal(await page.getByLabel("Line width", { exact: true }).inputValue(), "40");
  assert.match(await output.innerText(), /Playlist/);
  const editor = page.locator(".input .cm-content");
  await editor.fill('class A { String s = "é😀"; int x = ; }');
  await page.locator(".problem").waitFor();
  assert.equal(await page.locator(".cm-lintRange-error").first().textContent(), ";");
  await button("Reset example and options").click();
  await waitForOutput();
  await button("Full screen").click();
  await page.keyboard.press("Escape");
  await button("Full screen").waitFor();
  await button("Toggle dark mode").click();
  await capture("dark");
  await button("Toggle dark mode").click();
  await page.setViewportSize({ width: 390, height: 844 });
  await page.evaluate(() => scrollTo(0, 0));
  await capture("mobile");
  await button("Documentation menu").click();
  await page.locator("#mobile-nav").getByText("Java style").click();
  await page.locator("article .try").first().waitFor();
  await capture("guide-mobile");
  await page.setViewportSize({ width: 1440, height: 1024 });
  await capture("guide");
  const examples = await page
    .locator("article .try")
    .evaluateAll((links) => links.map((link) => link.href));
  assert(examples.length > 0);
  assert.equal(examples.length, await page.locator("article .language-java").count());
  await button("Search documentation").click();
  await page.locator("#localsearch-input").fill("assignment");
  await page.locator(".VPLocalSearchBox a").first().waitFor();
  await page.keyboard.press("Escape");
  await page.locator("article .try").first().click();
  await waitForOutput();
  assert(!new URL(page.url()).pathname.includes("guides"));
  // Each guide example must work as a file or with the same method wrapper
  // as the Rust style guide test. Reload to cover direct links as well.
  for (const link of examples) {
    await page.goto(link);
    await page.reload();
    await waitForOutput();
    assert((await output.innerText()).trim(), link);
  }
  console.log("Tried", examples.length, "style guide examples.");
  assert.deepEqual(faults, []);
  console.log("Docs passed with live Wasm, sharing, diagnostics, search and mobile navigation.");
} catch (error) {
  const page = browser.contexts()[0]?.pages()[0];
  console.error(
    faults,
    await page
      ?.locator("body")
      .innerText()
      .then((t) => t.slice(0, 1200)),
  );
  throw error;
} finally {
  await browser.close();
}
