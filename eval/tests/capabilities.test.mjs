import assert from "node:assert/strict";
import { constants as fsConstants } from "node:fs";
import { access, readFile } from "node:fs/promises";
import http from "node:http";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { McpClient } from "../lib/mcp.js";
import { PlaywrightDriver } from "../lib/playwright-driver.js";
import { checkSuccessMcp } from "../lib/success-mcp.js";
import { checkSuccess } from "../lib/success.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const evalDir = path.join(__dirname, "..");
const repoRoot = path.join(evalDir, "..");
const fixturesDir = path.join(
  repoRoot,
  "crates",
  "flashbrowse-core",
  "tests",
  "fixtures",
);
const capDir = path.join(evalDir, "tasks", "capabilities");
const releaseBin = path.join(repoRoot, "target", "release", "flashbrowse");

async function loadCapabilityTasks() {
  const names = [
    "fill-form-batch.json",
    "wait-delayed-dom.json",
    "wait-delayed-shadow.json",
    "dialog-prompt-accept.json",
    "popup-tabs-roundtrip.json",
    "console-token-grounding.json",
    "network-failed-url-grounding.json",
  ];
  const map = new Map();
  for (const n of names) {
    const t = JSON.parse(await readFile(path.join(capDir, n), "utf8"));
    map.set(t.id, t);
  }

  return map;
}

