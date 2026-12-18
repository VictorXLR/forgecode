// forge harness search environment: command line.
//
//   node benchmarks/rl/cli.ts knobs
//   node benchmarks/rl/cli.ts run --set tool_error_reflection=false --seeds 3
//   node benchmarks/rl/cli.ts search --seeds 3
//   node benchmarks/rl/cli.ts search --provider deepseek --model <id> --price-in 0.1 --price-out 0.4 --yes-spend
//
// The default provider is the mock model: no network, no keys, no cost.

import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { HarnessEnv, type Evaluation } from "./env.ts";
import { baselineConfig, KNOBS, parseOverrides, allowedValues } from "./knobs.ts";
import type { Provider } from "./runner.ts";
import { ablation, compare, greedy, halving, reviewSlimConfig } from "./search.ts";
import { loadTasks } from "./tasks.ts";

const HERE = dirname(fileURLToPath(import.meta.url));

// poseAs: the provider id forge is told it talks to, so it shapes requests the
// way it would for that provider (the url always points at the local meter).
const PRESETS: Record<string, { baseUrl: string; apiKeyEnv?: string; paid: boolean; poseAs?: string }> = {
  deepseek: { baseUrl: "https://api.deepseek.com", apiKeyEnv: "DEEPSEEK_API_KEY", paid: true, poseAs: "deepseek" },
  openrouter: { baseUrl: "https://openrouter.ai/api/v1", apiKeyEnv: "OPENROUTER_API_KEY", paid: true },
  openai: { baseUrl: "https://api.openai.com/v1", apiKeyEnv: "OPENAI_API_KEY", paid: true },
  // vLLM, llama.cpp server, Ollama, LM Studio: anything OpenAI-compatible on this machine.
  local: { baseUrl: "http://127.0.0.1:8000/v1", paid: false },
};

const { positionals, values: args } = parseArgs({
  allowPositionals: true,
  options: {
    set: { type: "string", multiple: true, default: [] },
    tasks: { type: "string" },
    seeds: { type: "string", default: "2" },
    "confirm-rounds": { type: "string", default: "2" },
    parallelism: { type: "string", default: "4" },
    timeout: { type: "string", default: "300" },
    provider: { type: "string", default: "mock" },
    "base-url": { type: "string" },
    model: { type: "string" },
    "api-key-env": { type: "string" },
    "price-in": { type: "string" },
    "price-out": { type: "string" },
    "price-cached-in": { type: "string" },
    "context-length": { type: "string" },
    profile: { type: "string" },
    "pose-as": { type: "string" },
    "prompt-tokens-per-episode": { type: "string", default: "60000" },
    "output-tokens-per-episode": { type: "string", default: "3000" },
    "cache-hit-share": { type: "string", default: "0" },
    "yes-spend": { type: "boolean", default: false },
    "allow-external": { type: "boolean", default: false },
    forge: { type: "string" },
    out: { type: "string" },
    keep: { type: "boolean", default: false },
  },
});

function provider(): Provider {
  const name = args.provider!;
  if (name === "mock") {
    const profile = args.profile ? JSON.parse(readFileSync(args.profile, "utf8")) : undefined;
    return { kind: "mock", profile };
  }
  const preset = PRESETS[name] ?? { baseUrl: "", paid: true };
  const baseUrl = args["base-url"] ?? preset.baseUrl;
  if (!baseUrl) throw new Error(`--base-url is needed for provider ${name}`);
  if (!args.model) throw new Error("--model is needed for a real provider");
  if (preset.paid && !args["yes-spend"]) {
    throw new Error(
      `provider ${name} makes paid API calls. Run "estimate" first, then add --yes-spend to go ahead.`,
    );
  }
  return {
    kind: "upstream",
    baseUrl,
    model: args.model,
    apiKeyEnv: args["api-key-env"] ?? preset.apiKeyEnv,
    priceInPerMTok: args["price-in"] ? Number(args["price-in"]) : undefined,
    priceOutPerMTok: args["price-out"] ? Number(args["price-out"]) : undefined,
    priceCachedInPerMTok: args["price-cached-in"] ? Number(args["price-cached-in"]) : undefined,
    contextLength: args["context-length"] ? Number(args["context-length"]) : undefined,
  };
}

/** Mock runs pose as DeepSeek by default, the provider the search is aimed at. */
function poseAs(): string {
  if (args["pose-as"]) return args["pose-as"] === "generic" ? "rl_meter" : args["pose-as"];
  if (args.provider === "mock") return "deepseek";
  return PRESETS[args.provider!]?.poseAs ?? "rl_meter";
}

function seedsList(n: number): number[] {
  return Array.from({ length: n }, (_, i) => i + 1);
}

