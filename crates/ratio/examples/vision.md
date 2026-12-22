# Ratio image turn example

This example is for a host or application developer who wants to see how a user attachment reaches a typed Ratio vision prompt. It uses scripted transports only; it does not connect to a model or server.

Run it with a PNG and the image's decoded dimensions:

```text
cargo run -p ratio-lang --example vision -- ./image.png 800 600
```

The command is documented but was not run for this task because the vision work-group restrictions prohibit local builds and tests. `Value::image` checks the PNG signature and Ratio's byte and dimension bounds. A real host must decode the attachment and supply its actual dimensions before constructing the value.

The embedded Ratio program is an `@turn` harness. Both the session scope and the entry grant `turn` and `attachments`, and the entry restricts model location to `local`. It selects the first image attachment and sends it to `model.generate_as::<Labels>`; Ratio validates the returned `features` record against its declared schema. `ScriptedHost::enable_images()` opts the explicit mock host into image dispatch. Its reply is a fixed JSON sample, not a model result.

The example also calls `ratio::vision::openai_chat_messages` to exercise the real OpenAI-compatible message serializer without printing image bytes. An image prompt is encoded as ordered content parts, for example:

```json
[
  {
    "role": "user",
    "content": [
      { "type": "text", "text": "Describe the visible regions." },
      { "type": "image_url", "image_url": { "url": "data:image/png;base64,<encoded image bytes>" } }
    ]
  }
]
```

For a real `model.generate_as` call, the host's `generate_images` implementation first applies its ordinary frame, model-capability, location, and secrecy checks. It then calls `openai_chat_messages(&request.rendered)` and places that JSON array in its own `POST /v1/chat/completions` body with the selected model, output bound, and structured-output settings. The helper returns only the `messages` array; the host owns endpoint selection, authentication, timeouts, HTTP status checks, and response limits. The adapter refuses more than four images or more than 24 MiB of serialized messages.

The labels endpoint has a separate caller-owned transport. `ratio::vision::label_image(image, post)` supplies `POST /v1/images/labels` and a JSON body of the form `{ "image_url": "data:image/png;base64,<encoded image bytes>" }`. The example's closure checks that route and body shape, then returns a synthetic observation with the image's `sha256:` identifier and dimensions. A production closure must post only to its explicitly authorized destination and enforce the adapter's response-size limit while reading. The adapter validates the response schema, image identity, dimensions, and feature bounds.
