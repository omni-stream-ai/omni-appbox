// Run after cargo build with Node 22+, Playwright, Chrome, OpenSSL, Xvfb and xauth.
// Set APPBOX_PLAYWRIGHT to the module path if Playwright is installed outside this checkout.
// Set APPBOX_VIEWER_CHROME to use a browser executable other than google-chrome.
const assert = require("node:assert/strict");
const { execFileSync, spawn } = require("node:child_process");
const { createHash, randomBytes, X509Certificate } = require("node:crypto");
const fs = require("node:fs/promises");
const http = require("node:http");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");
const readline = require("node:readline");
const { setTimeout: delay } = require("node:timers/promises");
const { chromium } = require(process.env.APPBOX_PLAYWRIGHT || "playwright");

const root = path.resolve(__dirname, "..");
const ownerToken = randomBytes(24).toString("hex");
const fixture = `<!doctype html>
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>
button { position:fixed; left:30%; top:40%; width:40%; height:20%; touch-action:none; }
</style>
<button>Count: 0</button>
<output>Gesture: none</output>
<script>
const button = document.querySelector("button");
const report = document.querySelector("output");
let count = +(localStorage.count || 0);
button.textContent = "Count: " + count;
button.addEventListener("click", () => {
  localStorage.count = ++count;
  button.textContent = "Count: " + count;
});
let gesture = [];
for (const phase of ["touchstart", "touchmove", "touchend", "touchcancel"]) {
  button.addEventListener(phase, () => {
    if (phase === "touchstart") gesture = [];
    if (gesture.at(-1) !== phase) gesture.push(phase);
    report.textContent = "Gesture: " + gesture.join(" ");
  });
}
</script>`;

function startAppBox(state, avdHome) {
  const child = spawn(path.join(root, "target/debug/appbox"), ["serve", "127.0.0.1:0"], {
    env: { ...process.env, APPBOX_OWNER_TOKEN: ownerToken, XDG_STATE_HOME: state, ANDROID_AVD_HOME: avdHome },
    stdio: ["ignore", "pipe", "inherit"],
  });
  const exit = new Promise(resolve => child.once("close", resolve));
  const output = readline.createInterface({ input: child.stdout });
  const ready = new Promise((resolve, reject) => {
    output.on("line", line => {
      const match = /^AppBox (http:\/\/127\.0\.0\.1:\d+\/)$/u.exec(line);
      if (match) resolve(match[1]);
    });
    child.once("error", reject);
    child.once("close", code => reject(new Error(`AppBox exited with status ${code}`)));
    const timer = setTimeout(() => reject(new Error("AppBox startup timed out")), 15000);
    timer.unref();
  });
  return {
    ready,
    async close() {
      child.kill();
      await exit;
      output.close();
    },
  };
}

async function api(origin, endpoint, { body, token = ownerToken, status = 200 } = {}) {
  const response = await fetch(new URL("/api/" + endpoint, origin), {
    method: body === undefined ? "GET" : "POST",
    headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(45000),
  });
  const data = await response.json();
  assert.equal(response.status, status, `${endpoint}: ${JSON.stringify(data)}`);
  return data;
}

async function waitText(origin, session, value) {
  const deadline = Date.now() + 5000;
  let observed;
  do {
    const tree = await api(origin, session + "/accessibility");
    observed = tree.nodes.map(node => node.name?.value).filter(Boolean);
    if (observed.includes(value)) return;
    await delay(100);
  } while (Date.now() < deadline);
  assert.fail(`${session} did not show "${value}"; accessible names: ${JSON.stringify(observed)}`);
}

async function startProxy(upstreamOrigin, temporary) {
  const keyPath = path.join(temporary, "loopback.key");
  const certPath = path.join(temporary, "loopback.pem");
  execFileSync("openssl", [
    "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=127.0.0.1",
    "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", keyPath, "-out", certPath,
  ], { stdio: "ignore" });
  const [key, cert] = await Promise.all([fs.readFile(keyPath), fs.readFile(certPath)]);
  const spki = new X509Certificate(cert).publicKey.export({ type: "spki", format: "der" });
  const pin = createHash("sha256").update(spki).digest("base64");
  const requests = [];
  const faults = { rejectFrames: false };
  const proxy = https.createServer({ key, cert }, (request, response) => {
    const entry = {
      path: request.url,
      referrer: request.headers.referer || "",
      method: request.method,
    };
    requests.push(entry);
    if (faults.rejectFrames && request.url.endsWith("/frame")) {
      entry.status = 503;
      response.writeHead(503, { "Content-Type": "application/json" });
      response.end(JSON.stringify({ error: "Test proxy interrupted the frame stream" }));
      return;
    }
    const headers = { ...request.headers, host: new URL(upstreamOrigin).host };
    const forwarded = http.request(upstreamOrigin, {
      path: request.url, method: request.method, headers,
    }, upstream => {
      entry.status = upstream.statusCode;
      response.writeHead(upstream.statusCode, upstream.headers);
      upstream.pipe(response);
    });
    forwarded.on("error", () => response.destroy());
    response.on("close", () => forwarded.destroy());
    request.pipe(forwarded);
  });
  await new Promise((resolve, reject) => {
    proxy.once("error", reject);
    proxy.listen(0, "127.0.0.1", resolve);
  });
  return {
    origin: `https://127.0.0.1:${proxy.address().port}`,
    pin, requests, faults,
    close: () => new Promise(resolve => proxy.close(resolve)),
  };
}

