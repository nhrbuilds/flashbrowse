import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import {
  classifyFailure,
  isDoneResponse,
  mapMcpToolsToOpenAi,
  resolveEffectiveMaxTurns,
  runAgentLoop,
  validateArmConfiguration,
} from "../lib/agent.js";
import { chat, parseRetryAfterMs } from "../lib/llm.js";
import { McpClient } from "../lib/mcp.js";
import { PlaywrightDriver, validatePlaywrightUrl } from "../lib/playwright-driver.js";
import { compileEvaluateExpression, validateCriterion } from "../lib/success.js";

function makeMockMcpTools() {
  const names = [
    "browser_open",
    "browser_act",
    "browser_snapshot",
    "browser_extract_markdown",
    "browser_evaluate",
    "browser_screenshot",
    "browser_tabs",
    "browser_storage_state",
    "browser_upload",
    "browser_downloads",
    "browser_fill_form",
    "browser_navigate",
    "browser_wait_for",
    "browser_console",
    "browser_network",
    "browser_route",
    "browser_contexts",
    "browser_emulate",
    "browser_pdf",
    "browser_mouse",
    "browser_locator",
    "browser_find",
    "browser_verify",
    "browser_cookies",
    "browser_web_storage",
  ];

  return names.map((name) => ({
    name,
    description: `${name} desc`,
    inputSchema:
      name === "browser_emulate"
        ? {
            type: "object",
            properties: { reset: { type: "boolean", default: false } },
            additionalProperties: false,
          }
        : { type: "object", properties: {} },
  }));
}

function makeOpenAiTools() {
  return mapMcpToolsToOpenAi(makeMockMcpTools(), { excludeTools: [] }).tools;
}

test("mapMcpToolsToOpenAi supports full, minimal, and excludeTools", () => {
  const mcpTools = makeMockMcpTools();

  const defFull = mapMcpToolsToOpenAi(mcpTools);
  assert.equal(defFull.tools.length, 24);
  assert.equal(defFull.exposedToolNames.includes("browser_evaluate"), false);
  assert.ok(defFull.toolSchemaChars > 100);

  const allFull = mapMcpToolsToOpenAi(mcpTools, {
    toolSet: "full",
    excludeTools: [],
  });
  assert.equal(allFull.tools.length, 25);
  assert.ok(allFull.exposedToolNames.includes("browser_evaluate"));
  assert.ok(allFull.exposedToolNames.includes("browser_snapshot"));

  const min = mapMcpToolsToOpenAi(mcpTools, { toolSet: "minimal" });
  assert.deepEqual(min.exposedToolNames, ["browser_open", "browser_act"]);

  assert.throws(
    () => mapMcpToolsToOpenAi(mcpTools, { toolSet: "bogus" }),
    /unknown --tool-set/,
  );
  const emulate = allFull.tools.find((tool) => tool.function.name === "browser_emulate");
  assert.equal(emulate.function.parameters.properties.reset.type, "boolean");
  assert.throws(
    () => mapMcpToolsToOpenAi(mcpTools, { excludeTools: ["browser_missing"], strictExclusions: true }),
    /unknown MCP tool/,
  );
  assert.throws(
    () => mapMcpToolsToOpenAi([...mcpTools, mcpTools[0]]),
    /duplicate tool/,
  );
  assert.throws(
    () => mapMcpToolsToOpenAi(mcpTools.slice(1), { toolSet: "minimal" }),
    /missing minimal tools/,
  );
});
test("Playwright tool sets validate explicit exclusions and keep a usable minimal contract", () => {
  const driver = new PlaywrightDriver();
  const minimal = driver.toolDefinitions({ toolSet: "minimal" });
  assert.deepEqual(minimal.exposedToolNames, ["playwright_open", "playwright_act"]);
  assert.throws(
    () => driver.toolDefinitions({ excludeTools: ["playwright_missing"], strictExclusions: true }),
    /unknown Playwright tool/,
  );
});

