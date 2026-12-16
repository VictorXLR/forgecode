// Unit tests for the search environment. No forge binary, network or keys.
//   node --test benchmarks/rl/test.ts

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Evaluation } from "./env.ts";
import { baselineConfig, KNOBS, OFFLINE_SERVICES_URL, allowedValues, parseOverrides, renderKnobsToml, type Config } from "./knobs.ts";
import { parseSse } from "./meter.ts";
import { DEFAULT_PROFILE, MockEpisode } from "./mock_model.ts";
import { DEFAULT_WEIGHTS, reward, type EpisodeMetrics } from "./reward.ts";
import { styleScore } from "./runner.ts";
import { ablation, bootstrapInterval, greedy, halving, pairedDiffs } from "./search.ts";
import { loadTasks } from "./tasks.ts";

test("baseline keeps forge's shipped defaults and the offline services url", () => {
  const base = baselineConfig();
  assert.equal(base.tool_supported, true);
  assert.equal(base.tool_error_reflection, true);
  assert.equal(base.remote_services, OFFLINE_SERVICES_URL);
});

test("remote services stay offline unless external calls are allowed", () => {
  const knob = KNOBS.find((k) => k.id === "remote_services")!;
  assert.deepEqual(allowedValues(knob, false), [OFFLINE_SERVICES_URL]);
  assert.equal(allowedValues(knob, true).length, 2);
});

test("overrides parse to the knob's value type and reject unknown values", () => {
  const c = parseOverrides(["tool_supported=false", "max_read_lines=500", "reasoning_effort=high"]);
  assert.deepEqual(c, { tool_supported: false, max_read_lines: 500, reasoning_effort: "high" });
  assert.throws(() => parseOverrides(["max_read_lines=7"]));
  assert.throws(() => parseOverrides(["nope=1"]));
});

test("config renders as toml with tables and split keys", () => {
  const toml = renderKnobsToml({ ...baselineConfig(), compact_token_threshold: 50000, max_stdout_lines: 40 });
  assert.match(toml, /^tool_supported = true$/m);
  assert.match(toml, /^max_stdout_prefix_lines = 40$/m);
  assert.match(toml, /^max_stdout_suffix_lines = 40$/m);
  assert.match(toml, /^\[compact\]\ntoken_threshold = 50000$/m);
  assert.match(toml, /^\[reasoning\]\neffort = "medium"$/m);
});

test("reward ranks a pass above any cheaper fail", () => {
  const m: EpisodeMetrics = {
    success: true, style: 1, promptTokens: 60_000, completionTokens: 1_000, requests: 6,
    toolCalls: 5, toolErrors: 1, wallSecs: 30, timedOut: false, costUsd: 0,
  };
  const fail = { ...m, success: false, promptTokens: 1_000, requests: 1, toolErrors: 0 };
  assert.ok(reward(m) > reward(fail));
  assert.ok(reward({ ...m, promptTokens: 30_000 }) > reward(m));
  assert.equal(DEFAULT_WEIGHTS.success, 1);
});

test("bootstrap interval brackets the mean and is zero-width for constant data", () => {
  const ci = bootstrapInterval([0.1, 0.2, 0.3, 0.4, 0.5]);
  assert.ok(ci.low <= ci.mean && ci.mean <= ci.high);
  const flat = bootstrapInterval([0.2, 0.2, 0.2]);
  assert.ok(Math.abs(flat.high - flat.low) < 1e-12);
});

test("sse parsing joins streamed tool call arguments and keeps usage", () => {
  const sse = [
    'data: {"choices":[{"delta":{"content":"hi "}}]}',
    'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"read","arguments":"{\\"file_"}}]}}]}',
    'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"path\\":\\"a\\"}"}}]}}]}',
    'data: {"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":3}}',
    "data: [DONE]",
  ].join("\n");
  const r = parseSse(sse);
  assert.equal(r.content, "hi ");
  assert.deepEqual(r.toolCalls, [{ name: "read", arguments: '{"file_path":"a"}' }]);
  assert.deepEqual(r.usage, { prompt_tokens: 12, completion_tokens: 3 });
});

test("every task has a mock plan, a check and a unique id", () => {
  const tasks = loadTasks();
  assert.equal(new Set(tasks.map((t) => t.id)).size, tasks.length);
  for (const t of tasks) {
    assert.ok(t.mock.turns.length > 0, t.id);
    assert.ok(t.check.cmd || t.check.output_regex, t.id);
  }
});

