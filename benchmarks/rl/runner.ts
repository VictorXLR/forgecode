// Runs one episode: one config, one task, one seed.

import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { renderKnobsToml, type Config } from "./knobs.ts";
import { Meter, type RequestRecord, type Upstream } from "./meter.ts";
import { DEFAULT_PROFILE, hashSeed, MockEpisode, type Profile } from "./mock_model.ts";
import type { EpisodeMetrics } from "./reward.ts";
import type { StyleCheck, Task } from "./tasks.ts";

export type Provider =
  | { kind: "mock"; profile?: Partial<Profile> }
  | ({ kind: "upstream"; contextLength?: number; priceInPerMTok?: number; priceCachedInPerMTok?: number; priceOutPerMTok?: number } & Upstream);

export type RunOptions = {
  forgeBin: string;
  provider: Provider;
  timeoutSecs: number;
  /** Keep workspaces and logs of each episode here instead of deleting them. */
  keepDir?: string;
  /**
   * Provider id forge sees. forge picks request tweaks by provider id (for
   * example "deepseek" turns on reasoning_effort and reasoning replay), so a
   * real run should pose as the real provider. The url still points at the
   * local meter.
   */
  forgeProviderId?: string;
};

export type Episode = {
  taskId: string;
  seed: number;
  metrics: EpisodeMetrics;
  notes: string[];
  exitCode: number | null;
  stdoutTail: string;
};

const MODEL_ID = "rl-env-model";

export function forgeToml(config: Config, port: number, contextLength: number, providerId = "rl_meter"): string {
  return [
    renderKnobsToml(config),
    `auto_install_vscode_extension = false`,
    `auto_open_dump = false`,
    "",
    `[updates]`,
    `auto_update = false`,
    "",
    `[session]`,
    `provider_id = "${providerId}"`,
    `model_id = "${MODEL_ID}"`,
    "",
    `[[providers]]`,
    `id = "${providerId}"`,
    `api_key_var = "RL_METER_KEY"`,
    `url = "http://127.0.0.1:${port}/v1/chat/completions"`,
    `response_type = "OpenAI"`,
    `auth_methods = ["api_key"]`,
    "",
    `[[providers.models]]`,
    `id = "${MODEL_ID}"`,
    `name = "RL environment model"`,
    `context_length = ${contextLength}`,
    `tools_supported = true`,
    `supports_parallel_tool_calls = true`,
    `supports_reasoning = true`,
    `input_modalities = ["text"]`,
    "",
  ].join("\n");
}

function writeFiles(root: string, files: Record<string, string>) {
  for (const [rel, content] of Object.entries(files)) {
    const p = join(root, rel);
    mkdirSync(dirname(p), { recursive: true });
    writeFileSync(p, content);
  }
}

/** Tool calls the model made, read from the meter's records. */
function agentCalls(records: RequestRecord[]) {
  const calls: { name: string; args: any; batch: number }[] = [];
  records
    .filter((r) => r.kind === "agent")
    .forEach((r, batch) => {
      for (const c of r.toolCalls) {
        let args: any = {};
        try {
          args = JSON.parse(c.arguments || "{}");
        } catch {
          /* malformed */
        }
        calls.push({ name: c.name, args, batch });
      }
      for (const m of r.content.matchAll(/<forge_tool_call>([\s\S]*?)<\/forge_tool_call>/g)) {
        try {
          const j = JSON.parse(m[1]);
          calls.push({ name: j.name, args: j.arguments ?? {}, batch });
        } catch {
          /* malformed */
        }
      }
    });
  return calls;
}

export function styleScore(checks: StyleCheck[], records: RequestRecord[]): number {
  if (!checks.length) return 1;
  const calls = agentCalls(records);
  const passed = checks.filter((c) => {
    switch (c.kind) {
      case "uses_tool":
        return calls.some((x) => x.name === c.tool);
      case "no_shell_match": {
        const re = new RegExp(c.pattern, "m");
        return !calls.some((x) => x.name === "shell" && re.test(String(x.args.command ?? "")));
      }
      case "parallel_calls": {
        const perBatch = new Map<number, number>();
        for (const x of calls) perBatch.set(x.batch, (perBatch.get(x.batch) ?? 0) + 1);
        return [...perBatch.values()].some((n) => n >= c.min);
      }
    }
  }).length;
  return passed / checks.length;
}

