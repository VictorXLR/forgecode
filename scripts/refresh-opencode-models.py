#!/usr/bin/env python3
"""Refresh Forge's embedded OpenCode chat catalogs from the public inference API."""

import json
from pathlib import Path
from urllib.request import Request, urlopen

CATALOG = Path(__file__).resolve().parents[1] / "crates/forge_repo/src/provider/provider.json"
# Paths serviced by the router in forge_repo/src/provider/opencode.rs.
API_PATHS = {
    "chat-completions": "openai/v1",
    "responses": "openai/v1",
    "messages": "anthropic/v1",
    "generate-content": "google/v1beta",
}


def chat_models(base_url, previous):
    request = Request(f"{base_url}/v1/models", headers={
        "User-Agent": "ForgeCode catalog updater", "Accept": "application/json",
    })
    with urlopen(request, timeout=30) as response:
        records = json.load(response)["data"]

    models = {}
    for record in records:
        if record["type"] != "chat" or "text" not in record["modalities"]["output"]:
            continue
        # OpenCode restricts free-tier inference to its own client.
        prices = record["cost"]["text"]
        if prices["input"]["price"] == prices["output"]["price"] == 0:
            continue

        available = [api for api in API_PATHS if api in record["api"]]
        if not available:
            continue
        preferred = record["recommended_api"]
        api = preferred if preferred in available else available[0]
        model_id = record["id"]
        if record["api"][api]["base_url"] != f"{base_url}/{API_PATHS[api]}":
            raise ValueError(f"Unexpected {api} endpoint for {model_id}; check Forge's routing")

        modalities = record["modalities"]["input"]
        if "text" not in modalities:
            continue
        if model_id in models:
            raise ValueError(f"Duplicate model {model_id} from {base_url}")
        # The public list omits parallel tool support. Keep curated metadata
        # for existing IDs instead of silently disabling it after a refresh.
        saved = previous.get(model_id, {})
        curated = {key: saved[key] for key in ("description", "supports_parallel_tool_calls") if key in saved}
        models[model_id] = {
            "id": model_id,
            "name": record["name"],
            **curated,
            "context_length": record["limit"]["context"],
            "tools_supported": record["capabilities"]["tools"]["supported"],
            "supports_reasoning": record["capabilities"]["reasoning"]["supported"],
            "input_modalities": ["text", "image"] if any(
                m == "image" or m.startswith("image/") for m in modalities
            ) else ["text"],
            "model_api": api,
        }
    if not models:
        raise ValueError(f"No supported chat models from {base_url}")
    return [models[key] for key in sorted(models)]


def main():
    providers = json.loads(CATALOG.read_text())
    by_id = {p["id"]: p for p in providers}
    for provider_id in ("opencode_zen", "opencode_go"):
        provider = by_id[provider_id]
        previous = {m["id"]: m for m in provider["models"]}
        models = chat_models(provider["url"], previous)
        provider["models"] = models
        print(f"{provider_id}: {len(models)} chat models")
    CATALOG.write_text(json.dumps(providers, indent=2) + "\n")


if __name__ == "__main__":
    main()
