// Drive the project file panel in the AppBox console with a real headless Chrome.
// Run after cargo build with Node 22+ and Playwright. Set APPBOX_PLAYWRIGHT when
// Playwright lives outside this checkout, and APPBOX_VIEWER_CHROME to pick Chrome.
const assert = require("node:assert/strict");
const { execFileSync, spawn } = require("node:child_process");
const fs = require("node:fs/promises");
const os = require("node:os");
const path = require("node:path");
const readline = require("node:readline");
const { randomBytes } = require("node:crypto");
const { chromium } = require(process.env.APPBOX_PLAYWRIGHT || "playwright");

const root = path.resolve(__dirname, "..");
const cli = path.join(root, "target/debug/appbox");
const ownerToken = randomBytes(24).toString("hex");
const project = "console-exchange";
const fileName = "验收 报告.txt";
const payload = Buffer.from("console exchange payload\n");

function fail(error) {
  console.error(error);
  process.exitCode = 1;
}

async function startServer(state) {
  const child = spawn(cli, ["serve", "127.0.0.1:0"], {
    env: { ...process.env, APPBOX_OWNER_TOKEN: ownerToken, XDG_STATE_HOME: state },
    stdio: ["ignore", "pipe", "pipe"],
  });
  const lines = readline.createInterface({ input: child.stdout });
  for await (const line of lines) {
    if (line.startsWith("AppBox http://")) {
      lines.close();
      return { child, url: line.split(" ")[1].replace(/\/$/, "") };
    }
  }
  throw new Error("AppBox server exited before printing its address");
}

(async () => {
  const state = await fs.mkdtemp(path.join(os.tmpdir(), "appbox-console-exchange-"));
  const source = path.join(state, fileName);
  await fs.writeFile(source, payload);
  const server = await startServer(state);
  const executablePath = process.env.APPBOX_VIEWER_CHROME ||
    execFileSync("which", ["google-chrome"], { encoding: "utf8" }).trim();
  const browser = await chromium.launch({ executablePath });
  try {
    const page = await browser.newPage({ acceptDownloads: true });
    page.setDefaultTimeout(15000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    await page.goto(`${server.url}/#token=${ownerToken}`);
    await page.locator("#exchangePanel").waitFor({ state: "visible" });
    await page.locator("#exchangeProject").fill(project);
    await page.locator("#exchangeRefresh").click();
    await page.getByText("该项目还没有交换文件。").waitFor();

    await page.locator("#exchangeUpload").setInputFiles(source);
    await page.locator("#exchangeStatus").getByText(`${project} · 1 个文件`).waitFor();
    assert.equal(await page.locator("[data-exchange-download]").count(), 1);
    assert.equal(await page.locator("[data-exchange-remove]").count(), 1);

    const downloadPromise = page.waitForEvent("download");
    await page.locator("[data-exchange-download]").click();
    const download = await downloadPromise;
    const saved = path.join(state, "saved.txt");
    await download.saveAs(saved);
    assert.deepEqual(await fs.readFile(saved), payload);

    page.once("dialog", dialog => dialog.accept());
    await page.locator("[data-exchange-remove]").click();
    await page.getByText("该项目还没有交换文件。").waitFor();

    await page.locator("#exchangeUpload").setInputFiles(source);
    await page.locator("#exchangeStatus").getByText(`${project} · 1 个文件`).waitFor();
    page.once("dialog", dialog => dialog.accept());
    await page.locator("#exchangeClear").click();
    await page.getByText("该项目还没有交换文件。").waitFor();
    assert.equal(await page.locator("#exchangeClear").isHidden(), true);
    assert.deepEqual(errors, []);

    const listed = await fs.readdir(path.join(state, "appbox", "exchange", project))
      .catch(() => []);
    assert.deepEqual(listed.filter(name => !name.startsWith(".")), []);
  } finally {
    await browser.close();
    server.child.kill("SIGTERM");
    await new Promise(resolve => server.child.once("exit", resolve));
    await fs.rm(state, { recursive: true, force: true });
  }
  console.log("Console exchange panel passed");
})().catch(fail);
