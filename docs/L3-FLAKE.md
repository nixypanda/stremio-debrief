# Report: flaky `l3_qbit_round_trip`

Status: **open, cause unknown.** Investigation paused by the owner on 2026-12-09 after a 10-minute
time box. Nothing in the product is known to be wrong; the evidence so far points at the test
harness, but that is a hypothesis, not a finding.

## The test

`tests/it/qbit.rs::l3_qbit_round_trip` is one of three `#[ignore]` level-3 tests. It starts a
throwaway `qbittorrent-nox` (isolated profile, DHT/PeX/LSD/UPnP off, loopback only), adds a torrent
built by `TorrentBuilder` whose web seed is a local server, then drives the real `QbitBackend`
through ensure, metadata, select, availability, the file bytes, stop and remove. It also checks
that a foreign torrent in the same instance is never touched.

## What happened

One failure, in one run:

| Item | Value |
|---|---|
| Commit under test | `efde8ed` |
| Command | `STREMIO_LOCAL_DEBRID_SRC=… cargo test --test it -- --ignored` |
| Result | `21 passed; 1 failed; finished in 60.07s`; the failed test was `qbit::l3_qbit_round_trip` |
| Concurrency | the 19 Node-parity tests (each starting its own Node and qBittorrent) and the other 2 L3 tests ran in the same binary at the same time |
| Machine state | busy: other agent work and a build were running on the same machine; the load average was in the tens a few minutes later |

**The failure message was not captured.** I filtered the output down to the `test result` and
`FAILED` lines, so the panic text and the assertion that failed are lost. This is the single most
important gap in the evidence.

## What was tried afterwards

| Attempt | Runs | Failures |
|---|---|---|
| The same test alone, unmodified (me) | 3 | 0 |
| Full ignored suite, unmodified (investigation agent), 12 of 13 runs under artificial CPU load of 8, 24 and 36 busy loops on 18 cores | 13 | 0 |
| Full ignored suite before the incident, over the project's history (several authors) | at least 6 | 0 |

Two further agent runs exited with a compile error because the agent edited sources while its loop
was running. They are not evidence either way.

So the failure has happened once in roughly 25 runs, and was not reproduced in 13 deliberate
attempts under load.

## What was ruled out (with evidence)

- **Port collisions in `free_port`** (bind to port 0, read the port, drop the listener). A stress
  test of 64 threads times 200 allocations, three times (38,400 allocations), produced no
  duplicate port. Duplicate detection and an identity check on each started qBittorrent
  (`web_ui_port` and `listen_port` equal to the requested ones) found nothing during loaded runs.
- **Leftover state:** each `QbitProcess` uses a fresh temporary directory, and no
  `qbittorrent-nox` was found running before or after any run.
- **Slow startup:** no startup took longer than 15 s in the instrumented runs.

## Hypotheses (not verified)

1. **Add is asynchronous.** qBittorrent answers the add request before the torrent is listed
   (measured earlier at about 1 ms later on an idle machine). Under load a test step that assumes
   the torrent is already listed could see it as absent. The adapter's own `ensure` polls for this,
   but a raw add in the test helper did not, so the test could race with itself.
2. **Fixed deadlines.** The test shares one 120 s deadline across several phases and uses 30 s
   limits for some qBittorrent state changes (`stop`, ready state, removal). With a machine this
   loaded, 30 s is plausible to exceed.
3. **State right after the last piece arrives.** qBittorrent briefly reports a checking or
   allocating state; the test already polls for `Ready` here, but a similar window may exist in
   another assertion.
4. **Port collision between concurrently started processes** (weak; see above).

None of these has been confirmed by observing a failure.

## Unmerged candidate changes

On the local branch `flaky-l3` (worktree `.debrief-work/wt-flaky`, uncommitted, based on
`efde8ed`; 3 test files, +123 −64 lines):

- a process-wide port allocator in `free_port`;
- `QbitProcess::start` retried up to 5 times with a 120 s startup deadline, verifying that the
  started instance is the requested one;
- per-phase 120 s deadlines in the L3 test instead of one shared deadline;
- `raw_add` polls until qBittorrent lists the torrent.

They compile and the 14 non-ignored qBittorrent tests pass with them. **They were not validated
against the flake** (the required 5 normal plus 5 loaded full runs were not completed), so they
are not merged. Some of them (longer deadlines, polling after add) are reasonable hardening
whether or not they turn out to be the cause.

## Impact

- Test-only, as far as is known. The product code path the test exercises (`QbitBackend`) is also
  covered by non-ignored fake-WebUI tests and by the 19 passing Node-parity scenarios that run a
  real qBittorrent.
- It does not affect `scripts/check.sh`; the L3 and L4 tests are `#[ignore]`.
- A flake in the slow suite lowers trust in "all green" for exit criterion PARITY 7.7.2.

## Recommended next steps

1. **Capture the evidence first.** Run the slow suite in a loop with the output saved to a file per
   run (`cargo test --test it -- --ignored 2>&1 | tee run-N.log`), under moderate load (about one
   busy loop per core, not more), until it fails once. The panic message will probably settle the
   question.
2. Check the failing assertion against hypotheses 1 and 2.
3. Only then adopt the matching changes from `flaky-l3`, and show that the failure no longer
   reproduces over a comparable number of runs.
4. If it never reproduces again, keep the branch's deadline and polling hardening anyway, since it
   is cheap and removes two known timing assumptions.
