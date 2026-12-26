import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { constants as fsConstants } from "node:fs";
import { access, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const evalDir = path.join(__dirname, "..");
const repoRoot = path.join(evalDir, "..");
const fixturesDir = path.join(repoRoot, "crates", "flashbrowse-core", "tests", "fixtures");
const releaseBin = path.join(repoRoot, "target", "release", "flashbrowse");

async function startFixtureServer() {
  const server = http.createServer(async (req, res) => {
    const reqPath = (req.url ?? "/").split("?")[0].replace(/^\/+/, "") || "index.html";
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

function runProcess(cmd, args, { env = {}, cwd = evalDir } = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(cmd, args, {
      cwd,
      env: { ...process.env, ...env },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => {
      stdout += d.toString();
    });
    child.stderr.on("data", (d) => {
      stderr += d.toString();
    });
    child.on("error", reject);
    child.on("exit", (code) => {
      resolve({ code, stdout, stderr });
    });
  });
}

test(
  "e2e fake LLM server drives Arm A multi-tool turn and Arm E Playwright baseline",
  { concurrency: false },
  async (t) => {
  await access(releaseBin, fsConstants.X_OK);

  const tmpDir = await mkdtemp(path.join(os.tmpdir(), "flashbrowse-eval-e2e-"));
  const fixtureServer = await startFixtureServer();
  const fixturePort = fixtureServer.address().port;
  const base = `http://127.0.0.1:${fixturePort}`;

  const requests = [];
  let mode = "arm-a";

  const llmServer = http.createServer((req, res) => {
    const pathOnly = (req.url ?? "").split("?")[0];
    if (req.method !== "POST" || !pathOnly.endsWith("/chat/completions")) {
      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: { message: "not found" } }));

      return;
    }

    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf8");
      if (!raw.trim()) {
        res.writeHead(400, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ error: { message: "empty completion body" } }));

        return;
      }

      let body;
      try {
        body = JSON.parse(raw);
      } catch {
        res.writeHead(400, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ error: { message: "invalid completion json" } }));

        return;
      }
      requests.push(body);

      if (mode === "arm-a") {
        if (requests.length === 1) {
          const userMsg = body.messages[1].content;
          const nameMatch = userMsg.match(/\[(\d+)\]\s+Textbox:\s+"Name"/i);
          const countryMatch = userMsg.match(/\[(\d+)\]\s+Combobox:\s+"Country"/i);
          assert.ok(nameMatch, `expected Name textbox id in:\n${userMsg}`);
          assert.ok(countryMatch, `expected Country combobox id in:\n${userMsg}`);

          const message = {
            role: "assistant",
            content: null,
            tool_calls: [
              {
                id: "call_fill_name",
                type: "function",
                function: {
                  name: "browser_act",
                  arguments: JSON.stringify({
                    action: "fill",
                    action_id: Number(nameMatch[1]),
                    value: "Grace",
                  }),
                },
              },
              {
                id: "call_select_country",
                type: "function",
                function: {
                  name: "browser_act",
                  arguments: JSON.stringify({
                    action: "select",
                    action_id: Number(countryMatch[1]),
                    value: "France",
                  }),
                },
              },
            ],
          };
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(
            JSON.stringify({
              choices: [{ message }],
              usage: { prompt_tokens: 210, completion_tokens: 45 },
            }),
          );

          return;
        }

        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            choices: [{ message: { role: "assistant", content: "DONE" } }],
            usage: { prompt_tokens: 340, completion_tokens: 4 },
          }),
        );

        return;
      }

      if (mode === "arm-e") {
        if (requests.length === 1) {
          const message = {
            role: "assistant",
            content: null,
            tool_calls: [
              {
                id: "pw_fill",
                type: "function",
                function: {
                  name: "playwright_act",
                  arguments: JSON.stringify({
                    action: "fill",
                    role: "textbox",
                    name: "Name",
                    value: "Grace",
                  }),
                },
              },
              {
                id: "pw_select",
                type: "function",
                function: {
                  name: "playwright_act",
                  arguments: JSON.stringify({
                    action: "select",
                    role: "combobox",
                    name: "Country",
                    value: "France",
                  }),
                },
              },
            ],
          };
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(
            JSON.stringify({
              choices: [{ message }],
              usage: { prompt_tokens: 180, completion_tokens: 40 },
            }),
          );

          return;
        }

        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            choices: [{ message: { role: "assistant", content: "DONE" } }],
            usage: { prompt_tokens: 260, completion_tokens: 4 },
          }),
        );
      }
    });
  });

  await new Promise((resolve) => llmServer.listen(0, "127.0.0.1", resolve));
  const llmPort = llmServer.address().port;

  t.after(async () => {
    fixtureServer.close();
    llmServer.close();
    await rm(tmpDir, { recursive: true, force: true });
  });

  const taskDir = path.join(tmpDir, "tasks");
  await mkdir(taskDir, { recursive: true });
  const taskFile = path.join(taskDir, "forms-multi.json");
  await writeFile(
    taskFile,
    JSON.stringify({
      id: "forms-multi-e2e",
      fixture: "forms.html",
      goal: "Set Name to Grace and Country to France.",
      success: [
        { kind: "element_state", selector: "#name", prop: "value", equals: "Grace" },
        { kind: "element_state", selector: "#country", prop: "value", equals: "fr" },
      ],
      max_turns: 4,
    }),
  );

  // 1. Arm A end-to-end against real release binary
  const armAOut = path.join(tmpDir, "arm-a.json");
  const armARun = await runProcess(
    "node",
    [
      "run.mjs",
      "--base",
      base,
      "--binary",
      releaseBin,
      "--tasks",
      taskFile,
      "--arm",
      "a",
      "--repeats",
      "1",
      "--model",
      "fake-llm",
      "--out",
      armAOut,
    ],
    {
      env: {
        LLM_BASE_URL: `http://127.0.0.1:${llmPort}/v1`,
        OPENAI_API_KEY: "test-key",
        OPENROUTER_API_KEY: "",
      },
    },
  );
  assert.equal(armARun.code, 0, `Arm A run failed:\n${armARun.stderr}\n${armARun.stdout}`);
  const reportA = JSON.parse(await readFile(armAOut, "utf8"));
  assert.equal(
    requests.length,
    2,
    `expected 2 LLM requests, stdout=${armARun.stdout}, run=${JSON.stringify(reportA.runs[0])}`,
  );

  // Request 1 verifies every MCP tool exposed (browser_evaluate excluded).
  const toolsA = requests[0].tools.map((tool) => tool.function.name);
  assert.equal(toolsA.length, 24);
  assert.equal(toolsA.includes("browser_evaluate"), false);

  // Request 2 verifies assistant pushed ONCE + two tool results in order + live state.
  const msgsA = requests[1].messages;
  assert.equal(msgsA.length, 5);
  assert.equal(msgsA[2].role, "assistant");
  assert.equal(msgsA[2].tool_calls.length, 2);
  assert.equal("usage" in msgsA[2], false);
  assert.equal(msgsA[3].role, "tool");
  assert.equal(msgsA[3].tool_call_id, "call_fill_name");
  assert.equal(msgsA[4].role, "tool");
  assert.equal(msgsA[4].tool_call_id, "call_select_country");
  assert.match(msgsA[4].content, /Grace/);
  assert.match(msgsA[4].content, /France \(selected\)/);

  assert.equal(reportA.runs.length, 1);
  assert.equal(reportA.runs[0].success, true);
  assert.equal(reportA.runs[0].failure_category, null);
  assert.equal(reportA.runs[0].turns, 2);
  assert.equal(reportA.runs[0].tool_calls, 2);
  assert.ok(reportA.runs[0].observation_chars > 0);
  assert.match(reportA.metadata.binary_sha256, /^[0-9a-f]{64}$/);
  assert.equal(reportA.metadata.exposed_tools.length, 24);
  assert.ok(reportA.metadata.tool_schema_chars > 0);

  // 2. Arm E end-to-end against real Playwright baseline
  mode = "arm-e";
  requests.length = 0;
  const armEOut = path.join(tmpDir, "arm-e.json");
  const armERun = await runProcess(
    "node",
    [
      "run.mjs",
      "--base",
      base,
      "--tasks",
      taskFile,
      "--arm",
      "e",
      "--repeats",
      "1",
      "--model",
      "fake-llm",
      "--out",
      armEOut,
    ],
    {
      env: {
        LLM_BASE_URL: `http://127.0.0.1:${llmPort}/v1`,
        OPENAI_API_KEY: "test-key",
        OPENROUTER_API_KEY: "",
      },
    },
  );
  assert.equal(armERun.code, 0, `Arm E run failed:\n${armERun.stderr}\n${armERun.stdout}`);
  assert.equal(requests.length, 2);

  const toolsE = requests[0].tools.map((tool) => tool.function.name);
  assert.ok(toolsE.includes("playwright_open"));
  assert.ok(toolsE.includes("playwright_act"));
  assert.equal(toolsE.some((n) => n.startsWith("browser_")), false);

  const msgsE = requests[1].messages;
  assert.equal(msgsE.length, 5);
  assert.equal(msgsE[2].role, "assistant");
  assert.equal(msgsE[2].tool_calls.length, 2);
  assert.equal(msgsE[3].tool_call_id, "pw_fill");
  assert.equal(msgsE[4].tool_call_id, "pw_select");

  const reportE = JSON.parse(await readFile(armEOut, "utf8"));
  assert.equal(reportE.runs.length, 1);
  assert.equal(reportE.runs[0].success, true);
  assert.equal(reportE.runs[0].failure_category, null);
  assert.equal(reportE.runs[0].turns, 2);
  assert.equal(reportE.runs[0].tool_calls, 2);
  assert.ok(reportE.metadata.playwright_chromium_version);
});