async function share(page, role) {
  await page.locator('[data-action="share"]').click();
  await page.locator('#shareForm select[name="role"]').selectOption(role);
  await page.locator('#shareForm button[type="submit"]').click();
  const result = page.locator("#shareToken");
  await result.waitFor({ state: "visible" });
  const link = await result.textContent();
  await page.locator('#shareResult [data-action="share-close"]').click();
  return link;
}

async function openShare(browser, link, session, label) {
  const context = await browser.newContext({
    viewport: { width: 412, height: 839 },
    deviceScaleFactor: 2.625,
    isMobile: true,
    hasTouch: true,
  });
  const page = await context.newPage();
  await page.goto(link);
  await page.waitForFunction(role => document.querySelector("#roleLabel").textContent === role, label);
  await page.locator("#frameImage").waitFor({ state: "visible" });
  assert.equal(new URL(page.url()).hash, "");
  assert.equal(await page.evaluate(() => isSecureContext && navigator.maxTouchPoints > 0), true);
  assert.deepEqual(await page.locator("[data-select]").evaluateAll(
    buttons => buttons.map(button => button.dataset.select),
  ), [session]);
  return page;
}

async function screenPoints(page) {
  await page.locator("#screenViewport").scrollIntoViewIfNeeded();
  return page.evaluate(() => {
    const viewport = document.querySelector("#screenViewport").getBoundingClientRect();
    const image = document.querySelector("#frameImage");
    const scale = Math.min(viewport.width / image.naturalWidth, viewport.height / image.naturalHeight);
    const width = image.naturalWidth * scale;
    const height = image.naturalHeight * scale;
    return {
      center: { x: viewport.left + viewport.width / 2, y: viewport.top + viewport.height / 2 },
      moved: { x: viewport.left + viewport.width / 2 + width * .14, y: viewport.top + viewport.height / 2 + height * .06 },
    };
  });
}

async function touch(client, type, point) {
  await client.send("Input.dispatchTouchEvent", { type, touchPoints: point ? [point] : [] });
}

