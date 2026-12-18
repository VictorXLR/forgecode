// Turns an episode's measurements into one number to maximise.

export type EpisodeMetrics = {
  success: boolean;
  /** Share of the original eval's behaviour checks that passed (0..1). */
  style: number;
  promptTokens: number;
  /** Part of promptTokens served from the provider's prompt cache. */
  cachedPromptTokens?: number;
  completionTokens: number;
  /** Model requests of any kind (agent, title, compaction). */
  requests: number;
  toolCalls: number;
  toolErrors: number;
  wallSecs: number;
  timedOut: boolean;
  /** Dollar cost when prices are known, else 0. */
  costUsd: number;
};

export type RewardWeights = {
  success: number;
  style: number;
  /** Per 10k tokens (prompt + completion). */
  tokens: number;
  /** Per 10 model requests. */
  requests: number;
  /** Per tool error. */
  toolErrors: number;
  /** Per minute of wall time. */
  minutes: number;
  /** Per dollar. Use instead of `tokens` when prices are set. */
  usd: number;
};

// Success dominates: no amount of saved tokens makes up for a failed task
// in a typical episode (forge sends ~60k prompt tokens on these tasks, which
// costs 0.3).
export const DEFAULT_WEIGHTS: RewardWeights = {
  success: 1,
  style: 0.1,
  tokens: 0.05,
  requests: 0.02,
  toolErrors: 0.01,
  minutes: 0.05,
  usd: 0,
};

export function reward(m: EpisodeMetrics, w: RewardWeights = DEFAULT_WEIGHTS): number {
  return (
    w.success * (m.success ? 1 : 0) +
    w.style * m.style -
    w.tokens * ((m.promptTokens + m.completionTokens) / 10_000) -
    w.requests * (m.requests / 10) -
    w.toolErrors * m.toolErrors -
    w.minutes * (m.wallSecs / 60) -
    w.usd * m.costUsd
  );
}
