// A local OpenAI-compatible endpoint that forge talks to for every episode.
// It either answers with the simulated model (mock) or forwards to a real
// upstream, and records requests, tokens and tool calls either way, so every
// provider is measured the same way.

import http from "node:http";
import type { AddressInfo } from "node:net";
import {
  classifyRequest,
  MARKERS,
  messageText,
  MockEpisode,
  type AssistantMessage,
  type RequestKind,
} from "./mock_model.ts";

export type Upstream = {
  /** Base URL that serves `/chat/completions`, e.g. https://api.deepseek.com */
  baseUrl: string;
  /** Name of the environment variable holding the API key; never logged. */
  apiKeyEnv?: string;
  /** Model id sent upstream; forge's own model id is replaced with it. */
  model: string;
};

export type RequestRecord = {
  kind: RequestKind;
  ms: number;
  promptTokens: number;
  /** Prompt tokens the provider served from its prompt cache (billed lower). */
  cachedPromptTokens: number;
  completionTokens: number;
  usageSource: "provider" | "estimate";
  /** Tool results in the request that are errors, by tool_call_id. */
  errorToolCallIds: string[];
  /** Tool calls the model made in its answer. */
  toolCalls: { name: string; arguments: string }[];
  content: string;
  status: number;
  /** forge prompts found in what arrived since the model last spoke. */
  markers: string[];
};

export function estimateTokens(text: string): number {
  return Math.ceil(text.length / 4);
}

function sse(res: http.ServerResponse, obj: unknown) {
  res.write(`data: ${JSON.stringify(obj)}\n\n`);
}

function writeCompletion(
  res: http.ServerResponse,
  body: any,
  msg: AssistantMessage,
  usage: { prompt_tokens: number; completion_tokens: number },
) {
  const created = Math.floor(Date.now() / 1000);
  const model = body.model ?? "mock";
  const finish = msg.tool_calls.length ? "tool_calls" : "stop";
  const toolCalls = msg.tool_calls.map((c, index) => ({
    index,
    id: c.id,
    type: "function",
    function: { name: c.name, arguments: c.arguments },
  }));
  const fullUsage = { ...usage, total_tokens: usage.prompt_tokens + usage.completion_tokens };
  if (body.stream) {
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
    const base = { id: "mock", object: "chat.completion.chunk", created, model };
    sse(res, { ...base, choices: [{ index: 0, delta: { role: "assistant", content: msg.content || "" }, finish_reason: null }] });
    if (toolCalls.length) sse(res, { ...base, choices: [{ index: 0, delta: { tool_calls: toolCalls }, finish_reason: null }] });
    sse(res, { ...base, choices: [{ index: 0, delta: {}, finish_reason: finish }] });
    sse(res, { ...base, choices: [], usage: fullUsage });
    res.end("data: [DONE]\n\n");
  } else {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(
      JSON.stringify({
        id: "mock",
        object: "chat.completion",
        created,
        model,
        choices: [
          {
            index: 0,
            message: {
              role: "assistant",
              content: msg.content || null,
              ...(toolCalls.length ? { tool_calls: toolCalls.map(({ index, ...c }) => c) } : {}),
            },
            finish_reason: finish,
          },
        ],
        usage: fullUsage,
      }),
    );
  }
}

function errorToolCallIds(body: any): string[] {
  return (body?.messages ?? [])
    .filter((m: any) => m.role === "tool" && JSON.stringify(m.content ?? "").includes("<tool_call_error>"))
    .map((m: any) => String(m.tool_call_id ?? ""));
}

function newMarkers(body: any): string[] {
  const msgs: any[] = body?.messages ?? [];
  const recent: string[] = [];
  for (let i = msgs.length - 1; i >= 0 && msgs[i].role !== "assistant"; i--) recent.push(messageText(msgs[i]));
  const text = recent.join("\n");
  return Object.entries(MARKERS)
    .filter(([k, v]) => !["titleSystem", "summary"].includes(k) && text.includes(v))
    .map(([k]) => k);
}

function reasoningEffort(body: any): string {
  return body?.reasoning_effort ?? body?.reasoning?.effort ?? "none";
}

type Usage = {
  prompt_tokens?: number;
  completion_tokens?: number;
  /** DeepSeek */
  prompt_cache_hit_tokens?: number;
  /** OpenAI and most compatible servers */
  prompt_tokens_details?: { cached_tokens?: number };
};

export function cachedTokens(usage: Usage | undefined): number {
  return usage?.prompt_cache_hit_tokens ?? usage?.prompt_tokens_details?.cached_tokens ?? 0;
}

/** Parses an upstream SSE body into the assistant message and usage. */
export function parseSse(text: string): {
  content: string;
  toolCalls: { name: string; arguments: string }[];
  usage?: Usage;
} {
  let content = "";
  const calls: { name: string; arguments: string }[] = [];
  let usage;
  for (const line of text.split("\n")) {
    if (!line.startsWith("data:")) continue;
    const data = line.slice(5).trim();
    if (!data || data === "[DONE]") continue;
    let chunk: any;
    try {
      chunk = JSON.parse(data);
    } catch {
      continue;
    }
    if (chunk.usage) usage = chunk.usage;
    for (const choice of chunk.choices ?? []) {
      const delta = choice.delta ?? {};
      if (typeof delta.content === "string") content += delta.content;
      for (const tc of delta.tool_calls ?? []) {
        const i = tc.index ?? calls.length;
        calls[i] ??= { name: "", arguments: "" };
        if (tc.function?.name) calls[i].name += tc.function.name;
        if (tc.function?.arguments) calls[i].arguments += tc.function.arguments;
      }
    }
  }
  return { content, toolCalls: calls.filter(Boolean), usage };
}