test("runAgentLoop pushes assistant message once per multi-tool turn and strips usage", async () => {
  const recordedPayloads = [];
  let turn = 0;

  const result = await runAgentLoop({
    task: { id: "multi", goal: "Fill two fields" },
    arm: "a",
    maxTurns: 4,
    model: "test-model",
    tools: makeOpenAiTools(),
    initialObservation: "[1] Textbox: Name\n[2] Combobox: Country",
    executeTool: async (name, args) => ({
      ok: true,
      text: `after:${name}:${args.action_id}`,
    }),
    chatFn: async (_model, messages) => {
      recordedPayloads.push(structuredClone(messages));
      turn++;
      if (turn === 1) {
        return {
          message: {
            role: "assistant",
            content: "DONE should be ignored while tool_calls exist",
            usage: { prompt_tokens: 999 },
            tool_calls: [
              {
                id: "call_a",
                type: "function",
                function: {
                  name: "browser_act",
                  arguments: JSON.stringify({ action_id: 1, action: "fill", value: "Ada" }),
                },
              },
              {
                id: "call_b",
                type: "function",
                function: {
                  name: "browser_act",
                  arguments: JSON.stringify({ action_id: 2, action: "select", value: "France" }),
                },
              },
            ],
          },
          usage: { prompt_tokens: 100, completion_tokens: 25 },
        };
      }

      return {
        message: { role: "assistant", content: "DONE" },
        usage: { prompt_tokens: 150, completion_tokens: 5 },
      };
    },
  });

  assert.equal(result.turns, 2);
  assert.equal(result.toolCalls, 2);
  assert.equal(result.toolErrors, 0);
  assert.equal(result.inputTokens, 250);
  assert.equal(result.outputTokens, 30);
  assert.equal(result.reachedMaxTurns, false);

  const turn2Msgs = recordedPayloads[1];
  assert.equal(turn2Msgs.length, 5);
  assert.equal(turn2Msgs[0].role, "system");
  assert.equal(turn2Msgs[1].role, "user");
  assert.equal(turn2Msgs[2].role, "assistant");
  assert.equal(turn2Msgs[2].tool_calls.length, 2);
  assert.equal("usage" in turn2Msgs[2], false);
  assert.deepEqual(turn2Msgs[3], {
    role: "tool",
    tool_call_id: "call_a",
    content: "after:browser_act:1",
  });
  assert.deepEqual(turn2Msgs[4], {
    role: "tool",
    tool_call_id: "call_b",
    content: "after:browser_act:2",
  });
});

test("runAgentLoop preserves multi-tool results for a browser_emulate reset call", async () => {
  const selected = makeOpenAiTools();
  const calls = [];
  let turn = 0;
  const result = await runAgentLoop({
    task: { id: "reset-contract", goal: "Reset emulation, then click the button" },
    arm: "a",
    maxTurns: 3,
    model: "test-model",
    tools: selected,
    initialObservation: "[1] Button: Continue",
    executeTool: async (name, args) => {
      calls.push({ name, args });
      return { ok: true, text: `ok:${name}` };
    },
    chatFn: async () => {
      turn++;
      if (turn === 1) {
        return {
          message: {
            role: "assistant",
            content: null,
            tool_calls: [
              {
                id: "reset",
                type: "function",
                function: { name: "browser_emulate", arguments: JSON.stringify({ reset: true }) },
              },
              {
                id: "click",
                type: "function",
                function: { name: "browser_act", arguments: JSON.stringify({ action: "click", action_id: 1 }) },
              },
            ],
          },
          usage: {},
        };
      }
      return { message: { role: "assistant", content: "DONE" }, usage: {} };
    },
  });

  assert.equal(result.toolErrors, 0);
  assert.deepEqual(calls, [
    { name: "browser_emulate", args: { reset: true } },
    { name: "browser_act", args: { action: "click", action_id: 1 } },
  ]);
});

