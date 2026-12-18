// The environment: evaluate a harness config on a task set and return a
// reward. It is a one-step (bandit) environment: the action is a whole
// config, the episode is one forge run, and there is no state to carry
// between actions. `reset()` / `step()` give it a gym-like face so an RL
// agent can drive it later, but the search in search.ts is what we use.

import { appendFileSync, existsSync, readFileSync } from "node:fs";
import { baselineConfig, describeConfig, KNOBS, type Config } from "./knobs.ts";
import { DEFAULT_WEIGHTS, reward, type RewardWeights } from "./reward.ts";
import { runEpisode, type Episode, type RunOptions } from "./runner.ts";
import type { Task } from "./tasks.ts";

export type Evaluation = {
  config: Config;
  label: string;
  episodes: (Episode & { reward: number })[];
  meanReward: number;
  successRate: number;
  meanTokens: number;
  meanRequests: number;
  meanToolErrors: number;
  meanWallSecs: number;
  totalCostUsd: number;
};

export type EnvOptions = RunOptions & {
  tasks: Task[];
  seeds: number[];
  parallelism: number;
  weights?: RewardWeights;
  /** JSONL file of finished episodes; reused so a search can resume without paying twice. */
  cacheFile?: string;
  onEpisode?: (label: string, ep: Episode, reward: number) => void;
};

export function configKey(config: Config): string {
  return JSON.stringify(KNOBS.map((k) => config[k.id] ?? k.values[0]));
}

async function pool<T>(items: T[], n: number, fn: (t: T) => Promise<void>) {
  let i = 0;
  const workers = Array.from({ length: Math.max(1, n) }, async () => {
    while (i < items.length) await fn(items[i++]);
  });
  await Promise.all(workers);
}

function mean(xs: number[]): number {
  return xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : 0;
}

export class HarnessEnv {
  readonly opts: EnvOptions;
  private cache = new Map<string, Episode>();
  episodesRun = 0;

  constructor(opts: EnvOptions) {
    this.opts = opts;
    if (opts.cacheFile && existsSync(opts.cacheFile)) {
      for (const line of readFileSync(opts.cacheFile, "utf8").split("\n")) {
        if (!line.trim()) continue;
        const row = JSON.parse(line);
        this.cache.set(row.key, row.episode);
      }
    }
  }

  get weights(): RewardWeights {
    return this.opts.weights ?? DEFAULT_WEIGHTS;
  }

  /** Runs (or reuses) every task x seed episode for a config. */
  async evaluate(config: Config, seeds: number[] = this.opts.seeds): Promise<Evaluation> {
    const full = { ...baselineConfig(), ...config };
    const label = describeConfig(full);
    const jobs = this.opts.tasks.flatMap((task) => seeds.map((seed) => ({ task, seed })));
    const episodes: Episode[] = [];
    await pool(jobs, this.opts.parallelism, async ({ task, seed }) => {
      const key = `${configKey(full)}|${task.id}|${seed}`;
      let ep = this.cache.get(key);
      if (!ep) {
        ep = await runEpisode(full, task, seed, this.opts);
        this.episodesRun++;
        this.cache.set(key, ep);
        if (this.opts.cacheFile) appendFileSync(this.opts.cacheFile, JSON.stringify({ key, episode: ep }) + "\n");
      }
      this.opts.onEpisode?.(label, ep, reward(ep.metrics, this.weights));
      episodes.push(ep);
    });
    episodes.sort((a, b) => a.taskId.localeCompare(b.taskId) || a.seed - b.seed);
    const scored = episodes.map((e) => ({ ...e, reward: reward(e.metrics, this.weights) }));
    return {
      config: full,
      label,
      episodes: scored,
      meanReward: mean(scored.map((e) => e.reward)),
      successRate: mean(scored.map((e) => (e.metrics.success ? 1 : 0))),
      meanTokens: mean(scored.map((e) => e.metrics.promptTokens + e.metrics.completionTokens)),
      meanRequests: mean(scored.map((e) => e.metrics.requests)),
      meanToolErrors: mean(scored.map((e) => e.metrics.toolErrors)),
      meanWallSecs: mean(scored.map((e) => e.metrics.wallSecs)),
      totalCostUsd: scored.reduce((a, e) => a + e.metrics.costUsd, 0),
    };
  }

  // Gym-style face. Observation is empty: the agent chooses a config blind.
  reset(): Record<string, never> {
    return {};
  }

  async step(action: Config): Promise<{ observation: Record<string, never>; reward: number; done: true; info: Evaluation }> {
    const info = await this.evaluate(action);
    return { observation: {}, reward: info.meanReward, done: true, info };
  }
}
