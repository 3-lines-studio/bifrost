import assert from "node:assert/strict";
import { chromium } from "playwright-core";

const origin = process.env.BIFROST_TEST_URL || "http://127.0.0.1:18095";
const browser = await chromium.launch({
  executablePath: process.env.CHROMIUM_PATH || "/usr/bin/chromium",
  headless: true,
});

try {
  const page = await browser.newPage();
  const errors = [];
  let documents = 0;

  page.on("pageerror", (err) => errors.push(err.message));
  page.on("request", (req) => {
    if (req.isNavigationRequest() && req.frame() === page.mainFrame()) {
      documents++;
    }
  });

  // 1. Load SSR home page and verify Svelte 5 hydration
  const homeResp = await page.goto(`${origin}/?name=Browser`);
  assert.equal(homeResp.status(), 200);
  assert.equal(homeResp.headers()["x-bifrost-app-router"], "rust");
  assert.equal(homeResp.headers()["x-bifrost-post-mw"], undefined);
  assert.equal(await page.title(), "Home — Rust App Router");

  // Verify AppPlugin route registered via app/server.rs configure_builder
  const pluginResp = await fetch(`${origin}/_plugin/health`);
  assert.equal(pluginResp.status, 200);
  assert.equal(await pluginResp.text(), "ok");

  // Verify dynamic-segment middleware under app/posts/slug_/middleware.rs
  const directPostResp = await fetch(`${origin}/posts/hello-rust`);
  assert.equal(directPostResp.status, 200);
  assert.equal(directPostResp.headers.get("x-bifrost-post-mw"), "dynamic");
  assert.equal(await page.locator("#layout-path").textContent(), "/");
  await page.getByRole("heading", { name: "Hello Browser" }).waitFor();

  // Wait for Svelte 5 hydration by clicking the layout counter button
  const layoutBtn = page.getByRole("button", { name: "Layout 0", exact: true });
  for (let i = 0; i < 40; i++) {
    if ((await layoutBtn.count()) === 0) break;
    await layoutBtn.click();
    await page.waitForTimeout(100);
  }
  await page.getByRole("button", { name: "Layout 1", exact: true }).waitFor();
  await page.evaluate(() => {
    window.__bifrostNavAlive = true;
  });

  // 2. Client-side SPA navigation via <Link href="/posts/hello-rust">
  await page.getByRole("link", { name: "Post", exact: true }).click();
  await page.getByRole("heading", { name: "App Router Post: hello-rust" }).waitFor();
  assert.equal(await page.title(), "App Router Post: hello-rust");
  assert.equal(await page.locator("#layout-path").textContent(), "/posts/hello-rust");
  // Layout state AND window marker must survive without a full document reload!
  assert.equal(await page.evaluate(() => window.__bifrostNavAlive), true);
  assert.equal(documents, 1);
  await page.getByRole("button", { name: "Layout 1", exact: true }).waitFor();

  // 3. Browser Back navigation keeps SPA state intact
  await page.goBack();
  await page.getByRole("heading", { name: "Hello Browser" }).waitFor();
  assert.equal(await page.locator("#layout-path").textContent(), "/");
  assert.equal(documents, 1);
  await page.getByRole("button", { name: "Layout 1", exact: true }).waitFor();

  // 4. Direct navigation to 404 boundary, 500 error boundary, and static /about
  const notFoundResp = await page.goto(`${origin}/posts/missing`);
  assert.equal(notFoundResp.status(), 404);
  await page.getByRole("heading", { name: "Custom Not Found" }).waitFor();

  const errorResp = await page.goto(`${origin}/posts/boom`);
  assert.equal(errorResp.status(), 500);
  await page.getByRole("heading", { name: "Something went wrong" }).waitFor();

  const aboutResp = await page.goto(`${origin}/about`);
  assert.equal(aboutResp.status(), 200);
  assert.equal(await page.title(), "About — Rust App Router");
  await page.getByRole("heading", { name: "About" }).waitFor();

  assert.deepEqual(errors, [], `unexpected browser page errors: ${errors.join("; ")}`);
  console.log("rust-browser: all Playwright assertions passed (SSR, hydration, client nav, boundaries, static)");
} finally {
  await browser.close();
}