test("runAgentLoop returns unexposed tool calls without executing them", async () => {
  const selected = makeOpenAiTools().filter((tool) => tool.function.name === "browser_act");
  let executed = false;
  let turn = 0;
  const result = await runAgentLoop({
    task: { id: "exposed-tools", goal: "Do not call hidden tools" },
    arm: "a",
    maxTurns: 2,
    model: "test-model",
    tools: selected,
    initialObservation: "[1] Button: Continue",
    executeTool: async () => {
      executed = true;
      return { ok: true, text: "unexpected" };
    },
    chatFn: async (_model, messages) => {
      turn++;
      if (turn === 1) {
        return {
          message: {
            role: "assistant",
            content: null,
            tool_calls: [
              {
                id: "hidden",
                type: "function",
                function: { name: "browser_evaluate", arguments: "{}" },
              },
            ],
          },
          usage: {},
        };
      }
      assert.match(messages.at(-1).content, /was not exposed/);
      return { message: { role: "assistant", content: "DONE" }, usage: {} };
    },
  });

  assert.equal(executed, false);
  assert.equal(result.toolErrors, 1);
});

test("runAgentLoop returns malformed args and tool errors to the model without crashing", async () => {
  let turn = 0;
  const seenToolResults = [];

  const result = await runAgentLoop({
    task: { id: "recover", goal: "Recover from bad call" },
    arm: "a",
    maxTurns: 4,
    model: "test-model",
    tools: makeOpenAiTools(),
    initialObservation: "[1] Button: Go",
    executeTool: async (_name, args) => {
      if (args.action_id === 999) {
        return { ok: false, text: "action_id 999 not found" };
      }

      return { ok: true, text: "clicked ok" };
    },
    chatFn: async (_model, messages) => {
      turn++;
      if (turn === 1) {
        return {
          message: {
            role: "assistant",
            content: null,
            tool_calls: [
              {
                id: "bad_json",
                type: "function",
                function: { name: "browser_act", arguments: "{not valid json" },
              },
              {
                id: "bad_id",
                type: "function",
                function: {
                  name: "browser_act",
                  arguments: JSON.stringify({ action: "click", action_id: 999 }),
                },
              },
            ],
          },
          usage: { prompt_tokens: 50, completion_tokens: 20 },
        };
      }
      for (const m of messages) {
        if (m.role === "tool") seenToolResults.push(m);
      }

      return {
        message: { role: "assistant", content: "DONE" },
        usage: { prompt_tokens: 60, completion_tokens: 5 },
      };
    },
  });

  assert.equal(result.turns, 2);
  assert.equal(result.toolCalls, 2);
  assert.equal(result.toolErrors, 2);
  assert.equal(seenToolResults.length, 2);
  assert.match(seenToolResults[0].content, /^TOOL_ERROR: invalid JSON arguments/);
  assert.equal(seenToolResults[1].content, "TOOL_ERROR: action_id 999 not found");
});

test("validateArmConfiguration keeps dump arms observation-only", () => {
  const tasks = [{ id: "t1", max_turns: 8 }];
  assert.equal(
    resolveEffectiveMaxTurns(tasks[0], { maxTurns: 1, maxTurnsExplicit: true }),
    1,
  );
  assert.equal(
    resolveEffectiveMaxTurns(tasks[0], { maxTurns: 8, maxTurnsExplicit: false }),
    8,
  );

  for (const arm of ["flat", "b", "c", "d"]) {
    assert.throws(
      () => validateArmConfiguration({ arm, toolSet: "full" }, tasks),
      /observation-only/,
    );
  }
  assert.doesNotThrow(() => validateArmConfiguration({ arm: "a", toolSet: "full" }, tasks));
  assert.doesNotThrow(() => validateArmConfiguration({ arm: "e", toolSet: "full" }, tasks));
});

