# taalas-openai-proxy

Rust OpenAI-compatible proxy for the Taalas ChatJimmy endpoint.

Requires Rust `1.96.0` (pinned via `rust-toolchain.toml`).

This service provides:

- `GET /healthz`
- `GET /v1/models`
- `GET /v1/models/{id}`
- `POST /v1/chat/completions`

It maps OpenAI chat requests to the upstream ChatJimmy API (`/api/chat` by default), including:

- message normalization (`system` prompts merged into `chatOptions.systemPrompt`)
- optional API key auth on the proxy
- optional stream mode (`stream: true`) with OpenAI SSE chunk format
- parsing ChatJimmy `<|stats|>...<|/stats|>` sentinel into OpenAI `usage` and `finish_reason`

> **Note:** the upstream only supports `topK`, so OpenAI sampling params
> (`temperature`, `top_p`, `max_tokens`, `stop`, `n`, `seed`) are accepted for
> compatibility but ignored. `tools`/`tool_choice` are likewise ignored (the request is
> served as plain chat) rather than rejected, so agent frameworks that always attach tools
> still work. Requesting `n > 1` still returns a single choice.

## Run locally

```bash
cp .env.example .env
export $(grep -v '^#' .env | xargs)
cargo run
```

Default bind: `http://0.0.0.0:3000`

## Build and run with Docker

```bash
docker build -t taalas-openai-proxy:local .
docker run --rm -p 3000:3000 \
  -e PROXY_API_KEY=dev-key \
  taalas-openai-proxy:local
```

Then call:

```bash
curl -s http://localhost:3000/v1/models \
  -H "Authorization: Bearer dev-key"
```

## LiteLLM configuration example

Point LiteLLM at this proxy as an OpenAI-compatible upstream:

```yaml
model_list:
  - model_name: taalas-llama
    litellm_params:
      model: openai/llama3.1-8B
      api_base: http://taalas-openai-proxy:3000/v1
      api_key: os.environ/PROXY_API_KEY
```

If `PROXY_API_KEY` is unset on the proxy, auth is disabled.

## Deploy with Helm

Chart path: `helm/taalas-openai-proxy`

```bash
helm upgrade --install taalas-openai-proxy ./helm/taalas-openai-proxy \
  --namespace awc-agent-router \
  --create-namespace \
  --set image.repository=ghcr.io/your-org/taalas-openai-proxy \
  --set image.tag=0.1.0 \
  --set proxyApiKey.value=replace-me
```

Use an existing secret instead of inline value:

```bash
helm upgrade --install taalas-openai-proxy ./helm/taalas-openai-proxy \
  --namespace awc-agent-router \
  --set proxyApiKey.existingSecret=taalas-proxy-auth \
  --set proxyApiKey.existingSecretKey=api-key
```

## Environment variables

| Variable | Default | Purpose |
|---|---|---|
| `HOST` | `0.0.0.0` | Bind host |
| `PORT` | `3000` | Bind port |
| `MAX_BODY_BYTES` | `2000000` | Max request body size |
| `REQUEST_TIMEOUT_MS` | `120000` | Upstream request timeout |
| `UPSTREAM_BASE_URL` | `https://chatjimmy.ai` | Upstream base URL |
| `UPSTREAM_MODELS_PATH` | `/api/models` | Upstream models path |
| `UPSTREAM_CHAT_PATH` | `/api/chat` | Upstream chat path |
| `PROXY_API_KEY` | empty | Require `Authorization: Bearer` on proxy |
| `CHATJIMMY_MODEL` | `llama3.1-8B` | Fallback model id |
| `CHATJIMMY_SYSTEM_PROMPT` | empty | Prepended system prompt |
| `CHATJIMMY_TOP_K` | empty | Default top-k for upstream chat options |
| `MODELS_CACHE_TTL_MS` | `30000` | In-memory models cache TTL |

## Example request

```bash
curl -s http://localhost:3000/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{
    "model": "llama3.1-8B",
    "messages": [{"role":"user","content":"Hello"}],
    "stream": false
  }'
```
