# PhotoCraft AI bridge protocol (v1)

An open, local-only HTTP protocol between PhotoCraft and an inpainting or transformation
backend. It carries one model-sized square crop with context, so a bridge can use any engine
(LaMa, diffusion, upscalers) without PhotoCraft linking it at build time. Everything is JSON over
HTTP on `127.0.0.1`; no cloud keys are involved.

## Endpoints

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/v1/capabilities` | Name, optional configure URL, transport, presets. |
| `POST` | `/v1/run` | Run one preset on one crop. |
| `GET` | `/v1/jobs/{id}` | Poll an asynchronous run. |
| `DELETE` | `/v1/jobs/{id}` | Cancel an asynchronous run. |
| `POST` | `/v1/unload` | Optional: free GPU memory. |

### `GET /v1/capabilities`

```json
{
  "name": "LazySD-UI",
  "configureUrl": "http://127.0.0.1:7860",
  "transport": "files",
  "presets": [
    { "id": "inpaint", "label": "Inpaint", "kind": "inpaint", "acceptsPrompt": true },
    { "id": "upscale", "label": "Upscale ×2", "kind": "upscale", "acceptsPrompt": false }
  ]
}
```

`transport` is `"files"` (default; paths on the same machine) or `"base64"` (inline PNG data).
`configureUrl` opens the bridge's own settings page from PhotoCraft's `⚙` button.
`kind` is one of `inpaint`, `outpaint`, `upscale`, `transform`.

### `POST /v1/run`

```json
{
  "preset": "inpaint",
  "prompt": "a clear sky",
  "side": 512,
  "imagePath": "C:\\Users\\me\\AppData\\Local\\Temp\\abc\\image.png",
  "maskPath":  "C:\\Users\\me\\AppData\\Local\\Temp\\abc\\mask.png"
}
```

With `"transport": "base64"` the two paths become `imageBase64` and `maskBase64` (PNG, no data
URL prefix). `side` is the square size (512 or 1024). `prompt` is present only when the preset
declares `acceptsPrompt`.

The bridge answers either synchronously:

```json
{ "ok": true, "imagePath": "…/out.png", "provider": "CUDA", "inferMs": 120.5 }
```

or with a job:

```json
{ "ok": true, "jobId": "7f3c" }
```

`imageBase64` replaces `imagePath` when the bridge writes inline data.

### `GET /v1/jobs/{id}`

```json
{ "ok": true, "status": "running" }
```

`status` is `queued`, `running`, `done` or `failed`. A `done` reply carries `imagePath` or
`imageBase64` like a synchronous reply. `failed` carries `error`.

### `DELETE /v1/jobs/{id}`

PhotoCraft sends this when the user cancels; the bridge should stop the work and answer
`204 No Content` (anything 2xx is accepted).

## Errors

Any reply may be `{ "ok": false, "error": "human-readable reason" }`. HTTP 4xx/5xx is also
treated as an error. PhotoCraft never retries a failed run with the same payload; it reports the
message and leaves the document unchanged.

## Output image

PNG, exactly `side × side`, RGB/RGBA or Gray/GrayA. Only the masked pixels are used; sRGB is
converted to linear light by PhotoCraft, and the fill is corrected to its surroundings. A bridge
must not resize the crop.

## Minimal connections

- **LazySD-UI** — implement `/v1/capabilities` with one `inpaint` preset and POST the crop to
  its existing inpaint endpoint; return the result path or base64.
- **ComfyUI** — queue the workflow in `/v1/run`, return its prompt id as `jobId`, and answer
  `/v1/jobs/{id}` from `GET /history/{id}`.
- **ChaiNNer / DiffSpandrel** — a preset per model; `/v1/run` runs the chain and writes
  `imagePath`.

Bridges can also be declared without a server of their own: drop a manifest into
`plugins/ai-bridges/<name>.json`:

```json
{ "id": "lazysd", "name": "LazySD-UI", "url": "http://127.0.0.1:7860", "enabled": true }
```

## Resident LaMa helper (CLI variant)

`lama-cleaner --serve --model <big-lama.onnx>` speaks JSON Lines on stdin/stdout:

```json
{"image":"…/in.png","mask":"…/mask.png","output":"…/out.png","raw_patch":true,"side":512}
{"warmup":true}
```

and answers `{"ok":true,"infer_ms":12.3,"provider":"CUDA"}` or
`{"ok":false,"error":"…"}`. PhotoCraft keeps the process resident between strokes, times out a
hung reply, and falls back to one-shot `-i/-m/-o --model` when an older helper cannot serve.
