import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import type { MockPlan } from "./mock_model.ts";

export type StyleCheck =
  | { name: string; kind: "no_shell_match"; pattern: string }
  | { name: string; kind: "uses_tool"; tool: string }
  | { name: string; kind: "parallel_calls"; min: number };

export type Task = {
  id: string;
  /** The benchmarks/evals entry this task was ported from. */
  source_eval: string;
  prompt: string;
  files: Record<string, string>;
  /** Success: `cmd` exits 0 in the workspace and/or forge's output matches. */
  check: { cmd?: string; output_regex?: string };
  /** Behaviour checks from the original eval; reported, not part of success. */
  style: StyleCheck[];
  mock: MockPlan;
};

const HERE = dirname(fileURLToPath(import.meta.url));

export function bigModule(): string {
  const out: string[] = [];
  for (let i = 0; i < 1200; i++) out.push(`def func_${i}(x):\n    return x + ${i}\n`);
  return out.join("\n");
}

export function loadTasks(file = join(HERE, "tasks", "core.json")): Task[] {
  const tasks: Task[] = JSON.parse(readFileSync(file, "utf8"));
  for (const t of tasks) {
    for (const [p, c] of Object.entries(t.files)) {
      if (c === "@@GENERATED_BIG_MODULE@@") t.files[p] = bigModule();
    }
  }
  return tasks;
}