function makeEnv(outDir: string): HarnessEnv {
  const all = loadTasks();
  const ids = args.tasks?.split(",");
  const tasks = ids ? all.filter((t) => ids.includes(t.id)) : all;
  const p = provider();
  let done = 0;
  return new HarnessEnv({
    forgeBin: resolve(args.forge ?? process.env.FORGE_BIN ?? join(HERE, "../../target/debug/forge")),
    provider: p,
    timeoutSecs: Number(args.timeout),
    keepDir: args.keep ? join(outDir, "episodes") : undefined,
    forgeProviderId: poseAs(),
    tasks,
    seeds: seedsList(Number(args.seeds)),
    parallelism: Number(args.parallelism),
    cacheFile: join(outDir, "episodes.jsonl"),
    onEpisode: (label, ep, r) => {
      done++;
      process.stderr.write(
        `[${done}] ${label} | ${ep.taskId} s${ep.seed} | ${ep.metrics.success ? "pass" : "FAIL"} r=${r.toFixed(3)}\n`,
      );
    },
  });
}

const pct = (x: number) => `${Math.round(x * 100)}%`;
const f2 = (x: number) => x.toFixed(3);
const k = (x: number) => `${(x / 1000).toFixed(1)}k`;

function row(e: Evaluation): string {
  const cost = e.totalCostUsd > 0 ? `$${(e.totalCostUsd / e.episodes.length).toFixed(4)}` : "n/a";
  return `| ${e.label} | ${f2(e.meanReward)} | ${pct(e.successRate)} | ${k(e.meanTokens)} | ${e.meanRequests.toFixed(1)} | ${e.meanToolErrors.toFixed(2)} | ${e.meanWallSecs.toFixed(1)}s | ${cost} |`;
}

const HEADER = "| config | reward | success | tokens/ep | requests/ep | tool errors/ep | wall/ep | cost/ep |\n|---|---|---|---|---|---|---|---|";

function banner(): string {
  return args.provider === "mock"
    ? "> **MOCK RUN: not real results.** The model is the simulated one in mock_model.ts. Token counts are forge's real prompts measured by the meter (estimated at 4 chars per token); success and behaviour come from the mock profile's assumed rates, so this ranking says nothing about how a real model reacts.\n"
    : `> Real run: provider ${args.provider}, model ${args.model}.\n`;
}

async function cmdRun(outDir: string) {
  const env = makeEnv(outDir);
  const config = { ...baselineConfig(), ...parseOverrides(args.set!) };
  const base = await env.evaluate(baselineConfig());
  const e = await env.evaluate(config);
  const d = compare(e, base);
  const report = [
    "# forge harness run",
    banner(),
    HEADER,
    row(base),
    ...(e.label === base.label ? [] : [row(e)]),
    "",
    `Paired reward change vs baseline: ${f2(d.delta)} (90% interval ${f2(d.low)} to ${f2(d.high)})`,
  ].join("\n");
  writeFileSync(join(outDir, "report.md"), report + "\n");
  console.log(report);
}

