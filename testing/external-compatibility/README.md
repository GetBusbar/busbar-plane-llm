# External OpenAI endpoint assessment (third-party suite, run as provided)

Run `bash testing/conformance/external-openai.sh` with `CONFORMANCE_OUT`, `BUSBAR_BIN`,
`BUSBAR_LABEL` and `P` (a example-private/busbar-release checkout) set. The tester is staged by
`ci/instruments/beranekio-stage.sh` in that repository, from the commit and archive digest
that `judges.json` and `conformance/product-suites.tsv` both state.

The suite is the independent, MIT-licensed
[beranekio/openai-compatibility-tester](https://github.com/beranekio/openai-compatibility-tester/tree/65fbb9b836e8f3ce417d10bca1b06a8a789eb528)
at `65fbb9b836e8f3ce417d10bca1b06a8a789eb528` (openai-go SDK). Its **entire six-suite
default profile** (`models`, `models_get`, `chat_completions`, `chat_completions_stream`,
`responses`, `responses_stream`) plus its published `audio_transcriptions` and
`audio_speech` suites run unchanged, three times:

1. Control: against its own published mockserver. Every suite must pass.
2. Negative control: against a peer that answers 404 to every call. Every suite must fail.
3. Subject: against an actual busbar, booted with real key authentication, the caller key
   minted through the admin API, the tester's mockserver as the provider.

The verdict is `busbar.conformance.verdict/2` (`verdict.json`): pass, partial, failed or
not-run, with counts and every case id. The tester's own terminal summary is read, never
inferred: a missing suite, a duplicate, a summary that disagrees with the per-suite lines
or an exit status that disagrees with them makes the run `failed`, not a shorter pass.

These are SDK interoperability checks (response fields, streaming and audio framing). They
do not establish model quality, and they are not a claim that OpenAI endorses Busbar.

The fixture declares an OpenAI Chat upstream; both Responses checks exercise the Responses
ingress and its conversion to that upstream.

Not run, and stated as such: the OpenAI-owned `openai/gpt-oss` `compatibility-test`
(pinned in `judges.json`). It tests semantic tool calling and needs a real capable model
and authorization to use it; a scripted fixture cannot qualify it, and no answer is
synthesized to satisfy it.

No third-party suite exists in this repository for the Anthropic, Gemini, Bedrock or
Cohere dialects. The vendors' SDK test suites are client tests against the vendors' own
mock servers; whether any can judge a server unmodified has not been established.

Our earlier adapter around the tester (not Rust) is removed: the three legs are driven by
the Rust tool, and nothing of ours is written in another language.
