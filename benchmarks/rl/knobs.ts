// The action space: harness options the environment can switch per episode.
//
// Every knob maps to a key in forge's `.forge.toml`. The first value of each
// knob is forge's shipped default, so the "baseline" config is forge as it
// ships today (except knobs marked `external`, see below).
//
// `review` links a knob to the row of the harness review it tests
// ("What newer models no longer need").

export type KnobValue = boolean | number | string;

export type Knob = {
  id: string;
  /** Dotted `.forge.toml` key, e.g. `compact.token_threshold`. */
  key: string;
  values: KnobValue[];
  doc: string;
  review?: string;
  /**
   * External knobs change whether forge sends code to api.forgecode.dev.
   * Their baseline is pinned to "off" and the "remote" value is only tried
   * when the run is started with `--allow-external`.
   */
  external?: boolean;
};

export const OFFLINE_SERVICES_URL = "http://127.0.0.1:9/";

export const KNOBS: Knob[] = [
  {
    id: "tool_supported",
    key: "tool_supported",
    values: [true, false],
    doc: "false switches to the XML <forge_tool_call> mode for models without native tool calls",
    review: "XML tool-call mode",
  },
  {
    id: "tool_error_reflection",
    key: "tool_error_reflection",
    values: [true, false],
    doc: "Append the 'deeply reflect' instruction to tool errors",
    review: "\"Deeply reflect\" tool-error prompt",
  },
  {
    id: "tool_retry_message",
    key: "tool_retry_message",
    values: [true, false],
    doc: "Append retry coaching (attempts left, next steps) to tool errors",
    review: "Retry coaching and failure cap",
  },
  {
    id: "max_tool_failure_per_turn",
    key: "max_tool_failure_per_turn",
    values: [3, 10],
    doc: "Failed tool calls allowed per turn before forge stops the turn",
    review: "Retry coaching and failure cap",
  },
  {
    id: "doom_loop_detection",
    key: "doom_loop_detection",
    values: [true, false],
    doc: "Doom-loop detector and its reminder prompt",
    review: "Doom-loop detector",
  },
  {
    id: "verify_todos",
    key: "verify_todos",
    values: [true, false],
    doc: "Remind the model about unfinished todos before it ends a turn",
    review: "Pending-todos reminder",
  },
  {
    id: "remote_services",
    key: "services_url",
    values: [OFFLINE_SERVICES_URL, "https://api.forgecode.dev/"],
    doc: "Remote syntax validation and fuzzy patch fallback at api.forgecode.dev (sends file contents there)",
    review: "Remote syntax validation / remote fuzzy fallback",
    external: true,
  },
  {
    id: "compact_token_threshold",
    key: "compact.token_threshold",
    values: [100000, 50000, 200000],
    doc: "Context size that triggers forge's own compaction",
  },
  {
    id: "compact_retention_window",
    key: "compact.retention_window",
    values: [6, 3, 12],
    doc: "Recent messages kept verbatim when compacting",
  },
  {
    id: "compact_on_turn_end",
    key: "compact.on_turn_end",
    values: [false, true],
    doc: "Also compact at the end of every turn",
  },
  {
    id: "max_read_lines",
    key: "max_read_lines",
    values: [2000, 500],
    doc: "Lines returned by one read call",
  },
  {
    id: "max_stdout_lines",
    key: ["max_stdout_prefix_lines", "max_stdout_suffix_lines"].join("+"),
    values: [100, 40],
    doc: "Shell output lines kept at the start and at the end",
  },
  {
    id: "max_search_lines",
    key: "max_search_lines",
    values: [1000, 200],
    doc: "Lines returned by one search call",
  },
  {
    id: "reasoning_effort",
    key: "reasoning.effort",
    values: ["medium", "low", "high"],
    doc: "Reasoning effort; forge only sends it to providers that take it (DeepSeek among them)",
  },
  {
    id: "max_requests_per_turn",
    key: "max_requests_per_turn",
    values: [100, 50],
    doc: "Model requests allowed per turn",
  },
];

export type Config = Record<string, KnobValue>;

export function knobById(id: string): Knob {
  const knob = KNOBS.find((k) => k.id === id);
  if (!knob) throw new Error(`unknown knob: ${id}`);
  return knob;
}

/** forge as it ships, with external knobs pinned offline. */
export function baselineConfig(): Config {
  return Object.fromEntries(KNOBS.map((k) => [k.id, k.values[0]]));
}

/** Values of a knob that the search may try. */
export function allowedValues(knob: Knob, allowExternal: boolean): KnobValue[] {
  return knob.external && !allowExternal ? [knob.values[0]] : knob.values;
}

/** Parses `id=value` pairs, e.g. from the CLI. */
export function parseOverrides(pairs: string[]): Config {
  const out: Config = {};
  for (const pair of pairs) {
    const eq = pair.indexOf("=");
    if (eq < 0) throw new Error(`expected id=value, got ${pair}`);
    const knob = knobById(pair.slice(0, eq));
    const raw = pair.slice(eq + 1);
    const value = knob.values.find((v) => String(v) === raw);
    if (value === undefined) {
      throw new Error(`${knob.id} must be one of ${knob.values.join(", ")}`);
    }
    out[knob.id] = value;
  }
  return out;
}

/** Short label of how a config differs from the baseline. */
export function describeConfig(config: Config): string {
  const base = baselineConfig();
  const diffs = KNOBS.filter((k) => config[k.id] !== base[k.id]).map(
    (k) => `${k.id}=${config[k.id]}`,
  );
  return diffs.length ? diffs.join(" ") : "baseline";
}

function tomlValue(v: KnobValue): string {
  return typeof v === "string" ? JSON.stringify(v) : String(v);
}

/** Renders the knob part of a `.forge.toml`. */
export function renderKnobsToml(config: Config): string {
  const top: string[] = [];
  const tables = new Map<string, string[]>();
  for (const knob of KNOBS) {
    const value = config[knob.id] ?? knob.values[0];
    for (const key of knob.key.split("+")) {
      const dot = key.indexOf(".");
      if (dot < 0) {
        top.push(`${key} = ${tomlValue(value)}`);
      } else {
        const table = key.slice(0, dot);
        const lines = tables.get(table) ?? [];
        lines.push(`${key.slice(dot + 1)} = ${tomlValue(value)}`);
        tables.set(table, lines);
      }
    }
  }
  const parts = [top.join("\n")];
  for (const [table, lines] of tables) parts.push(`[${table}]\n${lines.join("\n")}`);
  return parts.join("\n\n") + "\n";
}