async function cmdSearch(outDir: string) {
  const env = makeEnv(outDir);
  const allowExternal = args["allow-external"]!;
  const abl = await ablation(env, allowExternal);
  const gr = await greedy(env, abl);
  const finalists = [abl.baseline.config, gr.best.config, reviewSlimConfig(), ...abl.changes.slice(0, 3).map((c) => c.config)];
  const confirm = await halving(env, finalists, env.opts.seeds, Number(args["confirm-rounds"]));
  const winner = confirm.winner;
  // Baseline on the winner's seeds (mostly cached) for a paired comparison.
  const winnerSeeds = [...new Set(winner.episodes.map((e) => e.seed))];
  const baseAtWinner = await env.evaluate(baselineConfig(), winnerSeeds);
  const vsBase = compare(winner, baseAtWinner);
  const lines = [
    "# forge harness search",
    banner(),
    `Tasks: ${env.opts.tasks.map((t) => t.id).join(", ")}. Seeds per config in the ablation: ${env.opts.seeds.length}. Episodes run: ${env.episodesRun}.`,
    "",
    "## Winner",
    "",
    HEADER,
    row(winner),
    ...(winner.label !== "baseline" ? [row(baseAtWinner)] : []),
    "",
    winner.label === "baseline"
      ? "Nothing beat forge as shipped by more than the noise threshold."
      : `Paired reward change vs baseline over ${winner.episodes.length} episodes: ${f2(vsBase.delta)} (90% interval ${f2(vsBase.low)} to ${f2(vsBase.high)}).`,
    "",
    "## Ablation (one change at a time, paired against the baseline)",
    "",
    "| change | Δ reward | 90% interval | success | tokens/ep | requests/ep |",
    "|---|---|---|---|---|---|",
    `| baseline | 0 | | ${pct(abl.baseline.successRate)} | ${k(abl.baseline.meanTokens)} | ${abl.baseline.meanRequests.toFixed(1)} |`,
    ...abl.changes.map(
      (c) =>
        `| ${c.label} | ${f2(c.delta)} | ${f2(c.low)} to ${f2(c.high)} | ${pct(c.evaluation.successRate)} | ${k(c.evaluation.meanTokens)} | ${c.evaluation.meanRequests.toFixed(1)} |`,
    ),
    "",
    "## Greedy combination",
    "",
    ...gr.steps.map((s) => `- ${s.kept ? "kept" : "dropped"} ${s.added} (Δ vs current ${f2(s.deltaVsCurrent)})`),
    `- result: ${gr.best.label}`,
    "",
    "## Confirmation (successive halving, seeds double each round)",
    "",
    ...confirm.rounds.flatMap((r, i) => [`Round ${i + 1} (${r[0]?.episodes.length ?? 0} episodes per config):`, "", HEADER, ...r.map(row), ""]),
  ];
  writeFileSync(join(outDir, "report.md"), lines.join("\n") + "\n");
  writeFileSync(
    join(outDir, "results.json"),
    JSON.stringify({ provider: args.provider, ablation: abl, greedy: gr, confirm }, (key, v) => (key === "stdoutTail" ? undefined : v), 2),
  );
  console.log(lines.join("\n"));
}

/** Episode count of a full search, for cost planning. */
function cmdEstimate() {
  const tasks = (args.tasks?.split(",").length ?? loadTasks().length);
  const seeds = Number(args.seeds);
  const allowExternal = args["allow-external"]!;
  const ablationConfigs = 1 + KNOBS.reduce((a, kn) => a + allowedValues(kn, allowExternal).length - 1, 0);
  const greedyMax = ablationConfigs - 1;
  const finalists = 6;
  const rounds = Number(args["confirm-rounds"]);
  let confirmEpisodes = 0;
  let n = finalists;
  let s = seeds;
  for (let r = 0; r <= rounds && n >= 1; r++) {
    confirmEpisodes += n * s * tasks;
    if (n === 1) break;
    n = Math.ceil(n / 2);
    s *= 2;
  }
  const ablationEpisodes = ablationConfigs * tasks * seeds;
  const total = ablationEpisodes + greedyMax * tasks * seeds + confirmEpisodes;
  let dollars: Record<string, number> | undefined;
  if (args["price-in"] && args["price-out"]) {
    const pin = Number(args["price-in"]);
    const pcache = args["price-cached-in"] ? Number(args["price-cached-in"]) : pin;
    const pout = Number(args["price-out"]);
    const prompt = Number(args["prompt-tokens-per-episode"]);
    const output = Number(args["output-tokens-per-episode"]);
    const hit = Number(args["cache-hit-share"]);
    const perEp = (prompt * (1 - hit) * pin + prompt * hit * pcache + output * pout) / 1e6;
    dollars = { usd_per_episode: Number(perEp.toFixed(5)), usd_ablation: Number((perEp * ablationEpisodes).toFixed(2)), usd_total_at_most: Number((perEp * total).toFixed(2)) };
  }
  const out = {
    tasks,
    seeds,
    ablation_configs: ablationConfigs,
    ablation_episodes: ablationEpisodes,
    greedy_episodes_at_most: greedyMax * tasks * seeds,
    confirm_episodes_at_most: confirmEpisodes,
    total_episodes_at_most: total,
    ...dollars,
    note: "Cached episodes are reused, so the real count is lower. Multiply by tokens per episode from a mock or 1-seed run to price it.",
  };
  console.log(JSON.stringify(out, null, 2));
}

async function main() {
  const cmd = positionals[0];
  if (cmd === "knobs") {
    for (const kn of KNOBS) console.log(`${kn.id.padEnd(28)} ${kn.values.join(" | ").padEnd(40)} ${kn.doc}${kn.external ? " [external]" : ""}`);
    return;
  }
  if (cmd === "estimate") return cmdEstimate();
  const outDir = resolve(args.out ?? join(HERE, "runs", new Date().toISOString().replace(/[:.]/g, "-")));
  mkdirSync(outDir, { recursive: true });
  if (cmd === "run") return cmdRun(outDir);
  if (cmd === "search") return cmdSearch(outDir);
  console.error("usage: cli.ts knobs | estimate | run [--set id=value ...] | search");
  process.exit(2);
}

await main();