export class Meter {
  readonly records: RequestRecord[] = [];
  /** Raw request bodies, kept only when `keepBodies` is set (for debugging). */
  readonly bodies: unknown[] = [];
  keepBodies = false;
  private server?: http.Server;
  port = 0;

  private readonly backend:
    | { kind: "mock"; episode: MockEpisode; completionTokens: Record<string, number> }
    | { kind: "upstream"; upstream: Upstream };

  constructor(
    backend:
      | { kind: "mock"; episode: MockEpisode; completionTokens: Record<string, number> }
      | { kind: "upstream"; upstream: Upstream },
  ) {
    this.backend = backend;
  }

  async start(): Promise<number> {
    this.server = http.createServer((req, res) => {
      this.handle(req, res).catch((err) => {
        if (!res.headersSent) res.writeHead(500, { "content-type": "application/json" });
        res.end(JSON.stringify({ error: { message: String(err?.message ?? err) } }));
      });
    });
    await new Promise<void>((resolve) => this.server!.listen(0, "127.0.0.1", resolve));
    this.port = (this.server!.address() as AddressInfo).port;
    return this.port;
  }

  async stop(): Promise<void> {
    await new Promise<void>((resolve) => this.server?.close(() => resolve()) ?? resolve());
  }

  private async handle(req: http.IncomingMessage, res: http.ServerResponse) {
    const chunks: Buffer[] = [];
    for await (const c of req) chunks.push(c as Buffer);
    const raw = Buffer.concat(chunks).toString("utf8");

    if (req.method === "GET" && req.url?.endsWith("/models")) {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ object: "list", data: [] }));
      return;
    }
    if (req.method !== "POST" || !req.url?.endsWith("/chat/completions")) {
      res.writeHead(404);
      res.end();
      return;
    }

    const body = JSON.parse(raw);
    if (this.keepBodies) this.bodies.push(body);
    const kind = classifyRequest(body);
    const started = Date.now();
    const promptEstimate = estimateTokens(JSON.stringify(body.messages ?? []) + JSON.stringify(body.tools ?? []));

    if (this.backend.kind === "mock") {
      const ep = this.backend.episode;
      let msg: AssistantMessage;
      if (kind === "title") msg = { content: "Mock task title", tool_calls: [] };
      else if (kind === "compact") msg = { content: "Summary of the work so far.", tool_calls: [] };
      else {
        const offered = new Set<string>((body.tools ?? []).map((t: any) => t?.function?.name).filter(Boolean));
        msg = offered.size ? ep.next(body.messages ?? [], offered) : ep.nextXml(body.messages ?? []);
      }
      const effort = reasoningEffort(body);
      const completion =
        estimateTokens(msg.content + msg.tool_calls.map((c) => c.arguments).join("")) +
        (kind === "agent" ? (this.backend.completionTokens[effort] ?? this.backend.completionTokens.none ?? 0) : 0);
      writeCompletion(res, body, msg, { prompt_tokens: promptEstimate, completion_tokens: completion });
      this.records.push({
        kind,
        ms: Date.now() - started,
        promptTokens: promptEstimate,
        cachedPromptTokens: 0,
        completionTokens: completion,
        usageSource: "estimate",
        errorToolCallIds: errorToolCallIds(body),
        toolCalls: msg.tool_calls.map(({ name, arguments: a }) => ({ name, arguments: a })),
        content: msg.content,
        status: 200,
        markers: newMarkers(body),
      });
      return;
    }

    // Forward to the real provider.
    const up = this.backend.upstream;
    const fwd = { ...body, model: up.model };
    if (fwd.stream) fwd.stream_options = { ...(fwd.stream_options ?? {}), include_usage: true };
    const headers: Record<string, string> = { "content-type": "application/json" };
    if (up.apiKeyEnv) {
      const key = process.env[up.apiKeyEnv];
      if (!key) throw new Error(`${up.apiKeyEnv} is not set`);
      headers.authorization = `Bearer ${key}`;
    }
    const upstreamRes = await fetch(`${up.baseUrl.replace(/\/$/, "")}/chat/completions`, {
      method: "POST",
      headers,
      body: JSON.stringify(fwd),
    });
    const text = await upstreamRes.text();
    res.writeHead(upstreamRes.status, {
      "content-type": upstreamRes.headers.get("content-type") ?? "application/json",
    });
    res.end(text);

    let parsed: ReturnType<typeof parseSse> = { content: "", toolCalls: [] };
    if (fwd.stream) parsed = parseSse(text);
    else {
      try {
        const j = JSON.parse(text);
        const m = j.choices?.[0]?.message ?? {};
        parsed = {
          content: m.content ?? "",
          toolCalls: (m.tool_calls ?? []).map((c: any) => ({ name: c.function?.name, arguments: c.function?.arguments })),
          usage: j.usage,
        };
      } catch {
        /* keep empty */
      }
    }
    const fromProvider = parsed.usage?.prompt_tokens !== undefined;
    this.records.push({
      kind,
      ms: Date.now() - started,
      promptTokens: parsed.usage?.prompt_tokens ?? promptEstimate,
      cachedPromptTokens: cachedTokens(parsed.usage),
      completionTokens: parsed.usage?.completion_tokens ?? estimateTokens(parsed.content),
      usageSource: fromProvider ? "provider" : "estimate",
      errorToolCallIds: errorToolCallIds(body),
      toolCalls: parsed.toolCalls,
      content: parsed.content,
      status: upstreamRes.status,
      markers: newMarkers(body),
    });
  }
}
