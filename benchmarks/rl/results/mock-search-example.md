# forge harness search
> **MOCK RUN: not real results.** The model is the simulated one in mock_model.ts. Token counts are forge's real prompts measured by the meter (estimated at 4 chars per token); success and behaviour come from the mock profile's assumed rates, so this ranking says nothing about how a real model reacts.

Tasks: read_version, rename_function, multi_file_constant, find_todos, parallel_reads, scaffold_with_todos, fix_failing_test, explain_module. Seeds per config in the ablation: 3. Episodes run: 624.

## Winner

| config | reward | success | tokens/ep | requests/ep | tool errors/ep | wall/ep | cost/ep |
|---|---|---|---|---|---|---|---|
| reasoning_effort=low | 0.782 | 97% | 54.8k | 4.9 | 0.24 | 0.8s | n/a |
| baseline | 0.777 | 97% | 55.8k | 4.9 | 0.24 | 0.8s | n/a |

Paired reward change vs baseline over 96 episodes: 0.005 (90% interval 0.005 to 0.005).

## Ablation (one change at a time, paired against the baseline)

| change | Δ reward | 90% interval | success | tokens/ep | requests/ep |
|---|---|---|---|---|---|
| baseline | 0 | | 100% | 58.8k | 5.2 |
| reasoning_effort=low | 0.005 | 0.004 to 0.006 | 100% | 57.8k | 5.2 |
| tool_error_reflection=false | 0.000 | 0.000 to 0.001 | 100% | 58.7k | 5.2 |
| tool_retry_message=false | 0.000 | 0.000 to 0.000 | 100% | 58.8k | 5.2 |
| compact_retention_window=3 | 0.000 | 0.000 to 0.000 | 100% | 58.8k | 5.2 |
| max_tool_failure_per_turn=10 | 0.000 | 0.000 to 0.000 | 100% | 58.8k | 5.2 |
| compact_retention_window=12 | 0.000 | 0.000 to 0.000 | 100% | 58.8k | 5.2 |
| compact_token_threshold=200000 | 0.000 | -0.000 to 0.000 | 100% | 58.8k | 5.2 |
| compact_token_threshold=50000 | 0.000 | -0.000 to 0.000 | 100% | 58.8k | 5.2 |
| max_requests_per_turn=50 | 0.000 | -0.000 to 0.000 | 100% | 58.8k | 5.2 |
| max_stdout_lines=40 | 0.000 | -0.000 to 0.000 | 100% | 58.8k | 5.2 |
| max_search_lines=200 | -0.000 | -0.000 to 0.000 | 100% | 58.8k | 5.2 |
| compact_on_turn_end=true | -0.005 | -0.016 to 0.001 | 100% | 59.8k | 5.3 |
| reasoning_effort=high | -0.010 | -0.012 to -0.009 | 100% | 60.9k | 5.2 |
| doom_loop_detection=false | -0.023 | -0.047 to -0.006 | 100% | 63.4k | 5.5 |
| verify_todos=false | -0.033 | -0.099 to 0.000 | 96% | 57.1k | 5.0 |
| tool_supported=false | -0.072 | -0.113 to -0.036 | 100% | 70.8k | 6.0 |
| max_read_lines=500 | -0.086 | -0.172 to -0.029 | 100% | 75.7k | 5.9 |

## Greedy combination

- kept reasoning_effort=low (Δ vs current 0.005)
- result: reasoning_effort=low

## Confirmation (successive halving, seeds double each round)

Round 1 (24 episodes per config):

| config | reward | success | tokens/ep | requests/ep | tool errors/ep | wall/ep | cost/ep |
|---|---|---|---|---|---|---|---|
| reasoning_effort=low | 0.798 | 100% | 57.8k | 5.2 | 0.21 | 0.8s | n/a |
| baseline | 0.793 | 100% | 58.8k | 5.2 | 0.21 | 0.8s | n/a |
| tool_error_reflection=false | 0.793 | 100% | 58.7k | 5.2 | 0.21 | 0.8s | n/a |
| tool_retry_message=false | 0.793 | 100% | 58.8k | 5.2 | 0.21 | 0.8s | n/a |
| tool_error_reflection=false tool_retry_message=false max_tool_failure_per_turn=10 verify_todos=false | 0.761 | 96% | 57.0k | 5.0 | 0.21 | 0.8s | n/a |

Round 2 (48 episodes per config):

| config | reward | success | tokens/ep | requests/ep | tool errors/ep | wall/ep | cost/ep |
|---|---|---|---|---|---|---|---|
| reasoning_effort=low | 0.776 | 96% | 54.1k | 4.9 | 0.17 | 0.8s | n/a |
| baseline | 0.771 | 96% | 55.1k | 4.9 | 0.17 | 0.8s | n/a |
| tool_error_reflection=false | 0.771 | 96% | 55.0k | 4.9 | 0.17 | 0.8s | n/a |

Round 3 (96 episodes per config):

| config | reward | success | tokens/ep | requests/ep | tool errors/ep | wall/ep | cost/ep |
|---|---|---|---|---|---|---|---|
| reasoning_effort=low | 0.782 | 97% | 54.8k | 4.9 | 0.24 | 0.8s | n/a |
| baseline | 0.777 | 97% | 55.8k | 4.9 | 0.24 | 0.8s | n/a |

