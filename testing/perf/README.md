# Perf fixtures (DONE statement 5)

The plane's request and upstream reply shapes for the engine's measurement client, `perf-bar`
(engine repository, `tools/perf-bar`). perf-bar knows HTTP/1.1 only; every protocol shape it
sends or serves is here, and it reads this directory as an input:

    ci/perf/bar.sh <out.tsv> <reps> <this directory> <server-dir> [<server-dir> ...]

- `<route>.request`: the request a route sends to the engine (`chat`, `stream`; a server
  directory's `routes` file names them, `healthz` is the engine's own).
- `<name>.reply`: an answer of the stub upstream. `match: <text>` lines select it (a forwarded
  body holding any one of them); a reply without them answers any other body.
  `transfer-encoding: chunked` sends each event (blocks split by an empty line) as one chunk.

Layout of both: a start line (`POST /path` or `200 OK`), header lines, one empty line, the body
(trailing newlines dropped). perf-bar adds `Host` and `content-length` and writes `\r\n`.

These are the v1.5.5 baseline's bytes (perf-155 `loadgen.rs`, `stub.rs`): change them only with
a new baseline, or the comparison measures different work.