test("classifyFailure assigns deterministic taxonomy categories", () => {
  assert.deepEqual(classifyFailure({ success: true }), {
    failure_category: null,
    failure_detail: null,
  });

  const timeoutErr = new Error("request timed out");
  timeoutErr.category = "timeout";
  assert.equal(
    classifyFailure({ success: false, fatalError: timeoutErr }).failure_category,
    "timeout",
  );

  const modelErr = new Error("HTTP 429");
  modelErr.category = "model_error";
  assert.equal(
    classifyFailure({ success: false, fatalError: modelErr }).failure_category,
    "model_error",
  );

  assert.equal(
    classifyFailure({ success: false, fatalError: new Error("proc died") })
      .failure_category,
    "harness_error",
  );
  assert.equal(
    classifyFailure({ success: false, reachedMaxTurns: true, toolErrors: 1 })
      .failure_category,
    "max_turns",
  );
  assert.equal(
    classifyFailure({ success: false, reachedMaxTurns: false, toolErrors: 1 })
      .failure_category,
    "tool_error",
  );
  assert.equal(
    classifyFailure({
      success: false,
      reachedMaxTurns: false,
      toolErrors: 0,
      scoreFailures: ["dom_text #out"],
    }).failure_category,
    "grounding",
  );
});

test("classifyFailure separates no-tool-call and dry-run rows", () => {
  // A run that used no tools is never a live-tool result, so it gets its own
  // category instead of being filed as a grounding failure.
  assert.equal(
    classifyFailure({
      success: false,
      noToolCalls: true,
      noToolCallsDetail: "no tool calls were made",
    }).failure_category,
    "no_tool_calls",
  );
  // Dry runs never execute tools, so they are not grounding failures either.
  assert.equal(
    classifyFailure({
      success: false,
      dryRun: true,
      noToolCalls: true,
      noToolCallsDetail: "dry run",
    }).failure_category,
    "dry_run",
  );
  assert.equal(
    classifyFailure({ success: false, dryRun: true, scoreFailures: ["dom_text"] })
      .failure_category,
    "dry_run",
  );
  // A pass is still a pass.
  assert.deepEqual(classifyFailure({ success: true, noToolCalls: true }), {
    failure_category: null,
    failure_detail: null,
  });
});

test("validateCriterion and compileEvaluateExpression catch invalid kinds and syntax", () => {
  assert.equal(
    validateCriterion({ kind: "dom_text", selector: "#a", equals: "x" }).ok,
    true,
  );
  assert.equal(
    validateCriterion({ kind: "dom_text", selector: "#a", includes: "x" }).ok,
    true,
  );
  assert.equal(
    validateCriterion({
      kind: "element_state",
      selector: "#b",
      prop: "value",
      equals: "y",
    }).ok,
    true,
  );
  assert.equal(
    validateCriterion({ kind: "evaluate", expression: "1 + 1 === 2" }).ok,
    true,
  );

  assert.equal(validateCriterion({ kind: "bogus" }).ok, false);
  assert.equal(validateCriterion({ kind: "dom_text" }).ok, false);
  // A selector-only criterion would pass on presence alone, so it is invalid.
  assert.equal(validateCriterion({ kind: "dom_text", selector: "#a" }).ok, false);
  assert.equal(
    validateCriterion({ kind: "element_state", selector: "#b" }).ok,
    false,
  );
  assert.equal(
    validateCriterion({ kind: "evaluate", expression: "((broken" }).ok,
    false,
  );
  assert.throws(() => compileEvaluateExpression("  "), /non-empty/);
});

