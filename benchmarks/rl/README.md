# Harness search environment

Finds which forge harness settings work best for a given model. Each setting
from the harness review (XML tool-call fallback, the "deeply reflect" error
prompt, retry coaching, the doom-loop detector, todo verification, ...) and a
few tunables (compaction, output limits, request caps, reasoning effort) is a
switch. The environment runs the real `forge` binary headless on a small task
set, measures each run, and searches for the config with the best reward.

Nothing here makes a paid call unless you ask for it: the default provider is
a simulated model, and real providers need `--yes-spend`.

## How it works

```
cli.ts ── search.ts ── env.ts ── runner.ts ── forge -p (real binary, temp HOME + workspace)
                                     │                 │
                                     └── meter.ts ◄────┘  local OpenAI-compatible endpoint
                                            │
                                            ├── mock_model.ts (default, offline)
                                            └── upstream provider (DeepSeek, OpenRouter, local vLLM, ...)
```

- **knobs.ts**: the switches, their values and the `.forge.toml` keys they set.
  `remote_services` (api.forgecode.dev, which receives file contents) stays
  pointed at a dead local address unless you pass `--allow-external`.
- **tasks/core.json**: 8 tasks ported from `benchmarks/evals` with local
  fixtures, plus two new ones (error recovery, a long file). Each has a
  pass/fail check, behaviour checks from the original eval, and a scripted
  plan for the mock model.
- **meter.ts**: sits between forge and the model. It counts every request,
  token (the provider's usage when there is one, else 4 characters per
  token), tool call and tool error, and notes which forge prompts reached the
  model (reflection text, retry coaching, loop reminder, todo reminder).
- **reward.ts**: success 1, behaviour checks 0.1, minus 0.05 per 10k tokens,
  0.02 per 10 requests, 0.01 per tool error and 0.05 per minute. A failed
  task always scores below a passing one. Set `usd` instead of `tokens` once
  prices are known.
- **env.ts**: `evaluate(config)` runs every task x seed and caches finished
  episodes in `episodes.jsonl`, so a stopped search resumes without paying
  twice. `reset()` / `step()` give it a gym-style face.
- **search.ts**: ablation, greedy combination, then successive halving.

### Why not full RL

The thing being chosen is one static config. There is no per-step state for a
policy to condition on, and every episode costs real tokens. A policy-gradient
learner would need thousands of episodes to learn what a paired ablation shows
in a few hundred, so the search is:

1. **Ablation**: forge as shipped, then each switch changed on its own, every
   config on the same task x seed pairs. Paired differences with a 90%
   bootstrap interval.
2. **Greedy**: add the changes that helped one at a time, keeping each only if
   the combination still improves by more than 0.002 (about 400 tokens per
   episode). Below that it's noise.
3. **Confirm**: successive halving over the best few configs (including the
   review's "slim" proposal), doubling the seeds each round. Ties go to the
   config with fewer changes from forge as shipped.

The env keeps a `step()` so a bandit or RL agent can drive it later if the
action space grows (for example per-task or per-model configs).

## Running it

Build forge first (`forge_repo` needs `protoc`):

```bash
cargo build --bin forge
npm run test:rl                              # unit tests, no forge needed
npm run rl -- knobs                          # list the switches
npm run rl -- run --set tool_supported=false --seeds 3
npm run rl -- search --seeds 3 --parallelism 8
```

Reports go to `benchmarks/rl/runs/<time>/report.md` with `results.json` and the
episode cache. `--keep` keeps each episode's workspace, forge output and the
request bodies forge sent. `--tasks a,b` picks tasks. `--forge` or `FORGE_BIN`
points at another binary.

forge picks some request details by provider id, so runs pose as the target
provider (`--pose-as`, default `deepseek` for mock runs). That's what makes
`reasoning_effort` reach the model; with a generic provider forge drops it.

### Mock results are not real results

The mock model follows each task's scripted plan and misbehaves at assumed
rates (`DEFAULT_PROFILE` in mock_model.ts): bad tool calls, loops, skipped
final steps. What it measures for real is forge's side: prompt sizes, extra
requests, and whether each prompt and reminder reaches the model at the right
time. How a real model reacts to the reflection text or retry coaching is an
assumption, set to "no effect" by default, so the mock can't say whether
those prompts help. Pass `--profile file.json` to try other assumptions.

### Real runs

```bash
npm run rl -- estimate --seeds 2 --price-in 0.30 --price-cached-in 0.006 --price-out 1.20
export DEEPSEEK_API_KEY=...
npm run rl -- search --provider deepseek --model deepseek-flash --seeds 2 \
  --price-in 0.30 --price-cached-in 0.006 --price-out 1.20 --yes-spend
```

Other presets: `openrouter` (`OPENROUTER_API_KEY`), `openai`
(`OPENAI_API_KEY`), `local` (no key, `http://127.0.0.1:8000/v1`), or any
OpenAI-compatible server with `--base-url`. The key is read from the named
environment variable and only sent to that provider; it is never logged.

**Cost.** forge sends about 58k prompt tokens per episode on these tasks
(measured by the meter, 5 requests per episode). DeepSeek V4.1 Flash
(`deepseek-flash`) costs $0.30 per million input tokens on a cache miss,
$0.006 on a cache hit and $1.20 per million output tokens at peak, half that
off-peak (DeepSeek's pricing page, read 16 December 2026). With no cache hits
that's about $0.02 per episode, so a 2-seed search (at most 880 episodes, fewer
in practice because results are cached) is at most about $19, and about $6 if
80% of prompt tokens hit DeepSeek's prefix cache. A 1-seed ablation alone is
about $3. Run off-peak to halve it.

**A local GPU.** A local model served by vLLM, llama.cpp or Ollama costs
nothing per episode, so it can run many more seeds and tasks, and it's the
only cheap way to test the XML tool-call fallback with a model that really
lacks native tool calls. Results transfer to DeepSeek only roughly, since
models react differently to the same prompts.

## Not switchable yet

- JSON repair and parallel read-only tool calls: no setting in forge today.
- The provider-specific request tweaks of providers other than the one the
  run poses as.

## forge changes in this PR

- New settings, all on by default so forge behaves as before:
  `tool_error_reflection`, `tool_retry_message`, `doom_loop_detection`.
- Fix: the doom-loop reminder was added to the conversation after the request
  that should have carried it was built, so the model got it one request late
  and placed before its own latest reply. Found with this environment's mock
  runs; covered by an orchestrator test.
