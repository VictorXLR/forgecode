// Search over harness configs.
//
// Why not full RL: the thing we choose is one static config, there is no
// per-step state to condition on, and every episode costs real tokens. A
// policy-gradient agent would need thousands of episodes to learn what a
// paired ablation shows in a few hundred. So the search is:
//
//   1. ablation: forge as shipped, then each knob value changed on its own,
//      every config on the same task x seed pairs (paired comparison).
//   2. greedy: start from the baseline and add the changes that helped, one
//      at a time, keeping each only if the combined config still improves.
//   3. confirm: successive halving over the best few configs with more
//      seeds, to make sure the winner isn't noise.

import { allowedValues, baselineConfig, describeConfig, KNOBS, type Config } from "./knobs.ts";
import { mulberry32 } from "./mock_model.ts";
import type { Evaluation } from "./env.ts";

export type Evaluator = {
  evaluate(config: Config, seeds?: number[]): Promise<Evaluation>;
};

export type Delta = {
  label: string;
  config: Config;
  evaluation: Evaluation;
  /** Mean paired reward difference against the reference config. */
  delta: number;
  /** 90% bootstrap interval of `delta`. */
  low: number;
  high: number;
};

/** Paired reward differences (config minus reference) per task x seed. */
export function pairedDiffs(a: Evaluation, ref: Evaluation): number[] {
  const refByKey = new Map(ref.episodes.map((e) => [`${e.taskId}|${e.seed}`, e.reward]));
  return a.episodes
    .filter((e) => refByKey.has(`${e.taskId}|${e.seed}`))
    .map((e) => e.reward - refByKey.get(`${e.taskId}|${e.seed}`)!);
}

export function bootstrapInterval(xs: number[], resamples = 2000, seed = 7): { mean: number; low: number; high: number } {
  if (!xs.length) return { mean: 0, low: 0, high: 0 };
  const mean = xs.reduce((a, b) => a + b, 0) / xs.length;
  const rng = mulberry32(seed);
  const means: number[] = [];
  for (let r = 0; r < resamples; r++) {
    let s = 0;
    for (let i = 0; i < xs.length; i++) s += xs[Math.floor(rng() * xs.length)];
    means.push(s / xs.length);
  }
  means.sort((a, b) => a - b);
  return { mean, low: means[Math.floor(0.05 * resamples)], high: means[Math.floor(0.95 * resamples) - 1] };
}

export function compare(evaluation: Evaluation, ref: Evaluation): Delta {
  const ci = bootstrapInterval(pairedDiffs(evaluation, ref));
  return { label: evaluation.label, config: evaluation.config, evaluation, delta: ci.mean, low: ci.low, high: ci.high };
}

export type AblationResult = { baseline: Evaluation; changes: Delta[] };

export async function ablation(env: Evaluator, allowExternal = false): Promise<AblationResult> {
  const base = baselineConfig();
  const baseline = await env.evaluate(base);
  const changes: Delta[] = [];
  for (const knob of KNOBS) {
    for (const value of allowedValues(knob, allowExternal)) {
      if (value === base[knob.id]) continue;
      const evaluation = await env.evaluate({ ...base, [knob.id]: value });
      changes.push(compare(evaluation, baseline));
    }
  }
  changes.sort((a, b) => b.delta - a.delta);
  return { baseline, changes };
}

export type GreedyStep = { added: string; kept: boolean; evaluation: Evaluation; deltaVsCurrent: number };

/**
 * Smallest mean reward change treated as real: about 400 tokens per episode.
 * Below it a change is noise, and the simpler config (fewer changes) wins.
 */
export const MIN_GAIN = 0.002;

/**
 * Adds helpful single changes one at a time. A change is a candidate when its
 * ablation delta is above `minGain`; it is kept when the combined config beats
 * the current best by more than `minGain` on the paired episodes.
 */
export async function greedy(
  env: Evaluator,
  abl: AblationResult,
  minGain = MIN_GAIN,
): Promise<{ best: Evaluation; steps: GreedyStep[] }> {
  let best = abl.baseline;
  const steps: GreedyStep[] = [];
  const base = baselineConfig();
  const used = new Set<string>();
  for (const change of abl.changes.filter((c) => c.delta > minGain)) {
    const knob = KNOBS.find((k) => change.config[k.id] !== base[k.id])!;
    if (used.has(knob.id)) continue; // one value per knob
    const candidate = { ...best.config, [knob.id]: change.config[knob.id] };
    const evaluation = await env.evaluate(candidate);
    const d = compare(evaluation, best).delta;
    const kept = d > minGain;
    steps.push({ added: `${knob.id}=${change.config[knob.id]}`, kept, evaluation, deltaVsCurrent: d });
    if (kept) {
      best = evaluation;
      used.add(knob.id);
    }
  }
  return { best, steps };
}

/** Successive halving: keep the better half each round, doubling the seeds. */
export async function halving(
  env: Evaluator,
  configs: Config[],
  seeds: number[],
  rounds = 2,
  tie = MIN_GAIN,
): Promise<{ rounds: Evaluation[][]; winner: Evaluation }> {
  let pool = dedupe(configs);
  let currentSeeds = seeds;
  const history: Evaluation[][] = [];
  let last: Evaluation[] = [];
  for (let r = 0; r <= rounds && pool.length; r++) {
    last = [];
    for (const c of pool) last.push(await env.evaluate(c, currentSeeds));
    last.sort((a, b) =>
      Math.abs(a.meanReward - b.meanReward) <= tie ? changes(a.config) - changes(b.config) : b.meanReward - a.meanReward,
    );
    history.push(last);
    if (last.length === 1) break;
    pool = last.slice(0, Math.ceil(last.length / 2)).map((e) => e.config);
    const max = Math.max(...currentSeeds);
    currentSeeds = [...currentSeeds, ...currentSeeds.map((_, i) => max + 1 + i)];
  }
  return { rounds: history, winner: last[0] };
}

// Rewards within `tie` of each other count as equal, and the config with
// fewer changes from forge as shipped goes first.
function changes(config: Config): number {
  const base = baselineConfig();
  return KNOBS.filter((k) => config[k.id] !== base[k.id]).length;
}

function dedupe(configs: Config[]): Config[] {
  const seen = new Set<string>();
  return configs.filter((c) => {
    const k = describeConfig(c);
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
}

/** The review's "slim" proposal, as one config, for a head-to-head. */
export function reviewSlimConfig(): Config {
  return {
    ...baselineConfig(),
    tool_error_reflection: false,
    tool_retry_message: false,
    max_tool_failure_per_turn: 10,
    verify_todos: false,
  };
}