async function main() {
  const temporary = await fs.mkdtemp(path.join(os.tmpdir(), "appbox-remote-viewer-"));
  const avdHome = path.join(temporary, "avds");
  await fs.mkdir(avdHome);
  await fs.writeFile(path.join(avdHome, "Pixel_API_35.ini"), "path=/unused-in-test\n");
  const appBox = startAppBox(path.join(temporary, "state"), avdHome);
  let browser;
  let proxy;
  let upstream;
  let source;
  let experience;
  let direct;
  try {
    upstream = await appBox.ready;
    const target = path.join(temporary, "fixture");
    await fs.mkdir(target);
    await fs.writeFile(path.join(target, "index.html"), fixture);
    source = (await api(upstream, "start", {
      body: { project: "remote-viewer", target, viewport: "mobile", temporary_profile: true },
    })).id;
    await api(upstream, source + "/automation", { body: { action: "click", x: .5, y: .5 } });
    await waitText(upstream, source, "Count: 1");

    proxy = await startProxy(upstream, temporary);
    const executablePath = process.env.APPBOX_VIEWER_CHROME || execFileSync("which", ["google-chrome"], { encoding: "utf8" }).trim();
    browser = await chromium.launch({
      executablePath,
      args: ["--ignore-certificate-errors-spki-list=" + proxy.pin],
    });
    const owner = await browser.newPage();
    owner.setDefaultTimeout(15000);
    await owner.goto(proxy.origin + "/#token=" + ownerToken);
    await owner.locator(`[data-select="${source}"]`).click();
    const takeover = owner.waitForResponse(response => response.url().endsWith(source + "/takeover"));
    await owner.locator('[data-action="takeover"]').click();
    const created = await takeover;
    assert.equal(created.status(), 200);
    experience = (await created.json()).id;
    assert.notEqual(source, experience);
    await owner.waitForFunction(id => document.querySelector("#selectedMeta").textContent.includes(id), experience);
    await waitText(upstream, experience, "Count: 0");

    const viewerLink = await share(owner, "viewer");
    const controllerLink = await share(owner, "controller");
    for (const link of [viewerLink, controllerLink]) assert.equal(new URL(link).origin, proxy.origin);
    const viewer = await openShare(browser, viewerLink, experience, "只读访客");
    const controller = await openShare(browser, controllerLink, experience, "控制者");
    const viewerToken = new URLSearchParams(new URL(viewerLink).hash.slice(1)).get("token");
    const controllerToken = new URLSearchParams(new URL(controllerLink).hash.slice(1)).get("token");
    const claim = '[data-action="claim"]';
    const input = "#typeInput";
    assert.equal(await viewer.locator(claim).count(), 0);
    assert.ok(await viewer.locator(input).isDisabled());
    assert.ok(await controller.locator(input).isDisabled());
    const viewerCenter = (await screenPoints(viewer)).center;
    const touchPath = `/api/${experience}/touch`;
    await viewer.touchscreen.tap(viewerCenter.x, viewerCenter.y);
    await api(upstream, experience + "/claim", { body: {}, token: viewerToken, status: 403 });
    await api(upstream, experience + "/touch", {
      body: { phase: "touchStart", x: .5, y: .5 }, token: viewerToken, status: 403,
    });
    await waitText(upstream, experience, "Count: 0");
    assert.equal(proxy.requests.filter(entry => entry.path === touchPath).length, 0);

    await controller.locator(claim).tap();
    await controller.locator("#typeInput:enabled").waitFor();
    await viewer.touchscreen.tap(viewerCenter.x, viewerCenter.y);
    assert.ok(await viewer.locator(input).isDisabled());
    const points = await screenPoints(controller);
    const client = await controller.context().newCDPSession(controller);
    await touch(client, "touchStart", points.center);
    await touch(client, "touchMove", points.moved);
    await touch(client, "touchCancel");
    await waitText(upstream, experience, "Gesture: touchstart touchmove touchcancel");
    await waitText(upstream, experience, "Count: 0");
    await controller.touchscreen.tap(points.center.x, points.center.y);
    await waitText(upstream, experience, "Gesture: touchstart touchend");
    await waitText(upstream, experience, "Count: 1");

    const touchRequests = () => proxy.requests.filter(entry => entry.path === touchPath && entry.method === "POST");
    assert.deepEqual(touchRequests().map(entry => entry.status), [200, 200, 200, 200, 200]);
    const previousFrame = await controller.locator("#frameImage").getAttribute("src");
    proxy.faults.rejectFrames = true;
    await controller.locator("#frameStatus.error").waitFor();
    assert.ok(await controller.locator(input).isDisabled());
    await controller.touchscreen.tap(points.center.x, points.center.y);
    assert.equal(touchRequests().length, 5);
    proxy.faults.rejectFrames = false;
    await controller.locator("#typeInput:enabled").waitFor();
    await controller.waitForFunction(previous => {
      const image = document.querySelector("#frameImage");
      return !image.hidden && image.complete && image.naturalWidth > 0 && image.src !== previous;
    }, previousFrame);
    const recovered = (await screenPoints(controller)).center;
    await controller.touchscreen.tap(recovered.x, recovered.y);
    await waitText(upstream, experience, "Count: 2");
    await waitText(upstream, source, "Count: 1");
    assert.deepEqual(touchRequests().map(entry => entry.status), [200, 200, 200, 200, 200, 200, 200]);

    await controller.context().setOffline(true);
    await controller.waitForFunction(() => !navigator.onLine);
    await controller.locator("#frameStatus.error").waitFor();
    assert.ok(await controller.locator(input).isDisabled());
    await controller.touchscreen.tap(recovered.x, recovered.y);
    assert.equal(touchRequests().length, 7);
    await controller.context().setOffline(false);
    await controller.locator("#typeInput:enabled").waitFor();
    const reconnected = (await screenPoints(controller)).center;
    await controller.touchscreen.tap(reconnected.x, reconnected.y);
    await waitText(upstream, experience, "Count: 3");
    await waitText(upstream, source, "Count: 1");

    await controller.locator('[data-action="release"]').tap();
    await controller.locator(claim).waitFor();
    assert.ok(await controller.locator(input).isDisabled());
    for (const request of proxy.requests) {
      const containsCredential = [ownerToken, viewerToken, controllerToken].some(
        token => request.path.includes(token) || request.referrer.includes(token),
      );
      assert.equal(containsCredential, false, "A credential reached the proxy in a URL or Referer");
    }
    assert.ok(proxy.requests.some(entry => entry.path.endsWith("/frame") && entry.status === 503));
    for (const session of [experience, source]) {
      await api(upstream, session + "/stop", { body: {} });
      assert.deepEqual(await api(upstream, session + "/presence"), { present: false });
    }
    const retainedEvidenceId = source;
    await owner.locator("#evidenceHistoryButton").click();
    const evidenceSearch = owner.locator("#evidenceSearch");
    await evidenceSearch.locator('[name="project"]').fill("remote-viewer");
    await evidenceSearch.getByRole("button", { name: "查询" }).click();
    const evidenceRow = owner.locator("#evidenceRuns button").filter({ hasText: retainedEvidenceId });
    await evidenceRow.waitFor();
    await evidenceRow.click();
    const evidenceDetail = owner.locator("#evidenceDetail");
    await evidenceDetail.getByRole("button", { name: "长期保留证据" }).click();
    await evidenceDetail.getByRole("button", { name: "取消长期保留" }).waitFor();
    assert.ok((await api(upstream, "storage")).protected_recordings > 0);
    await evidenceDetail.getByRole("button", { name: "取消长期保留" }).click();
    await evidenceDetail.getByRole("button", { name: "长期保留证据" }).waitFor();
    await owner.locator("#evidenceHistory .modal-head button").click();
    experience = source = undefined;

    const startForm = owner.locator("#startForm");
    await startForm.locator('[name="project"]').fill("remote-viewer");
    await startForm.locator('[name="target"]').fill(target);
    await startForm.locator('[name="enqueue"]').check();
    await startForm.locator('[name="runtime"]').selectOption("desktop");
    assert.ok(await startForm.locator('[name="enqueue"]').isDisabled());
    const started = owner.waitForResponse(response =>
      new URL(response.url()).pathname === "/api/start" && response.request().method() === "POST",
    );
    await startForm.locator("#startSubmit").click();
    const launch = await started;
    assert.equal(launch.status(), 200);
    direct = (await launch.json()).id;
    const sessions = await api(upstream, "sessions");
    assert.deepEqual(sessions.map(({ id, mode, profile }) => [id, mode, profile]),
      [[direct, "desktop", "temporary"]]);
    await waitText(upstream, direct, "Count: 0");

    await startForm.locator('[name="runtime"]').selectOption("android");
    await startForm.locator('[name="project"]').fill("remote-viewer");
    await startForm.locator("#loadAndroidConfig").click();
    await owner.getByRole("status").filter({ hasText: "项目尚未配置" }).waitFor();
    assert.ok((await startForm.locator("#androidAvd option").allTextContents()).includes("Pixel_API_35"));
    await startForm.locator("#androidAvd").selectOption("Pixel_API_35");
    const apkPath = path.join(temporary, "fixture.apk");
    await fs.writeFile(apkPath, "fixture apk");
    await startForm.locator("#androidApk").fill(apkPath);
    await startForm.locator("#androidPackage").fill("com.example.fixture");
    await startForm.locator("#saveAndroidConfig").click();
    await owner.getByRole("status").filter({ hasText: "Android 配置已保存" }).waitFor();
    const configResponse = await fetch(new URL("/api/projects/remote-viewer/android", upstream), {
      headers: { Authorization: "Bearer " + ownerToken },
    });
    assert.equal(configResponse.status, 200);
    assert.deepEqual((await configResponse.json()).config, {
      avd: "Pixel_API_35", apk: apkPath, package: "com.example.fixture",
    });
    assert.ok((await api(upstream, "sessions")).some(session => session.id === direct),
      "Android project setup unexpectedly ended the browser desktop");
    await api(upstream, direct + "/stop", { body: {} });
    assert.deepEqual(await api(upstream, direct + "/presence"), { present: false });
    direct = undefined;
    console.log("HTTPS mobile viewer, evidence retention and standalone Android setup passed in Chrome");
  } finally {
    try {
      if (browser) await browser.close();
      if (proxy) await proxy.close();
      for (const session of [direct, experience, source].filter(Boolean)) {
        await api(upstream, session + "/stop", { body: {} });
        assert.deepEqual(await api(upstream, session + "/presence"), { present: false });
      }
    } finally {
      await appBox.close();
      await fs.rm(temporary, { recursive: true, force: true });
    }
  }
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
