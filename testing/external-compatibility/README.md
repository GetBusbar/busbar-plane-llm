# External OpenAI endpoint criteria

This supplements the existing LLM/audio format suites. It does not replace their
checks or claim full API conformance, live-provider verification or certification.

`judges.json` pins the external source archives, commits, licenses and owed profile.
The independent MIT tester's **entire six-suite default profile**, plus its published
`audio_transcriptions` and `audio_speech` suites, run unchanged against:

1. Its own published mockserver (control).
2. A deliberately broken HTTP peer (every selected suite must fail).
3. The actual assembled Busbar executable built from the immutable host with this
   candidate plane, using that same published mockserver as controlled upstream.

The disposable composition verifies that Cargo resolves this candidate plane and
that unrelated dependency pins remain unchanged, then builds with `--locked` and
retains the assembled lock and binary hashes. This independent evaluation does
not depend on the internal signed recording oracle; native admission still does.

This is a complete execution of that declared eight-suite profile, not the tester's
whole API roster. Its definitions are SDK interoperability checks, including
response fields, streaming and audio response framing; they do not establish model
quality. The tester explicitly documents the mockserver for gateway testing.
Actual Busbar upstream requests/responses are saved byte-for-byte, with hashes,
alongside the external runner's raw stdout/stderr and expected/run/pass/fail/skip
counts. A buffering observation proxy records fixture I/O; this does not assess
stream timing or latency. Missing endpoints, empty/partial results, duplicates,
failed assertions or contradictory exit status cannot pass.

The fixture declares an OpenAI Chat upstream. Both Responses checks exercise the
actual Responses ingress and its conversion to that upstream; upstream evidence
therefore requires four Chat requests plus the two audio requests, rather than
incorrectly requiring an outgoing Responses request. This does not claim a native
Responses upstream was exercised.

The separate OpenAI-owned `gpt-oss/compatibility-test` is also pinned. Its whole
case file, both API types and five repetitions remain owed. It tests semantic tool
calling and needs a genuine capable model plus authorization to use it; this local
fixture is not such a model. The adapter records this separately as **not-run** and
keeps the overall evaluation nonpassing even if the independent profile passes.
It never synthesizes tool-call answers to satisfy the vendor suite.

Protected CI runs:

```sh
# Set the existing immutable host/checkout and task-owned target.
# CONFORMANCE_OUT must be a fresh directory under the CI evidence area.
bash testing/conformance/external-openai.sh
```

Downloaded source trees, Go dependencies/caches and judge binaries live in a disposable
subdirectory of the task-owned target and are removed on exit. Native `TMPDIR` is
preserved. Evidence retains pins, source and binary hashes, the owed case roster,
raw results/logs and network traffic, without archiving toolchains or Go caches.

The command writes `evaluation.json` and exits nonzero until all required evidence
exists. Missing toolchains/build failures are failed executions, not skipped green.
External code/dependencies and the actual endpoint profile run only in CI. Local
adapter checks use `python3 -m unittest discover -s testing/external-compatibility`
with `TMPDIR` under the task scratch directory and `PYTHONDONTWRITEBYTECODE=1`.