test("parseRetryAfterMs and chat() handle 429 + 5xx retries and non-retryable 400", async (t) => {
  assert.equal(parseRetryAfterMs("2"), 2000);
  assert.equal(parseRetryAfterMs("0"), 0);
  assert.equal(parseRetryAfterMs("120"), 60_000);
  const futureDate = new Date(10_000 + 3500).toUTCString();
  assert.equal(parseRetryAfterMs(futureDate, 10_000), 3000);
  assert.equal(parseRetryAfterMs("not-a-date"), null);

  let mode = "retry_sequence";
  let hits = 0;
  const server = http.createServer((req, res) => {
    req.resume();
    req.on("end", () => {
      hits++;
      if (mode === "bad_request") {
        res.writeHead(400, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ error: { message: "bad model" } }));

        return;
      }
      if (hits === 1) {
        res.writeHead(429, {
          "Content-Type": "application/json",
          "Retry-After": "0",
        });
        res.end(JSON.stringify({ error: "rate limited" }));

        return;
      }
      if (hits === 2) {
        res.writeHead(503, { "Content-Type": "text/html" });
        res.end("<html><body>Service Unavailable</body></html>");

        return;
      }
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          choices: [{ message: { role: "assistant", content: "DONE" } }],
          usage: { prompt_tokens: 12, completion_tokens: 3 },
        }),
      );
    });
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const prevBase = process.env.LLM_BASE_URL;
  const prevKey = process.env.OPENAI_API_KEY;
  process.env.LLM_BASE_URL = `http://127.0.0.1:${port}/v1`;
  process.env.OPENAI_API_KEY = "test-key";

  t.after(() => {
    server.close();
    if (prevBase == null) delete process.env.LLM_BASE_URL;
    else process.env.LLM_BASE_URL = prevBase;
    if (prevKey == null) delete process.env.OPENAI_API_KEY;
    else process.env.OPENAI_API_KEY = prevKey;
  });

  const sleeps = [];
  const res = await chat(
    "mock-model",
    [{ role: "user", content: "hi" }],
    [],
    {
      maxRetries: 4,
      baseDelayMs: 5,
      sleepImpl: async (ms) => {
        sleeps.push(ms);
      },
    },
  );
  assert.equal(hits, 3);
  assert.equal(sleeps.length, 2);
  assert.equal(sleeps[0], 0);
  assert.equal(res.message.content, "DONE");
  assert.equal("usage" in res.message, false);
  assert.equal(res.usage.prompt_tokens, 12);

  mode = "bad_request";
  hits = 0;
  await assert.rejects(
    () =>
      chat("mock-model", [{ role: "user", content: "hi" }], [], {
        maxRetries: 3,
        baseDelayMs: 5,
        sleepImpl: async () => {},
      }),
    (err) => err.category === "model_error" && err.status === 400 && hits === 1,
  );
});

test("runAgentLoop handles trailing DONE and nudges non-DONE text-only turns", async () => {
  assert.equal(isDoneResponse("DONE"), true);
  assert.equal(isDoneResponse("Confirmed 5 links.\nDONE"), true);
  assert.equal(isDoneResponse("**DONE**"), true);
  assert.equal(isDoneResponse("Done with the header, now the footer"), false);
  assert.equal(isDoneResponse("DONE\nstill checking the footer"), false);
  assert.equal(isDoneResponse("Still working on it."), false);
  assert.equal(isDoneResponse(""), false);

  const seenMessages = [];
  let turn = 0;
  const res = await runAgentLoop({
    task: { id: "nudge", goal: "Confirm link" },
    arm: "a",
    maxTurns: 3,
    model: "mock",
    tools: makeOpenAiTools(),
    initialObservation: "[1] Link: Docs",
    executeTool: async () => ({ ok: true, text: "" }),
    chatFn: async (_model, messages) => {
      seenMessages.push(structuredClone(messages));
      turn++;
      if (turn === 1) {
        return {
          message: { role: "assistant", content: "I see the Docs link." },
          usage: { prompt_tokens: 10, completion_tokens: 5 },
        };
      }

      return {
        message: { role: "assistant", content: "Confirmed.\nDONE" },
        usage: { prompt_tokens: 20, completion_tokens: 4 },
      };
    },
  });

  assert.equal(res.turns, 2);
  assert.equal(res.reachedMaxTurns, false);
  assert.equal(res.initialObservationChars, "[1] Link: Docs".length);
  assert.equal(res.observationChars, "[1] Link: Docs".length);
  assert.equal(seenMessages[1][seenMessages[1].length - 1].role, "user");
});

