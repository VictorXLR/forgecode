// A simulated chat-completions model for testing the environment without
// paid calls. It plays each task's scripted plan and injects mistakes at
// rates set by a profile.
//
// What a mock run measures for real: forge's own prompt overhead per config
// (system prompt, tool schemas, error wrappers and reminders all go through
// the meter and are counted), forge's control flow (failure cap, request cap,
// loop detector, todo reminder, XML parsing) and the environment's plumbing.
//
// What it does NOT measure: how a real model reacts to those prompts. The
// profile's `*_bonus` and `p_*` numbers are assumptions, not findings, and a
// mock ranking says nothing about DeepSeek or any other model.

export type Profile = {
  /** Chance a turn starts with a broken call (bad path or stale old_string). */
  p_bad_call: number;
  /** Chance the model fixes a failed call on its next try. */
  p_fix: number;
  /** Added to p_fix when the error carries the "deeply reflect" prompt. */
  reflection_bonus: number;
  /** Added to p_fix when the error carries the retry coaching message. */
  retry_message_bonus: number;
  /** Chance, once per episode, of repeating one read call in a loop. */
  p_loop: number;
  /** Repeats in a loop when nothing interrupts it. */
  loop_len: number;
  /** Chance the model leaves the loop when forge's loop reminder arrives. */
  p_break_on_reminder: number;
  /** Chance the model stops before the steps marked forgettable. */
  p_forget: number;
  /** Simulated completion tokens per response by reasoning effort. */
  completion_tokens: Record<string, number>;
};

export const DEFAULT_PROFILE: Profile = {
  p_bad_call: 0.15,
  p_fix: 0.9,
  reflection_bonus: 0,
  retry_message_bonus: 0,
  p_loop: 0.1,
  loop_len: 6,
  p_break_on_reminder: 0.9,
  p_forget: 0.2,
  completion_tokens: { low: 150, medium: 400, high: 900, none: 80 },
};

export type ToolCallSpec = {
  tool: string;
  args: Record<string, unknown>;
  fallible?: boolean;
  forgettable?: boolean;
};

export type MockPlan = {
  turns: ToolCallSpec[][];
  final: string;
  read_until?: string;
};

export type AssistantMessage = {
  content: string;
  tool_calls: { id: string; name: string; arguments: string }[];
};

export function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function hashSeed(...parts: (string | number)[]): number {
  let h = 2166136261;
  for (const ch of parts.join("|")) {
    h ^= ch.charCodeAt(0);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

type Message = { role: string; content?: unknown; tool_calls?: unknown[] };

export function messageText(m: Message | undefined): string {
  if (!m) return "";
  if (typeof m.content === "string") return m.content;
  if (Array.isArray(m.content)) {
    return m.content
      .map((p: any) => (typeof p === "string" ? p : (p?.text ?? "")))
      .join("");
  }
  return "";
}

/** Text that arrived since the model's last assistant message. */
function sinceLastAssistant(messages: Message[]): string {
  const out: string[] = [];
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i].role === "assistant") break;
    out.unshift(messageText(messages[i]));
  }
  return out.join("\n");
}

export const MARKERS = {
  toolError: "<tool_call_error>",
  reflection: "deeply reflect",
  retry: "Attempts remaining",
  loopReminder: "repetitive loop",
  todoReminder: "pending todo items",
  titleSystem: "Title Generator",
  summary: "summary frames",
};

export type RequestKind = "agent" | "title" | "compact";

export function classifyRequest(body: any): RequestKind {
  const messages: Message[] = body?.messages ?? [];
  const system = messages.filter((m) => m.role === "system").map(messageText).join("\n");
  if (system.includes(MARKERS.titleSystem)) return "title";
  const all = messages.map(messageText).join("\n");
  if (all.includes(MARKERS.summary) && !(body?.tools?.length)) return "compact";
  return "agent";
}

/** One episode of the simulated model: one task, one seed. */
export class MockEpisode {
  private turn = 0;
  private queue: ToolCallSpec[] = [];
  private pendingFix: ToolCallSpec[] | null = null;
  private loop: { call: ToolCallSpec; left: number } | null = null;
  private loopUsed = false;
  private forgot = false;
  private forgetRolled = false;
  private finished = false;
  private readOffset = 0;
  private callCounter = 0;
  readonly rng: () => number;
  readonly notes: string[] = [];

  readonly plan: MockPlan;
  readonly workspace: string;
  readonly profile: Profile;

  constructor(plan: MockPlan, workspace: string, profile: Profile, seed: number) {
    this.plan = plan;
    this.workspace = workspace;
    this.profile = profile;
    this.rng = mulberry32(seed);
  }

  private fill(spec: ToolCallSpec): ToolCallSpec {
    const json = JSON.stringify(spec.args).replaceAll("{{ws}}", this.workspace);
    return { ...spec, args: JSON.parse(json) };
  }