test("a mock episode with no errors follows its plan and then finishes", () => {
  const task = loadTasks().find((t) => t.id === "read_version")!;
  const profile = { ...DEFAULT_PROFILE, p_bad_call: 0, p_loop: 0, p_forget: 0 };
  const ep = new MockEpisode(task.mock, "/ws", profile, 1);
  const tools = new Set(["read", "write", "patch", "shell", "fs_search", "todo_write"]);
  const msgs: any[] = [{ role: "user", content: task.prompt }];
  const first = ep.next(msgs, tools);
  assert.ok(first.tool_calls.length > 0);
  msgs.push({ role: "assistant", content: "", tool_calls: first.tool_calls });
  msgs.push({ role: "tool", content: "ok" });
  let last = first;
  for (let i = 0; i < 10 && last.tool_calls.length; i++) {
    last = ep.next(msgs, tools);
    msgs.push({ role: "assistant", content: last.content, tool_calls: last.tool_calls });
    if (last.tool_calls.length) msgs.push({ role: "tool", content: "ok" });
  }
  assert.equal(last.tool_calls.length, 0);
  assert.equal(last.content, task.mock.final);
});

test("style score counts uses_tool, shell patterns and parallel batches", () => {
  const rec = (calls: [string, object][]) =>
    ({ kind: "agent", content: "", toolCalls: calls.map(([name, args]) => ({ name, arguments: JSON.stringify(args) })) }) as any;
  const records = [rec([["read", {}], ["read", {}]]), rec([["shell", { command: "cat x" }]])];
  assert.equal(styleScore([{ name: "a", kind: "uses_tool", tool: "read" }], records), 1);
  assert.equal(styleScore([{ name: "b", kind: "no_shell_match", pattern: "\\bcat\\b" }], records), 0);
  assert.equal(styleScore([{ name: "c", kind: "parallel_calls", min: 2 }], records), 1);
});

// A synthetic evaluator: reward is a fixed function of the config plus
// per-seed noise, so the search's choices can be checked exactly.
function syntheticEnv(score: (c: Config) => number) {
  let calls = 0;
  return {
    get calls() {
      return calls;
    },
    async evaluate(config: Config, seeds = [1, 2, 3, 4]): Promise<Evaluation> {
      calls++;
      const full = { ...baselineConfig(), ...config };
      const episodes = seeds.map((seed) => ({
        taskId: "t", seed, reward: score(full) + ((seed * 37) % 7) / 1000,
      })) as any[];
      const meanReward = episodes.reduce((a, e) => a + e.reward, 0) / episodes.length;
      const label = KNOBS.filter((k) => full[k.id] !== baselineConfig()[k.id]).map((k) => `${k.id}=${full[k.id]}`).join(", ") || "baseline";
      return { config: full, label, episodes, meanReward, successRate: 1, meanTokens: 0, meanRequests: 0, meanToolErrors: 0, meanWallSecs: 0, totalCostUsd: 0 };
    },
  };
}

test("ablation, greedy and halving find the two changes that help", async () => {
  const env = syntheticEnv((c) =>
    0.5 + (c.max_read_lines === 500 ? 0.1 : 0) + (c.tool_error_reflection === false ? 0.05 : 0) - (c.tool_supported === false ? 0.2 : 0),
  );
  const abl = await ablation(env);
  assert.equal(abl.changes[0].label, "max_read_lines=500");
  assert.equal(abl.changes[1].label, "tool_error_reflection=false");
  assert.ok(abl.changes.at(-1)!.delta < -0.19);
  const gr = await greedy(env, abl);
  assert.equal(gr.best.config.max_read_lines, 500);
  assert.equal(gr.best.config.tool_error_reflection, false);
  assert.equal(gr.best.config.tool_supported, true);
  const h = await halving(env, [abl.baseline.config, gr.best.config, abl.changes[0].config], [1, 2], 2);
  assert.equal(h.winner.label, gr.best.label);
  assert.equal(h.rounds.at(-1)!.length, 1);
});

test("paired diffs only use task x seed pairs both configs ran", () => {
  const a = { episodes: [{ taskId: "t", seed: 1, reward: 1 }, { taskId: "t", seed: 2, reward: 1 }] } as any;
  const b = { episodes: [{ taskId: "t", seed: 1, reward: 0.5 }] } as any;
  assert.deepEqual(pairedDiffs(a, b), [0.5]);
});

test("cached prompt tokens are read from DeepSeek and OpenAI style usage", async () => {
  const { cachedTokens } = await import("./meter.ts");
  assert.equal(cachedTokens({ prompt_tokens: 100, prompt_cache_hit_tokens: 80 }), 80);
  assert.equal(cachedTokens({ prompt_tokens: 100, prompt_tokens_details: { cached_tokens: 64 } }), 64);
  assert.equal(cachedTokens(undefined), 0);
});