test("chat() fails fast on malformed 200 payload and retries OpenRouter 200 wrapped 429", async (t) => {
  let mode = "malformed200";
  let hits = 0;
  const server = http.createServer((req, res) => {
    req.resume();
    req.on("end", () => {
      hits++;
      if (mode === "malformed200") {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ ok: true }));

        return;
      }
      if (hits === 1) {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            error: { code: 429, message: "upstream rate limit" },
          }),
        );

        return;
      }
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          choices: [{ message: { role: "assistant", content: "DONE" } }],
          usage: { prompt_tokens: 8, completion_tokens: 2 },
        }),
      );
    });
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const prevBase = process.env.LLM_BASE_URL;
  const prevKey = process.env.OPENAI_API_KEY;
  process.env.LLM_BASE_URL = `http://127.0.0.1:${port}/v1`;
  process.env.OPENAI_API_KEY = "test-key";

  t.after(() => {
    server.close();
    if (prevBase == null) delete process.env.LLM_BASE_URL;
    else process.env.LLM_BASE_URL = prevBase;
    if (prevKey == null) delete process.env.OPENAI_API_KEY;
    else process.env.OPENAI_API_KEY = prevKey;
  });

  await assert.rejects(
    () =>
      chat("mock-model", [{ role: "user", content: "hi" }], [], {
        maxRetries: 4,
        baseDelayMs: 5,
        sleepImpl: async () => {},
      }),
    (err) => err.category === "model_error" && hits === 1,
  );

  mode = "wrapped429";
  hits = 0;
  const res = await chat("mock-model", [{ role: "user", content: "hi" }], [], {
    maxRetries: 3,
    baseDelayMs: 5,
    sleepImpl: async () => {},
  });
  assert.equal(hits, 2);
  assert.equal(res.message.content, "DONE");
});

test("runAgentLoop feeds tool failures back and aborts only on harness errors", async () => {
  const seen = [];
  let turn = 0;
  const result = await runAgentLoop({
    task: { id: "tool-failure", goal: "Open the page" },
    arm: "a",
    maxTurns: 3,
    model: "test-model",
    tools: makeOpenAiTools(),
    initialObservation: "[1] Button: Open",
    executeTool: async () => {
      throw new Error("mcp request 'tools/call' timed out after 120000ms");
    },
    chatFn: async (_model, messages) => {
      turn++;
      if (turn === 1) {
        seen.push(structuredClone(messages));

        return {
          message: {
            role: "assistant",
            content: "",
            tool_calls: [
              {
                id: "call_a",
                type: "function",
                function: {
                  name: "browser_act",
                  arguments: JSON.stringify({ action_id: 1, action: "click" }),
                },
              },
            ],
          },
          usage: { prompt_tokens: 10, completion_tokens: 5 },
        };
      }

      return {
        message: { role: "assistant", content: "DONE" },
        usage: { prompt_tokens: 20, completion_tokens: 1 },
      };
    },
  });
  assert.equal(result.toolErrors, 1);
  assert.equal(result.turns, 2);
  const toolMessage = result.messages.find((m) => m.role === "tool");
  assert.match(toolMessage.content, /^TOOL_ERROR: .*timed out/);

  const harness = new Error("mcp server exited unexpectedly (code 1)");
  harness.category = "harness_error";
  await assert.rejects(
    () =>
      runAgentLoop({
        task: { id: "harness", goal: "Open the page" },
        arm: "a",
        maxTurns: 1,
        model: "test-model",
        tools: makeOpenAiTools(),
        initialObservation: "",
        executeTool: async () => {
          throw harness;
        },
        chatFn: async () => ({
          message: {
            role: "assistant",
            content: "",
            tool_calls: [
              {
                id: "call_b",
                type: "function",
                function: { name: "browser_open", arguments: "{}" },
              },
            ],
          },
          usage: { prompt_tokens: 1, completion_tokens: 1 },
        }),
      }),
    /exited unexpectedly/,
  );
});