  private broken(spec: ToolCallSpec): ToolCallSpec {
    const args = { ...spec.args };
    if (typeof args.old_string === "string") args.old_string = `${args.old_string} // stale`;
    else if (typeof args.file_path === "string") args.file_path = `${args.file_path}.missing`;
    else if (typeof args.command === "string") args.command = `${args.command} --no-such-flag`;
    else args.__bad = true;
    return { ...spec, args };
  }

  private emit(calls: ToolCallSpec[], text = ""): AssistantMessage {
    return {
      content: text,
      tool_calls: calls.map((c) => ({
        id: `call_${++this.callCounter}`,
        name: c.tool,
        arguments: JSON.stringify(c.args),
      })),
    };
  }

  private finalMessage(): AssistantMessage {
    this.finished = true;
    return { content: this.plan.final, tool_calls: [] };
  }

  /** Decides the next assistant message from the request history. */
  next(messages: Message[], offeredTools: Set<string>): AssistantMessage {
    const recent = sinceLastAssistant(messages);
    const errored = recent.includes(MARKERS.toolError);

    // forge's todo reminder brings back steps the model skipped
    if (this.forgot && recent.includes(MARKERS.todoReminder)) {
      this.forgot = false;
      this.finished = false;
      this.notes.push("resumed after todo reminder");
    }

    if (this.pendingFix && errored) {
      let pFix = this.profile.p_fix;
      if (recent.includes(MARKERS.reflection)) pFix += this.profile.reflection_bonus;
      if (recent.includes(MARKERS.retry)) pFix += this.profile.retry_message_bonus;
      if (this.rng() < pFix) {
        const fixed = this.pendingFix;
        this.pendingFix = null;
        return this.emit(fixed);
      }
      return this.emit(this.pendingFix.map((c) => this.broken(c)));
    }
    this.pendingFix = null;

    if (this.loop) {
      const reminded = recent.includes(MARKERS.loopReminder);
      if ((reminded && this.rng() < this.profile.p_break_on_reminder) || this.loop.left <= 0) {
        this.notes.push(reminded ? "left loop after reminder" : "left loop on its own");
        this.loop = null;
      } else {
        this.loop.left--;
        return this.emit([this.loop.call]);
      }
    }

    if (this.queue.length) return this.emit([this.queue.shift()!]);

    // keep reading a long file in ranges until the answer shows up
    if (this.plan.read_until && this.turn >= this.plan.turns.length && !this.finished) {
      if (!messages.map(messageText).join("\n").includes(this.plan.read_until)) {
        const lines = (recent.match(/\n/g) ?? []).length;
        this.readOffset += Math.max(lines, 50);
        const first = this.fill(this.plan.turns[0][0]);
        if (this.readOffset > 20000) return this.finalMessage();
        return this.emit([
          {
            ...first,
            args: { ...first.args, range: { start_line: this.readOffset, end_line: this.readOffset + 2000 } },
          },
        ]);
      }
    }

    if (this.forgot || this.turn >= this.plan.turns.length) return this.finalMessage();

    const calls = this.plan.turns[this.turn].map((c) => this.fill(c));

    if (calls.some((c) => c.forgettable) && !this.forgetRolled) {
      this.forgetRolled = true;
      if (this.rng() < this.profile.p_forget) this.forgot = true;
    }
    if (this.forgot) {
      this.notes.push("stopped before the forgettable steps");
      return this.finalMessage();
    }

    const missing = calls.filter((c) => offeredTools.size && !offeredTools.has(c.tool));
    if (missing.length) {
      this.notes.push(`tool not offered: ${missing.map((c) => c.tool).join(", ")}`);
      return this.finalMessage();
    }

    const read = calls.find((c) => c.tool === "read");
    if (read && !this.loopUsed && this.rng() < this.profile.p_loop) {
      this.loopUsed = true;
      this.loop = { call: read, left: this.profile.loop_len - 1 };
      this.notes.push("entered a read loop");
      return this.emit([read]);
    }

    if (this.rng() < this.profile.p_bad_call) {
      const target = calls.find((c) => c.fallible) ?? calls[0];
      this.pendingFix = [target];
      this.turn++;
      return this.emit(calls.map((c) => (c === target ? this.broken(c) : c)));
    }

    this.turn++;
    return this.emit(calls);
  }

  /** XML mode: forge offers no tools, so calls go in the text, one per message. */
  nextXml(messages: Message[]): AssistantMessage {
    const msg = this.next(messages, new Set());
    if (!msg.tool_calls.length) return msg;
    const [first, ...rest] = msg.tool_calls;
    for (const c of rest) this.queue.push({ tool: c.name, args: JSON.parse(c.arguments) });
    const xml = `<forge_tool_call>\n${JSON.stringify({ name: first.name, arguments: JSON.parse(first.arguments) })}\n</forge_tool_call>`;
    return { content: xml, tool_calls: [] };
  }
}
