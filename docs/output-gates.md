# Output gates

An attached output gate screens the plane's `llm.output+json-seq` document. Each entry is one RFC 7464 JSON record: RS, JSON, LF. A whole reply supplies one entry; a stream supplies deltas with client records or its end. The plane declares this output type exactly once.

Chat documents distinguish answer text, refusal text, thinking text, tool calls, audio transcripts, citations, and server-tool results. Thinking is screened like other text. While any tool call is open, the plane sends each entry as `OUTPUT_OPEN` (0x0179) with `tool_call_open: true`. The engine holds the client items across windows. Once every call has a matching stop and valid arguments, the next entry uses `OUTPUT` and the gate can screen the whole call. A truncated stream or malformed call refuses the held items.

On gated routes, the caller's chat reply is written from the IR used to build the document. Replies without `RQ_OUTPUT` retain the existing byte relay. Images, audio bytes, redacted thinking, and content the IR cannot describe state `OUTPUT_UNREAD`; an empty JSON record never claims that such content was screened. Core refuses unread output by default; any permission to deliver it must be explicit for that route.

Embeddings, rerank, image generation, speech generation, and transcription currently have no complete output document in this plane. Their gated replies state unread output, so default-deny policy refuses them. This page does not claim that those routes receive text screening. Voice sessions require output transcription whenever gated and must refuse a far end unable to provide it.