async function startFixtureServer() {
  const server = http.createServer(async (req, res) => {
    const reqPath =
      (req.url ?? "/").split("?")[0].replace(/^\/+/, "") || "index.html";
    const filePath = path.join(fixturesDir, path.basename(reqPath));
    try {
      const body = await readFile(filePath);
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(body);
    } catch {
      res.writeHead(404, { "Content-Type": "text/plain" });
      res.end("not found");
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));

  return server;
}

function actionIdFor(tree, regex, label) {
  const m = tree.match(regex);
  assert.ok(m, `missing ${label} in tree:\n${tree}`);

  return Number(m[1]);
}

test(
  "all 7 capability tasks are solvable end-to-end on Arm A (MCP) and Arm E (Playwright)",
  { concurrency: false },
  async (t) => {
  await access(releaseBin, fsConstants.X_OK);
  const tasks = await loadCapabilityTasks();
  const server = await startFixtureServer();
  const base = `http://127.0.0.1:${server.address().port}`;
  t.after(() => server.close());

  // 1. Arm A (target/release/flashbrowse MCP)
  const mcp = new McpClient(releaseBin);
  try {
    await mcp.initialize();

    // 1a. fill-form-batch
    {
      const task = tasks.get("fill-form-batch");
      const tree = await mcp.callTool("browser_open", {
        url: `${base}/${task.fixture}`,
      });
      const filledTree = await mcp.callTool("browser_fill_form", {
        fields: [
          {
            action_id: actionIdFor(tree, /\[(\d+)\]\s+Textbox:\s+"First Name"/i, "First Name"),
            value: "Ada",
          },
          {
            action_id: actionIdFor(tree, /\[(\d+)\]\s+Textbox:\s+"Last Name"/i, "Last Name"),
            value: "Lovelace",
          },
          {
            action_id: actionIdFor(tree, /\[(\d+)\]\s+Textbox:\s+"Email"/i, "Email"),
            value: "ada@example.com",
          },
          {
            action_id: actionIdFor(tree, /\[(\d+)\]\s+Textbox:\s+"City"/i, "City"),
            value: "London",
          },
          {
            action_id: actionIdFor(tree, /\[(\d+)\]\s+Textbox:\s+"Role"/i, "Role"),
            value: "Engineer",
          },
        ],
      });
      const submitId = actionIdFor(
        filledTree,
        /\[(\d+)\]\s+Button:\s+"Submit form"/i,
        "Submit form",
      );
      await mcp.callTool("browser_act", { action: "click", action_id: submitId });
      const score = await checkSuccessMcp(mcp, task.success);
      assert.equal(score.ok, true, `Arm A fill-form-batch: ${score.failures}`);
    }

    // 1b. wait-delayed-dom
    {
      const task = tasks.get("wait-delayed-dom");
      await mcp.callTool("browser_open", { url: `${base}/${task.fixture}` });
      const waited = await mcp.callTool("browser_wait_for", {
        text: "Confirm delayed action",
        timeout_ms: 5000,
      });
      const btnId = actionIdFor(
        waited,
        /\[(\d+)\]\s+Button:\s+"Confirm delayed action"/i,
        "Confirm delayed action",
      );
      await mcp.callTool("browser_act", { action: "click", action_id: btnId });
      const score = await checkSuccessMcp(mcp, task.success);
      assert.equal(score.ok, true, `Arm A wait-delayed-dom: ${score.failures}`);
    }

    // 1c. wait-delayed-shadow
    {
      const task = tasks.get("wait-delayed-shadow");
      await mcp.callTool("browser_open", { url: `${base}/${task.fixture}` });
      const waited = await mcp.callTool("browser_wait_for", {
        selector: "#delayed-shadow-btn",
        timeout_ms: 5000,
      });
      const btnId = actionIdFor(
        waited,
        /\[(\d+)\]\s+Button:\s+"Activate shadow widget"/i,
        "Activate shadow widget",
      );
      await mcp.callTool("browser_act", { action: "click", action_id: btnId });
      const score = await checkSuccessMcp(mcp, task.success);
      assert.equal(score.ok, true, `Arm A wait-delayed-shadow: ${score.failures}`);
    }

    // 1d. dialog-prompt-accept
    {
      const task = tasks.get("dialog-prompt-accept");
      const tree = await mcp.callTool("browser_open", {
        url: `${base}/${task.fixture}`,
      });
      const btnId = actionIdFor(tree, /\[(\d+)\]\s+Button:\s+"Enter code"/i, "Enter code");
      await mcp.callTool("browser_act", {
        action: "click",
        action_id: btnId,
        dialog_action: "accept",
        prompt_text: "OMEGA-7",
      });
      const score = await checkSuccessMcp(mcp, task.success);
      assert.equal(score.ok, true, `Arm A dialog-prompt-accept: ${score.failures}`);
    }

    // 1e. popup-tabs-roundtrip
    {
      const task = tasks.get("popup-tabs-roundtrip");
      const parentInit = await mcp.callTool("browser_open", {
        url: `${base}/${task.fixture}`,
      });
      const linkId = actionIdFor(
        parentInit,
        /\[(\d+)\]\s+Link:\s+"Open code popup"/i,
        "Open code popup",
      );
      const childTree = await mcp.callTool("browser_act", {
        action: "click",
        action_id: linkId,
      });
      const tokenMatch = childTree.match(/TAB-TOKEN-\d+/);
      assert.ok(tokenMatch, `expected popup token in:\n${childTree}`);
      const tabs = JSON.parse(await mcp.callTool("browser_tabs", { action: "list" }));
      const parentTab = tabs.find((row) => row.url.includes("popup.html"));
      assert.ok(parentTab, "parent popup.html tab present");
      const backTree = await mcp.callTool("browser_tabs", {
        action: "select",
        target_id: parentTab.target_id,
      });
      const codeId = actionIdFor(backTree, /\[(\d+)\]\s+Textbox:\s+"Popup code"/i, "Popup code");
      const afterFill = await mcp.callTool("browser_act", {
        action: "fill",
        action_id: codeId,
        value: tokenMatch[0],
      });
      const verifyId = actionIdFor(
        afterFill,
        /\[(\d+)\]\s+Button:\s+"Verify code"/i,
        "Verify code",
      );
      await mcp.callTool("browser_act", { action: "click", action_id: verifyId });
      const score = await checkSuccessMcp(mcp, task.success);
      assert.equal(score.ok, true, `Arm A popup-tabs-roundtrip: ${score.failures}`);
    }

    // 1f. console-token-grounding
    {
      const task = tasks.get("console-token-grounding");
      const tree = await mcp.callTool("browser_open", {
        url: `${base}/${task.fixture}`,
      });
      const afterClick = await mcp.callTool("browser_act", {
        action: "click",
        action_id: actionIdFor(tree, /\[(\d+)\]\s+Button:\s+"Run diagnostics"/i, "Run diagnostics"),
      });
      const conText = await mcp.callTool("browser_console", { action: "list" });
      const tok = conText.match(/DIAG_TOKEN=([A-Z0-9-]+)/);
      assert.ok(tok, `expected DIAG_TOKEN in console: ${conText}`);
      const afterFill = await mcp.callTool("browser_act", {
        action: "fill",
        action_id: actionIdFor(afterClick, /\[(\d+)\]\s+Textbox:\s+"Console token"/i, "Console token"),
        value: tok[1],
      });
      await mcp.callTool("browser_act", {
        action: "click",
        action_id: actionIdFor(
          afterFill,
          /\[(\d+)\]\s+Button:\s+"Submit console token"/i,
          "Submit console token",
        ),
      });
      const score = await checkSuccessMcp(mcp, task.success);
      assert.equal(score.ok, true, `Arm A console-token-grounding: ${score.failures}`);
    }

    // 1g. network-failed-url-grounding
    {
      const task = tasks.get("network-failed-url-grounding");
      const tree = await mcp.callTool("browser_open", {
        url: `${base}/${task.fixture}`,
      });
      const afterClick = await mcp.callTool("browser_act", {
        action: "click",
        action_id: actionIdFor(tree, /\[(\d+)\]\s+Button:\s+"Run diagnostics"/i, "Run diagnostics"),
      });
      const netText = await mcp.callTool("browser_network", {
        action: "list",
        failed_only: true,
      });
      const urlMatch = netText.match(/missing-endpoint-[0-9]+\.json/);
      assert.ok(urlMatch, `expected failed json endpoint in network: ${netText}`);
      const afterFill = await mcp.callTool("browser_act", {
        action: "fill",
        action_id: actionIdFor(afterClick, /\[(\d+)\]\s+Textbox:\s+"Failed endpoint"/i, "Failed endpoint"),
        value: urlMatch[0],
      });
      await mcp.callTool("browser_act", {
        action: "click",
        action_id: actionIdFor(
          afterFill,
          /\[(\d+)\]\s+Button:\s+"Submit failed endpoint"/i,
          "Submit failed endpoint",
        ),
      });
      const score = await checkSuccessMcp(mcp, task.success);
      assert.equal(score.ok, true, `Arm A network-failed-url-grounding: ${score.failures}`);
    }
  } finally {
    await mcp.closeAsync();
  }

  // 2. Arm E (PlaywrightDriver)
  const pw = new PlaywrightDriver();
  try {
    await pw.launch();

    // 2a. fill-form-batch
    {
      const task = tasks.get("fill-form-batch");
      await pw.callToolRaw("playwright_open", { url: `${base}/${task.fixture}` });
      await pw.callToolRaw("playwright_fill_form", {
        fields: [
          { role: "textbox", name: "First Name", value: "Ada" },
          { role: "textbox", name: "Last Name", value: "Lovelace" },
          { role: "textbox", name: "Email", value: "ada@example.com" },
          { role: "textbox", name: "City", value: "London" },
          { role: "textbox", name: "Role", value: "Engineer" },
        ],
      });
      await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "button",
        name: "Submit form",
      });
      const score = await checkSuccess(pw.activePage(), task.success);
      assert.equal(score.ok, true, `Arm E fill-form-batch: ${score.failures}`);
    }

    // 2b. wait-delayed-dom
    {
      const task = tasks.get("wait-delayed-dom");
      await pw.callToolRaw("playwright_open", { url: `${base}/${task.fixture}` });
      const waited = await pw.callToolRaw("playwright_wait_for", {
        text: "Confirm delayed action",
        timeout_ms: 5000,
      });
      assert.equal(waited.ok, true);
      await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "button",
        name: "Confirm delayed action",
      });
      const score = await checkSuccess(pw.activePage(), task.success);
      assert.equal(score.ok, true, `Arm E wait-delayed-dom: ${score.failures}`);
    }

    // 2c. wait-delayed-shadow
    {
      const task = tasks.get("wait-delayed-shadow");
      await pw.callToolRaw("playwright_open", { url: `${base}/${task.fixture}` });
      const waited = await pw.callToolRaw("playwright_wait_for", {
        selector: "#delayed-shadow-btn",
        timeout_ms: 5000,
      });
      assert.equal(waited.ok, true);
      await pw.callToolRaw("playwright_act", {
        action: "click",
        selector: "#delayed-shadow-btn",
      });
      const score = await checkSuccess(pw.activePage(), task.success);
      assert.equal(score.ok, true, `Arm E wait-delayed-shadow: ${score.failures}`);
    }

    // 2d. dialog-prompt-accept
    {
      const task = tasks.get("dialog-prompt-accept");
      await pw.callToolRaw("playwright_open", { url: `${base}/${task.fixture}` });
      await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "button",
        name: "Enter code",
        dialog_action: "accept",
        prompt_text: "OMEGA-7",
      });
      const score = await checkSuccess(pw.activePage(), task.success);
      assert.equal(score.ok, true, `Arm E dialog-prompt-accept: ${score.failures}`);
    }

    // 2e. popup-tabs-roundtrip
    {
      const task = tasks.get("popup-tabs-roundtrip");
      await pw.callToolRaw("playwright_open", { url: `${base}/${task.fixture}` });
      const childSnap = await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "link",
        name: "Open code popup",
      });
      const tokenMatch = childSnap.text.match(/TAB-TOKEN-\d+/);
      assert.ok(tokenMatch, `expected popup token in:\n${childSnap.text}`);
      const tabs = JSON.parse(
        (await pw.callToolRaw("playwright_tabs", { action: "list" })).text,
      );
      const parentTab = tabs.find((row) => row.url.includes("popup.html"));
      assert.ok(parentTab, "playwright parent tab present");
      await pw.callToolRaw("playwright_tabs", {
        action: "select",
        index: parentTab.index,
      });
      await pw.callToolRaw("playwright_act", {
        action: "fill",
        role: "textbox",
        name: "Popup code",
        value: tokenMatch[0],
      });
      await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "button",
        name: "Verify code",
      });
      const score = await checkSuccess(pw.activePage(), task.success);
      assert.equal(score.ok, true, `Arm E popup-tabs-roundtrip: ${score.failures}`);
    }

    // 2f. console-token-grounding
    {
      const task = tasks.get("console-token-grounding");
      await pw.callToolRaw("playwright_open", { url: `${base}/${task.fixture}` });
      await pw.callToolRaw("playwright_console", { action: "clear" });
      await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "button",
        name: "Run diagnostics",
      });
      const conText = (await pw.callToolRaw("playwright_console", { action: "list" })).text;
      const tok = conText.match(/DIAG_TOKEN=([A-Z0-9-]+)/);
      assert.ok(tok, `expected DIAG_TOKEN in pw console: ${conText}`);
      await pw.callToolRaw("playwright_act", {
        action: "fill",
        role: "textbox",
        name: "Console token",
        value: tok[1],
      });
      await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "button",
        name: "Submit console token",
      });
      const score = await checkSuccess(pw.activePage(), task.success);
      assert.equal(score.ok, true, `Arm E console-token-grounding: ${score.failures}`);
    }

    // 2g. network-failed-url-grounding
    {
      const task = tasks.get("network-failed-url-grounding");
      await pw.callToolRaw("playwright_open", { url: `${base}/${task.fixture}` });
      await pw.callToolRaw("playwright_network", { action: "clear" });
      await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "button",
        name: "Run diagnostics",
      });
      await pw.callToolRaw("playwright_wait_for", { network_idle_ms: 100 });
      const netText = (
        await pw.callToolRaw("playwright_network", {
          action: "list",
          failed_only: true,
        })
      ).text;
      const urlMatch = netText.match(/missing-endpoint-[0-9]+\.json/);
      assert.ok(urlMatch, `expected failed json endpoint in pw network: ${netText}`);
      await pw.callToolRaw("playwright_act", {
        action: "fill",
        role: "textbox",
        name: "Failed endpoint",
        value: urlMatch[0],
      });
      await pw.callToolRaw("playwright_act", {
        action: "click",
        role: "button",
        name: "Submit failed endpoint",
      });
      const score = await checkSuccess(pw.activePage(), task.success);
      assert.equal(score.ok, true, `Arm E network-failed-url-grounding: ${score.failures}`);
    }
  } finally {
    await pw.close();
  }
});