test(
  "McpClient handles -32602 tool_error, timeout, unexpected exit, missing binary, and closeAsync",
  { concurrency: false },
  async (t) => {
  const missing = new McpClient("/nonexistent-flashbrowse-binary-xyz");
  t.after(() => missing.closeAsync());
  await assert.rejects(
    () => missing.initialize(),
    (err) => err.category === "harness_error",
  );

  const tmpDir = await mkdtemp(path.join(os.tmpdir(), "mcp-client-test-"));
  const serverScript = path.join(tmpDir, "fake-mcp.mjs");
  await writeFile(
    serverScript,
    `import readline from "node:readline";
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.id == null) return;
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { capabilities: {} } }) + "\\n");
  } else if (msg.method === "tools/call") {
    if (msg.params.name === "invalid_params") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32602, message: "bad param" } }) + "\\n");
    } else if (msg.params.name === "internal_error") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32603, message: "internal failure" } }) + "\\n");
    } else if (msg.params.name === "slow_call") {
      setTimeout(() => {}, 5000);
    } else if (msg.params.name === "crash_now") {
      process.exit(1);
    }
  }
});
`,
  );

  const wrapperBin = path.join(tmpDir, "fake-mcp-bin.sh");
  await writeFile(
    wrapperBin,
    `#!/usr/bin/env sh
exec "${process.execPath}" "${serverScript}" "$@"
`,
    { mode: 0o755 },
  );

  t.after(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  const client = new McpClient(wrapperBin);
  try {
    await client.initialize();
    const invalid = await client.callToolRaw("invalid_params", {});
    assert.equal(invalid.ok, false);
    assert.equal(invalid.category, "tool_error");
    assert.equal(invalid.text, "bad param");

    // An internal JSON-RPC error is still a failed tool call, not a dead session.
    const internal = await client.callToolRaw("internal_error", {});
    assert.equal(internal.ok, false);
    assert.equal(internal.category, "tool_error");
    assert.equal(internal.text, "internal failure");

    await assert.rejects(
      () => client.request("tools/call", { name: "slow_call", arguments: {} }, { timeoutMs: 60 }),
      (err) => err.category === "timeout",
    );

    await assert.rejects(
      () => client.callToolRaw("crash_now", {}),
      (err) => err.category === "harness_error",
    );
  } finally {
    await client.closeAsync();
  }
});

test("PlaywrightDriver enforces URL allowlist, wait_for validation, dialog rules, and auto-dismisses unhandled dialogs", async () => {
  assert.equal(validatePlaywrightUrl("file:///etc/passwd").ok, false);
  assert.equal(validatePlaywrightUrl("javascript:alert(1)").ok, false);
  assert.equal(validatePlaywrightUrl("https://example.com").ok, true);

  const pw = new PlaywrightDriver();
  try {
    await pw.launch();
    const blocked = await pw.callToolRaw("playwright_open", { url: "file:///etc/passwd" });
    assert.equal(blocked.ok, false);
    assert.equal(blocked.category, "tool_error");

    const emptyWait = await pw.callToolRaw("playwright_wait_for", { text: "   " });
    assert.equal(emptyWait.ok, false);
    assert.equal(emptyWait.category, "tool_error");

    const html = encodeURIComponent(
      `<button id="b" onclick="window.res = window.prompt('hi')">Go</button>`,
    );
    await pw.callToolRaw("playwright_open", { url: `data:text/html,${html}` });

    const badDialog = await pw.callToolRaw("playwright_act", {
      action: "click",
      selector: "#b",
      dialog_action: "dismiss",
      prompt_text: "x",
    });
    assert.equal(badDialog.ok, false);
    assert.equal(badDialog.category, "tool_error");

    // Unhandled alert/prompt should auto-dismiss quickly without timing out for 10s.
    const autoDismissed = await pw.callToolRaw("playwright_act", {
      action: "click",
      selector: "#b",
    });
    assert.equal(autoDismissed.ok, true);
    assert.equal(await pw.activePage().evaluate(() => window.res), null);

    // Closing the last tab must not brick the session: the next action or open
    // creates a fresh page instead of throwing "no active page".
    const closed = await pw.callToolRaw("playwright_tabs", {
      action: "close",
      index: 0,
    });
    assert.equal(closed.ok, true);
    assert.equal(closed.text, "Tab closed");
    const reopened = await pw.callToolRaw("playwright_open", {
      url: "data:text/html,<h1>reopened</h1>",
    });
    assert.equal(reopened.ok, true);
    assert.match(reopened.text, /reopened/);
  } finally {
    await pw.close();
  }
});