export async function runEpisode(
  config: Config,
  task: Task,
  seed: number,
  opts: RunOptions,
): Promise<Episode> {
  if (opts.keepDir) mkdirSync(opts.keepDir, { recursive: true });
  const root = opts.keepDir
    ? mkdtempSync(join(opts.keepDir, `${task.id}-s${seed}-`))
    : mkdtempSync(join(tmpdir(), "forge-rl-"));
  const ws = join(root, "ws");
  const home = join(root, "home");
  const forgeHome = join(home, ".forge");
  mkdirSync(ws, { recursive: true });
  mkdirSync(forgeHome, { recursive: true });
  writeFiles(ws, task.files);
  spawnSync("git", ["init", "-q"], { cwd: ws });

  const profile = { ...DEFAULT_PROFILE, ...(opts.provider.kind === "mock" ? opts.provider.profile : {}) };
  const mockEpisode = new MockEpisode(task.mock, ws, profile, hashSeed(task.id, seed));
  const meter =
    opts.provider.kind === "mock"
      ? new Meter({ kind: "mock", episode: mockEpisode, completionTokens: profile.completion_tokens })
      : new Meter({ kind: "upstream", upstream: opts.provider });
  meter.keepBodies = Boolean(opts.keepDir);
  const port = await meter.start();
  const contextLength = opts.provider.kind === "upstream" ? (opts.provider.contextLength ?? 128_000) : 128_000;
  writeFileSync(join(forgeHome, ".forge.toml"), forgeToml(config, port, contextLength, opts.forgeProviderId));

  // Only what forge needs; nothing from the caller's FORGE_* settings leaks in.
  const env: Record<string, string> = {
    PATH: process.env.PATH ?? "/usr/bin:/bin",
    HOME: home,
    FORGE_CONFIG: forgeHome,
    FORGE_TRACKER: "false",
    RL_METER_KEY: "local-meter",
    TERM: "dumb",
    NO_COLOR: "1",
  };

  const started = Date.now();
  let stdout = "";
  let timedOut = false;
  const exitCode = await new Promise<number | null>((resolve) => {
    const child = spawn(opts.forgeBin, ["-p", task.prompt], { cwd: ws, env, stdio: ["ignore", "pipe", "pipe"] });
    child.stdout.on("data", (d) => (stdout += d));
    child.stderr.on("data", (d) => (stdout += d));
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill("SIGKILL");
    }, opts.timeoutSecs * 1000);
    child.on("close", (code) => {
      clearTimeout(timer);
      resolve(code);
    });
    child.on("error", () => {
      clearTimeout(timer);
      resolve(null);
    });
  });
  const wallSecs = (Date.now() - started) / 1000;
  await meter.stop();

  let success = !timedOut && exitCode === 0;
  if (success && task.check.output_regex) success = new RegExp(task.check.output_regex).test(stdout);
  if (success && task.check.cmd) {
    success = spawnSync("bash", ["-c", task.check.cmd], { cwd: ws, timeout: 60_000 }).status === 0;
  }

  const records = meter.records;
  const errorIds = new Set(records.flatMap((r) => r.errorToolCallIds));
  const promptTokens = records.reduce((a, r) => a + r.promptTokens, 0);
  const cachedPromptTokens = records.reduce((a, r) => a + (r.cachedPromptTokens ?? 0), 0);
  const completionTokens = records.reduce((a, r) => a + r.completionTokens, 0);
  const p = opts.provider;
  // Cache hits are billed at the cached rate when one is given, else at the full rate.
  const cachedRate = p.kind === "upstream" ? (p.priceCachedInPerMTok ?? p.priceInPerMTok) : undefined;
  const costUsd =
    p.kind === "upstream" && p.priceInPerMTok !== undefined && p.priceOutPerMTok !== undefined
      ? ((promptTokens - cachedPromptTokens) * p.priceInPerMTok +
          cachedPromptTokens * cachedRate! +
          completionTokens * p.priceOutPerMTok) /
        1e6
      : 0;

  const metrics: EpisodeMetrics = {
    success,
    style: styleScore(task.style, records),
    promptTokens,
    cachedPromptTokens,
    completionTokens,
    requests: records.length,
    toolCalls: agentCalls(records).length,
    toolErrors: errorIds.size,
    wallSecs,
    timedOut,
    costUsd,
  };

  if (opts.keepDir) {
    writeFileSync(join(root, "stdout.txt"), stdout);
    writeFileSync(join(root, "requests.json"), JSON.stringify(records, null, 2));
    writeFileSync(join(root, "bodies.json"), JSON.stringify(meter.bodies, null, 2));
  } else {
    rmSync(root, { recursive: true, force: true });
  }

  return {
    taskId: task.id,
    seed,
    metrics,
    notes: opts.provider.kind === "mock" ? mockEpisode.notes : [],
    exitCode,
    stdoutTail: stdout.slice(-400),
  };
}
